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

mod local_serde {
    use allocator_api2::alloc::Allocator;
    use bolero::TypeGenerator;
    use core::fmt;
    use multitude::de::{DeserializationLimits, JsonEachError, LocalDeserializeIn};
    use multitude::strings::LocalString;
    use multitude::strings::{LocalUtf16String, Utf16Str};
    use multitude::vec::LocalVec;
    use multitude::{LocalArena, LocalBox, LocalCow, LocalRc};
    use serde::Deserializer;
    use serde::de::value::{BorrowedStrDeserializer, Error, U64Deserializer};
    use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};
    use std::collections::BTreeMap;
    #[test]
    fn local_utf16_deserializes_from_json() {
        let arena = LocalArena::new();
        let wide: LocalUtf16String<'_> = arena.deserialize_json(r#""wide""#).unwrap();
        assert_eq!(wide.as_utf16_str(), widestring::utf16str!("wide"));
    }
    #[test]
    fn escaped_utf16_strings_deserialize_into_local_arena_storage() {
        let arena = LocalArena::new();
        let input = r#""hello\nworld""#;
        let string: LocalUtf16String<'_> = arena.deserialize_json(input).unwrap();
        let boxed: LocalBox<Utf16Str> = arena.deserialize_json(input).unwrap();
        let shared: LocalRc<Utf16Str> = arena.deserialize_json(input).unwrap();

        let expected = widestring::utf16str!("hello\nworld");
        assert_eq!(string.as_utf16_str(), expected);
        assert_eq!(boxed.as_widestring_utf16_str(), expected);
        assert_eq!(shared.as_widestring_utf16_str(), expected);
    }
}
