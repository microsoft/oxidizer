// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(
    clippy::unwrap_used,
    reason = "fixture setup and checked owner operations must succeed so unexpected failures fail immediately"
)]
#![allow(clippy::multiple_unsafe_ops_per_block, reason = "test code groups related unsafe operations")]

//! Public tests for `LocalRc`.

use core::alloc::Layout;
use core::cell::Cell;
use core::fmt::Display;
use core::marker::PhantomPinned;
use std::rc::Rc;

use multitude::{LocalArena, LocalRc};

#[test]
fn rc_clone_identity_counts_and_unique_mutation_follow_strong_ownership() {
    let arena = LocalArena::new();
    let mut value = arena.alloc_rc(5_u64);
    assert_eq!(LocalRc::strong_count(&value), 1);
    *LocalRc::get_mut(&mut value).unwrap() = 6;
    let clone = value.clone();
    assert!(LocalRc::ptr_eq(&value, &clone));
    assert_eq!(LocalRc::strong_count(&value), 2);
    assert!(LocalRc::get_mut(&mut value).is_none());
    drop(clone);
    assert_eq!(LocalRc::strong_count(&value), 1);
    assert_eq!(*value, 6);
}

#[test]
fn rc_supports_pin() {
    struct Pinned {
        value: u64,
        _pin: PhantomPinned,
    }

    let arena = LocalArena::new();
    let pinned = arena.alloc_rc_pin(Pinned {
        value: 9,
        _pin: PhantomPinned,
    });
    assert_eq!(pinned.value, 9);
}

#[test]
fn rc_supports_unsize_and_trait_coercion() {
    #[multitude::dst::pointee]
    trait Value: Display {}
    impl<T: Display> Value for T {}

    let arena = LocalArena::new();
    let value = arena.alloc_rc(12_u32);
    let erased: LocalRc<dyn Value> = LocalRc::unsize(value, multitude::coerce!(dyn Value));
    assert_eq!(erased.to_string(), "12");
}

#[test]
fn rc_supports_dst_initialization() {
    const ITEM_COUNT: usize = 4;
    let arena = LocalArena::new();
    let layout = Layout::array::<u32>(ITEM_COUNT).unwrap();
    // SAFETY: the layout, metadata, and initializer use the same item count,
    // and the closure initializes the complete payload.
    let values = unsafe {
        arena.alloc_dst_rc(layout, ITEM_COUNT, |pointer: *mut [u32]| {
            for index in 0..ITEM_COUNT {
                pointer.cast::<u32>().add(index).write(u32::try_from(index).unwrap());
            }
        })
    };
    assert_eq!(&*values, &[0, 1, 2, 3]);

    // SAFETY: the layout, metadata, and initializer use the same item count,
    // and the closure initializes the complete payload before it escapes.
    let pinned = unsafe {
        arena.alloc_dst_rc_pin(layout, ITEM_COUNT, |pointer: *mut [u32]| {
            for index in 0..ITEM_COUNT {
                pointer.cast::<u32>().add(index).write(1);
            }
        })
    };
    assert_eq!(&*pinned, &[1, 1, 1, 1]);
}

#[test]
fn rc_supports_assume_init() {
    let arena = LocalArena::new();
    let uninit = arena.alloc_zeroed_rc::<u32>();
    // SAFETY: `alloc_zeroed_rc` initialized a valid all-zero `u32`.
    let initialized = unsafe { uninit.assume_init() };
    assert_eq!(*initialized, 0);
}

#[test]
fn rc_drops_only_once_at_the_final_owner() {
    struct DropCounter(Rc<Cell<usize>>);
    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    let arena = LocalArena::new();
    let drops = Rc::new(Cell::new(0));
    let value = arena.alloc_rc(DropCounter(Rc::clone(&drops)));
    let clone = value.clone();
    drop(value);
    assert_eq!(drops.get(), 0);
    drop(clone);
    assert_eq!(drops.get(), 1);
}

#[test]
fn rc_serializes_utf16() {
    let arena = LocalArena::new();
    let text = arena.alloc_utf16_str_rc_from_str("shared");
    assert_eq!(serde_json::to_string(&text).unwrap(), "\"shared\"");
}
