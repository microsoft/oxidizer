// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Validated HTTP maps are exempt from custom source limits.

use std::iter;

use http_headers::headers::{ReferrerPolicy, SetCookie, UserAgent};
use http_headers::{DecodeMode, Field};

fn comma_list(item: &str, count: usize) -> Vec<u8> {
    iter::repeat_n(item, count).collect::<Vec<_>>().join(",").into_bytes()
}

#[test]
#[cfg_attr(
    miri,
    ignore = "validated HTTP maps intentionally exceed custom-source limits; native and cargo-careful runs retain the real-limit contract"
)]
fn validated_http_map_values_are_not_subject_to_custom_source_limits() {
    let mut map = http::HeaderMap::new();
    map.insert(
        http::header::USER_AGENT,
        http::HeaderValue::from_bytes(&vec![b'a'; 65_537]).expect("valid long field value"),
    );
    for _ in 0..129 {
        map.append(http::header::SET_COOKIE, http::HeaderValue::from_static("a=1"));
    }
    map.insert(
        http::header::REFERRER_POLICY,
        http::HeaderValue::from_bytes(&comma_list("origin", 1_025)).expect("valid long list"),
    );
    for mode in [DecodeMode::Strict, DecodeMode::Relaxed] {
        assert_eq!(UserAgent::view_with(&map, mode).unwrap().unwrap().as_bytes().len(), 65_537);
        assert_eq!(UserAgent::owned_with(&map, mode).unwrap().unwrap().as_bytes().len(), 65_537);
        assert_eq!(SetCookie::view_with(&map, mode).unwrap().unwrap().len(), 129);
        assert_eq!(SetCookie::owned_with(&map, mode).unwrap().unwrap().len(), 129);
        assert_eq!(ReferrerPolicy::view_with(&map, mode).unwrap().unwrap().tokens().count(), 1_025);
        assert_eq!(ReferrerPolicy::owned_with(&map, mode).unwrap().unwrap().tokens().count(), 1_025);
    }
}
