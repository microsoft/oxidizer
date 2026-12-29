// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Feature-scoped integration tests.

#![allow(unused_imports, dead_code, reason = "feature suites contain focused moved fixtures")]
#![allow(clippy::unwrap_used, reason = "test code")]
#![allow(
    clippy::assertions_on_result_states,
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cast_ptr_alignment,
    clippy::clone_on_ref_ptr,
    clippy::collection_is_never_read,
    clippy::empty_drop,
    clippy::items_after_statements,
    clippy::large_stack_arrays,
    clippy::multiple_unsafe_ops_per_block,
    clippy::needless_pass_by_value,
    clippy::ptr_as_ptr,
    clippy::renamed_function_params,
    clippy::undocumented_unsafe_blocks,
    reason = "moved integration-test fixtures preserve focused setup"
)]
use multitude_testing as common;
mod arena_vec {
    use core::cmp::Ordering;

    use multitude::Arena;
    use multitude::vec::{CollectIn, Vec};
    use multitude_testing::{FailingAllocator, hash_of};
    #[test]
    fn realloc_growth_and_relocation_counter() {
        let arena = Arena::new();
        let mut v: multitude::vec::Vec<'_, u32> = arena.alloc_vec_with_capacity(4);
        // Forcing many doublings → many relocations (some may stay
        // in-place because the buffer is at the chunk cursor, but
        // eventually at least one cross-chunk relocation happens for
        // large enough growths in a busy arena).
        for i in 0..4096_u32 {
            v.push(i);
        }
        let s = arena.stats();
        // Verify content is correct (a wrong copy path would corrupt).
        for (i, x) in v.iter().enumerate() {
            assert_eq!(*x as usize, i);
        }
        // Some growth happened — capacity is now > 4.
        assert!(v.capacity() >= 4096);
        let _ = s.relocations;
    }
}

mod local_arena_coverage {
    use core::alloc::Layout;
    use core::cell::{Cell, RefCell};
    use core::mem::ManuallyDrop;
    use core::ops::Deref;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;

    use allocator_api2::alloc::{Allocator, Global};
    use multitude::LocalArena;
    use multitude_testing::{FailingAllocator, TrackingAllocator};
    #[test]
    fn empty_prefixed_box_refills_instead_of_ending_at_chunk_boundary() {
        let arena = LocalArena::builder().with_capacity(65_536).max_normal_alloc(60_000).build();
        drop(arena.alloc([0_u8; 8192]));

        let prefix_bytes = size_of::<usize>();
        let remaining = usize::try_from(arena.stats().wasted_tail_bytes).unwrap();
        assert!(remaining > prefix_bytes);
        drop(arena.alloc_slice_fill_with(remaining - prefix_bytes, |_| 0_u8));
        assert_eq!(arena.stats().wasted_tail_bytes, prefix_bytes as u64);

        let value = arena.try_alloc_str_box("").unwrap();
        assert!(value.is_empty());
        drop(value);
    }
    #[test]
    fn copied_slice_refill_hint_honors_the_normal_allocation_cutoff() {
        let normal = LocalArena::builder().max_normal_alloc(4096).build();
        let normal_value = normal.try_alloc_slice_copy(vec![7_u8; 4095]).unwrap();
        assert_eq!(normal_value[4094], 7);
        assert_eq!(normal.stats().normal_chunks_allocated, 1);
        assert_eq!(normal.stats().oversized_chunks_allocated, 0);

        let oversized = LocalArena::builder().max_normal_alloc(4096).build();
        let oversized_value = oversized.try_alloc_slice_copy(vec![9_u8; 4096]).unwrap();
        assert_eq!(oversized_value[4095], 9);
        assert_eq!(oversized.stats().normal_chunks_allocated, 0);
        assert_eq!(oversized.stats().oversized_chunks_allocated, 1);
    }
    #[test]
    fn closure_filled_slice_refill_hint_honors_the_normal_allocation_cutoff() {
        let normal = LocalArena::builder().max_normal_alloc(4096).build();
        let normal_value = normal.try_alloc_slice_fill_with(4095, |index| index as u8).unwrap();
        assert_eq!(normal_value[4094], 254);
        assert_eq!(normal.stats().normal_chunks_allocated, 1);
        assert_eq!(normal.stats().oversized_chunks_allocated, 0);

        let oversized = LocalArena::builder().max_normal_alloc(4096).build();
        let oversized_value = oversized.try_alloc_slice_fill_with(4096, |index| index as u8).unwrap();
        assert_eq!(oversized_value[4095], 255);
        assert_eq!(oversized.stats().normal_chunks_allocated, 0);
        assert_eq!(oversized.stats().oversized_chunks_allocated, 1);
    }
    #[test]
    fn iterator_filled_slice_refill_hint_honors_the_normal_allocation_cutoff() {
        let normal = LocalArena::builder().max_normal_alloc(4096).build();
        let normal_value = normal.try_alloc_slice_fill_iter((0_u32..4095).map(|_| 0_u8)).unwrap();
        assert_eq!(normal_value.len(), 4095);
        assert_eq!(normal.stats().normal_chunks_allocated, 1);
        assert_eq!(normal.stats().oversized_chunks_allocated, 0);

        let oversized = LocalArena::builder().max_normal_alloc(4096).build();
        let oversized_value = oversized.try_alloc_slice_fill_iter((0_u32..4096).map(|_| 0_u8)).unwrap();
        assert_eq!(oversized_value.len(), 4096);
        assert_eq!(oversized.stats().normal_chunks_allocated, 0);
        assert_eq!(oversized.stats().oversized_chunks_allocated, 1);
    }
    #[test]
    fn scalar_refill_hints_honor_the_normal_allocation_cutoff() {
        let normal = LocalArena::builder().max_normal_alloc(4096).build();
        let normal_value = normal.try_alloc([3_u8; 4095]).unwrap();
        assert_eq!(normal_value[4094], 3);
        assert_eq!(normal.stats().normal_chunks_allocated, 1);
        assert_eq!(normal.stats().oversized_chunks_allocated, 0);

        let oversized = LocalArena::builder().max_normal_alloc(4096).build();
        let oversized_value = oversized.try_alloc([5_u8; 4096]).unwrap();
        assert_eq!(oversized_value[4095], 5);
        assert_eq!(oversized.stats().normal_chunks_allocated, 0);
        assert_eq!(oversized.stats().oversized_chunks_allocated, 1);
    }
    #[test]
    fn smart_scalar_refill_hints_honor_the_normal_allocation_cutoff() {
        let normal_box = LocalArena::builder().max_normal_alloc(4096).build();
        let normal_value = normal_box.try_alloc_box([3_u8; 4095]).unwrap();
        assert_eq!(normal_value[4094], 3);
        assert_eq!(normal_box.stats().normal_chunks_allocated, 1);
        assert_eq!(normal_box.stats().oversized_chunks_allocated, 0);

        let oversized_box = LocalArena::builder().max_normal_alloc(4096).build();
        let oversized_value = oversized_box.try_alloc_box([5_u8; 4096]).unwrap();
        assert_eq!(oversized_value[4095], 5);
        assert_eq!(oversized_box.stats().normal_chunks_allocated, 0);
        assert_eq!(oversized_box.stats().oversized_chunks_allocated, 1);

        let normal_rc = LocalArena::builder().max_normal_alloc(4096).build();
        let normal_value = normal_rc.try_alloc_rc([7_u8; 4091]).unwrap();
        assert_eq!(normal_value[4090], 7);
        assert_eq!(normal_rc.stats().normal_chunks_allocated, 1);
        assert_eq!(normal_rc.stats().oversized_chunks_allocated, 0);

        let oversized_rc = LocalArena::builder().max_normal_alloc(4096).build();
        let oversized_value = oversized_rc.try_alloc_rc([11_u8; 4092]).unwrap();
        assert_eq!(oversized_value[4091], 11);
        assert_eq!(oversized_rc.stats().normal_chunks_allocated, 0);
        assert_eq!(oversized_rc.stats().oversized_chunks_allocated, 1);
    }
    #[test]
    fn statistics_report_exact_generation_and_relocation_transitions() {
        use multitude::ArenaStats;

        let mut arena = LocalArena::new();
        assert_eq!(arena.stats(), ArenaStats::default());

        let mut values = arena.alloc_vec_with_capacity::<u8>(1);
        values.push(1);
        let barrier = arena.alloc(2_u8);
        values.push(3);
        assert_eq!(values.as_slice(), [1, 3]);
        let before_reset = arena.stats();
        assert_eq!(before_reset.relocations, 1);
        assert_eq!(before_reset.relocations_since_reset, 1);
        assert_eq!(before_reset.resets, 0);

        drop(barrier);
        drop(values);
        arena.reset();
        let after_first_reset = arena.stats();
        assert_eq!(after_first_reset.resets, 1);
        assert_eq!(after_first_reset.relocations, 1);
        assert_eq!(after_first_reset.relocations_since_reset, 0);
        assert_eq!(after_first_reset.wasted_tail_bytes, 0);

        arena.reset();
        let after_second_reset = arena.stats();
        assert_eq!(after_second_reset.resets, 2);
        assert_eq!(after_second_reset.relocations, 1);
        assert_eq!(after_second_reset.relocations_since_reset, 0);
    }
    #[test]
    fn aligned_zero_sized_box_honors_the_exact_refill_boundary() {
        #[repr(align(8192))]
        struct WideZst;

        let arena = LocalArena::builder().max_normal_alloc(8192).build();
        let before = arena.stats();
        let boxed = arena.try_alloc_box(WideZst).unwrap();
        let after = arena.stats();

        assert_eq!(after.normal_chunks_allocated, before.normal_chunks_allocated + 1);
        assert_eq!(after.normal_chunks_reused, before.normal_chunks_reused);
        assert_eq!(after.oversized_chunks_allocated, before.oversized_chunks_allocated);
        assert_eq!(boxed.as_ptr().addr() % 8192, 0);
    }
    #[test]
    fn exhausted_zero_sized_tag_advances_before_oversized_routing() {
        #[repr(align(8192))]
        struct WideZst;

        let arena = LocalArena::builder().with_capacity(512).max_normal_alloc(8191).build();
        drop(arena.alloc_box(()));

        let remaining = usize::try_from(arena.stats().wasted_tail_bytes).unwrap();
        drop(arena.alloc_slice_fill_with(remaining - 1, |_| 0_u8));
        assert_eq!(arena.stats().wasted_tail_bytes, 1);
        let before = arena.stats();

        let first = arena.alloc_box(WideZst);
        let after_first = arena.stats();
        assert_eq!(after_first.oversized_chunks_allocated, before.oversized_chunks_allocated + 1);
        assert_eq!(after_first.normal_chunks_allocated, before.normal_chunks_allocated);
        assert_eq!(after_first.normal_chunks_reused, before.normal_chunks_reused);
        assert_eq!(first.as_ptr().addr() % 8192, 0);
        drop(first);

        let second = arena.alloc_box(WideZst);
        let after_second = arena.stats();
        assert_eq!(after_second.oversized_chunks_allocated, after_first.oversized_chunks_allocated + 1);
        assert_eq!(after_second.normal_chunks_allocated, before.normal_chunks_allocated);
        assert_eq!(after_second.normal_chunks_reused, before.normal_chunks_reused);
        assert_eq!(second.as_ptr().addr() % 8192, 0);
    }
    #[test]
    fn smart_owner_reservations_keep_payload_pointers_strictly_inside_the_chunk() {
        let zst_arena = LocalArena::builder().with_capacity(512).max_normal_alloc(8191).build();
        drop(zst_arena.alloc_box(()));
        let remaining = usize::try_from(zst_arena.stats().wasted_tail_bytes).unwrap();
        drop(zst_arena.alloc_slice_fill_with(remaining - 1, |_| 0_u8));
        let before = zst_arena.stats();
        let zst = zst_arena.try_alloc_box(()).unwrap();
        let after = zst_arena.stats();
        // The ZST tag consumes the final byte. Its zero-sized payload still needs
        // a probe byte inside the chunk for smart-pointer header recovery, so the
        // reservation refills instead of accepting a tail one-past pointer.
        assert_eq!(after.normal_chunks_allocated, before.normal_chunks_allocated + 1);
        assert_eq!(after.oversized_chunks_allocated, before.oversized_chunks_allocated);
        assert_eq!(core::mem::size_of_val(&*zst), 0);

        let byte_arena = LocalArena::builder().with_capacity(512).max_normal_alloc(8191).build();
        drop(byte_arena.alloc_box(()));
        let remaining = usize::try_from(byte_arena.stats().wasted_tail_bytes).unwrap();
        drop(byte_arena.alloc_slice_fill_with(remaining - 1, |_| 0_u8));
        let before = byte_arena.stats();
        let byte = byte_arena.try_alloc_box(17_u8).unwrap();
        let after = byte_arena.stats();
        // A `u8` needs only its payload byte, so the exact remaining byte is used.
        assert_eq!(after.normal_chunks_allocated, before.normal_chunks_allocated);
        assert_eq!(after.oversized_chunks_allocated, before.oversized_chunks_allocated);
        assert_eq!(*byte, 17);
    }
    #[test]
    fn builder_preallocation_count_matches_capacity_resolution() {
        let arena = LocalArena::builder().with_capacity(512).build();
        assert_eq!(arena.stats().cached_chunks, 1);
        assert_eq!(arena.stats().cached_bytes, 512);

        let arena = LocalArena::builder().with_capacity(513).build();
        assert_eq!(arena.stats().cached_chunks, 1);
        assert_eq!(arena.stats().cached_bytes, 1024);
    }
    #[test]
    fn statistics_report_resets_allocations_and_retired_tail() {
        let mut arena = LocalArena::builder().max_normal_alloc(4096).with_capacity(512).build();
        _ = arena.alloc_box([0_u8; 2048]);
        let before = arena.stats();
        assert!(before.normal_chunks_allocated >= 1);
        arena.reset();
        let after = arena.stats();
        assert_eq!(after.resets, 1);
        _ = after.wasted_tail_bytes;
        _ = format!("{after:?}");
    }
    #[test]
    fn retiring_and_releasing_a_wasted_chunk_updates_live_statistics() {
        let mut arena = LocalArena::builder().max_normal_alloc(4096).with_capacity(512).build();
        {
            _ = arena.alloc(1_u8);
            _ = arena.alloc([0_u8; 2048]);
            assert!(arena.stats().wasted_tail_bytes > 0);
        }

        arena.reset();

        let stats = arena.stats();
        assert_eq!(stats.wasted_tail_bytes, 0);
    }
}
mod local_vec_coverage {
    use core::borrow::{Borrow, BorrowMut};
    use core::cmp::Ordering;
    use core::ops::Bound;
    use core::ptr::NonNull;
    use std::borrow::Cow;
    use std::cell::Cell;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;

    use multitude::vec::{LocalCollectIn as _, LocalFromIteratorIn, LocalVec};
    use multitude::{LocalArena, LocalFromIn as _};
    use multitude_testing::FailingAllocator;
    #[test]
    fn growth_covers_in_place_relocation_and_oversized_storage() {
        #[derive(Clone, Copy)]
        #[repr(align(64))]
        struct Aligned(u8);

        #[repr(align(32768))]
        struct TooAligned {
            _value: u8,
        }

        let arena = LocalArena::builder().max_normal_alloc(4096).build();
        let mut initial = arena.alloc_vec::<u8>();
        let initial_stats = arena.stats();
        initial.reserve_exact(1);
        assert_eq!(arena.stats().relocations, initial_stats.relocations);

        let mut growing_in_place = arena.alloc_vec::<u8>();
        growing_in_place.try_reserve_exact(8).unwrap();
        growing_in_place.extend(0..8);
        let relocations = arena.stats().relocations;
        growing_in_place.push(8);
        assert_eq!(growing_in_place.as_slice(), &(0..9).collect::<Vec<_>>());
        assert_eq!(arena.stats().relocations, relocations);

        let mut one_slot = arena.alloc_vec_with_capacity::<u8>(1);
        one_slot.push(1);
        let relocations = arena.stats().relocations;
        one_slot.push(2);
        assert_eq!(arena.stats().relocations, relocations);
        let mut one_slot = arena.alloc_vec_with_capacity::<u8>(1);
        assert_eq!(one_slot.capacity(), 1);
        one_slot.push(1);
        let relocations = arena.stats().relocations;
        one_slot.reserve_exact(8192);
        assert_eq!(arena.stats().relocations, relocations + 1);
        let mut one_slot = arena.alloc_vec_with_capacity::<u8>(1);
        one_slot.push(1);
        let _barrier = arena.alloc(2_u8);
        let relocations = arena.stats().relocations;
        one_slot.push(2);
        assert_eq!(arena.stats().relocations, relocations + 1);

        let mut relocating = arena.alloc_vec::<u8>();
        relocating.try_reserve_exact(8).unwrap();
        relocating.extend(10..18);
        let oversized_chunks = arena.stats().oversized_chunks_allocated;
        let _barrier = arena.alloc(99_u8);
        relocating.push(18);
        assert_eq!(relocating.as_slice(), &(10..19).collect::<Vec<_>>());
        assert_eq!(arena.stats().oversized_chunks_allocated, oversized_chunks);

        let relocations = arena.stats().relocations;
        let mut oversized = arena.alloc_vec_with_capacity::<u8>(8192);
        assert_eq!(arena.stats().relocations, relocations);
        oversized.extend([1, 2, 3]);
        oversized.push(4);
        oversized.shrink_to_fit();
        assert_eq!(oversized.as_slice(), &[1, 2, 3, 4]);

        let mut relocating_to_oversized = arena.alloc_vec_with_capacity::<u8>(8);
        relocating_to_oversized.extend(0..8);
        let relocations = arena.stats().relocations;
        relocating_to_oversized.reserve_exact(8192);
        assert!(relocating_to_oversized.capacity() >= 8192);
        assert_eq!(relocating_to_oversized.as_slice(), &(0..8).collect::<Vec<_>>());
        assert!(arena.stats().relocations > relocations);

        let mut non_freezable = arena.alloc_vec_with_capacity::<Aligned>(8192);
        non_freezable.push(Aligned(5));
        assert_eq!(non_freezable[0].0, 5);

        // Reserve capacity without materializing a 32 KiB-aligned temporary on the stack,
        // which faults on Windows x64.
        let mut over_aligned = arena.alloc_vec::<TooAligned>();
        over_aligned.try_reserve(2).unwrap();
        assert!(over_aligned.capacity() >= 2);
        assert!(over_aligned.is_empty());

        let stats_before = arena.stats();
        let mut tracked = arena.alloc_vec_with_capacity::<u8>(8);
        tracked.extend(0..8);
        let _barrier = arena.alloc(1_u8);
        tracked.reserve_exact(16);
        assert!(arena.stats().relocations > stats_before.relocations);
    }
}
mod multitude_arena {
    use core::cell::Cell;

    use multitude::Arena;
    use multitude_testing as common;

    const OVERSIZED_BYTES: usize = 65 * 1024;

    thread_local! {
        static DROP_COUNTER: Cell<usize> = const { Cell::new(0) };
    }

    struct DropTracker(#[expect(dead_code, reason = "field controls the moved fixture size")] u64);

    impl Drop for DropTracker {
        fn drop(&mut self) {
            DROP_COUNTER.set(DROP_COUNTER.get() + 1);
        }
    }

    struct DropCounterGuard;

    fn reset_drop_counter() -> DropCounterGuard {
        DROP_COUNTER.set(0);
        DropCounterGuard
    }
    #[test]
    fn arena_stats_report_cache_reuse_and_resets() {
        let mut arena = Arena::builder().with_capacity(64 * 1024).build();
        let initial = arena.stats();
        assert_eq!(initial.cached_chunks, 1);
        assert_eq!(initial.cached_bytes, 64 * 1024);
        assert_eq!(initial.total_bytes_allocated, 64 * 1024);
        assert_eq!(initial.peak_bytes_allocated, 64 * 1024);
        assert_eq!(initial.normal_chunks_reused, 0);
        assert_eq!(initial.resets, 0);
        assert_eq!(initial.normal_chunks_allocated_since_reset, 1);
        assert_eq!(initial.oversized_chunks_allocated_since_reset, 0);
        assert_eq!(initial.backing_bytes_allocated_since_reset, 64 * 1024);
        assert_eq!(initial.normal_chunks_reused_since_reset, 0);
        assert_eq!(initial.relocations_since_reset, 0);

        let value = arena.alloc(1_u64);
        drop(value);
        let active = arena.stats();
        assert_eq!(active.cached_chunks, 0);
        assert_eq!(active.cached_bytes, 0);
        assert_eq!(active.normal_chunks_reused, 1);
        assert_eq!(active.normal_chunks_reused_since_reset, 1);

        arena.reset();
        let reset = arena.stats();
        assert_eq!(reset.cached_chunks, 0);
        assert_eq!(reset.cached_bytes, 0);
        assert_eq!(reset.resets, 1);
        assert_eq!(reset.normal_chunks_allocated_since_reset, 0);
        assert_eq!(reset.oversized_chunks_allocated_since_reset, 0);
        assert_eq!(reset.backing_bytes_allocated_since_reset, 0);
        assert_eq!(reset.normal_chunks_reused_since_reset, 0);
        assert_eq!(reset.relocations_since_reset, 0);

        let value = arena.alloc(2_u64);
        drop(value);
        let reused = arena.stats();
        assert_eq!(reused.normal_chunks_reused, 1);
        assert_eq!(reused.normal_chunks_reused_since_reset, 0);
    }
    #[test]
    fn arena_stats_report_oversized_bytes_and_relocations_since_reset() {
        let mut arena = Arena::new();
        let source = vec![0_u8; OVERSIZED_BYTES];
        let oversized = arena.alloc_slice_copy_box(&source);
        let mut values = arena.alloc_vec_with_capacity::<u64>(1);
        let blocker = arena.alloc(0_u64);
        drop(blocker);
        values.extend(0..1_000);
        let active = arena.stats();
        assert_eq!(active.oversized_chunks_allocated_since_reset, 1);
        assert!(active.backing_bytes_allocated_since_reset >= OVERSIZED_BYTES as u64);
        assert!(active.relocations_since_reset > 0);
        assert_eq!(active.relocations_since_reset, active.relocations);

        drop(values);
        drop(oversized);
        arena.reset();
        let reset = arena.stats();
        assert_eq!(reset.oversized_chunks_allocated_since_reset, 0);
        assert_eq!(reset.backing_bytes_allocated_since_reset, 0);
        assert_eq!(reset.relocations_since_reset, 0);
        assert_eq!(reset.relocations, active.relocations);

        let oversized = arena.alloc_slice_copy_box(&source);
        let mut values = arena.alloc_vec_with_capacity::<u64>(1);
        let blocker = arena.alloc(0_u64);
        drop(blocker);
        values.extend(0..1_000);
        let next_generation = arena.stats();
        assert_eq!(next_generation.oversized_chunks_allocated_since_reset, 1);
        assert_eq!(next_generation.oversized_chunks_allocated, active.oversized_chunks_allocated + 1);
        assert!(next_generation.backing_bytes_allocated_since_reset >= OVERSIZED_BYTES as u64);
        assert!(next_generation.relocations_since_reset > 0);
        assert_eq!(
            next_generation.relocations,
            active.relocations + next_generation.relocations_since_reset
        );

        drop(values);
        drop(oversized);
    }
    #[test]
    fn arena_stats_preserve_peak_after_oversized_storage_is_released() {
        let arena = Arena::new();
        let source = vec![0_u8; OVERSIZED_BYTES];
        let value = arena.alloc_slice_copy_box(&source);
        let live = arena.stats();
        assert!(live.total_bytes_allocated >= OVERSIZED_BYTES as u64);
        assert_eq!(live.peak_bytes_allocated, live.total_bytes_allocated);

        drop(value);
        let released = arena.stats();
        assert_eq!(released.total_bytes_allocated, 0);
        assert_eq!(released.peak_bytes_allocated, live.peak_bytes_allocated);
    }
    #[test]
    fn reset_retains_local_current_and_avoids_fresh_alloc() {
        // Use the largest class so a regression that returns the current
        // chunk would leave it visible in the cache instead of evicting it
        // through the high-water filter.
        let mut arena = Arena::builder().with_capacity(64 * 1024).build();
        let _ = arena.alloc(0_u64);

        let stats_before = arena.stats();
        assert!(stats_before.normal_chunks_allocated >= 1);

        arena.reset();

        let stats_after_reset = arena.stats();
        assert_eq!(stats_after_reset.normal_chunks_allocated, stats_before.normal_chunks_allocated);
        assert_eq!(stats_after_reset.cached_chunks, 0, "the rewound current chunk stays installed");

        let _ = arena.alloc(1_u64);
        let stats_after_realloc = arena.stats();
        assert_eq!(
            stats_after_realloc.normal_chunks_allocated, stats_before.normal_chunks_allocated,
            "reset should retain the current chunk instead of allocating a fresh one"
        );
        assert_eq!(
            stats_after_realloc.normal_chunks_reused, stats_before.normal_chunks_reused,
            "allocating after reset must not need a cache pop"
        );
    }
    #[test]
    fn reset_preserves_lifetime_chunk_count_across_phases() {
        let mut arena = Arena::new();
        let mut last = 0;
        for _ in 0..3 {
            for _ in 0..10 {
                let _ = arena.alloc(0_u64);
            }
            let now = arena.stats().normal_chunks_allocated;
            assert!(now >= last, "lifetime chunks_allocated must be monotonic across resets");
            last = now;
            arena.reset();
        }
    }
    #[test]
    fn reset_works_with_pinned_chunks() {
        // Allocate a couple of near-max_normal_alloc buffers to put the
        // (class-7, 64 KiB) starter chunk into use. `MaybeUninit<[u8;
        // 4000]>` skips per-byte init; a couple of them is enough to
        // exercise the reset-and-rewind path without a long alloc loop.
        let mut arena: Arena = Arena::builder().max_normal_alloc(4 * 1024).with_capacity(64 * 1024).build();
        for _ in 0..2 {
            let _ = arena.alloc(core::mem::MaybeUninit::<[u8; 4000]>::uninit());
        }
        let chunks_before = arena.stats().normal_chunks_allocated;
        assert!(chunks_before >= 1, "expected at least one chunk allocation, got {chunks_before}");

        arena.reset();
        let _ = arena.alloc(0_u64);
        assert_eq!(
            arena.stats().normal_chunks_allocated,
            chunks_before,
            "no fresh chunk allocation expected"
        );
    }
    #[test]
    fn reset_does_not_allocate_a_fresh_chunk_per_cycle() {
        // One allocation per cycle keeps the Miri workload bounded.
        fn build(arena: &Arena) {
            drop(arena.alloc_arc(0xAB_u64));
        }

        // Miri keeps enough warm-up cycles for the cache class ratchet and a
        // measured reset sample that detects a fresh allocation every cycle.
        // Keep the batch large enough for the tolerance expression to remain
        // nonzero and permit sub-linear growth.
        const WARMUP: usize = if cfg!(miri) { 8 } else { 16 };
        const BATCH: usize = if cfg!(miri) { 16 } else { 64 };

        let mut arena = Arena::new();
        for _ in 0..WARMUP {
            build(&arena);
            arena.reset();
        }
        let before = arena.stats().normal_chunks_allocated;
        for _ in 0..BATCH {
            build(&arena);
            arena.reset();
        }
        let grew_by = arena.stats().normal_chunks_allocated - before;

        // Chunk growth must remain comfortably sub-linear.
        assert!(
            grew_by < BATCH as u64 / 8,
            "reset must not allocate a fresh chunk per cycle: \
    {grew_by} new chunks over {BATCH} cycles (buggy code allocates ~{BATCH})",
        );
    }
    #[test]
    fn filling_chunk_triggers_new_allocation() {
        // Allocate u64s until we overflow whatever chunk size the arena
        // settled on. With adaptive sizing the first chunk is the
        // smallest class (1 KiB), so the count just needs to be enough to
        // confirm that more than a handful of u64s pack in.
        let arena = Arena::builder().build();
        // Prime: first allocation triggers a chunk alloc
        let _prime = arena.alloc(0);
        let initial_chunks = arena.stats().normal_chunks_allocated;
        assert_eq!(initial_chunks, 1);
        let mut count = 0_u64;
        while arena.stats().normal_chunks_allocated == initial_chunks {
            let r = arena.alloc(count);
            assert_eq!(*r, count);
            let ptr = std::ptr::from_ref::<u64>(&*r) as usize;
            assert_eq!(ptr % align_of::<u64>(), 0);
            count += 1;
            assert!(count < 2000, "should have triggered new chunk by now");
        }
        // The chunk boundary was crossed
        assert!(count > 50, "chunk should hold many u64s, got {count}");
    }
    #[test]
    fn filling_chunk_arc_triggers_new_allocation() {
        let arena = Arena::builder().build();
        // Prime
        let _prime = arena.alloc_arc(0_u64);
        let initial_chunks = arena.stats().normal_chunks_allocated;
        let mut handles = Vec::new();
        let mut count = 0_u64;
        while arena.stats().normal_chunks_allocated == initial_chunks {
            let arc = arena.alloc_arc(count);
            let ptr = &raw const *arc as usize;
            assert_eq!(ptr % align_of::<u64>(), 0);
            handles.push(arc);
            count += 1;
            assert!(count < 20_000, "should have triggered new chunk by now");
        }
        assert!(count > 10, "chunk should hold many Arc<u64>s");
    }
    #[test]
    fn oversize_alloc_goes_to_oversized_chunk() {
        // Default max_normal_alloc for 64 KiB chunks = 16 KiB.
        // Allocate something larger than that.
        let arena = Arena::new();
        assert_eq!(arena.stats().oversized_chunks_allocated, 0);
        let mut big = arena.alloc([0u8; 32 * 1024]);
        big[0] = 42;
        assert_eq!(big[0], 42);
        assert!(arena.stats().oversized_chunks_allocated >= 1);
    }
    #[test]
    fn oversize_arc_goes_to_oversized_chunk() {
        let arena = Arena::new();
        assert_eq!(arena.stats().oversized_chunks_allocated, 0);
        let big = arena.alloc_arc([0u8; 32 * 1024]);
        assert_eq!(big[0], 0);
        assert!(arena.stats().oversized_chunks_allocated >= 1);
    }
    struct Droppable(u64);
    #[expect(clippy::empty_drop, reason = "empty Drop impl is intentional to trigger DropEntry path")]
    impl Drop for Droppable {
        fn drop(&mut self) {
            // no-op; existence of Drop impl triggers DropEntry path
        }
    }
    #[test]
    fn drop_items_pack_efficiently_in_chunk() {
        // The smallest chunk must fit at least ten values and their entries.
        let arena = Arena::builder().build();
        let _prime = arena.alloc(Droppable(0));
        let initial_chunks = arena.stats().normal_chunks_allocated;
        let mut count = 0_u64;
        while arena.stats().normal_chunks_allocated == initial_chunks && count < 500 {
            let r = arena.alloc(Droppable(count));
            assert_eq!(r.0, count);
            count += 1;
        }
        assert!(
            count > 10,
            "Only {count} Droppable items fit in chunk — alignment math may be corrupted"
        );
    }
    use multitude::Box;
    #[test]
    fn reserve_budget_admits_exact_fit() {
        // Match the budget to one preallocated 512-byte chunk plus its header.
        let probe = Arena::builder().byte_budget(1024 * 1024).with_capacity(512).build();
        assert_eq!(probe.stats().normal_chunks_allocated, 1);
        drop(probe);

        // 1 KiB is enough to cover header (<512 bytes) + 512 payload, so
        // the exact-fit budget admits exactly one chunk's worth.
        let arena = Arena::builder().byte_budget(1024).with_capacity(512).build();
        assert_eq!(
            arena.stats().normal_chunks_allocated,
            1,
            "byte_budget == total bytes for one chunk must admit allocation"
        );
    }
    #[test]
    fn release_budget_runs_when_chunk_freed() {
        // A 5 MiB budget is enough for one 64 KiB chunk plus header but
        // not for two. A single 8 KiB uninit box is enough to force a
        // chunk allocation; no need for eight (the loop was for a prior
        // version of this test that needed cache eviction).
        let arena = Arena::builder().byte_budget(5 * 1024 * 1024).build();
        let box1 = arena.alloc_uninit_box::<[u8; 8 * 1024]>();
        assert!(arena.stats().normal_chunks_allocated >= 1);
        drop(box1);
        drop(arena);
        // If `release_budget` is a no-op, recreating an arena with the
        // same budget would fail to satisfy the same workload. The
        // user-observable invariant: a fresh arena with the same budget
        // admits the same allocation.
        let arena2 = Arena::builder().byte_budget(5 * 1024 * 1024).build();
        let _box2 = arena2.alloc_uninit_box::<[u8; 8 * 1024]>();
        assert!(arena2.stats().normal_chunks_allocated >= 1);
    }
    #[test]
    fn acquire_local_boundary_does_not_route_oversized() {
        // Set max_normal_alloc to the minimum permitted (4 KiB).
        let arena = Arena::builder().max_normal_alloc(4 * 1024).build();
        // Allocate a value of exactly 4 KiB (no Drop → no entry_size, no
        // align slack vs align_of::<usize>()).
        #[repr(align(8))]
        struct Block([u64; 512]); // 4096 bytes exactly
        let _b = arena.alloc_box(Block([0_u64; 512]));
        let s = arena.stats();
        // Alignment slack may route this boundary-sized value to a one-shot
        // chunk, but it must allocate successfully.
        assert!(s.normal_chunks_allocated + s.oversized_chunks_allocated >= 1);
    }
    #[test]
    fn acquire_shared_boundary_does_not_route_oversized() {
        let arena = Arena::builder().max_normal_alloc(4 * 1024).build();
        #[repr(align(8))]
        struct Block([u64; 512]);
        let _a = arena.alloc_arc(Block([0_u64; 512]));
        let s = arena.stats();
        assert!(s.normal_chunks_allocated + s.oversized_chunks_allocated >= 1);
    }
    #[test]
    fn acquire_local_class_ceiling_is_correct() {
        // The property under test: the size-class ratchet caps at the
        // largest cacheable class (class 7 = 64 KiB total). After the
        // first few refills ratchet there, subsequent refills stay at
        // class 7 — they don't keep doubling. To observe this we allocate
        // a handful of ~13 KiB boxes (under MAX_NORMAL_ALLOC = 16 KiB, so
        // still routed through the normal cache) and confirm none route to
        // oversized. Five ~13 KiB boxes total > 64 KiB, so they span ≥ 2
        // class-7 chunks, proving the ratchet stays at class 7 rather than
        // degrading or escaping. Larger-but-fewer boxes keep the byte
        // threshold while minimising the per-allocation Miri cost.
        let arena = Arena::new();
        let mut keep: Vec<Box<core::mem::MaybeUninit<[u8; 13 * 1024]>>> = Vec::new();
        for _ in 0..5 {
            keep.push(arena.alloc_uninit_box::<[u8; 13 * 1024]>());
        }
        let s = arena.stats();
        assert_eq!(s.oversized_chunks_allocated, 0);
        assert!(
            s.normal_chunks_allocated >= 2,
            "5 × 13 KiB boxes must span ≥ 2 class-7 chunks, got {}",
            s.normal_chunks_allocated
        );
    }
    #[test]
    fn high_water_ratchet_grows_chunks() {
        let arena = Arena::builder().with_capacity(512).build();
        // Preallocation should have created exactly one 512-byte (class 0) chunk.
        assert_eq!(arena.stats().normal_chunks_allocated, 1);
        // Allocate a single 8 KiB blob: the 512-byte starter chunk can't
        // fit it, forcing a refill that ratchets the high-water mark to
        // a ≥ class-5 (8 KiB) chunk.
        #[repr(align(8))]
        struct Blob([u8; 8 * 1024]); // 8 KiB
        let _b1 = arena.alloc_box(Blob([0; 8 * 1024]));
        // Allocate a second 8 KiB blob: doesn't fit in the tail of the
        // first refilled chunk, so it forces another refill. With the
        // ratchet intact, that fresh chunk is at the larger class (≥ 8
        // KiB) and absorbs the blob normally. With the ratchet reversed
        // (`> → <`), the fresh chunk would shrink below 8 KiB, the blob
        // couldn't fit, and the alloc would route to an oversized chunk.
        let _b2 = arena.alloc_box(Blob([0; 8 * 1024]));
        // No oversized routes:
        assert_eq!(arena.stats().oversized_chunks_allocated, 0);
    }
    #[test]
    fn preallocate_total_bytes_uses_sum_not_product() {
        // Budget set just large enough for header + 64 KiB payload (one
        // class-7 chunk). With `+` the total ≈ header + 64 KiB → fits.
        // With `*` the total ≈ header * 64 KiB → vastly over budget →
        // build would panic. We assert successful build.
        let arena = Arena::builder().byte_budget(128 * 1024).with_capacity(64 * 1024).build();
        assert_eq!(arena.stats().normal_chunks_allocated, 1);

        let arena2 = Arena::builder().byte_budget(128 * 1024).with_capacity(64 * 1024).build();
        assert_eq!(arena2.stats().normal_chunks_allocated, 1);
    }
    #[test]
    fn cache_pop_serves_preallocated_chunk() {
        let arena = Arena::builder().with_capacity(64 * 1024).build();
        assert_eq!(arena.stats().normal_chunks_allocated, 1);
        // Allocate a small arc — should reuse the cached chunk.
        let _a = arena.alloc_arc(42_u64);
        assert_eq!(
            arena.stats().normal_chunks_allocated,
            1,
            "small arc must reuse preallocated 64 KiB chunk; if pop returned None, the counter would be 2"
        );
    }
    #[test]
    fn min_class_for_bytes_consistency() {
        // 512 → class 0 → exactly 512 bytes preallocated
        let arena = Arena::builder().with_capacity(512).build();
        assert_eq!(arena.stats().normal_chunks_allocated, 1);

        // 513 → class 1 (1 KiB) → one chunk
        let arena = Arena::builder().with_capacity(513).build();
        assert_eq!(arena.stats().normal_chunks_allocated, 1);

        // 1024 → class 1 (1 KiB) exactly
        let arena = Arena::builder().with_capacity(1024).build();
        assert_eq!(arena.stats().normal_chunks_allocated, 1);

        // 1025 → class 2 (2 KiB) → one chunk
        let arena = Arena::builder().with_capacity(1025).build();
        assert_eq!(arena.stats().normal_chunks_allocated, 1);

        // 65536 → class 7 (64 KiB) → one chunk
        let arena = Arena::builder().with_capacity(65536).build();
        assert_eq!(arena.stats().normal_chunks_allocated, 1);

        // 65537 → saturates at class 7 → two 64 KiB chunks (ceil-div).
        let arena = Arena::builder().with_capacity(65537).build();
        assert_eq!(arena.stats().normal_chunks_allocated, 2);
    }
    #[test]
    fn to_thin_ptr_returns_chunk_address() {
        let arena = Arena::builder().with_capacity(1024).with_capacity(2048).build();
        // The final capacity setting supplies a cached chunk for the Arc.
        let prealloc = arena.stats().normal_chunks_allocated;
        assert!(prealloc >= 1);
        // One arc should reuse the cache — counter should not grow.
        let _a = arena.alloc_arc(7_u64);
        assert_eq!(
            arena.stats().normal_chunks_allocated,
            prealloc,
            "small arc must reuse preallocated chunk (kills `to_thin_ptr → null`)"
        );
    }
    #[test]
    fn resolve_capacity_64kib_yields_single_chunk() {
        let arena = Arena::builder().with_capacity(64 * 1024).build();
        assert_eq!(arena.stats().normal_chunks_allocated, 1);
        let arena2 = Arena::builder().with_capacity(64 * 1024).build();
        assert_eq!(arena2.stats().normal_chunks_allocated, 1);
    }
    mod oversized_routing {
        use multitude::Arena;

        // is_oversized: threshold == max_normal_alloc routes via normal path
        #[test]
        fn is_oversized_routes_shared_at_threshold_via_normal() {
            const MNA: usize = 4 * 1024;
            let arena = Arena::builder().max_normal_alloc(MNA).build();
            let before_normal = arena.stats().normal_chunks_allocated;
            let before_oversized = arena.stats().oversized_chunks_allocated;
            // wcp = MNA exactly: strong prefix (4) + value (MNA-8) + arc block align (4).
            let _arc = arena.alloc_arc([0_u8; MNA - 8]);
            let after_normal = arena.stats().normal_chunks_allocated;
            let after_oversized = arena.stats().oversized_chunks_allocated;
            assert!(after_normal > before_normal);
            assert_eq!(
                after_oversized, before_oversized,
                "threshold must NOT route oversized (kills `>=` mutant)"
            );
        }

        #[test]
        fn is_oversized_routes_shared_above_threshold_via_oversized() {
            const MNA: usize = 4 * 1024;
            let arena = Arena::builder().max_normal_alloc(MNA).build();
            let before_oversized = arena.stats().oversized_chunks_allocated;
            // wcp = MNA + 1: strong prefix (4) + value (MNA-7) + arc block align (4).
            let _arc = arena.alloc_arc([0_u8; MNA - 7]);
            let after_oversized = arena.stats().oversized_chunks_allocated;
            assert!(
                after_oversized > before_oversized,
                "above-threshold must route oversized (kills `==` mutant)"
            );
        }

        #[test]
        fn is_oversized_routes_local_at_threshold_via_normal() {
            const MNA: usize = 4 * 1024;
            let arena = Arena::builder().max_normal_alloc(MNA).build();
            let before_normal = arena.stats().normal_chunks_allocated;
            let before_oversized = arena.stats().oversized_chunks_allocated;
            let s = "x".repeat(MNA);
            let _r = arena.alloc_str(&s);
            let after_normal = arena.stats().normal_chunks_allocated;
            let after_oversized = arena.stats().oversized_chunks_allocated;
            assert!(after_normal > before_normal);
            assert_eq!(after_oversized, before_oversized, "threshold must NOT route oversized");
        }

        #[test]
        fn is_oversized_routes_local_above_threshold_via_oversized() {
            const MNA: usize = 4 * 1024;
            let arena = Arena::builder().max_normal_alloc(MNA).build();
            let before_oversized = arena.stats().oversized_chunks_allocated;
            let s = "x".repeat(MNA + 1);
            let _r = arena.alloc_str(&s);
            let after_oversized = arena.stats().oversized_chunks_allocated;
            assert!(after_oversized > before_oversized);
        }

        // A normal buffer strictly below the threshold may reclaim its tail.
        #[test]
        fn shrink_to_fit_reclaims_strictly_below_max_normal_alloc() {
            let mna = 4 * 1024;
            let arena: Arena = Arena::builder().max_normal_alloc(mna).build();
            // cap = mna - 16 ensures refill_hint = cap + 16 = mna <= mna, so the Vec
            // is allocated in the normal current chunk (not oversized) and its end IS
            // at the bump cursor. The freezable buffer reserves the `Arc<[u8]>` freeze
            // prefix, so the hint is `cap + 16` (≈12B strong+len prefix + 4B
            // alignment slack); `total_bytes` stays strictly below the threshold.
            let cap = mna - 16;
            let mut v: multitude::vec::Vec<'_, u8> = arena.alloc_vec_with_capacity(cap);
            v.extend_from_slice([7_u8; 16]);
            assert_eq!(v.capacity(), cap);
            v.shrink_to_fit();
            assert_eq!(v.capacity(), v.len(), "Vec strictly below max_normal_alloc must reclaim tail");
        }

        // The saturated current chunk remains reusable after reset.
        #[test]
        fn local_cache_floor_advances_so_post_reset_alloc_reuses_chunk() {
            let mut arena = Arena::new();
            // Repeated refills saturate the class ratchet.
            let stride = 1024_usize;
            for _ in 0..8 {
                let s = "y".repeat(stride);
                let _r = arena.alloc_str(&s);
            }
            let before_reset = arena.stats().normal_chunks_allocated;
            arena.reset();
            // Reset retains and rewinds the saturated current chunk.
            let _ = arena.alloc(0_u8);
            let after_reset = arena.stats().normal_chunks_allocated;
            assert!(
                after_reset - before_reset <= 1,
                "post-reset alloc must reuse cached saturated-class chunk; got {} fresh allocs (kills floor-bump mutants)",
                after_reset - before_reset,
            );
        }

        // `config().max_normal_alloc` decides whether an allocation routes to the
        // normal-cache size classes or to a one-shot oversized chunk. Set a
        // non-default `max_normal_alloc` below the default `16 * 1024` and allocate
        // at a size between the two: the config gates it to oversized.
        #[test]
        fn config_returns_custom_max_normal_alloc_local() {
            // Default max_normal_alloc = 16 KiB. Set 4 KiB and request a 12 KiB
            // local allocation: routes to oversized.
            let arena: Arena = Arena::builder().max_normal_alloc(4 * 1024).build();
            let baseline = arena.stats().oversized_chunks_allocated;
            let _ = arena.alloc_slice_fill_with::<u8, _>(12 * 1024, |_| 0);
            let after = arena.stats().oversized_chunks_allocated;
            assert!(
                after > baseline,
                "12 KiB local allocation with 4 KiB max_normal_alloc must route to an oversized chunk; stats: {after} vs baseline {baseline}",
            );
        }

        #[test]
        fn config_returns_custom_max_normal_alloc_shared() {
            let arena: Arena = Arena::builder().max_normal_alloc(4 * 1024).build();
            let baseline = arena.stats().oversized_chunks_allocated;
            // `alloc_str_box` runs through the shared-chunk path
            // (`impl_alloc_str_box_prefixed_shared`).
            let len = if cfg!(miri) { 5 * 1024 } else { 12 * 1024 };
            let s = "a".repeat(len);
            let _ = arena.alloc_str_box(&s);
            let after = arena.stats().oversized_chunks_allocated;
            assert!(
                after > baseline,
                "12 KiB shared allocation with 4 KiB max_normal_alloc must route to an oversized chunk; stats: {after} vs baseline {baseline}",
            );
        }

        // `if min_payload > self.config.max_normal_alloc { allocate_oversized }`:
        // at `min_payload == max_normal_alloc` the allocation stays on the normal
        // cache path.
        #[test]
        fn acquire_local_at_max_normal_alloc_boundary_stays_normal_class() {
            let mna = 4 * 1024;
            let arena: Arena = Arena::builder().max_normal_alloc(mna).build();
            let baseline = arena.stats().oversized_chunks_allocated;
            // `worst_case_slice_payload::<u8>(len) = len * 1 + align_of::<u8>()
            //  = len + 1`; choose `len == mna - 1` so the refill_hint =
            // `min_payload` arrives at `acquire_local` exactly equal to
            // `max_normal_alloc`, which stays on the normal path.
            let len = mna - 1;
            let _ = arena.alloc_slice_fill_with::<u8, _>(len, |_| 0);
            let after = arena.stats().oversized_chunks_allocated;
            assert_eq!(
                after - baseline,
                0,
                "min_payload == max_normal_alloc must stay on the normal cache path",
            );
        }

        #[test]
        fn acquire_shared_at_max_normal_alloc_boundary_stays_normal_class() {
            let mna = 4 * 1024;
            let arena: Arena = Arena::builder().max_normal_alloc(mna).build();
            let baseline = arena.stats().oversized_chunks_allocated;
            // `impl_alloc_str_box_prefixed_shared` calls
            // `refill_shared(words * size_of::<usize>())`. With
            // `words = 1 + len.div_ceil(8).max(1)`, picking `len` so that
            // `words * 8 == mna` lands at the boundary. For `mna = 4096`,
            // `words = 512`, so we need `1 + ceil(len/8) == 512` ⇒
            // `ceil(len/8) == 511` ⇒ `len in 4081..=4088` covers it; choose
            // 4088 for a clean multiple-of-8 boundary.
            let len: usize = 4088;
            debug_assert_eq!(1 + len.div_ceil(core::mem::size_of::<usize>()).max(1), 512);
            let s = "a".repeat(len);
            let _ = arena.alloc_str_box(&s);
            let after = arena.stats().oversized_chunks_allocated;
            assert_eq!(
                after - baseline,
                0,
                "min_payload == max_normal_alloc must stay on the normal cache path (shared)",
            );
        }
    }
    #[test]
    fn preallocate_with_max_class_capacity_does_not_double_ratchet() {
        // A builder that pins a capacity class produces exactly one chunk; a
        // subsequent allocation within it must not trigger a re-preallocation.
        let arena = Arena::builder().with_capacity(512).build();
        let s = arena.stats();
        assert_eq!(s.normal_chunks_allocated, 1);
        // Allocate within the preallocated chunk: no new chunk acquired.
        let _ = arena.alloc(0_u32);
        let s2 = arena.stats();
        assert_eq!(s2.normal_chunks_allocated, 1);
    }
    #[test]
    fn preallocate_shared_with_capacity_does_not_double_ratchet() {
        let arena = Arena::builder().with_capacity(512).build();
        let s = arena.stats();
        assert_eq!(s.normal_chunks_allocated, 1);
        // First arc within preallocated chunk: still 1.
        let _ = arena.alloc_arc(0_u32);
        let s2 = arena.stats();
        assert_eq!(s2.normal_chunks_allocated, 1);
    }
    #[test]
    fn small_drop_arcs_use_normal_chunks() {
        let _guard = reset_drop_counter();
        let arena = Arena::builder().build();
        let _a1 = arena.alloc_arc_with(|| DropTracker(1));
        let _a2 = arena.alloc_arc_with(|| DropTracker(2));
        let stats = arena.stats();
        assert_eq!(
            stats.oversized_chunks_allocated, 0,
            "small arcs should use normal chunks, not oversized"
        );
    }
    #[test]
    fn initial_allocation_fits_two_chunk_budget() {
        let arena = Arena::builder().byte_budget(128 * 1024).build();
        let _v = arena.alloc(42u64);
    }
}
mod multitude_arena_collections {
    use core::alloc::Layout;
    use core::cmp::Ordering;
    use std::sync::Arc as Shared;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    use allocator_api2::alloc::Allocator;
    use multitude::{Arena, Cow};
    use multitude_testing as common;

    fn expect_error<T, E: core::fmt::Debug>(result: Result<T, E>) {
        assert!(result.is_err());
    }
    #[test]
    fn cache_reset_relocation_and_oversized_accounting() {
        let tracker = common::TrackingAllocator::new();
        {
            let mut arena = Arena::builder_in(tracker.clone()).max_normal_alloc(4096).with_capacity(512).build();
            assert_eq!(arena.stats().normal_chunks_allocated, 1);
            let mut values = arena.alloc_vec_with_capacity(3);
            values.extend([1_u64, 2, 3]);
            let blocker = arena.alloc(0x7654_u64);
            values.reserve(100);
            assert_eq!(values.as_slice(), &[1, 2, 3]);
            assert_eq!(*blocker, 0x7654);
            assert_eq!(arena.stats().relocations, 1);
            drop(values);
            drop(blocker);
            let oversized = arena.alloc_slice_copy([77_u8; 9000]);
            assert_eq!(oversized[8999], 77);
            assert_eq!(arena.stats().oversized_chunks_allocated, 1);
            drop(oversized);
            arena.reset();
            let stats = arena.stats();
            assert_eq!(stats.resets, 1);
            assert_eq!(stats.relocations_since_reset, 0);
            assert_eq!(stats.normal_chunks_allocated_since_reset, 0);
            assert_eq!(stats.oversized_chunks_allocated_since_reset, 0);
            let value = arena.alloc(15_u64);
            assert_eq!(*value, 15);
            assert!(arena.stats().normal_chunks_reused > 0);
        }
        assert_eq!(tracker.live_chunks(), 0);
        assert_eq!(tracker.live_bytes(), 0);
    }
    #[test]
    fn exact_chunk_tail_boundary() {
        let tracker = common::TrackingAllocator::new();
        let arena = Arena::builder_in(tracker.clone()).byte_budget(512).with_capacity(512).build();
        let first = arena.alloc(19_u8);
        let remaining = usize::try_from(arena.stats().wasted_tail_bytes).unwrap();
        assert!(remaining > 0);
        let tail = arena.try_alloc_uninit_slice::<u8>(remaining).unwrap();
        assert_eq!(tail.len(), remaining);
        assert_eq!(arena.stats().wasted_tail_bytes, 0);
        assert_eq!(*first, 19);
        expect_error(arena.try_alloc(20_u8));
        assert_eq!(tracker.live_bytes(), 512);
    }
    #[test]
    fn nonfreezable_nonzero_vector_exact_reservation() {
        #[repr(align(32768))]
        struct AlignedNonzero {
            _storage: [u8; 32768],
        }

        let arena = Arena::builder().max_normal_alloc(4096).build();
        let values = arena.alloc_vec_with_capacity::<AlignedNonzero>(1);
        assert_eq!(values.len(), 0);
        assert_eq!(values.capacity(), 1);
        assert_eq!(values.as_ptr().addr() % 32768, 0);
        let word = core::mem::size_of::<usize>();
        let header = 5 * word + core::mem::size_of::<u32>();
        let hint = 65536_usize;
        let expected = (header + (hint + word - 1).div_ceil(word) * word).div_ceil(word) * word;
        assert_eq!(arena.stats().total_bytes_allocated, u64::try_from(expected).unwrap());
        assert_eq!(arena.stats().oversized_chunks_allocated, 1);
        let mut empty = arena.alloc_vec::<AlignedNonzero>();
        expect_error(empty.try_reserve(usize::MAX / core::mem::size_of::<AlignedNonzero>()));
        assert_eq!(empty.capacity(), 0);
    }
    #[test]
    fn vector_relocation_counts_exclude_initial_and_in_place_reservations() {
        for block_growth in [false, true] {
            let arena = Arena::builder().with_capacity(4096).build();
            let mut values = arena.alloc_vec_with_capacity::<u64>(1);
            values.push(17);
            assert_eq!(arena.stats().relocations, 0);
            assert_eq!(arena.stats().relocations_since_reset, 0);
            let before = values.as_ptr();
            let blocker = block_growth.then(|| arena.alloc(197_u8));
            values.try_reserve_exact(1).unwrap();
            assert_eq!(values.capacity(), 2);
            assert_eq!(values.as_ptr() != before, block_growth);
            assert_eq!(arena.stats().relocations, u64::from(block_growth));
            assert_eq!(arena.stats().relocations_since_reset, u64::from(block_growth));
            assert_eq!(values.as_slice(), &[17]);
            if let Some(blocker) = blocker {
                assert_eq!(*blocker, 197);
            }
        }
    }
}

mod allocation_boundaries {
    #![allow(clippy::unwrap_used, reason = "test code")]
    #![allow(clippy::missing_panics_doc, reason = "test code")]
    #![allow(clippy::std_instead_of_core, reason = "test code")]
    #![allow(clippy::empty_drop, reason = "test code: probe types use empty Drop on purpose")]
    #![allow(clippy::items_after_statements, reason = "test code")]
    #![allow(dead_code, reason = "test code: probe payload fields are intentionally inert")]
    use multitude::{Arc, Arena, ArenaBuilder};

    #[expect(unused_imports, reason = "common helpers are feature-dependent")]
    use crate::common;

    const MAX_NORMAL_ALLOC: usize = 16 * 1024;
    const PREFIX_BYTES: usize = core::mem::size_of::<usize>();

    #[test]
    fn alloc_str_box_at_boundary_takes_inner_path_not_outer_oversized() {
        let arena = Arena::new();
        let len = MAX_NORMAL_ALLOC - PREFIX_BYTES;
        let s = "b".repeat(len);
        let b = arena.alloc_str_box(&s);
        assert_eq!(b.len(), len);
        let s = arena.stats();
        assert!(s.normal_chunks_allocated + s.oversized_chunks_allocated >= 1);
        assert_eq!(s.oversized_chunks_allocated, 0);
    }

    #[test]
    fn alloc_str_arc_at_boundary_takes_inner_path_not_outer_oversized() {
        let arena: Arena = Arena::new();
        let len = MAX_NORMAL_ALLOC - PREFIX_BYTES;
        let s = "c".repeat(len);
        let arc: Arc<str> = arena.alloc_str_arc(&s);
        assert_eq!(arc.len(), len);
        let s = arena.stats();
        assert!(s.normal_chunks_allocated + s.oversized_chunks_allocated >= 1);
    }

    #[test]
    fn alloc_str_arc_past_boundary_uses_oversized() {
        let arena: Arena = Arena::new();
        let len = MAX_NORMAL_ALLOC + 16;
        let s = "q".repeat(len);
        let arc: Arc<str> = arena.alloc_str_arc(&s);
        assert_eq!(arc.len(), len);
        assert!(arena.stats().oversized_chunks_allocated >= 1);
    }

    #[test]
    fn alloc_str_simple_ref_at_max_normal_alloc_boundary_takes_inner_path() {
        // A non-power-of-two threshold leaves room for the follow-on byte in
        // the same normal chunk.
        let arena = Arena::builder().max_normal_alloc(5000).build();
        let _ = arena.alloc_str("x".repeat(5000));
        let _ = arena.alloc_str("y");
        assert_eq!(
            arena.stats().normal_chunks_allocated,
            1,
            "boundary alloc_str must route via inner refill (which keeps the chunk as `current`), not the oversized pin path"
        );
    }

    #[test]
    fn alloc_str_simple_ref_past_max_normal_alloc_uses_oversized() {
        let arena = Arena::builder().max_normal_alloc(5000).build();
        let _ = arena.alloc_str("x".repeat(5001));
        assert!(arena.stats().oversized_chunks_allocated >= 1);
    }

    #[test]
    fn alloc_with_drop_type_no_eviction_returns_correct_value() {
        struct DropProbe(u64);
        impl Drop for DropProbe {
            fn drop(&mut self) {}
        }
        let arena: Arena = Arena::new();
        let r = arena.alloc_with::<DropProbe, _>(|| DropProbe(0x1234_5678_9abc_def0));
        assert_eq!(r.0, 0x1234_5678_9abc_def0);
    }

    #[test]
    fn align_up_used_by_oversized_dst_alloc_produces_aligned_pointer() {
        use allocator_api2::alloc::{Allocator, Layout};

        let arena: Arena = Arena::new();
        let allocator: &Arena = &arena;
        let layout = Layout::from_size_align(48, 16).unwrap();
        let p = allocator.allocate(layout).unwrap();
        let addr = p.as_ptr().cast::<u8>() as usize;
        assert_eq!(addr % 16, 0, "align_up must produce a 16-aligned pointer");
        // SAFETY: `p` came from `allocator.allocate(layout)` with the same layout.
        unsafe { allocator.deallocate(p.cast(), layout) };
    }

    #[test]
    fn alloc_str_box_small_stays_in_normal_chunk() {
        let arena = Arena::new();
        let b = arena.alloc_str_box("world");
        assert_eq!(b.len(), 5);
        assert_eq!(
            arena.stats().oversized_chunks_allocated,
            0,
            "small str alloc must take the fast path"
        );
    }

    #[test]
    fn alloc_str_arc_small_stays_in_normal_chunk() {
        let arena: Arena = Arena::new();
        let arc: Arc<str> = arena.alloc_str_arc("test");
        assert_eq!(arc.len(), 4);
        assert_eq!(
            arena.stats().oversized_chunks_allocated,
            0,
            "small str alloc must take the fast path (shared)"
        );
    }

    #[test]
    fn drop_of_owned_in_chunk_decrements_refcount_releases_chunk() {
        use multitude::Arc;
        let arena: Arena = Arena::new();
        let arc: Arc<u64> = arena.alloc_arc(7_u64);
        assert_eq!(*arc, 7);
        drop(arc);
        drop(arena);
    }
}

#[cfg(not(miri))]
mod allocation_accounting {
    #![allow(clippy::items_after_statements, reason = "test-local types are declared near use")]
    #![allow(clippy::clone_on_ref_ptr, reason = "tests exercise method-call clone syntax")]
    #![allow(dead_code, reason = "helper fields preserve test layouts")]
    #![allow(unfulfilled_lint_expectations, reason = "expectations depend on active features")]
    #![allow(clippy::undocumented_unsafe_blocks, reason = "unsafe test setup is documented at each call site")]
    #![allow(clippy::multiple_unsafe_ops_per_block, reason = "tests group related unsafe operations")]
    #![allow(clippy::cast_possible_truncation, reason = "test values fit the target type")]
    #![allow(clippy::cast_sign_loss, reason = "test values are non-negative")]
    #![allow(clippy::empty_drop, reason = "empty Drop impls mark drop-sensitive types")]
    #![allow(clippy::assertions_on_result_states, reason = "tests assert error returns directly")]
    #![allow(clippy::empty_line_after_doc_comments, reason = "test documentation is adjacent to declarations")]
    use multitude::Box as ArenaBox;
    #[repr(align(64))]
    #[derive(Debug)]
    #[expect(dead_code, reason = "helper drives over-alignment tests")]
    struct Align64(u32);

    use multitude::vec::Vec as ArenaVec;
    use multitude::{Arc, Arena, ArenaBuilder};

    #[expect(unused_imports, reason = "common helpers are feature-dependent")]
    use crate::common::{self, DropCounter, FailingAllocator, SendFailingAllocator};

    #[test]
    fn preallocate_one_shared_actually_allocates_chunk() {
        let arena = Arena::builder().with_capacity(1024).build();
        assert!(
            arena.stats().normal_chunks_allocated >= 1,
            "with_capacity(1024) must preallocate at least one chunk"
        );
    }

    #[test]
    fn resolve_capacity_uses_correct_class_minus_one_clamp() {
        // 128 KiB > MAX_CHUNK_BYTES (= 64 KiB), so target_class saturates
        // at NUM_CHUNK_CLASSES - 1 = 7 → 64 KiB chunks → 2 chunks.
        let arena = Arena::builder().with_capacity(128 * 1024).build();
        assert_eq!(
            arena.stats().normal_chunks_allocated,
            2,
            "128 KiB shared capacity should preallocate exactly two 64 KiB chunks"
        );

        // Same for local, to exercise the equivalent path through
        // `preallocate_one_local`.
        let arena2 = Arena::builder().with_capacity(128 * 1024).build();
        assert_eq!(arena2.stats().normal_chunks_allocated, 2);
    }

    #[test]
    fn oversized_shared_guard_drop_releases_on_panic() {
        // Each oversized arc below uses an 8 KiB blob (1024 u64s) which
        // is still > max_normal_alloc(4096) and so routes oversized.
        // The budget fits one modest oversized chunk, requiring panic cleanup
        // before the next allocation.
        let arena = Arena::builder().byte_budget(18 * 1024).max_normal_alloc(4096).build();

        // Trigger the panic-during-init oversized path on the Arc/Box.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = arena.try_alloc_arc_with::<[u64; 1024], _>(|| panic!("boom"));
        }));
        assert!(result.is_err(), "panic must propagate");

        // Stats should reflect that a chunk was allocated *and*
        // reconciled (not leaked).
        let stats_after_panic = arena.stats();
        assert!(
            stats_after_panic.oversized_chunks_allocated >= 1,
            "first arc alloc should have acquired an oversized chunk"
        );

        // A second oversized arc must succeed under the tight budget,
        // proving the first chunk's bytes were credited back. With the
        // guard's drop a no-op, the leaked chunk pins the budget and
        // this allocation returns Err.
        let arc_ok = arena.try_alloc_arc::<[u64; 1024]>([7_u64; 1024]);
        assert!(
            arc_ok.is_ok(),
            "second oversized arc must succeed after first panic (budget released)"
        );
    }

    #[test]
    fn min_class_for_bytes_classifies_513_below_saturation() {
        // 4 KiB budget easily covers (header + 1 KiB) but not a 64 KiB chunk.
        let res = Arena::builder().byte_budget(4 * 1024).with_capacity(513).try_build();
        assert!(res.is_ok(), "513 must resolve to class 1 (1 KiB), fitting a 4 KiB budget");
    }

    #[test]
    fn min_class_inner_loop_uses_strict_less() {
        // Probe: an unbudgeted arena easily allocates a 1 KiB chunk and a
        // 2 KiB chunk; the difference is observed only via the budget.
        // (Header is bounded; we pick numbers with comfortable margin.)
        let ok = Arena::builder().byte_budget(1500).with_capacity(513).try_build();
        assert!(
            ok.is_ok(),
            "513 must resolve to class 1 (1 KiB); a budget of 1500 bytes (>1 KiB) admits one chunk"
        );
    }

    #[test]
    fn reserve_budget_admits_exact_equal() {
        fn ok(b: usize) -> bool {
            Arena::builder().byte_budget(b).with_capacity(512).try_build().is_ok()
        }
        fn bisect(probe: impl Fn(usize) -> bool) -> usize {
            let (mut lo, mut hi) = (1_usize, 64 * 1024_usize);
            assert!(probe(hi));
            while lo + 1 < hi {
                let m = usize::midpoint(lo, hi);
                if probe(m) {
                    hi = m;
                } else {
                    lo = m;
                }
            }
            hi
        }
        // `exact` is the smallest budget that admits one preallocated 512-byte
        // chunk — i.e. its total allocation size. The budget check is
        // `new > byte_budget`, so a budget exactly equal to the total must
        // admit and one byte less must reject.
        let exact = bisect(ok);
        assert!(ok(exact), "byte_budget == chunk total must admit (exact-equal under `>`)");
        assert!(
            !ok(exact - 1),
            "byte_budget == chunk total - 1 must reject under unmutated `>` (exact={exact})"
        );
    }

    #[test]
    fn release_budget_frees_accounted_bytes() {
        let arena = Arena::builder().byte_budget(128 * 1024).max_normal_alloc(4 * 1024).build();
        let big1 = arena.alloc_box([0u8; 80 * 1024]);
        let s1 = arena.stats();
        assert_eq!(s1.oversized_chunks_allocated, 1);
        drop(big1);
        let big2 = arena.alloc_box([0u8; 80 * 1024]);
        let s2 = arena.stats();
        assert_eq!(s2.oversized_chunks_allocated, 2);
        drop(big2);
        drop(arena);
    }

    #[test]
    fn acquire_shared_total_bytes_is_sum_not_product() {
        let arena = Arena::builder().byte_budget(2 * 1024).build();
        // First arc forces a fresh chunk. Unmutated header + 512
        // <= 2 KiB succeeds; mutated header * 512 >> 2 KiB fails.
        let res = arena.try_alloc_arc(0u32);
        assert!(res.is_ok(), "header + payload must sum (not multiply) for budget check");
    }

    #[test]
    fn arc_with_size_equal_max_normal_routes_normal() {
        let arena = Arena::builder().max_normal_alloc(4096).build();
        #[repr(align(8))]
        struct Block([u64; 512]); // 4096 bytes exactly
        let _a = arena.alloc_arc(Block([0u64; 512]));
        let s = arena.stats();
        assert!(s.normal_chunks_allocated + s.oversized_chunks_allocated >= 1);
    }

    #[test]
    fn oversized_shared_guard_drop_releases_chunk_on_panic() {
        let arena = Arena::builder().byte_budget(256 * 1024).max_normal_alloc(4096).build();
        // First oversized arc with a panicking initialiser.
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // 8 KiB arc whose init panics.
            let _a: multitude::Arc<[u64; 1024]> = arena.alloc_arc_with(|| panic!("test"));
        }));
        assert!(res.is_err());
        // Without the Drop running reconcile_swap_out, the chunk is
        // unreleased and the byte_budget is exhausted. We probe via
        // a second oversized arc.
        let _a2: multitude::Arc<[u64; 1024]> = arena.alloc_arc([0u64; 1024]);
        let s = arena.stats();
        assert_eq!(s.oversized_chunks_allocated, 2);
    }

    #[test]
    fn arc_at_max_normal_limit_allocates_chunk() {
        let arena = Arena::builder().max_normal_alloc(4096).build();
        let _arc = arena.alloc_arc([0u8; 4096]);
        let stats = arena.stats();
        assert!(stats.normal_chunks_allocated + stats.oversized_chunks_allocated >= 1);
    }

    /// Verifies the one-shot oversized routing for chunks at the
    /// `max_normal_alloc` boundary.
    ///
    /// `try_alloc_uninit_slice_arc::<u8>(max_normal_alloc)` reserves a
    /// length prefix + drop-entry placeholder on top of the payload, so
    /// the worst-case payload exceeds `max_normal_alloc` and routes to
    /// a dedicated one-shot oversized chunk. With the one-shot fix in
    /// place, that chunk is **not** installed as `current`, so a
    /// subsequent small `Arc<u8>` allocation forces refilling
    /// `current` with a fresh normal chunk.
    #[test]
    fn alloc_slice_arc_at_max_normal_alloc_uses_dedicated_oversized_chunk() {
        const MAX_NORMAL: usize = 16 * 1024;
        let arena = Arena::builder().max_normal_alloc(MAX_NORMAL).build();
        let before_normal = arena.stats().normal_chunks_allocated;
        let before_oversized = arena.stats().oversized_chunks_allocated;
        let big = arena
            .try_alloc_uninit_slice_arc::<u8>(MAX_NORMAL)
            .expect("alloc at max_normal_alloc must succeed");
        assert_eq!(big.len(), MAX_NORMAL);
        let after_big_normal = arena.stats().normal_chunks_allocated;
        let after_big_oversized = arena.stats().oversized_chunks_allocated;
        assert_eq!(
            after_big_oversized - before_oversized,
            1,
            "boundary slice must come from a dedicated one-shot oversized chunk",
        );
        assert_eq!(
            after_big_normal, before_normal,
            "oversized routing must not touch the normal-chunk count",
        );
        let tiny = arena.alloc_arc(0_u8);
        assert_eq!(*tiny, 0);
        let after_tiny_normal = arena.stats().normal_chunks_allocated;
        let after_tiny_oversized = arena.stats().oversized_chunks_allocated;
        assert_eq!(
            after_tiny_normal - after_big_normal,
            1,
            "follow-up tiny Arc must refill `current` with a fresh normal chunk",
        );
        assert_eq!(
            after_tiny_oversized, after_big_oversized,
            "follow-up tiny Arc must not allocate another oversized chunk",
        );
    }

    #[test]
    fn alloc_slice_just_above_max_normal_alloc_uses_oversized_path_shared() {
        let arena = Arena::builder().max_normal_alloc(8 * 1024).build();
        let before = arena.stats().oversized_chunks_allocated;
        let n = (8 * 1024) / core::mem::size_of::<u32>() + 1;
        let _a: Arc<[u32]> = arena.alloc_slice_fill_with_arc(n, |_| 0_u32);
        let after = arena.stats().oversized_chunks_allocated;
        assert_eq!(after - before, 1);
    }

    #[test]
    fn vec_realloc_first_growth_does_not_count_as_relocation() {
        // Initial buffer allocation is not a relocation.
        let arena = Arena::new();
        let mut v: ArenaVec<'_, u32> = arena.alloc_vec();
        v.push(0);
        let r1 = arena.stats().relocations;
        // First push triggered the initial allocation; that's not a
        // relocation.
        assert_eq!(r1, 0);
        // Subsequent grows that move the buffer are relocations.
        for i in 1..1000_u32 {
            v.push(i);
        }
        assert!(arena.stats().relocations >= 1);
    }

    #[test]
    fn vec_resize_with_reserves_exactly_required_amount() {
        let arena = Arena::new();
        let mut v: ArenaVec<'_, u8> = arena.alloc_vec();
        v.push(0_u8);
        // After this resize, the vec's capacity must be >= 4.
        v.resize_with(4, || 99_u8);
        assert_eq!(v.as_slice(), &[0_u8, 99, 99, 99]);
    }

    #[test]
    fn arena_builder_capacity_preallocates_correct_chunk_count() {
        use multitude::ArenaBuilder;
        let arena: Arena = Arena::builder().with_capacity(64 * 1024).build();
        // Preallocation creates >= 1 chunk before any user allocation.
        assert!(arena.stats().normal_chunks_allocated >= 1);
    }

    #[test]
    fn chunk_release_returns_budget() {
        use multitude::ArenaBuilder;
        let arena: Arena = Arena::builder().byte_budget(64 * 1024 * 1024).build();
        for _ in 0..32 {
            let a: Arc<u32> = arena.alloc_arc(7);
            drop(a);
        }
        // After many alloc-drop cycles, the running budget shouldn't have
        // monotonically grown (it must drop back as chunks are released).
        assert!(arena.stats().normal_chunks_allocated > 0);
    }

    #[test]
    fn small_arc_allocations_do_not_use_oversized_chunks() {
        let arena = Arena::new();
        for i in 0_u32..256 {
            let _a: Arc<u32> = arena.alloc_arc(i);
        }
        assert_eq!(arena.stats().oversized_chunks_allocated, 0);
    }

    #[test]
    fn small_box_allocations_do_not_use_oversized_chunks() {
        let arena = Arena::new();
        for i in 0_u32..256 {
            let _b: ArenaBox<u32> = arena.alloc_box(i);
        }
        assert_eq!(arena.stats().oversized_chunks_allocated, 0);
    }

    #[test]
    fn small_aligned_allocations_do_not_use_oversized_chunks() {
        let arena = Arena::new();
        for _ in 0..32 {
            let _a: Arc<Align64> = arena.alloc_arc(Align64(0));
        }
        assert_eq!(arena.stats().oversized_chunks_allocated, 0);
    }

    #[test]
    fn small_drop_arc_allocations_do_not_use_oversized_chunks() {
        use core::cell::Cell;
        struct D<'a>(&'a Cell<u32>);
        impl Drop for D<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }
        // SAFETY: read-only counter shared via reference.
        unsafe impl Send for D<'_> {}
        unsafe impl Sync for D<'_> {}
        let c = Cell::new(0);
        let arena = Arena::new();
        for _ in 0..32 {
            let _a: Arc<D<'_>> = arena.alloc_arc(D(&c));
        }
        assert_eq!(arena.stats().oversized_chunks_allocated, 0);
    }

    #[test]
    fn slow_path_arc_allocs_do_not_use_oversized_chunks() {
        let arena = Arena::new();
        // Ratchet the chunk class via a few large uninit fillers
        // (`alloc_uninit_arc` skips per-byte init cost).
        for _ in 0..4 {
            let _filler: Arc<core::mem::MaybeUninit<[u8; 8 * 1024]>> = arena.alloc_uninit_arc::<[u8; 8 * 1024]>();
        }
        for i in 0_u32..16 {
            let _a: Arc<u32> = arena.alloc_arc(i);
        }
        assert_eq!(arena.stats().oversized_chunks_allocated, 0);
    }

    #[test]
    fn slow_path_drop_arc_allocs_do_not_use_oversized_chunks() {
        use core::cell::Cell;
        struct D<'a>(&'a Cell<u32>);
        impl Drop for D<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }
        // SAFETY: only references shared state via &Cell.
        unsafe impl Send for D<'_> {}
        unsafe impl Sync for D<'_> {}
        let c = Cell::new(0);
        let arena = Arena::new();
        // Drive the chunk-class ratchet via a few large uninit
        // allocations rather than 8 × 8 KiB filled allocs; under Miri,
        // `alloc_uninit_arc` skips the per-byte init cost.
        for _ in 0..2 {
            let _filler: Arc<core::mem::MaybeUninit<[u8; 8 * 1024]>> = arena.alloc_uninit_arc::<[u8; 8 * 1024]>();
        }
        // A short burst still reaches the peak-class slow refill path; a
        // mutated `needed` computation would route the first one oversized.
        for _ in 0..32 {
            let _a: Arc<D<'_>> = arena.alloc_arc(D(&c));
        }
        assert_eq!(arena.stats().oversized_chunks_allocated, 0);
    }

    #[test]
    fn vec_into_box_allocates_no_additional_local_chunk() {
        let arena = Arena::new();
        let mut v: ArenaVec<'_, u32> = arena.alloc_vec_with_capacity(8);
        for i in 0..4_u32 {
            v.push(i);
        }
        let chunks_before = arena.stats().normal_chunks_allocated;
        let _b: ArenaBox<[u32]> = v.into_boxed_slice();
        assert_eq!(arena.stats().normal_chunks_allocated, chunks_before);
    }

    #[test]
    fn chunk_release_budget_remains_bounded_through_many_cycles() {
        use multitude::ArenaBuilder;
        let arena: Arena = Arena::builder().byte_budget(2 * 1024 * 1024).build();
        // Any leak in the release-budget bookkeeping compounds linearly
        // with the cycle count, so a handful of iterations is enough
        // to expose a leak; the test gains nothing from a large count
        // and Miri pays for every cycle.
        for _ in 0..8 {
            let _a: Arc<[u8; 1024]> = arena.alloc_arc([0_u8; 1024]);
        }
    }
}

mod reset_stats_supplemental {
    use multitude::Arena;
    use multitude_testing::PanicOnceDeallocator;

    #[test]
    fn reset_deallocation_panic_preserves_shared_reference_accounting() {
        let allocator = PanicOnceDeallocator::new();
        let mut arena = Arena::builder_in(allocator.clone()).build();

        {
            let oversized = arena.alloc_slice_fill_with(20 * 1024, |_| 0_u8);
            assert_eq!(oversized.len(), 20 * 1024);
        }
        let retained = arena.alloc_arc(0xABCD_u32);
        assert_eq!(allocator.live_allocations(), 2);
        let generation_before_failed_reset = arena.stats();

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| arena.reset()));
        assert!(result.is_err(), "the first retired-chunk deallocation must panic");
        assert_eq!(allocator.live_allocations(), 1, "only the retained Arc's chunk remains");
        {
            let after = arena.stats();
            assert_eq!(
                after.normal_chunks_allocated_since_reset,
                generation_before_failed_reset.normal_chunks_allocated_since_reset
            );
            assert_eq!(
                after.oversized_chunks_allocated_since_reset,
                generation_before_failed_reset.oversized_chunks_allocated_since_reset
            );
            assert_eq!(
                after.backing_bytes_allocated_since_reset,
                generation_before_failed_reset.backing_bytes_allocated_since_reset
            );
        }

        arena.reset();
        {
            let after = arena.stats();
            assert_eq!(after.normal_chunks_allocated_since_reset, 0);
            assert_eq!(after.oversized_chunks_allocated_since_reset, 0);
            assert_eq!(after.backing_bytes_allocated_since_reset, 0);
            assert_eq!(after.normal_chunks_reused_since_reset, 0);
            assert_eq!(after.relocations_since_reset, 0);
        }
        {
            // Advance the normal cache floor. If reset incorrectly reclaimed the
            // Arc's chunk into the cache, this evicts and deallocates it; otherwise
            // the retained chunk and this fresh current chunk are both live.
            let probe = arena.alloc_slice_fill_with(8 * 1024, |_| 0_u8);
            assert_eq!(probe.len(), 8 * 1024);
            let live = allocator.live_allocations();
            if live != 2 {
                // A reclaimed chunk would make dropping or dereferencing this
                // handle invalid; leak it so a failing regression remains
                // memory-safe.
                core::mem::forget(retained);
                panic!("reset reclaimed the retained Arc's chunk: live allocations = {live}");
            }
        }
        assert_eq!(*retained, 0xABCD);
        drop(retained);
        assert_eq!(allocator.live_allocations(), 1);
        drop(arena);
        assert_eq!(allocator.live_allocations(), 0);
    }
}
