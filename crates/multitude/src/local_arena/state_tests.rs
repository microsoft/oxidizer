// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;

#[cfg(any(test, feature = "stats"))]
#[test]
fn smart_pointer_only_current_chunk_contributes_exact_wasted_tail() {
    let arena = LocalArena::new();
    let value = arena.alloc_box(37_u32);
    assert!(!arena.current_has_reference.get());
    assert!(!unsafe { arena.current().chunk_ptr().unwrap().as_ref() }.is_sole_owner());

    let expected = u64::from(arena.current.borrow().wasted_tail_for_stats());
    assert_ne!(expected, 0);
    assert_eq!(arena.stats().wasted_tail_bytes, expected);
    assert_eq!(*value, 37);

    drop(value);
    assert_eq!(arena.stats().wasted_tail_bytes, expected);
}

#[test]
fn arena_initial_state_preallocation_ratchet_and_refill_marker() {
    let arena = LocalArena::new();
    assert_eq!(arena.next_class.get(), SizeClass::ZERO);
    assert!(arena.current().chunk_ptr().is_none());
    assert!(!arena.current_has_reference.get());
    assert!(arena.retired_local.is_empty());
    assert_eq!(arena.provider.config().byte_budget(), usize::MAX);

    // Exercise larger, smaller, and repeated preallocation requests. The hint
    // must ratchet upward without regressing.
    arena.preallocate_one(SizeClass::min_for_bytes(2048)).unwrap();
    assert_eq!(arena.next_class.get(), SizeClass::min_for_bytes(2048));
    arena.preallocate_one(SizeClass::min_for_bytes(1024)).unwrap();
    assert_eq!(arena.next_class.get(), SizeClass::min_for_bytes(2048));
    arena.preallocate_one(SizeClass::min_for_bytes(2048)).unwrap();
    assert_eq!(arena.next_class.get(), SizeClass::min_for_bytes(2048));

    let value = arena.alloc(7_u8);
    assert_eq!(*value, 7);
    assert!(arena.current_has_reference.get());
    // The first allocation performs an implicit refill. This explicit refill
    // must advance an unsaturated size-class floor without fixing the resulting
    // concrete class.
    let refill_floor = arena.next_class.get();
    arena.refill(1).unwrap();
    assert!(!arena.current_has_reference.get());
    assert!(!arena.retired_local.is_empty());
    assert!(arena.next_class.get() > refill_floor);
}

#[cfg(any(test, feature = "stats"))]
#[test]
fn arena_retired_local_reset_rewinds_without_detaching_current() {
    let mut arena = LocalArena::new();
    drop(arena.alloc(7_u8));
    arena.refill(1).unwrap();
    drop(arena.alloc(9_u8));
    assert!(!arena.retired_local.is_empty());

    let class = arena.next_class.get();
    let pointer = arena.current().try_alloc_bytes(1).unwrap().init_copy_from_slice(&[1]).as_ptr();
    arena.reset();
    assert!(arena.retired_local.is_empty());
    assert!(!arena.current_has_reference.get());
    assert_eq!(arena.next_class.get(), class);
    assert_eq!(arena.stats().cached_chunks, 0);
    assert_eq!(arena.stats().wasted_tail_bytes, 0);

    let before = arena.stats().normal_chunks_allocated;
    let next = arena.alloc(3_u8);
    assert_eq!(arena.stats().normal_chunks_allocated, before);
    assert!((&raw const *next).addr() < pointer.addr());
}

#[test]
fn failed_refill_clears_current_has_reference_for_empty_current() {
    let arena = LocalArena::builder().byte_budget(512).build();
    let _value = arena.alloc(7_u8);
    assert!(arena.current_has_reference.get());

    assert!(arena.refill(1).is_err());
    assert!(arena.current().chunk_ptr().is_none());
    assert!(!arena.current_has_reference.get());
}
