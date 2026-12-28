// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Regression coverage for raw custom-source field lines.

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
