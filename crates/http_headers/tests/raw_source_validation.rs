// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Regression coverage for raw custom-source field lines.

#![cfg(feature = "headers-all")]

use std::any::type_name;

use http_headers::headers::{
    Accept, AcceptEncoding, AcceptLanguage, AcceptRanges, AccessControlAllowCredentials, AccessControlAllowHeaders,
    AccessControlAllowMethods, AccessControlAllowOrigin, AccessControlExposeHeaders, AccessControlMaxAge, AccessControlRequestHeaders,
    AccessControlRequestMethod, Allow, Authorization, Basic, Bearer, CacheControl, ContentLength, ContentRange, ContentSecurityPolicy,
    ContentType, ETag, Host, IfMatch, IfModifiedSince, IfNoneMatch, IfRange, IfUnmodifiedSince, LastModified, Location, Range,
    ReferrerPolicy, SecWebSocketAccept, SecWebSocketExtensions, SecWebSocketKey, SecWebSocketProtocol, SecWebSocketVersion, Server,
    SetCookie, StrictTransportSecurity, UserAgent, Vary, XContentTypeOptions,
};
use http_headers::source::{FieldLines, FieldSource};
use http_headers::{DecodeError, DecodeErrorKind, DecodeMode, Field, FieldName, FieldValueRef};

#[derive(Clone, Copy, Debug)]
enum RawRepr {
    Single,
    Borrowed,
}

struct RawSource {
    name: &'static FieldName,
    bytes: &'static [u8],
    borrowed: [FieldValueRef<'static>; 1],
    repr: RawRepr,
}

impl RawSource {
    fn new(name: &'static FieldName, bytes: &'static [u8], repr: RawRepr) -> Self {
        Self {
            name,
            bytes,
            borrowed: [FieldValueRef::new(bytes)],
            repr,
        }
    }
}

impl FieldSource for RawSource {
    fn lines(&self, name: &'static FieldName) -> Option<FieldLines<'_>> {
        if name != self.name {
            return None;
        }
        match self.repr {
            RawRepr::Single => Some(FieldLines::single(name, self.bytes)),
            RawRepr::Borrowed => FieldLines::from_borrowed(name, &self.borrowed),
        }
    }
}

fn decode_owned<F: Field>(source: &RawSource, mode: DecodeMode) -> Result<(), DecodeError> {
    F::owned_with(source, mode).map(|_| ())
}

fn decode_view<F: Field>(source: &RawSource, mode: DecodeMode) -> Result<(), DecodeError> {
    F::view_with(source, mode).map(|_| ())
}

fn assert_raw_rejected<F: Field>(bytes: &'static [u8]) {
    let escaped = bytes.escape_ascii().to_string();
    for repr in [RawRepr::Single, RawRepr::Borrowed] {
        let source = RawSource::new(F::name(), bytes, repr);
        for mode in [DecodeMode::Strict, DecodeMode::Relaxed] {
            let context = format!("{} ({}, {escaped:?}, {repr:?}, {mode:?})", type_name::<F>(), F::name());
            let view_err = decode_view::<F>(&source, mode).expect_err(&context);
            let owned_err = decode_owned::<F>(&source, mode).expect_err(&context);
            assert_eq!(view_err, owned_err, "{context} view/owned raw rejection mismatch");
            assert_eq!(view_err.header(), F::name(), "{context} error header mismatch");
            assert_eq!(view_err.kind(), DecodeErrorKind::InvalidSyntax, "{context}");
        }
    }
}

#[test]
fn all_builtin_decoders_reject_invalid_raw_field_lines() {
    let invalid = [
        b"\r".as_slice(),
        b"\n".as_slice(),
        b"\0".as_slice(),
        b"\x1f".as_slice(),
        b"\x7f".as_slice(),
    ];

    macro_rules! check_all {
        ($($field:ty),+ $(,)?) => {
            for &bytes in &invalid {
                $(assert_raw_rejected::<$field>(bytes);)+
            }
        };
    }

    check_all!(
        Accept,
        AcceptEncoding,
        AcceptLanguage,
        AcceptRanges,
        AccessControlAllowCredentials,
        AccessControlAllowHeaders,
        AccessControlAllowMethods,
        AccessControlAllowOrigin,
        AccessControlExposeHeaders,
        AccessControlMaxAge,
        AccessControlRequestHeaders,
        AccessControlRequestMethod,
        Allow,
        Authorization<Basic>,
        Authorization<Bearer>,
        CacheControl,
        ContentLength,
        ContentRange,
        ContentSecurityPolicy,
        ContentType,
        ETag,
        Host,
        IfMatch,
        IfModifiedSince,
        IfNoneMatch,
        IfRange,
        IfUnmodifiedSince,
        LastModified,
        Location,
        Range,
        ReferrerPolicy,
        SecWebSocketAccept,
        SecWebSocketExtensions,
        SecWebSocketKey,
        SecWebSocketProtocol,
        SecWebSocketVersion,
        Server,
        SetCookie,
        StrictTransportSecurity,
        UserAgent,
        Vary,
        XContentTypeOptions,
    );
}

#[test]
fn entity_tags_reject_del_from_raw_sources() {
    for bytes in [b"\"\x7f\"".as_slice(), b"\"abc\x7fdefgh\""] {
        let escaped = bytes.escape_ascii().to_string();
        for repr in [RawRepr::Single, RawRepr::Borrowed] {
            let source = RawSource::new(&FieldName::Etag, bytes, repr);
            for mode in [DecodeMode::Strict, DecodeMode::Relaxed] {
                let context = format!("ETag ({escaped:?}, {repr:?}, {mode:?})");
                assert_eq!(
                    decode_view::<ETag>(&source, mode).expect_err(&context).kind(),
                    DecodeErrorKind::InvalidSyntax,
                    "{context}"
                );
                assert_eq!(
                    decode_owned::<ETag>(&source, mode).expect_err(&context).kind(),
                    DecodeErrorKind::InvalidSyntax,
                    "{context}"
                );
            }
        }
    }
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
fn sensitive_borrowed_headers_override_source_classification() {
    let authorization_source = RawSource::new(&FieldName::Authorization, b"Basic dXNlcjpwYXNz", RawRepr::Borrowed);
    let authorization = Authorization::<Basic>::view(&authorization_source)
        .expect("valid authorization")
        .expect("authorization is present");
    let authorization_value = authorization.as_field_value();
    assert!(authorization_value.is_sensitive());
    assert!(authorization_value.try_to_field_value().unwrap().is_sensitive());

    let cookie_source = RawSource::new(&FieldName::SetCookie, b"session=secret", RawRepr::Borrowed);
    let cookies = SetCookie::view(&cookie_source)
        .expect("valid Set-Cookie")
        .expect("Set-Cookie is present");
    let cookie_value = cookies.iter().next().unwrap();
    assert!(cookie_value.is_sensitive());
    assert!(cookie_value.try_to_field_value().unwrap().is_sensitive());

    #[cfg(feature = "http")]
    {
        let authorization_value = http::HeaderValue::try_from(authorization_value).unwrap();
        let cookie_value = http::HeaderValue::try_from(cookie_value).unwrap();
        assert!(authorization_value.is_sensitive());
        assert!(cookie_value.is_sensitive());
    }
}

#[cfg(feature = "http")]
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
