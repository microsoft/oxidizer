// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Serde validation and round-trip contracts for owned headers.

use http_headers::FieldValue;
use http_headers::headers::{
    CacheControlOwned, ContentLengthOwned, ContentSecurityPolicyOwned, ContentTypeOwned, IfMatchOwned, SecWebSocketExtensionsOwned,
    SetCookieOwned,
};
use http_headers::sink::EncodedValues;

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
