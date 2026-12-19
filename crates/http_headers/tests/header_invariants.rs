// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Cross-header sensitivity, Debug redaction, and `Eq`/`Hash`/`Ord` invariant tests.

#![cfg(all(
    feature = "headers-authorization",
    feature = "headers-cache-control",
    feature = "headers-conditional",
    feature = "headers-content-length",
    feature = "headers-content-type",
    feature = "headers-cors",
    feature = "headers-etag",
    feature = "headers-location",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-set-cookie",
    feature = "headers-user-agent",
    feature = "headers-websocket",
))]

mod common;

use std::cmp::Ordering;
use std::collections::hash_map::DefaultHasher;
use std::fmt::Debug;
use std::hash::{Hash, Hasher};

use http_headers::headers::{
    Accept, AcceptEncoding, AcceptLanguage, AcceptRanges, AccessControlAllowCredentials, AccessControlAllowHeaders,
    AccessControlAllowMethods, AccessControlAllowOrigin, AccessControlExposeHeaders, AccessControlMaxAge, AccessControlMaxAgeOwned,
    AccessControlRequestHeaders, AccessControlRequestMethod, AccessControlRequestMethodOwned, Allow, Authorization, Basic, Bearer,
    CacheControl, ContentLength, ContentLengthOwned, ContentRange, ContentSecurityPolicy, ContentType, ETag, Host, HostOwned, IfMatch,
    IfModifiedSince, IfNoneMatch, IfRange, IfUnmodifiedSince, LastModified, Location, Range, ReferrerPolicy, SecWebSocketAccept,
    SecWebSocketExtensions, SecWebSocketKey, SecWebSocketProtocol, SecWebSocketVersion, Server, ServerOwned, SetCookie,
    StrictTransportSecurity, UserAgent, UserAgentOwned, Vary, XContentTypeOptions,
};
use http_headers::sink::{EncodedValues, FieldSink};
use http_headers::source::FieldSource;
use http_headers::{Field, FieldName, FieldSensitivity, FieldValue};

use self::common::TestMap;

fn hash_of<T: Hash>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn expected_sensitivity(name: &'static FieldName, input_sensitive: bool) -> bool {
    match name {
        FieldName::Authorization | FieldName::Location | FieldName::SetCookie => true,
        FieldName::AccessControlAllowCredentials
        | FieldName::AccessControlMaxAge
        | FieldName::ContentLength
        | FieldName::SecWebSocketVersion => false,
        _ => input_sensitive,
    }
}

#[expect(clippy::eq_op, reason = "explicitly tests PartialEq reflexivity law")]
fn assert_eq_hash_laws<T: Eq + Hash + Debug>(a1: &T, a2: &T, b: &T) {
    assert_eq!(a1, a1, "reflexivity failed");
    assert_eq!(a1, a2, "equal values must compare equal");
    assert_eq!(a2, a1, "symmetry failed");
    assert_eq!(hash_of(a1), hash_of(a2), "equal values must hash identically");
    assert_ne!(a1, b, "distinct values must compare unequal");
    assert_ne!(b, a1, "inequality symmetry failed");
}

#[expect(clippy::eq_op, reason = "explicitly tests PartialEq reflexivity law")]
fn assert_ord_laws<T: Ord + Hash + Debug>(items: &[T]) {
    for x in items {
        assert_eq!(x.cmp(x), Ordering::Equal);
        assert_eq!(x.partial_cmp(x), Some(Ordering::Equal));
        assert_eq!(x, x);
    }
    for (i, x) in items.iter().enumerate() {
        for (j, y) in items.iter().enumerate() {
            let cmp = x.cmp(y);
            assert_eq!(x.partial_cmp(y), Some(cmp));
            assert_eq!(cmp.reverse(), y.cmp(x), "antisymmetry failed for {x:?} vs {y:?}");
            assert_eq!(cmp == Ordering::Equal, x == y, "Ord/Eq mismatch for {x:?} vs {y:?}");
            if x == y {
                assert_eq!(hash_of(x), hash_of(y));
            }
            if i < j {
                assert_eq!(cmp, Ordering::Less, "expected sorted order: {x:?} < {y:?}");
            }
            for z in items {
                if x.cmp(y) == Ordering::Less && y.cmp(z) == Ordering::Less {
                    assert_eq!(x.cmp(z), Ordering::Less, "transitivity failed");
                }
            }
        }
    }
}

macro_rules! check_header {
    ($header:ty, $sample_a:expr, $sample_b:expr, $canary:expr) => {{
        let name = <$header as Field>::name();
        let sample_a: &'static str = $sample_a;
        let sample_b: Option<&'static str> = $sample_b;
        let canary: Option<&'static str> = $canary;

        // 1. Sensitivity round-trip across view, owned, insert, and insert_into.
        for input_sensitive in [false, true] {
            let expected = expected_sensitivity(name, input_sensitive);
            let mut source = TestMap::default();
            source
                .set_values(
                    name,
                    EncodedValues::single(FieldValue::from_static(sample_a).with_sensitivity(if input_sensitive {
                        FieldSensitivity::Sensitive
                    } else {
                        FieldSensitivity::NonSensitive
                    })),
                )
                .unwrap();

            let owned = <$header as Field>::owned(&source).unwrap().unwrap();
            let view = <$header as Field>::view(&source).unwrap().unwrap();

            // Check sensitive Debug redaction whenever a canary is present.
            if input_sensitive && let Some(canary_str) = canary {
                let owned_debug = format!("{owned:?}");
                let view_debug = format!("{view:?}");
                assert!(
                    !owned_debug.contains(canary_str),
                    "{name} Owned Debug leaked sensitive canary {canary_str:?}: {owned_debug}"
                );
                assert!(
                    !view_debug.contains(canary_str),
                    "{name} View Debug leaked sensitive canary {canary_str:?}: {view_debug}"
                );
            }

            let mut sink_owned = TestMap::default();
            owned.clone().insert_into(&mut sink_owned).unwrap();
            let lines: Vec<_> = sink_owned.lines(name).unwrap().repeated().collect();
            assert!(!lines.is_empty(), "empty lines after owned insert_into for {name}");
            for line in lines {
                assert_eq!(
                    line.is_sensitive(),
                    expected,
                    "owned insert_into sensitivity mismatch for {name} (input_sensitive={input_sensitive})"
                );
            }

            let mut sink_insert = TestMap::default();
            <$header as Field>::insert(&mut sink_insert, owned).unwrap();
            let lines: Vec<_> = sink_insert.lines(name).unwrap().repeated().collect();
            for line in lines {
                assert_eq!(
                    line.is_sensitive(),
                    expected,
                    "Field::insert sensitivity mismatch for {name} (input_sensitive={input_sensitive})"
                );
            }

            let mut sink_view = TestMap::default();
            view.insert_into(&mut sink_view).unwrap();
            let lines: Vec<_> = sink_view.lines(name).unwrap().repeated().collect();
            for line in lines {
                assert_eq!(
                    line.is_sensitive(),
                    expected,
                    "view insert_into sensitivity mismatch for {name} (input_sensitive={input_sensitive})"
                );
            }
        }

        // 2. Eq and Hash algebraic laws across independent decodes.
        let mut source_a1 = TestMap::default();
        source_a1
            .set_values(name, EncodedValues::single(FieldValue::from_static(sample_a)))
            .unwrap();
        let mut source_a2 = TestMap::default();
        source_a2
            .set_values(name, EncodedValues::single(FieldValue::from_static(sample_a)))
            .unwrap();
        let a1 = <$header as Field>::owned(&source_a1).unwrap().unwrap();
        let a2 = <$header as Field>::owned(&source_a2).unwrap().unwrap();
        assert_eq!(a1, a1);
        assert_eq!(a1, a2);
        assert_eq!(hash_of(&a1), hash_of(&a2));

        if let Some(sample_b) = sample_b {
            let mut source_b = TestMap::default();
            source_b
                .set_values(name, EncodedValues::single(FieldValue::from_static(sample_b)))
                .unwrap();
            let b = <$header as Field>::owned(&source_b).unwrap().unwrap();
            assert_eq_hash_laws(&a1, &a2, &b);
        }
    }};
}

#[test]
fn all_42_built_in_headers_preserve_sensitivity_redact_debug_and_obey_eq_hash() {
    check_header!(Accept, "text/secretcanary", Some("application/json"), Some("secretcanary"));
    check_header!(AcceptEncoding, "secretcanary", Some("gzip"), Some("secretcanary"));
    check_header!(AcceptLanguage, "en-secret", Some("fr-FR"), Some("secret"));
    check_header!(AcceptRanges, "bytes", Some("secretcanary"), None);
    check_header!(AcceptRanges, "secretcanary", Some("none"), Some("secretcanary"));
    check_header!(AccessControlAllowCredentials, "true", None, None);
    check_header!(
        AccessControlAllowHeaders,
        "x-secretcanary",
        Some("content-type"),
        Some("secretcanary")
    );
    check_header!(AccessControlAllowMethods, "SECRETCANARY", Some("GET"), Some("SECRETCANARY"));
    check_header!(
        AccessControlAllowOrigin,
        "https://secretcanary.example",
        Some("*"),
        Some("secretcanary")
    );
    check_header!(AccessControlExposeHeaders, "x-secretcanary", Some("etag"), Some("secretcanary"));
    check_header!(AccessControlMaxAge, "600", Some("120"), None);
    check_header!(
        AccessControlRequestHeaders,
        "x-secretcanary",
        Some("content-type"),
        Some("secretcanary")
    );
    check_header!(AccessControlRequestMethod, "GET", Some("POST"), None);
    check_header!(AccessControlRequestMethod, "SECRETCANARY", Some("GET"), Some("SECRETCANARY"));
    check_header!(Allow, "SECRETCANARY", Some("GET"), Some("SECRETCANARY"));
    check_header!(
        Authorization<Basic>,
        "Basic c2VjcmV0Y2FuYXJ5OnB3",
        Some("Basic Zm9vOmJhcg=="),
        Some("c2VjcmV0Y2FuYXJ5")
    );
    check_header!(
        Authorization<Bearer>,
        "Bearer secretcanary",
        Some("Bearer other"),
        Some("secretcanary")
    );
    check_header!(CacheControl, "private, secretcanary=1", Some("no-store"), Some("secretcanary"));
    check_header!(ContentLength, "42", Some("100"), None);
    check_header!(ContentRange, "secretcanary 0-1/2", Some("bytes 0-1/2"), Some("secretcanary"));
    check_header!(
        ContentSecurityPolicy,
        "default-src 'self'; secretcanary",
        Some("default-src 'none'"),
        Some("secretcanary")
    );
    check_header!(ContentType, "application/secretcanary", Some("text/plain"), Some("secretcanary"));
    check_header!(ETag, "\"secretcanary\"", Some("W/\"other\""), Some("secretcanary"));
    check_header!(Host, "secretcanary.example:443", Some("other.example"), Some("secretcanary"));
    check_header!(IfMatch, "\"secretcanary\"", Some("*"), Some("secretcanary"));
    check_header!(
        IfModifiedSince,
        "Sun, 06 Nov 1994 08:49:37 GMT",
        Some("Mon, 07 Nov 1994 08:49:37 GMT"),
        Some("1994")
    );
    check_header!(IfNoneMatch, "\"secretcanary\"", Some("*"), Some("secretcanary"));
}

#[test]
fn remaining_built_in_headers_preserve_sensitivity_redact_debug_and_obey_eq_hash() {
    check_header!(IfRange, "\"secretcanary\"", Some("\"other\""), Some("secretcanary"));
    check_header!(
        IfUnmodifiedSince,
        "Sun, 06 Nov 1994 08:49:37 GMT",
        Some("Mon, 07 Nov 1994 08:49:37 GMT"),
        Some("1994")
    );
    check_header!(
        LastModified,
        "Sun, 06 Nov 1994 08:49:37 GMT",
        Some("Mon, 07 Nov 1994 08:49:37 GMT"),
        Some("1994")
    );
    check_header!(Location, "/secretcanary/path", Some("/other"), Some("secretcanary"));
    check_header!(Range, "secretcanary=0-1", Some("bytes=0-1"), Some("secretcanary"));
    check_header!(ReferrerPolicy, "no-referrer", Some("same-origin"), Some("no-referrer"));
    check_header!(
        SecWebSocketAccept,
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=",
        Some("AAAAAAAAAAAAAAAAAAAAAAAAAAA="),
        Some("s3pPLMBi")
    );
    check_header!(
        SecWebSocketExtensions,
        "secretcanary",
        Some("permessage-deflate"),
        Some("secretcanary")
    );
    check_header!(
        SecWebSocketKey,
        "dGhlIHNhbXBsZSBub25jZQ==",
        Some("AAAAAAAAAAAAAAAAAAAAAA=="),
        Some("dGhlIHNh")
    );
    check_header!(SecWebSocketProtocol, "secretcanary", Some("chat"), Some("secretcanary"));
    check_header!(SecWebSocketVersion, "13", Some("8"), None);
    check_header!(Server, "secretcanary/1.0", Some("other/2.0"), Some("secretcanary"));
    check_header!(SetCookie, "secretcanary=1", Some("other=2"), Some("secretcanary"));
    check_header!(
        StrictTransportSecurity,
        "max-age=60; secretcanary",
        Some("max-age=30"),
        Some("secretcanary")
    );
    check_header!(UserAgent, "secretcanary/1.0", Some("other/2.0"), Some("secretcanary"));
    check_header!(Vary, "x-secretcanary", Some("*"), Some("secretcanary"));
    check_header!(XContentTypeOptions, "nosniff", None, Some("nosniff"));
}

#[test]
fn ord_implementing_headers_obey_total_order_and_cross_variant_consistency() {
    assert_ord_laws(&[
        ContentLengthOwned::new(0),
        ContentLengthOwned::new(1),
        ContentLengthOwned::new(42),
        ContentLengthOwned::new(u64::MAX),
    ]);

    assert_ord_laws(&[
        AccessControlMaxAgeOwned::new(0),
        AccessControlMaxAgeOwned::new(60),
        AccessControlMaxAgeOwned::new(600),
    ]);

    // Cross-variant ordering: Registered ("DELETE", "GET", "POST") interleaved with Extension ("AA", "FOO", "ZZ").
    let methods: Vec<AccessControlRequestMethodOwned> = ["AA", "DELETE", "FOO", "GET", "POST", "ZZ"]
        .into_iter()
        .map(|method| AccessControlRequestMethodOwned::try_from(FieldValue::from_static(method)).unwrap())
        .collect();
    assert_ord_laws(&methods);

    let hosts: Vec<HostOwned> = ["a.example", "b.example", "b.example:443", "b.example:80"]
        .into_iter()
        .map(|host| HostOwned::try_from(FieldValue::from_static(host)).unwrap())
        .collect();
    assert_ord_laws(&hosts);

    let servers: Vec<ServerOwned> = ["alpha/1", "beta/1", "gamma/2"]
        .into_iter()
        .map(|s| ServerOwned::try_from(FieldValue::from_static(s)).unwrap())
        .collect();
    assert_ord_laws(&servers);

    let agents: Vec<UserAgentOwned> = ["alpha/1", "beta/1", "gamma/2"]
        .into_iter()
        .map(|s| UserAgentOwned::try_from(FieldValue::from_static(s)).unwrap())
        .collect();
    assert_ord_laws(&agents);
}
