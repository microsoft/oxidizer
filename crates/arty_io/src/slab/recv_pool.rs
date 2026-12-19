// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Zero-allocation intrusive receive pool built on [`PinnedSlabPool`]
//! and [`bytesbuf::raw::RawBlockHeader`].

use std::fmt;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, Ordering};

use bytesbuf::BytesBuf;
use bytesbuf::raw::RawBlockHeader;

use super::pinned::PinnedSlabPool;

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

/// Intrusive receive buffer pool over a [`PinnedSlabPool`].
///
/// Acquiring a buffer pops one slot index from the lock-free Treiber stack,
/// resets the pre-allocated [`RawBlockHeader`], and constructs a [`BytesBuf`]
/// with **zero heap allocations**. Dropping the resulting [`BytesBuf`] or
/// [`BytesView`](bytesbuf::BytesView) automatically returns the slot directly
/// to the pool.
///
/// Because every slot lives inside the pool's single contiguous OS-pinned region,
/// the same pool can back kernel-registered fixed-buffer I/O directly.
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

    /// Acquires one pinned slot as an empty [`BytesBuf`].
    ///
    /// Performs **zero heap allocations** and exposes up to [`slot_size`](Self::slot_size)
    /// writable bytes. Returns `None` if all slots are currently in use.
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
        // Derive provenance from the full `SlotHeader` so `release_slot` can legally
        // cast back to `SlotHeader` and read `inner` / `slot_index` under Stacked Borrows.
        let header_ptr = NonNull::from(slot_header).cast::<RawBlockHeader>();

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

    /// Acquires a pinned slot, falling back to `Global`.
    ///
    /// Falls back to [`BytesBuf::with_capacity`] of [`slot_size`](Self::slot_size)
    /// when all pinned slots are currently in use.
    #[must_use]
    #[inline]
    pub fn acquire_buf_or_global(&self) -> BytesBuf {
        self.try_acquire_buf()
            .unwrap_or_else(|| BytesBuf::with_capacity(self.inner.pool.slot_size()))
    }

    /// Acquires a pinned slot asynchronously, waiting for a slot to be returned
    /// if the pool is temporarily exhausted.
    #[cfg(windows)]
    pub(crate) async fn acquire_buf_async(&self) -> BytesBuf {
        if let Some(buf) = self.try_acquire_buf() {
            return buf;
        }
        std::future::poll_fn(|cx| {
            if let Some(buf) = self.try_acquire_buf() {
                return std::task::Poll::Ready(buf);
            }
            self.inner.pool.register_waiter(cx.waker());
            if let Some(buf) = self.try_acquire_buf() {
                return std::task::Poll::Ready(buf);
            }
            std::task::Poll::Pending
        })
        .await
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

    #[test]
    fn recv_pool_cross_thread_drop_returns_all_slots_globally() {
        let pool = PinnedSlabPool::new(4096, 16).unwrap();
        let recv = RecvPool::new(pool);

        // Drain all 16 slots BEFORE spawning dropper threads so exhaustion is deterministic.
        let mut drained: Vec<_> = (0..16).map(|_| recv.try_acquire_buf().unwrap()).collect();
        assert!(recv.try_acquire_buf().is_none());

        // Drop all 16 slots on 8 separate live threads that stay parked.
        let mut handles = Vec::new();
        let barrier = Arc::new(std::sync::Barrier::new(9));
        for _ in 0..8 {
            let b1 = drained.pop().unwrap();
            let b2 = drained.pop().unwrap();
            let bar = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                drop((b1, b2));
                // Keep thread alive while main thread reclaims every slot.
                bar.wait();
            }));
        }

        // Wait until all 16 slots are globally reclaimable while worker threads are still alive.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut reclaimed = Vec::new();
        while reclaimed.len() < 16 {
            if let Some(buf) = recv.try_acquire_buf() {
                reclaimed.push(buf);
            } else {
                assert!(std::time::Instant::now() < deadline, "cross-thread freed slots were stranded");
                std::thread::yield_now();
            }
        }
        assert_eq!(reclaimed.len(), 16);
        drop(reclaimed);
        barrier.wait();
        for h in handles {
            h.join().unwrap();
        }
    }

    #[cfg(windows)]
    #[test]
    fn recv_pool_acquire_buf_async_wakes_on_cross_thread_drop() {
        use std::future::Future;
        use std::sync::atomic::AtomicBool;
        use std::task::{Context, Poll, Wake, Waker};

        struct FlagWake(AtomicBool);

        impl Wake for FlagWake {
            fn wake(self: Arc<Self>) {
                self.0.store(true, Ordering::Release);
            }
        }

        let pool = PinnedSlabPool::new(4096, 8).unwrap();
        let recv = RecvPool::new(pool);
        let mut held: Vec<_> = (0..8).map(|_| recv.try_acquire_buf().unwrap()).collect();
        assert!(recv.try_acquire_buf().is_none());

        let one = held.pop().unwrap();
        let wake_flag = Arc::new(FlagWake(AtomicBool::new(false)));
        let waker = Waker::from(Arc::clone(&wake_flag));
        let mut cx = Context::from_waker(&waker);

        // Deterministically poll to `Pending` first so the waker is registered before release.
        let mut fut = std::pin::pin!(recv.acquire_buf_async());
        assert!(fut.as_mut().poll(&mut cx).is_pending());
        assert!(!wake_flag.0.load(Ordering::Acquire));

        // Drop `one` on a separate live thread and synchronize after drop while it stays alive.
        let release_done = Arc::new(std::sync::Barrier::new(2));
        let keep_alive = Arc::new(std::sync::Barrier::new(2));
        let release_done_clone = Arc::clone(&release_done);
        let keep_alive_clone = Arc::clone(&keep_alive);
        let worker = std::thread::spawn(move || {
            drop(one);
            release_done_clone.wait();
            keep_alive_clone.wait();
        });

        release_done.wait();
        assert!(
            wake_flag.0.load(Ordering::Acquire),
            "returning slot on another live thread must wake the registered waker"
        );
        let Poll::Ready(acquired) = fut.as_mut().poll(&mut cx) else {
            panic!("acquire_buf_async must succeed immediately after wakeup");
        };
        assert_eq!(acquired.remaining_capacity(), 4096);
        drop(acquired);
        drop(held);
        keep_alive.wait();
        worker.join().unwrap();
    }
}
