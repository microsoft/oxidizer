// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Behavioral coverage for the public `LocalVec` API.

#![allow(clippy::missing_asserts_for_indexing, reason = "test code uses direct indexing")]
#![allow(clippy::panic_in_result_fn, reason = "panic cases are asserted explicitly")]
#![allow(clippy::std_instead_of_core, reason = "integration tests use std test facilities")]
#![allow(clippy::unwrap_used, reason = "test code")]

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

use common::FailingAllocator;
use multitude::vec::{LocalCollectIn as _, LocalFromIteratorIn, LocalVec};
use multitude::{LocalArena, LocalFromIn as _};
use multitude_testing as common;

fn panic_message(f: impl FnOnce()) -> String {
    let payload = catch_unwind(AssertUnwindSafe(f)).unwrap_err();
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|message| (*message).to_owned()))
        .unwrap()
}

#[test]
fn basic_operations_cover_growth_pointers_and_capacity_failures() {
    let arena = LocalArena::new();
    let mut empty = arena.alloc_vec::<u8>();
    assert!(empty.is_empty());
    assert_eq!(empty.capacity(), 0);
    empty.try_reserve(0).unwrap();
    empty.reserve(0);

    let mut values = arena.alloc_vec_with_capacity::<u8>(1);
    values.spare_capacity_mut()[0].write(11);
    // SAFETY: the first spare slot was initialized immediately above.
    unsafe { values.set_len(1) };
    values.push(22);
    values.try_push(33).unwrap();
    assert_eq!(values.as_slice(), &[11, 22, 33]);

    values.as_mut_slice()[0] = 44;
    let ptr = values.as_mut_ptr();
    // SAFETY: the vector contains at least two initialized elements.
    let second = unsafe { ptr.add(1) };
    // SAFETY: `second` addresses a live element and no reference aliases it.
    unsafe { second.write(55) };
    // SAFETY: the vector still contains two initialized elements at this point.
    let second = unsafe { values.as_ptr().add(1) };
    // SAFETY: `second` addresses the initialized second element.
    assert_eq!(unsafe { second.read() }, 55);
    assert_eq!(values.as_slice(), &[44, 55, 33]);

    let collected = LocalVec::from_iter_in(4_u8..7, &arena);
    assert_eq!(collected.as_slice(), &[4, 5, 6]);

    values.reserve_exact(values.capacity());
    values.try_reserve_exact(values.capacity()).unwrap();
    values.clear();
    assert!(values.is_empty());

    let mut one = arena.alloc_vec::<u8>();
    one.push(1);
    let overflow = one.try_reserve(usize::MAX).unwrap_err();
    assert!(overflow.is_capacity_overflow());
    let message = panic_message(|| one.reserve(usize::MAX));
    assert!(message.contains("requested allocation size exceeds the addressable limit"));
}

#[test]
fn fallible_growth_preserves_values_and_reports_allocation_failure() {
    let arena = LocalArena::new_in(FailingAllocator::new(0));
    let mut values = arena.alloc_vec::<u8>();

    assert!(values.try_push(1).unwrap_err().is_allocator_failure());
    assert!(values.try_reserve_exact(4).unwrap_err().is_allocator_failure());
    assert!(values.try_extend_from_slice([1, 2]).unwrap_err().is_allocator_failure());
    assert!(values.is_empty());

    let push_message = panic_message(|| values.push(1));
    assert!(push_message.contains("local vector allocation failed"));
    let reserve_message = panic_message(|| values.reserve(4));
    assert!(reserve_message.contains("local vector allocation failed"));
    let extend_message = panic_message(|| values.extend_from_slice([2, 3]));
    assert!(extend_message.contains("local vector allocation failed"));
}

#[test]
fn zero_sized_values_use_addressable_logical_capacity() {
    let arena = LocalArena::new();
    let mut values = arena.alloc_vec::<()>();

    for _ in 0..6 {
        values.push(());
    }
    values.try_reserve(10).unwrap();
    values.try_reserve_exact(20).unwrap();
    values.shrink_to_fit();
    values.shrink_to(0);
    let tail = values.split_off(2);

    assert_eq!(values.len(), 2);
    assert_eq!(tail.len(), 4);
    assert_eq!(values.capacity(), usize::MAX);
    assert_eq!(tail.capacity(), usize::MAX);
}

#[test]
fn zero_sized_extension_reports_length_overflow() {
    let arena = LocalArena::new();
    let mut values = arena.alloc_vec::<()>();
    // SAFETY: a ZST slice contains no bytes, so its byte length is zero even
    // when the element count is `usize::MAX`; the dangling pointer is aligned.
    let all_addresses = unsafe { core::slice::from_raw_parts(NonNull::<()>::dangling().as_ptr(), usize::MAX) };

    values.try_extend_from_slice(all_addresses).unwrap();
    let error = values.try_extend_from_slice([()]).unwrap_err();

    assert!(error.is_capacity_overflow());
    assert_eq!(values.len(), usize::MAX);
}

#[test]
fn insertion_removal_and_bounds_checks_match_vector_contract() {
    let arena = LocalArena::new();
    let mut values = arena.alloc_vec_with_capacity::<i32>(8);
    values.extend([10, 30, 40]);
    values.insert(1, 20);
    values.try_insert(values.len(), 50).unwrap();
    assert_eq!(values.as_slice(), &[10, 20, 30, 40, 50]);
    assert_eq!(values.remove(1), 20);
    assert_eq!(values.swap_remove(1), 30);
    assert_eq!(values.as_slice(), &[10, 50, 40]);
    values.truncate(1);
    values.truncate(10);
    assert_eq!(values.as_slice(), &[10]);

    assert!(panic_message(|| values.insert(3, 0)).contains("insertion index"));
    assert!(
        panic_message(|| {
            _ = values.remove(1);
        })
        .contains("removal index")
    );
    assert!(
        panic_message(|| {
            _ = values.swap_remove(1);
        })
        .contains("swap_remove index")
    );
}

#[test]
fn mutation_and_iteration_edge_cases_obey_collection_contracts() {
    let arena = LocalArena::new();

    let mut unique = arena.alloc_vec::<i32>();
    unique.extend([10, 11, 20, 21]);
    unique.dedup_by_key(|value| *value / 10);
    assert_eq!(unique.as_slice(), &[10, 20]);

    let mut resized = arena.alloc_vec_with_capacity::<i32>(1);
    resized.try_resize(4, 7).unwrap();
    assert_eq!(resized.as_slice(), &[7, 7, 7, 7]);
    let calls = Cell::new(0);
    resized
        .try_resize_with(6, || {
            calls.set(calls.get() + 1);
            9
        })
        .unwrap();
    assert_eq!(calls.get(), 2);
    assert_eq!(resized.as_slice(), &[7, 7, 7, 7, 9, 9]);

    let mut empty = arena.alloc_vec::<i32>();
    assert_eq!(empty.pop_if(|_| true), None);

    let mut ranged = arena.alloc_vec::<u8>();
    ranged.extend([1, 2, 3, 4]);
    let removed: Vec<_> = ranged.drain((Bound::Excluded(0), Bound::Included(1))).collect();
    assert_eq!(removed, [2]);
    assert_eq!(ranged.as_slice(), &[1, 3, 4]);
}

#[test]
fn insertion_reports_allocator_failure_without_changing_the_vector() {
    let arena = LocalArena::new_in(FailingAllocator::new(0));
    let mut values = arena.alloc_vec::<u8>();

    assert!(values.try_insert(0, 7).is_err());
    assert!(values.is_empty());
    assert!(panic_message(|| values.insert(0, 8)).contains("backing allocator failed"));
}

#[test]
fn string_replacement_exercises_longer_equal_and_shorter_vector_replacements() {
    let arena = LocalArena::new();
    let mut value = arena.alloc_string();
    value.push_str("abcdef");

    value.replace_range(2..4, "WXYZ");
    assert_eq!(value.as_str(), "abWXYZef");
    value.try_replace_range(2..6, "12ab").unwrap();
    assert_eq!(value.as_str(), "ab12abef");
    value.replace_range(2..4, "");
    assert_eq!(value.as_str(), "ababef");

    let failing = LocalArena::new_in(FailingAllocator::new(0));
    let mut unchanged = failing.alloc_string();
    assert!(unchanged.try_replace_range(0..0, "x").is_err());
    assert!(unchanged.is_empty());
}

#[test]
fn shrinking_string_replacement_moves_the_tail_to_the_exact_new_offset() {
    let arena = LocalArena::new();
    let mut value = arena.alloc_string();
    value.push_str("abcdef");

    value.replace_range(1..4, "X");

    assert_eq!(value.as_str(), "aXef");
}

#[test]
fn retention_deduplication_and_cloning_preserve_collection_behavior() {
    let arena = LocalArena::new();
    let mut values = arena.alloc_vec::<i32>();
    values.extend([1, 2, 2, 3, 3, 3, 4]);
    values.retain(|item| item % 2 == 0);
    assert_eq!(values.as_slice(), &[2, 2, 4]);
    values.retain_mut(|item| {
        *item *= 10;
        *item != 40
    });
    assert_eq!(values.as_slice(), &[20, 20]);
    values.dedup();
    assert_eq!(values.as_slice(), &[20]);

    let mut by_bucket = arena.alloc_vec::<i32>();
    by_bucket.extend([10, 11, 20, 21, 20]);
    by_bucket.dedup_by(|left, right| *left / 10 == *right / 10);
    by_bucket.dedup_by_key(|item| *item / 10);
    assert_eq!(by_bucket.as_slice(), &[10, 20]);

    let mut one = arena.alloc_vec::<i32>();
    one.push(9);
    one.dedup();
    let cloned = one.clone();
    assert_eq!(cloned.as_slice(), &[9]);

    let mut empty = arena.alloc_vec::<i32>();
    empty.dedup_by(|_, _| true);
    assert!(empty.is_empty());
}

#[test]
fn range_extension_reserves_and_checks_every_range_boundary() {
    let arena = LocalArena::new();
    let mut values = arena.alloc_vec::<String>();
    values.extend(["a", "b", "c", "d"].map(str::to_owned));

    values.try_extend_from_within((Bound::Excluded(0), Bound::Included(1))).unwrap();
    values.extend_from_within(2..3);
    assert_eq!(values.as_slice(), ["a", "b", "c", "d", "b", "c"]);

    let start_overflow = panic_message(|| {
        values.extend_from_within((Bound::Excluded(usize::MAX), Bound::Unbounded));
    });
    assert!(start_overflow.contains("start bound overflows"));
    let end_overflow = panic_message(|| {
        values.extend_from_within((Bound::Unbounded, Bound::Included(usize::MAX)));
    });
    assert!(end_overflow.contains("end bound overflows"));
    assert!(panic_message(|| values.extend_from_within((Bound::Included(3), Bound::Excluded(2)))).contains("start > end"));
    assert!(panic_message(|| values.extend_from_within(..8)).contains("out of bounds"));

    let failing = LocalArena::new_in(FailingAllocator::new(0));
    let mut failing_values = failing.alloc_vec::<String>();
    failing_values.try_extend_from_within(..).unwrap();

    let growth_failure = LocalArena::builder_in(FailingAllocator::new(1)).max_normal_alloc(4096).build();
    let mut failing_values = growth_failure.alloc_vec_with_capacity::<u8>(3000);
    failing_values.extend(core::iter::repeat_n(7, 3000));
    assert!(failing_values.try_extend_from_within(0..1).is_err());
    assert_eq!(failing_values.len(), 3000);
}

#[test]
fn range_extension_reserves_only_the_selected_element_count() {
    let arena = LocalArena::new_in(FailingAllocator::new(1));
    let mut values = arena.alloc_vec_with_capacity::<u8>(4);
    values.extend([1, 2]);

    values.try_extend_from_within(1..2).unwrap();

    assert_eq!(values.as_slice(), &[1, 2, 2]);
}

#[test]
fn append_covers_empty_absorption_zst_and_relocation_paths() {
    let arena = LocalArena::new();
    let mut left = arena.alloc_vec::<u8>();
    left.reserve_exact(2);
    left.extend([1, 2]);
    let mut right = left.split_off(1);
    left.append(&mut right);
    assert_eq!(left.as_slice(), &[1, 2]);
    assert!(right.is_empty());

    let mut empty = arena.alloc_vec::<u8>();
    left.try_append(&mut empty).unwrap();
    assert_eq!(left.as_slice(), &[1, 2]);

    let mut spaced_left = arena.alloc_vec::<u8>();
    spaced_left.reserve_exact(3);
    spaced_left.extend([3, 4, 5]);
    let _spacer = arena.alloc(9_u8);
    let mut spaced_right = arena.alloc_vec::<u8>();
    spaced_right.extend([6, 7]);
    spaced_left.append(&mut spaced_right);
    assert_eq!(spaced_left.as_slice(), &[3, 4, 5, 6, 7]);

    let mut zst_left = arena.alloc_vec::<()>();
    let mut zst_right = arena.alloc_vec::<()>();
    zst_left.push(());
    zst_right.push(());
    let source_capacity = zst_right.capacity();
    zst_left.append(&mut zst_right);
    assert_eq!(zst_left.len(), 2);
    assert_eq!(zst_right.capacity(), source_capacity);
}

#[test]
fn drop_paths_release_every_owned_element_exactly_once() {
    #[derive(Debug)]
    struct Counted(Rc<Cell<usize>>);

    impl Drop for Counted {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    let arena = LocalArena::new();
    let drops = Rc::new(Cell::new(0));
    {
        let mut values = arena.alloc_vec::<Counted>();
        values.extend((0..4).map(|_| Counted(Rc::clone(&drops))));
    }
    assert_eq!(drops.get(), 4);

    let drops = Rc::new(Cell::new(0));
    {
        let mut values = arena.alloc_vec::<Counted>();
        values.extend((0..4).map(|_| Counted(Rc::clone(&drops))));
        drop(values.drain(1..3));
        assert_eq!(drops.get(), 2);
    }
    assert_eq!(drops.get(), 4);

    let drops = Rc::new(Cell::new(0));
    {
        let mut values = arena.alloc_vec::<Counted>();
        values.extend((0..2).map(|_| Counted(Rc::clone(&drops))));
        drop(values.drain(1..2));
        assert_eq!(drops.get(), 1);
    }
    assert_eq!(drops.get(), 2);

    let drops = Rc::new(Cell::new(0));
    {
        let mut values = arena.alloc_vec::<Counted>();
        values.extend((0..3).map(|_| Counted(Rc::clone(&drops))));
        drop(values.splice(1..3, core::iter::empty()));
        assert_eq!(drops.get(), 2);
    }
    assert_eq!(drops.get(), 3);
}

#[test]
fn splice_drops_removed_elements_before_moving_its_tail() {
    struct Counted<'a> {
        index: usize,
        drops: &'a [Cell<usize>],
    }

    impl Drop for Counted<'_> {
        fn drop(&mut self) {
            self.drops[self.index].set(self.drops[self.index].get() + 1);
        }
    }

    let arena = LocalArena::new();
    let drops = [Cell::new(0), Cell::new(0), Cell::new(0)];
    {
        let mut values = arena.alloc_vec::<Counted<'_>>();
        values.extend((0..3).map(|index| Counted { index, drops: &drops }));
        drop(values.splice(0..2, core::iter::empty()));
    }

    assert!(drops.into_iter().all(|count| count.get() == 1));
}

#[test]
fn append_reports_failure_and_preserves_the_source() {
    let successful = LocalArena::new_in(FailingAllocator::new(1));
    let failing = LocalArena::new_in(FailingAllocator::new(0));
    let mut left = failing.alloc_vec::<u8>();
    let mut right = successful.alloc_vec::<u8>();
    right.try_reserve_exact(1).unwrap();
    right.push(9);

    assert!(left.try_append(&mut right).is_err());
    assert!(left.is_empty());
    assert_eq!(right.as_slice(), &[9]);
    assert!(panic_message(|| left.append(&mut right)).contains("allocation failed"));
}

#[test]
fn fallible_resize_reports_failure_without_partial_growth() {
    for with_generator in [false, true] {
        let arena = LocalArena::new_in(FailingAllocator::new(0));
        let mut values = arena.alloc_vec::<u8>();
        let result = if with_generator {
            values.try_resize_with(2, || 7)
        } else {
            values.try_resize(2, 7)
        };
        assert!(result.is_err());
        assert!(values.is_empty());
    }
}

#[test]
fn infallible_resize_with_uses_the_requested_length() {
    let arena = LocalArena::new();
    let mut values = arena.alloc_vec::<u8>();
    values.push(1);
    let calls = Cell::new(0);

    values.resize_with(4, || {
        calls.set(calls.get() + 1);
        7
    });

    assert_eq!(calls.get(), 3);
    assert_eq!(values.as_slice(), &[1, 7, 7, 7]);
}

#[test]
fn reserve_and_resize_cover_exact_growth_shrink_and_overflow() {
    let arena = LocalArena::new();
    let mut values = arena.alloc_vec::<u32>();
    values.reserve_exact(4);
    assert_eq!(values.capacity(), 4);
    values.reserve_exact(2);
    values.try_reserve_exact(8).unwrap();
    values.resize(3, 7);
    values.resize(2, 8);
    assert_eq!(values.as_slice(), &[7, 7]);
    values.resize(2, 9);
    values.resize_with(5, || 11);
    values
        .try_resize_with(3, || panic!("shrinking does not call the generator"))
        .unwrap();
    assert_eq!(values.as_slice(), &[7, 7, 11]);
    values.try_resize(4, 13).unwrap();
    assert_eq!(values.as_slice(), &[7, 7, 11, 13]);

    let error = values.try_reserve_exact(usize::MAX).unwrap_err();
    assert!(error.is_capacity_overflow());
    assert!(panic_message(|| values.reserve_exact(usize::MAX)).contains("addressable limit"));
}

#[test]
fn exact_reserve_reports_each_capacity_overflow_as_an_error() {
    let arena = LocalArena::new();
    let mut bytes = arena.alloc_vec::<u8>();
    _ = bytes.try_reserve_exact(usize::MAX).unwrap_err();

    let mut words = arena.alloc_vec::<u16>();
    _ = words.try_reserve_exact(usize::MAX).unwrap_err();
}

#[test]
fn exact_reserve_rejects_refill_hint_overflow_without_panicking() {
    #[repr(align(32768))]
    struct TooAligned {
        _value: u8,
    }

    let arena = LocalArena::new();
    let mut values = arena.alloc_vec::<TooAligned>();
    let payload_capacity = usize::MAX / core::mem::size_of::<TooAligned>();

    let error = values.try_reserve_exact(payload_capacity).unwrap_err();

    assert!(error.is_capacity_overflow());
}

#[test]
fn resize_guards_restore_the_original_length_after_panics() {
    #[derive(Debug)]
    struct ClonePanic {
        clone_count: Rc<Cell<usize>>,
    }

    impl Clone for ClonePanic {
        fn clone(&self) -> Self {
            let count = self.clone_count.get();
            self.clone_count.set(count + 1);
            assert!(count != 1, "planned clone panic");
            Self {
                clone_count: Rc::clone(&self.clone_count),
            }
        }
    }

    let arena = LocalArena::new();
    let mut values = arena.alloc_vec::<ClonePanic>();
    values.push(ClonePanic {
        clone_count: Rc::new(Cell::new(0)),
    });

    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            values.resize(
                4,
                ClonePanic {
                    clone_count: Rc::new(Cell::new(0)),
                },
            );
        }))
        .is_err()
    );
    assert_eq!(values.len(), 1);

    let calls = Cell::new(0);
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            values
                .try_resize_with(4, || {
                    calls.set(calls.get() + 1);
                    assert_ne!(calls.get(), 2, "planned generator panic");
                    ClonePanic {
                        clone_count: Rc::new(Cell::new(0)),
                    }
                })
                .unwrap();
        }))
        .is_err()
    );
    assert_eq!(values.len(), 1);
}

#[test]
fn shrink_split_pop_and_flatten_cover_storage_boundaries() {
    let arena = LocalArena::new();
    let mut values = arena.alloc_vec_with_capacity::<u16>(16);
    values.extend([1, 2, 3]);
    values.shrink_to(8);
    values.shrink_to_fit();
    assert_eq!(values.as_slice(), &[1, 2, 3]);
    assert_eq!(values.pop(), Some(3));
    assert_eq!(values.pop(), Some(2));
    assert_eq!(values.pop(), Some(1));
    assert_eq!(values.pop(), None);

    let mut split = arena.alloc_vec::<u16>();
    split.extend([1, 2, 3, 4]);
    let empty = split.split_off(split.len());
    assert!(empty.is_empty());
    assert_eq!(empty.capacity(), 0);
    let tail = split.split_off(2);
    assert_eq!(split.as_slice(), &[1, 2]);
    assert_eq!(tail.as_slice(), &[3, 4]);
    let mut one_tail = arena.alloc_vec::<u16>();
    one_tail.extend([5, 6]);
    let one_tail = one_tail.split_off(1);
    assert_eq!(one_tail.as_slice(), &[6]);
    assert!(
        panic_message(|| {
            _ = split.split_off(3);
        })
        .contains("split index out of bounds")
    );

    assert_eq!(split.pop_if(|_| false), None);
    assert_eq!(tail.clone().pop_if(|value| *value == 4), Some(4));
    let mut flat_source = arena.alloc_vec::<[u32; 2]>();
    flat_source.extend([[1, 2], [3, 4]]);
    assert_eq!(flat_source.into_flattened().as_slice(), &[1, 2, 3, 4]);

    let mut zst_source = arena.alloc_vec::<[(); 2]>();
    zst_source.push([(), ()]);
    let zst_flat = zst_source.into_flattened();
    assert_eq!(zst_flat.len(), 2);
    assert_eq!(zst_flat.capacity(), usize::MAX);

    let mut reclaimable = arena.alloc_vec_with_capacity::<u16>(16);
    reclaimable.shrink_to_fit();
    assert_eq!(reclaimable.capacity(), 0);
    reclaimable.reserve_exact(16);
    reclaimable.extend([5, 8, 13]);
    reclaimable.shrink_to(32);
    assert_eq!(reclaimable.capacity(), 16);
    reclaimable.shrink_to(8);
    assert_eq!(reclaimable.capacity(), 8);
    reclaimable.shrink_to_fit();
    assert_eq!(reclaimable.capacity(), reclaimable.len());
}

#[test]
fn shrink_to_fit_reclaims_grown_tail_in_preallocated_chunk() {
    let arena = LocalArena::builder().with_capacity(16 * 1024).max_normal_alloc(4096).build();
    let mut values = arena.alloc_vec_with_capacity::<u8>(1);
    let original = values.as_ptr();

    values.reserve_exact(8192);

    assert_eq!(values.as_ptr(), original);
    assert!(values.capacity() >= 8192);
    values.extend(core::iter::repeat_n(7_u8, 8192));
    values.truncate(4);
    values.shrink_to_fit();

    assert_eq!(values.as_slice(), &[7, 7, 7, 7]);
    assert_eq!(values.capacity(), values.len());
}

#[test]
fn oversized_freezable_storage_freezes_with_initialized_prefix() {
    let arena = LocalArena::builder().max_normal_alloc(4096).build();
    let mut values = arena.alloc_vec_with_capacity::<u32>(1);
    values.extend([10, 20]);
    values.reserve_exact(2048);
    values.extend([30, 40]);
    let boxed = values.into_boxed_slice();
    assert_eq!(&*boxed, &[10, 20, 30, 40]);

    let mut values = arena.alloc_vec_with_capacity::<u32>(1);
    values.extend([50, 60]);
    values.reserve_exact(2048);
    values.extend([70, 80]);
    let shared = values.into_rc_slice();
    assert_eq!(&*shared, &[50, 60, 70, 80]);
    assert_eq!(multitude::LocalRc::strong_count(&shared), 1);
    let clone = shared.clone();
    assert_eq!(multitude::LocalRc::strong_count(&shared), 2);
    assert_eq!(multitude::LocalRc::strong_count(&clone), 2);
    assert_eq!(&*clone, &[50, 60, 70, 80]);
    drop(clone);
    assert_eq!(multitude::LocalRc::strong_count(&shared), 1);
}

#[test]
fn oversized_non_freezable_storage_honors_requested_capacity() {
    /// Forces the ordinary slice path because its alignment exceeds the
    /// smart-pointer prefix limit.
    #[derive(Clone, Copy, Debug)]
    #[repr(align(32768))]
    struct OverAligned {
        _value: u8,
    }

    let arena = LocalArena::builder().max_normal_alloc(4096).build();
    let mut values = arena.alloc_vec::<OverAligned>();

    // Reserve without constructing 32 KiB-aligned stack temporaries (which
    // trip Windows x64 MSVC stack-probe limits under unoptimized coverage).
    values.try_reserve_exact(2).unwrap();
    let capacity = values.capacity();
    assert!(capacity >= 2);
    assert!(values.spare_capacity_mut().len() >= 2);
    assert_eq!(values.as_ptr().cast::<u8>().align_offset(align_of::<OverAligned>()), 0);
}

#[cfg(feature = "stats")]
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

#[test]
fn drain_covers_double_ended_debug_cleanup_and_invalid_ranges() {
    let arena = LocalArena::new();
    let mut values = arena.alloc_vec::<u32>();
    values.extend([1, 2, 3, 4, 5]);
    let mut drain = values.drain(1..4);
    assert!(format!("{drain:?}").contains("remaining: 3"));
    assert_eq!(drain.size_hint(), (3, Some(3)));
    assert_eq!(drain.next(), Some(2));
    assert_eq!(drain.next_back(), Some(4));
    assert_eq!(drain.next(), Some(3));
    assert_eq!(drain.next(), None);
    drop(drain);
    assert_eq!(values.as_slice(), &[1, 5]);

    let mut cleanup = arena.alloc_vec::<String>();
    cleanup.extend(["a", "b", "c"].map(str::to_owned));
    {
        let mut drain = cleanup.drain(1..3);
        assert_eq!(drain.next().as_deref(), Some("b"));
    }
    assert_eq!(cleanup.as_slice(), ["a"]);

    let mut zst = arena.alloc_vec::<()>();
    zst.extend([(), (), ()]);
    {
        let mut drain = zst.drain(..2);
        assert_eq!(drain.next(), Some(()));
    }
    assert_eq!(zst.len(), 1);

    let mut open_ended = arena.alloc_vec::<u8>();
    open_ended.extend([1, 2, 3]);
    let removed: Vec<_> = open_ended.drain(1..).collect();
    assert_eq!(removed, [2, 3]);
    assert_eq!(open_ended.as_slice(), &[1]);

    assert!(
        panic_message(|| {
            _ = values.drain((Bound::Excluded(usize::MAX), Bound::Unbounded));
        })
        .contains("start bound")
    );
    assert!(
        panic_message(|| {
            _ = values.drain((Bound::Unbounded, Bound::Included(usize::MAX)));
        })
        .contains("end bound")
    );
    assert!(
        panic_message(|| {
            _ = values.drain((Bound::Included(2), Bound::Excluded(1)));
        })
        .contains("start > end")
    );
    assert!(
        panic_message(|| {
            _ = values.drain(..3);
        })
        .contains("end > len")
    );
}

#[test]
fn splice_covers_iteration_debug_growth_and_panic_rotation() {
    let arena = LocalArena::new();
    let mut values = arena.alloc_vec_with_capacity::<u32>(2);
    values.extend([10, 20, 30, 40]);
    let mut splice = values.splice(1..3, 50..55);
    assert!(format!("{splice:?}").contains("remaining: 2"));
    assert_eq!(splice.size_hint(), (2, Some(2)));
    assert_eq!(splice.next(), Some(20));
    assert_eq!(splice.next_back(), Some(30));
    drop(splice);
    assert_eq!(values.as_slice(), &[10, 50, 51, 52, 53, 54, 40]);

    let mut replacement = 0;
    let replacements = core::iter::from_fn(|| {
        replacement += 1;
        if replacement == 1 {
            Some(99)
        } else {
            panic!("planned replacement panic");
        }
    });
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            drop(values.splice(1..6, replacements));
        }))
        .is_err()
    );
    assert_eq!(values.as_slice(), &[10, 99, 40]);
}

#[test]
fn into_iter_covers_owned_borrowed_mutable_and_debug_iteration() {
    let arena = LocalArena::new();
    let mut values = arena.alloc_vec::<u32>();
    values.extend([1, 2, 3, 4]);
    let sum: u32 = (&values).into_iter().sum();
    assert_eq!(sum, 10);
    for value in &mut values {
        *value += 10;
    }
    assert_eq!(values.as_slice(), &[11, 12, 13, 14]);

    let mut iter = values.into_iter();
    assert!(format!("{iter:?}").contains("remaining: 4"));
    assert_eq!(iter.len(), 4);
    assert_eq!(iter.next(), Some(11));
    assert_eq!(iter.next_back(), Some(14));
    assert_eq!(iter.size_hint(), (2, Some(2)));
    assert_eq!(iter.collect::<Vec<_>>(), [12, 13]);
}

#[test]
fn conversion_traits_build_vectors_from_all_supported_inputs() {
    let arena = LocalArena::new();
    let slice = [1_i32, 2, 3];
    assert_eq!(LocalVec::from_in(slice.as_slice(), &arena).as_slice(), slice);

    let mut mutable = [4_i32, 5, 6];
    assert_eq!(LocalVec::from_in(mutable.as_mut_slice(), &arena).as_slice(), &[4, 5, 6]);
    assert_eq!(LocalVec::from_in([7_i32, 8], &arena).as_slice(), &[7, 8]);
    assert_eq!(LocalVec::from_in(Box::<[i32]>::from([9, 10]), &arena).as_slice(), &[9, 10]);

    let borrowed = Cow::Borrowed(slice.as_slice());
    assert_eq!(LocalVec::from_in(borrowed, &arena).as_slice(), &[1, 2, 3]);
    let owned = Cow::Owned(vec![11_i32, 12]);
    assert_eq!(LocalVec::from_in(owned, &arena).as_slice(), &[11, 12]);

    let collected: LocalVec<i32> = (13..16).collect_in(&arena);
    assert_eq!(collected.as_slice(), &[13, 14, 15]);
    let trait_built = <LocalVec<i32> as LocalFromIteratorIn<'_, i32>>::from_iter_in([16, 17], &arena);
    assert_eq!(trait_built.as_slice(), &[16, 17]);
}

#[test]
fn split_off_tail_freezes_into_boxed_slice_via_fallback() {
    let arena = LocalArena::new();
    let mut values = arena.alloc_vec::<u32>();
    values.extend([1, 2, 3, 4]);

    let tail = values.split_off(1);
    let frozen = tail.into_boxed_slice();

    assert_eq!(&*frozen, &[2, 3, 4]);
    assert_eq!(values.as_slice(), &[1]);
}

#[test]
fn freeze_covers_in_place_fallback_leak_box_rc_and_allocation_errors() {
    let arena = LocalArena::new();
    let mut source = arena.alloc_vec::<u32>();
    source.extend([1, 2, 3, 4]);
    assert_eq!(&*source.clone().into_boxed_slice(), &[1, 2, 3, 4]);

    let mut split = arena.alloc_vec::<u32>();
    split.extend([1, 2, 3, 4]);
    let tail = split.split_off(1);
    assert_eq!(&*tail.try_into_boxed_slice().unwrap(), &[2, 3, 4]);

    let mut source = arena.alloc_vec::<u32>();
    source.extend([5, 6]);
    assert_eq!(&*source.try_into_rc_slice().unwrap(), &[5, 6]);

    let mut split = arena.alloc_vec::<u32>();
    split.extend([7, 8, 9]);
    let tail = split.split_off(1);
    assert_eq!(&*tail.into_rc_slice(), &[8, 9]);

    let mut leak = arena.alloc_vec_with_capacity::<u32>(8);
    leak.extend([10, 11]);
    let leaked = leak.leak();
    leaked[0] = 12;
    assert_eq!(leaked, &[12, 11]);

    for is_box in [false, true] {
        let failing = LocalArena::builder_in(FailingAllocator::new(1)).max_normal_alloc(4096).build();
        let mut full = failing.alloc_vec_with_capacity::<u8>(3000);
        full.extend(core::iter::repeat_n(7_u8, 3000));
        let tail = full.split_off(1);
        if is_box {
            _ = tail.try_into_boxed_slice().unwrap_err();
        } else {
            _ = tail.try_into_rc_slice().unwrap_err();
        }
    }
}

#[test]
fn standard_collection_traits_delegate_to_slice_behavior() {
    let arena = LocalArena::new();
    let mut values = arena.alloc_vec::<i32>();
    values.extend([1, 2, 3]);
    let mut same = arena.alloc_vec::<i32>();
    same.extend([1, 2, 3]);
    let mut lesser = arena.alloc_vec::<i32>();
    lesser.extend([0, 9]);

    let deref: &[i32] = &values;
    assert_eq!(deref, &[1, 2, 3]);
    {
        let deref_mut: &mut [i32] = &mut values;
        deref_mut[0] = 9;
        assert_eq!(deref_mut[0], 9);
        deref_mut[0] = 1;
    }
    let as_ref: &[i32] = values.as_ref();
    assert_eq!(as_ref, [1, 2, 3]);
    let as_mut: &mut [i32] = values.as_mut();
    as_mut[0] = 1;
    let borrowed: &[i32] = Borrow::borrow(&values);
    assert_eq!(borrowed, &[1, 2, 3]);
    let borrowed_mut: &mut [i32] = BorrowMut::borrow_mut(&mut values);
    borrowed_mut[2] = 4;
    assert_eq!(values.as_slice(), &[1, 2, 4]);

    values[2] = 3;
    values.extend(&[5, 6][..]);
    assert_eq!(values.as_slice(), &[1, 2, 3, 5, 6]);

    let self_ref: &LocalVec<'_, i32> = values.as_ref();
    assert_eq!(self_ref.as_slice(), &[1, 2, 3, 5, 6]);
    let self_mut: &mut LocalVec<'_, i32> = values.as_mut();
    self_mut.push(7);
    assert_eq!(values.as_slice(), &[1, 2, 3, 5, 6, 7]);

    assert_eq!(format!("{same:?}"), "[1, 2, 3]");
    assert_eq!(same, values.as_slice()[..3]);
    assert_eq!(same, [1, 2, 3]);
    assert_eq!(same, &[1, 2, 3]);
    assert_eq!(Cow::Borrowed(&[1_i32, 2, 3][..]), same);
    assert_eq!(same.partial_cmp(&lesser), Some(Ordering::Greater));
    assert_eq!(same.cmp(&lesser), Ordering::Greater);
    assert_eq!(lesser.cmp(&same), Ordering::Less);

    assert!(<[i32] as PartialEq<LocalVec<'_, i32>>>::eq(&[1, 2, 3], &same));
    assert!(<LocalVec<'_, i32> as PartialEq<LocalVec<'_, i32>>>::eq(&same, &same));
    assert_ne!(same, lesser);
    assert!(<[i32] as PartialEq<LocalVec<'_, i32>>>::ne(&[0, 9], &same));
    assert!(<LocalVec<'_, i32> as PartialEq<[i32]>>::ne(&same, &[0, 9]));
    assert!(<LocalVec<'_, i32> as PartialEq<&[i32]>>::ne(&same, &&[0_i32, 9][..]));
    assert!(<&[i32] as PartialEq<LocalVec<'_, i32>>>::ne(&&[0_i32, 9][..], &same));
    assert!(<LocalVec<'_, i32> as PartialEq<&mut [i32]>>::ne(&same, &&mut [0_i32, 9][..]));
    assert!(<&mut [i32] as PartialEq<LocalVec<'_, i32>>>::ne(&&mut [0_i32, 9][..], &same));
    assert!(<LocalVec<'_, i32> as PartialEq<[i32; 2]>>::ne(&same, &[0, 9]));
    assert!(<LocalVec<'_, i32> as PartialEq<&[i32; 2]>>::ne(&same, &&[0, 9]));
    assert!(<Cow<'_, [i32]> as PartialEq<LocalVec<'_, i32>>>::ne(
        &Cow::Borrowed(&[0_i32, 9][..]),
        &same
    ));
    let shared: &[i32] = &[1, 2, 3];
    assert!(<LocalVec<'_, i32> as PartialEq<&[i32]>>::eq(&same, &shared));
    assert!(<&[i32] as PartialEq<LocalVec<'_, i32>>>::eq(&shared, &same));
    let mut mutable = [1_i32, 2, 3];
    let mutable_slice = mutable.as_mut_slice();
    assert!(<LocalVec<'_, i32> as PartialEq<&mut [i32]>>::eq(&same, &mutable_slice));
    assert!(<&mut [i32] as PartialEq<LocalVec<'_, i32>>>::eq(&mutable_slice, &same));

    let mut left_hasher = DefaultHasher::new();
    same.hash(&mut left_hasher);
    let mut right_hasher = DefaultHasher::new();
    [1_i32, 2, 3].as_slice().hash(&mut right_hasher);
    assert_eq!(left_hasher.finish(), right_hasher.finish());
}

#[test]
fn array_conversion_returns_mismatches_and_moves_equal_vectors() {
    let arena = LocalArena::new();
    let mut exact = arena.alloc_vec::<u16>();
    exact.extend([10, 20, 30]);
    let array: [u16; 3] = exact.try_into().unwrap();
    assert_eq!(array, [10, 20, 30]);

    let mut mismatch = arena.alloc_vec::<u16>();
    mismatch.push(40);
    let original = <[u16; 2]>::try_from(mismatch).unwrap_err();
    assert_eq!(original.as_slice(), &[40]);

    {
        #[derive(Debug)]
        struct Counted(Rc<Cell<usize>>);

        impl Drop for Counted {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }

        let drops = Rc::new(Cell::new(0));
        let mut counted = arena.alloc_vec::<Counted>();
        counted.push(Counted(Rc::clone(&drops)));
        let [value]: [Counted; 1] = counted.try_into().unwrap();
        assert_eq!(drops.get(), 0);
        drop(value);
        assert_eq!(drops.get(), 1);
    }
}

#[test]
fn public_iterators_drop_unconsumed_values_once() {
    struct Counted(Rc<Cell<usize>>);

    impl Drop for Counted {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    let arena = LocalArena::new();
    let drops = Rc::new(Cell::new(0));
    let mut values = arena.alloc_vec::<Counted>();
    for _ in 0..4 {
        values.push(Counted(Rc::clone(&drops)));
    }
    {
        let mut iter = values.into_iter();
        _ = iter.next();
        _ = iter.next_back();
    }
    assert_eq!(drops.get(), 4);
}

#[cfg(feature = "std")]
#[test]
fn std_write_trait_appends_flushes_and_accepts_empty_input() {
    use std::io::Write as _;

    let arena = LocalArena::new();
    let mut values = arena.alloc_vec::<u8>();
    assert_eq!(values.write(b"hello").unwrap(), 5);
    values.write_all(b" world").unwrap();
    assert_eq!(values.write(&[]).unwrap(), 0);
    values.write_all(&[]).unwrap();
    values.flush().unwrap();
    assert_eq!(values.as_slice(), b"hello world");
}

#[cfg(feature = "serde")]
#[test]
fn serde_serialize_trait_uses_slice_representation() {
    let arena = LocalArena::new();
    let mut values = arena.alloc_vec::<u16>();
    values.extend([3, 5, 8]);

    assert_eq!(serde_json::to_string(&values).unwrap(), "[3,5,8]");
}
