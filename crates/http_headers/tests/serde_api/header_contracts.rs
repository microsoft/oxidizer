// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Serde validation and round-trip contracts for owned headers.

use http_headers::headers::{
    AcceptRanges, AccessControlAllowOrigin, Authorization, Basic, Bearer, CacheControl, CacheControlOwned, ContentLength,
    ContentLengthOwned, ContentRange, ContentSecurityPolicyOwned, ContentType, ContentTypeOwned, ETag, Host, IfMatch, IfMatchOwned,
    LastModified, Location, Range, SecWebSocketExtensionsOwned, SecWebSocketProtocol, Server, SetCookie, SetCookieOwned,
    StrictTransportSecurity, UserAgent,
};
use http_headers::sink::{EncodedValues, FieldSink};
use http_headers::{Field, FieldValue};

http_headers_simd_testing::define_test_map!();

fn round_trip_field_serde<H: Field>(wire: &str)
where
    H::Owned: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let mut source = TestMap::default();
    source
        .set_values(
            H::name(),
            EncodedValues::single(FieldValue::from_str(wire).expect("valid test wire")),
        )
        .expect("map accepts value");
    let owned = H::owned(&source).expect("owned decodes").expect("value is present");
    let json = serde_json::to_string(&owned).expect("serializes");
    let decoded: H::Owned = serde_json::from_str(&json).expect("deserializes");
    assert_eq!(decoded, owned, "{}", H::name());
}

#[test]
fn header_families_round_trip_through_serde() {
    round_trip_field_serde::<Authorization<Basic>>("Basic dXNlcjpwYXNz");
    round_trip_field_serde::<Authorization<Bearer>>("Bearer tok_123");
    round_trip_field_serde::<CacheControl>("public, max-age=60");
    round_trip_field_serde::<IfMatch>("\"v1\"");
    round_trip_field_serde::<LastModified>("Sun, 06 Nov 1994 08:49:37 GMT");
    round_trip_field_serde::<ContentLength>("42");
    round_trip_field_serde::<ContentType>("application/json; charset=utf-8");
    round_trip_field_serde::<AccessControlAllowOrigin>("https://example.com");
    round_trip_field_serde::<ETag>("\"etag-only\"");
    round_trip_field_serde::<Location>("https://example.com/next");
    round_trip_field_serde::<Host>("example.com:8080");
    round_trip_field_serde::<Server>("demo/1.0");
    round_trip_field_serde::<AcceptRanges>("bytes");
    round_trip_field_serde::<ContentRange>("bytes 0-9/100");
    round_trip_field_serde::<Range>("bytes=0-9");
    round_trip_field_serde::<StrictTransportSecurity>("max-age=31536000");
    round_trip_field_serde::<SetCookie>("sid=abc; Secure; HttpOnly");
    round_trip_field_serde::<UserAgent>("client/1.0");
    round_trip_field_serde::<SecWebSocketProtocol>("chat, superchat");
}

#[test]
fn serde_error_messages_duplicates_missing_fields_and_payloads() {
    for (json, message) in [
        ("{}", "missing field `bytes`"),
        (r#"{"bytes":[]}"#, "missing field `sensitivity`"),
        (r#"{"bytes":[],"bytes":[],"sensitivity":"NonSensitive"}"#, "duplicate field `bytes`"),
        (
            r#"{"bytes":[],"sensitivity":"Sensitive","sensitivity":"NonSensitive"}"#,
            "duplicate field `sensitivity`",
        ),
        (r#"{"bytes":"x","sensitivity":"NonSensitive"}"#, "field-value bytes"),
        ("[]", "invalid length 0"),
        ("[[]]", "invalid length 1"),
        ("true", "a field value with bytes and sensitivity"),
    ] {
        assert!(
            serde_json::from_str::<FieldValue>(json).unwrap_err().to_string().contains(message),
            "{json}"
        );
    }
    for json in [
        r#"{"bytes":[1,],"sensitivity":"NonSensitive"}"#,
        r#"{"bytes":[],"sensitivity":5}"#,
        r#"{"unknown":}"#,
    ] {
        assert!(serde_json::from_str::<FieldValue>(json).err().is_some());
    }
    let value: FieldValue = serde_json::from_str(r#"{"unknown":0,"bytes":[97,98],"sensitivity":"Sensitive"}"#).unwrap();
    assert_eq!(value.as_bytes(), b"ab");
    assert!(value.is_sensitive());
    assert!(
        serde_json::from_str::<CacheControlOwned>("[]")
            .unwrap_err()
            .to_string()
            .contains("an owned header must contain at least one field value")
    );
    assert!(
        serde_json::from_str::<EncodedValues>("true")
            .unwrap_err()
            .to_string()
            .contains("a sequence of field values")
    );
    let wire = std::iter::repeat_n("public", 1025).collect::<Vec<_>>().join(",");
    let json = serde_json::to_string(&[FieldValue::from_str(&wire).unwrap()]).unwrap();
    assert!(
        serde_json::from_str::<CacheControlOwned>(&json)
            .unwrap_err()
            .to_string()
            .contains("source limit exceeded")
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "deserializes 1024-parameter and 65537-byte serde inputs; serde error handling runs under Miri on smaller inputs"
)]
fn serde_preflight_limits_win_over_a_malformed_later_value() {
    macro_rules! early {
        ($owned:ty, $wire:expr) => {
            let first = serde_json::to_string(&FieldValue::from_str(&$wire).unwrap()).unwrap();
            let json = format!("[{first},{{}}]");
            let error = serde_json::from_str::<$owned>(&json).unwrap_err();
            assert!(error.to_string().contains("source limit exceeded"), "{error}");
        };
    }
    early!(CacheControlOwned, std::iter::repeat_n("public", 1025).collect::<Vec<_>>().join(","));
    early!(ContentLengthOwned, std::iter::repeat_n("1", 1025).collect::<Vec<_>>().join(","));
    early!(ContentTypeOwned, format!("text/plain{}", ";a=1".repeat(1024)));
    early!(IfMatchOwned, std::iter::repeat_n("\"x\"", 1025).collect::<Vec<_>>().join(","));
    early!(
        SecWebSocketExtensionsOwned,
        std::iter::repeat_n("x", 1025).collect::<Vec<_>>().join(",")
    );
    early!(SecWebSocketExtensionsOwned, format!("x{}", ";p".repeat(1024)));
    early!(SetCookieOwned, "a".repeat(65537));
    for invalid in [
        r"[[1]]",
        r#"[{"bytes":[97],"sensitivity":"NonSensitive"},true]"#,
        r#"{"bytes":[97],"sensitivity":"Sensitive","unknown":[}"#,
    ] {
        assert!(serde_json::from_str::<EncodedValues>(invalid).err().is_some());
    }
}

#[test]
fn opaque_policy_round_trips_through_serde() {
    let policy = ContentSecurityPolicyOwned::from_bytes(b"default-src 'self'").unwrap();
    let roundtrip: ContentSecurityPolicyOwned = serde_json::from_str(&serde_json::to_string(&policy).unwrap()).unwrap();
    assert_eq!(
        roundtrip.policy_strs().map(Result::unwrap).collect::<Vec<_>>(),
        ["default-src 'self'"]
    );
}
