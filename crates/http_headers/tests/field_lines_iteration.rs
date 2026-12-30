// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Borrowed field-line iteration preserves raw lines and their metadata.

use http_headers::source::FieldLines;
use http_headers::{DecodeErrorKind, FieldName, FieldSensitivity, FieldValue, FieldValueRef};

#[test]
fn borrowed_iteration_matches_repeated_without_parsing_or_validating() {
    for bytes in [b"".as_slice(), b"a, b", b"raw\r\n"] {
        let lines = FieldLines::single(&FieldName::SetCookie, bytes);
        let mut iter = (&lines).into_iter();
        assert_eq!(iter.size_hint(), (1, Some(1)));
        assert_eq!(iter.next().unwrap().as_bytes(), bytes);
        assert_eq!(iter.size_hint(), (0, Some(0)));
        assert!(iter.next().is_none());
        assert!(iter.next().is_none());
        assert_eq!((&lines).into_iter().collect::<Vec<_>>(), lines.repeated().collect::<Vec<_>>());
        assert_eq!(lines.iter().collect::<Vec<_>>(), lines.repeated().collect::<Vec<_>>());
    }
}

#[test]
fn owned_and_borrowed_storage_keep_line_boundaries_sensitivity_and_lifetimes() {
    let values = [
        FieldValue::from_static("a=1, b=2").with_sensitivity(FieldSensitivity::Sensitive),
        FieldValue::from_static(""),
        FieldValue::from_static("c=3"),
    ];
    let expected = [b"a=1, b=2".as_slice(), b"", b"c=3"];
    let iter = {
        let lines = FieldLines::from_slice(&FieldName::SetCookie, &values).unwrap();
        lines.iter()
    };
    let copied: Vec<_> = iter.collect();
    assert_eq!(copied.iter().map(|value| value.as_bytes()).collect::<Vec<_>>(), expected);
    assert_eq!(
        copied.iter().map(|value| value.is_sensitive()).collect::<Vec<_>>(),
        [true, false, false]
    );
    for (value, original) in copied.iter().zip(&values) {
        assert_eq!(value.as_bytes().as_ptr(), original.as_bytes().as_ptr());
    }

    let refs: Vec<_> = values.iter().map(FieldValue::as_field_value_ref).collect();
    let lines = FieldLines::from_borrowed(&FieldName::SetCookie, &refs).unwrap();
    let mut seen = Vec::new();
    for value in &lines {
        seen.push((value.as_bytes(), value.is_sensitive()));
    }
    assert_eq!(seen, [(expected[0], true), (expected[1], false), (expected[2], false)]);
    assert_eq!((&lines).into_iter().map(FieldValueRef::as_bytes).collect::<Vec<_>>(), expected);
    assert_eq!(
        lines
            .iter()
            .map(|value| (value.as_bytes(), value.is_sensitive()))
            .collect::<Vec<_>>(),
        seen
    );
}

#[test]
fn delimiters_only_treat_backslash_as_an_escape_inside_quotes() {
    let values = [
        FieldValue::from_static("first\\,second,\"third\\\",fourth\",last"),
        FieldValue::from_static("next"),
    ];
    let lines = FieldLines::from_slice(&FieldName::Vary, &values).unwrap();
    assert_eq!(
        lines.comma_items().collect::<Result<Vec<_>, _>>().unwrap(),
        [b"first\\".as_slice(), b"second", b"\"third\\\",fourth\"", b"last", b"next"]
    );
    let values = [FieldValue::from_static("first\\;second;\"third\\\";fourth\";last")];
    let lines = FieldLines::from_slice(&FieldName::CacheControl, &values).unwrap();
    assert_eq!(
        lines.semicolon_items().collect::<Result<Vec<_>, _>>().unwrap(),
        [b"first\\".as_slice(), b"second", b"\"third\\\";fourth\"", b"last"]
    );
}

#[test]
fn delimited_iteration_reports_preflight_errors_once() {
    let mut items = FieldLines::single(&FieldName::Vary, b"valid,\ninvalid").comma_items();
    assert_eq!(
        items.next().expect("preflight error").expect_err("invalid raw bytes").kind(),
        DecodeErrorKind::InvalidSyntax
    );
    assert!(items.next().is_none());
}

#[test]
fn exactly_one_rejects_multiple_field_lines_across_sources() {
    let values = [FieldValue::from_static("a=1"), FieldValue::from_static("b=2")];
    let borrowed = values.each_ref().map(FieldValue::as_field_value_ref);
    let sources = [
        FieldLines::from_slice(&FieldName::SetCookie, &values).unwrap(),
        FieldLines::from_borrowed(&FieldName::SetCookie, &borrowed).unwrap(),
    ];

    for lines in sources {
        let error = lines.exactly_one().unwrap_err();

        assert_eq!(error.header(), &FieldName::SetCookie);
        assert_eq!(error.kind(), http_headers::DecodeErrorKind::UnexpectedMultipleValues);
    }
}
