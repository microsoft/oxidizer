// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Serde preserves Content-Type equality and hashing identity.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};

use http_headers::FieldValue;
use http_headers::headers::ContentTypeOwned;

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

#[test]
fn common_constructors_preserve_content_type_identity_through_serde() {
    for (type_, subtype) in COMMON {
        let wire = format!("{type_}/{subtype}");
        let field = FieldValue::from_str(&wire).unwrap();
        let constructed = ContentTypeOwned::new(type_, subtype).unwrap();
        let values = HashSet::from([constructed.clone()]);
        let json = serde_json::to_string(&constructed).unwrap();
        let decoded: ContentTypeOwned = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, constructed);
        assert_eq!(fingerprint(&decoded), fingerprint(&constructed));
        assert!(values.contains(&decoded));
        assert_eq!(decoded.into_field_value(), field);
    }
}

#[test]
fn distinct_content_types_keep_their_identity_through_serde() {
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
        let left = ContentTypeOwned::try_from(left_field).unwrap();
        let right = ContentTypeOwned::try_from(right_field).unwrap();
        let values = HashSet::from([left.clone(), right.clone()]);
        for original in [&left, &right] {
            let json = serde_json::to_string(original).unwrap();
            let decoded: ContentTypeOwned = serde_json::from_str(&json).unwrap();
            assert_eq!(&decoded, original);
            assert_eq!(fingerprint(&decoded), fingerprint(original));
            assert!(values.contains(&decoded));
        }
    }
}
