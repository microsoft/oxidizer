// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public API coverage for local arena-backed strings.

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
    use multitude_testing::{FailingAllocator, hash_of};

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
