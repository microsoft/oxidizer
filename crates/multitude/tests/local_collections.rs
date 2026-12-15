// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(clippy::unwrap_used, reason = "test code")]
#![allow(clippy::std_instead_of_core, reason = "tests use host collection comparisons")]

//! Public tests for the local collection family.

use core::ops::Deref;

use multitude::strings::Utf16Str;
use multitude::vec::{LocalCollectIn as _, LocalVec};
use multitude::{LocalArena, LocalBox, LocalCow, LocalFromIn as _, LocalIntoIn as _, LocalRc};
use widestring::{Utf16Str as WideUtf16Str, utf16str};

/// Wraps an arena while exposing conflicting inherent allocation methods.
struct ConflictingArenaWrapper<T> {
    arena: T,
}

impl<T> Deref for ConflictingArenaWrapper<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.arena
    }
}

#[expect(
    dead_code,
    clippy::panic,
    clippy::unused_self,
    reason = "these conflicting methods are intentional negative controls for macro method resolution"
)]
impl<T> ConflictingArenaWrapper<T> {
    /// Detects accidental use of an inherent allocation method on the wrapper.
    fn alloc_vec<U>(&self) -> std::vec::Vec<U> {
        panic!("macro expansion called the wrapper's inherent alloc_vec")
    }

    /// Detects accidental capacity allocation through the wrapper itself.
    fn alloc_vec_with_capacity<U>(&self, _capacity: usize) -> std::vec::Vec<U> {
        panic!("macro expansion called the wrapper's inherent alloc_vec_with_capacity")
    }

    /// Detects accidental repeated-vector allocation through the wrapper.
    fn alloc_vec_from_elem<U: Clone>(&self, _element: U, _count: usize) -> std::vec::Vec<U> {
        panic!("macro expansion called the wrapper's inherent alloc_vec_from_elem")
    }

    /// Detects accidental UTF-8 string allocation through the wrapper.
    fn alloc_string(&self) -> String {
        panic!("macro expansion called the wrapper's inherent alloc_string")
    }

    /// Detects accidental UTF-16 string allocation through the wrapper.
    fn alloc_utf16_string(&self) -> String {
        panic!("macro expansion called the wrapper's inherent alloc_utf16_string")
    }
}

#[test]
fn local_vec_grows_drains_splices_and_consumes_into_iter() {
    let arena = LocalArena::builder().with_capacity(512).build();
    let mut values = arena.alloc_vec::<u64>();
    values.extend(0..4);
    let capacity = values.capacity();
    values.extend(4..(capacity * 2 + 2) as u64);
    assert!(values.capacity() > capacity);
    assert_eq!(values.as_slice(), (0..(capacity * 2 + 2) as u64).collect::<std::vec::Vec<_>>());

    let drained: std::vec::Vec<_> = values.drain(2..5).collect();
    assert_eq!(drained, [2, 3, 4]);
    let removed: std::vec::Vec<_> = values.splice(4..6, [90, 91, 92]).collect();
    assert_eq!(removed, [7, 8]);
    assert_eq!(&values.as_slice()[4..7], &[90, 91, 92]);

    let owned: std::vec::Vec<_> = values.into_iter().collect();
    assert_eq!(owned.first(), Some(&0));
}

#[test]
fn local_vec_freezes_after_growth_and_after_chunk_retirement() {
    let arena = LocalArena::builder().with_capacity(512).max_normal_alloc(4096).build();
    let mut current = arena.alloc_vec::<u32>();
    current.extend(0..24);
    let current_pointer = current.as_ptr();
    let boxed = current.into_boxed_slice();
    assert_eq!(boxed.as_ptr().cast::<u32>(), current_pointer);
    assert_eq!(&*boxed, &(0..24).collect::<std::vec::Vec<_>>());

    let mut retired = arena.alloc_vec::<u32>();
    retired.extend([5, 8, 13]);
    // This filler exceeds the current chunk's usable remainder while staying
    // below the configured normal-allocation cutover, forcing normal retirement.
    drop(arena.alloc_box([0_u8; 480]));
    let retired_pointer = retired.as_ptr();
    let shared = retired.into_rc_slice();
    assert_eq!(shared.as_ptr().cast::<u32>(), retired_pointer);
    assert_eq!(&*shared, &[5, 8, 13]);
    let clone = shared.clone();
    assert_eq!(multitude::LocalRc::strong_count(&shared), 2);
    drop(clone);
}

#[test]
fn local_utf8_string_drains_and_formats() {
    let arena = LocalArena::new();
    let mut text = arena.alloc_string();
    text.push_str("héllo");
    let removed: String = text.drain(1..3).collect();
    assert_eq!(removed, "é");
    assert_eq!(text.as_str(), "hllo");

    let formatted = multitude::strings::format!(in &arena, "value={}", 7);
    assert_eq!(formatted.as_str(), "value=7");
    assert_eq!(format!("{formatted}"), "value=7");
    let frozen = formatted.into_rc_str();
    assert_eq!(&*frozen, "value=7");
}

#[test]
fn local_utf16_string_drains_and_formats() {
    let arena = LocalArena::new();
    let mut wide = arena.alloc_utf16_string();
    wide.push_str(widestring::utf16str!("A𝄞B"));
    let removed: widestring::Utf16String = wide.drain(1..3).collect();
    assert_eq!(removed, widestring::utf16str!("𝄞"));
    assert_eq!(wide.as_utf16_str(), widestring::utf16str!("AB"));
    let formatted = multitude::strings::format_utf16!(in &arena, "n={}", 3);
    assert_eq!(formatted.as_utf16_str(), widestring::utf16str!("n=3"));
}

#[test]
fn local_utf16_smart_pointers_match_widestring_and_retag_without_copying() {
    use core::borrow::{Borrow, BorrowMut};

    let arena = LocalArena::new();
    let expected: &WideUtf16Str = utf16str!("hello");

    let mut boxed = arena.alloc_utf16_str_box(expected);
    assert!(<LocalBox<Utf16Str> as PartialEq<WideUtf16Str>>::eq(&boxed, expected));
    assert!(<LocalBox<Utf16Str> as PartialEq<&WideUtf16Str>>::eq(&boxed, &expected));
    let borrowed: &WideUtf16Str = boxed.as_ref();
    assert_eq!(borrowed, expected);
    let borrowed: &WideUtf16Str = Borrow::borrow(&boxed);
    assert_eq!(borrowed, expected);
    let exclusive: &mut WideUtf16Str = BorrowMut::borrow_mut(&mut boxed);
    assert_eq!(exclusive, expected);
    let boxed_ptr = boxed.as_slice().as_ptr();
    let boxed: LocalBox<[u16]> = boxed.into();
    assert_eq!(boxed.as_ptr().cast::<u16>(), boxed_ptr);
    assert_eq!(&*boxed, expected.as_slice());

    let shared = arena.alloc_utf16_str_rc(expected);
    assert!(<LocalRc<Utf16Str> as PartialEq<WideUtf16Str>>::eq(&shared, expected));
    let borrowed: &WideUtf16Str = shared.as_ref();
    assert_eq!(borrowed, expected);
    let shared_ptr = shared.as_slice().as_ptr();
    let shared: LocalRc<[u16]> = shared.into();
    assert_eq!(shared.as_ptr().cast::<u16>(), shared_ptr);
    assert_eq!(&*shared, expected.as_slice());
}

#[test]
fn local_cow_and_conversion_traits_use_the_supplied_arena() {
    let arena = LocalArena::new();
    let mut cow: LocalCow<'_, str> = LocalCow::Borrowed("borrowed");
    assert_eq!(format!("{cow}"), "borrowed");
    cow.to_mut(&arena).make_ascii_uppercase();
    assert_eq!(&*cow, "BORROWED");
    assert_eq!(format!("{cow}"), "BORROWED");

    let values = LocalVec::from_in([1_u8, 2, 3], &arena);
    assert_eq!(values.as_slice(), &[1, 2, 3]);
    let values: LocalVec<u8> = [4_u8, 5].into_in(&arena);
    assert_eq!(values.as_slice(), &[4, 5]);
    let collected: LocalVec<u16> = (0..4_u16).collect_in(&arena);
    assert_eq!(collected.as_slice(), &[0, 1, 2, 3]);
    let iterated: LocalVec<u16> = LocalVec::from_iter_in(4..6_u16, &arena);
    assert_eq!(iterated.as_slice(), &[4, 5]);
}

#[test]
fn local_vec_and_format_macros_cover_list_repeat_and_empty_forms() {
    let arena = LocalArena::new();
    let empty: LocalVec<u8> = multitude::vec::vec![in &arena];
    let values = multitude::vec::vec![in &arena; 3_u8, 4_u8];
    let repeated = multitude::vec::vec![in &arena; 9_u8; 3];
    assert!(empty.is_empty());
    assert_eq!(values.as_slice(), &[3, 4]);
    assert_eq!(repeated.as_slice(), &[9, 9, 9]);
}

#[test]
fn macros_dereference_wrappers_before_resolving_arena_allocation_methods() {
    let shared_arena = multitude::Arena::new();
    let shared_arena_ref = &shared_arena;
    let shared_empty: multitude::vec::Vec<u8> = multitude::vec::vec![in &shared_arena_ref];
    let shared_list = multitude::vec::vec![in &shared_arena; 1_u8, 2, 3];
    let shared_repeated_direct = multitude::vec::vec![in &shared_arena_ref; 3_u8; 2];
    let shared_text_direct = multitude::strings::format!(in &shared_arena, "direct={}", 4);
    let shared_wide_direct = multitude::strings::format_utf16!(in &shared_arena_ref, "direct-wide={}", 5);
    let shared_wrapper = ConflictingArenaWrapper {
        arena: multitude::Arena::new(),
    };
    let shared_repeated = multitude::vec::vec![in &shared_wrapper; 4_u8; 2];
    let shared_wrapped_empty: multitude::vec::Vec<u8> = multitude::vec::vec![in &shared_wrapper];
    let shared_wrapped_list = multitude::vec::vec![in &shared_wrapper; 5_u8, 6];
    let shared_text = multitude::strings::format!(in &shared_wrapper, "shared={}", 7);
    let shared_wide = multitude::strings::format_utf16!(in &shared_wrapper, "wide={}", 8);

    assert!(shared_empty.is_empty());
    assert_eq!(shared_list.as_slice(), &[1, 2, 3]);
    assert_eq!(shared_repeated_direct.as_slice(), &[3, 3]);
    assert_eq!(shared_text_direct.as_str(), "direct=4");
    assert_eq!(shared_wide_direct.as_utf16_str(), widestring::utf16str!("direct-wide=5"));
    assert_eq!(shared_repeated.as_slice(), &[4, 4]);
    assert!(shared_wrapped_empty.is_empty());
    assert_eq!(shared_wrapped_list.as_slice(), &[5, 6]);
    assert_eq!(shared_text.as_str(), "shared=7");
    assert_eq!(shared_wide.as_utf16_str(), widestring::utf16str!("wide=8"));

    let local_arena = LocalArena::new();
    let local_arena_ref = &local_arena;
    let local_empty: LocalVec<u8> = multitude::vec::vec![in &local_arena_ref];
    let local_list = multitude::vec::vec![in &local_arena; 9_u8, 10];
    let local_repeated_direct = multitude::vec::vec![in &local_arena_ref; 8_u8; 2];
    let local_text_direct = multitude::strings::format!(in &local_arena, "direct={}", 7);
    let local_wide_direct = multitude::strings::format_utf16!(in &local_arena_ref, "direct-wide={}", 8);
    let local_wrapper = ConflictingArenaWrapper { arena: LocalArena::new() };
    let local_repeated = multitude::vec::vec![in &local_wrapper; 11_u8; 2];
    let local_wrapped_empty: LocalVec<u8> = multitude::vec::vec![in &local_wrapper];
    let local_wrapped_list = multitude::vec::vec![in &local_wrapper; 12_u8, 13];
    let local_text = multitude::strings::format!(in &local_wrapper, "local={}", 14);
    let local_wide = multitude::strings::format_utf16!(in &local_wrapper, "wide={}", 15);

    assert!(local_empty.is_empty());
    assert_eq!(local_list.as_slice(), &[9, 10]);
    assert_eq!(local_repeated_direct.as_slice(), &[8, 8]);
    assert_eq!(local_text_direct.as_str(), "direct=7");
    assert_eq!(local_wide_direct.as_utf16_str(), widestring::utf16str!("direct-wide=8"));
    assert_eq!(local_repeated.as_slice(), &[11, 11]);
    assert!(local_wrapped_empty.is_empty());
    assert_eq!(local_wrapped_list.as_slice(), &[12, 13]);
    assert_eq!(local_text.as_str(), "local=14");
    assert_eq!(local_wide.as_utf16_str(), widestring::utf16str!("wide=15"));
}

#[test]
fn vec_list_macro_infers_shared_references() {
    let x = 7_u8;

    let arena = multitude::Arena::new();
    let values = multitude::vec::vec![in &arena; &x];
    assert_eq!(values.len(), 1);

    let arena = LocalArena::new();
    let values = multitude::vec::vec![in &arena; &x];
    assert_eq!(values.len(), 1);
}

#[test]
fn external_allocators_back_hashbrown_and_allocator_api2_collections() {
    let arena = LocalArena::new();
    let mut map = arena.alloc_hash_map::<u32, &str>();
    map.insert(1, "one");
    let mut set = arena.alloc_set::<u32>();
    set.insert(2);
    assert_eq!(map.get(&1), Some(&"one"));
    assert!(set.contains(&2));

    let mut values: allocator_api2::vec::Vec<u8, &LocalArena> = allocator_api2::vec::Vec::new_in(&arena);
    values.extend([3, 4, 5]);
    assert_eq!(values.as_slice(), &[3, 4, 5]);
}

#[test]
fn local_zeroing_views_allocate_refs_boxes_and_rcs() {
    let arena = LocalArena::new();
    assert_eq!(*arena.bytemuck().alloc::<u32>(), 0);
    assert_eq!(*arena.bytemuck().alloc_box::<u32>(), 0);
    assert_eq!(&*arena.bytemuck().alloc_slice_rc::<u32>(2), &[0, 0]);
    assert_eq!(*arena.zerocopy().alloc::<u32>(), 0);
    assert_eq!(*arena.zerocopy().alloc_box::<u32>(), 0);
    assert_eq!(&*arena.zerocopy().alloc_slice_rc::<u32>(2), &[0, 0]);
}

#[test]
fn local_collections_serialize_through_serde() {
    let arena = LocalArena::new();
    let values = multitude::vec::vec![in &arena; 1_u32, 2, 3];
    let text = multitude::strings::format!(in &arena, "local");
    let cow: LocalCow<'_, str> = LocalCow::Borrowed("cow");
    assert_eq!(serde_json::to_string(&values).unwrap(), "[1,2,3]");
    assert_eq!(serde_json::to_string(&text).unwrap(), "\"local\"");
    assert_eq!(serde_json::to_string(&cow).unwrap(), "\"cow\"");

    let boxed = values.into_boxed_slice();
    assert_eq!(serde_json::to_string(&boxed).unwrap(), "[1,2,3]");
}
