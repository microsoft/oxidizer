// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(clippy::unwrap_used, reason = "test code")]
#![allow(clippy::items_after_statements, reason = "test-local types keep scenarios together")]

//! Public behavior tests for local arena-aware Serde.

use core::fmt;

use allocator_api2::alloc::Allocator;
use bolero::TypeGenerator;
use multitude::de::{DeserializationLimits, JsonEachError, LocalDeserializeIn};
use multitude::strings::{LocalString, LocalUtf16String, Utf16Str};
use multitude::vec::LocalVec;
use multitude::{LocalArena, LocalBox, LocalCow, LocalRc};
use serde::Deserializer;
use serde::de::{IgnoredAny, MapAccess, Visitor};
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
/// Exercises sequence-form tagged payloads whose tuple lengths determine the selected variant.
enum TaggedSequence {
    Pair(u32, u32),
    Triple(u32, u32, u32),
}

#[derive(Debug, PartialEq, serde::Deserialize, LocalDeserializeIn)]
#[serde(untagged)]
/// Exercises tuple defaults after replay receives fewer fields than the struct declares.
enum DefaultedTuple {
    Pair(u32, #[serde(default)] u32),
}

#[derive(Debug, PartialEq, serde::Deserialize, LocalDeserializeIn)]
#[serde(tag = "kind", content = "data")]
/// Distinguishes an absent adjacent payload from an explicit JSON null during replay.
enum MissingContent {
    Maybe(Option<u32>),
    Unit,
    Wrapped(()),
}

#[derive(Debug, PartialEq, serde::Deserialize, LocalDeserializeIn)]
#[serde(rename = "RenamedAdjacent", tag = "kind", content = "data")]
enum RenamedAdjacent {
    Value(u32),
}

#[derive(Clone, Copy, Debug, TypeGenerator)]
enum ReplayField {
    Kind(u8),
    Number(u8),
    Record(bool),
    Null,
    Unknown,
}

#[derive(Clone, Debug, TypeGenerator)]
enum GeneratedReplay {
    Map(Vec<ReplayField>),
    Sequence(u8, Vec<u8>),
}

impl GeneratedReplay {
    fn json(&self) -> String {
        match self {
            Self::Map(fields) => {
                let fields = fields
                    .iter()
                    .take(8)
                    .map(|field| match field {
                        ReplayField::Kind(value) => {
                            let name = ["Unit", "Number", "Record"][usize::from(*value) % 3];
                            format!(r#""kind":"{name}""#)
                        }
                        ReplayField::Number(value) => format!(r#""data":{value}"#),
                        ReplayField::Record(value) => format!(r#""data":{{"enabled":{value}}}"#),
                        ReplayField::Null => r#""data":null"#.to_owned(),
                        ReplayField::Unknown => r#""unknown":true"#.to_owned(),
                    })
                    .collect::<Vec<_>>();
                format!("{{{}}}", fields.join(","))
            }
            Self::Sequence(tag, values) => {
                let tag = ["Unit", "Number", "Record"][usize::from(*tag) % 3];
                let payload = values.iter().take(4).map(u8::to_string).collect::<Vec<_>>();
                let mut items = vec![format!(r#""{tag}""#)];
                items.extend(payload);
                format!("[{}]", items.join(","))
            }
        }
    }
}

/// Captures one map entry and intentionally leaves later entries unread.
#[derive(Debug, PartialEq)]
struct FirstMapEntry(u32);

impl<'de> serde::Deserialize<'de> for FirstMapEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct FirstMapEntryVisitor;

        impl<'de> Visitor<'de> for FirstMapEntryVisitor {
            type Value = FirstMapEntry;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a map with at least one entry")
            }

            fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                let Some((_, value)) = map.next_entry::<IgnoredAny, u32>()? else {
                    return Err(serde::de::Error::custom("expected at least one map entry"));
                };
                Ok(FirstMapEntry(value))
            }
        }

        deserializer.deserialize_any(FirstMapEntryVisitor)
    }
}

#[derive(Debug, PartialEq, serde::Deserialize, LocalDeserializeIn)]
#[serde(tag = "kind")]
enum TaggedUnreadMap {
    Entry {
        #[multitude(via_serde)]
        value: FirstMapEntry,
    },
}

#[derive(Debug, PartialEq, serde::Deserialize, LocalDeserializeIn)]
#[serde(untagged)]
enum UntaggedUnreadMap {
    Entry {
        #[multitude(via_serde)]
        value: FirstMapEntry,
    },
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
fn tagged_enums_replay_sequence_representations_like_serde() {
    let arena = LocalArena::new();

    let input = r#"["Number",8]"#;
    let expected: AdjacentlyTagged = serde_json::from_str(input).unwrap();
    let actual = arena.deserialize_json::<AdjacentlyTagged, _>(input).unwrap();
    assert_eq!(actual, expected);

    let input = r#"["Unit",null]"#;
    let expected: AdjacentlyTagged = serde_json::from_str(input).unwrap();
    let actual = arena.deserialize_json::<AdjacentlyTagged, _>(input).unwrap();
    assert_eq!(actual, expected);
    serde_json::from_str::<AdjacentlyTagged>(r#"["Unit"]"#).unwrap_err();
    arena.deserialize_json::<AdjacentlyTagged, _>(r#"["Unit"]"#).unwrap_err();

    for input in [r#"["Text","hello"]"#, r#"["Unit"]"#] {
        let expected: InternallyTagged = serde_json::from_str(input).unwrap();
        let actual = arena.deserialize_json::<InternallyTagged, _>(input).unwrap();
        assert_eq!(actual, expected);
    }
}

#[test]
fn internally_tagged_unit_sequences_reject_trailing_elements_like_serde() {
    let arena = LocalArena::new();
    let input = r#"["Unit",123]"#;

    serde_json::from_str::<InternallyTagged>(input).unwrap_err();
    arena.deserialize_json::<InternallyTagged, _>(input).unwrap_err();
}

#[test]
fn untagged_replay_supports_defaulted_short_tuples_and_rejects_trailing_items() {
    let arena = LocalArena::new();

    let expected: DefaultedTuple = serde_json::from_str("[7]").unwrap();
    let actual = arena.deserialize_json::<DefaultedTuple, _>("[7]").unwrap();
    assert_eq!(actual, expected);

    serde_json::from_str::<DefaultedTuple>("[7,8,9]").unwrap_err();
    arena.deserialize_json::<DefaultedTuple, _>("[7,8,9]").unwrap_err();
}

#[test]
fn tagged_replay_rejects_unconsumed_map_entries_like_serde() {
    let arena = LocalArena::new();
    let input = r#"{"kind":"Entry","value":{"first":1,"extra":2}}"#;

    serde_json::from_str::<TaggedUnreadMap>(input).unwrap_err();
    arena.deserialize_json::<TaggedUnreadMap, _>(input).unwrap_err();
}

#[test]
fn untagged_replay_rejects_unconsumed_map_entries_like_serde() {
    let arena = LocalArena::new();
    let input = r#"{"value":{"first":1,"extra":2}}"#;

    serde_json::from_str::<UntaggedUnreadMap>(input).unwrap_err();
    arena.deserialize_json::<UntaggedUnreadMap, _>(input).unwrap_err();
}

#[test]
fn adjacent_content_distinguishes_missing_from_null_like_serde() {
    let arena = LocalArena::new();

    let maybe_input = r#"{"kind":"Maybe"}"#;
    let expected: MissingContent = serde_json::from_str(maybe_input).unwrap();
    let actual = arena.deserialize_json::<MissingContent, _>(maybe_input).unwrap();
    assert_eq!(actual, expected);

    let unit_input = r#"{"kind":"Unit"}"#;
    let expected: MissingContent = serde_json::from_str(unit_input).unwrap();
    let actual = arena.deserialize_json::<MissingContent, _>(unit_input).unwrap();
    assert_eq!(actual, expected);

    let wrapped_input = r#"{"kind":"Wrapped","data":null}"#;
    let expected: MissingContent = serde_json::from_str(wrapped_input).unwrap();
    let actual = arena.deserialize_json::<MissingContent, _>(wrapped_input).unwrap();
    assert_eq!(actual, expected);

    let missing_input = r#"{"kind":"Wrapped"}"#;
    serde_json::from_str::<MissingContent>(missing_input).unwrap_err();
    arena.deserialize_json::<MissingContent, _>(missing_input).unwrap_err();
}

#[test]
fn renamed_adjacent_container_deserializes_like_serde() {
    let arena = LocalArena::new();
    let input = r#"{"kind":"Value","data":7}"#;

    let expected: RenamedAdjacent = serde_json::from_str(input).unwrap();
    let actual = arena.deserialize_json::<RenamedAdjacent, _>(input).unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn local_deserialize_in_covers_standard_containers_and_root_forms() {
    let arena = LocalArena::new();
    let primitive: u64 = arena.deserialize_json("42").unwrap();
    let strings: LocalBox<[LocalBox<str>]> = arena.deserialize_json(r#"["a","b"]"#).unwrap();
    let shared: LocalRc<LocalBox<str>> = arena.deserialize_json(r#""nested""#).unwrap();
    let values: LocalVec<'_, u64> = arena.deserialize_json("[1,2,3]").unwrap();
    let text: LocalString<'_> = arena.deserialize_json(r#""text""#).unwrap();
    let cow: LocalCow<'_, str> = arena.deserialize_json(r#""cow""#).unwrap();
    let wide: LocalUtf16String<'_> = arena.deserialize_json(r#""wide""#).unwrap();
    let allocated = arena.deserialize_json_alloc::<u64, _>("9").unwrap();

    assert_eq!(primitive, 42);
    assert_eq!(strings.iter().map(LocalBox::as_str).collect::<Vec<_>>(), ["a", "b"]);
    assert_eq!(shared.as_str(), "nested");
    assert_eq!(values.as_slice(), &[1, 2, 3]);
    assert_eq!(text.as_str(), "text");
    assert_eq!(&*cow, "cow");
    assert_eq!(wide.as_utf16_str(), widestring::utf16str!("wide"));
    assert_eq!(*allocated, 9);
}

#[test]
fn json_helpers_enforce_limits_and_reuse_fitting_storage() {
    let arena = LocalArena::new();
    let limits = DeserializationLimits::unlimited().with_max_sequence_len(2);
    let error = arena
        .deserialize_json_with_limits::<LocalBox<[u64]>, _>("[1,2,3]", limits)
        .err()
        .unwrap();
    assert!(error.limit_exceeded().is_some());

    let mut values = arena.alloc_vec_with_capacity::<u64>(4);
    let values_pointer = values.as_ptr();
    values.deserialize_json_reusing("[4,5]").unwrap();
    assert_eq!(values.as_slice(), &[4, 5]);
    assert_eq!(values.as_ptr(), values_pointer);
    values.deserialize_json_reusing("[6]").unwrap();
    assert_eq!(values.as_slice(), &[6]);
    assert_eq!(values.as_ptr(), values_pointer);
    drop(values);

    let mut text = arena.alloc_string_with_capacity(8);
    let text_pointer = text.as_ptr();
    let mut deserializer = serde_json::Deserializer::from_str(r#""reused""#);
    text.deserialize_reusing(&mut deserializer).unwrap();
    deserializer.end().unwrap();
    assert_eq!(text.as_str(), "reused");
    assert_eq!(text.as_ptr(), text_pointer);
    drop(text);
}

#[test]
fn json_streaming_sums_values() {
    let arena = LocalArena::new();
    let mut sum = 0;
    arena.deserialize_json_each("[1,2,3]", |value: u64| sum += value).unwrap();
    assert_eq!(sum, 6);
}

#[test]
fn fallible_json_streaming_stops_and_preserves_the_callback_error() {
    let arena = LocalArena::new();
    let mut visited = Vec::new();
    let result = arena.try_deserialize_json_each("[1,2,malformed", |value: u64| {
        visited.push(value);
        if value == 2 { Err("stop") } else { Ok(()) }
    });

    assert_eq!(visited, [1, 2]);
    assert!(matches!(result, Err(JsonEachError::Callback("stop"))));
}

#[test]
fn generated_tagged_replay_matches_standard_serde() {
    bolero::check!()
        .with_type::<Vec<GeneratedReplay>>()
        .for_each(|cases: &Vec<GeneratedReplay>| {
            for case in cases.iter().take(16) {
                let input = case.json();
                let expected = serde_json::from_str::<AdjacentlyTagged>(&input);
                let arena = LocalArena::new();
                let actual = arena.deserialize_json::<AdjacentlyTagged, _>(&input);

                match (expected, actual) {
                    (Ok(expected), Ok(actual)) => assert_eq!(actual, expected),
                    (Err(_), Err(_)) => {}
                    (expected, actual) => {
                        panic!("local replay disagreed with serde for {input}: {expected:?} != {actual:?}")
                    }
                }
            }
        });
}

#[test]
fn custom_multitude_deserializer_receives_the_local_arena() {
    fn adjusted<'de, A, D>(arena: &'de LocalArena<A>, deserializer: D) -> Result<u64, D::Error>
    where
        A: Allocator + Clone,
        D: Deserializer<'de>,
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
        A: Allocator + Clone,
        D: Deserializer<'de>,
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
    let string: LocalUtf16String<'_> = arena.deserialize_json(input).unwrap();
    let boxed: LocalBox<Utf16Str> = arena.deserialize_json(input).unwrap();
    let shared: LocalRc<Utf16Str> = arena.deserialize_json(input).unwrap();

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
fn deserialize_in_uses_a_caller_provided_deserializer_and_local_arena() {
    let arena = LocalArena::new();
    let mut input = serde_json::Deserializer::from_str(r#"{"renamed":"seed","ordinary":""}"#);
    let value: Record<LocalBox<str>> = Record::deserialize_in(&arena, &mut input).unwrap();
    assert_eq!(value.value.as_str(), "seed");
}
