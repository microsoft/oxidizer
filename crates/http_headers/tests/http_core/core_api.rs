// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public core API integration tests for the HTTP adapter.

use std::sync::LazyLock;

use http::HeaderName;
use http_headers::sink::FieldSink;
use http_headers::{DecodeError, DecodeErrorKind, Field, FieldName, FieldValue, FieldValueRef, SingleValueField};

static REQUEST_ID: LazyLock<FieldName> = LazyLock::new(|| FieldName::from_static("x-request-id"));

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

/// Covers the one storage limit only the adapted `http::HeaderMap` imposes.
#[test]
#[cfg_attr(
    miri,
    ignore = "safe error mapping at http's 24,576-entry limit; native tests and cargo careful retain it"
)]
fn insert_reports_full_map_without_replacing_values() {
    use http::{HeaderMap, HeaderValue};

    let old = HeaderValue::from_static("old");
    let mut map = HeaderMap::new();
    map.insert(REQUEST_ID.as_str(), old.clone());
    for index in 0_u64.. {
        let name = HeaderName::try_from(format!("x-fill-{index}")).expect("generated header name is valid");
        if map.try_insert(name, HeaderValue::from_static("fill")).is_err() {
            break;
        }
    }

    let result = RequestId::insert(&mut map, RequestId(FieldValue::from_static("new")));
    assert!(result.is_err());
    assert_eq!(map.get(REQUEST_ID.as_str()), Some(&old));

    let append_result = map.append_encoded(&REQUEST_ID, FieldValue::from_static("additional"));
    assert!(append_result.is_err());
    assert_eq!(map.get(REQUEST_ID.as_str()), Some(&old));
}

#[test]
fn publicly_constructible_names_convert_without_panicking() {
    let longest_sample = if cfg!(miri) { 64 } else { (1 << 16) - 1 };
    let names = FieldName::ALL_KNOWN
        .iter()
        .cloned()
        .chain([
            FieldName::from_static("x-trace-id"),
            FieldName::try_from_bytes(b"X-Vendor-Field").expect("valid name"),
            FieldName::try_from_bytes(vec![b'a'; longest_sample]).expect("valid name"),
            FieldName::from(&HeaderName::from_lowercase(b"x\"y").expect("http admits `\"`")),
        ])
        .collect::<Vec<_>>();

    for name in names {
        let converted = name.try_to_http_header_name().expect("every name converts");
        assert_eq!(converted.as_str(), name.as_str());
        assert_eq!(HeaderName::from(&name), converted);
        let round_trip = FieldName::from(&converted);
        assert_eq!(round_trip, name);
        assert_eq!(round_trip.index(), name.index());
    }
}

#[test]
fn http_names_holding_a_quote_convert_without_panicking() {
    let quoted = HeaderName::from_lowercase(b"x\"y").expect("http admits `\"`");
    let converted = FieldName::from(&quoted);
    assert_eq!(converted.as_str(), "x\"y");
    assert_eq!(converted.index(), None);
    assert_eq!(FieldName::from(quoted.clone()), converted);

    assert_eq!(HeaderName::from(&converted), quoted);
    assert_eq!(converted.try_to_http_header_name().expect("round trips"), quoted);

    FieldName::try_from_bytes(b"x\"y").expect_err("this crate's own parser rejects `\"`");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "the 64-KiB public length contract is covered natively and by cargo careful; compact custom names retain conversion coverage under Miri"
)]
fn longest_field_name_converts_to_http() {
    const MAX: usize = (1 << 16) - 1;
    let longest = FieldName::try_from_bytes(vec![b'a'; MAX]).expect("the longest name is valid");
    let converted = HeaderName::from(&longest);
    assert_eq!(converted.as_str().len(), MAX);
    assert_eq!(FieldName::from(&converted), longest);
}
