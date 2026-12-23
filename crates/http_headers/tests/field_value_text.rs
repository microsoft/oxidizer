// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Fallible text access and validated ownership conversions for field values.

use bytes::Bytes;
use http_headers::{FieldSensitivity, FieldValue, FieldValueRef, InvalidFieldValue};

#[test]
fn to_str_borrows_utf8_in_each_owned_representation() {
    fn assert_borrows_utf8(value: FieldValue, expected_bytes: &[u8]) {
        let value = value.with_sensitivity(FieldSensitivity::Sensitive);
        let text = value.to_str().unwrap();
        assert_eq!(text.as_bytes(), expected_bytes);
        assert_eq!(text.as_ptr(), value.as_bytes().as_ptr());
        assert!(value.is_sensitive());
    }

    assert_borrows_utf8(FieldValue::from_static("gzip"), b"gzip");
    assert_borrows_utf8(FieldValue::from_bytes("münich").unwrap(), "münich".as_bytes());
    assert_borrows_utf8(FieldValue::try_from(String::from("owned")).unwrap(), b"owned");
    assert_borrows_utf8(FieldValue::from_shared(Bytes::from_static(b"shared")).unwrap(), b"shared");

    #[cfg(feature = "http")]
    {
        let retained_source = "münich-".repeat(16);
        let header = http::HeaderValue::from_bytes(retained_source.as_bytes()).unwrap();
        let header_ptr = header.as_bytes().as_ptr();
        let value = FieldValue::from(&header).with_sensitivity(FieldSensitivity::Sensitive);
        let text = value.to_str().unwrap();
        assert_eq!(text, retained_source);
        assert_eq!(text.as_ptr(), value.as_bytes().as_ptr());
        assert_eq!(text.as_ptr(), header_ptr);
        assert!(value.is_sensitive());
    }
}

#[test]
fn to_str_reports_invalid_utf8_without_changing_wire_bytes() {
    let value = FieldValue::from_bytes(b"a\xff").unwrap();
    let error = value.to_str().unwrap_err();
    assert_eq!(error.valid_up_to(), 1);
    assert_eq!(error.error_len(), Some(1));
    assert_eq!(value.as_bytes(), b"a\xff");
}

#[test]
fn to_str_borrows_utf8_without_validating_the_field_value_grammar() {
    for text in ["", "gzip", "münich", "bad\nvalue"] {
        let value = FieldValueRef::new(text.as_bytes()).with_sensitivity(FieldSensitivity::Sensitive);
        let borrowed = value.to_str().unwrap();
        assert_eq!(borrowed, text);
        assert_eq!(borrowed.as_ptr(), text.as_ptr());
        assert!(value.is_sensitive());
    }

    let value = FieldValueRef::new(b"a\xff");
    let error = value.to_str().unwrap_err();
    assert_eq!(error.valid_up_to(), 1);
    assert_eq!(error.error_len(), Some(1));
    assert_eq!(value.as_bytes(), b"a\xff");
}

#[test]
fn borrowed_to_owned_conversions_reject_invalid_field_bytes() {
    for byte in (0..=0x1f).filter(|&byte| byte != b'\t').chain([0x7f]) {
        let embedded = [b'a', byte, b'b'];
        for wire in [&embedded[1..2], &embedded[..]] {
            for sensitivity in [FieldSensitivity::NonSensitive, FieldSensitivity::Sensitive] {
                let value = FieldValueRef::new(wire).with_sensitivity(sensitivity);
                let try_err: InvalidFieldValue = value.try_to_field_value().unwrap_err();
                let from_err: InvalidFieldValue = FieldValue::try_from(value).unwrap_err();
                assert_eq!(try_err, from_err);
                assert_eq!(value.as_bytes(), wire);
                assert_eq!(value.is_sensitive(), sensitivity.is_sensitive());
            }
        }
    }
}

#[test]
fn borrowed_to_owned_conversions_preserve_valid_bytes_and_sensitivity() {
    let long = [b'a'; 65];
    for wire in [b"".as_slice(), b"good value", b"\t \x80\xff", "münich".as_bytes(), &long] {
        for sensitivity in [FieldSensitivity::NonSensitive, FieldSensitivity::Sensitive] {
            let value = FieldValueRef::new(wire).with_sensitivity(sensitivity);
            for owned in [value.try_to_field_value().unwrap(), FieldValue::try_from(value).unwrap()] {
                assert_eq!(owned.as_bytes(), wire);
                assert_eq!(owned.is_sensitive(), sensitivity.is_sensitive());
            }
        }
    }
}

#[test]
fn static_constructors_match_from_bytes_across_control_del_and_utf8_boundaries() {
    let cases: &[(&'static str, bool)] = &[
        ("", true),
        ("\0", false),
        ("\x08", false),
        ("\t", true),
        ("\x0a", false),
        ("\x0b", false),
        ("\x0d", false),
        ("\x1f", false),
        (" ", true),
        ("~", true),
        ("\x7f", false),
        ("a\x7fb", false),
        ("münich", true),
        ("a\u{0080}b", true),
    ];

    for &(text, expected_valid) in cases {
        let from_bytes = FieldValue::from_bytes(text.as_bytes());
        let from_static = FieldValue::try_from_static(text);
        assert_eq!(from_bytes.is_ok(), expected_valid, "from_bytes mismatch for {text:?}");
        assert_eq!(from_static.is_ok(), expected_valid, "try_from_static mismatch for {text:?}");
        if expected_valid {
            assert_eq!(from_static.unwrap().as_bytes(), text.as_bytes());
            assert_eq!(FieldValue::from_static(text).as_bytes(), text.as_bytes());
        } else {
            assert_eq!(from_static.unwrap_err(), from_bytes.unwrap_err());
        }
    }

    let _ = std::panic::catch_unwind(|| FieldValue::from_static("\x7f")).unwrap_err();
    let _ = std::panic::catch_unwind(|| FieldValue::from_static("\x1f")).unwrap_err();
}
