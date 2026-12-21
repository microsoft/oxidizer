// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Feature-scoped integration tests.

#![allow(unused_imports, dead_code, reason = "feature suites contain focused moved fixtures")]
#![allow(clippy::unwrap_used, reason = "test code")]
#![allow(
    clippy::assertions_on_result_states,
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cast_ptr_alignment,
    clippy::clone_on_ref_ptr,
    clippy::collection_is_never_read,
    clippy::empty_drop,
    clippy::items_after_statements,
    clippy::large_stack_arrays,
    clippy::multiple_unsafe_ops_per_block,
    clippy::needless_pass_by_value,
    clippy::ptr_as_ptr,
    clippy::renamed_function_params,
    clippy::undocumented_unsafe_blocks,
    reason = "moved integration-test fixtures preserve focused setup"
)]
use multitude_testing as common;
mod local_arena_coverage {
    use allocator_api2::alloc::{Allocator, Global};
    use core::alloc::Layout;
    use core::cell::{Cell, RefCell};
    use core::mem::ManuallyDrop;
    use core::ops::Deref;
    use multitude::LocalArena;
    use multitude_testing::{FailingAllocator, TrackingAllocator};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;
    #[test]
    fn utf16_owners_and_growable_strings_cover_normal_and_oversized_paths() {
        let arena = LocalArena::builder().max_normal_alloc(4096).build();
        assert_eq!(arena.alloc_utf16_str_rc(widestring::utf16str!("rc")).to_string(), "rc");
        assert_eq!(
            arena.try_alloc_utf16_str_rc(widestring::utf16str!("try")).unwrap().to_string(),
            "try"
        );
        assert_eq!(arena.alloc_utf16_str_box(widestring::utf16str!("box")).to_string(), "box");
        assert_eq!(
            arena.try_alloc_utf16_str_box(widestring::utf16str!("try box")).unwrap().to_string(),
            "try box"
        );
        assert_eq!(arena.alloc_utf16_str_rc_from_str("AΩ").to_string(), "AΩ");
        assert_eq!(arena.try_alloc_utf16_str_rc_from_str("BΩ").unwrap().to_string(), "BΩ");
        assert_eq!(arena.alloc_utf16_str_box_from_str("CΩ").to_string(), "CΩ");
        assert_eq!(arena.try_alloc_utf16_str_box_from_str("DΩ").unwrap().to_string(), "DΩ");

        let source = "x".repeat(8192);
        assert_eq!(arena.alloc_utf16_str_box_from_str(&source).to_string().len(), source.len());
        assert_eq!(arena.alloc_utf16_str_rc_from_str(&source).to_string().len(), source.len());
        let wide = widestring::Utf16String::from_str(&"z".repeat(4096));
        assert_eq!(arena.alloc_utf16_str_box(&wide).to_string(), wide.to_string());

        let mut value = arena.alloc_utf16_string_with_capacity(4);
        value.push('A');
        assert_eq!(value.to_string(), "A");
        let mut fallible = arena.try_alloc_utf16_string_with_capacity(8).unwrap();
        fallible.push('B');
        assert_eq!(fallible.to_string(), "B");

        let failing = LocalArena::new_in(FailingAllocator::new(0));
        assert!(failing.try_alloc_utf16_str_rc(widestring::utf16str!("x")).is_err());
        assert!(failing.try_alloc_utf16_str_box(widestring::utf16str!("x")).is_err());
        assert!(failing.try_alloc_utf16_str_rc_from_str("x").is_err());
        assert!(failing.try_alloc_utf16_str_box_from_str("x").is_err());
        assert!(failing.try_alloc_utf16_string_with_capacity(1).is_err());
    }
}
mod local_handles_views_coverage {
    use allocator_api2::alloc::{AllocError, Allocator};
    use multitude::{LocalArena, LocalBox, LocalCow, LocalRc};
    use std::borrow::{Borrow, BorrowMut};
    use std::cmp::Ordering;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::pin::Pin;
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
}
mod multitude_arena {
    use multitude::Arena;
    use multitude_testing as common;

    const OVER_CHUNK: usize = 65_537;
    const MAX_NORMAL_ALLOC: usize = 16 * 1024;
    const PREFIX_BYTES: usize = core::mem::size_of::<usize>();
    #[cfg(miri)]
    const OVERSIZED_UTF16_LEN: usize = 2_049;
    #[cfg(not(miri))]
    const OVERSIZED_UTF16_LEN: usize = 10_000;

    fn oversized_utf16_arena() -> Arena {
        if cfg!(miri) {
            Arena::builder().max_normal_alloc(4 * 1024).build()
        } else {
            Arena::new()
        }
    }
    #[test]
    fn empty_utf16_lossy_strings_do_not_allocate() {
        let arena = Arena::builder().byte_budget(0).build();
        let little = arena.try_alloc_string_from_utf16le_lossy([]).unwrap();
        let big = arena.try_alloc_string_from_utf16be_lossy([]).unwrap();

        assert!(little.is_empty());
        assert!(big.is_empty());
    }

    mod supplemental {
        use allocator_api2::alloc::Global;
        use core::panic::{RefUnwindSafe, UnwindSafe};
        use static_assertions::assert_not_impl_any;

        fn assert_ref_unwind_safe<T: RefUnwindSafe>() {}

        #[test]
        fn utf16_string_and_drain_trait_contracts_are_feature_scoped() {
            use multitude::strings::{Utf16Drain, Utf16String};

            static_assertions::assert_not_impl_any!(Utf16Drain<'static, 'static, Global>: Send);
            static_assertions::assert_not_impl_any!(Utf16Drain<'static, 'static, Global>: Sync);
            static_assertions::assert_not_impl_any!(Utf16String<'static, Global>: Send);
            static_assertions::assert_not_impl_any!(Utf16String<'static, Global>: Sync);
            assert_ref_unwind_safe::<Utf16String<'static, Global>>();
            assert_ref_unwind_safe::<Utf16Drain<'static, 'static, Global>>();
            assert_not_impl_any!(Utf16String<'static, Global>: UnwindSafe);
            assert_not_impl_any!(Utf16Drain<'static, 'static, Global>: UnwindSafe);
        }

        #[test]
        fn utf16_fallback_allocation_failure_reaches_the_api() {
            use multitude::Arena;
            use multitude_testing::FailingAllocator;

            let arena = Arena::new_in(FailingAllocator::new(0));
            arena.alloc_utf16_string().try_into_rc_utf16_str().unwrap_err();
        }

        #[test]
        fn utf16_allocation_failure_reaches_the_api() {
            use allocator_api2::alloc::Global;
            use multitude::Arena;

            use multitude_testing::SendFailingAllocator;

            let arena = Arena::builder_in(SendFailingAllocator::new(0)).max_normal_alloc(4096).build();
            multitude::strings::Utf16String::try_from_utf16_str_in(widestring::utf16str!("x"), &arena).unwrap_err();
        }
    }
    #[test]
    fn alloc_utf16_string_with_capacity_above_chunk_units() {
        let arena = Arena::new();
        // capacity is measured in `u16` code units; OVER_CHUNK code units
        // is 131 074 bytes of buffer. The interesting property is that
        // `with_capacity` past the chunk boundary returns a usable
        // buffer of the requested capacity. We don't need to fill the
        // whole capacity — a small write at the start and another past
        // the chunk-byte boundary confirms the buffer is indexable
        // throughout. This keeps the Miri cost (which is dominated by
        // per-byte UTF-8 → UTF-16 transcoding) bounded to a tiny push.
        let mut s = arena.alloc_utf16_string_with_capacity(OVER_CHUNK);
        s.push_from_str("a");
        assert_eq!(s.len(), 1);
        assert_eq!(s.as_slice()[0], u16::from(b'a'));
    }
    #[test]
    fn alloc_utf16_string_grows_from_small_to_past_chunk_boundary() {
        let arena = Arena::new();
        let mut s = arena.alloc_utf16_string();
        // Reserve past the boundary in one call to bound the Miri workload.
        s.push_from_str("hello");
        s.reserve(OVER_CHUNK);
        assert!(s.capacity() >= 5 + OVER_CHUNK);
        s.push_from_str("y");
        assert_eq!(s.len(), 6);
        let v = s.as_slice();
        assert_eq!(v[0], u16::from(b'h'));
        assert_eq!(v[5], u16::from(b'y'));
    }
    #[test]
    fn alloc_utf16_str_arc_oversized() {
        let arena = oversized_utf16_arena();
        let s = "a".repeat(OVERSIZED_UTF16_LEN);
        let u = arena.alloc_utf16_str_arc_from_str(&s);
        assert_eq!(u.len(), OVERSIZED_UTF16_LEN);
    }
    #[test]
    fn alloc_utf16_str_box_oversized() {
        let arena = oversized_utf16_arena();
        let s = "b".repeat(OVERSIZED_UTF16_LEN);
        let u = arena.alloc_utf16_str_box_from_str(&s);
        assert_eq!(u.len(), OVERSIZED_UTF16_LEN);
    }
    #[test]
    fn box_utf16str_into_box_u16_slice_retags_without_copy() {
        use widestring::utf16str;
        let arena = Arena::new();
        let b = arena.alloc_utf16_str_box(utf16str!("hello"));
        let raw = b.as_widestring_utf16_str().as_slice().as_ptr();
        let u16box: multitude::Box<[u16]> = multitude::Box::from(b);
        assert_eq!((*u16box).as_ptr(), raw, "Box<Utf16Str> -> Box<[u16]> retag must not copy");
        assert_eq!(&*u16box, utf16str!("hello").as_slice());
    }
    #[expect(unused_imports, reason = "documentation of test target types")]
    use multitude::strings::Utf16String;
    #[test]
    #[cfg(debug_assertions)]
    fn utf16_try_push_str_at_exact_capacity_no_grow() {
        let arena = Arena::new();
        let mut s = arena.alloc_utf16_string_with_capacity(8);
        s.push_from_str("abcd");
        s.try_push_from_str("efgh").unwrap();
        assert_eq!(s.len(), 8);
    }
}
mod multitude_arena_collections {
    use allocator_api2::alloc::Allocator;
    use core::alloc::Layout;
    use core::cmp::Ordering;
    use multitude::{Arena, Cow};
    use multitude_testing as common;
    use std::sync::Arc as Shared;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    #[test]
    fn utf16_surrogate_boundaries_and_editing() {
        let arena = Arena::new();
        let units = [0xd7ff, 0xd800, 0xdc00, 0xdbff, 0xdfff, 0xe000];
        let source = widestring::Utf16Str::from_slice(&units).unwrap();
        let mut value = arena.alloc_utf16_string();
        value.push_str(source);
        assert_eq!(value.as_slice(), units);
        value.truncate(value.len());
        let mut drain = value.drain(..);
        assert_eq!(format!("{drain:?}"), "Utf16Drain { .. }");
        assert_eq!(drain.next(), Some('\u{d7ff}'));
        assert_eq!(drain.next(), Some('\u{10000}'));
        assert_eq!(drain.next_back(), Some('\u{e000}'));
        assert_eq!(drain.next_back(), Some('\u{10ffff}'));
        assert_eq!(drain.next(), None);
        assert_eq!(drain.next_back(), None);
        drop(drain);
        assert!(value.is_empty());
        value.extend(['a', '\u{10000}', '\u{10ffff}', 'z']);
        value.retain(|ch| ch != 'a');
        value.insert(0, '中');
        value.insert_utf16_str(0, widestring::utf16str!(""));
        value.push_from_str("é");
        assert_eq!(value.to_string(), "中\u{10000}\u{10ffff}zé");
        let tail = value.split_off(1);
        assert_eq!(value.to_string(), "中");
        assert_eq!(tail.to_string(), "\u{10000}\u{10ffff}zé");
        assert_eq!(
            format!("{:?}", tail.as_utf16_str()),
            format!("{:?}", widestring::utf16str!("\u{10000}\u{10ffff}zé"))
        );
        assert_eq!(tail.into_rc_utf16_str().to_string(), "\u{10000}\u{10ffff}zé");
        assert_eq!(
            arena.alloc_string_from_utf16le([0x00, 0xd8]).unwrap_err().to_string(),
            "invalid UTF-16: unpaired surrogate"
        );
    }
}
mod multitude_arena_rc {
    use core::cell::Cell;
    use core::pin::Pin;
    use multitude::{Arena, Rc};
    use std::rc::Rc as StdRc;
    #[test]
    fn rc_utf16_coverage() {
        use widestring::utf16str;

        let arena = Arena::new();
        let w = utf16str!("hello");
        let r = arena.alloc_utf16_str_rc(w);
        let _ = arena.try_alloc_utf16_str_rc(w).unwrap();
        let _ = arena.alloc_utf16_str_rc_from_str("hello");
        let _ = arena.try_alloc_utf16_str_rc_from_str("hello").unwrap();
        assert_eq!(r.as_widestring_utf16_str(), w);
        // From<Rc<Utf16Str>> for Rc<[u16]>
        let r: Rc<[u16]> = Rc::from(r);
        assert_eq!(r.len(), w.len());

        // Utf16String -> Rc<Utf16Str>
        let mut us = arena.alloc_utf16_string();
        us.push_from_str("xy");
        let _ = us.into_rc_utf16_str();
        let mut us = arena.alloc_utf16_string();
        us.push_from_str("zw");
        let _ = us.try_into_rc_utf16_str().unwrap();
        // `From<Utf16String> for Rc<Utf16Str>`.
        let mut us = arena.alloc_utf16_string();
        us.push_from_str("qr");
        let r: Rc<multitude::strings::Utf16Str> = us.into();
        assert_eq!(r.as_widestring_utf16_str(), utf16str!("qr"));
    }
}
mod send_sync {
    use allocator_api2::alloc::{Allocator, Global};
    use core::alloc::Layout;
    use core::cell::Cell;
    use core::ptr::NonNull;
    use multitude::strings::{LocalDrain, LocalString};
    use multitude::vec::{LocalDrain as LocalVecDrain, LocalIntoIter, LocalSplice, LocalVec};
    use multitude::{Alloc, Arc, Arena, Box, LocalArena, LocalBox, LocalCow, LocalRc, Rc};
    use std::thread;
    #[test]
    fn local_utf16_containers_are_thread_confined() {
        use allocator_api2::alloc::Global;
        use multitude::strings::{LocalUtf16Drain, LocalUtf16String};

        static_assertions::assert_not_impl_any!(LocalUtf16String<'static>: Send);
        static_assertions::assert_not_impl_any!(LocalUtf16String<'static>: Sync);
        static_assertions::assert_not_impl_any!(LocalUtf16Drain<'static, 'static, Global>: Send);
        static_assertions::assert_not_impl_any!(LocalUtf16Drain<'static, 'static, Global>: Sync);
    }
}
mod unwind_safe {
    use allocator_api2::alloc::{Allocator, Global};
    use core::alloc::Layout;
    use core::cell::Cell;
    use core::panic::{RefUnwindSafe, UnwindSafe};
    use core::ptr::NonNull;
    use multitude::strings::{Drain, String};
    use multitude::strings::{Utf16Drain, Utf16String};
    use multitude::vec::{Drain as VecDrain, IntoIter as VecIntoIter, Splice as VecSplice, Vec as ArenaVec};
    use multitude::{Alloc, Arc, Arena, ArenaBuilder, Box, Cow, LocalArena, LocalArenaBuilder, LocalBox, LocalCow, LocalRc, Rc};
    use std::panic::catch_unwind;
}

mod local_strings_coverage {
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
        use multitude_testing::{FailingAllocator, hash_of};
        use widestring::{Utf16Str as WideUtf16Str, utf16str};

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
            let from_boxes = <LocalUtf16String<'_> as LocalFromIteratorIn<'_, Box<str>, _>>::from_iter_in(
                [StdString::from("k").into_boxed_str()],
                &arena,
            );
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
}
