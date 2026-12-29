// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public API coverage that does not require optional features.

use std::cmp::Ordering;
use std::hash::{Hash, Hasher};
use std::sync::LazyLock;
use std::{panic, str};

use http_headers::sink::{EncodedValues, FieldSink, InsertError};
use http_headers::source::{FieldLines, FieldSource, MAX_CUSTOM_FIELD_BYTES, MAX_CUSTOM_FIELD_LINES, MAX_CUSTOM_LIST_ITEMS};
use http_headers::{DecodeError, DecodeErrorKind, Field, FieldName, FieldSensitivity, FieldValue, FieldValueRef, SingleValueField};

http_headers_simd_testing::define_test_map!();

static REQUEST_ID: LazyLock<FieldName> = LazyLock::new(|| FieldName::from_static("x-request-id"));
static EMPTY: LazyLock<FieldName> = LazyLock::new(|| FieldName::from_static("x-empty"));

#[derive(Default, Debug, Eq, PartialEq)]
struct HashWrites(Vec<u8>);

impl Hasher for HashWrites {
    fn write(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    fn finish(&self) -> u64 {
        0
    }
}

fn hash_writes(value: impl Hash) -> HashWrites {
    let mut writes = HashWrites::default();
    value.hash(&mut writes);
    writes
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct RequestId(FieldValue);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RequestIdView<'a>(FieldValueRef<'a>);

impl SingleValueField for RequestId {
    type View<'a> = RequestIdView<'a>;
    type Owned = Self;

    fn name() -> &'static FieldName {
        &REQUEST_ID
    }

    fn decode_view(value: FieldValueRef<'_>) -> Result<Self::View<'_>, DecodeError> {
        if value.as_bytes().is_empty() {
            Err(DecodeError::new(&REQUEST_ID, DecodeErrorKind::InvalidToken))
        } else {
            Ok(RequestIdView(value))
        }
    }

    fn decode_owned(value: FieldValue) -> Result<Self::Owned, DecodeError> {
        if value.as_bytes().is_empty() {
            Err(DecodeError::new(&REQUEST_ID, DecodeErrorKind::InvalidToken))
        } else {
            Ok(Self(value))
        }
    }

    fn as_field_value(value: &Self::Owned) -> &FieldValue {
        &value.0
    }

    fn into_field_value(value: Self::Owned) -> FieldValue {
        value.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct EmptyHeader;

impl Field for EmptyHeader {
    type View<'a> = Self;
    type Owned = Self;

    fn name() -> &'static FieldName {
        &EMPTY
    }

    fn view_with<S>(source: &S, _mode: http_headers::DecodeMode) -> Result<Option<Self::View<'_>>, DecodeError>
    where
        S: FieldSource + ?Sized,
    {
        Ok(source.contains(Self::name()).then_some(Self))
    }

    fn owned_with<S>(source: &S, mode: http_headers::DecodeMode) -> Result<Option<Self::Owned>, DecodeError>
    where
        S: FieldSource + ?Sized,
    {
        Self::view_with(source, mode)
    }

    fn insert<S>(sink: &mut S, _value: Self::Owned) -> Result<(), InsertError>
    where
        S: FieldSink + ?Sized,
    {
        sink.set_values(Self::name(), EncodedValues::new())
    }
}

#[test]
fn encoded_values_support_collection_iteration() {
    let mut encoded: EncodedValues = [FieldValue::from_static("first"), FieldValue::from_static("second")]
        .into_iter()
        .collect();

    assert_eq!((&encoded).into_iter().len(), 2);
    for value in &mut encoded {
        value.set_sensitivity(FieldSensitivity::Sensitive);
    }
    assert!(encoded.iter().all(FieldValue::is_sensitive));
    assert_eq!(encoded.into_iter().len(), 2);
}

#[test]
fn core_types_work_without_any_header_family_features() {
    let mut map = TestMap::default();
    let name = FieldName::from_static("x-core-check");
    let mut value = FieldValue::from_static("core-value");
    value.set_sensitivity(FieldSensitivity::Sensitive);
    map.set_values(&FieldName::ContentType, EncodedValues::single(value))
        .expect("sink accepts value");
    let lines = map.lines(&FieldName::ContentType).expect("lines present");
    let line = lines.repeated().next().expect("one line");
    assert_eq!(line.as_bytes(), b"core-value");
    assert_eq!(
        lines.comma_items().collect::<Result<Vec<_>, _>>().unwrap(),
        [b"core-value".as_slice()]
    );
    assert!(line.is_sensitive());
    assert_eq!(name.as_str(), "x-core-check");
    assert!(!FieldValue::from_str("\n").expect_err("newline is invalid").to_string().is_empty());
}

#[test]
fn core_api_examples_compile() {
    let error = DecodeError::new(&FieldName::ContentType, DecodeErrorKind::InvalidSyntax);
    assert_eq!(error.header().as_str(), "content-type");
}

#[test]
fn published_source_limits_have_stable_values() {
    assert_eq!(MAX_CUSTOM_FIELD_BYTES, 65_536);
    assert_eq!(MAX_CUSTOM_FIELD_LINES, 128);
    assert_eq!(MAX_CUSTOM_LIST_ITEMS, 1_024);
}

#[test]
fn constructed_and_parsed_custom_names_are_one_value() {
    let constructed = FieldName::from_static("x-trace-id");
    let parsed = FieldName::try_from_bytes(b"X-Trace-Id").expect("valid name");

    assert_eq!(constructed, parsed);
    assert_eq!(parsed.as_bytes(), b"x-trace-id");
    assert_eq!(format!("{parsed}"), "x-trace-id");
    assert_eq!(parsed.index(), None);
}

#[test]
fn every_known_name_indexes_its_own_slot() {
    for (index, name) in FieldName::ALL_KNOWN.iter().enumerate() {
        assert_eq!(name.index(), Some(index));
        assert_eq!(FieldName::try_from_bytes(name.as_str().as_bytes()).expect("a valid name"), *name);
    }
}

#[test]
fn delimited_items_cross_lines_and_preserve_quoted_commas() {
    let stored = [FieldValue::from_static("a, \"b,c\""), FieldValue::from_static("d")];
    let values = FieldLines::from_slice(&REQUEST_ID, &stored).expect("stored lines are present");
    let items: Result<Vec<Vec<u8>>, _> = values.comma_items().map(|item| item.map(<[u8]>::to_vec)).collect();
    assert_eq!(items, Ok(vec![b"a".to_vec(), b"\"b,c\"".to_vec(), b"d".to_vec()]));
}

#[test]
fn values_can_be_reiterated_without_collecting() {
    let stored = [FieldValue::from_static("a"), FieldValue::from_static("b")];
    let values = FieldLines::from_slice(&REQUEST_ID, &stored).expect("stored lines are present");
    assert_eq!(values.repeated().count(), 2);
    assert_eq!(values.repeated().count(), 2);
}

#[test]
fn comma_items_ignore_empty_members() {
    let stored = [FieldValue::from_static(",, a,"), FieldValue::from_static(" , b ,,")];
    let values = FieldLines::from_slice(&REQUEST_ID, &stored).expect("stored lines are present");
    let items: Result<Vec<Vec<u8>>, _> = values.comma_items().map(|item| item.map(<[u8]>::to_vec)).collect();
    assert_eq!(items, Ok(vec![b"a".to_vec(), b"b".to_vec()]));
}

#[test]
fn constructors_distinguish_absence_from_an_empty_field_line() {
    assert!(FieldLines::from_slice(&REQUEST_ID, &[]).is_none());
    let single = FieldLines::single(&REQUEST_ID, b"a");
    assert_eq!(single.len(), 1);
    assert_eq!(single.repeated().count(), 1);

    let empty_line = FieldLines::single(&REQUEST_ID, b"");
    assert_eq!(empty_line.len(), 1);
    assert_eq!(empty_line.repeated().count(), 1);
}

#[test]
fn debug_does_not_expose_field_values() {
    let stored = [FieldValue::from_static("secret")];
    let values = FieldLines::from_slice(&REQUEST_ID, &stored).expect("stored lines are present");
    let debug = format!("{values:?}");
    assert!(!debug.contains("secret"));
    assert!(debug.contains("line_count"));

    let debug = format!("{:?}", values.comma_items());
    assert!(!debug.contains("secret"));
}

#[test]
fn custom_single_value_header_uses_all_map_operations() {
    let mut map = TestMap::default();
    RequestId::insert(&mut map, RequestId(FieldValue::from_static("abc-123"))).expect("header map has capacity");

    assert!(map.contains(&REQUEST_ID));
    assert_eq!(
        RequestId::view(&map).expect("valid request ID").expect("request ID present").0,
        "abc-123"
    );
    assert_eq!(RequestId::owned(&map), Ok(Some(RequestId(FieldValue::from_static("abc-123")))));

    RequestId::remove(&mut map);
    assert!(!map.contains(&REQUEST_ID));
}

#[test]
fn typed_custom_name_finds_an_owned_runtime_name() {
    let mut map = TestMap::default();
    map.0.insert(
        FieldName::try_from_bytes(b"X-Request-Id").expect("valid runtime name"),
        vec![FieldValue::from_static("from-wire")],
    );

    assert_eq!(
        RequestId::view(&map).expect("valid request ID").expect("request ID present").0,
        "from-wire"
    );
    assert_eq!(map.0.keys().next().expect("stored runtime name").as_str(), "x-request-id");
}

#[test]
fn source_presence_distinguishes_an_empty_field_line_from_absence() {
    let mut map = TestMap::default();
    assert!(map.lines(&FieldName::UserAgent).is_none());

    map.0.insert(FieldName::UserAgent, vec![FieldValue::from_static("")]);
    let values = map.lines(&FieldName::UserAgent).expect("zero-length field line is present");
    assert_eq!(values.len(), 1);
    assert_eq!(values.exactly_one().expect("one field line").as_bytes(), b"");
}

#[test]
fn duplicate_single_value_is_an_error() {
    let mut map = TestMap::default();
    map.0
        .entry((*REQUEST_ID).clone())
        .or_default()
        .extend([FieldValue::from_static("first"), FieldValue::from_static("second")]);

    let error = RequestId::view(&map).expect_err("duplicates must fail");
    assert_eq!(error.kind(), DecodeErrorKind::UnexpectedMultipleValues);
}

#[test]
fn empty_encoding_removes_a_stale_value() {
    let mut map = TestMap::default();
    map.0.insert(EMPTY.clone(), vec![FieldValue::from_static("stale")]);
    EmptyHeader::insert(&mut map, EmptyHeader).expect("header map has capacity");
    assert!(!map.contains(&EMPTY));
}

#[test]
fn forwarded_source_contains_uses_the_underlying_override() {
    struct ContainsOnly;
    impl FieldSource for ContainsOnly {
        fn lines(&self, _name: &'static FieldName) -> Option<FieldLines<'_>> {
            None
        }
        fn contains(&self, name: &'static FieldName) -> bool {
            name == &FieldName::Vary
        }
    }
    assert!(<&ContainsOnly as FieldSource>::contains(&&ContainsOnly, &FieldName::Vary));
    assert!(!<&ContainsOnly as FieldSource>::contains(&&ContainsOnly, &FieldName::Allow));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "the 64-KiB public length contract is covered natively and by cargo careful; compact custom names retain conversion coverage under Miri"
)]
fn field_names_respect_the_http_length_limit() {
    const MAX: usize = (1 << 16) - 1;
    static OVER_LONG: [u8; MAX + 1] = [b'a'; MAX + 1];

    FieldName::try_from_bytes(vec![b'a'; MAX + 1]).expect_err("an over-long name is rejected");
    let over_long = str::from_utf8(&OVER_LONG).unwrap();
    panic::catch_unwind(|| FieldName::from_static(over_long)).unwrap_err();

    let longest = FieldName::try_from_bytes(vec![b'a'; MAX]).expect("the longest name is valid");
    assert_eq!(longest.as_str().len(), MAX);
}

#[test]
fn field_name_recognition_only_uses_same_length_candidates() {
    for name in FieldName::ALL_KNOWN {
        let mut shorter = name.as_str().as_bytes().to_vec();
        let _removed = shorter.pop();
        let mut longer = name.as_str().as_bytes().to_vec();
        longer.push(b'x');

        for altered in [shorter, longer] {
            let parsed = FieldName::try_from_bytes(&altered).expect("still a token");
            assert_ne!(parsed, *name);
        }
    }

    assert_eq!(FieldName::try_from_bytes(b"a").expect("valid").index(), None);
    let over_long = vec![b'a'; 64];
    assert_eq!(FieldName::try_from_bytes(&over_long).expect("valid").index(), None);
}

struct ObservedValues<'a> {
    values: std::vec::IntoIter<FieldValue>,
    hints: &'a std::cell::RefCell<Vec<usize>>,
    consumed: usize,
}

impl Iterator for ObservedValues<'_> {
    type Item = FieldValue;

    fn next(&mut self) -> Option<Self::Item> {
        let value = self.values.next()?;
        self.consumed += 1;
        Some(value)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.hints.borrow_mut().push(self.consumed);
        self.values.size_hint()
    }
}

#[test]
fn encoded_values_consume_the_inline_first_item_before_reserving_the_remainder() {
    let hints = std::cell::RefCell::new(Vec::new());
    let iterator = ObservedValues {
        values: ["first", "second", "third"].map(FieldValue::from_static).to_vec().into_iter(),
        hints: &hints,
        consumed: 0,
    };
    let mut values = EncodedValues::new();
    values.extend(iterator);
    assert_eq!(hints.borrow().first(), Some(&1));
    assert_eq!(
        values.iter().map(FieldValue::as_bytes).collect::<Vec<_>>(),
        [b"first".as_slice(), b"second", b"third"]
    );
}

#[test]
fn string_left_equality_rejects_different_field_values() {
    let value = FieldValue::from_static("actual");
    let view = value.as_field_value_ref();
    assert!(!<str as PartialEq<FieldValue>>::eq("different", &value));
    assert!(!<&str as PartialEq<FieldValue>>::eq(&"different", &value));
    assert!(!<str as PartialEq<FieldValueRef<'_>>>::eq("different", &view));
    assert!(!<&str as PartialEq<FieldValueRef<'_>>>::eq(&"different", &view));
    assert!(!FieldValue::from_owner(bytes::Bytes::from_static(b"owned")).unwrap().is_sensitive());
}

#[test]
fn encoded_values_push_keeps_vec_backed_values_before_the_new_one() {
    let mut values = EncodedValues::from_vec(vec![FieldValue::from_static("first"), FieldValue::from_static("second")]);
    values.push(FieldValue::from_static("third"));
    assert_eq!(
        values.iter().map(FieldValue::as_bytes).collect::<Vec<_>>(),
        [b"first".as_slice(), b"second", b"third"]
    );
}

#[test]
fn names_and_values_have_distinct_equality_order_and_hashes() {
    for name in FieldName::ALL_KNOWN {
        let parsed = FieldName::try_from_bytes(name.as_bytes()).unwrap();
        assert_eq!(parsed, *name);
        assert_eq!(parsed.index(), name.index());
        assert_eq!(
            FieldName::try_from_bytes(name.as_str().to_ascii_uppercase().as_bytes()).unwrap(),
            *name
        );
        assert_eq!(name.as_str(), name.to_string());
    }
    for length in [1, 8, 63, 64, 65, 127, 128, 129, 255] {
        let text = format!("X{}", "a".repeat(length));
        let name = FieldName::try_from_bytes(text.as_bytes()).unwrap();
        assert_eq!(name.as_str(), text.to_ascii_lowercase());
        assert_ne!(name, "unrelated");
        assert!(!<FieldName as PartialEq<str>>::eq(&name, "unrelated"));
        assert!(!<str as PartialEq<FieldName>>::eq("unrelated", &name));
        let mut expected = HashWrites::default();
        text.len().hash(&mut expected);
        for byte in text.bytes() {
            byte.to_ascii_lowercase().hash(&mut expected);
        }
        assert_eq!(hash_writes(&name), expected);
    }
    for length in [0, 1, 63, 64, 65, 128] {
        let bytes = vec![b'a'; length];
        let owned = FieldValue::try_from(bytes.clone()).unwrap();
        let view = FieldValueRef::new(&bytes);
        let other = FieldValue::from_static("z");
        assert_eq!(owned.len(), length);
        assert_eq!(owned.as_bytes(), bytes);
        assert_eq!(owned, view);
        assert_ne!(owned, other);
        assert_ne!(view, other.as_field_value_ref());
        assert_ne!(owned, other.as_field_value_ref());
        assert_ne!(view, other);
        assert_ne!(other.as_field_value_ref(), owned);
        assert_ne!(other, view);
        assert_eq!(owned.cmp(&owned), Ordering::Equal);
        assert_eq!(view.cmp(&view), Ordering::Equal);
        assert_eq!(owned.cmp(&other), Ordering::Less);
        assert_eq!(other.cmp(&owned), Ordering::Greater);
        assert_eq!(view.cmp(&other.as_field_value_ref()), Ordering::Less);
        assert_eq!(other.as_field_value_ref().cmp(&view), Ordering::Greater);
        assert_eq!(hash_writes(&owned), hash_writes(bytes.as_slice()));
        assert_eq!(hash_writes(view), hash_writes(bytes.as_slice()));
        assert!(!owned.is_sensitive());
    }
}

#[test]
fn encoded_values_extend_empty_and_nonempty_and_hash_contents() {
    for count in 0..=5 {
        let expected: Vec<_> = (0..count).map(|index| FieldValue::from_str(index.to_string()).unwrap()).collect();
        let mut values = EncodedValues::new();
        values.extend(expected.clone());
        assert_eq!(values.len(), count);
        assert_eq!(values.iter().cloned().collect::<Vec<_>>(), expected);
        let mut manual = HashWrites::default();
        count.hash(&mut manual);
        for value in &expected {
            value.hash(&mut manual);
        }
        assert_eq!(hash_writes(&values), manual);
        let mut extended = values.clone();
        extended.extend([FieldValue::from_static("z")]);
        assert_ne!(extended, values);
        assert_eq!(extended.cmp(&extended), Ordering::Equal);
        assert_eq!(extended.cmp(&values), Ordering::Greater);
        assert_eq!(extended.into_iter().count(), count + 1);
    }
    let value = FieldValue::from_static("retained");
    assert_eq!(EncodedValues::from(value.clone()).iter().next(), Some(&value));
    let mut pushed = EncodedValues::new();
    pushed.push(FieldValue::from_static("first"));
    pushed.extend([FieldValue::from_static("second")]);
    assert_eq!(
        pushed.iter().map(FieldValue::as_bytes).collect::<Vec<_>>(),
        [b"first".as_slice(), b"second"]
    );
}

#[test]
fn custom_field_names_are_lowercase_across_normalization_storage_boundaries() {
    for wire in ["FRESHNAME".to_owned(), "x-fresh-name".to_owned(), "X".repeat(64), "X".repeat(65)] {
        let name = FieldName::try_from_bytes(&wire).unwrap();
        assert_eq!(name.as_str(), wire.to_ascii_lowercase());
        assert_eq!(name.as_bytes(), wire.to_ascii_lowercase().as_bytes());
    }
}
