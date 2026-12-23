// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public header-family behavior moved out of source modules.

#![cfg(feature = "headers-all")]
//!
//! These tests cover the `http` adapter, so the file is compiled only when the
//! `http` feature is enabled.

#![cfg(feature = "http")]

use std::time::Duration;

use http::{HeaderMap, HeaderValue};
use http_headers::headers::{
    AcceptRangesOwned, AccessControlRequestMethod, AccessControlRequestMethodOwned, AuthorizationOwned, Bearer, CacheControl,
    CacheControlOwned, ContentLength, ContentLengthOwned, ETagOwned, ETagView, IfMatchOwned, ReferrerPolicyOwned, ReferrerPolicyValue,
    SetCookie, SetCookieOwned,
};
use http_headers::sink::InsertErrorKind;
use http_headers::{DecodeErrorKind, FieldValue, FieldValueRef};

const _: [(); size_of::<ETagView<'_>>()] = [(); size_of::<FieldValueRef<'_>>()];

#[test]
fn entity_tag_comparison_and_construction() {
    let strong = ETagOwned::strong("revision-42").expect("valid strong tag");
    let same = ETagOwned::strong("revision-42").expect("valid strong tag");
    let weak = ETagOwned::weak("revision-42").expect("valid weak tag");
    assert_eq!(strong.strong_eq(&same), Ok(true));
    assert_eq!(strong.strong_eq(&weak), Ok(false));
    assert_eq!(strong.weak_eq(&weak), Ok(true));
    assert_eq!(weak.opaque_tag(), Ok(b"revision-42".as_slice()));
    let wire = ETagOwned::weak("abc").expect("valid weak tag").into_field_value();
    assert_eq!(wire, "W/\"abc\"");
    assert_eq!(
        ETagOwned::strong("bad\"tag").expect_err("quote must be rejected").kind(),
        DecodeErrorKind::InvalidSyntax
    );
}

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

#[test]
fn set_cookie_preserves_boundaries_sensitivity_and_opaque_attributes() {
    let mut map = HeaderMap::new();
    map.append("set-cookie", HeaderValue::from_static("a=1; Path=/"));
    map.append("set-cookie", HeaderValue::from_static("b=2; HttpOnly"));
    let view = SetCookie::view(&map).expect("valid cookies").expect("cookies present");
    assert_eq!(
        view.iter().map(FieldValueRef::as_bytes).collect::<Vec<_>>(),
        [b"a=1; Path=/".as_slice(), b"b=2; HttpOnly".as_slice()]
    );

    let owned = SetCookie::owned(&map).expect("valid cookies").expect("cookies present");
    assert_eq!(owned.len(), 2);
    assert!(owned.iter().all(FieldValue::is_sensitive));

    let mut inserted = SetCookieOwned::new();
    inserted.push_str("a=1").expect("valid cookie");
    inserted.push_str("b=2").expect("valid cookie");
    let mut inserted_map = HeaderMap::new();
    SetCookie::insert(&mut inserted_map, inserted).expect("map has capacity");
    assert_eq!(inserted_map.get_all("set-cookie").iter().count(), 2);

    let mut secret_map = HeaderMap::new();
    secret_map.insert("set-cookie", HeaderValue::from_static("session=super-secret"));
    let debug = format!("{:?}", SetCookie::view(&secret_map).expect("valid cookie").expect("cookie present"));
    assert!(!debug.contains("super-secret"));
    assert!(debug.contains("value_count"));

    let mut cookies = SetCookieOwned::new();
    cookies
        .push_str("session=abc; Max-Age=0")
        .expect("cookie grammar belongs to the caller");
    assert_eq!(
        cookies.iter().next().map(FieldValue::as_bytes),
        Some(b"session=abc; Max-Age=0".as_slice())
    );
}

#[test]
fn bearer_authorization_encodes_expected_field_value_length() {
    let long_token = "a".repeat(70);
    let auth = AuthorizationOwned::<Bearer>::bearer(&long_token).unwrap();
    assert_eq!(auth.as_field_value().as_bytes().len(), "Bearer ".len() + 70);
}

#[test]
fn cache_control_canonicalizes_non_canonical_input_and_builder_extensions() {
    let non_canonical = CacheControlOwned::try_from("max-age=45,no-cache").unwrap();
    assert!(non_canonical.no_cache());
    assert_eq!(non_canonical.max_age(), Some(Duration::from_secs(45)));
    let mut cc_map = HeaderMap::new();
    CacheControl::insert(&mut cc_map, non_canonical).unwrap();
    assert_eq!(cc_map[http::header::CACHE_CONTROL], "max-age=45, no-cache");

    let built = CacheControlOwned::builder()
        .extension_flag("no-cache")
        .extension_value("max-age", "45")
        .build()
        .unwrap();
    assert!(built.no_cache());
    assert_eq!(built.max_age(), Some(Duration::from_secs(45)));
}

#[test]
fn if_match_accepts_wildcard_with_trailing_whitespace() {
    let wildcard_ows = IfMatchOwned::try_from("* ").unwrap();
    assert!(wildcard_ows.is_wildcard());
}

#[test]
fn access_control_request_method_exposes_parsed_method_from_owned_and_view() {
    let method_owned = AccessControlRequestMethodOwned::try_from("POST").unwrap();
    assert_eq!(method_owned.method().unwrap().as_str(), "POST");

    let mut map = HeaderMap::new();
    map.insert(http::header::ACCESS_CONTROL_REQUEST_METHOD, HeaderValue::from_static("POST"));
    let method_view = AccessControlRequestMethod::view(&map).unwrap().unwrap();
    assert_eq!(method_view.method().as_str(), "POST");
}

#[test]
fn accept_ranges_rejects_invalid_unit_tokens() {
    assert_eq!(
        AcceptRangesOwned::from_units(["bytes", "bad unit"]).unwrap_err().kind(),
        DecodeErrorKind::InvalidToken
    );
}

#[test]
fn referrer_policy_selects_preferred_value_across_empty_members() {
    let policy = ReferrerPolicyOwned::try_from("no-referrer, , ").unwrap();
    assert_eq!(policy.preferred().unwrap(), ReferrerPolicyValue::NoReferrer);
}

#[test]
fn set_cookie_iterators_report_exact_lengths_and_insert_rejects_empty_values() {
    let mut one_cookie = SetCookieOwned::new();
    one_cookie.push_str("a=1").unwrap();
    assert_eq!(one_cookie.iter_mut().size_hint(), (1, Some(1)));
    assert_eq!(one_cookie.into_iter().size_hint(), (1, Some(1)));

    let mut two_cookies = SetCookieOwned::new();
    two_cookies.push_str("a=1").unwrap();
    two_cookies.push_str("b=2").unwrap();
    assert_eq!(two_cookies.clone().into_iter().len(), 2);
    *two_cookies.iter_mut().nth(1).unwrap() = FieldValue::from_static("");
    let mut sink = HeaderMap::new();
    assert_eq!(
        SetCookie::insert(&mut sink, two_cookies).unwrap_err().kind(),
        InsertErrorKind::InvalidValue
    );
}
