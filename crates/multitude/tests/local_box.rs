// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(
    clippy::unwrap_used,
    reason = "fixture setup and checked owner operations must succeed so unexpected failures fail immediately"
)]
#![allow(clippy::multiple_unsafe_ops_per_block, reason = "test code groups related unsafe operations")]

//! Public tests for `LocalBox`.

use core::alloc::Layout;
use core::fmt::Display;
use core::marker::PhantomPinned;
use core::pin::Pin;

use multitude::{LocalArena, LocalBox};

#[test]
fn pinned_box_keeps_its_pointee_address_across_reset() {
    struct Pinned {
        value: u64,
        _pin: PhantomPinned,
    }

    let mut arena = LocalArena::new();
    let pinned = arena.alloc_box_pin(Pinned {
        value: 4,
        _pin: PhantomPinned,
    });
    assert_eq!(pinned.value, 4);
    let address = (&raw const *pinned).addr();
    arena.reset();
    assert_eq!((&raw const *pinned).addr(), address);
}

#[test]
fn box_supports_uninitialized_storage() {
    let arena = LocalArena::new();
    let mut uninit = arena.alloc_uninit_box::<u64>();
    uninit.write(19);
    // SAFETY: `write` initialized the complete `u64` immediately above.
    let value = unsafe { uninit.assume_init() };
    assert_eq!(*value, 19);
}

#[test]
fn box_supports_mutation_and_pin_conversion() {
    let arena = LocalArena::new();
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
fn box_supports_dst_allocation() {
    const ITEM_COUNT: usize = 3;
    let arena = LocalArena::new();
    let layout = Layout::array::<u32>(ITEM_COUNT).unwrap();
    // SAFETY: the layout, metadata, and initializer use the same item count,
    // and the closure initializes the complete payload.
    let values: LocalBox<[u32]> = unsafe {
        arena.alloc_dst_box(layout, ITEM_COUNT, |pointer: *mut [u32]| {
            for index in 0..ITEM_COUNT {
                pointer.cast::<u32>().add(index).write(u32::try_from(index).unwrap() + 4);
            }
        })
    };
    assert_eq!(&*values, &[4, 5, 6]);
}

#[test]
fn pinned_box_supports_dst_allocation() {
    const ITEM_COUNT: usize = 3;
    let arena = LocalArena::new();
    let layout = Layout::array::<u32>(ITEM_COUNT).unwrap();
    // SAFETY: the layout, metadata, and initializer use the same item count,
    // and the closure zero-initializes the complete payload.
    let pinned: Pin<LocalBox<[u32]>> = unsafe {
        arena.alloc_dst_box_pin(layout, ITEM_COUNT, |pointer: *mut [u32]| {
            pointer.cast::<u32>().write_bytes(0, ITEM_COUNT);
        })
    };
    assert_eq!(&*pinned, &[0, 0, 0]);
}

#[test]
fn box_supports_utf16_values() {
    let arena = LocalArena::new();
    let text = arena.alloc_utf16_str_box_from_str("local");
    assert_eq!(text.as_widestring_utf16_str(), widestring::utf16str!("local"));
}

#[test]
fn box_serializes_sized_and_utf16_values() {
    let arena = LocalArena::new();
    let text = arena.alloc_utf16_str_box_from_str("local");
    assert_eq!(serde_json::to_string(&text).unwrap(), "\"local\"");
    let value = arena.alloc_box(42_u64);
    assert_eq!(serde_json::to_string(&value).unwrap(), "42");
}
