// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Content-Type equality and hashing independent of construction and metadata.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};

use http_headers::headers::{ContentType, ContentTypeOwned};
use http_headers::sink::{EncodedValues, FieldSink};
use http_headers::{Field, FieldSensitivity, FieldValue};

http_headers_simd_testing::define_test_map!();

const COMMON: [(&str, &str); 6] = [
    ("application", "json"),
    ("application", "octet-stream"),
    ("text", "html"),
    ("text", "plain"),
    ("text", "css"),
    ("application", "javascript"),
];

fn fingerprint(value: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

#[expect(clippy::unwrap_used, reason = "test failures provide sufficient context")]
fn round_trip_field<H: Field>(wire: &str)
where
    H::Owned: Clone + PartialEq + std::fmt::Debug,
{
    let mut source = TestMap::default();
    source
        .set_values(H::name(), EncodedValues::single(FieldValue::from_str(wire).unwrap()))
        .unwrap();
    assert!(H::view(&source).unwrap().is_some());
    let owned = H::owned(&source).unwrap().unwrap();
    let mut sink = TestMap::default();
    H::insert(&mut sink, owned.clone()).unwrap();
    assert!(H::view(&sink).unwrap().is_some());
    assert_eq!(H::owned(&sink).unwrap().unwrap(), owned);
    assert_eq!(
        sink.0.get(H::name()).unwrap().iter().map(FieldValue::as_bytes).collect::<Vec<_>>(),
        [wire.as_bytes()]
    );
    H::remove(&mut sink);
    assert!(H::view(&sink).unwrap().is_none());
}

#[test]
fn content_type_family_round_trips_at_runtime() {
    round_trip_field::<ContentType>("application/json; charset=utf-8");
}

#[test]
fn every_common_constructor_matches_raw_parsing_reconstruction_and_hash_set_lookup() {
    for (type_, subtype) in COMMON {
        let wire = format!("{type_}/{subtype}");
        let field = FieldValue::from_str(&wire).unwrap();
        let constructed = ContentTypeOwned::new(type_, subtype).unwrap();
        let mut map = TestMap::default();
        ContentType::insert(&mut map, constructed.clone()).unwrap();
        let mut values = HashSet::from([constructed.clone()]);
        for candidate in [
            ContentTypeOwned::try_from(wire.as_str()).unwrap(),
            ContentTypeOwned::try_from(wire.clone()).unwrap(),
            ContentTypeOwned::try_from(field.clone()).unwrap(),
            ContentTypeOwned::try_from(constructed.clone().into_field_value()).unwrap(),
            ContentType::owned(&map).unwrap().unwrap(),
        ] {
            assert_eq!(candidate, constructed);
            assert_eq!(candidate.type_().unwrap(), type_);
            assert_eq!(candidate.subtype().unwrap(), subtype);
            assert_eq!(candidate.parameters().count(), 0);
            assert_eq!(candidate.clone().into_field_value(), field);
            assert_eq!(fingerprint(&candidate), fingerprint(&constructed));
            assert_eq!(fingerprint(&candidate), fingerprint(&field));
            assert!(values.contains(&candidate));
            assert!(!values.insert(candidate));
        }
        assert_eq!(values.len(), 1);
    }
}

#[test]
fn json_convenience_constructors_have_the_same_wire_identity() {
    let constructed = ContentTypeOwned::new("application", "json").unwrap();
    for value in [ContentTypeOwned::json(), ContentType::json()] {
        assert_eq!(value, constructed);
        assert_eq!(fingerprint(&value), fingerprint(&constructed));
        assert_eq!(value.into_field_value().as_bytes(), b"application/json");
    }
}

#[test]
fn content_type_identity_ignores_sensitivity_without_discarding_the_marker() {
    for (type_, subtype) in COMMON {
        let constructed = ContentTypeOwned::new(type_, subtype).unwrap();
        let sensitive_field = constructed.clone().into_field_value().with_sensitivity(FieldSensitivity::Sensitive);
        let sensitive = ContentTypeOwned::try_from(sensitive_field.clone()).unwrap();
        assert_eq!(sensitive, constructed);
        assert_eq!(fingerprint(&sensitive), fingerprint(&constructed));
        assert_eq!(fingerprint(&sensitive), fingerprint(&sensitive_field));
        assert!(sensitive.into_field_value().is_sensitive());
        assert!(!constructed.into_field_value().is_sensitive());
    }
}

#[test]
fn content_type_identity_keeps_case_parameters_order_and_quoting_distinct() {
    for (left, right) in [
        ("application/json", "Application/json"),
        ("application/json", "application/JSON"),
        ("application/json", "application/javascript"),
        ("text/plain; charset=utf-8", "text/plain;charset=utf-8"),
        ("text/plain; charset=utf-8", "text/plain; charset=UTF-8"),
        ("text/plain;a=1;b=2", "text/plain;b=2;a=1"),
        ("text/plain;x=\"a\"", "text/plain;x=a"),
        ("application/json", "application/json; charset=utf-8"),
    ] {
        let left_field = FieldValue::from_str(left).unwrap();
        let right_field = FieldValue::from_str(right).unwrap();
        let left = ContentTypeOwned::try_from(left_field.clone()).unwrap();
        let right = ContentTypeOwned::try_from(right_field.clone()).unwrap();
        assert_ne!(left, right);
        assert_eq!(fingerprint(&left), fingerprint(&left_field));
        assert_eq!(fingerprint(&right), fingerprint(&right_field));
        let values = HashSet::from([left.clone(), right.clone()]);
        assert_eq!(values.len(), 2);
        assert!(values.contains(&left));
        assert!(values.contains(&right));
    }
}
