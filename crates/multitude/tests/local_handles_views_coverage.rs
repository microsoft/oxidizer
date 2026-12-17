// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public behavior tests for local smart pointers, copy-on-write values, and
//! zero-initialization views.

#![allow(clippy::unwrap_used, reason = "test code")]
#![allow(clippy::redundant_clone, reason = "clone behavior is under test")]
#![allow(clippy::multiple_unsafe_ops_per_block, reason = "test code groups related unsafe operations")]

use std::borrow::{Borrow, BorrowMut};
use std::cmp::Ordering;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::pin::Pin;

use allocator_api2::alloc::{AllocError, Allocator};
use multitude::{LocalArena, LocalBox, LocalCow, LocalRc};

/// A test allocator that never supplies backing storage.
#[derive(Clone)]
struct FailingAllocator;

// SAFETY: every allocation request fails, so the allocator never returns
// storage that a caller could pass to `deallocate`.
unsafe impl Allocator for FailingAllocator {
    fn allocate(&self, _layout: std::alloc::Layout) -> Result<std::ptr::NonNull<[u8]>, AllocError> {
        Err(AllocError)
    }

    unsafe fn deallocate(&self, _ptr: std::ptr::NonNull<u8>, _layout: std::alloc::Layout) {
        unreachable!("a failed allocator never returns storage")
    }
}

/// A test allocator that allows a fixed number of backing allocations.
#[derive(Clone)]
struct LimitedAllocator {
    remaining: std::rc::Rc<std::cell::Cell<usize>>,
}

impl LimitedAllocator {
    /// Creates an allocator that succeeds for `allow_n_allocs` backing requests.
    fn new(allow_n_allocs: usize) -> Self {
        Self {
            remaining: std::rc::Rc::new(std::cell::Cell::new(allow_n_allocs)),
        }
    }
}

// SAFETY: successful requests and matching deallocations forward to Global.
unsafe impl Allocator for LimitedAllocator {
    fn allocate(&self, layout: std::alloc::Layout) -> Result<std::ptr::NonNull<[u8]>, AllocError> {
        let remaining = self.remaining.get();
        if remaining == 0 {
            return Err(AllocError);
        }
        self.remaining.set(remaining - 1);
        allocator_api2::alloc::Global.allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: std::ptr::NonNull<u8>, layout: std::alloc::Layout) {
        // SAFETY: `ptr` came from Global through this allocator.
        unsafe { allocator_api2::alloc::Global.deallocate(ptr, layout) };
    }
}

/// Computes a stable per-process hash for trait forwarding checks.
fn hash_value<T: Hash + ?Sized>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

#[test]
fn local_box_preserves_exclusive_access_and_pointer_identity() {
    let arena = LocalArena::new();
    let mut value = arena.alloc_box(11_i32);
    let address = LocalBox::as_ptr(&value);

    assert_eq!(*value, 11);
    assert_eq!(AsRef::<i32>::as_ref(&value), &11);
    assert_eq!(Borrow::<i32>::borrow(&value), &11);
    *value = 12;
    *AsMut::<i32>::as_mut(&mut value) = 13;
    *BorrowMut::<i32>::borrow_mut(&mut value) = 14;

    // SAFETY: `value` remains alive and exclusively borrowed for this write.
    unsafe { *LocalBox::as_mut_ptr(&mut value) = 15 };

    assert_eq!(LocalBox::as_ptr(&value), address);
    assert_eq!(*value, 15);
}

#[test]
fn allocator_grows_a_zero_sized_local_allocation() {
    use std::alloc::Layout;

    let arena = LocalArena::new();
    let allocator = &arena;
    let old_layout = Layout::from_size_align(0, 1).unwrap();
    let new_layout = Layout::from_size_align(16, 4).unwrap();
    let empty = Allocator::allocate(&allocator, old_layout).unwrap();

    // SAFETY: `empty` came from this allocator for `old_layout`, and
    // `new_layout` only increases the requested size.
    let grown = unsafe { Allocator::grow(&allocator, empty.cast(), old_layout, new_layout) }.unwrap();
    assert_eq!(grown.len(), 16);
    // SAFETY: `grown` still belongs to this allocator for `new_layout`.
    unsafe { Allocator::deallocate(&allocator, grown.cast(), new_layout) };
}

#[test]
fn allocator_reports_backing_failure_without_panicking() {
    use std::alloc::Layout;

    let arena = LocalArena::new_in(FailingAllocator);
    _ = <&LocalArena<_> as Allocator>::allocate(&&arena, Layout::new::<u8>()).unwrap_err();
    _ = arena.try_alloc_str_box("x".repeat(9000)).unwrap_err();
}

#[test]
fn growable_allocators_propagate_growth_failures_from_replacement_chunks() {
    let arena = LocalArena::new_in(LimitedAllocator::new(1));
    let mut invalid_then_valid = std::vec![b'a'; 5001];
    invalid_then_valid[0] = 0xff;
    _ = arena.try_alloc_string_from_utf8_lossy(invalid_then_valid).unwrap_err();

    let mut odd_little_endian = [0_u8; 401];
    for pair in odd_little_endian[..400].chunks_exact_mut(2) {
        pair[1] = 0xd8;
    }
    let arena = LocalArena::new_in(LimitedAllocator::new(1));
    _ = arena.try_alloc_string_from_utf16le_lossy(odd_little_endian).unwrap_err();

    let mut odd_big_endian = [0_u8; 401];
    for pair in odd_big_endian[..400].chunks_exact_mut(2) {
        pair[0] = 0xd8;
    }
    let arena = LocalArena::new_in(LimitedAllocator::new(1));
    _ = arena.try_alloc_string_from_utf16be_lossy(odd_big_endian).unwrap_err();
}

#[test]
fn vector_repetition_macro_preserves_the_requested_length() {
    let shared = multitude::Arena::new();
    let shared_values = multitude::vec::vec![in &shared; 7_u16; 4];
    assert_eq!(shared_values.as_slice(), &[7_u16; 4]);

    let local = LocalArena::new();
    let local_values = multitude::vec::vec![in &local; 11_u16; 3];
    assert_eq!(local_values.as_slice(), &[11_u16; 3]);
}

#[test]
fn strong_prefixed_refill_hint_covers_large_source_elements() {
    let arena = LocalArena::new();
    let source = [[0xA5_u8; 65]];

    let values = arena.try_alloc_slice_copy_rc(source).unwrap();

    assert_eq!(&*values, &source);
}

#[test]
fn allocator_resizes_preserve_alignment_bytes_and_zero_extension() {
    use std::alloc::Layout;

    let arena = LocalArena::new();
    let allocator = &arena;

    let old_layout = Layout::from_size_align(1, 1).unwrap();
    let blocker = allocator.allocate(old_layout).unwrap().cast::<u8>();
    let original = allocator.allocate(old_layout).unwrap().cast::<u8>();
    // SAFETY: the allocation owns this byte.
    unsafe { original.as_ptr().write(0x91) };
    let stricter = [2, 4, 8, 16, 32]
        .into_iter()
        .find(|alignment| !original.as_ptr().addr().is_multiple_of(*alignment))
        .unwrap();
    let new_layout = Layout::from_size_align(16, stricter).unwrap();
    // SAFETY: `original` owns `old_layout`, and `new_layout` is larger.
    let grown = unsafe { allocator.grow(original, old_layout, new_layout) }.unwrap();
    assert!(grown.cast::<u8>().as_ptr().addr().is_multiple_of(stricter));
    // SAFETY: grow preserves the initialized prefix.
    assert_eq!(unsafe { *grown.cast::<u8>().as_ptr() }, 0x91);

    // SAFETY: `grown` owns `new_layout`.
    unsafe { allocator.deallocate(grown.cast(), new_layout) };
    // SAFETY: `blocker` still owns its original one-byte layout.
    unsafe { allocator.deallocate(blocker, old_layout) };

    let original = allocator.allocate(old_layout).unwrap().cast::<u8>();
    // SAFETY: the allocation owns this byte.
    unsafe { original.as_ptr().write(0xA2) };
    let stricter = [2, 4, 8, 16, 32]
        .into_iter()
        .find(|alignment| !original.as_ptr().addr().is_multiple_of(*alignment))
        .unwrap();
    let new_layout = Layout::from_size_align(16, stricter).unwrap();
    // SAFETY: `original` owns `old_layout`, and `new_layout` is larger.
    let grown = unsafe { allocator.grow_zeroed(original, old_layout, new_layout) }.unwrap();
    // SAFETY: grow_zeroed initializes the complete returned slice.
    let bytes = unsafe { grown.as_ref() };
    assert_eq!(bytes[0], 0xA2);
    assert!(bytes[1..].iter().all(|byte| *byte == 0));

    let shrink_layout = Layout::from_size_align(1, 4096).unwrap();
    // SAFETY: `grown` owns `new_layout`, and the one-byte destination layout fits.
    let shrunk = unsafe { allocator.shrink(grown.cast(), new_layout, shrink_layout) }.unwrap();
    assert!(shrunk.cast::<u8>().as_ptr().addr().is_multiple_of(4096));
    // SAFETY: shrink preserves the retained byte.
    assert_eq!(unsafe { *shrunk.cast::<u8>().as_ptr() }, 0xA2);
    // SAFETY: `shrunk` owns `shrink_layout`.
    unsafe { allocator.deallocate(shrunk.cast(), shrink_layout) };
}

#[test]
fn allocator_shrink_realigns_a_retained_byte() {
    use std::alloc::Layout;

    let arena = LocalArena::new();
    let allocator = &arena;
    let barrier_layout = Layout::from_size_align(1, 1).unwrap();
    let barrier = allocator.allocate(barrier_layout).unwrap();
    let old_layout = Layout::from_size_align(2, 1).unwrap();
    let original = allocator.allocate(old_layout).unwrap().cast::<u8>();
    assert_eq!(original.as_ptr().addr() % 2, 1);
    // SAFETY: `original` owns two writable bytes.
    unsafe {
        original.as_ptr().write(0xD3);
        original.as_ptr().add(1).write(0xE4);
    }
    let new_layout = Layout::from_size_align(1, 2).unwrap();

    // SAFETY: `original` owns `old_layout`, and `new_layout` fits within it.
    let shrunk = unsafe { allocator.shrink(original, old_layout, new_layout) }.unwrap();

    assert_eq!(shrunk.cast::<u8>().as_ptr().addr() % 2, 0);
    // SAFETY: shrink preserves the retained byte and initializes the block.
    assert_eq!(unsafe { shrunk.cast::<u8>().as_ptr().read() }, 0xD3);
    // SAFETY: both remaining allocations came from this allocator with their
    // matching layouts.
    unsafe {
        allocator.deallocate(shrunk.cast(), new_layout);
        allocator.deallocate(barrier.cast(), barrier_layout);
    }
}

#[test]
fn allocator_shrink_realigns_a_one_byte_allocation() {
    use std::alloc::Layout;

    let arena = LocalArena::new();
    let allocator = &arena;
    let barrier_layout = Layout::from_size_align(1, 1).unwrap();
    let barrier = allocator.allocate(barrier_layout).unwrap();
    let old_layout = Layout::from_size_align(1, 1).unwrap();
    let original = allocator.allocate(old_layout).unwrap().cast::<u8>();
    assert_eq!(original.as_ptr().addr() % 2, 1);
    // SAFETY: `original` owns its byte.
    unsafe { original.as_ptr().write(0xA7) };
    let new_layout = Layout::from_size_align(1, 2).unwrap();

    // SAFETY: `original` owns `old_layout`, and `new_layout` has the same size.
    let shrunk = unsafe { allocator.shrink(original, old_layout, new_layout) }.unwrap();

    assert_eq!(shrunk.cast::<u8>().as_ptr().addr() % 2, 0);
    // SAFETY: the one-byte realigning shrink preserves the initialized byte.
    assert_eq!(unsafe { shrunk.cast::<u8>().as_ptr().read() }, 0xA7);
    // SAFETY: both remaining allocations came from this allocator with their
    // matching layouts.
    unsafe {
        allocator.deallocate(shrunk.cast(), new_layout);
        allocator.deallocate(barrier.cast(), barrier_layout);
    }
}

#[test]
fn allocator_blocked_growth_relocates_before_extending() {
    use std::alloc::Layout;

    let arena = LocalArena::new();
    let allocator = &arena;
    let old_layout = Layout::from_size_align(8, 1).unwrap();
    let new_layout = Layout::from_size_align(16, 1).unwrap();

    let original = allocator.allocate(old_layout).unwrap().cast::<u8>();
    let blocker = allocator.allocate(old_layout).unwrap().cast::<u8>();
    // SAFETY: both pointers own eight writable bytes.
    unsafe {
        original.as_ptr().write_bytes(0x31, old_layout.size());
        blocker.as_ptr().write_bytes(0x42, old_layout.size());
    }
    // SAFETY: `original` owns `old_layout`, and `new_layout` is larger.
    let grown = unsafe { allocator.grow(original, old_layout, new_layout) }.unwrap();
    assert_ne!(grown.cast::<u8>().as_ptr(), original.as_ptr());
    // SAFETY: `grown` owns sixteen writable bytes.
    let grown_bytes = unsafe { grown.as_ref() };
    assert_eq!(&grown_bytes[..8], &[0x31; 8]);
    // SAFETY: `grown` owns sixteen writable bytes, and the write uses its tail.
    unsafe { grown.cast::<u8>().as_ptr().add(8).write_bytes(0x53, 8) };
    // SAFETY: `blocker` owns all eight bytes and `grow` must not overwrite it.
    assert_eq!(unsafe { core::slice::from_raw_parts(blocker.as_ptr(), 8) }, &[0x42; 8]);

    let zeroed_original = allocator.allocate(old_layout).unwrap().cast::<u8>();
    let zeroed_blocker = allocator.allocate(old_layout).unwrap().cast::<u8>();
    // SAFETY: both pointers own eight writable bytes.
    unsafe {
        zeroed_original.as_ptr().write_bytes(0x64, old_layout.size());
        zeroed_blocker.as_ptr().write_bytes(0x75, old_layout.size());
    }
    // SAFETY: `zeroed_original` owns `old_layout`, and `new_layout` is larger.
    let grown_zeroed = unsafe { allocator.grow_zeroed(zeroed_original, old_layout, new_layout) }.unwrap();
    assert_ne!(grown_zeroed.cast::<u8>().as_ptr(), zeroed_original.as_ptr());
    // SAFETY: `grow_zeroed` initializes the complete returned block.
    let grown_zeroed_bytes = unsafe { grown_zeroed.as_ref() };
    assert_eq!(&grown_zeroed_bytes[..8], &[0x64; 8]);
    assert!(grown_zeroed_bytes[8..].iter().all(|byte| *byte == 0));
    // SAFETY: `zeroed_blocker` owns all eight bytes and `grow_zeroed` must
    // not overwrite it.
    assert_eq!(unsafe { core::slice::from_raw_parts(zeroed_blocker.as_ptr(), 8) }, &[0x75; 8]);

    // SAFETY: all allocations came from this allocator with matching layouts.
    unsafe {
        allocator.deallocate(grown.cast(), new_layout);
        allocator.deallocate(blocker, old_layout);
        allocator.deallocate(grown_zeroed.cast(), new_layout);
        allocator.deallocate(zeroed_blocker, old_layout);
    }
}

#[test]
fn zeroed_growth_replaces_blocks_that_need_stricter_alignment() {
    use std::alloc::Layout;

    let arena = LocalArena::new();
    let allocator = &arena;
    let byte_layout = Layout::from_size_align(1, 1).unwrap();
    let blocker = allocator.allocate(byte_layout).unwrap().cast::<u8>();
    let original = allocator.allocate(byte_layout).unwrap().cast::<u8>();
    // SAFETY: `original` owns the one-byte allocation.
    unsafe { original.as_ptr().write(0x6B) };
    let stricter = [2, 4, 8, 16, 32]
        .into_iter()
        .find(|alignment| !original.as_ptr().addr().is_multiple_of(*alignment))
        .unwrap();
    let grown_layout = Layout::from_size_align(16, stricter).unwrap();

    // SAFETY: `original` came from this allocator with `byte_layout`.
    let grown = unsafe { allocator.grow_zeroed(original, byte_layout, grown_layout) }.unwrap();

    assert!(grown.cast::<u8>().as_ptr().addr().is_multiple_of(stricter));
    // SAFETY: `grow_zeroed` preserves the initialized prefix and zeroes the tail.
    let bytes = unsafe { grown.as_ref() };
    assert_eq!(bytes[0], 0x6B);
    assert!(bytes[1..].iter().all(|byte| *byte == 0));
    // SAFETY: both allocations came from this allocator with their matching
    // layouts.
    unsafe {
        allocator.deallocate(grown.cast(), grown_layout);
        allocator.deallocate(blocker, byte_layout);
    }
}

#[test]
fn allocator_resize_reports_budget_failure_instead_of_panicking() {
    use std::alloc::Layout;

    let grow_arena = LocalArena::builder().with_capacity(512).byte_budget(512).build();
    let allocator = &grow_arena;
    let old_layout = Layout::new::<u8>();
    let blocker = allocator.allocate(Layout::new::<u8>()).unwrap();
    let original = allocator.allocate(old_layout).unwrap().cast::<u8>();
    let realigned = Layout::from_size_align(4096, 4096).unwrap();
    // SAFETY: `original` owns `old_layout`.
    _ = unsafe { allocator.grow(original, old_layout, realigned) }.unwrap_err();
    // SAFETY: results remain owned by their matching layouts.
    unsafe {
        allocator.deallocate(original, old_layout);
        allocator.deallocate(blocker.cast(), Layout::new::<u8>());
    }

    let zeroed_arena = LocalArena::builder().with_capacity(512).byte_budget(512).build();
    let allocator = &zeroed_arena;
    let blocker = allocator.allocate(Layout::new::<u8>()).unwrap();
    let original = allocator.allocate(old_layout).unwrap().cast::<u8>();
    // SAFETY: `original` owns `old_layout`.
    _ = unsafe { allocator.grow_zeroed(original, old_layout, realigned) }.unwrap_err();
    // SAFETY: results remain owned by their matching layouts.
    unsafe {
        allocator.deallocate(original, old_layout);
        allocator.deallocate(blocker.cast(), Layout::new::<u8>());
    }

    let shrink_arena = LocalArena::builder().with_capacity(512).byte_budget(512).build();
    let allocator = &shrink_arena;
    let old_layout = Layout::from_size_align(8, 1).unwrap();
    let blocker = allocator.allocate(Layout::new::<u8>()).unwrap();
    let original = allocator.allocate(old_layout).unwrap().cast::<u8>();
    let shrink_layout = Layout::from_size_align(1, 4096).unwrap();
    // SAFETY: `original` owns `old_layout`.
    _ = unsafe { allocator.shrink(original, old_layout, shrink_layout) }.unwrap_err();
    // SAFETY: failed resize leaves the original allocation live.
    unsafe {
        allocator.deallocate(original, old_layout);
        allocator.deallocate(blocker.cast(), Layout::new::<u8>());
    }
}

#[test]
fn local_box_forwards_formatting_comparison_and_hashing() {
    let arena = LocalArena::new();
    let first = arena.alloc_box(7_u32);
    let equal = arena.alloc_box(7_u32);
    let later = arena.alloc_box(8_u32);

    assert_eq!(format!("{first:?}"), "7");
    assert_eq!(format!("{first}"), "7");
    assert!(format!("{first:p}").starts_with("0x"));
    assert_eq!(first, equal);
    assert_ne!(first, later);
    assert_eq!(Ord::cmp(&first, &later), Ordering::Less);
    assert_eq!(PartialOrd::partial_cmp(&first, &later), Some(Ordering::Less));
    assert_eq!(hash_value(&first), hash_value(&7_u32));
}

#[test]
fn local_box_pins_and_converts_from_owned_form() {
    let arena = LocalArena::new();
    let value = arena.alloc_box(3_u32);
    let pinned = LocalBox::into_pin(value);
    assert_eq!(*pinned, 3);

    let converted: Pin<LocalBox<u32>> = arena.alloc_box(4_u32).into();
    assert_eq!(*converted, 4);
}

#[test]
fn local_box_forwards_iterator_operations() {
    let arena = LocalArena::new();
    let mut iterator = arena.alloc_box(0_u32..8);
    assert_eq!(ExactSizeIterator::len(&iterator), 8);
    assert_eq!(iterator.size_hint(), (8, Some(8)));
    assert_eq!(iterator.nth(2), Some(2));
    assert_eq!(iterator.next(), Some(3));
    assert_eq!(iterator.next_back(), Some(7));
    assert_eq!(iterator.nth_back(1), Some(5));
    assert_eq!(ExactSizeIterator::len(&iterator), 1);
    assert_eq!(iterator.next(), Some(4));
    assert_eq!(iterator.next(), None);
}

#[test]
fn local_box_supports_callable_deref_targets() {
    let arena = LocalArena::new();
    let callable = arena.alloc_box(|value: u32| value + 1);
    assert_eq!(callable(4), 5);

    let mut callable = arena.alloc_box({
        let mut total = 0;
        move |value: u32| {
            total += value;
            total
        }
    });
    assert_eq!(callable(2), 2);
    assert_eq!(callable(3), 5);
}

#[test]
fn local_box_preserves_pointee_address_when_initializing_pinned_values() {
    let arena = LocalArena::new();
    let value = arena.alloc_zeroed_box::<u32>();
    let address = value.as_ptr().addr();
    // SAFETY: every bit pattern of `u32` is valid, and `alloc_zeroed_box`
    // initialized the complete value.
    let value = unsafe { LocalBox::assume_init_pin(Pin::new(value)) };
    assert_eq!(*value, 0);
    assert_eq!(core::ptr::from_ref(&*value).addr(), address);

    let values = arena.alloc_zeroed_slice_box::<u16>(3);
    let address = values.as_ptr().cast::<u16>().addr();
    // SAFETY: every bit pattern of `u16` is valid, and the arena initialized
    // every element.
    let values = unsafe { values.assume_init() };
    assert_eq!(&*values, &[0, 0, 0]);
    assert_eq!(values.as_ptr().cast::<u16>().addr(), address);

    let values = arena.alloc_zeroed_slice_box::<u16>(2);
    let address = values.as_ptr().cast::<u16>().addr();
    // SAFETY: every bit pattern of `u16` is valid, and the arena initialized
    // every element.
    let values = unsafe { LocalBox::assume_init_pin_slice(Pin::new(values)) };
    assert_eq!(&*values, &[0, 0]);
    assert_eq!(values.as_ptr().addr(), address);
}

#[test]
fn local_box_freezes_a_local_vector() {
    let arena = LocalArena::new();
    let mut values = arena.alloc_vec();
    values.extend([2_u16, 4, 6]);
    let values: LocalBox<[u16]> = values.into();
    assert_eq!(&*values, &[2, 4, 6]);
}

#[cfg(feature = "serde")]
#[test]
fn local_box_serializes_the_pointee() {
    let arena = LocalArena::new();
    let value = arena.alloc_box(17_u32);
    assert_eq!(serde_json::to_string(&value).unwrap(), "17");
}

#[test]
fn local_rc_exposes_shared_ownership_identity_and_counts() {
    let arena = LocalArena::new();
    let mut value = arena.alloc_rc(23_u32);
    assert_eq!(LocalRc::strong_count(&value), 1);
    *LocalRc::get_mut(&mut value).unwrap() = 24;

    let clone = value.clone();
    assert!(LocalRc::ptr_eq(&value, &clone));
    assert!(LocalRc::get_mut(&mut value).is_none());
    assert_eq!(LocalRc::strong_count(&value), 2);
    assert_eq!(LocalRc::strong_count(&clone), 2);

    drop(clone);
    assert_eq!(LocalRc::strong_count(&value), 1);
    *LocalRc::get_mut(&mut value).unwrap() = 25;
    assert_eq!(*value, 25);
}

#[test]
fn local_rc_forwards_read_only_value_traits() {
    let arena = LocalArena::new();
    let first = arena.alloc_rc(31_u32);
    let equal = arena.alloc_rc(31_u32);
    let later = arena.alloc_rc(32_u32);

    assert_eq!(*first, 31);
    assert_eq!(AsRef::<u32>::as_ref(&first), &31);
    assert_eq!(Borrow::<u32>::borrow(&first), &31);
    assert_eq!(format!("{first:?}"), "31");
    assert_eq!(format!("{first}"), "31");
    assert!(format!("{first:p}").starts_with("0x"));
    assert_eq!(first, equal);
    assert_ne!(first, later);
    assert_eq!(Ord::cmp(&first, &later), Ordering::Less);
    assert_eq!(PartialOrd::partial_cmp(&first, &later), Some(Ordering::Less));
    assert_eq!(hash_value(&first), hash_value(&31_u32));
}

#[test]
fn local_rc_initializes_slices_and_freezes_local_vectors() {
    let arena = LocalArena::new();
    let values = arena.alloc_zeroed_slice_rc::<u32>(3);
    // SAFETY: every bit pattern of `u32` is valid, and the arena initialized
    // every element.
    let values = unsafe { values.assume_init() };
    assert_eq!(&*values, &[0, 0, 0]);

    let mut values = arena.alloc_vec();
    values.extend([5_u8, 8, 13]);
    let values: LocalRc<[u8]> = values.into();
    assert_eq!(&*values, &[5, 8, 13]);
}

#[cfg(feature = "dst")]
#[test]
fn local_rc_unsizes_pinned_trait_objects_without_moving_the_value() {
    #[multitude::dst::pointee]
    trait DisplayValue: std::fmt::Display {}
    impl<T: std::fmt::Display> DisplayValue for T {}

    let arena = LocalArena::new();
    let value = arena.alloc_rc_pin(41_u32);
    let address = core::ptr::from_ref(&*value).addr();
    let value = LocalRc::unsize_pin(value, multitude::coerce!(dyn DisplayValue));
    assert_eq!(format!("{}", &*value), "41");
    assert_eq!(core::ptr::from_ref(&*value).addr(), address);
}

#[cfg(feature = "serde")]
#[test]
fn local_rc_serializes_the_pointee() {
    let arena = LocalArena::new();
    let value = arena.alloc_rc(19_u32);
    assert_eq!(serde_json::to_string(&value).unwrap(), "19");
}

#[test]
fn sized_local_cow_preserves_borrowed_and_owned_variants() {
    let arena = LocalArena::new();
    let source = 40_u64;
    let mut borrowed: LocalCow<'_, u64> = LocalCow::Borrowed(&source);
    assert!(borrowed.is_borrowed());
    assert!(!borrowed.is_owned());
    assert!(borrowed.clone_in(&arena).is_borrowed());
    assert!(borrowed.try_clone_in(&arena).unwrap().is_borrowed());
    *borrowed.to_mut(&arena) += 1;
    assert_eq!(*borrowed, 41);
    assert!(borrowed.is_owned());
    *borrowed.try_to_mut(&arena).unwrap() += 1;
    assert_eq!(*borrowed, 42);
    assert_eq!(*borrowed.clone_in(&arena), 42);
    assert_eq!(*borrowed.try_clone_in(&arena).unwrap(), 42);
    assert_eq!(*borrowed.try_into_owned(&arena).unwrap(), 42);

    let borrowed: LocalCow<'_, u64> = LocalCow::Borrowed(&43);
    assert_eq!(*borrowed.into_owned(&arena), 43);
}

#[test]
fn string_local_cow_preserves_borrowed_and_owned_variants() {
    let arena = LocalArena::new();
    let mut borrowed: LocalCow<'_, str> = LocalCow::Borrowed("local");
    assert!(borrowed.clone_in(&arena).is_borrowed());
    assert!(borrowed.try_clone_in(&arena).unwrap().is_borrowed());
    borrowed.to_mut(&arena).make_ascii_uppercase();
    assert_eq!(&*borrowed, "LOCAL");
    borrowed.try_to_mut(&arena).unwrap().make_ascii_lowercase();
    assert_eq!(&*borrowed, "local");
    assert_eq!(&*borrowed.clone_in(&arena), "local");
    assert_eq!(&*borrowed.try_clone_in(&arena).unwrap(), "local");
    assert_eq!(&*borrowed.try_into_owned(&arena).unwrap(), "local");

    let borrowed: LocalCow<'_, str> = LocalCow::Borrowed("text");
    assert_eq!(&*borrowed.into_owned(&arena), "text");
}

#[test]
fn slice_local_cow_preserves_borrowed_and_owned_variants() {
    let arena = LocalArena::new();
    let source = [1_u16, 2, 3];
    let mut borrowed: LocalCow<'_, [u16]> = LocalCow::Borrowed(&source);
    assert!(borrowed.clone_in(&arena).is_borrowed());
    assert!(borrowed.try_clone_in(&arena).unwrap().is_borrowed());
    borrowed.to_mut(&arena)[1] = 4;
    borrowed.try_to_mut(&arena).unwrap()[2] = 5;
    assert_eq!(&*borrowed, &[1, 4, 5]);
    assert_eq!(&*borrowed.clone_in(&arena), &[1, 4, 5]);
    assert_eq!(&*borrowed.try_clone_in(&arena).unwrap(), &[1, 4, 5]);
    assert_eq!(&*borrowed.try_into_owned(&arena).unwrap(), &[1, 4, 5]);

    let borrowed: LocalCow<'_, [u16]> = LocalCow::Borrowed(&[6, 7]);
    assert_eq!(&*borrowed.into_owned(&arena), &[6, 7]);
}

#[test]
fn fallible_mutation_promotes_borrowed_local_cow_values() {
    let arena = LocalArena::new();

    let source = 1_u32;
    let mut value: LocalCow<'_, u32> = LocalCow::Borrowed(&source);
    *value.try_to_mut(&arena).unwrap() = 2;
    assert_eq!(*value, 2);

    let mut text: LocalCow<'_, str> = LocalCow::Borrowed("borrowed");
    text.try_to_mut(&arena).unwrap().make_ascii_uppercase();
    assert_eq!(&*text, "BORROWED");

    let source = [3_u8, 4];
    let mut values: LocalCow<'_, [u8]> = LocalCow::Borrowed(&source);
    values.try_to_mut(&arena).unwrap()[1] = 5;
    assert_eq!(&*values, &[3, 5]);
}

#[test]
fn local_cow_owned_values_keep_storage_when_converted() {
    let arena = LocalArena::new();
    let value: LocalCow<'_, u32> = arena.alloc_box(5_u32).into();
    let value = value.into_owned(&arena);
    assert_eq!(*value, 5);

    let text: LocalCow<'_, str> = arena.alloc_str_box("text").into();
    assert_eq!(&*text.into_owned(&arena), "text");

    let values: LocalCow<'_, [u8]> = arena.alloc_slice_copy_box([1, 2]).into();
    assert_eq!(&*values.into_owned(&arena), &[1, 2]);
}

#[test]
fn local_cow_fallible_borrowed_paths_report_allocation_failure() {
    let arena = LocalArena::new_in(FailingAllocator);

    let value: LocalCow<'_, u32, FailingAllocator> = LocalCow::Borrowed(&1);
    _ = value.try_into_owned(&arena).unwrap_err();
    let mut value: LocalCow<'_, u32, FailingAllocator> = LocalCow::Borrowed(&1);
    _ = value.try_to_mut(&arena).unwrap_err();

    let text: LocalCow<'_, str, FailingAllocator> = LocalCow::Borrowed("text");
    _ = text.try_into_owned(&arena).unwrap_err();
    let mut text: LocalCow<'_, str, FailingAllocator> = LocalCow::Borrowed("text");
    _ = text.try_to_mut(&arena).unwrap_err();

    let values: LocalCow<'_, [u8], FailingAllocator> = LocalCow::Borrowed(&[1, 2]);
    _ = values.try_into_owned(&arena).unwrap_err();
    let mut values: LocalCow<'_, [u8], FailingAllocator> = LocalCow::Borrowed(&[1, 2]);
    _ = values.try_to_mut(&arena).unwrap_err();
}

#[test]
fn local_cow_borrowed_and_owned_values_forward_common_traits() {
    let arena = LocalArena::new();
    let borrowed: LocalCow<'_, str> = LocalCow::Borrowed("alpha");
    let owned: LocalCow<'_, str> = LocalCow::from(arena.alloc_str_box("beta"));

    assert_eq!(&*borrowed, "alpha");
    assert_eq!(AsRef::<str>::as_ref(&borrowed), "alpha");
    assert_eq!(Borrow::<str>::borrow(&borrowed), "alpha");
    assert_eq!(format!("{borrowed:?}"), "\"alpha\"");
    assert_eq!(format!("{owned}"), "beta");
    assert!(borrowed < owned);
    assert_eq!(Ord::cmp(&borrowed, &owned), Ordering::Less);
    assert_eq!(PartialOrd::partial_cmp(&borrowed, &owned), Some(Ordering::Less));
    assert_eq!(hash_value(&borrowed), hash_value("alpha"));
    assert_eq!(borrowed, LocalCow::Borrowed("alpha"));
    assert_ne!(borrowed, owned);
    assert!(owned > borrowed);
    assert_eq!(Ord::cmp(&owned, &borrowed), Ordering::Greater);
}

#[test]
fn local_cow_converts_from_borrowed_references_and_boxes() {
    let arena = LocalArena::new();
    let from_reference: LocalCow<'_, u8> = (&7).into();
    assert!(from_reference.is_borrowed());

    let from_box: LocalCow<'_, u8> = arena.alloc_box(8).into();
    assert!(from_box.is_owned());
    assert_eq!(*from_box, 8);
}

#[test]
fn local_collection_constructors_preserve_requested_capacity() {
    let arena = LocalArena::new();
    assert!(arena.try_alloc_string_with_capacity(37).unwrap().capacity() >= 37);
    assert!(arena.try_alloc_vec_with_capacity::<u8>(41).unwrap().capacity() >= 41);
}

#[cfg(feature = "hashbrown")]
#[test]
fn local_hash_collections_preserve_requested_capacity() {
    let arena = LocalArena::new();
    assert!(arena.alloc_hash_map_with_capacity::<u32, u32>(32).capacity() >= 32);
    assert!(arena.alloc_set_with_capacity::<u32>(48).capacity() >= 48);
}

#[test]
fn local_uninitialized_slice_wrappers_preserve_requested_lengths() {
    let arena = LocalArena::new();
    assert_eq!(arena.try_alloc_uninit_slice::<u32>(3).unwrap().len(), 3);
    assert_eq!(arena.alloc_zeroed_slice::<u32>(4).len(), 4);
    assert_eq!(arena.try_alloc_zeroed_slice::<u32>(4).unwrap().len(), 4);
    assert_eq!(arena.try_alloc_uninit_slice_rc::<u32>(5).unwrap().len(), 5);
    assert_eq!(arena.try_alloc_zeroed_slice_rc::<u32>(6).unwrap().len(), 6);
    assert_eq!(arena.try_alloc_uninit_slice_box::<u32>(7).unwrap().len(), 7);
    assert_eq!(arena.try_alloc_zeroed_slice_box::<u32>(8).unwrap().len(), 8);
}

#[test]
fn local_smart_slices_preserve_source_lengths_and_values() {
    let arena = LocalArena::new();
    assert_eq!(&*arena.try_alloc_slice_copy_box([11_u16, 22, 33]).unwrap(), &[11, 22, 33]);
    assert_eq!(&*arena.try_alloc_slice_copy_rc([44_u16, 55, 66, 77]).unwrap(), &[44, 55, 66, 77]);
}

#[test]
fn local_lossy_string_decoders_report_growth_failure() {
    let arena = LocalArena::new_in(LimitedAllocator::new(1));
    _ = arena.try_alloc_string_from_utf8_lossy([0xff; 5000]).unwrap_err();

    let arena = LocalArena::new_in(LimitedAllocator::new(1));
    _ = arena.try_alloc_string_from_utf16_lossy([0xd800_u16; 400]).unwrap_err();

    let arena = LocalArena::new_in(LimitedAllocator::new(1));
    _ = arena
        .try_alloc_string_from_utf16le_lossy(
            [0xd800_u16; 400]
                .into_iter()
                .flat_map(u16::to_le_bytes)
                .collect::<std::vec::Vec<_>>(),
        )
        .unwrap_err();
    let arena = LocalArena::new_in(LimitedAllocator::new(1));
    _ = arena
        .try_alloc_string_from_utf16be_lossy(
            [0xd800_u16; 400]
                .into_iter()
                .flat_map(u16::to_be_bytes)
                .collect::<std::vec::Vec<_>>(),
        )
        .unwrap_err();
}

#[test]
fn local_lossy_string_decoders_keep_empty_values_allocation_free() {
    let arena = LocalArena::new_in(FailingAllocator);
    assert_eq!(&*arena.try_alloc_string_from_utf16le_lossy([]).unwrap(), "");
    assert_eq!(&*arena.try_alloc_string_from_utf16be_lossy([]).unwrap(), "");
}

#[cfg(feature = "utf16")]
#[test]
fn local_utf16_smart_allocations_transcode_and_preserve_capacity() {
    let arena = LocalArena::new();
    let text = "A😀B";
    assert_eq!(
        arena.try_alloc_utf16_str_box_from_str(text).unwrap().as_slice(),
        text.encode_utf16().collect::<std::vec::Vec<_>>()
    );
    assert_eq!(
        arena.try_alloc_utf16_str_rc_from_str(text).unwrap().as_slice(),
        text.encode_utf16().collect::<std::vec::Vec<_>>()
    );
    assert!(arena.try_alloc_utf16_string_with_capacity(43).unwrap().capacity() >= 43);
    assert_eq!(&*arena.try_alloc_string_from_utf16le_lossy([b'A', 0]).unwrap(), "A");
    assert_eq!(&*arena.try_alloc_string_from_utf16be_lossy([0, b'A']).unwrap(), "A");
}

#[cfg(feature = "dst")]
#[test]
fn local_dst_allocations_preserve_high_alignment_and_metadata() {
    use std::alloc::Layout;

    #[repr(align(8192))]
    struct AlignedZst;

    let arena = LocalArena::new();
    let _box_cursor_shift = arena.alloc_box(0_u8);
    // SAFETY: the ZST initializer requires no writes, and the layout and unit
    // metadata exactly describe `AlignedZst`.
    let boxed = unsafe {
        arena
            .try_alloc_dst_box::<AlignedZst>(Layout::new::<AlignedZst>(), (), |_| {})
            .unwrap()
    };
    assert!(
        core::ptr::from_ref(&*boxed)
            .addr()
            .is_multiple_of(core::mem::align_of::<AlignedZst>())
    );
    let _rc_cursor_shift = arena.alloc_box(0_u8);
    // SAFETY: the ZST initializer requires no writes, and the layout and unit
    // metadata exactly describe `AlignedZst`.
    let shared = unsafe {
        arena
            .try_alloc_dst_rc::<AlignedZst>(Layout::new::<AlignedZst>(), (), |_| {})
            .unwrap()
    };
    assert!(
        core::ptr::from_ref(&*shared)
            .addr()
            .is_multiple_of(core::mem::align_of::<AlignedZst>())
    );

    let source = [10_u16, 20, 30];
    let layout = Layout::array::<u16>(source.len()).unwrap();
    // SAFETY: `layout`, length metadata, and the copy initialize the complete
    // `[u16]` payload.
    let values = unsafe {
        arena.try_alloc_dst_box::<[u16]>(layout, source.len(), |dst| {
            core::ptr::copy_nonoverlapping(source.as_ptr(), dst.cast::<u16>(), source.len());
        })
    }
    .unwrap();
    assert_eq!(&*values, &source);

    {
        #[derive(Debug)]
        #[repr(align(32768))]
        struct RejectedZst([u8; 0]);

        // SAFETY: the allocation is rejected before the initializer runs.
        let rejected = unsafe { arena.try_alloc_dst_box::<RejectedZst>(Layout::new::<RejectedZst>(), (), |_| panic!("initializer ran")) };
        _ = rejected.unwrap_err();
    }
}

#[cfg(feature = "serde")]
#[test]
fn local_cow_serializes_borrowed_and_owned_values() {
    let arena = LocalArena::new();
    let borrowed: LocalCow<'_, str> = LocalCow::Borrowed("borrowed");
    let owned: LocalCow<'_, str> = LocalCow::Owned(arena.alloc_str_box("owned"));
    assert_eq!(serde_json::to_string(&borrowed).unwrap(), "\"borrowed\"");
    assert_eq!(serde_json::to_string(&owned).unwrap(), "\"owned\"");
}

#[cfg(feature = "bytemuck")]
mod local_bytemuck_views {
    use bytemuck::Zeroable;

    use super::{FailingAllocator, LocalArena};

    /// A zeroable type that exceeds the regular allocation alignment cap.
    #[derive(Debug, Zeroable)]
    #[repr(C, align(65536))]
    struct OverAligned([u8; 0]);

    /// A zeroable type that exceeds the smart-pointer alignment cap.
    #[derive(Debug, Zeroable)]
    #[repr(C, align(32768))]
    struct SmartOverAligned([u8; 0]);

    #[test]
    fn every_constructor_returns_zeroed_storage_and_debugs_the_view() {
        let arena = LocalArena::new();
        let view = arena.bytemuck();
        assert!(format!("{view:?}").contains("LocalBytemuckView"));

        assert_eq!(*view.alloc::<u32>(), 0);
        assert_eq!(*view.try_alloc::<u32>().unwrap(), 0);
        assert_eq!(&*view.alloc_slice::<u16>(3), &[0, 0, 0]);
        assert_eq!(&*view.try_alloc_slice::<u16>(3).unwrap(), &[0, 0, 0]);
        assert_eq!(*view.alloc_box::<u32>(), 0);
        assert_eq!(*view.try_alloc_box::<u32>().unwrap(), 0);
        assert_eq!(*view.alloc_rc::<u32>(), 0);
        assert_eq!(*view.try_alloc_rc::<u32>().unwrap(), 0);
        assert_eq!(&*view.alloc_slice_rc::<u16>(3), &[0, 0, 0]);
        assert_eq!(&*view.try_alloc_slice_rc::<u16>(3).unwrap(), &[0, 0, 0]);
        assert_eq!(&*view.alloc_slice_box::<u16>(3), &[0, 0, 0]);
        assert_eq!(&*view.try_alloc_slice_box::<u16>(3).unwrap(), &[0, 0, 0]);
    }

    #[test]
    fn fallible_constructors_report_allocator_alignment_and_size_failures() {
        let arena = LocalArena::new_in(FailingAllocator);
        let view = arena.bytemuck();
        _ = view.try_alloc::<u32>().unwrap_err();
        _ = view.try_alloc_slice::<u32>(1).unwrap_err();
        _ = view.try_alloc_box::<u32>().unwrap_err();
        _ = view.try_alloc_rc::<u32>().unwrap_err();
        _ = view.try_alloc_slice_rc::<u32>(1).unwrap_err();
        _ = view.try_alloc_slice_box::<u32>(1).unwrap_err();

        let arena = LocalArena::new();
        let view = arena.bytemuck();
        _ = view.try_alloc::<OverAligned>().unwrap_err();
        _ = view.try_alloc_slice::<OverAligned>(1).unwrap_err();
        _ = view.try_alloc_box::<SmartOverAligned>().unwrap_err();
        _ = view.try_alloc_rc::<SmartOverAligned>().unwrap_err();
        _ = view.try_alloc_slice_rc::<SmartOverAligned>(1).unwrap_err();
        _ = view.try_alloc_slice_box::<SmartOverAligned>(1).unwrap_err();
        _ = view.try_alloc_slice::<u16>(usize::MAX).unwrap_err();
        _ = view.try_alloc_slice_rc::<u16>(usize::MAX).unwrap_err();
        _ = view.try_alloc_slice_box::<u16>(usize::MAX).unwrap_err();
    }
}

#[cfg(feature = "zerocopy")]
mod local_zerocopy_views {
    use zerocopy::FromZeros;

    use super::{FailingAllocator, LocalArena};

    /// A zeroed type that exceeds the regular allocation alignment
    /// cap.
    #[derive(Debug, FromZeros)]
    #[repr(C, align(65536))]
    struct OverAligned([u8; 0]);

    /// A zeroed type that exceeds the smart-pointer alignment cap.
    #[derive(Debug, FromZeros)]
    #[repr(C, align(32768))]
    struct SmartOverAligned([u8; 0]);

    #[test]
    fn every_constructor_returns_zeroed_storage_and_debugs_the_view() {
        let arena = LocalArena::new();
        let view = arena.zerocopy();
        assert!(format!("{view:?}").contains("LocalZerocopyView"));

        assert_eq!(*view.alloc::<u32>(), 0);
        assert_eq!(*view.try_alloc::<u32>().unwrap(), 0);
        assert_eq!(&*view.alloc_slice::<u16>(3), &[0, 0, 0]);
        assert_eq!(&*view.try_alloc_slice::<u16>(3).unwrap(), &[0, 0, 0]);
        assert_eq!(*view.alloc_box::<u32>(), 0);
        assert_eq!(*view.try_alloc_box::<u32>().unwrap(), 0);
        assert_eq!(*view.alloc_rc::<u32>(), 0);
        assert_eq!(*view.try_alloc_rc::<u32>().unwrap(), 0);
        assert_eq!(&*view.alloc_slice_rc::<u16>(3), &[0, 0, 0]);
        assert_eq!(&*view.try_alloc_slice_rc::<u16>(3).unwrap(), &[0, 0, 0]);
        assert_eq!(&*view.alloc_slice_box::<u16>(3), &[0, 0, 0]);
        assert_eq!(&*view.try_alloc_slice_box::<u16>(3).unwrap(), &[0, 0, 0]);
    }

    #[test]
    fn fallible_constructors_report_allocator_alignment_and_size_failures() {
        let arena = LocalArena::new_in(FailingAllocator);
        let view = arena.zerocopy();
        _ = view.try_alloc::<u32>().unwrap_err();
        _ = view.try_alloc_slice::<u32>(1).unwrap_err();
        _ = view.try_alloc_box::<u32>().unwrap_err();
        _ = view.try_alloc_rc::<u32>().unwrap_err();
        _ = view.try_alloc_slice_rc::<u32>(1).unwrap_err();
        _ = view.try_alloc_slice_box::<u32>(1).unwrap_err();

        let arena = LocalArena::new();
        let view = arena.zerocopy();
        _ = view.try_alloc::<OverAligned>().unwrap_err();
        _ = view.try_alloc_slice::<OverAligned>(1).unwrap_err();
        _ = view.try_alloc_box::<SmartOverAligned>().unwrap_err();
        _ = view.try_alloc_rc::<SmartOverAligned>().unwrap_err();
        _ = view.try_alloc_slice_rc::<SmartOverAligned>(1).unwrap_err();
        _ = view.try_alloc_slice_box::<SmartOverAligned>(1).unwrap_err();
        _ = view.try_alloc_slice::<u16>(usize::MAX).unwrap_err();
        _ = view.try_alloc_slice_rc::<u16>(usize::MAX).unwrap_err();
        _ = view.try_alloc_slice_box::<u16>(usize::MAX).unwrap_err();
    }
}
