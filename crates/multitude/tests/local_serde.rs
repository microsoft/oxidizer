// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(clippy::unwrap_used, reason = "test code")]
#![allow(clippy::items_after_statements, reason = "test-local types keep scenarios together")]

//! Public behavior tests for local arena-aware Serde.

use multitude::de::{DeserializationLimits, LocalDeserializeIn};
use multitude::{LocalArena, LocalBox, LocalCow, LocalRc};
#[derive(Debug, PartialEq, LocalDeserializeIn)]
struct Record<T> {
    #[serde(rename = "renamed")]
    value: T,
    #[serde(default)]
    count: u64,
    #[multitude(via_serde)]
    ordinary: String,
}

#[derive(Debug, PartialEq, LocalDeserializeIn)]
struct Borrowed<'a> {
    value: LocalCow<'a, str>,
}

#[derive(Debug, PartialEq, LocalDeserializeIn)]
enum Shape {
    Unit,
    Tuple(u64, LocalBox<str>),
    Struct { values: LocalRc<[u64]> },
}

#[derive(Debug, PartialEq, serde::Deserialize, LocalDeserializeIn)]
#[serde(tag = "kind")]
enum InternallyTagged {
    Unit,
    Text {
        #[multitude(via_serde)]
        text: String,
    },
    Values {
        values: Vec<u64>,
    },
}

#[derive(Debug, PartialEq, serde::Deserialize, LocalDeserializeIn)]
#[serde(tag = "kind", content = "data")]
enum AdjacentlyTagged {
    Unit,
    Number(u64),
    Record { enabled: bool },
}

#[derive(Debug, PartialEq, serde::Deserialize, LocalDeserializeIn)]
#[serde(untagged)]
enum Untagged {
    Number(u64),
    Text(#[multitude(via_serde)] String),
}

#[derive(Debug, PartialEq, serde::Deserialize, LocalDeserializeIn)]
#[serde(untagged)]
enum TaggedSequence {
    Pair(u32, u32),
    Triple(u32, u32, u32),
}

#[derive(Debug, PartialEq, serde::Deserialize, LocalDeserializeIn)]
enum NestedEnum {
    Value(u32),
}

#[derive(Debug, PartialEq, serde::Deserialize, LocalDeserializeIn)]
struct Newtype(u32);

#[derive(Debug, PartialEq, serde::Deserialize, LocalDeserializeIn)]
#[serde(tag = "kind")]
enum TaggedReplay {
    Optional { value: Option<u32> },
    Nested { value: NestedEnum },
    Newtype { value: Newtype },
}

#[test]
fn derive_covers_structs_generics_lifetimes_attributes_and_defaults() {
    let arena = LocalArena::new();
    let record: Record<LocalBox<str>> = arena.deserialize_json(r#"{"renamed":"local","ordinary":"std"}"#).unwrap();
    assert_eq!(&*record.value, "local");
    assert_eq!(record.count, 0);
    assert_eq!(record.ordinary, "std");

    let borrowed: Borrowed<'_> = arena.deserialize_json(r#"{"value":"borrowed"}"#).unwrap();
    assert!(borrowed.value.is_borrowed());
    let owned: Borrowed<'_> = arena.deserialize_json(r#"{"value":"escaped\u0020text"}"#).unwrap();
    assert!(owned.value.is_owned());
}

#[test]
fn derive_covers_all_enum_shapes() {
    let arena = LocalArena::new();
    assert_eq!(arena.deserialize_json::<Shape, _>(r#""Unit""#).unwrap(), Shape::Unit);
    assert!(matches!(
        arena.deserialize_json::<Shape, _>(r#"{"Tuple":[4,"four"]}"#).unwrap(),
        Shape::Tuple(4, text) if text.as_str() == "four"
    ));
    assert!(matches!(
        arena.deserialize_json::<Shape, _>(r#"{"Struct":{"values":[1,2]}}"#).unwrap(),
        Shape::Struct { values } if *values == [1, 2]
    ));

    assert!(matches!(
        arena.deserialize_json::<InternallyTagged, _>(r#"{"kind":"Text","text":"hi"}"#).unwrap(),
        InternallyTagged::Text { text } if text == "hi"
    ));
    assert_eq!(
        arena
            .deserialize_json::<AdjacentlyTagged, _>(r#"{"kind":"Number","data":8}"#)
            .unwrap(),
        AdjacentlyTagged::Number(8)
    );
    assert!(matches!(
        arena.deserialize_json::<Untagged, _>(r#""loose""#).unwrap(),
        Untagged::Text(text) if text == "loose"
    ));
}

#[test]
fn tagged_replay_handles_complete_serde_forms() {
    let arena = LocalArena::new();

    assert_eq!(
        arena.deserialize_json::<TaggedSequence, _>("[1,2,3]").unwrap(),
        TaggedSequence::Triple(1, 2, 3)
    );
    assert_eq!(
        arena
            .deserialize_json::<TaggedReplay, _>(r#"{"kind":"Optional","value":null}"#)
            .unwrap(),
        TaggedReplay::Optional { value: None }
    );
    assert_eq!(
        arena
            .deserialize_json::<TaggedReplay, _>(r#"{"kind":"Nested","value":{"Value":7}}"#)
            .unwrap(),
        TaggedReplay::Nested {
            value: NestedEnum::Value(7)
        }
    );
    assert_eq!(
        arena
            .deserialize_json::<TaggedReplay, _>(r#"{"kind":"Newtype","value":9}"#)
            .unwrap(),
        TaggedReplay::Newtype { value: Newtype(9) }
    );
}

#[test]
fn local_deserialize_in_covers_standard_containers_and_root_forms() {
    let arena = LocalArena::new();
    let primitive: u64 = arena.deserialize_json("42").unwrap();
    let strings: LocalBox<[LocalBox<str>]> = arena.deserialize_json(r#"["a","b"]"#).unwrap();
    let shared: LocalRc<LocalBox<str>> = arena.deserialize_json(r#""nested""#).unwrap();
    let values: multitude::vec::LocalVec<'_, u64> = arena.deserialize_json("[1,2,3]").unwrap();
    let text: multitude::strings::LocalString<'_> = arena.deserialize_json(r#""text""#).unwrap();
    let cow: LocalCow<'_, str> = arena.deserialize_json(r#""cow""#).unwrap();
    let wide: multitude::strings::LocalUtf16String<'_> = arena.deserialize_json(r#""wide""#).unwrap();
    let allocated = arena.deserialize_json_alloc::<u64, _>("9").unwrap();

    assert_eq!(primitive, 42);
    assert_eq!(strings.iter().map(multitude::LocalBox::as_str).collect::<Vec<_>>(), ["a", "b"]);
    assert_eq!(shared.as_str(), "nested");
    assert_eq!(values.as_slice(), &[1, 2, 3]);
    assert_eq!(text.as_str(), "text");
    assert_eq!(&*cow, "cow");
    assert_eq!(wide.as_utf16_str(), widestring::utf16str!("wide"));
    assert_eq!(*allocated, 9);
}

#[test]
fn json_helpers_enforce_limits_reuse_storage_and_stream_values() {
    let arena = LocalArena::new();
    let limits = DeserializationLimits::unlimited().with_max_sequence_len(2);
    let error = arena
        .deserialize_json_with_limits::<LocalBox<[u64]>, _>("[1,2,3]", limits)
        .err()
        .unwrap();
    assert!(error.limit_exceeded().is_some());

    let mut values = arena.alloc_vec_with_capacity::<u64>(4);
    values.deserialize_json_reusing("[4,5]").unwrap();
    assert_eq!(values.as_slice(), &[4, 5]);
    values.deserialize_json_reusing("[6]").unwrap();
    assert_eq!(values.as_slice(), &[6]);
    drop(values);

    let mut text = arena.alloc_string_with_capacity(8);
    let mut deserializer = serde_json::Deserializer::from_str(r#""reused""#);
    text.deserialize_reusing(&mut deserializer).unwrap();
    deserializer.end().unwrap();
    assert_eq!(text.as_str(), "reused");
    drop(text);

    let mut sum = 0;
    arena.deserialize_json_each("[1,2,3]", |value: u64| sum += value).unwrap();
    assert_eq!(sum, 6);
    let result = arena.try_deserialize_json_each("[1,2,3]", |value: u64| if value == 2 { Err("stop") } else { Ok(()) });
    assert!(result.is_err());
}

#[test]
fn local_deserialize_in_accepts_non_send_allocator() {
    let allocator = multitude_testing::FailingAllocator::new(8);
    let arena = LocalArena::new_in(allocator);
    let value: Record<LocalBox<str, multitude_testing::FailingAllocator>> =
        arena.deserialize_json(r#"{"renamed":"thread-affine","ordinary":"std"}"#).unwrap();
    assert_eq!(value.value.as_str(), "thread-affine");
}

#[test]
fn custom_multitude_deserializer_receives_the_local_arena() {
    fn adjusted<'de, A, D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<u64, D::Error>
    where
        A: allocator_api2::alloc::Allocator + Clone,
        D: serde::Deserializer<'de>,
    {
        let value = u64::deserialize_in(arena, deserializer)?;
        Ok(value + 1)
    }

    #[derive(LocalDeserializeIn)]
    struct Custom {
        #[multitude(deserialize_with = "adjusted")]
        value: u64,
    }

    let arena = LocalArena::new();
    let value: Custom = arena.deserialize_json(r#"{"value":4}"#).unwrap();
    assert_eq!(value.value, 5);
}

#[test]
fn tagged_enum_fields_use_the_local_arena_deserializer() {
    fn adjusted<'de, A, D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<usize, D::Error>
    where
        A: allocator_api2::alloc::Allocator + Clone,
        D: serde::Deserializer<'de>,
    {
        let value = LocalBox::<str, A>::deserialize_in(arena, deserializer)?;
        Ok(value.len())
    }

    #[derive(Debug, PartialEq, LocalDeserializeIn)]
    #[serde(tag = "kind")]
    enum Tagged {
        Value {
            #[multitude(deserialize_with = "adjusted")]
            length: usize,
        },
    }

    let arena = LocalArena::new();
    let value: Tagged = arena.deserialize_json(r#"{"kind":"Value","length":"field"}"#).unwrap();
    assert_eq!(value, Tagged::Value { length: 5 });
}

#[test]
fn escaped_utf16_strings_deserialize_into_local_arena_storage() {
    let arena = LocalArena::new();
    let input = r#""hello\nworld""#;
    let string: multitude::strings::LocalUtf16String<'_> = arena.deserialize_json(input).unwrap();
    let boxed: LocalBox<multitude::strings::Utf16Str> = arena.deserialize_json(input).unwrap();
    let shared: LocalRc<multitude::strings::Utf16Str> = arena.deserialize_json(input).unwrap();

    let expected = widestring::utf16str!("hello\nworld");
    assert_eq!(string.as_utf16_str(), expected);
    assert_eq!(boxed.as_widestring_utf16_str(), expected);
    assert_eq!(shared.as_widestring_utf16_str(), expected);
}

#[test]
fn local_byte_cow_round_trips_through_json_sequence() {
    let arena = LocalArena::new();
    let owned = arena.try_alloc_slice_copy_box([1_u8, 2, 255]).unwrap();
    let value = LocalCow::Owned(owned);
    let json = serde_json::to_string(&value).unwrap();
    let decoded: LocalCow<'_, [u8]> = arena.deserialize_json(&json).unwrap();
    assert_eq!(&*decoded, &[1, 2, 255]);
    assert!(decoded.is_owned());
}

#[test]
fn format_independent_seed_uses_local_arena() {
    let arena = LocalArena::new();
    let mut input = serde_json::Deserializer::from_str(r#"{"renamed":"seed","ordinary":""}"#);
    let value: Record<LocalBox<str>> = Record::deserialize_in(&arena, &mut input).unwrap();
    assert_eq!(value.value.as_str(), "seed");
}
