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

mod local_serde_coverage {
    use allocator_api2::alloc::{AllocError, Allocator};
    use core::alloc::Layout;
    use core::cell::{Cell, RefCell};
    use core::cmp::Reverse;
    use core::fmt;
    use core::marker::PhantomData;
    use core::ptr::NonNull;
    use multitude::de::__local_private::LocalTaggedContent;
    use multitude::de::*;
    use multitude::strings::{LocalUtf16String, Utf16Str};
    use multitude::vec::LocalVec;
    use multitude::{Arena, Box as ArenaBox, LocalArena, LocalBox, LocalCow, LocalRc};
    use multitude_testing::FailingAllocator;
    use serde::Deserialize;
    use serde::de::value::Error as ValueError;
    use serde::de::value::*;
    use serde::de::{DeserializeSeed, Deserializer, EnumAccess, IgnoredAny, MapAccess, SeqAccess, VariantAccess, Visitor};
    use std::alloc::{GlobalAlloc, Layout as StdLayout, System as StdSystem};
    use std::collections::{BTreeMap, BTreeSet};
    use std::rc::Rc;
    #[test]
    fn local_utf16_adapters_cover_all_string_callbacks() {
        let arena = LocalArena::new();
        for wide in [
            LocalUtf16String::deserialize_in(&arena, BorrowedStrDeserializer::<ValueError>::new("wide")).unwrap(),
            LocalUtf16String::deserialize_in(&arena, StrDeserializer::<ValueError>::new("wide")).unwrap(),
            LocalUtf16String::deserialize_in(&arena, StringDeserializer::<ValueError>::new("wide".to_owned())).unwrap(),
        ] {
            assert_eq!(wide.as_utf16_str(), widestring::utf16str!("wide"));
        }
        for boxed in [
            LocalBox::<Utf16Str>::deserialize_in(&arena, BorrowedStrDeserializer::<ValueError>::new("boxed")).unwrap(),
            LocalBox::<Utf16Str>::deserialize_in(&arena, StrDeserializer::<ValueError>::new("boxed")).unwrap(),
            LocalBox::<Utf16Str>::deserialize_in(&arena, StringDeserializer::<ValueError>::new("boxed".to_owned())).unwrap(),
        ] {
            assert_eq!(boxed.as_widestring_utf16_str(), widestring::utf16str!("boxed"));
        }
        for shared in [
            LocalRc::<Utf16Str>::deserialize_in(&arena, BorrowedStrDeserializer::<ValueError>::new("shared")).unwrap(),
            LocalRc::<Utf16Str>::deserialize_in(&arena, StrDeserializer::<ValueError>::new("shared")).unwrap(),
            LocalRc::<Utf16Str>::deserialize_in(&arena, StringDeserializer::<ValueError>::new("shared".to_owned())).unwrap(),
        ] {
            assert_eq!(shared.as_widestring_utf16_str(), widestring::utf16str!("shared"));
        }
        let boxed = LocalBox::<Utf16Str>::deserialize_in(&arena, StringDeserializer::<ValueError>::new("boxed".to_owned())).unwrap();
        let shared = LocalRc::<Utf16Str>::deserialize_in(&arena, StringDeserializer::<ValueError>::new("shared".to_owned())).unwrap();
        assert!(serde_json::to_string(&boxed).unwrap().contains("boxed"));
        assert!(serde_json::to_string(&shared).unwrap().contains("shared"));
        assert!(LocalUtf16String::deserialize_in(&arena, BoolDeserializer::<ValueError>::new(true)).is_err());
        assert!(LocalBox::<Utf16Str>::deserialize_in(&arena, BoolDeserializer::<ValueError>::new(true)).is_err());
        assert!(LocalRc::<Utf16Str>::deserialize_in(&arena, BoolDeserializer::<ValueError>::new(true)).is_err());

        let failing = LocalArena::new_in(FailingAllocator::new(0));
        assert!(LocalUtf16String::deserialize_in(&failing, StringDeserializer::<ValueError>::new("wide".to_owned())).is_err());
        assert!(LocalBox::<Utf16Str, _>::deserialize_in(&failing, StringDeserializer::<ValueError>::new("boxed".to_owned())).is_err());
        assert!(LocalRc::<Utf16Str, _>::deserialize_in(&failing, StringDeserializer::<ValueError>::new("shared".to_owned())).is_err());
    }
}

mod local_strings_serde_coverage {
    use multitude::LocalArena;
    use widestring::utf16str;

    #[test]
    fn local_utf16_string_serializes_as_json_text() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_utf16_string();
        text.push_str(utf16str!("serde 🦀"));
        assert_eq!(serde_json::to_string(&text).unwrap(), r#""serde 🦀""#);
    }
}
