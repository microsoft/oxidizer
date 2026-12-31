// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! OS-committed, address-stable contiguous slab regions and lock-free slot pools.
//!
//! [`PinnedRegion`] reserves and commits a contiguous range of virtual memory
//! directly from the operating system (`VirtualAlloc(MEM_RESERVE | MEM_COMMIT)`
//! on Windows, `mmap` on Unix). The region is never decommitted while live and
//! runs registered [`DeregisterHook`] callbacks in LIFO order **before**
//! releasing the virtual mapping. This makes it directly usable for kernel
//! buffer registration APIs such as Winsock RIO (`RIORegisterBuffer`),
//! Windows 11 `IoRing` (`BuildIoRingRegisterBuffers`), and Linux `io_uring`
//! (`IORING_REGISTER_BUFFERS` / `PBUF_RING`).
//!
//! [`PinnedSlabPool`] partitions a [`PinnedRegion`] into fixed power-of-two
//! slots managed by an ABA-free lock-free atomic bitmap. It implements
//! [`std::alloc::Allocator`] + [`Clone`] + [`Send`] + [`Sync`] + `'static`
//! (falling back to [`Global`] when exhausted or when a request exceeds slot
//! geometry) and also exposes a zero-allocation slot API ([`PinnedSlot`],
//! [`PinnedSlabPool::try_acquire_raw_index`], [`PinnedSlabPool::release_raw_index`])
//! for intrusive kernel-owned buffer rings.

use std::alloc::{AllocError, Allocator, Global, Layout};
#[cfg(test)]
use std::mem::MaybeUninit;
use std::num::NonZeroUsize;
use std::ptr::NonNull;
#[cfg(test)]
use std::slice;
#[cfg(windows)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(windows)]
use std::task::Waker;
use std::{fmt, io};

/// Callback invoked deterministically before a `PinnedRegion` unmaps its
/// underlying OS memory.
pub(crate) type DeregisterHook = Box<dyn FnOnce(NonNull<u8>, usize) + Send + Sync>;

/// Monotonic identifier generator for [`PinnedSlabPool`] instances.
static NEXT_POOL_ID: AtomicU64 = AtomicU64::new(1);

/// Exclusive upper bound on `slot_count` so all indices fit in `u32` (reserving `u32::MAX`).
const MAX_SLOT_COUNT_EXCLUSIVE: usize = u32::MAX as usize;

/// Minimum slot size supported by [`PinnedSlabPool`] (one 4 KiB page).
pub(crate) const MIN_SLOT_SIZE: usize = 4096;

/// OS-committed contiguous virtual memory region with deterministic pre-unmap hooks.
pub(crate) struct PinnedRegion {
    base: NonNull<u8>,
    len: usize,
    hooks: Mutex<Vec<DeregisterHook>>,
}

// SAFETY: `PinnedRegion` owns an exclusive OS virtual memory mapping; its base
// pointer is address-stable and synchronization of hooks uses `Mutex`.
unsafe impl Send for PinnedRegion {}
// SAFETY: Shared references only expose immutable address metadata and
// `Mutex`-synchronized hook registration.
unsafe impl Sync for PinnedRegion {}

impl fmt::Debug for PinnedRegion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinnedRegion")
            .field("base", &self.base)
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

impl PinnedRegion {
    /// Allocates and commits a contiguous OS virtual memory region of at least
    /// `len` bytes, rounded up to the OS page granularity.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::InvalidInput`] if `len == 0` or overflows page
    /// rounding, or the OS error if `VirtualAlloc` / `mmap` fails.
    pub(crate) fn allocate(len: usize) -> io::Result<Self> {
        if len == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "PinnedRegion length must be nonzero"));
        }
        let page = os_page_size();
        let rounded = len
            .checked_add(page - 1)
            .map(|n| n & !(page - 1))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "PinnedRegion length overflow"))?;

        let base = os_alloc_committed(rounded)?;
        Ok(Self {
            base,
            len: rounded,
            hooks: Mutex::new(Vec::new()),
        })
    }

    /// Returns the non-null base address of the committed region.
    #[must_use]
    #[inline]
    pub(crate) const fn base(&self) -> NonNull<u8> {
        self.base
    }

    /// Returns the committed byte length of the region.
    #[must_use]
    #[inline]
    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    /// Returns `(start_addr, end_addr)` as `[start, end)` half-open byte addresses.
    #[cfg(test)]
    #[must_use]
    #[inline]
    pub(crate) fn as_addr_range(&self) -> (usize, usize) {
        let start = self.base.as_ptr().addr();
        (start, start + self.len)
    }

    /// Returns `true` if the byte range `[ptr, ptr + len)` lies completely within
    /// this region.
    #[cfg(test)]
    #[must_use]
    #[inline]
    pub(crate) fn contains(&self, ptr: *const u8, len: usize) -> bool {
        let (start, end) = self.as_addr_range();
        let addr = ptr.addr();
        addr >= start && addr.checked_add(len).is_some_and(|ptr_end| ptr_end <= end)
    }

    /// Returns the byte offset of `ptr` relative to [`Self::base()`], or `None`
    /// if `ptr` lies outside `[base, base + len)`.
    #[cfg(test)]
    #[must_use]
    #[inline]
    pub(crate) fn offset_of(&self, ptr: *const u8) -> Option<usize> {
        let (start, end) = self.as_addr_range();
        let addr = ptr.addr();
        (addr >= start && addr < end).then(|| addr - start)
    }

    /// Registers a callback to execute deterministically before this region's
    /// virtual memory is released back to the OS.
    ///
    /// Hooks run in LIFO order on drop.
    #[cfg(any(test, windows))]
    pub(crate) fn add_deregister_hook(&self, hook: impl FnOnce(NonNull<u8>, usize) + Send + Sync + 'static) {
        let mut guard = self.hooks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.push(Box::new(hook));
    }
}

impl Drop for PinnedRegion {
    fn drop(&mut self) {
        // Run all deregistration hooks in LIFO order BEFORE freeing the OS mapping.
        let hooks = {
            let mut guard = self.hooks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        for hook in hooks.into_iter().rev() {
            hook(self.base, self.len);
        }
        // SAFETY: All deregistration hooks completed and `PinnedRegion` exclusively
        // owns the `[base, base + len)` OS virtual mapping.
        unsafe { os_free_committed(self.base, self.len) };
    }
}

struct PinnedSlabPoolInner {
    id: u64,
    slot_size: usize,
    slot_shift: u32,
    slot_align: usize,
    slot_count: usize,
    base_addr: usize,
    end_addr: usize,
    /// Lock-free free-slot bitmap (`1` = free, `0` = allocated).
    ///
    /// Each slot owns a dedicated bit rather than sharing a freelist head
    /// pointer with a wrapping generation tag, so ABA aliasing is structurally
    /// impossible regardless of operation count or thread preemption length.
    free_bits: Box<[AtomicU64]>,
    /// Starting word hint for multi-word pools (`free_bits.len() > 1`).
    hint: AtomicUsize,
    /// Fast-path flag indicating whether any async tasks are waiting for a free slot.
    #[cfg(windows)]
    has_waiters: AtomicBool,
    /// Async waiters woken when a slot is returned during transient exhaustion.
    #[cfg(windows)]
    waiters: parking_lot::Mutex<smallvec::SmallVec<[Waker; 8]>>,
    /// Declared last so `PinnedRegion` (and its deregister hooks + OS unmap)
    /// drops only after every slot metadata structure is dropped.
    region: PinnedRegion,
}

impl PinnedSlabPoolInner {
    #[inline]
    fn slot_ptr(&self, index: u32) -> NonNull<u8> {
        debug_assert!((index as usize) < self.slot_count);
        let offset = (index as usize) << self.slot_shift;
        // SAFETY: `index < slot_count` guarantees `offset < region.len()`.
        unsafe { self.region.base().add(offset) }
    }

    #[inline]
    fn slot_index_of(&self, ptr: *const u8) -> Option<u32> {
        let addr = ptr.addr();
        (addr >= self.base_addr && addr < self.end_addr).then(|| {
            let index = (addr - self.base_addr) >> self.slot_shift;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "slot_count is validated to be < u32::MAX at construction"
            )]
            {
                index as u32
            }
        })
    }

    #[inline]
    fn pop_slot_index(&self) -> Option<u32> {
        let len = self.free_bits.len();
        let start = if len == 1 {
            0
        } else {
            let h = self.hint.load(Ordering::Relaxed);
            if h < len { h } else { 0 }
        };
        for step in 0..len {
            let word_idx = start + step;
            let word_idx = if word_idx < len { word_idx } else { word_idx - len };
            let word = &self.free_bits[word_idx];
            let mut bits = word.load(Ordering::Acquire);
            while bits != 0 {
                let bit = bits.trailing_zeros();
                let mask = 1u64 << bit;
                let prev = word.fetch_and(!mask, Ordering::Acquire);
                if (prev & mask) != 0 {
                    if len > 1 && word_idx != start {
                        self.hint.store(word_idx, Ordering::Relaxed);
                    }
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "slot_count is validated to be < u32::MAX at construction"
                    )]
                    let index = ((word_idx << 6) | (bit as usize)) as u32;
                    return Some(index);
                }
                bits = prev & !mask;
            }
        }
        None
    }

    #[inline]
    fn push_slot_index(&self, index: u32) {
        debug_assert!((index as usize) < self.slot_count);
        let word_idx = (index as usize) >> 6;
        let mask = 1u64 << (index & 63);
        #[cfg(windows)]
        let prev = self.free_bits[word_idx].fetch_or(mask, Ordering::SeqCst);
        #[cfg(not(windows))]
        let prev = self.free_bits[word_idx].fetch_or(mask, Ordering::Release);
        debug_assert_eq!(prev & mask, 0, "double free of PinnedSlabPool slot {index}");
        if self.free_bits.len() > 1 && prev == 0 {
            self.hint.store(word_idx, Ordering::Relaxed);
        }
        #[cfg(windows)]
        if self.has_waiters.load(Ordering::SeqCst) {
            self.wake_waiters();
        }
    }

    #[cfg(windows)]
    #[cold]
    fn wake_waiters(&self) {
        let to_wake = {
            let mut guard = self.waiters.lock();
            self.has_waiters.store(false, Ordering::Release);
            std::mem::take(&mut *guard)
        };
        for waker in to_wake {
            waker.wake();
        }
    }

    #[cfg(windows)]
    #[cold]
    fn register_waiter(&self, waker: &Waker) {
        let mut guard = self.waiters.lock();
        if !guard.iter().any(|existing| existing.will_wake(waker)) {
            guard.push(waker.clone());
        }
        self.has_waiters.store(true, Ordering::SeqCst);
        // Pair with `push_slot_index`'s `fetch_or(SeqCst)` + `has_waiters.load(SeqCst)` so
        // the caller's subsequent `pop_slot_index` (`Acquire` loads) cannot be ordered
        // before `has_waiters = true` on weakly ordered architectures (e.g. ARM64).
        std::sync::atomic::fence(Ordering::SeqCst);
    }
}

/// Lock-free fixed-slot pool over OS-pinned memory.
///
/// Backed by a single contiguous OS-pinned virtual region. Cloning a `PinnedSlabPool`
/// is a single `Arc::clone` with no extra handle refcount atomics. The underlying
/// OS-pinned memory remains alive and mapped until every `PinnedSlabPool` handle and
/// allocation using this pool has been dropped.
///
/// Implements [`std::alloc::Allocator`]: requests fitting within
/// `slot_size` and `slot_align` are served lock-free from the pinned slab;
/// requests when the pool is exhausted or larger/more-aligned than a slot fall
/// back cleanly to [`Global`].
#[derive(Clone)]
pub struct PinnedSlabPool {
    inner: Arc<PinnedSlabPoolInner>,
}

impl fmt::Debug for PinnedSlabPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinnedSlabPool")
            .field("id", &self.inner.id)
            .field("base", &self.inner.region.base())
            .field("slot_size", &self.inner.slot_size)
            .field("slot_count", &self.inner.slot_count)
            .finish()
    }
}

impl PinnedSlabPool {
    /// Creates a pinned slab pool with fixed-size slots.
    ///
    /// Allocates `slot_count` contiguous slots of `slot_size` bytes.
    /// `slot_size` must be a power of two at least 4096 bytes,
    /// and `slot_count` must be in `1..u32::MAX as usize`.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::InvalidInput`] for invalid geometry, or an OS
    /// allocation error if virtual memory allocation fails.
    pub fn new(slot_size: usize, slot_count: usize) -> io::Result<Self> {
        if !slot_size.is_power_of_two() || slot_size < MIN_SLOT_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "slot_size must be a power of two >= 4096",
            ));
        }
        if slot_count == 0 || slot_count >= MAX_SLOT_COUNT_EXCLUSIVE {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "slot_count must be in 1..u32::MAX"));
        }
        let total_len = slot_size
            .checked_mul(slot_count)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "PinnedSlabPool total size overflow"))?;

        let region = PinnedRegion::allocate(total_len)?;
        let base_addr = region.base().as_ptr().addr();
        let end_addr = base_addr + total_len;
        // Effective alignment guaranteed for every slot base pointer.
        let base_align = 1usize << base_addr.trailing_zeros();
        let slot_align = slot_size.min(base_align);

        // Initialize the free-slot bitmap: bits `0..slot_count` start set (`1` = free),
        // and any unused tail bits in the final word remain `0` forever.
        let word_count = slot_count.div_ceil(64);
        let full_words = slot_count / 64;
        let rem = slot_count % 64;
        let free_bits: Box<[AtomicU64]> = (0..word_count)
            .map(|w| {
                let mask = if w < full_words { u64::MAX } else { (1u64 << rem) - 1 };
                AtomicU64::new(mask)
            })
            .collect();

        let id = NEXT_POOL_ID.fetch_add(1, Ordering::Relaxed);
        Ok(Self {
            inner: Arc::new(PinnedSlabPoolInner {
                id,
                slot_size,
                slot_shift: slot_size.trailing_zeros(),
                slot_align,
                slot_count,
                base_addr,
                end_addr,
                free_bits,
                hint: AtomicUsize::new(0),
                #[cfg(windows)]
                has_waiters: AtomicBool::new(false),
                #[cfg(windows)]
                waiters: parking_lot::Mutex::new(smallvec::SmallVec::new()),
                region,
            }),
        })
    }

    /// Registers a task waker to be notified when the next slot is returned to this pool.
    #[cfg(windows)]
    #[inline]
    pub(crate) fn register_waiter(&self, waker: &Waker) {
        self.inner.register_waiter(waker);
    }

    /// Returns the current Arty worker's registered TX [`PinnedSlabPool`].
    ///
    /// Each Arty worker owns separate kernel RX and application TX slab pools registered
    /// in the same slab registry, so draining this TX pool never starves kernel receives
    /// while buffers allocated from either pool remain zero-copy on registered transports
    /// owned by this worker.
    ///
    /// Returns `Ok(None)` when the active platform/worker does not manage a worker
    /// slab pool. Prefer [`Write::tx_allocator`](bytesbuf_io::Write::tx_allocator) when
    /// you already have an endpoint handle so non-pooled backends (such as Readiness)
    /// automatically return `BufferAllocator::global()`.
    pub fn for_worker(cx: &arty::task::Context) -> io::Result<Option<Self>> {
        #[cfg(windows)]
        {
            let win = crate::arch::windows::windows_context(cx)?;
            Ok(Some(win.shared()?.tx_pool.clone()))
        }
        #[cfg(target_os = "linux")]
        {
            let lin = crate::arch::linux::linux_context(cx)?;
            Ok(lin.tx_pool())
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let _ = cx;
            Ok(None)
        }
    }

    /// Unique process-wide identifier for this slab pool.
    #[must_use]
    #[inline]
    pub fn id(&self) -> u64 {
        self.inner.id
    }

    /// Underlying contiguous OS-committed region.
    #[cfg(windows)]
    #[must_use]
    #[inline]
    pub(crate) fn region(&self) -> &PinnedRegion {
        &self.inner.region
    }

    /// Base pointer of the underlying pinned region.
    #[must_use]
    #[inline]
    pub(crate) fn base(&self) -> NonNull<u8> {
        self.inner.region.base()
    }

    /// Total byte length covered by all slots in the pool.
    #[must_use]
    #[inline]
    pub fn len(&self) -> usize {
        self.inner.end_addr - self.inner.base_addr
    }

    /// Always `false` since a pool always has at least one slot.
    #[must_use]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Fixed byte size of each slot.
    #[must_use]
    #[inline]
    pub fn slot_size(&self) -> usize {
        self.inner.slot_size
    }

    /// Guaranteed alignment of every slot's base address.
    #[must_use]
    #[inline]
    pub fn slot_align(&self) -> usize {
        self.inner.slot_align
    }

    /// Total number of slots in the pool.
    #[must_use]
    #[inline]
    pub fn slot_count(&self) -> usize {
        self.inner.slot_count
    }

    /// Returns the base pointer of slot `index`.
    #[must_use]
    #[inline]
    pub(crate) fn slot_ptr(&self, index: u32) -> NonNull<u8> {
        assert!((index as usize) < self.inner.slot_count, "slot index out of bounds");
        self.inner.slot_ptr(index)
    }

    /// Returns the slot index containing `ptr`, or `None` if `ptr` is outside this pool.
    #[cfg(test)]
    #[must_use]
    #[inline]
    pub(crate) fn slot_index_of(&self, ptr: *const u8) -> Option<u32> {
        self.inner.slot_index_of(ptr)
    }

    /// Acquires one exclusive [`PinnedSlot`] lock-free, or returns `None` if the
    /// pool is currently exhausted.
    #[cfg(test)]
    #[must_use]
    #[inline]
    pub(crate) fn try_acquire_slot(&self) -> Option<PinnedSlot> {
        let index = self.inner.pop_slot_index()?;
        Some(PinnedSlot { pool: self.clone(), index })
    }

    /// Acquires one raw slot index lock-free without allocating or cloning an `Arc`.
    #[must_use]
    #[inline]
    pub(crate) fn try_acquire_raw_index(&self) -> Option<u32> {
        self.inner.pop_slot_index()
    }

    /// Returns a previously acquired raw slot index back to the lock-free freelist.
    ///
    /// # Safety
    ///
    /// `index` must have been acquired from this exact pool, must not be
    /// aliased by any live reference or in-flight DMA operation, and must be
    /// released at most once per acquisition.
    #[inline]
    pub(crate) unsafe fn release_raw_index(&self, index: u32) {
        self.inner.push_slot_index(index);
    }

    #[inline]
    fn allocate_from_slab_or_global(&self, layout: Layout, zeroed: bool) -> Result<NonNull<[u8]>, AllocError> {
        if layout.size() == 0 {
            let align = NonZeroUsize::new(layout.align()).expect("Layout alignment is always nonzero");
            return Ok(NonNull::slice_from_raw_parts(NonNull::without_provenance(align), 0));
        }
        if layout.size() <= self.inner.slot_size
            && layout.align() <= self.inner.slot_align
            && let Some(index) = self.inner.pop_slot_index()
        {
            let ptr = self.inner.slot_ptr(index);
            if zeroed {
                // SAFETY: The popped slot is exclusively owned and has `slot_size` writable bytes;
                // zero the entire returned slice so recycled bytes are never exposed.
                unsafe { ptr.as_ptr().write_bytes(0, self.inner.slot_size) };
            }
            return Ok(NonNull::slice_from_raw_parts(ptr, self.inner.slot_size));
        }
        if zeroed {
            Global.allocate_zeroed(layout)
        } else {
            Global.allocate(layout)
        }
    }
}

// SAFETY: Every popped slot is exclusively owned, aligned to at least `slot_align`,
// and sized `slot_size`. Fallback allocations delegate directly to `Global`.
// `deallocate` distinguishes slab slots from `Global` allocations in O(1) via
// address range check against `[base_addr, end_addr)`, which can never overlap
// `Global` allocations while the `PinnedRegion` is live.
unsafe impl Allocator for PinnedSlabPool {
    #[inline]
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        self.allocate_from_slab_or_global(layout, false)
    }

    #[inline]
    fn allocate_zeroed(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        self.allocate_from_slab_or_global(layout, true)
    }

    #[inline]
    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        if layout.size() == 0 {
            return;
        }
        if let Some(index) = self.inner.slot_index_of(ptr.as_ptr()) {
            self.inner.push_slot_index(index);
        } else {
            // SAFETY: `ptr` is outside our exclusive OS mapping, so it came from `Global`.
            unsafe { Global.deallocate(ptr, layout) };
        }
    }

    #[inline]
    unsafe fn grow(&self, ptr: NonNull<u8>, old_layout: Layout, new_layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        debug_assert!(new_layout.size() >= old_layout.size());
        if old_layout.size() == 0 {
            return self.allocate(new_layout);
        }
        if self.inner.slot_index_of(ptr.as_ptr()).is_some() {
            if new_layout.size() <= self.inner.slot_size && new_layout.align() <= self.inner.slot_align {
                return Ok(NonNull::slice_from_raw_parts(ptr, self.inner.slot_size));
            }
            let new_ptr = self.allocate(new_layout)?;
            // SAFETY: Disjoint live blocks; copy `old_layout.size()` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(ptr.as_ptr(), new_ptr.as_ptr().cast::<u8>(), old_layout.size());
            }
            // SAFETY: Old slot belongs to this pool and is no longer referenced.
            unsafe { self.deallocate(ptr, old_layout) };
            return Ok(new_ptr);
        }
        // SAFETY: `ptr` came from `Global`.
        unsafe { Global.grow(ptr, old_layout, new_layout) }
    }

    #[inline]
    unsafe fn grow_zeroed(&self, ptr: NonNull<u8>, old_layout: Layout, new_layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        debug_assert!(new_layout.size() >= old_layout.size());
        if old_layout.size() == 0 {
            return self.allocate_zeroed(new_layout);
        }
        // SAFETY: Caller upholds `Allocator::grow_zeroed` preconditions.
        let new_ptr = unsafe { self.grow(ptr, old_layout, new_layout) }?;
        let extra = new_ptr.len() - old_layout.size();
        if extra > 0 {
            // SAFETY: `old_layout.size() <= new_ptr.len()` stays within the returned allocation.
            let tail = unsafe { new_ptr.as_ptr().cast::<u8>().add(old_layout.size()) };
            // SAFETY: `tail` owns `extra` writable bytes within `new_ptr`.
            unsafe { tail.write_bytes(0, extra) };
        }
        Ok(new_ptr)
    }

    #[inline]
    unsafe fn shrink(&self, ptr: NonNull<u8>, old_layout: Layout, new_layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        debug_assert!(new_layout.size() <= old_layout.size());
        if new_layout.size() == 0 {
            if old_layout.size() != 0 {
                // SAFETY: Caller transfers live old allocation.
                unsafe { self.deallocate(ptr, old_layout) };
            }
            let align = NonZeroUsize::new(new_layout.align()).expect("Layout alignment is always nonzero");
            return Ok(NonNull::slice_from_raw_parts(NonNull::without_provenance(align), 0));
        }
        if self.inner.slot_index_of(ptr.as_ptr()).is_some() {
            if new_layout.align() <= self.inner.slot_align {
                return Ok(NonNull::slice_from_raw_parts(ptr, self.inner.slot_size));
            }
            let new_ptr = self.allocate(new_layout)?;
            // SAFETY: Disjoint live blocks; copy `new_layout.size()` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(ptr.as_ptr(), new_ptr.as_ptr().cast::<u8>(), new_layout.size());
            }
            // SAFETY: Old slot belongs to this pool.
            unsafe { self.deallocate(ptr, old_layout) };
            return Ok(new_ptr);
        }
        // SAFETY: `ptr` came from `Global`.
        unsafe { Global.shrink(ptr, old_layout, new_layout) }
    }
}

/// Exclusively owned slot checked out from a [`PinnedSlabPool`].
///
/// Automatically returns the slot to the pool's lock-free freelist on drop.
#[cfg(test)]
pub(crate) struct PinnedSlot {
    pool: PinnedSlabPool,
    index: u32,
}

#[cfg(test)]
// SAFETY: `PinnedSlot` uniquely owns its slot memory and holds an `Arc`-backed `PinnedSlabPool`.
unsafe impl Send for PinnedSlot {}
#[cfg(test)]
// SAFETY: Shared references do not allow mutating the slot contents.
unsafe impl Sync for PinnedSlot {}

#[cfg(test)]
impl fmt::Debug for PinnedSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinnedSlot")
            .field("pool_id", &self.pool.id())
            .field("index", &self.index)
            .field("ptr", &self.as_non_null())
            .field("len", &self.len())
            .finish()
    }
}

#[cfg(test)]
impl PinnedSlot {
    /// Byte length of this slot.
    #[must_use]
    #[inline]
    fn len(&self) -> usize {
        self.pool.slot_size()
    }

    /// Non-null base pointer to the slot's memory.
    #[must_use]
    #[inline]
    fn as_non_null(&self) -> NonNull<u8> {
        self.pool.inner.slot_ptr(self.index)
    }

    /// Mutable raw pointer to the slot's memory.
    #[must_use]
    #[inline]
    fn as_mut_ptr(&self) -> *mut u8 {
        self.as_non_null().as_ptr()
    }

    /// Mutable uninitialized byte slice view over the slot.
    #[must_use]
    #[inline]
    fn as_slice_mut(&mut self) -> &mut [MaybeUninit<u8>] {
        // SAFETY: `&mut self` grants exclusive access to the entire `slot_size` region.
        unsafe { slice::from_raw_parts_mut(self.as_mut_ptr().cast::<MaybeUninit<u8>>(), self.len()) }
    }
}

#[cfg(test)]
impl Drop for PinnedSlot {
    fn drop(&mut self) {
        self.pool.inner.push_slot_index(self.index);
    }
}

#[cfg(miri)]
fn os_page_size() -> usize {
    4096
}

#[cfg(miri)]
fn os_alloc_committed(len: usize) -> io::Result<NonNull<u8>> {
    let layout = Layout::from_size_align(len, 4096).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    Global
        .allocate_zeroed(layout)
        .map(NonNull::cast::<u8>)
        .map_err(|_| io::Error::new(io::ErrorKind::OutOfMemory, "miri slab allocation failed"))
}

#[cfg(miri)]
unsafe fn os_free_committed(base: NonNull<u8>, len: usize) {
    let layout = Layout::from_size_align(len, 4096).expect("valid page-aligned layout");
    // SAFETY: `base` came from `Global::allocate_zeroed(layout)` in `os_alloc_committed`.
    unsafe { Global.deallocate(base, layout) };
}

#[cfg(all(windows, not(miri)))]
fn os_page_size() -> usize {
    4096
}

#[cfg(all(windows, not(miri)))]
fn os_alloc_committed(len: usize) -> io::Result<NonNull<u8>> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};

    // SAFETY: Null address asks the OS for a fresh committed mapping of `len` bytes.
    let ptr = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
    NonNull::new(ptr.cast::<u8>()).ok_or_else(io::Error::last_os_error)
}

#[cfg(all(windows, not(miri)))]
unsafe fn os_free_committed(base: NonNull<u8>, _len: usize) {
    use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};

    // SAFETY: `base` came from `VirtualAlloc(..., MEM_RESERVE | MEM_COMMIT, ...)` and is no longer referenced.
    let ok = unsafe { VirtualFree(base.as_ptr().cast(), 0, MEM_RELEASE) };
    debug_assert_ne!(ok, 0, "VirtualFree(MEM_RELEASE) failed");
}

#[cfg(all(unix, not(miri)))]
fn os_page_size() -> usize {
    // SAFETY: `sysconf(_SC_PAGESIZE)` has no preconditions.
    let sz = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    usize::try_from(sz).unwrap_or(4096).max(4096)
}

#[cfg(all(unix, not(miri)))]
fn os_alloc_committed(len: usize) -> io::Result<NonNull<u8>> {
    // SAFETY: Anonymous private read-write mapping with kernel-selected address.
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    NonNull::new(ptr.cast::<u8>()).ok_or_else(|| io::Error::other("mmap returned null"))
}

#[cfg(all(unix, not(miri)))]
unsafe fn os_free_committed(base: NonNull<u8>, len: usize) {
    // SAFETY: `[base, base + len)` came from `mmap` and is no longer referenced.
    let rc = unsafe { libc::munmap(base.as_ptr().cast(), len) };
    debug_assert_eq!(rc, 0, "munmap failed");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocate_zeroed_clears_entire_returned_recycled_slot() {
        let pool = PinnedSlabPool::new(4096, 1).unwrap();
        let small = Layout::from_size_align(16, 16).unwrap();

        // Dirty all 4096 bytes of the sole slot and return it to the pool.
        let dirty = pool.allocate(small).unwrap();
        assert_eq!(dirty.len(), 4096);
        // SAFETY: Exclusive owner of the 4096-byte slot.
        unsafe {
            dirty.cast::<u8>().as_ptr().write_bytes(0xEE, 4096);
        }
        // SAFETY: Matches `pool.allocate(small)`.
        unsafe {
            pool.deallocate(dirty.cast::<u8>(), small);
        }

        // `allocate_zeroed(16)` returns the full 4096-byte slice and must zero EVERY returned byte.
        let zeroed = pool.allocate_zeroed(small).unwrap();
        assert_eq!(zeroed.len(), 4096);
        // SAFETY: `zeroed` is uniquely owned and initialized across all 4096 bytes.
        let bytes = unsafe { slice::from_raw_parts(zeroed.cast::<u8>().as_ptr(), zeroed.len()) };
        assert!(bytes.iter().all(|&b| b == 0));

        // Dirty bytes 16..4096, then `grow_zeroed(16 -> 32)` in-place; the entire returned
        // 4096-byte slice tail (16..4096) must be zeroed while preserving 0..16.
        // SAFETY: Exclusive owner of the 4096-byte slot.
        let slot_mut = unsafe { slice::from_raw_parts_mut(zeroed.cast::<u8>().as_ptr(), zeroed.len()) };
        slot_mut[..16].fill(0x55);
        slot_mut[16..].fill(0xCC);
        let bigger = Layout::from_size_align(32, 16).unwrap();
        // SAFETY: Valid live allocation from `pool` with `small` layout growing to `bigger`.
        let grown = unsafe { pool.grow_zeroed(zeroed.cast::<u8>(), small, bigger).unwrap() };
        assert_eq!(grown.len(), 4096);
        // SAFETY: `grown` is uniquely owned and initialized across all 4096 bytes.
        let grown_bytes = unsafe { slice::from_raw_parts(grown.cast::<u8>().as_ptr(), grown.len()) };
        assert!(grown_bytes[..16].iter().all(|&b| b == 0x55));
        assert!(grown_bytes[16..].iter().all(|&b| b == 0));
        // SAFETY: Matches `grow_zeroed(..., bigger)`.
        unsafe { pool.deallocate(grown.cast::<u8>(), bigger) };
    }

    #[test]
    fn pinned_region_runs_hooks_lifo_before_unmap() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let region = PinnedRegion::allocate(8192).unwrap();
        let base = region.base();
        let len = region.len();
        assert!(len >= 8192);
        assert!(region.contains(base.as_ptr(), len));
        assert_eq!(region.offset_of(base.as_ptr()), Some(0));

        // Write a sentinel byte to verify the mapping is still readable inside hooks.
        // SAFETY: `base` owns at least 8192 committed writable bytes.
        unsafe { base.as_ptr().write(0xAB) };

        let o1 = Arc::clone(&order);
        region.add_deregister_hook(move |ptr, n| {
            // SAFETY: Hook runs before `VirtualFree`/`munmap`.
            assert_eq!(unsafe { ptr.as_ptr().read() }, 0xAB);
            assert_eq!(n, len);
            o1.lock().unwrap().push(1);
        });
        let o2 = Arc::clone(&order);
        region.add_deregister_hook(move |ptr, _| {
            // SAFETY: Hook runs before `VirtualFree`/`munmap`.
            assert_eq!(unsafe { ptr.as_ptr().read() }, 0xAB);
            o2.lock().unwrap().push(2);
        });
        drop(region);
        assert_eq!(*order.lock().unwrap(), vec![2, 1]);
    }

    #[test]
    fn pinned_slab_pool_allocator_and_fallback() {
        let pool = PinnedSlabPool::new(4096, 2).unwrap();
        let layout = Layout::from_size_align(4096, 4096).unwrap();

        let p1 = pool.allocate(layout).unwrap();
        let p2 = pool.allocate(layout).unwrap();
        assert!(pool.slot_index_of(p1.as_ptr().cast::<u8>()).is_some());
        assert!(pool.slot_index_of(p2.as_ptr().cast::<u8>()).is_some());
        assert_ne!(p1.as_ptr().cast::<u8>(), p2.as_ptr().cast::<u8>());

        // Pool exhausted -> falls back to Global cleanly.
        let p3 = pool.allocate(layout).unwrap();
        assert!(pool.slot_index_of(p3.as_ptr().cast::<u8>()).is_none());

        // Oversized -> falls back to Global cleanly.
        let big_layout = Layout::from_size_align(16384, 16).unwrap();
        let big = pool.allocate(big_layout).unwrap();
        assert!(pool.slot_index_of(big.as_ptr().cast::<u8>()).is_none());

        // SAFETY: `p1` came from `pool.allocate(layout)`.
        unsafe { pool.deallocate(p1.cast(), layout) };
        // SAFETY: `p2` came from `pool.allocate(layout)`.
        unsafe { pool.deallocate(p2.cast(), layout) };
        // SAFETY: `p3` came from `pool.allocate(layout)`.
        unsafe { pool.deallocate(p3.cast(), layout) };
        // SAFETY: `big` came from `pool.allocate(big_layout)`.
        unsafe { pool.deallocate(big.cast(), big_layout) };

        // Slots are recycled after deallocation.
        let p4 = pool.allocate(layout).unwrap();
        assert!(pool.slot_index_of(p4.as_ptr().cast::<u8>()).is_some());
        // SAFETY: `p4` came from `pool.allocate(layout)`.
        unsafe { pool.deallocate(p4.cast(), layout) };
    }

    #[test]
    fn pinned_slab_pool_multithreaded_stress() {
        let pool = PinnedSlabPool::new(4096, 32).unwrap();
        let ops = Arc::new(AtomicUsize::new(0));
        let iterations = if cfg!(miri) { 64 } else { 2000 };
        std::thread::scope(|s| {
            for t in 0..4u8 {
                let p = pool.clone();
                let ops = Arc::clone(&ops);
                s.spawn(move || {
                    for _ in 0..iterations {
                        if let Some(mut slot) = p.try_acquire_slot() {
                            slot.as_slice_mut()[0].write(t);
                            ops.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        assert!(ops.load(Ordering::Relaxed) > 0);
        // All 32 slots must be back in the freelist.
        let mut slots = Vec::new();
        while let Some(slot) = pool.try_acquire_slot() {
            slots.push(slot);
        }
        assert_eq!(slots.len(), 32);
    }

    #[test]
    fn pinned_slab_pool_stale_observation_cannot_alias_live_slots() {
        let pool = PinnedSlabPool::new(4096, 3).unwrap();

        // Thread 1 observes the initial free state (A=0, B=1, C=2) and pauses right before
        // claiming A=0.
        let observed = pool.inner.free_bits[0].load(Ordering::Acquire);
        assert_eq!(observed, 0b111);
        let slot_a_bit = observed.trailing_zeros();
        let slot_a_mask = 1u64 << slot_a_bit;
        assert_eq!(slot_a_bit, 0);

        // Meanwhile Thread 2 checks out A, B, and C, returns A, and repeatedly pops/pushes A
        // while keeping B and C live and owned (the classic Treiber ABA wraparound interleaving).
        let a = pool.try_acquire_slot().unwrap();
        let mut b = pool.try_acquire_slot().unwrap();
        let mut c = pool.try_acquire_slot().unwrap();
        assert_eq!((a.index, b.index, c.index), (0, 1, 2));
        assert!(pool.try_acquire_slot().is_none());
        b.as_slice_mut()[0].write(0xBB);
        c.as_slice_mut()[0].write(0xCC);
        drop(a);

        let churn_iters = if cfg!(miri) { 32 } else { 1024 };
        for _ in 0..churn_iters {
            let reacquired_a = pool.try_acquire_slot().unwrap();
            assert_eq!(reacquired_a.index, 0);
            drop(reacquired_a);
        }

        // Case 1: Thread 2 currently owns A, B, and C; Thread 1 resumes its stale claim on A.
        let held_a = pool.try_acquire_slot().unwrap();
        assert_eq!(held_a.index, 0);
        let prev_while_held = pool.inner.free_bits[0].fetch_and(!slot_a_mask, Ordering::Acquire);
        assert_eq!(prev_while_held & slot_a_mask, 0);
        assert_eq!(pool.inner.free_bits[0].load(Ordering::Acquire), 0);
        assert!(pool.try_acquire_slot().is_none());

        // Case 2: Thread 2 returns A while B and C remain live; Thread 1's resumed claim takes
        // ONLY A and never publishes still-allocated B or C as free.
        drop(held_a);
        let prev_after_return = pool.inner.free_bits[0].fetch_and(!slot_a_mask, Ordering::Acquire);
        assert_ne!(prev_after_return & slot_a_mask, 0);
        assert_eq!(pool.inner.free_bits[0].load(Ordering::Acquire), 0);
        assert!(pool.try_acquire_slot().is_none());

        // SAFETY: Thread 1 exclusively claimed slot `slot_a_bit` via `fetch_and` above.
        unsafe {
            pool.release_raw_index(slot_a_bit);
        }
        drop(b);
        drop(c);

        // All 3 unique slots must be recoverable with no duplicates.
        let mut recovered = Vec::new();
        while let Some(slot) = pool.try_acquire_slot() {
            recovered.push(slot);
        }
        let mut indices: Vec<u32> = recovered.iter().map(|s| s.index).collect();
        indices.sort_unstable();
        assert_eq!(indices, vec![0, 1, 2]);
    }

    #[test]
    fn pinned_slab_pool_multi_word_bitmap_tracks_partial_tail_and_hint() {
        let count = if cfg!(miri) { 66 } else { 130 };
        let pool = PinnedSlabPool::new(4096, count).unwrap();
        assert_eq!(pool.inner.free_bits.len(), count.div_ceil(64));

        // Every slot `0..count` must be acquired exactly once; unused high bits in the final
        // partial word must never be handed out.
        let mut slots = Vec::with_capacity(count);
        for _ in 0..count {
            slots.push(pool.try_acquire_slot().unwrap());
        }
        assert!(pool.try_acquire_slot().is_none());

        let mut indices: Vec<usize> = slots.iter().map(|s| s.index as usize).collect();
        indices.sort_unstable();
        assert_eq!(indices, (0..count).collect::<Vec<_>>());

        // Release only the final slot (in the partial tail word) while earlier words remain full,
        // exercising the `prev == 0` hint jump and wraparound scan.
        let tail_slot = slots.pop().unwrap();
        let tail_index = tail_slot.index;
        drop(tail_slot);
        let reacquired = pool.try_acquire_slot().unwrap();
        assert_eq!(reacquired.index, tail_index);
        assert!(pool.try_acquire_slot().is_none());

        slots.push(reacquired);
        drop(slots);

        let mut all_again = Vec::with_capacity(count);
        while let Some(slot) = pool.try_acquire_slot() {
            all_again.push(slot);
        }
        assert_eq!(all_again.len(), count);
    }
}
