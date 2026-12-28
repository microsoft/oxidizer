// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Error propagation and metadata remain stable through HTTP storage.

use http_headers::headers::{
    Accept, AcceptEncoding, AcceptLanguage, AccessControlAllowOrigin, AccessControlRequestMethod, CacheControl, ContentType, LastModified,
};
use http_headers::{DecodeErrorKind, DecodeMode, Field, FieldName};

fn rejected<H: Field>(wires: &[&str]) {
    for wire in wires {
        for mode in [DecodeMode::Strict, DecodeMode::Relaxed] {
            let mut trusted = http::HeaderMap::new();
            trusted.insert(
                http::header::HeaderName::from_bytes(H::name().as_str().as_bytes())
                    .expect("typed header names satisfy the HTTP name grammar"),
                http::HeaderValue::from_str(wire).expect("malformed grammar fixtures still contain legal field-value bytes"),
            );
            let view = H::view_with(&trusted, mode)
                .err()
                .expect("trusted storage does not make malformed header grammar valid");
            let owned = H::owned_with(&trusted, mode)
                .err()
                .expect("trusted owned decoding must propagate malformed header grammar");
            assert_eq!(view.header(), H::name());
            assert_eq!(owned.header(), H::name());
            assert_eq!(view.kind(), owned.kind(), "{wire:?}/{mode:?}");
            if matches!(
                *H::name(),
                FieldName::Accept | FieldName::AcceptEncoding | FieldName::AcceptLanguage
            ) && owned.kind() != DecodeErrorKind::UnterminatedQuote
            {
                assert_eq!(owned.value_index(), None, "{wire:?}/{mode:?}");
            }
        }
    }
}

#[test]
fn malformed_negotiation_and_media_parameters_propagate_http_errors() {
    rejected::<Accept>(&[
        "text",
        "/plain",
        "text/",
        "text/plain;p",
        "text/plain;",
        "text/plain;;q=1",
        "text/plain;p=",
        "text/plain;p=\"unterminated",
        "text/plain;q=2",
        "text/plain;q=1.001",
    ]);
    rejected::<AcceptEncoding>(&[
        "gzip;;q=1",
        "gzip;q",
        "gzip;q=",
        "gzip;q=2",
        "gzip;q=\"1\"",
        "gzip;q=\"unterminated",
        "gzip;q=0.5;extra=1",
        "gzip;q=0.5;",
    ]);
    rejected::<AcceptLanguage>(&[
        "en;;q=1",
        "en;q",
        "en;q=",
        "en;q=2",
        "en;q=\"1\"",
        "en;q=\"unterminated",
        "en;q=0.5;extra=1",
    ]);
    rejected::<ContentType>(&[
        "",
        "text",
        "text/",
        "/plain",
        "text/plain;name",
        "text/plain;name=",
        "text/plain;=value",
        "text/plain;name=\"unterminated",
        "text/plain;name=\"x\"junk",
    ]);
    rejected::<CacheControl>(&[
        "max-age=",
        "max-age=\"unterminated",
        "max-age=\"x\"junk",
        "custom=",
        "custom=\"x\"junk",
        "custom=bad value",
    ]);
    rejected::<LastModified>(&[
        "Su, 6 Nov 1994 8:49:37 UTC",
        "Sund, 6 Nov 1994 8:49:37 UTC",
        "Sun, 6 No 1994 8:49:37 UTC",
        "Sun, 6 Nove 1994 8:49:37 UTC",
        "Sun, 6 Nov 1994 8:49:37 GMTX",
        "Sun, 6 Nov 1994 :49:37 UTC",
    ]);
    rejected::<AccessControlAllowOrigin>(&["https://host:11111111111", "ws://-a.b", "ws://11111111111.2.3.4"]);
}

#[test]
fn http_request_methods_preserve_sensitivity_for_registered_and_extension_methods() {
    for wire in ["GET", "POST", "CUSTOM"] {
        let mut source = http::HeaderMap::new();
        let mut value = http::HeaderValue::from_str(wire).unwrap();
        value.set_sensitive(true);
        source.insert(http::header::ACCESS_CONTROL_REQUEST_METHOD, value);
        let owned = AccessControlRequestMethod::owned(&source).unwrap().unwrap();
        let encoded = http_headers::FieldValue::from(owned);
        assert_eq!(encoded.as_bytes(), wire.as_bytes());
        assert!(encoded.is_sensitive());
    }
}
