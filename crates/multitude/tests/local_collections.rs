// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(clippy::unwrap_used, reason = "test code")]
#![allow(clippy::std_instead_of_core, reason = "tests use host collection comparisons")]

//! Public tests for the local collection family.

use multitude::vec::LocalCollectIn as _;
use multitude::{LocalArena, LocalCow, LocalFromIn as _, LocalIntoIn as _};

#[test]
fn local_vec_grows_drains_splices_and_consumes_into_iter() {
    let arena = LocalArena::builder().with_capacity(512).build();
    let mut values = arena.alloc_vec::<u64>();
    let start = values.as_ptr().addr();
    values.extend(0..128);
    assert_eq!(values.as_slice(), (0..128).collect::<std::vec::Vec<_>>());
    assert!(values.as_ptr().addr() >= start);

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
    let boxed = current.into_boxed_slice();
    assert_eq!(&*boxed, &(0..24).collect::<std::vec::Vec<_>>());

    let mut retired = arena.alloc_vec::<u32>();
    retired.extend([5, 8, 13]);
    drop(arena.alloc_box([0_u8; 480]));
    let shared = retired.into_rc_slice();
    assert_eq!(&*shared, &[5, 8, 13]);
    let clone = shared.clone();
    assert_eq!(multitude::LocalRc::strong_count(&shared), 2);
    drop(clone);
}

#[test]
fn local_string_utf16_drain_and_macros_work() {
    let arena = LocalArena::new();
    let mut text = arena.alloc_string();
    text.push_str("héllo");
    let removed: String = text.drain(1..3).collect();
    assert_eq!(removed, "é");
    assert_eq!(text.as_str(), "hllo");

    let formatted = multitude::strings::format!(in &arena, "value={}", 7);
    assert_eq!(formatted.as_str(), "value=7");
    let frozen = formatted.into_rc_str();
    assert_eq!(&*frozen, "value=7");

    let mut wide = arena.alloc_utf16_string();
    wide.push_str(widestring::utf16str!("A𝄞B"));
    let removed: widestring::Utf16String = wide.drain(1..3).collect();
    assert_eq!(removed, widestring::utf16str!("𝄞"));
    assert_eq!(wide.as_utf16_str(), widestring::utf16str!("AB"));
    let formatted = multitude::strings::format_utf16!(in &arena, "n={}", 3);
    assert_eq!(formatted.as_utf16_str(), widestring::utf16str!("n=3"));
}

#[test]
fn local_cow_and_conversion_traits_use_the_supplied_arena() {
    let arena = LocalArena::new();
    let mut cow: LocalCow<'_, str> = LocalCow::Borrowed("borrowed");
    cow.to_mut(&arena).make_ascii_uppercase();
    assert_eq!(&*cow, "BORROWED");

    let values = multitude::vec::LocalVec::from_in([1_u8, 2, 3], &arena);
    assert_eq!(values.as_slice(), &[1, 2, 3]);
    let values: multitude::vec::LocalVec<u8> = [4_u8, 5].into_in(&arena);
    assert_eq!(values.as_slice(), &[4, 5]);
    let collected: multitude::vec::LocalVec<u16> = (0..4_u16).collect_in(&arena);
    assert_eq!(collected.as_slice(), &[0, 1, 2, 3]);
    let iterated: multitude::vec::LocalVec<u16> = multitude::vec::LocalVec::from_iter_in(4..6_u16, &arena);
    assert_eq!(iterated.as_slice(), &[4, 5]);
}

#[test]
fn local_vec_and_format_macros_cover_list_repeat_and_empty_forms() {
    let arena = LocalArena::new();
    let empty: multitude::vec::LocalVec<u8> = multitude::vec::vec![in &arena];
    let values = multitude::vec::vec![in &arena; 3_u8, 4_u8];
    let repeated = multitude::vec::vec![in &arena; 9_u8; 3];
    assert!(empty.is_empty());
    assert_eq!(values.as_slice(), &[3, 4]);
    assert_eq!(repeated.as_slice(), &[9, 9, 9]);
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
