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
    clippy::too_many_lines,
    clippy::type_complexity,
    clippy::undocumented_unsafe_blocks,
    reason = "moved integration-test fixtures preserve focused setup"
)]
use multitude_testing as common;
mod local_serde_coverage {
    use core::alloc::Layout;
    use core::cell::{Cell, RefCell};
    use core::cmp::Reverse;
    use core::fmt;
    use core::marker::PhantomData;
    use core::ptr::NonNull;
    use std::alloc::{GlobalAlloc, Layout as StdLayout, System as StdSystem};
    use std::collections::{BTreeMap, BTreeSet};
    use std::rc::Rc;

    use allocator_api2::alloc::{AllocError, Allocator};
    use multitude::de::__local_private::LocalTaggedContent;
    use multitude::de::*;
    use multitude::vec::LocalVec;
    use multitude::{Arena, Box as ArenaBox, LocalArena, LocalBox, LocalCow, LocalRc};
    use multitude_testing::FailingAllocator;
    use serde::Deserialize;
    use serde::de::value::*;
    use serde::de::{DeserializeSeed, Deserializer, EnumAccess, IgnoredAny, MapAccess, SeqAccess, VariantAccess, Visitor};

    fn unlimited() -> DeserializationLimits {
        DeserializationLimits::unlimited()
    }

    #[test]
    fn local_core_container_impls_decode_all_tuple_arities_arrays_and_wrappers() {
        let arena = LocalArena::new();

        macro_rules! tuple {
            ($ty:ty, $json:literal) => {
                let _ = arena.deserialize_json::<$ty, _>($json).unwrap();
                let _: $ty = serde_json::from_str($json).unwrap();
            };
        }

        tuple!((u8,), "[1]");
        tuple!((u8, u8), "[1,2]");
        tuple!((u8, u8, u8), "[1,2,3]");
        tuple!((u8, u8, u8, u8), "[1,2,3,4]");
        tuple!((u8, u8, u8, u8, u8), "[1,2,3,4,5]");
        tuple!((u8, u8, u8, u8, u8, u8), "[1,2,3,4,5,6]");
        tuple!((u8, u8, u8, u8, u8, u8, u8), "[1,2,3,4,5,6,7]");
        tuple!((u8, u8, u8, u8, u8, u8, u8, u8), "[1,2,3,4,5,6,7,8]");
        tuple!((u8, u8, u8, u8, u8, u8, u8, u8, u8), "[1,2,3,4,5,6,7,8,9]");
        tuple!((u8, u8, u8, u8, u8, u8, u8, u8, u8, u8), "[1,2,3,4,5,6,7,8,9,10]");
        tuple!((u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8), "[1,2,3,4,5,6,7,8,9,10,11]");
        tuple!((u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8), "[1,2,3,4,5,6,7,8,9,10,11,12]");
        tuple!(
            (u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8),
            "[1,2,3,4,5,6,7,8,9,10,11,12,13]"
        );
        tuple!(
            (u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8),
            "[1,2,3,4,5,6,7,8,9,10,11,12,13,14]"
        );
        tuple!(
            (u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8),
            "[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]"
        );
        tuple!(
            (u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8),
            "[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16]"
        );

        let missing = arena.deserialize_json::<(u8, u8), _>("[1]").unwrap_err();
        assert!(missing.to_string().contains("tuple"));
        assert!(arena.deserialize_json::<[u8; 0], _>("[]").unwrap().is_empty());
        assert_eq!(arena.deserialize_json::<[u8; 3], _>("[1,2,3]").unwrap(), [1, 2, 3]);
        let short = arena.deserialize_json::<[u8; 2], _>("[1]").unwrap_err();
        assert!(short.to_string().contains("array of length 2"));
        let overlong = arena.deserialize_json::<[u8; 2], _>("[1,2,3]").unwrap_err();
        assert!(overlong.to_string().contains("invalid length 3"));
        assert!(arena.deserialize_json::<[u8; 2], _>("[1,false]").is_err());
        assert!(arena.deserialize_json::<[u8; 1], _>("[false]").is_err());

        assert_eq!(arena.deserialize_json::<Vec<u8>, _>("[1,2,3]").unwrap(), vec![1, 2, 3]);
        assert_eq!(arena.deserialize_json::<Cell<u8>, _>("4").unwrap().get(), 4);
        assert_eq!(arena.deserialize_json::<RefCell<u8>, _>("5").unwrap(), RefCell::new(5));
        assert_eq!(arena.deserialize_json::<Reverse<u8>, _>("6").unwrap(), Reverse(6));
        assert_eq!(arena.deserialize_json::<PhantomData<u8>, _>("null").unwrap(), PhantomData);

        let map = arena.deserialize_json::<BTreeMap<&str, u8>, _>(r#"{"b":2,"a":1}"#).unwrap();
        assert_eq!(map, BTreeMap::from([("a", 1), ("b", 2)]));
        let set = arena.deserialize_json::<BTreeSet<u8>, _>("[3,1,3]").unwrap();
        assert_eq!(set, BTreeSet::from([1, 3]));
    }
    #[test]
    fn local_derive_custom_decoders_and_untagged_fallback_preserve_payload() {
        fn decode_plus_one<'de, D>(deserializer: D) -> Result<u8, D::Error>
        where
            D: Deserializer<'de>,
        {
            Ok(u8::deserialize(deserializer)? + 1)
        }

        fn decode_plus_two_in<'de, A, D>(_: &'de LocalArena<A>, deserializer: D) -> Result<u8, D::Error>
        where
            A: Allocator + Clone,
            D: Deserializer<'de>,
        {
            Ok(u8::deserialize(deserializer)? + 2)
        }

        fn consume_then_reject<'de, D>(deserializer: D) -> Result<u8, D::Error>
        where
            D: Deserializer<'de>,
        {
            _ = <IgnoredAny as Deserialize>::deserialize(deserializer)?;
            Err(serde::de::Error::custom("first variant rejected"))
        }

        #[derive(Debug, PartialEq, LocalDeserializeIn)]
        struct CustomFields {
            #[serde(deserialize_with = "decode_plus_one")]
            first: u8,
            #[multitude(deserialize_with = "decode_plus_two_in")]
            second: u8,
            ordinary: u8,
        }

        #[derive(Debug, PartialEq, LocalDeserializeIn)]
        #[serde(untagged)]
        enum Fallback {
            Rejected {
                #[serde(deserialize_with = "consume_then_reject")]
                value: u8,
            },
            Accepted {
                value: u8,
            },
        }

        let arena = LocalArena::new();
        let custom = arena
            .deserialize_json::<CustomFields, _>(r#"{"first":4,"second":5,"ordinary":6}"#)
            .unwrap();
        assert_eq!(
            custom,
            CustomFields {
                first: 5,
                second: 7,
                ordinary: 6,
            }
        );

        let fallback = arena.deserialize_json::<Fallback, _>(r#"{"value":7}"#).unwrap();
        assert_eq!(fallback, Fallback::Accepted { value: 7 });
    }
    #[test]
    fn local_tagged_json_map_keys_support_newtype_option_and_enum_wrappers() {
        #[derive(Debug, PartialEq, Eq, PartialOrd, Ord, LocalDeserializeIn)]
        struct Key(u32);

        #[derive(Debug, PartialEq, Eq, PartialOrd, Ord, LocalDeserializeIn)]
        enum KeyKind {
            Alpha,
            Beta,
        }

        #[derive(Debug, PartialEq, LocalDeserializeIn)]
        #[serde(tag = "kind")]
        enum Tagged {
            Newtypes { entries: BTreeMap<Key, u8> },
            Enums { entries: BTreeMap<KeyKind, u8> },
        }

        #[derive(Debug, PartialEq, LocalDeserializeIn)]
        #[serde(untagged)]
        enum Untagged {
            Nested { entries: BTreeMap<Option<Key>, u8> },
        }

        let arena = LocalArena::new();
        let tagged = arena
            .deserialize_json::<Tagged, _>(r#"{"kind":"Newtypes","entries":{"1":2}}"#)
            .unwrap();
        assert_eq!(
            tagged,
            Tagged::Newtypes {
                entries: BTreeMap::from([(Key(1), 2)])
            }
        );

        let tagged = arena
            .deserialize_json::<Tagged, _>(r#"{"kind":"Enums","entries":{"Alpha":3}}"#)
            .unwrap();
        assert_eq!(
            tagged,
            Tagged::Enums {
                entries: BTreeMap::from([(KeyKind::Alpha, 3)])
            }
        );

        let untagged = arena.deserialize_json::<Untagged, _>(r#"{"entries":{"5":6}}"#).unwrap();
        assert_eq!(
            untagged,
            Untagged::Nested {
                entries: BTreeMap::from([(Some(Key(5)), 6)])
            }
        );
    }
    #[test]
    fn local_internally_tagged_newtype_with_only_skipped_field_decodes_as_unit() {
        fn skipped_default() -> u8 {
            7
        }

        #[derive(Debug, PartialEq, LocalDeserializeIn)]
        #[serde(tag = "kind")]
        enum Tagged {
            Default(#[serde(skip)] u8),
            Custom(#[serde(skip, default = "skipped_default")] u8),
            Value { value: u8 },
        }

        let arena = LocalArena::new();
        assert_eq!(
            arena.deserialize_json::<Tagged, _>(r#"{"kind":"Default"}"#).unwrap(),
            Tagged::Default(0)
        );
        assert_eq!(
            arena.deserialize_json::<Tagged, _>(r#"{"kind":"Custom"}"#).unwrap(),
            Tagged::Custom(7)
        );
    }
    #[test]
    fn local_internally_tagged_skipped_newtype_honors_deny_unknown_fields() {
        #[derive(Debug, PartialEq, LocalDeserializeIn)]
        #[serde(tag = "kind", deny_unknown_fields)]
        enum Tagged {
            Skipped(#[serde(skip)] u8),
            Value { value: u8 },
        }

        let arena = LocalArena::new();
        assert_eq!(
            arena.deserialize_json::<Tagged, _>(r#"{"kind":"Skipped"}"#).unwrap(),
            Tagged::Skipped(0)
        );
        assert!(arena.deserialize_json::<Tagged, _>(r#"{"kind":"Skipped","extra":1}"#).is_err());
    }
    #[test]
    fn local_tagged_enum_replays_unit_and_sequence_payloads() {
        #[derive(Debug, PartialEq, LocalDeserializeIn)]
        #[serde(tag = "kind", content = "data")]
        enum Adjacent {
            Skipped(#[serde(skip)] u8),
            Record { enabled: bool },
        }

        #[derive(Debug, PartialEq, LocalDeserializeIn)]
        #[serde(untagged)]
        enum Untagged {
            Skipped(#[serde(skip)] u8),
            Value { value: bool },
        }

        let arena = LocalArena::new();
        assert_eq!(
            arena.deserialize_json::<Adjacent, _>(r#"{"kind":"Skipped"}"#).unwrap(),
            Adjacent::Skipped(0)
        );
        assert_eq!(
            arena.deserialize_json::<Adjacent, _>(r#"{"kind":"Record","data":[true]}"#).unwrap(),
            Adjacent::Record { enabled: true }
        );
        assert_eq!(arena.deserialize_json::<Untagged, _>("null").unwrap(), Untagged::Skipped(0));
    }
    #[test]
    fn local_json_helpers_cover_roots_limits_streaming_allocations_and_errors() {
        let arena = LocalArena::new();
        let value: u64 = arena.deserialize_json("1").unwrap();
        let allocated = arena.deserialize_json_alloc::<u64, _>("2").unwrap();
        assert_eq!((value, *allocated), (1, 2));
        let value: u64 = arena.deserialize_json_with_limits("3", unlimited()).unwrap();
        let allocated = arena.deserialize_json_alloc_with_limits::<u64, _>("4", unlimited()).unwrap();
        assert_eq!((value, *allocated), (3, 4));
        assert!(arena.deserialize_json::<u64, _>("1 trailing").is_err());
        assert!(arena.deserialize_json_alloc::<u64, _>("1 trailing").is_err());
        assert!(arena.deserialize_json_alloc::<u64, _>("true").is_err());
        assert!(arena.deserialize_json_with_limits::<u64, _>("1 trailing", unlimited()).is_err());
        assert!(
            arena
                .deserialize_json_alloc_with_limits::<u64, _>("1 trailing", unlimited())
                .is_err()
        );
        assert!(arena.deserialize_json_alloc_with_limits::<u64, _>("true", unlimited()).is_err());
        assert!(
            arena
                .deserialize_json_with_limits::<LocalBox<[u8]>, _>("[1,2]", DeserializationLimits::unlimited().with_max_sequence_len(1))
                .is_err()
        );

        let failing = LocalArena::new_in(FailingAllocator::new(0));
        assert!(failing.deserialize_json_alloc::<u64, _>("1").is_err());
        assert!(failing.deserialize_json_alloc_with_limits::<u64, _>("1", unlimited()).is_err());

        let mut visited = Vec::new();
        arena.deserialize_json_each("[1,2,3]", |value: u64| visited.push(value)).unwrap();
        assert_eq!(visited, [1, 2, 3]);
        assert!(
            arena
                .deserialize_json_each("1", |_: u64| {})
                .unwrap_err()
                .to_string()
                .contains("sequence")
        );
        assert!(arena.deserialize_json_each("[1] trailing", |_: u64| {}).is_err());
        assert!(
            arena
                .deserialize_json_each_with_limits("[1] trailing", unlimited(), |_: u64| {})
                .is_err()
        );

        visited.clear();
        assert!(
            arena
                .deserialize_json_each_with_limits(
                    "[1,2,3]",
                    DeserializationLimits::unlimited().with_max_sequence_len(2),
                    |value: u64| visited.push(value)
                )
                .is_err()
        );
        assert_eq!(visited, [1, 2]);

        let error = arena
            .try_deserialize_json_each("[1,2,malformed]", |value: u64| {
                visited.push(value);
                if value == 2 { Err("stop") } else { Ok(()) }
            })
            .unwrap_err();
        assert!(matches!(error, JsonEachError::Callback("stop")));
        arena.try_deserialize_json_each("[1]", |_: u64| Result::<(), &str>::Ok(())).unwrap();
        let error = arena
            .try_deserialize_json_each("1", |_: u64| Result::<(), &str>::Ok(()))
            .unwrap_err();
        assert!(error.to_string().contains("sequence"));
        assert!(
            arena
                .try_deserialize_json_each("[1] trailing", |_: u64| Result::<(), &str>::Ok(()))
                .is_err()
        );

        let error = arena
            .try_deserialize_json_each_with_limits(
                "[1,2,3]",
                DeserializationLimits::unlimited().with_max_sequence_len(2),
                |value: u64| -> Result<(), &'static str> {
                    visited.push(value);
                    if value == 2 { Err("limited stop") } else { Ok(()) }
                },
            )
            .unwrap_err();
        assert!(matches!(error, JsonEachError::Callback("limited stop")));
        assert!(
            arena
                .try_deserialize_json_each_with_limits("[1,2,3]", DeserializationLimits::unlimited().with_max_sequence_len(1), |_: u64| {
                    Result::<(), &str>::Ok(())
                })
                .is_err()
        );
        assert!(
            arena
                .try_deserialize_json_each_with_limits("[1] trailing", unlimited(), |_: u64| Result::<(), &str>::Ok(()))
                .is_err()
        );

        let mut values = arena.alloc_vec_with_capacity::<u64>(4);
        let pointer = values.as_ptr();
        values.deserialize_json_reusing("[4,5]").unwrap();
        assert_eq!(values.as_ptr(), pointer);
        assert!(values.deserialize_json_reusing("[1] trailing").is_err());
        assert_eq!(values.as_slice(), &[1]);
        assert!(values.deserialize_json_reusing("[1,false]").is_err());
        assert_eq!(values.as_slice(), &[1]);
        let error = values
            .deserialize_json_reusing_with_limits("[1,2,3]", DeserializationLimits::unlimited().with_max_sequence_len(2))
            .unwrap_err();
        assert!(error.is_limit_exceeded());
        assert_eq!(values.as_slice(), &[1, 2]);
        assert!(values.deserialize_json_reusing_with_limits("[1] trailing", unlimited()).is_err());
    }
    #[test]
    fn local_root_helpers_report_inner_errors_and_keep_deserializer_lifetimes_usable() {
        let arena = LocalArena::new();
        let mut input = serde_json::Deserializer::from_str(r#""text""#);
        let error = arena.deserialize::<u64, _>(&mut input).unwrap_err();
        assert!(error.to_string().contains("u64"));
        let mut input = serde_json::Deserializer::from_str("1");
        let allocated = arena.deserialize_alloc::<u64, _>(&mut input).unwrap();
        assert_eq!(*allocated, 1);
        let mut input = serde_json::Deserializer::from_str("2");
        let value = arena.deserialize_with_limits::<u64, _>(&mut input, unlimited()).unwrap();
        assert_eq!(value, 2);
        let mut input = serde_json::Deserializer::from_str("3");
        let allocated = arena.deserialize_alloc_with_limits::<u64, _>(&mut input, unlimited()).unwrap();
        assert_eq!(*allocated, 3);

        let json_alloc = {
            let input = String::from("4");
            arena.deserialize_json_alloc::<u64, _>(&input).unwrap()
        };
        let limited_json_alloc = {
            let input = String::from("5");
            arena.deserialize_json_alloc_with_limits::<u64, _>(&input, unlimited()).unwrap()
        };
        let seed_alloc = {
            let input = String::from("6");
            let mut deserializer = serde_json::Deserializer::from_str(&input);
            arena.deserialize_alloc::<u64, _>(&mut deserializer).unwrap()
        };
        let limited_seed_alloc = {
            let input = String::from("7");
            let mut deserializer = serde_json::Deserializer::from_str(&input);
            arena
                .deserialize_alloc_with_limits::<u64, _>(&mut deserializer, unlimited())
                .unwrap()
        };
        assert_eq!((*json_alloc, *limited_json_alloc, *seed_alloc, *limited_seed_alloc), (4, 5, 6, 7));

        let failing = LocalArena::new_in(FailingAllocator::new(0));
        let mut input = serde_json::Deserializer::from_str("4");
        assert!(failing.deserialize_alloc::<u64, _>(&mut input).is_err());
        let mut input = serde_json::Deserializer::from_str("5");
        assert!(failing.deserialize_alloc_with_limits::<u64, _>(&mut input, unlimited()).is_err());
    }
}
mod multitude_serialization {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use allocator_api2::alloc::Allocator;
    use multitude::de::*;
    use multitude::{Arc, Arena, Box, Cow, Rc};
    use multitude_testing::FailingAllocator;
    use serde::Deserialize as _;
    use serde::de::value::*;
    use serde::de::{DeserializeSeed as _, Deserializer, EnumAccess, IntoDeserializer, VariantAccess, Visitor};
    #[test]
    fn deserialize_json_each_streams_borrowed_raw_values_without_materializing_them() {
        let arena = Arena::new();
        let input = r#"[{"id":1,"payload":"discard\u0020me"},{"id":2,"payload":"retain"}]"#;
        let mut values = std::vec::Vec::new();

        arena
            .deserialize_json_each(input, |value: &serde_json::value::RawValue| values.push(value.get()))
            .unwrap();

        assert_eq!(
            values,
            [r#"{"id":1,"payload":"discard\u0020me"}"#, r#"{"id":2,"payload":"retain"}"#]
        );
        let input_range = input.as_bytes().as_ptr_range();
        assert!(values.iter().all(|value| input_range.contains(&value.as_ptr())));
    }
    #[test]
    fn deserialization_limits_apply_to_ignored_unknown_fields() {
        #[derive(Debug, DeserializeIn)]
        #[expect(dead_code, reason = "deserialization is expected to fail while skipping the unknown field")]
        struct KnownField {
            kept: u64,
        }

        let arena = Arena::new();
        let limits = DeserializationLimits::unlimited().with_max_sequence_len(0);
        let error = arena
            .deserialize_json_with_limits::<Box<KnownField>, _>(r#"{"kept":1,"ignored":[2]}"#, limits)
            .unwrap_err();

        assert!(error.to_string().contains("sequence length limit"));
    }
    #[test]
    fn json_convenience_apis_reject_trailing_input() {
        let arena = Arena::new();
        let value: Box<Box<str>> = arena.deserialize_json(br#""value""#).unwrap();
        assert_eq!(value.as_str(), "value");

        let result: serde_json::Result<Box<Box<str>>> = arena.deserialize_json(br#""value" null"#);
        let error = result.unwrap_err();
        assert!(error.to_string().contains("trailing characters"));

        let local = arena.deserialize_json_alloc::<Box<str>, _>(br#""local""#).unwrap();
        assert_eq!(local.as_str(), "local");

        let result = arena.deserialize_json_alloc::<Box<str>, _>(br#""local" null"#);
        assert!(result.unwrap_err().to_string().contains("trailing characters"));

        let local = arena
            .deserialize_json_alloc_with_limits::<Box<str>, _>(br#""limited""#, DeserializationLimits::unlimited())
            .unwrap();
        assert_eq!(local.as_str(), "limited");

        let limits = DeserializationLimits::unlimited().with_max_string_len(4);
        let result = arena.deserialize_json_alloc_with_limits::<Box<str>, _>(br#""oversized""#, limits);
        let exceeded = result.unwrap_err().limit_exceeded().unwrap();
        assert_eq!(exceeded.resource(), DeserializationResource::StringLength);
        assert_eq!(exceeded.limit(), 4);
    }
    #[test]
    fn arena_bump_json_apis_reject_trailing_input_before_root_allocation() {
        let arena = Arena::new_in(FailingAllocator::new(0));

        let error = arena.deserialize_json_alloc::<u64, _>("42 false").unwrap_err();
        assert!(error.to_string().contains("trailing characters"));

        let error = arena
            .deserialize_json_alloc_with_limits::<u64, _>("42 false", DeserializationLimits::unlimited())
            .unwrap_err();
        assert!(!error.is_limit_exceeded());
        assert!(error.as_json_error().to_string().contains("trailing characters"));
    }
    #[test]
    fn fixed_json_values_round_trip_into_arena_storage() {
        for input in ["", "fixed", "quoted: \"value\"", "snowman: ☃"] {
            let encoded = serde_json::to_vec(input).unwrap();
            let arena = Arena::new();
            let value: Box<Box<str>> = arena.deserialize_json(&encoded).unwrap();
            assert_eq!(value.as_str(), input);
        }
    }

    #[test]
    fn fixed_malformed_bytes_preserve_dynamic_value_errors() {
        for input in [&b"{"[..], &b"[1,"[..], &b"\"unterminated"[..], &b"\xff"[..]] {
            let arena = Arena::new();
            let mut deserializer = serde_json::Deserializer::from_slice(input);
            _ = <Value as DeserializeIn<'_, _>>::deserialize_in(&arena, &mut deserializer).unwrap_err();
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "Bolero reads and writes corpus files, which Miri isolation blocks; native campaigns and fixed JSON round-trip tests cover this target"
    )]
    fn arbitrary_json_strings_round_trip_into_arena_storage() {
        bolero::check!()
            .with_type::<std::string::String>()
            .for_each(|input: &std::string::String| {
                let encoded = serde_json::to_vec(input).unwrap();
                let arena = Arena::new();
                let value: Box<Box<str>> = arena.deserialize_json(&encoded).unwrap();
                assert_eq!(value.as_str(), input);
            });
    }
    #[test]
    #[cfg_attr(
        miri,
        ignore = "Bolero reads and writes corpus files, which Miri isolation blocks; native campaigns and fixed malformed-byte tests cover this target"
    )]
    fn arbitrary_input_does_not_break_dynamic_value_invariants() {
        bolero::check!()
            .with_type::<std::vec::Vec<u8>>()
            .for_each(|input: &std::vec::Vec<u8>| {
                let arena = Arena::new();
                let mut deserializer = serde_json::Deserializer::from_slice(input);
                let _ = <Value as DeserializeIn<'_, _>>::deserialize_in(&arena, &mut deserializer);
            });
    }
}
mod serde {
    use multitude::Arena;
    use multitude_testing as common;
    mod local_serde {
        include!("serde/local_serde.rs");
    }
}
