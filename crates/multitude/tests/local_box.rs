// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(clippy::unwrap_used, reason = "test code")]
#![allow(clippy::multiple_unsafe_ops_per_block, reason = "test code groups related unsafe operations")]

//! Public tests for `LocalBox`.

use core::alloc::Layout;
use core::fmt::Display;
use core::marker::PhantomPinned;
use core::pin::Pin;

use multitude::{LocalArena, LocalBox};

#[test]
fn box_supports_pin_mutation_and_initialization() {
    struct Pinned {
        value: u64,
        _pin: PhantomPinned,
    }

    let arena = LocalArena::new();
    let pinned = arena.alloc_box_pin(Pinned {
        value: 4,
        _pin: PhantomPinned,
    });
    assert_eq!(pinned.value, 4);
    let address = (&raw const *pinned).addr();
    drop(pinned);
    assert_eq!(address % 8, 0);

    let mut uninit = arena.alloc_uninit_box::<u64>();
    uninit.write(19);
    // SAFETY: `write` initialized the complete `u64` immediately above.
    let initialized = unsafe { uninit.assume_init() };
    assert_eq!(*initialized, 19);

    let mut value = arena.alloc_box(2_u64);
    *value = 3;
    assert_eq!(*value, 3);
    let _: Pin<LocalBox<u64>> = LocalBox::into_pin(value);
}

#[test]
fn box_supports_unsize_and_coercion() {
    #[multitude::dst::pointee]
    trait Value: Display {}
    impl<T: Display> Value for T {}

    let arena = LocalArena::new();
    let erased: LocalBox<dyn Value> = LocalBox::unsize(arena.alloc_box(7_u32), multitude::coerce!(dyn Value));
    assert_eq!(erased.to_string(), "7");
}

#[test]
fn box_supports_dst_allocators_and_pin() {
    let arena = LocalArena::new();
    let layout = Layout::array::<u32>(3).unwrap();
    // SAFETY: the closure initializes every element in the matching three-element layout.
    let values: LocalBox<[u32]> = unsafe {
        arena.alloc_dst_box(layout, 3_usize, |pointer: *mut [u32]| {
            for index in 0..3 {
                pointer.cast::<u32>().add(index).write(u32::try_from(index).unwrap() + 4);
            }
        })
    };
    assert_eq!(&*values, &[4, 5, 6]);

    // SAFETY: the closure zero-initializes all three `u32` elements.
    let pinned: Pin<LocalBox<[u32]>> = unsafe {
        arena.alloc_dst_box_pin(layout, 3_usize, |pointer: *mut [u32]| {
            pointer.cast::<u32>().write_bytes(0, 3);
        })
    };
    assert_eq!(&*pinned, &[0, 0, 0]);
}

#[test]
fn box_supports_utf16_and_serialization() {
    let arena = LocalArena::new();
    let text = arena.alloc_utf16_str_box_from_str("local");
    assert_eq!(text.as_widestring_utf16_str(), widestring::utf16str!("local"));
    assert_eq!(serde_json::to_string(&text).unwrap(), "\"local\"");

    let value = arena.alloc_box(42_u64);
    assert_eq!(serde_json::to_string(&value).unwrap(), "42");
}
