// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Zero-allocation intrusive receive pool built on [`arty_io_slab::PinnedSlabPool`]
//! and [`bytesbuf::RawBlockHeader`].

use std::fmt;
use std::mem;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, Ordering};

use super::pinned::PinnedSlabPool;
use bytesbuf::{BytesBuf, BytesView, RawBlockHeader};

/// Per-slot intrusive header linking a `bytesbuf::RawBlockHeader` directly to a
/// [`PinnedSlabPool`] slot index.
///
/// `header` MUST remain the first field (`#[repr(C)]`) so `RawBlockHeader`'s
/// release callback can cast `*mut RawBlockHeader` back to `*mut SlotHeader`.
#[repr(C)]
struct SlotHeader {
    header: RawBlockHeader,
    inner: AtomicPtr<RecvPoolInner>,
    slot_index: u32,
}

struct RecvPoolInner {
    pool: PinnedSlabPool,
    headers: Box<[SlotHeader]>,
}

/// Zero-allocation intrusive receive buffer pool backed by a
/// [`PinnedSlabPool`].
///
/// Acquiring a buffer pops one slot index from the lock-free Treiber stack,
/// resets the pre-allocated [`RawBlockHeader`], and constructs a [`BytesBuf`]
/// with **zero heap allocations**. Dropping the resulting [`BytesBuf`] or
/// [`BytesView`](bytesbuf::BytesView) automatically returns the slot directly
/// to the pool.
///
/// Because every slot lives inside the pool's single contiguous
/// [`PinnedRegion`](super::PinnedRegion), the same pool can be
/// registered with [`SlabRegistry`](super::SlabRegistry) for Winsock RIO,
/// Windows `IoRing`, or Linux `io_uring` fixed buffers without `bytesbuf`
/// knowing anything about kernel registrations.
#[derive(Clone)]
pub struct RecvPool {
    inner: Arc<RecvPoolInner>,
}

impl fmt::Debug for RecvPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecvPool")
            .field("slot_size", &self.inner.pool.slot_size())
            .field("slot_count", &self.inner.pool.slot_count())
            .finish()
    }
}

impl RecvPool {
    /// Creates a new intrusive receive pool wrapping `pool`.
    ///
    /// # Panics
    ///
    /// Panics if `pool.slot_count()` exceeds `u32::MAX`.
    #[must_use]
    pub fn new(pool: PinnedSlabPool) -> Self {
        let slot_count = pool.slot_count();
        let headers = (0..slot_count)
            .map(|idx| SlotHeader {
                header: RawBlockHeader::new(release_slot),
                inner: AtomicPtr::new(std::ptr::null_mut()),
                slot_index: u32::try_from(idx).expect("slot_count fits u32"),
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();

        let inner = Arc::new(RecvPoolInner { pool, headers });
        let inner_ptr = Arc::as_ptr(&inner).cast_mut();
        for header in &inner.headers {
            header.inner.store(inner_ptr, Ordering::Relaxed);
        }
        Self { inner }
    }

    /// Returns the underlying [`PinnedSlabPool`].
    #[must_use]
    #[inline]
    pub fn pool(&self) -> &PinnedSlabPool {
        &self.inner.pool
    }

    /// Returns the byte capacity of each slot.
    #[must_use]
    #[inline]
    pub fn slot_size(&self) -> usize {
        self.inner.pool.slot_size()
    }

    /// Returns the total number of slots.
    #[must_use]
    #[inline]
    pub fn slot_count(&self) -> usize {
        self.inner.pool.slot_count()
    }

    /// Acquires one pre-allocated pinned slot as an empty [`BytesBuf`] ready
    /// to receive up to [`slot_size`](Self::slot_size) bytes, with **zero heap
    /// allocations**.
    ///
    /// Returns `None` if all slots are currently in use.
    #[must_use]
    #[inline]
    pub fn try_acquire_buf(&self) -> Option<BytesBuf> {
        let slot_index = self.inner.pool.try_acquire_raw_index()?;
        let data_ptr = self.inner.pool.slot_ptr(slot_index);

        // Retain a strong reference to `RecvPoolInner` so the `SlotHeader`
        // array and `PinnedSlabPool` stay alive even if all `RecvPool` handles
        // are dropped while a `BytesView` is still in flight.
        let inner_raw = Arc::into_raw(Arc::clone(&self.inner)).cast_mut();
        debug_assert_eq!(inner_raw, self.inner.headers[slot_index as usize].inner.load(Ordering::Relaxed));

        let slot_header = &self.inner.headers[slot_index as usize];
        // SAFETY: `slot_index` was just popped exclusively from `PinnedSlabPool`,
        // so no live `BytesBuf`, `BytesView`, or `MemoryGuard` references it.
        unsafe {
            slot_header.header.reset();
        }
        let header_ptr = NonNull::from(&slot_header.header);

        // SAFETY:
        // - `header_ptr` points to `self.inner.headers[slot_index].header`,
        //   whose storage is pinned in `Arc<RecvPoolInner>` kept alive by
        //   `inner_raw` until `release_slot` runs.
        // - `ref_count` is initialized to 1.
        // - `data_ptr` is uniquely owned by this slot acquisition until
        //   `release_slot` returns `slot_index` to `PinnedSlabPool`.
        let buf = unsafe { BytesBuf::from_raw_header_mut(header_ptr, data_ptr, self.inner.pool.slot_size()) };
        Some(buf)
    }

    /// Acquires a pinned slot if available, otherwise falls back to a standard
    /// [`BytesBuf::with_capacity`] allocation of [`slot_size`](Self::slot_size).
    #[must_use]
    #[inline]
    pub fn acquire_buf_or_global(&self) -> BytesBuf {
        self.try_acquire_buf()
            .unwrap_or_else(|| BytesBuf::with_capacity(self.inner.pool.slot_size()))
    }

    /// Acquires one pre-initialized pinned slot directly as a writable `&mut [u8]`
    /// for readiness APIs (`mio::net::TcpStream::read`, `mio::net::UdpSocket::recv_from`)
    /// without per-read `memset(0)`.
    ///
    /// Sound because [`PinnedRegion`](super::PinnedRegion) allocates OS-zeroed pages
    /// (`VirtualAlloc(MEM_COMMIT)` / `mmap(MAP_ANONYMOUS)`) and slots are never
    /// de-initialized.
    #[inline]
    pub(crate) fn try_acquire_init_slot(&self) -> Option<RecvPoolInitSlot> {
        let slot_index = self.inner.pool.try_acquire_raw_index()?;
        let data_ptr = self.inner.pool.slot_ptr(slot_index);

        let inner_raw = Arc::into_raw(Arc::clone(&self.inner)).cast_mut();
        debug_assert_eq!(inner_raw, self.inner.headers[slot_index as usize].inner.load(Ordering::Relaxed));

        let slot_header = &self.inner.headers[slot_index as usize];
        // SAFETY: `slot_index` was just popped exclusively from `PinnedSlabPool`.
        unsafe {
            slot_header.header.reset();
        }
        Some(RecvPoolInitSlot {
            header: NonNull::from(&slot_header.header),
            ptr: data_ptr,
            len: self.inner.pool.slot_size(),
        })
    }
}

/// Exclusively owned, already-initialized [`RecvPool`] slot for zero-`memset`
/// readiness reads (`mio`). Automatically returns the slot on drop if not converted.
pub(crate) struct RecvPoolInitSlot {
    header: NonNull<RawBlockHeader>,
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: Slot is uniquely owned and backed by `Arc<RecvPoolInner>` kept alive via `header`.
unsafe impl Send for RecvPoolInitSlot {}

impl RecvPoolInitSlot {
    #[inline]
    pub(crate) fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `PinnedRegion` pages are OS-zeroed at allocation and never de-initialized;
        // `&mut self` guarantees exclusive access to `[ptr, ptr + len)`.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }

    #[inline]
    pub(crate) fn into_buf(self, filled: usize) -> BytesBuf {
        debug_assert!(filled <= self.len);
        let header = self.header;
        let ptr = self.ptr;
        let len = self.len;
        mem::forget(self);
        // SAFETY: `header` has rc == 1 and owns the slot until final `bytesbuf` drop calls `release_slot`.
        let mut buf = unsafe { BytesBuf::from_raw_header_mut(header, ptr, len) };
        // SAFETY: Caller filled `filled` bytes into `[ptr, ptr + filled)`.
        unsafe {
            buf.advance(filled);
        }
        buf
    }

    #[inline]
    pub(crate) fn into_view(self, filled: usize) -> BytesView {
        debug_assert!(filled <= self.len);
        if filled == 0 {
            return BytesView::new();
        }
        let header = self.header;
        let ptr = self.ptr;
        mem::forget(self);
        // SAFETY: `header` has rc == 1 and `[ptr, ptr + filled)` contains initialized immutable bytes.
        unsafe { BytesView::from_raw_header(header, ptr, filled) }
    }
}

impl Drop for RecvPoolInitSlot {
    fn drop(&mut self) {
        // SAFETY: Slot was not transferred into `BytesBuf`/`BytesView`; release back to `RecvPool`.
        unsafe {
            release_slot(self.header);
        }
    }
}

/// Invoked by `bytesbuf` when the last `BytesBuf` / `BytesView` referencing a
/// [`RecvPool`] slot is dropped.
///
/// # Safety
///
/// `header` must point to the first field of a live [`SlotHeader`] whose owning
/// `Arc<RecvPoolInner>` strong count was incremented in [`RecvPool::try_acquire_buf`].
unsafe fn release_slot(header: NonNull<RawBlockHeader>) {
    // SAFETY: `SlotHeader` is `#[repr(C)]` with `header` at offset 0.
    let slot_header = unsafe { &*header.as_ptr().cast::<SlotHeader>() };
    let inner_ptr = slot_header.inner.load(Ordering::Relaxed).cast_const();
    let slot_index = slot_header.slot_index;

    // SAFETY: `inner_ptr` came from `Arc::into_raw` in `try_acquire_buf`.
    // Reconstruct the `Arc` so the pool stays alive during `release_raw_index`,
    // then drop the `Arc` right afterward.
    let inner = unsafe { Arc::from_raw(inner_ptr) };
    // SAFETY: `slot_index` was uniquely acquired from `inner.pool` and this
    // release runs after the final `bytesbuf` reference has dropped.
    unsafe {
        inner.pool.release_raw_index(slot_index);
    }
    drop(inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slab::SlabRegistry;

    #[test]
    fn recv_pool_zero_alloc_roundtrip_and_registry_match() {
        let pool = PinnedSlabPool::new(4096, 8).unwrap();
        let registry = Arc::new(SlabRegistry::<u32>::new());
        let slab_idx = registry.register_pool(&pool, 42).unwrap();
        assert_eq!(slab_idx, 0);

        let recv = RecvPool::new(pool);
        assert_eq!(recv.slot_count(), 8);

        let mut buf = recv.try_acquire_buf().unwrap();
        assert_eq!(buf.remaining_capacity(), 4096);
        buf.put_slice(b"hello pinned slab");
        let view = buf.into_view();

        let slice = view.first_slice();
        let m = registry.lookup(slice.as_ptr(), slice.len()).unwrap();
        assert_eq!(m.meta, 42);
        assert_eq!(m.slab_index, 0);
        assert_eq!(m.first_slot, m.last_slot);

        // Exclusive lock succeeds once and rejects concurrent acquisition.
        let lock = SlabRegistry::try_lock_owned(&registry, m).unwrap();
        assert!(SlabRegistry::try_lock_owned(&registry, m).is_none());
        drop(lock);
        assert!(SlabRegistry::try_lock_owned(&registry, m).is_some());

        // Dropping view returns slot to pool even if RecvPool is dropped earlier.
        let pool_ref = recv.pool().clone();
        drop(recv);
        drop(view);
        // Re-acquiring all 8 slots proves every slot returned cleanly.
        let slots: Vec<_> = (0..8).map(|_| pool_ref.try_acquire_slot().unwrap()).collect();
        assert!(pool_ref.try_acquire_slot().is_none());
        drop(slots);
    }

    #[test]
    fn recv_pool_exhaustion_and_reuse() {
        let pool = PinnedSlabPool::new(4096, 4).unwrap();
        let recv = RecvPool::new(pool);

        let bufs: Vec<_> = (0..4).map(|_| recv.try_acquire_buf().unwrap()).collect();
        assert!(recv.try_acquire_buf().is_none());
        let fallback = recv.acquire_buf_or_global();
        assert!(fallback.remaining_capacity() >= 4096);
        drop(bufs);
        assert!(recv.try_acquire_buf().is_some());
    }
}
