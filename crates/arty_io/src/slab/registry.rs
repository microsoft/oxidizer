// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Lock-free read-path address-to-registration registry with per-slot exclusive
//! I/O locking for registered-buffer transports (Winsock RIO, Windows `IoRing`,
//! Linux `io_uring`).

#![allow(
    dead_code,
    reason = "cross-platform internal slab registry; some helpers are used only by Linux/tests"
)]

use std::cell::UnsafeCell;
use std::fmt;
use std::mem::MaybeUninit;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::pinned::{PinnedRegion, PinnedSlabPool};
use parking_lot::Mutex;
use smallvec::SmallVec;

/// Maximum number of simultaneously registered slabs per [`SlabRegistry`].
///
/// A fixed inline array lets the hot-path lookup avoid locks, atomics beyond
/// one `Acquire` load, and heap indirections.
pub(crate) const MAX_REGISTERED_SLABS: usize = 16;

/// Result of matching a byte slice `(ptr, len)` against a registered slab.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SlabMatch<M: Copy> {
    /// Backend registration metadata (e.g., `RIO_BUFFERID`, `IoRing` index, `io_uring` index).
    pub meta: M,
    /// Index of the slab entry within the [`SlabRegistry`].
    pub slab_index: usize,
    /// Byte offset of `ptr` from the start of the registered region.
    pub offset: usize,
    /// Slot index containing `ptr`.
    pub first_slot: usize,
    /// Inclusive last slot index touched by `[offset .. offset + len)`.
    pub last_slot: usize,
}

enum SlabBacking {
    Pool(#[expect(dead_code, reason = "held for Drop to keep the PinnedSlabPool alive")] PinnedSlabPool),
    Region(#[expect(dead_code, reason = "held for Drop to keep the PinnedRegion alive")] Arc<PinnedRegion>),
}

struct SlabEntry<M: Copy + Send + Sync + 'static> {
    base: usize,
    len: usize,
    slot_size: usize,
    /// `Some(shift)` when `slot_size` is a power of two (single-cycle shift).
    slot_shift: Option<u32>,
    meta: M,
    slot_locks: Box<[AtomicBool]>,
    /// Keeps the backing OS-pinned VA range alive while registered here.
    _backing: SlabBacking,
}

impl<M: Copy + Send + Sync + 'static> SlabEntry<M> {
    #[inline]
    fn slot_for_offset(&self, offset: usize) -> usize {
        match self.slot_shift {
            Some(shift) => offset >> shift,
            None => offset / self.slot_size,
        }
    }
}

/// Lock-free read-path registry mapping arbitrary `(ptr, len)` slices to
/// pre-registered [`PinnedSlabPool`] / [`PinnedRegion`] metadata and per-slot
/// exclusive I/O locks.
///
/// Unlike metadata attached inside `bytesbuf` blocks, this registry requires
/// zero knowledge inside `bytesbuf`: any `BytesView` or `BytesBuf` slice whose
/// address falls inside a registered region is recognized in ~1–2 ns via two
/// integer comparisons (`addr.wrapping_sub(base) < len`).
pub(crate) struct SlabRegistry<M: Copy + Send + Sync + 'static> {
    count: AtomicUsize,
    write_lock: Mutex<()>,
    entries: [UnsafeCell<MaybeUninit<SlabEntry<M>>>; MAX_REGISTERED_SLABS],
}

// SAFETY: `entries[0..count]` are initialized once under `write_lock` before
// `count` is published with `Release`, and are only mutated/dropped in `Drop`
// when `&mut self` guarantees exclusive ownership. Readers load `count` with
// `Acquire` and only read immutable fields or atomic `slot_locks`.
unsafe impl<M: Copy + Send + Sync + 'static> Send for SlabRegistry<M> {}
// SAFETY: See `Send` impl above.
unsafe impl<M: Copy + Send + Sync + 'static> Sync for SlabRegistry<M> {}

impl<M: Copy + Send + Sync + 'static> fmt::Debug for SlabRegistry<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlabRegistry")
            .field("registered_slabs", &self.count.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl<M: Copy + Send + Sync + 'static> Default for SlabRegistry<M> {
    fn default() -> Self {
        Self::new()
    }
}

impl<M: Copy + Send + Sync + 'static> SlabRegistry<M> {
    /// Creates an empty slab registry.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            count: AtomicUsize::new(0),
            write_lock: Mutex::new(()),
            entries: std::array::from_fn(|_| UnsafeCell::new(MaybeUninit::uninit())),
        }
    }

    /// Registers a [`PinnedSlabPool`]'s backing region with backend metadata `meta`.
    ///
    /// Returns the assigned slab index, or `None` if [`MAX_REGISTERED_SLABS`] is
    /// already reached.
    #[must_use]
    pub(crate) fn register_pool(&self, pool: &PinnedSlabPool, meta: M) -> Option<usize> {
        let base = pool.base().as_ptr().addr();
        let len = pool.len();
        let slot_size = pool.slot_size();
        self.register_entry(base, len, slot_size, meta, SlabBacking::Pool(pool.clone()))
    }

    /// Registers an arbitrary [`PinnedRegion`] partitioned into `slot_size` lock
    /// stripes with backend metadata `meta`.
    ///
    /// # Panics
    ///
    /// Panics if `slot_size == 0`.
    #[must_use]
    pub(crate) fn register_region(&self, region: &Arc<PinnedRegion>, slot_size: usize, meta: M) -> Option<usize> {
        assert!(slot_size > 0, "slot_size must be positive");
        let base = region.base().as_ptr().addr();
        let len = region.len();
        self.register_entry(base, len, slot_size, meta, SlabBacking::Region(Arc::clone(region)))
    }

    fn register_entry(&self, base: usize, len: usize, slot_size: usize, meta: M, backing: SlabBacking) -> Option<usize> {
        let _guard = self.write_lock.lock();
        let idx = self.count.load(Ordering::Relaxed);
        if idx >= MAX_REGISTERED_SLABS {
            return None;
        }
        let slot_count = len.div_ceil(slot_size).max(1);
        let slot_locks = (0..slot_count)
            .map(|_| AtomicBool::new(false))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let slot_shift = slot_size.is_power_of_two().then(|| slot_size.trailing_zeros());
        let entry = SlabEntry {
            base,
            len,
            slot_size,
            slot_shift,
            meta,
            slot_locks,
            _backing: backing,
        };
        // SAFETY: `write_lock` serializes writers and `idx == count`, so no
        // reader can access `entries[idx]` until `count.store(idx + 1, Release)`.
        unsafe {
            (*self.entries[idx].get()).write(entry);
        }
        self.count.store(idx + 1, Ordering::Release);
        Some(idx)
    }

    /// Returns the number of registered slabs.
    #[must_use]
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }

    /// Returns `true` if no slabs are registered.
    #[must_use]
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns a shared reference to initialized entry `slab_index`.
    ///
    /// # Safety
    ///
    /// `slab_index` must be less than a previously observed `Acquire` load of `self.count`.
    #[inline]
    unsafe fn entry_ref(&self, slab_index: usize) -> &SlabEntry<M> {
        let cell_ptr = self.entries[slab_index].get();
        // SAFETY: `cell_ptr` points to an initialized `MaybeUninit<SlabEntry<M>>`
        // that remains immutable until `Drop`.
        let slot = unsafe { &*cell_ptr };
        // SAFETY: Entry `slab_index` was written under `write_lock` before `count` was published.
        unsafe { slot.assume_init_ref() }
    }

    /// Looks up whether `[ptr .. ptr + len)` lies completely within a registered slab.
    ///
    /// Completely lock-free: performs a single `Acquire` load and linear scan
    /// over inline entries (typically 1–4 entries in L1 cache).
    #[must_use]
    #[inline]
    pub(crate) fn lookup(&self, ptr: *const u8, len: usize) -> Option<SlabMatch<M>> {
        let count = self.count.load(Ordering::Acquire);
        let addr = ptr.addr();
        for slab_index in 0..count {
            // SAFETY: `slab_index < count` observed with `Acquire`.
            let entry = unsafe { self.entry_ref(slab_index) };
            let delta = addr.wrapping_sub(entry.base);
            if delta < entry.len && len <= entry.len - delta {
                let first_slot = entry.slot_for_offset(delta);
                let last_byte = if len == 0 { delta } else { delta + len - 1 };
                let last_slot = entry.slot_for_offset(last_byte);
                return Some(SlabMatch {
                    meta: entry.meta,
                    slab_index,
                    offset: delta,
                    first_slot,
                    last_slot,
                });
            }
        }
        None
    }

    /// Attempts to exclusively lock all slots covered by `m` for an in-flight
    /// I/O operation (such as Winsock RIO), returning lightweight 8-byte guards.
    ///
    /// If any slot in `m.first_slot..=m.last_slot` is already locked, every
    /// already-acquired slot in this call is immediately released and `None` is
    /// returned so the caller can fall back to a shadow copy.
    ///
    /// # Safety
    ///
    /// The caller must ensure `self` (the [`SlabRegistry`]) outlives all
    /// returned [`BorrowedSlotLock`] guards. Drivers achieve this by retaining
    /// `Arc<SlabRegistry<M>>` until all in-flight I/O operations drain.
    #[inline]
    pub(crate) unsafe fn try_lock_borrowed(&self, m: SlabMatch<M>) -> Option<SmallVec<[BorrowedSlotLock; 4]>> {
        debug_assert!(m.slab_index < self.count.load(Ordering::Acquire));
        // SAFETY: `m.slab_index` came from `lookup` on this registry.
        let entry = unsafe { self.entry_ref(m.slab_index) };
        let mut guards = SmallVec::<[BorrowedSlotLock; 4]>::new();
        for slot in m.first_slot..=m.last_slot {
            let lock = &entry.slot_locks[slot];
            if lock.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok() {
                guards.push(BorrowedSlotLock { lock: &raw const *lock });
            } else {
                drop(guards);
                return None;
            }
        }
        Some(guards)
    }

    /// Safe `'static` version of [`try_lock_borrowed`](Self::try_lock_borrowed)
    /// that clones `registry` into each [`OwnedSlotLock`].
    #[inline]
    pub(crate) fn try_lock_owned(registry: &Arc<Self>, m: SlabMatch<M>) -> Option<SmallVec<[OwnedSlotLock<M>; 4]>> {
        debug_assert!(m.slab_index < registry.count.load(Ordering::Acquire));
        // SAFETY: `m.slab_index` came from `lookup` on this registry.
        let entry = unsafe { registry.entry_ref(m.slab_index) };
        let mut guards = SmallVec::<[OwnedSlotLock<M>; 4]>::new();
        for slot in m.first_slot..=m.last_slot {
            let lock = &entry.slot_locks[slot];
            if lock.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok() {
                guards.push(OwnedSlotLock {
                    registry: Arc::clone(registry),
                    slab_index: m.slab_index,
                    slot_index: slot,
                });
            } else {
                drop(guards);
                return None;
            }
        }
        Some(guards)
    }
}

impl<M: Copy + Send + Sync + 'static> Drop for SlabRegistry<M> {
    fn drop(&mut self) {
        let count = *self.count.get_mut();
        for cell in self.entries.iter_mut().take(count) {
            // SAFETY: `0..count` were initialized and `&mut self` guarantees exclusive access.
            unsafe {
                cell.get_mut().assume_init_drop();
            }
        }
    }
}

/// Lightweight 8-byte RAII exclusive lock guard on one slab slot.
///
/// Mirrors `ox-sdk`'s `ExclusiveLock` (1 atomic CAS on acquire, 1 atomic store
/// on drop, zero refcount traffic), while keeping all lock state out of
/// `bytesbuf`.
#[derive(Debug)]
pub(crate) struct BorrowedSlotLock {
    lock: *const AtomicBool,
}

// SAFETY: `lock` points to a `Sync` `AtomicBool` whose lifetime is guaranteed
// by the caller's contract on `SlabRegistry::try_lock_borrowed`.
unsafe impl Send for BorrowedSlotLock {}
// SAFETY: See `Send` impl above.
unsafe impl Sync for BorrowedSlotLock {}

impl Drop for BorrowedSlotLock {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: Caller guaranteed the owning `SlabRegistry` outlives this guard.
        unsafe {
            (*self.lock).store(false, Ordering::Release);
        }
    }
}

/// Safe `'static` RAII exclusive lock guard holding a strong reference to its
/// owning [`SlabRegistry`].
pub(crate) struct OwnedSlotLock<M: Copy + Send + Sync + 'static> {
    registry: Arc<SlabRegistry<M>>,
    slab_index: usize,
    slot_index: usize,
}

impl<M: Copy + Send + Sync + 'static> fmt::Debug for OwnedSlotLock<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnedSlotLock")
            .field("slab_index", &self.slab_index)
            .field("slot_index", &self.slot_index)
            .finish_non_exhaustive()
    }
}

impl<M: Copy + Send + Sync + 'static> Drop for OwnedSlotLock<M> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: `slab_index` was initialized before this guard was created,
        // and `self.registry` keeps the entry alive.
        let entry = unsafe { self.registry.entry_ref(self.slab_index) };
        entry.slot_locks[self.slot_index].store(false, Ordering::Release);
    }
}
