// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Alignment guards use the production chunk bounds in every build.
//!
//! The parameterized helpers model boundary arithmetic with alignments that
//! every supported code generator accepts.

use allocator_api2::alloc::Global;

use crate::Arena;
use crate::internal::constants::{CHUNK_ALIGN, max_smart_ptr_align};
use crate::tests_support::{
    ChunkCapZst, ChunkOverAligned, SmartPtrCapDropZst, SmartPtrCapZst, SmartPtrOverAligned, SmartPtrOverAlignedDrop,
};

const TEST_CHUNK_ALIGN: usize = 8192;

#[test]
fn production_caps_match_the_constants() {
    let arena = Arena::new();
    assert_eq!(arena.chunk_align_cap(), CHUNK_ALIGN);
    assert_eq!(arena.smart_ptr_align_cap(), max_smart_ptr_align());
    assert!(!arena.rejects_smart_ptr_align(max_smart_ptr_align() / 2));
    assert!(arena.rejects_smart_ptr_align(max_smart_ptr_align()));
    assert!(!arena.rejects_chunk_align(CHUNK_ALIGN / 2));
    assert!(arena.rejects_chunk_align(CHUNK_ALIGN));
}

#[test]
fn smart_pointer_guard_rejects_only_at_and_above_its_cap() {
    let cap = TEST_CHUNK_ALIGN / 2;

    assert!(!Arena::<Global>::rejects_smart_ptr_align_at(cap / 2, TEST_CHUNK_ALIGN));
    assert!(Arena::<Global>::rejects_smart_ptr_align_at(cap, TEST_CHUNK_ALIGN));
    assert!(Arena::<Global>::rejects_smart_ptr_align_at(cap * 2, TEST_CHUNK_ALIGN));
    assert!(
        Arena::<Global>::validate_smart_ptr_align_at(cap, TEST_CHUNK_ALIGN)
            .unwrap_err()
            .is_alignment_too_large()
    );
}

#[test]
fn chunk_guard_rejects_only_at_and_above_its_cap() {
    assert!(!Arena::<Global>::rejects_chunk_align_at(TEST_CHUNK_ALIGN / 2, TEST_CHUNK_ALIGN));
    assert!(Arena::<Global>::rejects_chunk_align_at(TEST_CHUNK_ALIGN, TEST_CHUNK_ALIGN));
    assert!(Arena::<Global>::rejects_chunk_align_at(TEST_CHUNK_ALIGN * 2, TEST_CHUNK_ALIGN));
    assert!(
        Arena::<Global>::validate_chunk_align_at(TEST_CHUNK_ALIGN, TEST_CHUNK_ALIGN)
            .unwrap_err()
            .is_alignment_too_large()
    );
}

#[test]
fn production_arena_allocates_alignments_below_each_cap() {
    let arena = Arena::new();
    assert!(!arena.rejects_smart_ptr_align(align_of::<SmartPtrOverAligned>()));
    assert!(!arena.rejects_chunk_align(align_of::<ChunkOverAligned>()));

    let smart = arena.try_alloc_with(|| SmartPtrOverAligned(1)).unwrap();
    let smart_drop = arena.try_alloc_arc_with(|| SmartPtrOverAlignedDrop(2)).unwrap();
    let source = [ChunkOverAligned(3)];
    let chunk = arena.try_alloc_slice_copy(source).unwrap();

    assert_eq!((smart.0, smart_drop.0, chunk[0].0), (1, 2, 3));
}

#[test]
fn scalar_constructors_reject_smart_ptr_cap_zsts_before_zst_handling() {
    let arena = Arena::new();

    assert!(arena.try_alloc(SmartPtrCapZst).unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_box(SmartPtrCapZst).unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_arc(SmartPtrCapZst).unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_rc(SmartPtrCapZst).unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_with(|| SmartPtrCapDropZst).unwrap_err().is_alignment_too_large());
    assert!(
        arena
            .try_alloc_box_with(|| SmartPtrCapDropZst)
            .unwrap_err()
            .is_alignment_too_large()
    );
    assert!(
        arena
            .try_alloc_arc_with(|| SmartPtrCapDropZst)
            .unwrap_err()
            .is_alignment_too_large()
    );
    assert!(arena.try_alloc_arc_with(|| SmartPtrCapZst).unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_rc_with(|| SmartPtrCapDropZst).unwrap_err().is_alignment_too_large());
}

#[test]
fn pinned_scalar_constructors_reject_smart_ptr_cap_zsts() {
    let arena = Arena::new();

    assert!(arena.try_alloc_box_pin(SmartPtrCapZst).unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_arc_pin(SmartPtrCapZst).unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_rc_pin(SmartPtrCapZst).unwrap_err().is_alignment_too_large());
    assert!(
        arena
            .try_alloc_box_pin_with(|| SmartPtrCapZst)
            .unwrap_err()
            .is_alignment_too_large()
    );
    assert!(
        arena
            .try_alloc_arc_pin_with(|| SmartPtrCapZst)
            .unwrap_err()
            .is_alignment_too_large()
    );
    assert!(arena.try_alloc_rc_pin_with(|| SmartPtrCapZst).unwrap_err().is_alignment_too_large());
}

#[test]
fn uninitialized_constructors_reject_cap_zsts() {
    let arena = Arena::new();

    assert!(arena.try_alloc_uninit::<SmartPtrCapZst>().unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_zeroed::<SmartPtrCapZst>().unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_uninit_box::<SmartPtrCapZst>().unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_zeroed_box::<SmartPtrCapZst>().unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_uninit_arc::<SmartPtrCapZst>().unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_zeroed_arc::<SmartPtrCapZst>().unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_uninit_rc::<SmartPtrCapZst>().unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_zeroed_rc::<SmartPtrCapZst>().unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_uninit_slice::<ChunkCapZst>(1).unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_zeroed_slice::<ChunkCapZst>(1).unwrap_err().is_alignment_too_large());
    assert!(
        arena
            .try_alloc_uninit_slice_box::<SmartPtrCapZst>(1)
            .unwrap_err()
            .is_alignment_too_large()
    );
    assert!(
        arena
            .try_alloc_zeroed_slice_box::<SmartPtrCapZst>(1)
            .unwrap_err()
            .is_alignment_too_large()
    );
    assert!(
        arena
            .try_alloc_uninit_slice_arc::<SmartPtrCapZst>(1)
            .unwrap_err()
            .is_alignment_too_large()
    );
    assert!(
        arena
            .try_alloc_zeroed_slice_arc::<SmartPtrCapZst>(1)
            .unwrap_err()
            .is_alignment_too_large()
    );
    assert!(
        arena
            .try_alloc_uninit_slice_rc::<SmartPtrCapZst>(1)
            .unwrap_err()
            .is_alignment_too_large()
    );
    assert!(
        arena
            .try_alloc_zeroed_slice_rc::<SmartPtrCapZst>(1)
            .unwrap_err()
            .is_alignment_too_large()
    );
    assert!(
        arena
            .try_alloc_uninit_box_pin::<SmartPtrCapZst>()
            .unwrap_err()
            .is_alignment_too_large()
    );
    assert!(
        arena
            .try_alloc_zeroed_box_pin::<SmartPtrCapZst>()
            .unwrap_err()
            .is_alignment_too_large()
    );
}

#[test]
fn borrowed_slice_constructors_reject_chunk_cap_zsts() {
    let arena = Arena::new();
    let source: &[ChunkCapZst] = &[];

    assert!(arena.try_alloc_slice_copy(source).unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_slice_clone(source).unwrap_err().is_alignment_too_large());
    assert!(
        arena
            .try_alloc_slice_fill_with(1, |_| ChunkCapZst)
            .unwrap_err()
            .is_alignment_too_large()
    );
    assert!(
        arena
            .try_alloc_slice_fill_iter(core::iter::empty::<ChunkCapZst>())
            .unwrap_err()
            .is_alignment_too_large()
    );
}

#[test]
fn box_slice_constructors_reject_smart_ptr_cap_zsts() {
    let arena = Arena::new();
    let source: &[SmartPtrCapZst] = &[];

    assert!(arena.try_alloc_slice_copy_box(source).unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_slice_clone_box(source).unwrap_err().is_alignment_too_large());
    assert!(
        arena
            .try_alloc_slice_fill_with_box(1, |_| SmartPtrCapZst)
            .unwrap_err()
            .is_alignment_too_large()
    );
    assert!(
        arena
            .try_alloc_slice_fill_iter_box(core::iter::empty::<SmartPtrCapZst>())
            .unwrap_err()
            .is_alignment_too_large()
    );
    assert!(
        arena
            .try_alloc_slice_fill_with_box_pin(1, |_| SmartPtrCapZst)
            .unwrap_err()
            .is_alignment_too_large()
    );
}

#[test]
fn arc_slice_constructors_reject_smart_ptr_cap_zsts() {
    let arena = Arena::new();
    let source: &[SmartPtrCapZst] = &[];

    assert!(arena.try_alloc_slice_copy_arc(source).unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_slice_clone_arc(source).unwrap_err().is_alignment_too_large());
    assert!(
        arena
            .try_alloc_slice_fill_with_arc(1, |_| SmartPtrCapZst)
            .unwrap_err()
            .is_alignment_too_large()
    );
    assert!(
        arena
            .try_alloc_slice_fill_iter_arc(core::iter::empty::<SmartPtrCapZst>())
            .unwrap_err()
            .is_alignment_too_large()
    );
    assert!(
        arena
            .try_alloc_slice_fill_with_arc_pin(1, |_| SmartPtrCapZst)
            .unwrap_err()
            .is_alignment_too_large()
    );
}

#[test]
fn rc_slice_constructors_reject_smart_ptr_cap_zsts() {
    let arena = Arena::new();
    let source: &[SmartPtrCapZst] = &[];

    assert!(arena.try_alloc_slice_copy_rc(source).unwrap_err().is_alignment_too_large());
    assert!(arena.try_alloc_slice_clone_rc(source).unwrap_err().is_alignment_too_large());
    assert!(
        arena
            .try_alloc_slice_fill_with_rc(1, |_| SmartPtrCapZst)
            .unwrap_err()
            .is_alignment_too_large()
    );
    assert!(
        arena
            .try_alloc_slice_fill_iter_rc(core::iter::empty::<SmartPtrCapZst>())
            .unwrap_err()
            .is_alignment_too_large()
    );
    assert!(
        arena
            .try_alloc_slice_fill_with_rc_pin(1, |_| SmartPtrCapZst)
            .unwrap_err()
            .is_alignment_too_large()
    );
}
