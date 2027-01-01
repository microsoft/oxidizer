// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Borrowed HTTP field-line iteration preserves raw lines and metadata.

use http_headers::source::FieldLines;
use http_headers::{FieldName, FieldValueRef};

fn assert_size_hint_sound<I: Iterator>(mut iter: I, expect_bounded: bool) -> Vec<I::Item> {
    let mut hints = Vec::new();
    let mut items = Vec::new();
    loop {
        hints.push(iter.size_hint());
        match iter.next() {
            Some(item) => items.push(item),
            None => break,
        }
    }
    let total = items.len();
    for (yielded, (lower, upper)) in hints.into_iter().enumerate() {
        let remaining = total - yielded;
        assert!(lower <= remaining, "lower {lower} exceeded remaining {remaining}");
        if expect_bounded {
            assert!(upper.is_some(), "expected finite upper bound at step {yielded}");
        }
        if let Some(upper) = upper {
            assert!(remaining <= upper, "remaining {remaining} exceeded upper {upper}");
        }
    }
    assert_eq!(iter.size_hint(), (0, Some(0)));
    items
}

#[test]
fn http_field_lines_preserve_comma_item_iteration() {
    let mut header_map = http::HeaderMap::new();
    header_map.append(http::header::VARY, http::HeaderValue::from_static("a, b"));
    header_map.append(http::header::VARY, http::HeaderValue::from_static("c"));
    let lines = FieldLines::from_http(&FieldName::Vary, header_map.get_all(http::header::VARY)).unwrap();
    let items = assert_size_hint_sound(lines.comma_items(), false);
    assert_eq!(items.into_iter().map(Result::unwrap).collect::<Vec<_>>(), [b"a", b"b", b"c"]);
}

#[test]
fn http_line_iteration_preserves_repetition_and_sensitivity() {
    let mut map = http::HeaderMap::new();
    let mut first = http::HeaderValue::from_static("a=1, b=2");
    first.set_sensitive(true);
    map.append(http::header::SET_COOKIE, first);
    map.append(http::header::SET_COOKIE, http::HeaderValue::from_static(""));
    let lines = FieldLines::from_http(&FieldName::SetCookie, map.get_all(http::header::SET_COOKIE)).unwrap();
    let values: Vec<_> = (&lines).into_iter().collect();
    assert_eq!(
        values.iter().map(|value| value.as_bytes()).collect::<Vec<_>>(),
        [b"a=1, b=2".as_slice(), b""]
    );
    assert_eq!(values.iter().map(|value| value.is_sensitive()).collect::<Vec<_>>(), [true, false]);
    assert_eq!(values, lines.repeated().collect::<Vec<_>>());
    assert_eq!(values, lines.iter().collect::<Vec<_>>());
    assert_eq!(lines.iter().map(FieldValueRef::is_sensitive).collect::<Vec<_>>(), [true, false]);
}

#[test]
fn exactly_one_rejects_multiple_http_field_lines() {
    let mut map = http::HeaderMap::new();
    map.append(http::header::SET_COOKIE, http::HeaderValue::from_static("a=1"));
    map.append(http::header::SET_COOKIE, http::HeaderValue::from_static("b=2"));
    let lines = FieldLines::from_http(&FieldName::SetCookie, map.get_all(http::header::SET_COOKIE)).unwrap();
    let error = lines.exactly_one().unwrap_err();
    assert_eq!(error.header(), &FieldName::SetCookie);
    assert_eq!(error.kind(), http_headers::DecodeErrorKind::UnexpectedMultipleValues);
}
