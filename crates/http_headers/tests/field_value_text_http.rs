// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! HTTP field-value conversions retain source text storage.

use http_headers::{FieldSensitivity, FieldValue};

#[test]
fn to_str_borrows_utf8_from_http_header_values() {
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
