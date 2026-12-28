// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Sensitive raw and HTTP sources keep secret classification.

use http_headers::headers::{Authorization, Basic, SetCookie};
use http_headers::source::{FieldLines, FieldSource};
use http_headers::{FieldName, FieldValueRef};

struct RawSource<'a> {
    name: &'static FieldName,
    value: FieldValueRef<'a>,
}

impl FieldSource for RawSource<'_> {
    fn lines(&self, name: &'static FieldName) -> Option<FieldLines<'_>> {
        (name == self.name)
            .then(|| FieldLines::from_borrowed(name, std::slice::from_ref(&self.value)))
            .flatten()
    }
}

#[test]
fn sensitive_raw_borrowed_values_convert_to_sensitive_http_values() {
    let authorization_source = RawSource {
        name: &FieldName::Authorization,
        value: FieldValueRef::new(b"Basic dXNlcjpwYXNz"),
    };
    let cookie_source = RawSource {
        name: &FieldName::SetCookie,
        value: FieldValueRef::new(b"session=secret"),
    };
    let authorization = Authorization::<Basic>::view(&authorization_source)
        .unwrap()
        .unwrap()
        .as_field_value();
    let cookie = SetCookie::view(&cookie_source).unwrap().unwrap().iter().next().unwrap();
    let authorization = http::HeaderValue::try_from(authorization).unwrap();
    let cookie = http::HeaderValue::try_from(cookie).unwrap();
    assert!(authorization.is_sensitive());
    assert!(cookie.is_sensitive());
}

#[test]
fn sensitive_borrowed_headers_override_http_map_classification() {
    let mut map = http::HeaderMap::new();
    map.insert(http::header::AUTHORIZATION, http::HeaderValue::from_static("Basic dXNlcjpwYXNz"));
    map.insert(http::header::SET_COOKIE, http::HeaderValue::from_static("session=secret"));

    let authorization = Authorization::<Basic>::view(&map).unwrap().unwrap().as_field_value();
    let cookie = SetCookie::view(&map).unwrap().unwrap().iter().next().unwrap();
    for (value, secret) in [(authorization, "dXNlcjpwYXNz"), (cookie, "session=secret")] {
        assert!(value.is_sensitive());
        let owned = value.try_to_field_value().unwrap();
        assert!(owned.is_sensitive());
        assert!(!format!("{owned:?}").contains(secret));
        assert!(http::HeaderValue::try_from(value).unwrap().is_sensitive());
    }
}
