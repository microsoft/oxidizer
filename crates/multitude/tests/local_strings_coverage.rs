// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public API coverage for local arena-backed strings.

use multitude_testing as common;

mod utf8 {
    use core::borrow::{Borrow, BorrowMut};
    use core::cmp::Ordering;
    use core::fmt;
    use core::ops::Bound;
    use core::panic::AssertUnwindSafe;
    use std::borrow::Cow;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::panic::catch_unwind;
    use std::string::String as StdString;

    use multitude::strings::LocalString;
    use multitude::vec::LocalFromIteratorIn;
    use multitude::{LocalArena, LocalBox, LocalFromIn, LocalRc};

    use crate::common::{FailingAllocator, hash_of};

    #[test]
    fn local_string_supports_basic_mutation_and_access_contracts() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();

        assert_eq!(text.as_bytes(), b"");
        text.push('A');
        text.push('🦀');
        text.as_mut_str().make_ascii_lowercase();
        assert_eq!(text.as_str(), "a🦀");

        assert_eq!(text.pop(), Some('🦀'));
        assert_eq!(text.pop(), Some('a'));
        assert_eq!(text.pop(), None);

        text.push_str("hello");
        text.truncate(text.len());
        text.truncate(usize::MAX);
        text.truncate(3);
        assert_eq!(text, "hel");
    }

    #[test]
    fn local_string_retention_and_range_boundaries_preserve_bytes() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("1a🦀");
        text.retain(|ch| ch != '1');
        assert_eq!(text, "a🦀");

        let mut ascii = arena.alloc_string();
        ascii.push_str("abcd");
        ascii.extend_from_within((Bound::Excluded(0), Bound::Included(1)));
        assert_eq!(ascii, "abcdb");
    }

    #[test]
    #[should_panic(expected = "truncate: new_len is not on a char boundary")]
    fn local_string_truncate_rejects_split_utf8_character() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("🦀");
        text.truncate(1);
    }

    #[test]
    fn local_string_inserts_and_removes_at_character_boundaries() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("ad");

        text.insert(1, '🦀');
        text.insert_str(1, "bc");
        text.try_insert(2, '!').unwrap();
        text.try_insert_str(3, "").unwrap();
        assert_eq!(text.as_str(), "ab!c🦀d");
        assert_eq!(text.remove(3), 'c');
        assert_eq!(text.as_str(), "ab!🦀d");
    }

    #[test]
    fn local_string_fallible_insertion_reports_allocation_failure() {
        let arena = LocalArena::new_in(FailingAllocator::new(0));
        let mut text = arena.alloc_string();

        assert!(text.try_insert(0, 'x').is_err());
        assert!(text.try_insert_str(0, "x").is_err());
        assert!(text.is_empty());
    }

    #[test]
    #[should_panic(expected = "insertion index out of bounds")]
    fn local_string_insert_str_rejects_out_of_bounds_index() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("abc");
        text.insert_str(4, "x");
    }

    #[test]
    #[should_panic(expected = "idx is not on a char boundary")]
    fn local_string_insert_str_rejects_split_utf8_character() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("🦀");
        text.insert_str(1, "x");
    }

    #[test]
    #[should_panic(expected = "idx out of bounds")]
    fn local_string_remove_rejects_out_of_bounds_index() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.remove(0);
    }

    #[test]
    fn local_string_retain_commits_retained_prefix_on_completion() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("a1🦀b2");

        text.retain(|ch| ch.is_ascii_alphabetic() || ch == '🦀');
        assert_eq!(text, "a🦀b");
    }

    #[test]
    fn local_string_retain_commits_completed_predicates_on_panic() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("abXcd");

        let result = catch_unwind(AssertUnwindSafe(|| {
            text.retain(|ch| {
                assert!(ch != 'X', "predicate failure");
                ch == 'a'
            });
        }));

        assert!(result.is_err());
        assert_eq!(text, "a");
    }

    #[test]
    fn local_string_replaces_ranges_and_preserves_tail() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("hello world");

        text.replace_range(6..11, "Rust");
        text.try_replace_range(5..5, "!").unwrap();
        assert_eq!(text, "hello! Rust");
    }

    #[test]
    fn local_string_fallible_replace_range_reports_allocation_failure_without_change() {
        let arena = LocalArena::new_in(FailingAllocator::new(1));
        let mut text = arena.try_alloc_string_with_capacity(1).unwrap();
        text.try_push_str("a").unwrap();

        assert!(text.try_replace_range(0..1, "x".repeat(64 * 1024)).is_err());
        assert_eq!(text, "a");
    }

    #[test]
    #[should_panic(expected = "replace_range: start is not on a char boundary")]
    fn local_string_replace_range_rejects_split_start() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("🦀");
        text.replace_range(1..4, "x");
    }

    #[test]
    #[should_panic(expected = "replace_range: end is not on a char boundary")]
    fn local_string_replace_range_rejects_split_end() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("🦀");
        text.replace_range(0..1, "x");
    }

    #[test]
    #[should_panic(expected = "replace_range: start bound overflows usize")]
    fn local_string_range_rejects_excluded_start_overflow() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.replace_range((Bound::Excluded(usize::MAX), Bound::Unbounded), "");
    }

    #[test]
    #[should_panic(expected = "replace_range: end bound overflows usize")]
    fn local_string_range_rejects_included_end_overflow() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.replace_range((Bound::Unbounded, Bound::Included(usize::MAX)), "");
    }

    #[test]
    fn local_string_push_and_formatting_report_allocator_results() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.try_push('x').unwrap();
        text.push('🦀');
        fmt::Write::write_char(&mut text, '!').unwrap();
        assert_eq!(text, "x🦀!");

        let failing_arena = LocalArena::new_in(FailingAllocator::new(0));
        let mut failing = failing_arena.alloc_string();
        assert!(failing.try_push('x').is_err());
        assert_eq!(fmt::Write::write_char(&mut failing, 'x'), Err(fmt::Error));
    }

    #[test]
    fn local_string_exposes_raw_storage_without_copying() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("cat");

        // SAFETY: replacing ASCII with ASCII preserves valid UTF-8.
        unsafe {
            text.as_mut_vec().as_mut_slice()[0] = b'b';
        }
        assert_eq!(text, "bat");

        let bytes = text.into_bytes();
        assert_eq!(bytes.as_slice(), b"bat");
    }

    #[test]
    fn local_string_splits_and_extends_from_existing_storage() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("hello");

        let tail = text.split_off(2);
        assert_eq!(text, "he");
        assert_eq!(tail, "llo");

        text.extend_from_within(..1);
        text.try_extend_from_within(..2).unwrap();
        assert_eq!(text, "hehhe");
    }

    #[test]
    fn local_string_fallible_split_succeeds_without_allocating() {
        let arena = LocalArena::new_in(FailingAllocator::new(1));
        let mut text = arena.try_alloc_string_with_capacity(4).unwrap();
        text.try_push_str("abcd").unwrap();

        let tail = text.try_split_off(2).unwrap();
        assert_eq!(text, "ab");
        assert_eq!(tail, "cd");
    }

    #[test]
    fn local_string_fallible_extend_from_within_reports_allocation_failure() {
        let arena = LocalArena::new_in(FailingAllocator::new(1));
        let mut text = arena.try_alloc_string_with_capacity(8 * 1024).unwrap();
        text.try_push_str("a".repeat(8 * 1024)).unwrap();

        assert!(text.try_extend_from_within(..).is_err());
        assert_eq!(text.len(), 8 * 1024);
    }

    #[test]
    #[should_panic(expected = "extend_from_within: start is not on a char boundary")]
    fn local_string_extend_from_within_rejects_split_start() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("🦀");
        text.extend_from_within(1..);
    }

    #[test]
    #[should_panic(expected = "extend_from_within: end is not on a char boundary")]
    fn local_string_extend_from_within_rejects_split_end() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("🦀");
        text.extend_from_within(..1);
    }

    #[test]
    #[should_panic(expected = "`at` is not a char boundary")]
    fn local_string_split_off_rejects_split_boundary() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("🦀");
        let _ = text.split_off(1);
    }

    #[test]
    fn local_string_freezes_leaks_and_converts_ownership() {
        let arena = LocalArena::new();

        let mut text = arena.alloc_string();
        text.push_str("box");
        let boxed = text.into_boxed_str();
        assert_eq!(&*boxed, "box");

        let mut text = arena.alloc_string();
        text.push_str("try");
        let boxed = text.try_into_boxed_str().unwrap();
        assert_eq!(&*boxed, "try");

        let mut text = arena.alloc_string();
        text.push_str("rc");
        let shared = text.into_rc_str();
        assert_eq!(&*shared, "rc");

        let mut text = arena.alloc_string();
        text.push_str("try rc");
        let shared = text.try_into_rc_str().unwrap();
        assert_eq!(&*shared, "try rc");

        let mut text = arena.alloc_string();
        text.push_str("from box");
        let boxed: LocalBox<str> = text.into();
        assert_eq!(&*boxed, "from box");

        let mut text = arena.alloc_string();
        text.push_str("from rc");
        let shared: LocalRc<str> = text.into();
        assert_eq!(&*shared, "from rc");

        let mut text = arena.alloc_string();
        text.push_str("leak");
        let leaked = text.leak();
        leaked.make_ascii_uppercase();
        assert_eq!(leaked, "LEAK");
    }

    #[test]
    fn local_string_implements_borrow_mutation_and_formatting_traits() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("rust");

        let dereferenced: &mut str = &mut text;
        dereferenced.make_ascii_uppercase();
        <LocalString<'_> as AsMut<str>>::as_mut(&mut text).make_ascii_lowercase();
        BorrowMut::<str>::borrow_mut(&mut text).make_ascii_uppercase();

        let as_ref: &str = AsRef::<str>::as_ref(&text);
        let borrowed: &str = Borrow::<str>::borrow(&text);
        assert_eq!(as_ref, "RUST");
        assert_eq!(borrowed, "RUST");
        assert_eq!(format!("{text}"), "RUST");
        assert_eq!(format!("{text:?}"), "\"RUST\"");
    }

    #[test]
    fn local_string_implements_value_comparison_order_and_hash_traits() {
        let arena = LocalArena::new();
        let mut left = arena.alloc_string();
        left.push_str("alpha");
        let mut equal = arena.alloc_string();
        equal.push_str("alpha");
        let mut right = arena.alloc_string();
        right.push_str("beta");

        assert_eq!(left, equal);
        assert_eq!(left.partial_cmp(&right), Some(Ordering::Less));
        assert_eq!(left.cmp(&right), Ordering::Less);
        assert_eq!(right.cmp(&left), Ordering::Greater);
        assert_eq!(hash_of(&left), {
            let mut hasher = DefaultHasher::new();
            "alpha".hash(&mut hasher);
            hasher.finish()
        });
        assert_eq!(left, "alpha");
        assert!(<LocalString<'_> as PartialEq<str>>::eq(&left, "alpha"));
        assert_eq!(*"alpha", left);
        assert!(<LocalString<'_> as PartialEq<&str>>::eq(&left, &"alpha"));
        assert!(<&str as PartialEq<LocalString<'_>>>::eq(&"alpha", &left));

        let borrowed = Cow::Borrowed("alpha");
        assert_eq!(left, borrowed);
        assert_eq!(borrowed, left);

        assert_ne!(left, right);
        assert!(<LocalString<'_> as PartialEq<str>>::ne(&left, "beta"));
        assert!(<str as PartialEq<LocalString<'_>>>::ne("beta", &left));
        assert!(<LocalString<'_> as PartialEq<&str>>::ne(&left, &"beta"));
        assert!(<&str as PartialEq<LocalString<'_>>>::ne(&"beta", &left));
        assert!(<LocalString<'_> as PartialEq<Cow<'_, str>>>::ne(&left, &Cow::Borrowed("beta")));
        assert!(<Cow<'_, str> as PartialEq<LocalString<'_>>>::ne(&Cow::Borrowed("beta"), &left));
    }

    #[test]
    fn local_string_clone_and_extend_preserve_contents() {
        let arena = LocalArena::new();
        let mut original = arena.alloc_string();
        original.push_str("ab");
        let cloned = original.clone();
        assert_eq!(cloned, original);

        let c = 'c';
        let d = 'd';
        original.extend([&c, &d]);
        original.extend(["e", "f"]);
        original.extend([Cow::Borrowed("g"), Cow::Owned(StdString::from("h"))]);
        original.extend([StdString::from("i"), StdString::from("j")]);
        original.extend([StdString::from("k").into_boxed_str(), StdString::from("l").into_boxed_str()]);
        original.extend(['m', 'n']);
        assert_eq!(original, "abcdefghijklmn");
    }

    #[test]
    fn local_string_supports_local_collection_construction_traits() {
        let arena = LocalArena::new();

        let from_chars = <LocalString<'_> as LocalFromIteratorIn<'_, char, _>>::from_iter_in(['a', 'b'], &arena);
        let from_strs = <LocalString<'_> as LocalFromIteratorIn<'_, &str, _>>::from_iter_in(["c", "d"], &arena);
        let c = 'e';
        let d = 'f';
        let from_char_refs = <LocalString<'_> as LocalFromIteratorIn<'_, &char, _>>::from_iter_in([&c, &d], &arena);
        let from_strings =
            <LocalString<'_> as LocalFromIteratorIn<'_, StdString, _>>::from_iter_in([StdString::from("g"), StdString::from("h")], &arena);
        let from_boxes =
            <LocalString<'_> as LocalFromIteratorIn<'_, Box<str>, _>>::from_iter_in([StdString::from("i").into_boxed_str()], &arena);
        let from_cows = <LocalString<'_> as LocalFromIteratorIn<'_, Cow<'_, str>, _>>::from_iter_in(
            [Cow::Borrowed("j"), Cow::Owned(StdString::from("k"))],
            &arena,
        );

        assert_eq!(from_chars, "ab");
        assert_eq!(from_strs, "cd");
        assert_eq!(from_char_refs, "ef");
        assert_eq!(from_strings, "gh");
        assert_eq!(from_boxes, "i");
        assert_eq!(from_cows, "jk");
    }

    #[test]
    fn local_string_supports_index_and_path_view_traits() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("path");

        text[0..1].make_ascii_uppercase();
        let bytes: &[u8] = text.as_ref();
        assert_eq!(&text[1..], "ath");
        assert_eq!(bytes, b"Path");

        #[cfg(feature = "std")]
        {
            use std::ffi::OsStr;
            use std::path::Path;

            let os: &OsStr = text.as_ref();
            let path: &Path = text.as_ref();
            assert_eq!(os, OsStr::new("Path"));
            assert_eq!(path, Path::new("Path"));
        }
    }

    #[test]
    fn local_string_supports_addition_operators() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("a");
        text += "b";
        let text = text + "c";
        assert_eq!(text, "abc");
    }

    #[test]
    fn local_string_supports_local_conversion_traits() {
        let arena = LocalArena::new();

        let from_str = <LocalString<'_> as LocalFromIn<'_, &str, _>>::from_in("a", &arena);
        let mut source = StdString::from("b");
        let from_mut_str = <LocalString<'_> as LocalFromIn<'_, &mut str, _>>::from_in(&mut source, &arena);
        let from_char = <LocalString<'_> as LocalFromIn<'_, char, _>>::from_in('c', &arena);
        let from_cow = <LocalString<'_> as LocalFromIn<'_, Cow<'_, str>, _>>::from_in(Cow::Borrowed("d"), &arena);
        let from_box = <LocalString<'_> as LocalFromIn<'_, Box<str>, _>>::from_in(StdString::from("e").into_boxed_str(), &arena);

        assert_eq!(from_str, "a");
        assert_eq!(from_mut_str, "b");
        assert_eq!(from_char, "c");
        assert_eq!(from_cow, "d");
        assert_eq!(from_box, "e");
    }

    #[test]
    fn local_string_drain_yields_from_both_ends_and_restores_tail() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("a🦀bc");
        let mut drain = text.drain(1..6);

        assert!(format!("{drain:?}").contains("LocalDrain"));
        assert_eq!(drain.size_hint(), (2, Some(5)));
        assert_eq!(drain.next(), Some('🦀'));
        assert_eq!(drain.next_back(), Some('b'));
        assert_eq!(drain.next(), None);
        drop(drain);
        assert_eq!(text, "ac");

        let mut single = arena.alloc_string();
        single.push('🦀');
        let drain = single.drain(..);
        assert_eq!(drain.size_hint(), (1, Some(4)));
    }

    #[test]
    fn local_string_fallible_freezes_propagate_allocation_failure() {
        for is_box in [false, true] {
            let arena = LocalArena::builder_in(FailingAllocator::new(1)).max_normal_alloc(4096).build();
            let mut full = arena.alloc_string_with_capacity(3000);
            full.push_str("x".repeat(3000));
            let tail = full.split_off(1);
            if is_box {
                _ = tail.try_into_boxed_str().unwrap_err();
            } else {
                _ = tail.try_into_rc_str().unwrap_err();
            }
        }
    }

    #[test]
    fn local_string_common_capacity_operations_are_public_behaviors() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string_with_capacity(8);
        assert!(text.capacity() >= 8);

        text.reserve(4);
        text.try_reserve(4).unwrap();
        text.reserve_exact(16);
        text.try_reserve_exact(16).unwrap();
        text.shrink_to(4);
        text.shrink_to_fit();
        text.clear();
        assert!(text.is_empty());

        let failing_arena = LocalArena::new_in(FailingAllocator::new(0));
        let mut failing = failing_arena.alloc_string();
        assert!(failing.try_reserve(1).is_err());
        assert!(failing.try_reserve_exact(1).is_err());
    }

    #[test]
    fn local_string_smart_pointer_views_and_zero_copy_conversions_work() {
        let arena = LocalArena::new();

        let shared = arena.alloc_str_rc("shared");
        assert_eq!(shared.as_str(), "shared");
        assert!(<LocalRc<str> as PartialEq<str>>::eq(&shared, "shared"));
        assert!(<LocalRc<str> as PartialEq<&str>>::eq(&shared, &"shared"));
        assert!(<LocalRc<str> as PartialEq<str>>::ne(&shared, "different"));
        assert!(<LocalRc<str> as PartialEq<&str>>::ne(&shared, &"different"));
        let shared_bytes: LocalRc<[u8]> = shared.into();
        assert_eq!(&*shared_bytes, b"shared");

        let mut boxed = arena.alloc_str_box("boxed");
        boxed.as_mut_str().make_ascii_uppercase();
        assert_eq!(&*boxed, "BOXED");
        assert!(<LocalBox<str> as PartialEq<str>>::eq(&boxed, "BOXED"));
        assert!(<LocalBox<str> as PartialEq<&str>>::eq(&boxed, &"BOXED"));
        assert!(<LocalBox<str> as PartialEq<str>>::ne(&boxed, "different"));
        assert!(<LocalBox<str> as PartialEq<&str>>::ne(&boxed, &"different"));
        let boxed_bytes: LocalBox<[u8]> = boxed.into();
        assert_eq!(&*boxed_bytes, b"BOXED");
    }

    #[cfg(feature = "serde")]
    #[test]
    fn local_string_serializes_as_json_text() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("serde 🦀");
        assert_eq!(serde_json::to_string(&text).unwrap(), r#""serde 🦀""#);
    }

    #[test]
    fn local_string_hash_matches_str_hash() {
        let mut stable = DefaultHasher::new();
        "hash".hash(&mut stable);
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("hash");
        let mut actual = DefaultHasher::new();
        text.hash(&mut actual);
        assert_eq!(stable.finish(), actual.finish());
    }
}

#[cfg(feature = "utf16")]
mod utf16 {
    use core::borrow::{Borrow, BorrowMut};
    use core::cmp::Ordering;
    use core::fmt::Write as _;
    use core::panic::AssertUnwindSafe;
    use std::borrow::Cow;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::panic::catch_unwind;
    use std::string::String as StdString;

    use multitude::strings::{LocalUtf16String, Utf16Str};
    use multitude::vec::LocalFromIteratorIn;
    use multitude::{LocalArena, LocalBox, LocalFromIn, LocalRc};
    use widestring::{Utf16Str as WideUtf16Str, utf16str};

    use crate::common::{FailingAllocator, hash_of};

    #[test]
    fn local_utf16_string_supports_basic_mutation_and_access_contracts() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();

        assert!(text.as_slice().is_empty());
        text.push('A');
        text.push('🦀');
        // SAFETY: replacing ASCII with ASCII preserves valid UTF-16.
        unsafe {
            text.as_mut_utf16_str().as_mut_slice()[0] = u16::from(b'a');
        }
        assert_eq!(text.as_utf16_str(), utf16str!("a🦀"));
        assert_eq!(text.pop(), Some('🦀'));
        assert_eq!(text.pop(), Some('a'));
        assert_eq!(text.pop(), None);
    }

    #[test]
    fn local_utf16_string_truncate_preserves_character_boundaries() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("A🦀B"));
        text.truncate(text.len());
        text.truncate(usize::MAX);
        text.truncate(3);
        assert_eq!(text.as_utf16_str(), utf16str!("A🦀"));
    }

    #[test]
    fn local_utf16_retention_preserves_surrogate_and_range_boundaries() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("1a🦀"));
        text.retain(|ch| ch != '1');
        assert_eq!(text.as_utf16_str(), utf16str!("a🦀"));

        let mut ascii = arena.alloc_utf16_string();
        ascii.push_str(utf16str!("abcd"));
        ascii.extend_from_within((core::ops::Bound::Excluded(0), core::ops::Bound::Included(1)));
        assert_eq!(ascii.as_utf16_str(), utf16str!("abcdb"));
    }

    #[test]
    #[should_panic(expected = "is not on a UTF-16 char boundary")]
    fn local_utf16_string_truncate_rejects_split_surrogate_pair() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("🦀"));
        text.truncate(1);
    }

    #[test]
    fn local_utf16_string_converts_from_utf8_and_utf16_inputs() {
        let arena = LocalArena::new();
        let text = LocalUtf16String::from_utf16_str_in(utf16str!("wide 🦀"), &arena);
        let text = LocalUtf16String::try_from_utf16_str_in(text.as_utf16_str(), &arena).unwrap();
        let from_str = <LocalUtf16String<'_> as LocalFromIn<'_, &str, _>>::from_in("text", &arena);

        assert_eq!(text.as_utf16_str(), utf16str!("wide 🦀"));
        assert_eq!(from_str.as_utf16_str(), utf16str!("text"));
    }

    #[test]
    fn local_utf16_string_fallible_constructor_reports_allocation_failure() {
        let arena = LocalArena::new_in(FailingAllocator::new(0));
        LocalUtf16String::try_from_utf16_str_in(utf16str!("x"), &arena).unwrap_err();
    }

    #[test]
    fn local_utf16_string_push_and_formatting_transcode_text() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.try_push('🦀').unwrap();
        text.try_push_str(utf16str!("!")).unwrap();
        write!(text, " {}", 7).unwrap();
        assert_eq!(text.as_utf16_str(), utf16str!("🦀! 7"));

        let failing_arena = LocalArena::new_in(FailingAllocator::new(0));
        let mut failing = failing_arena.alloc_utf16_string();
        assert!(failing.try_push('x').is_err());
        assert!(failing.try_push_str(utf16str!("x")).is_err());
        assert!(failing.try_push_from_str("x").is_err());
    }

    #[test]
    fn local_utf16_string_formatting_reports_exhausted_byte_budget() {
        let arena = LocalArena::builder().with_capacity(512).byte_budget(512).build();
        let mut text = arena.alloc_utf16_string_with_capacity(64);

        assert_eq!(write!(&mut text, "{}", "x".repeat(4096)), Err(core::fmt::Error));
    }

    #[test]
    fn local_utf16_string_inserts_and_removes_at_character_boundaries() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("ad"));

        text.insert(1, '🦀');
        text.try_insert(1, '!').unwrap();
        text.insert_utf16_str(2, utf16str!("bc"));
        text.try_insert_utf16_str(4, utf16str!("")).unwrap();
        assert_eq!(text.as_utf16_str(), utf16str!("a!bc🦀d"));
        assert_eq!(text.remove(4), '🦀');
        assert_eq!(text.as_utf16_str(), utf16str!("a!bcd"));
    }

    #[test]
    fn local_utf16_string_fallible_insertion_reports_allocation_failure() {
        let arena = LocalArena::new_in(FailingAllocator::new(0));
        let mut text = arena.alloc_utf16_string();

        assert!(text.try_insert(0, 'x').is_err());
        assert!(text.try_insert_utf16_str(0, utf16str!("x")).is_err());
        assert!(text.is_empty());
    }

    #[test]
    #[should_panic(expected = "insertion index out of bounds")]
    fn local_utf16_string_insert_rejects_out_of_bounds_index() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.insert_utf16_str(1, utf16str!("x"));
    }

    #[test]
    #[should_panic(expected = "is not on a UTF-16 char boundary")]
    fn local_utf16_string_insert_rejects_split_surrogate_pair() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("🦀"));
        text.insert(1, 'x');
    }

    #[test]
    #[should_panic(expected = "out of bounds")]
    fn local_utf16_string_remove_rejects_out_of_bounds_index() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.remove(0);
    }

    #[test]
    #[should_panic(expected = "is not on a UTF-16 char boundary")]
    fn local_utf16_string_remove_rejects_split_surrogate_pair() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("🦀"));
        text.remove(1);
    }

    #[test]
    fn local_utf16_string_retain_compacts_kept_characters() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("a1🦀b2"));

        text.retain(|ch| ch.is_ascii_alphabetic() || ch == '🦀');
        assert_eq!(text.as_utf16_str(), utf16str!("a🦀b"));
    }

    #[test]
    fn local_utf16_string_retain_commits_completed_predicates_on_panic() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("abXcd"));

        let result = catch_unwind(AssertUnwindSafe(|| {
            text.retain(|ch| {
                assert!(ch != 'X', "predicate failure");
                ch == 'a'
            });
        }));

        assert!(result.is_err());
        assert_eq!(text.as_utf16_str(), utf16str!("a"));

        for expected in ['\u{10000}', '\u{103FF}', '\u{10FFFF}'] {
            let mut text = arena.alloc_utf16_string();
            text.push(expected);
            let mut drain = text.drain(..);
            assert_eq!(drain.next(), Some(expected));
            drop(drain);
            assert!(text.is_empty());
        }
    }

    #[test]
    fn local_utf16_string_replaces_ranges_and_preserves_tail() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("hello world"));

        text.replace_range(6..11, utf16str!("Rust"));
        text.try_replace_range(5..5, utf16str!("!")).unwrap();
        assert_eq!(text.as_utf16_str(), utf16str!("hello! Rust"));
    }

    #[test]
    fn local_utf16_string_fallible_replace_reports_allocation_failure_without_change() {
        let arena = LocalArena::new_in(FailingAllocator::new(1));
        let mut text = arena.try_alloc_utf16_string_with_capacity(1).unwrap();
        text.try_push_str(utf16str!("a")).unwrap();

        let replacement = widestring::Utf16String::from_str(&"x".repeat(64 * 1024));
        assert!(text.try_replace_range(0..1, replacement).is_err());
        assert_eq!(text.as_utf16_str(), utf16str!("a"));
    }

    #[test]
    #[should_panic(expected = "start is not on a UTF-16 char boundary")]
    fn local_utf16_string_replace_range_rejects_split_start() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("🦀"));
        text.replace_range(1..2, utf16str!("x"));
    }

    #[test]
    #[should_panic(expected = "end is not on a UTF-16 char boundary")]
    fn local_utf16_string_replace_range_rejects_split_end() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("🦀"));
        text.replace_range(0..1, utf16str!("x"));
    }

    #[test]
    fn local_utf16_string_exposes_raw_storage_without_copying() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("cat"));

        // SAFETY: replacing an ASCII unit with ASCII preserves valid UTF-16.
        unsafe {
            text.as_mut_vec().as_mut_slice()[0] = u16::from(b'b');
        }
        assert_eq!(text.as_utf16_str(), utf16str!("bat"));

        let units = text.into_vec();
        assert_eq!(units.as_slice(), utf16str!("bat").as_slice());
    }

    #[test]
    fn local_utf16_string_splits_and_extends_from_existing_storage() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("hello"));

        let tail = text.split_off(2);
        assert_eq!(text.as_utf16_str(), utf16str!("he"));
        assert_eq!(tail.as_utf16_str(), utf16str!("llo"));

        text.extend_from_within(..1);
        text.try_extend_from_within(..2).unwrap();
        assert_eq!(text.as_utf16_str(), utf16str!("hehhe"));
    }

    #[test]
    fn local_utf16_string_fallible_split_succeeds_without_allocating() {
        let arena = LocalArena::new_in(FailingAllocator::new(1));
        let mut text = arena.try_alloc_utf16_string_with_capacity(4).unwrap();
        text.try_push_str(utf16str!("abcd")).unwrap();

        let tail = text.try_split_off(2).unwrap();
        assert_eq!(text.as_utf16_str(), utf16str!("ab"));
        assert_eq!(tail.as_utf16_str(), utf16str!("cd"));
    }

    #[test]
    fn local_utf16_string_fallible_extend_reports_allocation_failure() {
        let arena = LocalArena::new_in(FailingAllocator::new(1));
        let mut text = arena.try_alloc_utf16_string_with_capacity(8 * 1024).unwrap();
        text.try_push_from_str("a".repeat(8 * 1024)).unwrap();

        assert!(text.try_extend_from_within(..).is_err());
        assert_eq!(text.len(), 8 * 1024);
    }

    #[test]
    #[should_panic(expected = "extend_from_within: start is not on a char boundary")]
    fn local_utf16_string_extend_rejects_split_start() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("🦀"));
        text.extend_from_within(1..);
    }

    #[test]
    #[should_panic(expected = "extend_from_within: end is not on a char boundary")]
    fn local_utf16_string_extend_rejects_split_end() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("🦀"));
        text.extend_from_within(..1);
    }

    #[test]
    #[should_panic(expected = "`at` is not a char boundary")]
    fn local_utf16_string_split_off_rejects_split_boundary() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("🦀"));
        let _ = text.split_off(1);
    }

    #[test]
    fn local_utf16_string_freezes_leaks_and_converts_ownership() {
        let arena = LocalArena::new();

        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("box"));
        let boxed = text.into_boxed_utf16_str();
        assert_eq!(&*boxed, utf16str!("box"));

        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("try"));
        let boxed = text.try_into_boxed_utf16_str().unwrap();
        assert_eq!(&*boxed, utf16str!("try"));

        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("rc"));
        let shared = text.into_rc_utf16_str();
        assert_eq!(&*shared, utf16str!("rc"));

        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("try rc"));
        let shared = text.try_into_rc_utf16_str().unwrap();
        assert_eq!(&*shared, utf16str!("try rc"));

        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("from box"));
        let boxed: LocalBox<Utf16Str> = text.into();
        assert_eq!(&*boxed, utf16str!("from box"));

        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("from rc"));
        let shared: LocalRc<Utf16Str> = text.into();
        assert_eq!(&*shared, utf16str!("from rc"));

        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("rust"));
        let leaked = text.leak();
        // SAFETY: replacing ASCII with ASCII preserves valid UTF-16.
        unsafe {
            leaked.as_mut_slice()[0] = u16::from(b'R');
        }
        assert_eq!(leaked, utf16str!("Rust"));
    }

    #[test]
    fn local_utf16_drain_decodes_bmp_and_surrogate_characters() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("a🦀b"));
        let mut drain = text.drain(1..3);

        assert!(format!("{drain:?}").contains("LocalUtf16Drain"));
        assert_eq!(drain.size_hint(), (1, Some(2)));
        assert_eq!(drain.next(), Some('🦀'));
        assert_eq!(drain.next(), None);
        drop(drain);
        assert_eq!(text.as_utf16_str(), utf16str!("ab"));

        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("ab"));
        let mut drain = text.drain(0..1);
        assert_eq!(drain.next(), Some('a'));
        drop(drain);
        assert_eq!(text.as_utf16_str(), utf16str!("b"));

        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("a🦀b"));
        let mut drain = text.drain(1..4);
        assert_eq!(drain.next_back(), Some('b'));
        assert_eq!(drain.next_back(), Some('🦀'));
        assert_eq!(drain.next_back(), None);
        drop(drain);
        assert_eq!(text.as_utf16_str(), utf16str!("a"));
    }

    #[test]
    fn local_utf16_drain_preserves_surrogate_boundary_code_points() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.extend(['\u{D7FF}', 'x']);
        let mut drain = text.drain(..);

        assert_eq!(drain.next(), Some('\u{D7FF}'));
        assert_eq!(drain.next(), Some('x'));

        for expected in ['\u{10000}', '\u{10FFFF}', '\u{E000}'] {
            let arena = LocalArena::new();
            let mut text = arena.alloc_utf16_string();
            text.extend(['x', expected]);
            let mut drain = text.drain(..);

            assert_eq!(drain.next_back(), Some(expected));
            assert_eq!(drain.next_back(), Some('x'));
        }
    }

    #[test]
    fn local_utf16_string_implements_borrow_mutation_and_formatting_traits() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("rust"));

        let dereferenced: &mut WideUtf16Str = &mut text;
        // SAFETY: replacing ASCII with ASCII preserves valid UTF-16.
        unsafe {
            dereferenced.as_mut_slice()[0] = u16::from(b'R');
        }
        <LocalUtf16String<'_> as AsMut<WideUtf16Str>>::as_mut(&mut text);
        BorrowMut::<WideUtf16Str>::borrow_mut(&mut text);

        let as_ref: &WideUtf16Str = AsRef::<WideUtf16Str>::as_ref(&text);
        let borrowed: &WideUtf16Str = Borrow::<WideUtf16Str>::borrow(&text);
        assert_eq!(as_ref, utf16str!("Rust"));
        assert_eq!(borrowed, utf16str!("Rust"));
        assert_eq!(format!("{text}"), "Rust");
        assert_eq!(format!("{text:?}"), "\"Rust\"");
    }

    #[test]
    fn local_utf16_string_implements_value_comparison_order_and_hash_traits() {
        let arena = LocalArena::new();
        let mut left = arena.alloc_utf16_string();
        left.push_str(utf16str!("alpha"));
        let mut equal = arena.alloc_utf16_string();
        equal.push_str(utf16str!("alpha"));
        let mut right = arena.alloc_utf16_string();
        right.push_str(utf16str!("beta"));

        assert_eq!(left, equal);
        assert_eq!(left.partial_cmp(&right), Some(Ordering::Less));
        assert_eq!(left.cmp(&right), Ordering::Less);
        assert_eq!(right.cmp(&left), Ordering::Greater);
        assert_eq!(hash_of(&left), {
            let mut hasher = DefaultHasher::new();
            utf16str!("alpha").hash(&mut hasher);
            hasher.finish()
        });
        assert!(<LocalUtf16String<'_> as PartialEq<WideUtf16Str>>::eq(&left, utf16str!("alpha")));
        assert!(<WideUtf16Str as PartialEq<LocalUtf16String<'_>>>::eq(utf16str!("alpha"), &left));
        assert!(<LocalUtf16String<'_> as PartialEq<&WideUtf16Str>>::eq(&left, &utf16str!("alpha")));
        assert!(<&WideUtf16Str as PartialEq<LocalUtf16String<'_>>>::eq(&utf16str!("alpha"), &left));

        assert_ne!(left, right);
        assert!(<LocalUtf16String<'_> as PartialEq<WideUtf16Str>>::ne(&left, utf16str!("beta")));
        assert!(<WideUtf16Str as PartialEq<LocalUtf16String<'_>>>::ne(utf16str!("beta"), &left));
        assert!(<LocalUtf16String<'_> as PartialEq<&WideUtf16Str>>::ne(&left, &utf16str!("beta")));
        assert!(<&WideUtf16Str as PartialEq<LocalUtf16String<'_>>>::ne(&utf16str!("beta"), &left));
    }

    #[test]
    fn local_utf16_string_clone_and_extend_preserve_contents() {
        let arena = LocalArena::new();
        let mut original = arena.alloc_utf16_string();
        original.push_str(utf16str!("ab"));
        let cloned = original.clone();
        assert_eq!(cloned.as_utf16_str(), original.as_utf16_str());

        original.extend([utf16str!("c"), utf16str!("d")]);
        original.extend(["e", "f"]);
        let g = 'g';
        let h = 'h';
        original.extend([&g, &h]);
        original.extend([Cow::Borrowed("i"), Cow::Owned(StdString::from("j"))]);
        original.extend([StdString::from("k"), StdString::from("l")]);
        original.extend([StdString::from("m").into_boxed_str(), StdString::from("n").into_boxed_str()]);
        assert_eq!(original.as_utf16_str(), utf16str!("abcdefghijklmn"));
    }

    #[test]
    fn local_utf16_string_supports_local_collection_construction_traits() {
        let arena = LocalArena::new();

        let from_chars = <LocalUtf16String<'_> as LocalFromIteratorIn<'_, char, _>>::from_iter_in(['a', 'b'], &arena);
        let from_wide =
            <LocalUtf16String<'_> as LocalFromIteratorIn<'_, &WideUtf16Str, _>>::from_iter_in([utf16str!("c"), utf16str!("d")], &arena);
        let from_strs = <LocalUtf16String<'_> as LocalFromIteratorIn<'_, &str, _>>::from_iter_in(["e", "f"], &arena);
        let g = 'g';
        let h = 'h';
        let from_char_refs = <LocalUtf16String<'_> as LocalFromIteratorIn<'_, &char, _>>::from_iter_in([&g, &h], &arena);
        let from_strings = <LocalUtf16String<'_> as LocalFromIteratorIn<'_, StdString, _>>::from_iter_in(
            [StdString::from("i"), StdString::from("j")],
            &arena,
        );
        let from_boxes =
            <LocalUtf16String<'_> as LocalFromIteratorIn<'_, Box<str>, _>>::from_iter_in([StdString::from("k").into_boxed_str()], &arena);
        let from_cows = <LocalUtf16String<'_> as LocalFromIteratorIn<'_, Cow<'_, str>, _>>::from_iter_in(
            [Cow::Borrowed("l"), Cow::Owned(StdString::from("m"))],
            &arena,
        );

        assert_eq!(from_chars.as_utf16_str(), utf16str!("ab"));
        assert_eq!(from_wide.as_utf16_str(), utf16str!("cd"));
        assert_eq!(from_strs.as_utf16_str(), utf16str!("ef"));
        assert_eq!(from_char_refs.as_utf16_str(), utf16str!("gh"));
        assert_eq!(from_strings.as_utf16_str(), utf16str!("ij"));
        assert_eq!(from_boxes.as_utf16_str(), utf16str!("k"));
        assert_eq!(from_cows.as_utf16_str(), utf16str!("lm"));
    }

    #[test]
    fn local_utf16_string_supports_unit_views_and_addition_operators() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("abc"));

        // SAFETY: replacing an ASCII unit preserves valid UTF-16.
        unsafe {
            text[0..1].as_mut_slice()[0] = u16::from(b'A');
        }
        let units: &[u16] = text.as_ref();
        assert_eq!(&text[1..], utf16str!("bc"));
        assert_eq!(units, utf16str!("Abc").as_slice());

        text += utf16str!("d");
        let text = text + utf16str!("e");
        assert_eq!(text.as_utf16_str(), utf16str!("Abcde"));
    }

    #[test]
    fn local_utf16_string_supports_local_conversion_traits() {
        let arena = LocalArena::new();

        let from_wide = <LocalUtf16String<'_> as LocalFromIn<'_, &WideUtf16Str, _>>::from_in(utf16str!("a"), &arena);
        let from_str = <LocalUtf16String<'_> as LocalFromIn<'_, &str, _>>::from_in("b", &arena);
        let from_char = <LocalUtf16String<'_> as LocalFromIn<'_, char, _>>::from_in('c', &arena);
        let from_wide_cow =
            <LocalUtf16String<'_> as LocalFromIn<'_, Cow<'_, WideUtf16Str>, _>>::from_in(Cow::Borrowed(utf16str!("d")), &arena);
        let from_str_cow = <LocalUtf16String<'_> as LocalFromIn<'_, Cow<'_, str>, _>>::from_in(Cow::Borrowed("e"), &arena);
        let from_box = <LocalUtf16String<'_> as LocalFromIn<'_, Box<str>, _>>::from_in(StdString::from("f").into_boxed_str(), &arena);

        assert_eq!(from_wide.as_utf16_str(), utf16str!("a"));
        assert_eq!(from_str.as_utf16_str(), utf16str!("b"));
        assert_eq!(from_char.as_utf16_str(), utf16str!("c"));
        assert_eq!(from_wide_cow.as_utf16_str(), utf16str!("d"));
        assert_eq!(from_str_cow.as_utf16_str(), utf16str!("e"));
        assert_eq!(from_box.as_utf16_str(), utf16str!("f"));
    }

    #[test]
    fn local_utf16_string_common_capacity_operations_are_public_behaviors() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string_with_capacity(8);
        assert!(text.capacity() >= 8);

        text.reserve(4);
        text.try_reserve(4).unwrap();
        text.reserve_exact(16);
        text.try_reserve_exact(16).unwrap();
        text.shrink_to(4);
        text.shrink_to_fit();
        text.clear();
        assert!(text.is_empty());

        let failing_arena = LocalArena::new_in(FailingAllocator::new(0));
        let mut failing = failing_arena.alloc_utf16_string();
        assert!(failing.try_reserve(1).is_err());
        assert!(failing.try_reserve_exact(1).is_err());
    }

    #[test]
    fn local_utf16_string_fallible_freezes_propagate_allocation_failure() {
        for is_box in [false, true] {
            let arena = LocalArena::builder_in(FailingAllocator::new(1)).max_normal_alloc(4096).build();
            let mut full = arena.alloc_utf16_string_with_capacity(3000);
            full.push_str(WideUtf16Str::from_slice(&vec![u16::from(b'x'); 3000]).unwrap());
            let tail = full.split_off(1);
            if is_box {
                _ = tail.try_into_boxed_utf16_str().unwrap_err();
            } else {
                _ = tail.try_into_rc_utf16_str().unwrap_err();
            }
        }
    }

    #[test]
    fn local_utf16_smart_pointer_traits_reuse_the_stored_units() {
        let arena = LocalArena::new();
        let expected = utf16str!("wide");

        let shared = arena.alloc_utf16_str_rc(expected);
        assert!(<LocalRc<Utf16Str> as PartialEq<WideUtf16Str>>::eq(&shared, expected));
        assert!(<LocalRc<Utf16Str> as PartialEq<&WideUtf16Str>>::eq(&shared, &expected));
        let shared_view: &WideUtf16Str = AsRef::<WideUtf16Str>::as_ref(&shared);
        let shared_borrow: &WideUtf16Str = Borrow::<WideUtf16Str>::borrow(&shared);
        assert_eq!(shared_view, expected);
        assert_eq!(shared_borrow, expected);
        let shared_units: LocalRc<[u16]> = shared.into();
        assert_eq!(&*shared_units, expected.as_slice());

        let mut boxed = arena.alloc_utf16_str_box(expected);
        let boxed_mut: &mut WideUtf16Str = AsMut::<WideUtf16Str>::as_mut(&mut boxed);
        // SAFETY: replacing ASCII with ASCII preserves valid UTF-16.
        unsafe {
            boxed_mut.as_mut_slice()[0] = u16::from(b'W');
        }
        let boxed_mut: &mut WideUtf16Str = BorrowMut::<WideUtf16Str>::borrow_mut(&mut boxed);
        // SAFETY: replacing ASCII with ASCII preserves valid UTF-16.
        unsafe {
            boxed_mut.as_mut_slice()[1] = u16::from(b'I');
        }
        assert_eq!(&*boxed, utf16str!("WIde"));
        let boxed_units: LocalBox<[u16]> = boxed.into();
        assert_eq!(&*boxed_units, utf16str!("WIde").as_slice());
    }

    #[cfg(feature = "serde")]
    #[test]
    fn local_utf16_string_serializes_as_json_text() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("serde 🦀"));
        assert_eq!(serde_json::to_string(&text).unwrap(), r#""serde 🦀""#);
    }

    #[test]
    fn local_utf16_string_hash_matches_utf16_str_hash() {
        let mut stable = DefaultHasher::new();
        utf16str!("hash").hash(&mut stable);
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("hash"));
        let mut actual = DefaultHasher::new();
        text.hash(&mut actual);
        assert_eq!(stable.finish(), actual.finish());
    }
}
