// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! HTTP-backed Set-Cookie helpers preserve public header behavior.

use http::{HeaderMap, HeaderValue, header};
use http_headers::headers::{SetCookie, SetCookieOwned};
use http_headers::{DecodeErrorKind, FieldValueRef};

#[test]
fn set_cookie_public_helpers_cover_http_view_states() {
    let mut map = HeaderMap::new();
    SetCookie::insert(&mut map, "b=2".parse::<SetCookieOwned>().expect("valid cookie")).expect("HTTP map accepts cookie");
    assert!(SetCookie::view(&map).expect("valid HTTP view").is_some());
    assert!(SetCookie::owned(&map).expect("valid HTTP value").is_some());
    map.insert(header::SET_COOKIE, HeaderValue::from_static(""));
    let view_error = SetCookie::view(&map).expect_err("empty cookie is invalid");
    let owned_error = SetCookie::owned(&map).expect_err("empty cookie is invalid");
    assert_eq!(view_error, owned_error);
    assert_eq!(view_error.header(), SetCookie::name());
    assert_eq!(view_error.kind(), DecodeErrorKind::InvalidSyntax);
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
    assert!(owned.iter().all(http_headers::FieldValue::is_sensitive));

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
        cookies.iter().next().map(http_headers::FieldValue::as_bytes),
        Some(b"session=abc; Max-Age=0".as_slice())
    );
}
