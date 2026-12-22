// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! HTTP-backed Content-Length validation coverage.

use http::{HeaderMap, HeaderValue};
use http_headers::DecodeErrorKind;
use http_headers::headers::{ContentLength, ContentLengthOwned};

#[test]
fn content_length_accepts_matching_and_rejects_conflicting_values() {
    let mut map = HeaderMap::new();
    map.append("content-length", HeaderValue::from_static("42"));
    map.append("content-length", HeaderValue::from_static("42, 42"));
    assert_eq!(ContentLength::view(&map), Ok(Some(ContentLengthOwned::new(42))));

    map.clear();
    map.append("content-length", HeaderValue::from_static("1"));
    map.append("content-length", HeaderValue::from_static("2"));
    assert_eq!(
        ContentLength::view(&map).expect_err("conflicting lengths must fail").kind(),
        DecodeErrorKind::InvalidSyntax
    );

    map.clear();
    map.insert("content-length", HeaderValue::from_static("18446744073709551616"));
    assert_eq!(
        ContentLength::view(&map).expect_err("overflow must fail").kind(),
        DecodeErrorKind::InvalidNumber
    );
}
