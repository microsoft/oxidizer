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
//! slots managed by an ABA-safe tagged lock-free Treiber stack. It implements
//! [`std::alloc::Allocator`] + [`Clone`] + [`Send`] + [`Sync`] + `'static`
//! (falling back to [`Global`] when exhausted or when a request exceeds slot
//! geometry) and also exposes a zero-allocation slot API ([`PinnedSlot`],
//! [`PinnedSlabPool::try_acquire_raw_index`], [`PinnedSlabPool::release_raw_index`])
//! for intrusive kernel-owned buffer rings.

use std::alloc::{AllocError, Allocator, Global, Layout};
use std::fmt;
use std::io;
use std::mem::MaybeUninit;
use std::num::NonZeroUsize;
use std::ptr::NonNull;
use std::slice;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Callback invoked deterministically before a [`PinnedRegion`] unmaps its
/// underlying OS memory.
pub type DeregisterHook = Box<dyn FnOnce(NonNull<u8>, usize) + Send + Sync>;

/// Monotonic identifier generator for [`PinnedSlabPool`] instances.
static NEXT_POOL_ID: AtomicU64 = AtomicU64::new(1);

/// Sentinel index for an empty lock-free Treiber freelist.
const EMPTY_SLOT: u32 = u32::MAX;

/// Minimum slot size supported by [`PinnedSlabPool`] (one 4 KiB page).
pub const MIN_SLOT_SIZE: usize = 4096;

/// OS-committed contiguous virtual memory region with deterministic pre-unmap hooks.
///
/// The backing pages remain committed for the entire lifetime of the region so
/// kernel registrations (RIO, `IoRing`, `io_uring`) never observe decommitted
/// pages. All registered [`DeregisterHook`] callbacks execute in reverse
/// registration order (LIFO) before `VirtualFree`/`munmap`.
pub struct PinnedRegion {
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
    pub fn allocate(len: usize) -> io::Result<Self> {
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
    pub const fn base(&self) -> NonNull<u8> {
        self.base
    }

    /// Returns the committed byte length of the region.
    #[must_use]
    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Always returns `false` because a [`PinnedRegion`] is always nonzero in size.
    #[must_use]
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns `(start_addr, end_addr)` as `[start, end)` half-open byte addresses.
    #[must_use]
    #[inline]
    pub fn as_addr_range(&self) -> (usize, usize) {
        let start = self.base.as_ptr().addr();
        (start, start + self.len)
    }

    /// Returns `true` if the byte range `[ptr, ptr + len)` lies completely within
    /// this region.
    #[must_use]
    #[inline]
    pub fn contains(&self, ptr: *const u8, len: usize) -> bool {
        let (start, end) = self.as_addr_range();
        let addr = ptr.addr();
        addr >= start && addr.checked_add(len).is_some_and(|ptr_end| ptr_end <= end)
    }

    /// Returns the byte offset of `ptr` relative to [`Self::base()`], or `None`
    /// if `ptr` lies outside `[base, base + len)`.
    #[must_use]
    #[inline]
    pub fn offset_of(&self, ptr: *const u8) -> Option<usize> {
        let (start, end) = self.as_addr_range();
        let addr = ptr.addr();
        (addr >= start && addr < end).then(|| addr - start)
    }

    /// Registers a callback to execute deterministically before this region's
    /// virtual memory is released back to the OS.
    ///
    /// Hooks run in LIFO order on drop.
    pub fn add_deregister_hook(&self, hook: impl FnOnce(NonNull<u8>, usize) + Send + Sync + 'static) {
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
    /// ABA-safe tagged Treiber stack head: `(tag: u32) << 32 | (index: u32)`.
    head: AtomicU64,
    /// Out-of-band next-slot links so free-list links never touch slot memory.
    next: Box<[AtomicU32]>,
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
        let mut head = self.head.load(Ordering::Acquire);
        loop {
            #[expect(clippy::cast_possible_truncation, reason = "low 32 bits store slot index")]
            let index = head as u32;
            if index == EMPTY_SLOT {
                return None;
            }
            let tag = (head >> 32) as u32;
            let next_idx = self.next[index as usize].load(Ordering::Relaxed);
            let new_head = (u64::from(tag.wrapping_add(1)) << 32) | u64::from(next_idx);
            match self
                .head
                .compare_exchange_weak(head, new_head, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return Some(index),
                Err(actual) => head = actual,
            }
        }
    }

    #[inline]
    fn push_slot_index(&self, index: u32) {
        debug_assert!((index as usize) < self.slot_count);
        let mut head = self.head.load(Ordering::Relaxed);
        loop {
            #[expect(clippy::cast_possible_truncation, reason = "low 32 bits store old head index")]
            let old_idx = head as u32;
            let tag = (head >> 32) as u32;
            self.next[index as usize].store(old_idx, Ordering::Relaxed);
            let new_head = (u64::from(tag.wrapping_add(1)) << 32) | u64::from(index);
            match self
                .head
                .compare_exchange_weak(head, new_head, Ordering::Release, Ordering::Relaxed)
            {
                Ok(_) => return,
                Err(actual) => head = actual,
            }
        }
    }
}

/// Lock-free fixed-slot pool backed by a single contiguous [`PinnedRegion`].
///
/// Cloning a `PinnedSlabPool` is a single `Arc::clone` with no extra handle
/// refcount atomics. The underlying [`PinnedRegion`] remains alive and mapped
/// until every `PinnedSlabPool` handle, [`PinnedSlot`], and allocation using
/// this pool has been dropped.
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
    /// Creates a new pinned slab pool with `slot_count` slots of `slot_size` bytes.
    ///
    /// `slot_size` must be a power of two at least [`MIN_SLOT_SIZE`] (4 KiB),
    /// and `slot_count` must be in `1..u32::MAX as usize`.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::InvalidInput`] for invalid geometry, or an OS
    /// allocation error if [`PinnedRegion::allocate`] fails.
    pub fn new(slot_size: usize, slot_count: usize) -> io::Result<Self> {
        if !slot_size.is_power_of_two() || slot_size < MIN_SLOT_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "slot_size must be a power of two >= 4096",
            ));
        }
        if slot_count == 0 || slot_count >= EMPTY_SLOT as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "slot_count must be in 1..u32::MAX",
            ));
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

        // Initialize the freelist: 0 -> 1 -> ... -> slot_count - 1 -> EMPTY_SLOT.
        let next: Box<[AtomicU32]> = (0..slot_count)
            .map(|i| {
                #[expect(clippy::cast_possible_truncation, reason = "slot_count < u32::MAX")]
                let next_idx = if i + 1 < slot_count { (i + 1) as u32 } else { EMPTY_SLOT };
                AtomicU32::new(next_idx)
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
                head: AtomicU64::new(0),
                next,
                region,
            }),
        })
    }

    /// Unique process-wide identifier for this slab pool.
    #[must_use]
    #[inline]
    pub fn id(&self) -> u64 {
        self.inner.id
    }

    /// Underlying contiguous OS-committed region.
    #[must_use]
    #[inline]
    pub fn region(&self) -> &PinnedRegion {
        &self.inner.region
    }

    /// Base pointer of the underlying pinned region.
    #[must_use]
    #[inline]
    pub fn base(&self) -> NonNull<u8> {
        self.inner.region.base()
    }

    /// Total byte length covered by all slots in the pool (`slot_size * slot_count`).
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
    ///
    /// # Panics
    ///
    /// Panics if `index as usize >= self.slot_count()`.
    #[must_use]
    #[inline]
    pub fn slot_ptr(&self, index: u32) -> NonNull<u8> {
        assert!((index as usize) < self.inner.slot_count, "slot index out of bounds");
        self.inner.slot_ptr(index)
    }

    /// Returns the slot index containing `ptr`, or `None` if `ptr` is outside this pool.
    #[must_use]
    #[inline]
    pub fn slot_index_of(&self, ptr: *const u8) -> Option<u32> {
        self.inner.slot_index_of(ptr)
    }

    /// Registers a deregistration hook to run before the underlying region is unmapped.
    pub fn add_deregister_hook(&self, hook: impl FnOnce(NonNull<u8>, usize) + Send + Sync + 'static) {
        self.inner.region.add_deregister_hook(hook);
    }

    /// Acquires one exclusive [`PinnedSlot`] lock-free, or returns `None` if the
    /// pool is currently exhausted.
    #[must_use]
    #[inline]
    pub fn try_acquire_slot(&self) -> Option<PinnedSlot> {
        let index = self.inner.pop_slot_index()?;
        Some(PinnedSlot {
            pool: self.clone(),
            index,
        })
    }

    /// Acquires one raw slot index lock-free without allocating or cloning an `Arc`.
    ///
    /// Intended for intrusive buffer rings (`RawBlockHeader`) that already keep
    /// the [`PinnedSlabPool`] alive through a parent owner. Every acquired index
    /// must be returned exactly once via [`Self::release_raw_index`].
    #[must_use]
    #[inline]
    pub fn try_acquire_raw_index(&self) -> Option<u32> {
        self.inner.pop_slot_index()
    }

    /// Returns a previously acquired raw slot index back to the lock-free freelist.
    ///
    /// # Safety
    ///
    /// `index` must have been acquired from this exact pool (via
    /// [`Self::try_acquire_raw_index`] or [`PinnedSlot::into_raw`]), must not be
    /// aliased by any live reference or in-flight DMA operation, and must be
    /// released at most once per acquisition.
    #[inline]
    pub unsafe fn release_raw_index(&self, index: u32) {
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
                // SAFETY: The popped slot is exclusively owned and has `slot_size >= layout.size()` writable bytes.
                unsafe { ptr.as_ptr().write_bytes(0, layout.size()) };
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
        let extra = new_layout.size() - old_layout.size();
        if extra > 0 {
            // SAFETY: `old_layout.size() <= new_layout.size()` stays within the allocation.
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
pub struct PinnedSlot {
    pool: PinnedSlabPool,
    index: u32,
}

// SAFETY: `PinnedSlot` uniquely owns its slot memory and holds an `Arc`-backed `PinnedSlabPool`.
unsafe impl Send for PinnedSlot {}
// SAFETY: Shared references do not allow mutating the slot contents.
unsafe impl Sync for PinnedSlot {}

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

impl PinnedSlot {
    /// Zero-based slot index within the owning [`PinnedSlabPool`].
    #[must_use]
    #[inline]
    pub const fn index(&self) -> u32 {
        self.index
    }

    /// Byte length of this slot.
    #[must_use]
    #[inline]
    pub fn len(&self) -> usize {
        self.pool.slot_size()
    }

    /// Always `false` because slot size is at least [`MIN_SLOT_SIZE`].
    #[must_use]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Non-null base pointer to the slot's memory.
    #[must_use]
    #[inline]
    pub fn as_non_null(&self) -> NonNull<u8> {
        self.pool.inner.slot_ptr(self.index)
    }

    /// Const raw pointer to the slot's memory.
    #[must_use]
    #[inline]
    pub fn as_ptr(&self) -> *const u8 {
        self.as_non_null().as_ptr()
    }

    /// Mutable raw pointer to the slot's memory.
    #[must_use]
    #[inline]
    pub fn as_mut_ptr(&self) -> *mut u8 {
        self.as_non_null().as_ptr()
    }

    /// Byte offset of this slot from the start of the [`PinnedRegion`].
    #[must_use]
    #[inline]
    pub fn offset_in_region(&self) -> usize {
        (self.index as usize) << self.pool.inner.slot_shift
    }

    /// Reference to the owning [`PinnedSlabPool`].
    #[must_use]
    #[inline]
    pub const fn pool(&self) -> &PinnedSlabPool {
        &self.pool
    }

    /// Mutable uninitialized byte slice view over the slot.
    #[must_use]
    #[inline]
    pub fn as_slice_mut(&mut self) -> &mut [MaybeUninit<u8>] {
        // SAFETY: `&mut self` grants exclusive access to the entire `slot_size` region.
        unsafe { slice::from_raw_parts_mut(self.as_mut_ptr().cast::<MaybeUninit<u8>>(), self.len()) }
    }

    /// Consumes this RAII handle without releasing the slot, returning `(pool, index)`.
    ///
    /// The caller becomes responsible for calling [`PinnedSlabPool::release_raw_index`]
    /// once the slot is no longer in use.
    #[must_use]
    pub fn into_raw(self) -> (PinnedSlabPool, u32) {
        let manual = std::mem::ManuallyDrop::new(self);
        // SAFETY: `manual` will not be dropped, so reading `pool` out transfers ownership once.
        let pool = unsafe { std::ptr::read(&raw const manual.pool) };
        (pool, manual.index)
    }
}

impl Drop for PinnedSlot {
    fn drop(&mut self) {
        self.pool.inner.push_slot_index(self.index);
    }
}

#[cfg(windows)]
fn os_page_size() -> usize {
    4096
}

#[cfg(windows)]
fn os_alloc_committed(len: usize) -> io::Result<NonNull<u8>> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};

    // SAFETY: Null address asks the OS for a fresh committed mapping of `len` bytes.
    let ptr = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
    NonNull::new(ptr.cast::<u8>()).ok_or_else(io::Error::last_os_error)
}

#[cfg(windows)]
unsafe fn os_free_committed(base: NonNull<u8>, _len: usize) {
    use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};

    // SAFETY: `base` came from `VirtualAlloc(..., MEM_RESERVE | MEM_COMMIT, ...)` and is no longer referenced.
    let ok = unsafe { VirtualFree(base.as_ptr().cast(), 0, MEM_RELEASE) };
    debug_assert_ne!(ok, 0, "VirtualFree(MEM_RELEASE) failed");
}

#[cfg(unix)]
fn os_page_size() -> usize {
    // SAFETY: `sysconf(_SC_PAGESIZE)` has no preconditions.
    let sz = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    usize::try_from(sz).unwrap_or(4096).max(4096)
}

#[cfg(unix)]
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

#[cfg(unix)]
unsafe fn os_free_committed(base: NonNull<u8>, len: usize) {
    // SAFETY: `[base, base + len)` came from `mmap` and is no longer referenced.
    let rc = unsafe { libc::munmap(base.as_ptr().cast(), len) };
    debug_assert_eq!(rc, 0, "munmap failed");
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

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
        std::thread::scope(|s| {
            for t in 0..4u8 {
                let p = pool.clone();
                let ops = Arc::clone(&ops);
                s.spawn(move || {
                    for _ in 0..2000 {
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
}
