// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public behavior tests for the local arena slow and fallback paths.

#![allow(
    clippy::allow_attributes,
    clippy::assertions_on_result_states,
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cast_ptr_alignment,
    clippy::items_after_statements,
    clippy::manual_assert,
    clippy::manual_assert_eq,
    clippy::multiple_unsafe_ops_per_block,
    clippy::ref_as_ptr,
    clippy::undocumented_unsafe_blocks,
    clippy::unwrap_used,
    reason = "focused integration-test fixtures use compact checked setup"
)]

use core::alloc::Layout;
use core::cell::{Cell, RefCell};
use core::mem::ManuallyDrop;
use core::ops::Deref;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use allocator_api2::alloc::{Allocator, Global};
use multitude::LocalArena;
use multitude_testing as common;

use crate::common::{FailingAllocator, TrackingAllocator};

#[test]
fn macro_dispatch_supports_shared_local_and_dereferencing_arenas() {
    use multitude::__private::MacroArena;

    let shared = multitude::Arena::new();
    let shared_reserved = MacroArena::alloc_vec_with_capacity::<u32>(&shared, 4);
    assert!(shared_reserved.capacity() >= 4);

    let local = LocalArena::new();

    struct ArenaRef<'a>(&'a LocalArena);

    impl Deref for ArenaRef<'_> {
        type Target = LocalArena;

        fn deref(&self) -> &Self::Target {
            self.0
        }
    }

    let wrapped = ArenaRef(&local);
    let wrapped_reserved = MacroArena::alloc_vec_with_capacity::<u8>(&wrapped, 11);
    assert!(wrapped_reserved.capacity() >= 11);

    let reserved = MacroArena::alloc_vec_with_capacity::<u16>(&local, 7);
    assert!(reserved.capacity() >= 7);
    let default_vec = MacroArena::alloc_vec::<u8>(&local);
    assert!(default_vec.is_empty());
    let string = MacroArena::alloc_string(&local);
    assert!(string.is_empty());
}

#[test]
fn builder_rejects_invalid_ranges_and_preserves_requested_capacity() {
    for invalid in [0, 1, 4095] {
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                let _ = LocalArena::builder().max_normal_alloc(invalid).build();
            }))
            .is_err()
        );
    }

    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _ = LocalArena::builder().with_capacity(1).build();
        }))
        .is_err()
    );

    let mut local = LocalArena::builder().with_capacity(512).build();
    assert_eq!(*local.alloc(1_u8), 1);
    local.reset();

    let values = local.alloc_vec_with_capacity::<u16>(13);
    assert!(values.capacity() >= 13);
}

#[test]
fn local_box_drops_release_tight_budget_for_multiple_refills() {
    let arena = LocalArena::builder().with_capacity(65_536).byte_budget(65_536).build();

    // 24 x 8 KiB allocations (~192 KiB) cross three refills within the 64 KiB budget.
    for _ in 0..24 {
        drop(arena.try_alloc_box([0_u8; 8192]).unwrap());
    }
}

#[test]
fn constructors_builder_and_debug_accept_all_public_options() {
    let arena = LocalArena::new();
    let fallible = LocalArena::try_new().unwrap();
    let custom = LocalArena::try_new_in(Global).unwrap();
    let default: LocalArena = LocalArena::default();
    assert_eq!(
        (*arena.alloc(1_u8), *fallible.alloc(2_u8), *custom.alloc(3_u8), *default.alloc(4_u8)),
        (1, 2, 3, 4)
    );
    let _: &Global = arena.allocator();

    let builder = LocalArena::builder()
        .max_normal_alloc(8192)
        .byte_budget(64 * 1024)
        .with_capacity(512)
        .allocator_in(Global);
    assert!(!format!("{builder:?}").is_empty());
    let built = builder.build();
    assert!(!format!("{built:?}").is_empty());
    assert_eq!(*built.alloc(11_u32), 11);

    let preallocated = LocalArena::builder_in(FailingAllocator::new(0))
        .with_capacity(512)
        .try_build()
        .unwrap_err();
    assert!(!preallocated.to_string().is_empty());

    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            _ = LocalArena::builder_in(FailingAllocator::new(0)).with_capacity(512).build();
        }))
        .is_err()
    );
}

#[test]
fn fallible_scalar_and_owner_allocations_report_backing_failure() {
    let arena = LocalArena::new_in(FailingAllocator::new(0));
    let called = Cell::new(false);
    assert!(arena.try_alloc(1_u32).is_err());
    assert!(
        arena
            .try_alloc_with(|| {
                called.set(true);
                2_u32
            })
            .is_err()
    );
    assert!(!called.get());
    assert!(arena.try_alloc_box(3_u32).is_err());
    assert!(arena.try_alloc_box_with(|| 4_u32).is_err());
    assert!(arena.try_alloc_rc(5_u32).is_err());
    assert!(arena.try_alloc_rc_with(|| 6_u32).is_err());
    assert!(arena.try_alloc_box_pin(7_u32).is_err());
    assert!(arena.try_alloc_box_pin_with(|| 8_u32).is_err());
    assert!(arena.try_alloc_rc_pin(9_u32).is_err());
    assert!(arena.try_alloc_rc_pin_with(|| 10_u32).is_err());
    _ = arena.try_alloc_box(()).unwrap_err();
}

#[test]
fn pinned_scalar_constructors_preserve_values() {
    let arena = LocalArena::new();
    assert_eq!(*arena.alloc_box_pin(1_u32), 1);
    assert_eq!(*arena.alloc_box_pin_with(|| 2_u32), 2);
    assert_eq!(*arena.alloc_rc_pin(3_u32), 3);
    assert_eq!(*arena.alloc_rc_pin_with(|| 4_u32), 4);
    assert_eq!(*arena.try_alloc_rc_pin(5_u32).unwrap(), 5);
    assert_eq!(*arena.try_alloc_rc_pin_with(|| 6_u32).unwrap(), 6);
}

#[test]
fn oversized_aligned_and_zero_sized_values_use_owned_chunks() {
    #[repr(align(64))]
    struct Aligned(u64);

    #[repr(align(8192))]
    struct WideZst;

    #[repr(align(32768))]
    struct Rejected;

    let arena = LocalArena::builder().max_normal_alloc(4096).build();
    let aligned = arena.alloc(Aligned(17));
    assert_eq!(aligned.0, 17);
    assert_eq!(aligned.as_ref() as *const Aligned as usize % 64, 0);

    let large = arena.alloc([9_u8; 8192]);
    assert_eq!(large[8191], 9);
    let box_large = arena.alloc_box([8_u8; 8192]);
    assert_eq!(box_large[4096], 8);
    let rc_large = arena.alloc_rc([7_u8; 8192]);
    assert_eq!(rc_large[1], 7);

    assert_eq!(arena.alloc_box(WideZst).as_ptr().addr() % 8192, 0);
    assert_eq!(arena.alloc_rc(WideZst).as_ptr().addr() % 8192, 0);
    assert!(arena.try_alloc(Rejected).is_err());
    assert!(arena.try_alloc_box(Rejected).is_err());
    assert!(arena.try_alloc_rc(Rejected).is_err());
}

#[test]
fn detached_owners_keep_their_chunks_after_the_arena_drops() {
    let (boxed, shared, large_boxed, large_shared) = {
        let arena = LocalArena::builder().max_normal_alloc(4096).build();
        (
            arena.alloc_box(41_u32),
            arena.alloc_rc(43_u32),
            arena.alloc_box([5_u8; 8192]),
            arena.alloc_rc([7_u8; 8192]),
        )
    };

    assert_eq!((*boxed, *shared), (41, 43));
    assert_eq!((large_boxed[0], large_shared[8191]), (5, 7));
    drop(boxed);
    drop(shared);
    drop(large_boxed);
    drop(large_shared);
}

#[test]
fn string_owners_cover_empty_normal_oversized_and_failure_paths() {
    let arena = LocalArena::builder().max_normal_alloc(4096).build();
    assert!(arena.try_alloc_str("").unwrap().is_empty());
    assert!(arena.try_alloc_str("borrowed").unwrap().as_ref() == "borrowed");

    assert_eq!(&*arena.alloc_str_rc("rc"), "rc");
    assert_eq!(&*arena.try_alloc_str_rc("try rc").unwrap(), "try rc");
    assert_eq!(&*arena.try_alloc_str_box("box").unwrap(), "box");
    assert_eq!(&*arena.alloc_str_box("empty?"), "empty?");

    let large = "x".repeat(8192);
    assert_eq!(arena.try_alloc_str(&large).unwrap().len(), large.len());
    assert_eq!(arena.try_alloc_str_rc(&large).unwrap().len(), large.len());
    assert_eq!(arena.try_alloc_str_box(&large).unwrap().len(), large.len());

    let failing = LocalArena::new_in(FailingAllocator::new(0));
    assert!(failing.try_alloc_str("x").is_err());
    assert!(failing.try_alloc_str_rc("x").is_err());
    assert!(failing.try_alloc_str_box("x").is_err());
    _ = failing.try_alloc_str("x".repeat(8192)).unwrap_err();
}

#[cfg(feature = "stats")]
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
fn oversized_string_allocation_reports_backing_failure() {
    let arena = LocalArena::builder_in(FailingAllocator::new(0)).max_normal_alloc(4096).build();

    _ = arena.try_alloc_str("x".repeat(8192)).unwrap_err();
}

#[test]
fn owned_slices_cover_empty_zst_clone_fill_and_owner_families() {
    #[derive(Clone, Copy)]
    struct Zst;

    let arena = LocalArena::builder().max_normal_alloc(4096).build();
    assert!(arena.alloc_slice_copy::<u32>(&[]).is_empty());
    assert!(arena.alloc_slice_clone::<String>(&[]).is_empty());
    assert!(arena.alloc_slice_fill_with::<u8, _>(0, |_| unreachable!()).is_empty());
    assert!(arena.alloc_slice_fill_iter::<u8, _>(core::iter::empty()).is_empty());
    assert_eq!(arena.alloc_slice_copy([Zst, Zst]).len(), 2);

    let cloned = [String::from("a"), String::from("b")];
    assert_eq!(&*arena.try_alloc_slice_clone_box(&cloned).unwrap(), &cloned);
    assert_eq!(&*arena.alloc_slice_clone_rc(&cloned), &cloned);
    assert_eq!(&*arena.try_alloc_slice_fill_iter_box(4_u32..8).unwrap(), &[4, 5, 6, 7]);
    assert_eq!(&*arena.try_alloc_slice_fill_with_box(3, |index| index + 1).unwrap(), &[1, 2, 3]);
    assert_eq!(&*arena.alloc_slice_fill_with_rc(3, |index| index + 4), &[4, 5, 6]);
    assert_eq!(&*arena.try_alloc_slice_fill_iter_rc(8_u32..10).unwrap(), &[8, 9]);
    assert_eq!(&*arena.alloc_slice_fill_with_box_pin(2, |index| index), &[0, 1]);
    assert_eq!(&*arena.try_alloc_slice_fill_with_box_pin(2, |index| index + 2).unwrap(), &[2, 3]);
    assert_eq!(&*arena.alloc_slice_fill_with_rc_pin(2, |index| index + 5), &[5, 6]);
    assert_eq!(&*arena.try_alloc_slice_fill_with_rc_pin(2, |index| index + 7).unwrap(), &[7, 8]);
}

#[test]
fn oversized_slices_cover_copy_clone_closure_and_iterator_refills() {
    let arena = LocalArena::builder().max_normal_alloc(4096).with_capacity(4096).build();
    let source: Vec<_> = (0_u32..5000).collect();
    assert_eq!(arena.try_alloc_slice_copy(&source).unwrap().len(), source.len());
    assert_eq!(arena.try_alloc_slice_clone(&source).unwrap().len(), source.len());
    assert_eq!(arena.try_alloc_slice_copy_rc(&source).unwrap().len(), source.len());
    assert_eq!(arena.try_alloc_slice_fill_with(5000, |index| index as u32).unwrap()[4999], 4999);
    assert_eq!(arena.try_alloc_slice_fill_iter(0_u32..5000).unwrap()[4999], 4999);

    assert_eq!(arena.alloc_slice_copy_box(&source).len(), source.len());
    assert_eq!(arena.alloc_slice_clone_box(&source).len(), source.len());
    assert_eq!(arena.alloc_slice_fill_with_box(5000, |index| index as u32).len(), 5000);
    assert_eq!(arena.alloc_slice_fill_iter_box(0_u32..5000).len(), 5000);

    assert_eq!(arena.alloc_slice_copy_rc(&source).len(), source.len());
    assert_eq!(arena.alloc_slice_clone_rc(&source).len(), source.len());
    assert_eq!(arena.alloc_slice_fill_with_rc(5000, |index| index as u32).len(), 5000);
    assert_eq!(arena.alloc_slice_fill_iter_rc(0_u32..5000).len(), 5000);
}

#[test]
fn prefixed_smart_slice_refill_reserves_every_payload_byte() {
    let arena = LocalArena::builder().max_normal_alloc(4096).build();
    let slice = arena.alloc_slice_fill_with_rc(200, |index| [index as u64; 4]);

    assert_eq!(slice[0], [0; 4]);
    assert_eq!(slice[199], [199; 4]);
}

#[cfg(feature = "stats")]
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

#[cfg(feature = "stats")]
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

#[cfg(feature = "stats")]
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

#[cfg(feature = "stats")]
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

#[cfg(feature = "stats")]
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
fn oversized_owned_copy_and_noncopy_slices_preserve_contents() {
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct NonCopy(u64);

    let arena = LocalArena::builder().max_normal_alloc(4096).build();
    let copied: Vec<_> = (0_u64..2048).map(|value| value * 3).collect();
    let boxed = arena.try_alloc_slice_copy_box(&copied).unwrap();
    assert_eq!(&*boxed, copied);

    let cloned: Vec<_> = (0_u64..2048).map(NonCopy).collect();
    let slice = arena.alloc_slice_clone(&cloned);
    assert_eq!(&*slice, cloned);
}

#[test]
fn failing_slice_allocations_report_errors_without_initializing() {
    let arena = LocalArena::new_in(FailingAllocator::new(0));
    assert!(arena.try_alloc_slice_copy::<u32>(&[1, 2]).is_err());
    assert!(arena.try_alloc_slice_clone(&[String::from("a")]).is_err());
    assert!(arena.try_alloc_slice_fill_with::<u32, _>(2, |index| index as u32).is_err());
    assert!(arena.try_alloc_slice_fill_iter(1_u32..3).is_err());
    assert!(arena.try_alloc_slice_copy_box::<u32>(&[1]).is_err());
    assert!(arena.try_alloc_slice_clone_box(&[String::from("a")]).is_err());
    assert!(arena.try_alloc_slice_fill_with_box::<u32, _>(1, |_| 1).is_err());
    assert!(arena.try_alloc_slice_fill_iter_box(1_u32..2).is_err());
    assert!(arena.try_alloc_slice_copy_rc::<u32>(&[1]).is_err());
    assert!(arena.try_alloc_slice_clone_rc(&[String::from("a")]).is_err());
    assert!(arena.try_alloc_slice_fill_with_rc::<u32, _>(1, |_| 1).is_err());
    assert!(arena.try_alloc_slice_fill_iter_rc(1_u32..2).is_err());
}

#[test]
fn oversized_fallible_allocations_propagate_errors() {
    let arena = LocalArena::builder_in(FailingAllocator::new(0)).max_normal_alloc(4096).build();
    let source: Vec<u8> = vec![9; 8192];

    assert!(arena.try_alloc_slice_copy(&source).is_err());
    assert!(arena.try_alloc_slice_clone(&source).is_err());
    assert!(arena.try_alloc_slice_fill_with::<u8, _>(8192, |_| 1).is_err());
    assert!(arena.try_alloc_slice_fill_iter(0_u32..2049).is_err());
    assert!(arena.try_alloc_slice_copy_box(&source).is_err());
    assert!(arena.try_alloc_slice_clone_box(&source).is_err());
    assert!(arena.try_alloc_slice_fill_with_box(8192, |_| 1_u8).is_err());
    assert!(arena.try_alloc_slice_fill_iter_box(0_u32..2049).is_err());
    assert!(arena.try_alloc_slice_copy_rc(&source).is_err());
    assert!(arena.try_alloc_slice_clone_rc(&source).is_err());
    assert!(arena.try_alloc_slice_fill_with_rc(8192, |_| 1_u8).is_err());
    assert!(arena.try_alloc_slice_fill_iter_rc(0_u32..2049).is_err());
    assert!(arena.try_alloc([3_u8; 8192]).is_err());
    assert!(arena.try_alloc_box([4_u8; 8192]).is_err());
    assert!(arena.try_alloc_rc([5_u8; 8192]).is_err());
}

#[test]
fn oversized_reference_allocations_retain_their_backing_chunks() {
    let tracker = TrackingAllocator::new();
    {
        let arena = LocalArena::builder_in(tracker.clone()).max_normal_alloc(4096).build();
        let value = arena.try_alloc([13_u8; 8192]).unwrap();
        let slice = arena.try_alloc_slice_copy([17_u8; 5000]).unwrap();
        assert_eq!((value[0], slice[4999]), (13, 17));
        assert!(tracker.live_chunks() >= 2);
    }

    assert_eq!(tracker.live_chunks(), 0);
}

#[test]
fn over_aligned_zero_sized_values_are_rejected_by_slice_entry_points() {
    #[repr(align(65536))]
    #[derive(Clone, Copy)]
    struct Rejected([u8; 0]);

    // Pass empty slices/iterators so no 64 KiB-aligned value is placed on the
    // stack or in a COFF static; alignment is validated before length.
    let empty: &[Rejected] = &[];
    let arena = LocalArena::new();
    assert!(arena.try_alloc_slice_copy(empty).is_err());
    assert!(arena.try_alloc_slice_clone(empty).is_err());
    assert!(arena.try_alloc_slice_fill_with(0, |_| -> Rejected { unreachable!() }).is_err());
    assert!(arena.try_alloc_slice_fill_iter(core::iter::empty::<Rejected>()).is_err());
    assert!(arena.try_alloc_slice_copy_box(empty).is_err());
    assert!(arena.try_alloc_slice_clone_box(empty).is_err());
    assert!(arena.try_alloc_slice_copy_rc(empty).is_err());
    assert!(arena.try_alloc_slice_clone_rc(empty).is_err());
}

#[cfg(feature = "stats")]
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

#[cfg(feature = "stats")]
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

#[cfg(feature = "stats")]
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

#[cfg(feature = "stats")]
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

#[cfg(feature = "stats")]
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
fn slice_panic_paths_drop_initialized_values() {
    struct Tracked(Rc<Cell<usize>>);

    impl Drop for Tracked {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    struct ShortIterator;

    impl Iterator for ShortIterator {
        type Item = u32;

        fn next(&mut self) -> Option<Self::Item> {
            None
        }
    }

    impl ExactSizeIterator for ShortIterator {
        fn len(&self) -> usize {
            2
        }
    }

    let arena = LocalArena::new();
    assert!(catch_unwind(AssertUnwindSafe(|| arena.alloc_slice_fill_iter(ShortIterator))).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| arena.alloc_slice_fill_iter_box(ShortIterator))).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| arena.alloc_slice_fill_iter_rc(ShortIterator))).is_err());

    let dropped = Rc::new(Cell::new(0));
    let result = catch_unwind(AssertUnwindSafe(|| {
        _ = arena.alloc_slice_fill_with_box(3, |index| {
            if index == 2 {
                panic!("planned initializer failure");
            }
            Tracked(Rc::clone(&dropped))
        });
    }));
    assert!(result.is_err());
    assert_eq!(dropped.get(), 2);
}

#[test]
fn uninitialized_and_zeroed_allocations_preserve_size_and_zero_values() {
    let arena = LocalArena::new();
    let mut value = arena.try_alloc_uninit::<u32>().unwrap();
    value.write(11);
    assert_eq!(unsafe { value.assume_init_read() }, 11);
    assert_eq!(unsafe { arena.alloc_zeroed::<u32>().assume_init_read() }, 0);
    assert_eq!(unsafe { arena.try_alloc_zeroed::<u32>().unwrap().assume_init_read() }, 0);

    assert_eq!(arena.alloc_uninit_slice::<u32>(2).len(), 2);
    assert_eq!(arena.try_alloc_uninit_slice::<u32>(2).unwrap().len(), 2);
    assert!(unsafe { arena.alloc_zeroed_slice::<u32>(2)[0].assume_init_read() } == 0);
    assert!(unsafe { arena.try_alloc_zeroed_slice::<u32>(2).unwrap()[0].assume_init_read() } == 0);

    let mut boxed = arena.alloc_uninit_box::<u32>();
    boxed.write(12);
    assert_eq!(*unsafe { boxed.assume_init() }, 12);
    assert_eq!(unsafe { arena.alloc_zeroed_box::<u32>().assume_init() }.as_ref(), &0);
    assert_eq!(unsafe { arena.try_alloc_zeroed_box::<u32>().unwrap().assume_init() }.as_ref(), &0);

    let rc = arena.alloc_uninit_rc::<u32>();
    assert_eq!(core::mem::size_of_val(&*rc), size_of::<u32>());
    assert_eq!(unsafe { arena.alloc_zeroed_rc::<u32>().assume_init() }.as_ref(), &0);
    assert_eq!(unsafe { arena.try_alloc_zeroed_rc::<u32>().unwrap().assume_init() }.as_ref(), &0);

    assert_eq!(arena.alloc_uninit_slice_rc::<u32>(2).len(), 2);
    assert_eq!(arena.try_alloc_uninit_slice_rc::<u32>(2).unwrap().len(), 2);
    assert_eq!(unsafe { arena.alloc_zeroed_slice_rc::<u32>(2)[0].assume_init_read() }, 0);
    assert_eq!(
        unsafe { arena.try_alloc_zeroed_slice_rc::<u32>(2).unwrap()[0].assume_init_read() },
        0
    );

    assert_eq!(arena.alloc_uninit_slice_box::<u32>(2).len(), 2);
    assert_eq!(arena.try_alloc_uninit_slice_box::<u32>(2).unwrap().len(), 2);
    assert_eq!(unsafe { arena.alloc_zeroed_slice_box::<u32>(2)[0].assume_init_read() }, 0);
    assert_eq!(
        unsafe { arena.try_alloc_zeroed_slice_box::<u32>(2).unwrap()[0].assume_init_read() },
        0
    );

    assert_eq!(
        size_of_val(arena.alloc_uninit_box_pin::<u32>().as_ref().get_ref()),
        size_of::<u32>()
    );
    assert_eq!(
        size_of_val(arena.try_alloc_uninit_box_pin::<u32>().unwrap().as_ref().get_ref()),
        size_of::<u32>()
    );
    assert_eq!(
        unsafe { arena.alloc_zeroed_box_pin::<u32>().as_ref().get_ref().assume_init_read() },
        0
    );
    assert_eq!(
        unsafe {
            arena
                .try_alloc_zeroed_box_pin::<u32>()
                .unwrap()
                .as_ref()
                .get_ref()
                .assume_init_read()
        },
        0
    );
}

#[test]
fn fallible_uninitialized_allocations_report_errors() {
    let arena = LocalArena::new_in(FailingAllocator::new(0));
    assert!(arena.try_alloc_uninit::<u32>().is_err());
    assert!(arena.try_alloc_zeroed::<u32>().is_err());
    assert!(arena.try_alloc_uninit_slice::<u32>(2).is_err());
    assert!(arena.try_alloc_zeroed_slice::<u32>(2).is_err());
    assert!(arena.try_alloc_uninit_box::<u32>().is_err());
    assert!(arena.try_alloc_zeroed_box::<u32>().is_err());
    assert!(arena.try_alloc_uninit_rc::<u32>().is_err());
    assert!(arena.try_alloc_zeroed_rc::<u32>().is_err());
    assert!(arena.try_alloc_uninit_slice_rc::<u32>(2).is_err());
    assert!(arena.try_alloc_zeroed_slice_rc::<u32>(2).is_err());
    assert!(arena.try_alloc_uninit_slice_box::<u32>(2).is_err());
    assert!(arena.try_alloc_zeroed_slice_box::<u32>(2).is_err());
    assert!(arena.try_alloc_uninit_box_pin::<u32>().is_err());
    assert!(arena.try_alloc_zeroed_box_pin::<u32>().is_err());
}

#[test]
fn growable_utf8_conversions_handle_valid_lossy_and_invalid_inputs() {
    let arena = LocalArena::new();
    assert_eq!(&*arena.try_alloc_string_with_capacity(8).unwrap(), "");
    assert_eq!(&*arena.alloc_string_from_utf8(b"valid").unwrap(), "valid");
    assert!(arena.alloc_string_from_utf8([0xff]).is_err());
    assert_eq!(&*arena.alloc_string_from_utf8_lossy(b"a\xffb"), "a\u{fffd}b");
    assert_eq!(&*arena.try_alloc_string_from_utf8_lossy(b"\xff").unwrap(), "\u{fffd}");
    // SAFETY: the bytes are valid UTF-8.
    assert_eq!(&*unsafe { arena.alloc_string_from_utf8_unchecked(b"plain") }, "plain");
    // SAFETY: the bytes are valid UTF-8.
    assert_eq!(&*unsafe { arena.try_alloc_string_from_utf8_unchecked(b"try") }.unwrap(), "try");

    assert_eq!(&*arena.alloc_string_from_utf16([b'A' as u16, 0x03a9]).unwrap(), "AΩ");
    assert!(arena.alloc_string_from_utf16([0xd800]).is_err());
    assert_eq!(&*arena.alloc_string_from_utf16_lossy([0x0041, 0xd800]), "A\u{fffd}");
    assert_eq!(&*arena.try_alloc_string_from_utf16_lossy([0x0042, 0xd800]).unwrap(), "B\u{fffd}");

    assert_eq!(&*arena.alloc_string_from_utf16le([b'A', 0, b'B', 0]).unwrap(), "AB");
    assert_eq!(&*arena.alloc_string_from_utf16be([0, b'A', 0, b'B']).unwrap(), "AB");
    assert!(arena.alloc_string_from_utf16le([0]).is_err());
    assert!(arena.alloc_string_from_utf16be([0xd8, 0]).is_err());
    assert_eq!(&*arena.alloc_string_from_utf16le_lossy([b'A', 0, 0]), "A\u{fffd}");
    assert_eq!(&*arena.try_alloc_string_from_utf16le_lossy([]).unwrap(), "");
    assert_eq!(&*arena.alloc_string_from_utf16be_lossy([0, b'A', 0]), "A\u{fffd}");
    assert_eq!(&*arena.try_alloc_string_from_utf16be_lossy([0xd8, 0]).unwrap(), "\u{fffd}");

    let failing = LocalArena::new_in(FailingAllocator::new(0));
    assert!(failing.try_alloc_string_with_capacity(1).is_err());
    assert!(failing.try_alloc_string_from_utf8_lossy([0xff]).is_err());
    assert!(failing.try_alloc_string_from_utf16_lossy([0xd800]).is_err());
    assert!(failing.try_alloc_string_from_utf16le_lossy([0]).is_err());
    assert!(failing.try_alloc_string_from_utf16be_lossy([0]).is_err());
}

#[test]
fn byte_utf16_lossy_decoder_reports_trailing_unit_growth_failure() {
    let input = std::iter::repeat_n(0x0041_u16, 400)
        .flat_map(u16::to_le_bytes)
        .chain([0xff])
        .collect::<std::vec::Vec<_>>();
    let arena = LocalArena::builder().byte_budget(512).with_capacity(512).build();

    _ = arena.try_alloc_string_from_utf16le_lossy(input).unwrap_err();
}

#[test]
fn allocator_trait_supports_zeroed_grow_shrink_and_deallocate_paths() {
    let arena = LocalArena::builder().max_normal_alloc(4096).build();
    let arena_ref = &arena;
    let zero_layout = Layout::from_size_align(0, 64).unwrap();
    let zero = <&LocalArena as Allocator>::allocate(&arena_ref, zero_layout).unwrap();
    // SAFETY: `zero` is the zero-sized block returned for `zero_layout`.
    unsafe { <&LocalArena as Allocator>::deallocate(&arena_ref, zero.cast(), zero_layout) };

    let old_layout = Layout::from_size_align(8, 1).unwrap();
    let old = <&LocalArena as Allocator>::allocate(&arena_ref, old_layout).unwrap();
    for byte in 0..old_layout.size() {
        // SAFETY: the loop stays inside the allocated block.
        unsafe { old.as_ptr().cast::<u8>().add(byte).write(byte as u8 + 1) };
    }
    let barrier_layout = Layout::from_size_align(16, 8).unwrap();
    let barrier = <&LocalArena as Allocator>::allocate(&arena_ref, barrier_layout).unwrap();
    let grown_layout = Layout::from_size_align(24, 8).unwrap();
    let grown = unsafe { <&LocalArena as Allocator>::grow(&arena_ref, old.cast(), old_layout, grown_layout) }.unwrap();
    assert_eq!(unsafe { grown.as_ptr().cast::<u8>().read() }, 1);
    // SAFETY: `barrier` came from this arena with `barrier_layout`.
    unsafe { <&LocalArena as Allocator>::deallocate(&arena_ref, barrier.cast(), barrier_layout) };

    let zeroed =
        unsafe { <&LocalArena as Allocator>::grow_zeroed(&arena_ref, grown.cast(), grown_layout, Layout::new::<[u8; 40]>()) }.unwrap();
    assert_eq!(unsafe { zeroed.as_ptr().cast::<u8>().add(24).read() }, 0);

    let shrunk_layout = Layout::new::<[u8; 4]>();
    let shrunk =
        unsafe { <&LocalArena as Allocator>::shrink(&arena_ref, zeroed.cast(), Layout::new::<[u8; 40]>(), shrunk_layout) }.unwrap();
    // SAFETY: `shrunk` is live for `shrunk_layout`.
    unsafe { <&LocalArena as Allocator>::deallocate(&arena_ref, shrunk.cast(), shrunk_layout) };

    let relocate_old_layout = Layout::from_size_align(8, 1).unwrap();
    let relocate_new_layout = Layout::from_size_align(4, 4).unwrap();
    let relocate_old = <&LocalArena as Allocator>::allocate(&arena_ref, relocate_old_layout).unwrap();
    for byte in 0..relocate_old_layout.size() {
        // SAFETY: the loop writes within `relocate_old_layout`.
        unsafe { relocate_old.as_ptr().cast::<u8>().add(byte).write(byte as u8 + 1) };
    }
    let relocated =
        unsafe { <&LocalArena as Allocator>::shrink(&arena_ref, relocate_old.cast(), relocate_old_layout, relocate_new_layout) }.unwrap();
    assert_eq!(
        // SAFETY: `relocated` contains the copied prefix from `relocate_old`.
        unsafe { core::slice::from_raw_parts(relocated.as_ptr().cast::<u8>(), relocate_new_layout.size()) },
        &[1, 2, 3, 4]
    );
    // SAFETY: `relocated` is live for `relocate_new_layout`.
    unsafe { <&LocalArena as Allocator>::deallocate(&arena_ref, relocated.cast(), relocate_new_layout) };

    let oversized_layout = Layout::from_size_align(8192, 64).unwrap();
    let oversized = <&LocalArena as Allocator>::allocate(&arena_ref, oversized_layout).unwrap();
    // SAFETY: `oversized` came from this arena with the same layout.
    unsafe { <&LocalArena as Allocator>::deallocate(&arena_ref, oversized.cast(), oversized_layout) };

    let directly_zeroed = <&LocalArena as Allocator>::allocate_zeroed(&arena_ref, Layout::new::<[u32; 4]>()).unwrap();
    assert_eq!(unsafe { directly_zeroed.as_ptr().cast::<u32>().read() }, 0);
    // SAFETY: `directly_zeroed` came from this arena with the same layout.
    unsafe { <&LocalArena as Allocator>::deallocate(&arena_ref, directly_zeroed.cast(), Layout::new::<[u32; 4]>()) };
}

#[test]
fn reset_and_byte_budget_cover_live_relocation_and_error_paths() {
    let mut arena = LocalArena::builder()
        .max_normal_alloc(4096)
        .byte_budget(4096)
        .with_capacity(512)
        .build();
    let retained = arena.alloc_rc(1_u32);
    let mut values = arena.alloc_vec_with_capacity::<u8>(1);
    values.extend((0_u8..128).cycle().take(1024));
    assert_eq!(values.len(), 1024);
    drop(values);
    arena.reset();
    assert_eq!(*retained, 1);

    let budgeted = LocalArena::builder().byte_budget(512).build();
    assert!(budgeted.try_alloc_slice_fill_with(700, |_| 0_u8).is_err());
}

#[test]
fn alloc_slice_clone_refills_normal_chunk_and_retries() {
    let arena = LocalArena::builder().with_capacity(4096).max_normal_alloc(4096).build();
    _ = arena.alloc([0_u8; 3000]);
    let source = [7_u32; 500];
    let cloned = arena.alloc_slice_clone(source);
    assert_eq!(&*cloned, &source);
}

/// Fills the current `chunk_bytes`-class chunk with dropped owners.
///
/// The class total includes the chunk header. Recovering the 64 KiB-aligned
/// base from the probe lets the test consume the remaining payload without
/// depending on that private header size.
fn exhaust_current_box_chunk(arena: &LocalArena<ReentrantZstAllocator>, chunk_bytes: usize) {
    // 3000 bytes leaves space in any >= 4096-byte class after the private header.
    let probe = arena.alloc_box([0_u8; 3000]);
    let probe_end = probe.as_ptr().addr() + 3000;
    let chunk_base = probe.as_ptr().addr() & !(65_536 - 1);
    let mut remaining = chunk_base + chunk_bytes - probe_end;
    drop(probe);

    // Drain with align-1 chunks so the remaining bytes are consumed without
    // alignment padding or thousands of byte-at-a-time alloc/drop cycles.
    while remaining >= 1024 {
        drop(arena.alloc_box([0_u8; 1024]));
        remaining -= 1024;
    }
    while remaining >= 64 {
        drop(arena.alloc_box([0_u8; 64]));
        remaining -= 64;
    }
    while remaining > 0 {
        drop(arena.alloc_box(0_u8));
        remaining -= 1;
    }
}

/// Gives a deallocator one reentrant ZST-fill allocation through a live arena.
#[derive(Clone)]
struct ReentrantZstAllocator {
    state: Rc<RefCell<ReentrantZstState>>,
}

/// Controls the single callback and records that it completed.
struct ReentrantZstState {
    arena: *const LocalArena<ReentrantZstAllocator>,
    armed_allocate: bool,
    armed_deallocate: bool,
    reentered: bool,
    allocations: usize,
    installed_chunk_bytes: usize,
}

// SAFETY: allocation and deallocation forward unchanged to `Global`. The
// callback re-enters only through the live arena pointer installed by the test.
unsafe impl Allocator for ReentrantZstAllocator {
    fn allocate(&self, layout: Layout) -> Result<core::ptr::NonNull<[u8]>, allocator_api2::alloc::AllocError> {
        let reenter = {
            let mut state = self.state.borrow_mut();
            state.allocations += 1;
            state.armed_allocate.then(|| {
                state.armed_allocate = false;
                state.installed_chunk_bytes = layout.size();
                state.arena
            })
        };
        if let Some(arena) = reenter {
            // Install a smaller reentrant chunk while `refill` is acquiring the
            // larger chunk for `AlignedZst`. When `refill` installs the larger
            // chunk and drops this smaller reentrant chunk, `deallocate` runs
            // with the newly installed chunk active in `arena.current`.
            // SAFETY: the test installs the pointer while `arena` remains live.
            let arena = unsafe { &*arena };
            drop(arena.alloc_box(0_u8));
            self.state.borrow_mut().armed_deallocate = true;
        }
        Global.allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: core::ptr::NonNull<u8>, layout: Layout) {
        // SAFETY: `ptr` and `layout` satisfy the forwarding allocator contract.
        unsafe { Global.deallocate(ptr, layout) };
        let reenter = {
            let mut state = self.state.borrow_mut();
            state.armed_deallocate.then(|| {
                state.armed_deallocate = false;
                state.reentered = true;
                (state.arena, state.installed_chunk_bytes)
            })
        };
        if let Some((arena, chunk_bytes)) = reenter {
            // SAFETY: the test installs the pointer while `arena` remains live.
            let arena = unsafe { &*arena };
            exhaust_current_box_chunk(arena, chunk_bytes);
        }
    }
}

#[test]
fn reentrant_deallocator_can_exhaust_new_chunk_during_zst_box_refill() {
    #[repr(align(8192))]
    struct AlignedZst;

    let allocator = ReentrantZstAllocator {
        state: Rc::new(RefCell::new(ReentrantZstState {
            arena: core::ptr::null(),
            armed_allocate: false,
            armed_deallocate: false,
            reentered: false,
            allocations: 0,
            installed_chunk_bytes: 0,
        })),
    };
    let arena = LocalArena::builder_in(allocator.clone())
        .with_capacity(4096)
        .max_normal_alloc(32_768)
        .build();
    allocator.state.borrow_mut().arena = &raw const arena;
    exhaust_current_box_chunk(&arena, 4096);
    allocator.state.borrow_mut().armed_allocate = true;

    let value = arena.try_alloc_box(AlignedZst).unwrap();

    assert_eq!(core::mem::size_of_val(&*value), 0);
    let state = allocator.state.borrow();
    assert!(state.reentered);
    // 1: initial 4 KiB chunk, 2: 16 KiB chunk for `AlignedZst`, 3: 8 KiB
    // reentrant chunk, 4: second 16 KiB refill after `deallocate` exhausted #2.
    assert_eq!(state.allocations, 4);
}

/// Allocator that performs one reentrant allocation on the arena during `allocate`.
#[derive(Clone)]
struct ReentrantAcquireAllocator {
    state: Rc<RefCell<ReentrantAcquireState>>,
}

/// Controls the single reentrant acquire callback and records outcomes.
struct ReentrantAcquireState {
    arena: *const LocalArena<ReentrantAcquireAllocator>,
    armed: bool,
    reentered: bool,
    dealloc_count: usize,
    use_arena_ref: bool,
}

// SAFETY: allocation and deallocation forward unchanged to `Global`. The
// callback re-enters only through the live arena pointer installed by the test.
unsafe impl Allocator for ReentrantAcquireAllocator {
    fn allocate(&self, layout: Layout) -> Result<core::ptr::NonNull<[u8]>, allocator_api2::alloc::AllocError> {
        let reenter = {
            let mut state = self.state.borrow_mut();
            state.armed.then(|| {
                state.armed = false;
                state.reentered = true;
                (state.arena, state.use_arena_ref)
            })
        };
        if let Some((arena, use_arena_ref)) = reenter {
            // SAFETY: the test installs the pointer while `arena` remains live.
            let arena = unsafe { &*arena };
            if use_arena_ref {
                let _ = arena.alloc([0x5a_u8; 64]);
            } else {
                drop(arena.alloc_box([0x11_u8; 64]));
            }
        }
        Global.allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: core::ptr::NonNull<u8>, layout: Layout) {
        self.state.borrow_mut().dealloc_count += 1;
        // SAFETY: `ptr` and `layout` satisfy the forwarding allocator contract.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

#[test]
fn reentrant_refill_retains_arena_bound_reentrant_chunk() {
    let allocator = ReentrantAcquireAllocator {
        state: Rc::new(RefCell::new(ReentrantAcquireState {
            arena: core::ptr::null(),
            armed: false,
            reentered: false,
            dealloc_count: 0,
            use_arena_ref: true,
        })),
    };
    let arena = LocalArena::builder_in(allocator.clone()).max_normal_alloc(4096).build();
    allocator.state.borrow_mut().arena = &raw const arena;
    let _first = arena.alloc_box([0x01_u8; 3000]);
    allocator.state.borrow_mut().armed = true;

    let _outer = arena.alloc_box([0x33_u8; 3000]);
    // Advance the provider's cache floor so any mistakenly released reentrant
    // chunk would be evicted and deallocated immediately.
    let _advance_floor = arena.alloc_box([0xee_u8; 4000]);

    let state = allocator.state.borrow();
    assert!(state.reentered);
    assert_eq!(state.dealloc_count, 0);
}

#[test]
fn reentrant_refill_releases_detached_only_reentrant_chunk() {
    let allocator = ReentrantAcquireAllocator {
        state: Rc::new(RefCell::new(ReentrantAcquireState {
            arena: core::ptr::null(),
            armed: false,
            reentered: false,
            dealloc_count: 0,
            use_arena_ref: false,
        })),
    };
    let arena = LocalArena::builder_in(allocator.clone()).max_normal_alloc(4096).build();
    allocator.state.borrow_mut().arena = &raw const arena;
    // Mark the initial chunk as holding an arena-bound reference so `refill`
    // must clear `current_has_reference` before acquiring the next chunk.
    let _keep = arena.alloc([0x01_u8; 3000]);
    allocator.state.borrow_mut().armed = true;

    let _outer = arena.alloc_box([0x33_u8; 3000]);
    // Advance the provider's cache floor so the released detached-only
    // reentrant chunk is evicted and deallocated rather than pinned in
    // `retired_local`.
    let _advance_floor = arena.alloc_box([0xee_u8; 4000]);

    let state = allocator.state.borrow();
    assert!(state.reentered);
    assert!(state.dealloc_count >= 1);
}

/// Gives a deallocator one reentrant allocation through a live local arena.
#[derive(Clone)]
struct ReentrantSliceAllocator {
    state: Rc<RefCell<ReentrantSliceState>>,
}

/// Controls the single callback and records that it completed.
struct ReentrantSliceState {
    arena: *const LocalArena<ReentrantSliceAllocator>,
    armed: bool,
    reentered: bool,
}

// SAFETY: allocation and deallocation forward unchanged to `Global`. The
// callback re-enters only through the live arena pointer installed by the test.
unsafe impl Allocator for ReentrantSliceAllocator {
    fn allocate(&self, layout: Layout) -> Result<core::ptr::NonNull<[u8]>, allocator_api2::alloc::AllocError> {
        Global.allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: core::ptr::NonNull<u8>, layout: Layout) {
        // SAFETY: `ptr` and `layout` satisfy the forwarding allocator contract.
        unsafe { Global.deallocate(ptr, layout) };
        let arena = {
            let mut state = self.state.borrow_mut();
            if !state.armed {
                return;
            }
            state.armed = false;
            state.reentered = true;
            state.arena
        };
        // SAFETY: the test installs the pointer while `arena` remains live.
        let arena = unsafe { &*arena };
        let retained = ManuallyDrop::new(arena.alloc([13_u8; 7000]));
        assert_eq!(retained[6999], 13);
    }
}

/// Runs one slice refill while its displaced chunk invokes the allocator.
fn assert_reentrant_slice_refill_succeeds(operation: impl FnOnce(&LocalArena<ReentrantSliceAllocator>)) {
    let allocator = ReentrantSliceAllocator {
        state: Rc::new(RefCell::new(ReentrantSliceState {
            arena: core::ptr::null(),
            armed: false,
            reentered: false,
        })),
    };
    let arena = LocalArena::builder_in(allocator.clone())
        .with_capacity(4096)
        .max_normal_alloc(4096)
        .build();
    allocator.state.borrow_mut().arena = &raw const arena;
    drop(arena.alloc_box([0_u8; 3000]));
    allocator.state.borrow_mut().armed = true;

    operation(&arena);

    let state = allocator.state.borrow();
    assert!(state.reentered);
}

#[test]
fn reentrant_deallocator_allows_every_slice_refill_to_retry() {
    #[derive(Clone, Copy)]
    struct Cloneable(u32);

    assert_reentrant_slice_refill_succeeds(|arena| {
        let value = arena.try_alloc_slice_copy([7_u32; 500]).unwrap();
        assert_eq!(value[499], 7);
    });
    assert_reentrant_slice_refill_succeeds(|arena| {
        let value = arena.try_alloc_slice_clone([Cloneable(11); 500]).unwrap();
        assert_eq!(value[499].0, 11);
    });
    assert_reentrant_slice_refill_succeeds(|arena| {
        let value = arena.try_alloc_slice_fill_with(500, |index| index as u32).unwrap();
        assert_eq!(value[499], 499);
    });
    assert_reentrant_slice_refill_succeeds(|arena| {
        let value = arena.try_alloc_slice_fill_iter(0_u32..500).unwrap();
        assert_eq!(value[499], 499);
    });
}

#[cfg(feature = "stats")]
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

#[cfg(feature = "stats")]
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

#[cfg(feature = "hashbrown")]
#[test]
fn hashbrown_constructors_accept_capacity_and_store_local_entries() {
    let arena = LocalArena::new();
    let mut map = arena.alloc_hash_map_with_capacity::<u32, u32>(16);
    map.insert(1, 10);
    assert_eq!(map.get(&1), Some(&10));
    let mut empty_map = arena.alloc_hash_map::<u32, u32>();
    empty_map.insert(2, 20);
    assert_eq!(empty_map.get(&2), Some(&20));

    let mut set = arena.alloc_set_with_capacity::<u32>(16);
    set.insert(3);
    assert!(set.contains(&3));
    let mut empty_set = arena.alloc_set::<u32>();
    empty_set.insert(4);
    assert!(empty_set.contains(&4));
}

#[cfg(feature = "utf16")]
#[test]
fn utf16_owners_and_growable_strings_cover_normal_and_oversized_paths() {
    let arena = LocalArena::builder().max_normal_alloc(4096).build();
    assert_eq!(arena.alloc_utf16_str_rc(widestring::utf16str!("rc")).to_string(), "rc");
    assert_eq!(
        arena.try_alloc_utf16_str_rc(widestring::utf16str!("try")).unwrap().to_string(),
        "try"
    );
    assert_eq!(arena.alloc_utf16_str_box(widestring::utf16str!("box")).to_string(), "box");
    assert_eq!(
        arena.try_alloc_utf16_str_box(widestring::utf16str!("try box")).unwrap().to_string(),
        "try box"
    );
    assert_eq!(arena.alloc_utf16_str_rc_from_str("AΩ").to_string(), "AΩ");
    assert_eq!(arena.try_alloc_utf16_str_rc_from_str("BΩ").unwrap().to_string(), "BΩ");
    assert_eq!(arena.alloc_utf16_str_box_from_str("CΩ").to_string(), "CΩ");
    assert_eq!(arena.try_alloc_utf16_str_box_from_str("DΩ").unwrap().to_string(), "DΩ");

    let source = "x".repeat(8192);
    assert_eq!(arena.alloc_utf16_str_box_from_str(&source).to_string().len(), source.len());
    assert_eq!(arena.alloc_utf16_str_rc_from_str(&source).to_string().len(), source.len());
    let wide = widestring::Utf16String::from_str(&"z".repeat(4096));
    assert_eq!(arena.alloc_utf16_str_box(&wide).to_string(), wide.to_string());

    let mut value = arena.alloc_utf16_string_with_capacity(4);
    value.push('A');
    assert_eq!(value.to_string(), "A");
    let mut fallible = arena.try_alloc_utf16_string_with_capacity(8).unwrap();
    fallible.push('B');
    assert_eq!(fallible.to_string(), "B");

    let failing = LocalArena::new_in(FailingAllocator::new(0));
    assert!(failing.try_alloc_utf16_str_rc(widestring::utf16str!("x")).is_err());
    assert!(failing.try_alloc_utf16_str_box(widestring::utf16str!("x")).is_err());
    assert!(failing.try_alloc_utf16_str_rc_from_str("x").is_err());
    assert!(failing.try_alloc_utf16_str_box_from_str("x").is_err());
    assert!(failing.try_alloc_utf16_string_with_capacity(1).is_err());
}

#[cfg(feature = "dst")]
#[test]
fn unsized_owners_cover_direct_dst_pinning_coercion_and_failures() {
    use core::fmt::Display;

    use multitude::{LocalBox, LocalRc};

    #[multitude::dst::pointee]
    trait Label: Display {}

    impl<T: Display> Label for T {}

    let arena = LocalArena::builder().max_normal_alloc(4096).build();
    let sized_layout = Layout::new::<u32>();
    // SAFETY: Each layout and initializer constructs a valid sized `u32`.
    let (boxed, shared) = unsafe {
        (
            arena.alloc_dst_box::<u32>(sized_layout, (), |pointer| pointer.write(11)),
            arena.alloc_dst_rc::<u32>(sized_layout, (), |pointer| pointer.write(13)),
        )
    };
    assert_eq!(*boxed, 11);
    assert_eq!(*shared, 13);

    let boxed: LocalBox<dyn Label> = LocalBox::unsize(arena.alloc_box(31_u32), multitude::coerce!(dyn Label));
    let shared: LocalRc<dyn Label> = LocalRc::unsize(arena.alloc_rc(37_u32), multitude::coerce!(dyn Label));
    assert_eq!(boxed.to_string(), "31");
    assert_eq!(shared.to_string(), "37");

    let source = [4_u32, 5, 6];
    let layout = Layout::array::<u32>(source.len()).unwrap();
    let boxed: LocalBox<[u32]> = unsafe {
        arena.alloc_dst_box(layout, source.len(), |pointer: *mut [u32]| {
            core::ptr::copy_nonoverlapping(source.as_ptr(), pointer.cast(), source.len());
        })
    };
    assert_eq!(&*boxed, &source);

    let shared: LocalRc<[u32]> = unsafe {
        arena.try_alloc_dst_rc(layout, source.len(), |pointer: *mut [u32]| {
            core::ptr::copy_nonoverlapping(source.as_ptr(), pointer.cast(), source.len());
        })
    }
    .unwrap();
    assert_eq!(&*shared, &source);

    let pinned_rc = unsafe {
        arena.try_alloc_dst_rc_pin(layout, source.len(), |pointer: *mut [u32]| {
            core::ptr::copy_nonoverlapping(source.as_ptr(), pointer.cast(), source.len());
        })
    }
    .unwrap();
    let pinned_box = unsafe {
        arena.try_alloc_dst_box_pin(layout, source.len(), |pointer: *mut [u32]| {
            core::ptr::copy_nonoverlapping(source.as_ptr(), pointer.cast(), source.len());
        })
    }
    .unwrap();
    assert_eq!(&*pinned_rc, &source);
    assert_eq!(&*pinned_box, &source);

    let large_len = 8192;
    let large_layout = Layout::array::<u8>(large_len).unwrap();
    let large_box: LocalBox<[u8]> = unsafe {
        arena.alloc_dst_box(large_layout, large_len, |pointer: *mut [u8]| {
            pointer.cast::<u8>().write_bytes(6, large_len);
        })
    };
    let large_rc: LocalRc<[u8]> = unsafe {
        arena.alloc_dst_rc(large_layout, large_len, |pointer: *mut [u8]| {
            pointer.cast::<u8>().write_bytes(8, large_len);
        })
    };
    assert_eq!(large_box[large_len - 1], 6);
    assert_eq!(large_rc[large_len - 1], 8);

    #[repr(align(32768))]
    struct Rejected;

    let rejected_layout = Layout::new::<Rejected>();
    assert!(
        unsafe {
            arena.try_alloc_dst_box(rejected_layout, (), |_: *mut Rejected| {
                panic!("rejected layout must not initialize");
            })
        }
        .is_err()
    );
    assert!(
        unsafe {
            arena.try_alloc_dst_rc(rejected_layout, (), |_: *mut Rejected| {
                panic!("rejected layout must not initialize");
            })
        }
        .is_err()
    );

    let failing = LocalArena::new_in(FailingAllocator::new(0));
    assert!(
        unsafe {
            failing.try_alloc_dst_box(layout, source.len(), |pointer: *mut [u32]| {
                core::ptr::copy_nonoverlapping(source.as_ptr(), pointer.cast(), source.len());
            })
        }
        .is_err()
    );
    assert!(
        unsafe {
            failing.try_alloc_dst_rc(layout, source.len(), |pointer: *mut [u32]| {
                core::ptr::copy_nonoverlapping(source.as_ptr(), pointer.cast(), source.len());
            })
        }
        .is_err()
    );
}

#[cfg(all(feature = "dst", feature = "stats"))]
#[test]
fn strong_prefixed_dst_refill_hint_honors_the_normal_allocation_cutoff() {
    let arena = LocalArena::builder().max_normal_alloc(4096).build();
    let len = 4084;
    let layout = Layout::array::<u8>(len).unwrap();

    let value = unsafe {
        arena
            .try_alloc_dst_rc::<[u8]>(layout, len, |pointer: *mut [u8]| {
                pointer.cast::<u8>().write_bytes(23, len);
            })
            .unwrap()
    };

    assert_eq!(value[len - 1], 23);
    assert_eq!(arena.stats().normal_chunks_allocated, 0);
    assert_eq!(arena.stats().oversized_chunks_allocated, 1);
}
