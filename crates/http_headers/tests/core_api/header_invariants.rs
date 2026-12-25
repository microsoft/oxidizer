// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Cross-header sensitivity, Debug redaction, and `Eq`/`Hash`/`Ord` invariant tests.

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

use super::common::TestMap;

fn hash_of<T: Hash>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// Expected sensitivity of a decoded-and-re-encoded built-in header value.
///
/// - Always-sensitive headers (`Authorization`, `Location`, `Set-Cookie`) are
///   marked sensitive even when the input field line is unmarked (see
///   `docs/DESIGN.md`, secret-safe diagnostics).
/// - Canonical scalar/set owned types intentionally discard caller sensitivity
///   markers on decode because they retain only their parsed value: see the
///   owned-type rustdoc for `AccessControlAllowCredentialsOwned`,
///   `AccessControlMaxAgeOwned`, `ContentLengthOwned`, and
///   `SecWebSocketVersionOwned`.
/// - All other built-in headers preserve the input line's sensitivity marker.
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
fn assert_eq_hash_laws<T: Eq + Hash + Debug>(name: &FieldName, a1: &T, a2: &T, b: &T) {
    assert_eq!(a1, a1, "{name}: reflexivity failed");
    assert_eq!(a1, a2, "{name}: equal values must compare equal");
    assert_eq!(a2, a1, "{name}: symmetry failed");
    assert_eq!(hash_of(a1), hash_of(a2), "{name}: equal values must hash identically");
    assert_ne!(a1, b, "{name}: distinct values must compare unequal");
    assert_ne!(b, a1, "{name}: inequality symmetry failed");
}

#[expect(clippy::eq_op, reason = "explicitly tests PartialEq reflexivity law")]
fn assert_ord_laws<T: Ord + Debug>(items: &[T]) {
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

macro_rules! for_each_built_in_header_case {
    ($callback:ident) => {
        $callback!(Accept, "text/secretcanary", Some("application/json"), Some("secretcanary"));
        $callback!(AcceptEncoding, "secretcanary", Some("gzip"), Some("secretcanary"));
        $callback!(AcceptLanguage, "en-secret", Some("fr-FR"), Some("secret"));
        $callback!(AcceptRanges, "bytes", Some("secretcanary"), None);
        $callback!(AcceptRanges, "secretcanary", Some("none"), Some("secretcanary"));
        $callback!(AccessControlAllowCredentials, "true", None, None);
        $callback!(
            AccessControlAllowHeaders,
            "x-secretcanary",
            Some("content-type"),
            Some("secretcanary")
        );
        $callback!(AccessControlAllowMethods, "SECRETCANARY", Some("GET"), Some("SECRETCANARY"));
        $callback!(
            AccessControlAllowOrigin,
            "https://example.com:49151",
            Some("*"),
            Some("49151")
        );
        $callback!(
            AccessControlExposeHeaders,
            "x-secretcanary",
            Some("etag"),
            Some("secretcanary")
        );
        $callback!(AccessControlMaxAge, "600", Some("120"), None);
        $callback!(
            AccessControlRequestHeaders,
            "x-secretcanary",
            Some("content-type"),
            Some("secretcanary")
        );
        $callback!(AccessControlRequestMethod, "GET", Some("POST"), None);
        $callback!(AccessControlRequestMethod, "SECRETCANARY", Some("GET"), Some("SECRETCANARY"));
        $callback!(Allow, "SECRETCANARY", Some("GET"), Some("SECRETCANARY"));
        $callback!(
            Authorization<Basic>,
            "Basic c2VjcmV0Y2FuYXJ5OnB3",
            Some("Basic Zm9vOmJhcg=="),
            Some("c2VjcmV0Y2FuYXJ5")
        );
        $callback!(
            Authorization<Bearer>,
            "Bearer secretcanary",
            Some("Bearer other"),
            Some("secretcanary")
        );
        $callback!(
            CacheControl,
            "private, secretcanary=1",
            Some("no-store"),
            Some("secretcanary")
        );
        $callback!(ContentLength, "42", Some("100"), None);
        $callback!(ContentRange, "secretcanary 0-1/2", Some("bytes 0-1/2"), Some("secretcanary"));
        $callback!(
            ContentSecurityPolicy,
            "default-src 'self'; secretcanary",
            Some("default-src 'none'"),
            Some("secretcanary")
        );
        $callback!(
            ContentType,
            "application/secretcanary",
            Some("text/plain"),
            Some("secretcanary")
        );
        $callback!(ETag, "\"secretcanary\"", Some("W/\"other\""), Some("secretcanary"));
        $callback!(Host, "secretcanary.example:443", Some("other.example"), Some("secretcanary"));
        $callback!(IfMatch, "\"secretcanary\"", Some("*"), Some("secretcanary"));
        // Date headers format `SystemTime` rather than wire text; do not use a wire-year canary.
        $callback!(
            IfModifiedSince,
            "Sun, 06 Nov 1994 08:49:37 GMT",
            Some("Mon, 07 Nov 1994 08:49:37 GMT"),
            None
        );
        $callback!(IfNoneMatch, "\"secretcanary\"", Some("*"), Some("secretcanary"));
        $callback!(IfRange, "\"secretcanary\"", Some("\"other\""), Some("secretcanary"));
        $callback!(
            IfUnmodifiedSince,
            "Sun, 06 Nov 1994 08:49:37 GMT",
            Some("Mon, 07 Nov 1994 08:49:37 GMT"),
            None
        );
        $callback!(
            LastModified,
            "Sun, 06 Nov 1994 08:49:37 GMT",
            Some("Mon, 07 Nov 1994 08:49:37 GMT"),
            None
        );
        $callback!(Location, "/secretcanary/path", Some("/other"), Some("secretcanary"));
        $callback!(Range, "secretcanary=0-1", Some("bytes=0-1"), Some("secretcanary"));
        $callback!(ReferrerPolicy, "no-referrer", Some("same-origin"), Some("no-referrer"));
        $callback!(
            SecWebSocketAccept,
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=",
            Some("AAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            Some("s3pPLMBi")
        );
        $callback!(
            SecWebSocketExtensions,
            "secretcanary",
            Some("permessage-deflate"),
            Some("secretcanary")
        );
        $callback!(
            SecWebSocketKey,
            "dGhlIHNhbXBsZSBub25jZQ==",
            Some("AAAAAAAAAAAAAAAAAAAAAA=="),
            Some("dGhlIHNh")
        );
        $callback!(SecWebSocketProtocol, "secretcanary", Some("chat"), Some("secretcanary"));
        $callback!(SecWebSocketVersion, "13", Some("8"), None);
        $callback!(Server, "secretcanary/1.0", Some("other/2.0"), Some("secretcanary"));
        $callback!(SetCookie, "secretcanary=1", Some("other=2"), Some("secretcanary"));
        $callback!(
            StrictTransportSecurity,
            "max-age=60; secretcanary",
            Some("max-age=30"),
            Some("secretcanary")
        );
        $callback!(UserAgent, "secretcanary/1.0", Some("other/2.0"), Some("secretcanary"));
        $callback!(Vary, "x-secretcanary", Some("*"), Some("secretcanary"));
        $callback!(XContentTypeOptions, "nosniff", None, Some("nosniff"));
    };
}

macro_rules! check_sensitivity_forwarding {
    ($header:ty, $sample_a:expr, $_sample_b:expr, $_canary:expr) => {{
        let name = <$header as Field>::name();
        let sample_a: &'static str = $sample_a;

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
    }};
}

macro_rules! check_debug_redaction {
    ($header:ty, $sample_a:expr, $_sample_b:expr, $canary:expr) => {{
        let name = <$header as Field>::name();
        let sample_a: &'static str = $sample_a;
        let canary: Option<&'static str> = $canary;

        if let Some(canary_str) = canary {
            for input_sensitive in [false, true] {
                let expected = expected_sensitivity(name, input_sensitive);
                if !expected {
                    continue;
                }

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
                let owned_debug = format!("{owned:?}");
                let view_debug = format!("{view:?}");
                assert!(
                    !owned_debug.contains(canary_str),
                    "{name} Owned Debug leaked sensitive canary {canary_str:?} (input_sensitive={input_sensitive}): {owned_debug}"
                );
                assert!(
                    !view_debug.contains(canary_str),
                    "{name} View Debug leaked sensitive canary {canary_str:?} (input_sensitive={input_sensitive}): {view_debug}"
                );
            }
        }
    }};
}

macro_rules! check_eq_hash_laws {
    ($header:ty, $sample_a:expr, $sample_b:expr, $_canary:expr) => {{
        let name = <$header as Field>::name();
        let sample_a: &'static str = $sample_a;
        let sample_b: Option<&'static str> = $sample_b;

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
        assert_eq!(a1, a1, "{name}: reflexivity failed");
        assert_eq!(a1, a2, "{name}: equal independent decodes must compare equal");
        assert_eq!(
            hash_of(&a1),
            hash_of(&a2),
            "{name}: equal independent decodes must hash identically"
        );

        if let Some(sample_b) = sample_b {
            let mut source_b = TestMap::default();
            source_b
                .set_values(name, EncodedValues::single(FieldValue::from_static(sample_b)))
                .unwrap();
            let b = <$header as Field>::owned(&source_b).unwrap().unwrap();
            assert_eq_hash_laws(name, &a1, &a2, &b);
        }
    }};
}

#[test]
fn built_in_headers_follow_sensitivity_forwarding_policy() {
    for_each_built_in_header_case!(check_sensitivity_forwarding);
}

#[test]
fn built_in_headers_redact_sensitive_debug_output() {
    for_each_built_in_header_case!(check_debug_redaction);

    // Confirm the Access-Control-Allow-Origin port canary is actually rendered
    // when unmarked so the sensitive redaction assertion above is non-vacuous.
    let mut unmarked = TestMap::default();
    unmarked
        .set_values(
            &FieldName::AccessControlAllowOrigin,
            EncodedValues::single(FieldValue::from_static("https://example.com:49151")),
        )
        .unwrap();
    let owned = AccessControlAllowOrigin::owned(&unmarked).unwrap().unwrap();
    let view = AccessControlAllowOrigin::view(&unmarked).unwrap().unwrap();
    assert!(format!("{owned:?}").contains("49151"));
    assert!(format!("{view:?}").contains("49151"));

    // Confirm Access-Control-Request-Method renders the method when unmarked.
    let mut unmarked_method = TestMap::default();
    unmarked_method
        .set_values(
            &FieldName::AccessControlRequestMethod,
            EncodedValues::single(FieldValue::from_static("PATCH")),
        )
        .unwrap();
    let method_owned = AccessControlRequestMethod::owned(&unmarked_method).unwrap().unwrap();
    let method_view = AccessControlRequestMethod::view(&unmarked_method).unwrap().unwrap();
    assert!(format!("{method_owned:?}").contains("PATCH"));
    assert!(format!("{method_view:?}").contains("PATCH"));
}

#[test]
fn built_in_headers_obey_eq_and_hash_laws() {
    for_each_built_in_header_case!(check_eq_hash_laws);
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
