// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.
#![allow(clippy::allow_attributes, clippy::unwrap_used, reason = "test code")]

//! Tests for the `stats` feature: `PoolStats`, `Pool::stats` and
//! `MultiPool::stats`.

#[cfg(feature = "stats")]
mod stats_tests {
    use std::alloc::Layout;
    use std::cell::Cell;
    use std::ptr::NonNull;
    use std::rc::Rc;

    use allocator_api2::alloc::{AllocError, Allocator, Global};
    use plurality::{LocalMultiPool, LocalPool, MultiPool, Pool, PoolStats};

    #[derive(Clone)]
    struct TrackingAllocator(Rc<Cell<usize>>);

    // SAFETY: allocation results and deallocation inputs pass through
    // unchanged to `Global`.
    unsafe impl Allocator for TrackingAllocator {
        fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            let allocation = Global.allocate(layout)?;
            self.0.set(layout.size());
            Ok(allocation)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
            // SAFETY: `ptr` and `layout` came from the forwarding call above.
            unsafe { Global.deallocate(ptr, layout) };
        }
    }

    /// A brand-new pool has allocated nothing yet.
    #[test]
    fn fresh_pool_reports_zero() {
        let pool = Pool::<u64>::new();
        assert_eq!(pool.stats(), PoolStats::default());
        assert_eq!(pool.stats().total_chunks_allocated, 0);
        assert_eq!(pool.stats().total_bytes_allocated, 0);
    }

    /// The first allocation lazily allocates exactly one chunk.
    #[test]
    fn first_alloc_allocates_one_chunk() {
        let pool = Pool::<u64>::builder().chunk_size(2).build();
        let _held = pool.alloc_box(1_u64);

        let stats = pool.stats();
        assert_eq!(stats.total_chunks_allocated, 1);
        assert_eq!(stats.total_chunks_allocated, u64::from(pool.chunks_allocated()));
        // A chunk holds a fixed run of slots, so its footprint is at least the
        // raw value payload; padding/header/refcount push it higher.
        assert!(stats.total_bytes_allocated >= 2 * size_of::<u64>() as u64);
    }

    /// Chunks are uniform, so growth scales the byte total linearly.
    #[test]
    fn growth_scales_bytes_linearly() {
        let pool = Pool::<u64>::builder().chunk_size(2).build();

        // Fill the first chunk (2 slots).
        let _a = pool.alloc_box(1_u64);
        let _b = pool.alloc_box(2_u64);
        let one_chunk = pool.stats();
        assert_eq!(one_chunk.total_chunks_allocated, 1);
        let bytes_per_chunk = one_chunk.total_bytes_allocated;
        assert!(bytes_per_chunk > 0);

        // The third allocation forces a second chunk.
        let _c = pool.alloc_box(3_u64);
        let two_chunks = pool.stats();
        assert_eq!(two_chunks.total_chunks_allocated, 2);
        assert_eq!(two_chunks.total_bytes_allocated, 2 * bytes_per_chunk);
        assert_eq!(two_chunks.total_chunks_allocated, u64::from(pool.chunks_allocated()));
    }

    /// Freeing handles returns slots to the pool but keeps the chunks, so the
    /// lifetime totals never regress.
    #[test]
    fn freeing_slots_does_not_shrink_stats() {
        let pool = Pool::<u64>::builder().chunk_size(2).build();

        let a = pool.alloc_box(1_u64);
        let b = pool.alloc_box(2_u64);
        let c = pool.alloc_box(3_u64); // forces a second chunk
        let grown = pool.stats();
        assert_eq!(grown.total_chunks_allocated, 2);

        drop((a, b, c));
        // Chunks are freed only at pool teardown, so the snapshot is unchanged.
        assert_eq!(pool.stats(), grown);

        // Reusing the freed slots allocates no new chunk.
        let _reused = pool.alloc_box(4_u64);
        assert_eq!(pool.stats(), grown);
    }

    /// `PoolStats` is a plain value-semantic snapshot.
    #[test]
    fn stats_is_copy_and_comparable() {
        let pool = Pool::<u8>::new();
        let s1 = pool.stats();
        let s2 = s1; // Copy
        assert_eq!(s1, s2);
        assert_eq!(format!("{s1:?}"), format!("{s2:?}"));
    }

    /// A multi pool reports one set of totals covering every layout it serves.
    #[test]
    fn multi_stats_sum_across_layouts() {
        let pool = MultiPool::builder().chunk_size(2).build();
        assert_eq!(pool.stats(), PoolStats::default());

        let a = pool.alloc_box(1_u8);
        let b = pool.alloc_box(2_u64);
        let two_layouts = pool.stats();
        assert_eq!(two_layouts.total_chunks_allocated, 2);
        assert_eq!(two_layouts.total_chunks_allocated, pool.chunks_allocated());
        assert!(two_layouts.total_bytes_allocated > 0);

        // A third chunk for a layout already in play adds to the same totals.
        let c = pool.alloc_box(3_u8);
        let d = pool.alloc_box(4_u8);
        let grown = pool.stats();
        assert_eq!(grown.total_chunks_allocated, 3);
        assert_eq!(grown.total_chunks_allocated, pool.chunks_allocated());
        assert!(grown.total_bytes_allocated > two_layouts.total_bytes_allocated);

        // Freeing returns slots but not chunks, so the lifetime totals hold.
        drop((a, b, c, d));
        assert_eq!(pool.stats(), grown);
    }

    /// A local multi pool reports empty and per-layout totals through the
    /// same public `stats` contract.
    #[test]
    fn local_multi_stats_sum_across_layouts() {
        let pool = LocalMultiPool::builder().chunk_size(2).build();
        assert_eq!(pool.stats(), PoolStats::default());

        let first = pool.alloc_box(1_u8);
        let second = pool.alloc_box(2_u64);
        let stats = pool.stats();
        assert_eq!(stats.total_chunks_allocated, 2);
        assert_eq!(stats.total_chunks_allocated, pool.chunks_allocated());
        assert!(stats.total_bytes_allocated > 0);

        drop((first, second));
        assert_eq!(pool.stats(), stats);
    }

    #[test]
    fn local_pool_stats_track_zero_one_and_multiple_chunks_exactly() {
        let pool = LocalPool::<u32>::builder().chunk_size(2).build();
        assert_eq!(pool.stats(), PoolStats::default());

        let first = pool.alloc_box(1);
        let one_chunk = pool.stats();
        assert_eq!(one_chunk.total_chunks_allocated, 1);
        assert!(one_chunk.total_bytes_allocated > 0);

        let second = pool.alloc_box(2);
        assert_eq!(pool.stats(), one_chunk);
        let third = pool.alloc_box(3);
        assert_eq!(pool.stats().total_chunks_allocated, 2);
        assert_eq!(pool.stats().total_bytes_allocated, one_chunk.total_bytes_allocated * 2);

        drop((first, second, third));
        assert_eq!(pool.stats().total_chunks_allocated, 2);
        assert_eq!(pool.stats().total_bytes_allocated, one_chunk.total_bytes_allocated * 2);
    }

    #[test]
    fn local_pool_stats_match_the_exact_chunk_allocation_size() {
        let recorded_bytes = Rc::new(Cell::new(0));
        let tracking_alloc = TrackingAllocator(Rc::clone(&recorded_bytes));
        let pool = LocalPool::<u64, _>::builder().chunk_size(2).allocator(tracking_alloc).build();
        recorded_bytes.set(0);

        let _a = pool.alloc_box(1_u64);

        let recorded_bytes = recorded_bytes.get() as u64;
        assert!(recorded_bytes > 0);
        assert_eq!(pool.stats().total_bytes_allocated, recorded_bytes);
    }

    #[test]
    fn local_multi_stats_track_layouts_and_chunks_exactly() {
        let pool = LocalMultiPool::builder().chunk_size(2).build();
        assert_eq!(pool.stats(), PoolStats::default());

        let first_u8 = pool.alloc_box(1_u8);
        let u8_bytes = pool.stats().total_bytes_allocated;
        let u64_value = pool.alloc_box(2_u64);
        let two_layouts = pool.stats();
        let u64_bytes = two_layouts.total_bytes_allocated - u8_bytes;
        assert_eq!(two_layouts.total_chunks_allocated, 2);

        let second_u8 = pool.alloc_box(3_u8);
        assert_eq!(pool.stats(), two_layouts);
        let third_u8 = pool.alloc_box(4_u8);
        assert_eq!(pool.stats().total_chunks_allocated, 3);
        assert_eq!(pool.stats().total_bytes_allocated, u8_bytes * 2 + u64_bytes);
        assert_eq!(pool.stats().total_chunks_allocated, pool.chunks_allocated());

        drop((first_u8, second_u8, third_u8, u64_value));
        let retained = pool.stats();
        assert_eq!(retained.total_chunks_allocated, 3);
        assert_eq!(retained.total_bytes_allocated, u8_bytes * 2 + u64_bytes);

        let typed = LocalPool::<u8>::builder().chunk_size(2).build();
        let _value = typed.alloc_box(5);
        assert_eq!(typed.stats().total_bytes_allocated, u8_bytes);
    }
}
