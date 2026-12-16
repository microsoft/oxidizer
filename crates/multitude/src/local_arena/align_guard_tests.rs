// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Alignment guards use the production chunk bounds in every build.
//!
//! The parameterized helpers model boundary arithmetic with alignments that
//! every supported code generator accepts.

use allocator_api2::alloc::Global;

use crate::LocalArena;
use crate::internal::constants::{CHUNK_ALIGN, max_smart_ptr_align};
use crate::tests_support::{ChunkOverAligned, SmartPtrOverAligned, SmartPtrOverAlignedDrop};

const TEST_CHUNK_ALIGN: usize = 8192;

#[test]
fn production_caps_match_the_constants() {
    let arena = LocalArena::new();
    assert_eq!(arena.chunk_align_cap(), CHUNK_ALIGN);
    assert_eq!(arena.smart_ptr_align_cap(), max_smart_ptr_align());
}

#[test]
fn smart_pointer_guard_rejects_only_at_and_above_its_cap() {
    let cap = TEST_CHUNK_ALIGN / 2;

    assert!(!LocalArena::<Global>::rejects_smart_ptr_align_at(cap / 2, TEST_CHUNK_ALIGN));
    assert!(LocalArena::<Global>::rejects_smart_ptr_align_at(cap, TEST_CHUNK_ALIGN));
    assert!(LocalArena::<Global>::rejects_smart_ptr_align_at(cap * 2, TEST_CHUNK_ALIGN));
    assert!(
        LocalArena::<Global>::validate_smart_ptr_align_at(cap, TEST_CHUNK_ALIGN)
            .unwrap_err()
            .is_alignment_too_large()
    );
}

#[test]
fn chunk_guard_rejects_only_at_and_above_its_cap() {
    assert!(!LocalArena::<Global>::rejects_chunk_align_at(
        TEST_CHUNK_ALIGN / 2,
        TEST_CHUNK_ALIGN
    ));
    assert!(LocalArena::<Global>::rejects_chunk_align_at(TEST_CHUNK_ALIGN, TEST_CHUNK_ALIGN));
    assert!(LocalArena::<Global>::rejects_chunk_align_at(TEST_CHUNK_ALIGN * 2, TEST_CHUNK_ALIGN));
    assert!(
        LocalArena::<Global>::validate_chunk_align_at(TEST_CHUNK_ALIGN, TEST_CHUNK_ALIGN)
            .unwrap_err()
            .is_alignment_too_large()
    );
}

#[test]
fn production_arena_allocates_alignments_below_each_cap() {
    let arena = LocalArena::new();
    assert!(!arena.rejects_smart_ptr_align(align_of::<SmartPtrOverAligned>()));
    assert!(!arena.rejects_chunk_align(align_of::<ChunkOverAligned>()));

    let smart = arena.try_alloc_with(|| SmartPtrOverAligned(1)).unwrap();
    let smart_drop = arena.try_alloc_rc_with(|| SmartPtrOverAlignedDrop(2)).unwrap();
    let source = [ChunkOverAligned(3)];
    let chunk = arena.try_alloc_slice_copy(source).unwrap();

    assert_eq!((smart.0, smart_drop.0, chunk[0].0), (1, 2, 3));
}

#[test]
fn parameterized_allocation_path_propagates_rejection_and_panics_for_infallible_wrappers() {
    let chunk_align_cap = align_of::<ChunkOverAligned>();
    let mut smart_called = false;
    let error = LocalArena::<Global>::try_smart_ptr_alloc_with_cap::<SmartPtrOverAligned, _>(chunk_align_cap, || {
        smart_called = true;
        Ok(())
    })
    .unwrap_err();
    assert!(error.is_alignment_too_large());
    assert!(!smart_called, "rejected alignment must not run allocation");

    let mut chunk_called = false;
    let error = LocalArena::<Global>::try_chunk_alloc_with_cap::<ChunkOverAligned, _>(chunk_align_cap, || {
        chunk_called = true;
        Ok(())
    })
    .unwrap_err();
    assert!(error.is_alignment_too_large());
    assert!(!chunk_called, "rejected alignment must not run allocation");

    let smart_panic = std::panic::catch_unwind(|| {
        LocalArena::<Global>::smart_ptr_alloc_with_cap::<SmartPtrOverAligned, _>(
            chunk_align_cap,
            "parameterized smart allocation failed",
            || Ok(()),
        );
    });
    assert!(smart_panic.is_err());

    let chunk_panic = std::panic::catch_unwind(|| {
        LocalArena::<Global>::chunk_alloc_with_cap::<ChunkOverAligned, _>(chunk_align_cap, "parameterized chunk allocation failed", || {
            Ok(())
        });
    });
    assert!(chunk_panic.is_err());
}
