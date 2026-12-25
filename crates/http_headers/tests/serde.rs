// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Serde round-trip and validation coverage for owned header data.

#![cfg(feature = "headers-all")]
#![cfg(feature = "serde")]
#![expect(clippy::assertions_on_result_states, reason = "rejection is the complete contract under test")]
#![expect(
    clippy::string_lit_as_bytes,
    reason = "string literals keep the exhaustive byte-oriented table readable"
)]
#![expect(clippy::unwrap_used, reason = "test failures provide sufficient context")]

use std::any::type_name;
use std::fmt::Debug;

use http_headers::headers::*;
use http_headers::sink::EncodedValues;
use http_headers::source::{FieldLines, FieldSource, MAX_CUSTOM_FIELD_BYTES, MAX_CUSTOM_FIELD_LINES, MAX_CUSTOM_LIST_ITEMS};
use http_headers::{DecodeErrorKind, DecodeMode, Field, FieldName, FieldSensitivity, FieldValue};
use serde::de::value::{BorrowedBytesDeserializer, Error as ValueError};
use serde::de::{DeserializeOwned, DeserializeSeed, EnumAccess, IntoDeserializer, MapAccess, SeqAccess, VariantAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, forward_to_deserialize_any};

struct Values(Vec<FieldValue>);

impl FieldSource for Values {
    fn lines(&self, name: &'static FieldName) -> Option<FieldLines<'_>> {
        FieldLines::from_slice(name, &self.0)
    }
}

fn assert_owned_round_trip<H>(lines: &[&[u8]])
where
    H: Field,
    H::Owned: Clone + Debug + Eq + DeserializeOwned + Serialize,
{
    let source = Values(lines.iter().map(|line| FieldValue::from_bytes(line).unwrap()).collect());
    let original = H::owned(&source).unwrap().unwrap();
    let json = serde_json::to_string(&original).unwrap();
    let decoded: H::Owned = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, original, "decoded value mismatch for {}", H::name());
    assert_eq!(serde_json::to_value(decoded).unwrap(), serde_json::to_value(original).unwrap());
}

#[test]
fn every_owned_header_round_trips_through_validated_field_values() {
    macro_rules! cases {
        ($(($header:ty, $($line:expr),+)),+ $(,)?) => {
            $(assert_owned_round_trip::<$header>(&[$($line.as_bytes()),+]));+
        };
    }

    cases!(
        (CacheControl, "public, max-age=60"),
        (Accept, "text/html"),
        (AcceptEncoding, "gzip"),
        (AcceptLanguage, "en-US"),
        (Allow, "GET, POST"),
        (Host, "example.com:443"),
        (Server, "example/1.0"),
        (Vary, "accept-encoding"),
        (AcceptRanges, "bytes"),
        (ContentRange, "bytes 0-9/10"),
        (Range, "bytes=0-9"),
        (ETag, "\"tag\""),
        (Location, "/next"),
        (UserAgent, "example-client/1.0"),
        (ContentType, "text/plain; charset=utf-8"),
        (IfMatch, "\"tag\""),
        (IfNoneMatch, "*"),
        (IfModifiedSince, "Sun, 06 Nov 1994 08:49:37 GMT"),
        (IfUnmodifiedSince, "Sun, 06 Nov 1994 08:49:37 GMT"),
        (IfRange, "\"tag\""),
        (LastModified, "Sun, 06 Nov 1994 08:49:37 GMT"),
        (AccessControlAllowCredentials, "true"),
        (AccessControlAllowHeaders, "content-type, x-request-id"),
        (AccessControlAllowMethods, "GET, POST"),
        (AccessControlAllowOrigin, "https://example.com"),
        (AccessControlExposeHeaders, "etag, x-request-id"),
        (AccessControlMaxAge, "600"),
        (AccessControlRequestHeaders, "content-type"),
        (AccessControlRequestMethod, "POST"),
        (ContentSecurityPolicy, "default-src 'self'"),
        (ReferrerPolicy, "no-referrer"),
        (StrictTransportSecurity, "max-age=31536000; includeSubDomains"),
        (XContentTypeOptions, "nosniff"),
        (SecWebSocketAccept, "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="),
        (SecWebSocketExtensions, "permessage-deflate"),
        (SecWebSocketKey, "dGhlIHNhbXBsZSBub25jZQ=="),
        (SecWebSocketProtocol, "chat"),
        (SecWebSocketVersion, "13"),
        (Authorization<Basic>, "Basic dXNlcjpwYXNz"),
        (Authorization<Bearer>, "Bearer token"),
        (ContentLength, "42"),
        (SetCookie, "session=abc; Path=/", "theme=dark; Path=/"),
    );
}

#[test]
fn core_types_preserve_names_bytes_sensitivity_and_line_boundaries() {
    let name = FieldName::try_from_bytes("X-Example").unwrap();
    let decoded_name: FieldName = serde_json::from_str(&serde_json::to_string(&name).unwrap()).unwrap();
    assert_eq!(decoded_name.as_str(), "x-example");

    let binary = FieldValue::from_bytes(b"text\x80")
        .unwrap()
        .with_sensitivity(FieldSensitivity::Sensitive);
    let decoded_binary: FieldValue = serde_json::from_str(&serde_json::to_string(&binary).unwrap()).unwrap();
    assert_eq!(decoded_binary.as_bytes(), b"text\x80");
    assert!(decoded_binary.is_sensitive());

    let values = EncodedValues::from_vec(vec![
        FieldValue::from_static("first"),
        FieldValue::from_static("second").with_sensitivity(FieldSensitivity::Sensitive),
    ]);
    let decoded_values: EncodedValues = serde_json::from_str(&serde_json::to_string(&values).unwrap()).unwrap();
    let decoded_values = decoded_values.into_iter().collect::<Vec<_>>();
    assert_eq!(decoded_values.len(), 2);
    assert_eq!(decoded_values[0].as_bytes(), b"first");
    assert_eq!(decoded_values[1].as_bytes(), b"second");
    assert!(decoded_values[1].is_sensitive());
}

#[cfg(feature = "http")]
#[test]
fn http_field_names_round_trip_through_serde() {
    let name = FieldName::from(http::HeaderName::from_lowercase(b"x\"y").unwrap());
    let decoded: FieldName = serde_json::from_str(&serde_json::to_string(&name).unwrap()).unwrap();
    assert_eq!(decoded, name);
}

#[test]
fn repeated_cache_and_range_lines_round_trip_without_collapsing() {
    for (name, values) in [
        (
            &FieldName::CacheControl,
            vec![FieldValue::from_static("public"), FieldValue::from_static("max-age=60")],
        ),
        (
            &FieldName::AcceptRanges,
            vec![FieldValue::from_static("bytes"), FieldValue::from_static("items")],
        ),
    ] {
        let expected = serde_json::to_value(&values).unwrap();
        let source = Values(values);
        if name == &FieldName::CacheControl {
            let original = CacheControl::owned(&source).unwrap().unwrap();
            assert_eq!(serde_json::to_value(&original).unwrap(), expected);
            let decoded: CacheControlOwned = serde_json::from_value(expected).unwrap();
            assert_eq!(serde_json::to_value(decoded).unwrap(), serde_json::to_value(original).unwrap());
        } else {
            let original = AcceptRanges::owned(&source).unwrap().unwrap();
            assert_eq!(serde_json::to_value(&original).unwrap(), expected);
            let decoded: AcceptRangesOwned = serde_json::from_value(expected).unwrap();
            assert_eq!(serde_json::to_value(decoded).unwrap(), serde_json::to_value(original).unwrap());
        }
    }

    let none = AcceptRangesOwned::none();
    let expected = serde_json::to_value([FieldValue::from_static("none")]).unwrap();
    assert_eq!(serde_json::to_value(none).unwrap(), expected);
}

fn assert_relaxed_round_trip<H>(wire: &'static [u8])
where
    H: Field,
    H::Owned: Debug + Eq + DeserializeOwned + Serialize,
{
    let source = Values(vec![FieldValue::from_bytes(wire).unwrap()]);
    assert!(
        H::owned(&source).is_err(),
        "{} must reject relaxed fixture in strict mode",
        H::name()
    );
    let original = H::owned_with(&source, DecodeMode::Relaxed).unwrap().unwrap();
    let json = serde_json::to_string(&original).unwrap();
    let decoded: H::Owned = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, original, "relaxed serde round-trip mismatch for {}", H::name());
}

#[test]
fn relaxed_owned_values_round_trip_through_serde() {
    assert_relaxed_round_trip::<Accept>(b"text/html; q = .12345");
    assert_relaxed_round_trip::<AcceptEncoding>(b"gzip; q=.5");
    assert_relaxed_round_trip::<AcceptLanguage>(b"en-US; Q = 1.0000");
    assert_relaxed_round_trip::<ContentRange>(b"bytes 0 - 499 / 1234");
    assert_relaxed_round_trip::<ContentType>(b"text / html");
    assert_relaxed_round_trip::<ETag>(b"w/\"revision\"");
    assert_relaxed_round_trip::<Host>("münich.example:443".as_bytes());
    assert_relaxed_round_trip::<IfMatch>(b"w/\"revision\"");
    assert_relaxed_round_trip::<IfModifiedSince>(b" Sun, 6 Nov 1994 8:49:37 UTC ");
    assert_relaxed_round_trip::<IfNoneMatch>(b"w/\"revision\"");
    assert_relaxed_round_trip::<IfRange>(b" Tue, 8 Nov 1994 8:49:37 UTC ");
    assert_relaxed_round_trip::<IfUnmodifiedSince>(b" Sun, 6 Nov 1994 8:49:37 UTC ");
    assert_relaxed_round_trip::<LastModified>(b" Sun, 6 Nov 1994 8:49:37 UTC ");
    assert_relaxed_round_trip::<Location>(br"/a\b\c");
    assert_relaxed_round_trip::<Range>(b"bytes = 0 - 499");
}

fn assert_rejects_with<T: DeserializeOwned>(payload: &str, expected: &str) {
    let err = serde_json::from_str::<T>(payload).err().unwrap();
    let msg = err.to_string();
    let core_msg = msg.split(" at line ").next().unwrap_or(&msg);
    assert_eq!(
        core_msg,
        expected,
        "{} rejected payload {payload} with unexpected error: {msg}",
        type_name::<T>()
    );
}

fn header_error<H: Field>(kind: DecodeErrorKind) -> String {
    format!("invalid {} header: {kind}", H::name().as_str())
}

fn header_error_at<H: Field>(kind: DecodeErrorKind, index: usize) -> String {
    format!("invalid {} header: {kind} at value {index}", H::name().as_str())
}

#[test]
fn typed_deserialization_reuses_header_validation() {
    const INVALID_FIELD_VALUE: &str = "invalid HTTP field value";
    const INVALID_FIELD_NAME: &str = "invalid HTTP field name";
    const EMPTY_OWNED_HEADER: &str = "an owned header must contain at least one field value";

    // Invalid wire byte (`\n`, byte 10) must be rejected by FieldValue validation before header parsing.
    let crlf_payload = r#"[{"bytes":[10],"sensitivity":"NonSensitive"}]"#;
    // Syntactically invalid ASCII payload (spaces/illegal punctuation) for header grammar validation.
    let bad_grammar = serde_json::to_string(&[FieldValue::from_static("@@@ bad === value !!!")]).unwrap();

    macro_rules! check_negative {
        ($(($header:ty, $kind:ident $(, at $index:literal)?)),+ $(,)?) => {
            $(
                assert_rejects_with::<<$header as Field>::Owned>(crlf_payload, INVALID_FIELD_VALUE);
                let expected = check_negative!(@msg $header, DecodeErrorKind::$kind $(, $index)?);
                assert_rejects_with::<<$header as Field>::Owned>(&bad_grammar, &expected);
            )+
        };
        (@msg $header:ty, $kind:expr) => {
            header_error::<$header>($kind)
        };
        (@msg $header:ty, $kind:expr, $index:literal) => {
            header_error_at::<$header>($kind, $index)
        };
    }

    check_negative!(
        (CacheControl, InvalidToken),
        (Accept, InvalidSyntax),
        (AcceptEncoding, InvalidToken),
        (AcceptLanguage, InvalidToken),
        (Allow, InvalidToken),
        (Host, InvalidSyntax),
        (Vary, InvalidToken),
        (AcceptRanges, InvalidToken),
        (ContentRange, InvalidToken),
        (Range, InvalidToken),
        (ETag, InvalidSyntax),
        (Location, InvalidSyntax),
        (ContentType, InvalidToken),
        (IfMatch, InvalidSyntax, at 0),
        (IfNoneMatch, InvalidSyntax, at 0),
        (IfModifiedSince, InvalidSyntax),
        (IfUnmodifiedSince, InvalidSyntax),
        (IfRange, InvalidSyntax),
        (LastModified, InvalidSyntax),
        (AccessControlAllowCredentials, InvalidSyntax),
        (AccessControlAllowHeaders, InvalidToken, at 0),
        (AccessControlAllowMethods, InvalidToken, at 0),
        (AccessControlAllowOrigin, InvalidSyntax),
        (AccessControlExposeHeaders, InvalidToken, at 0),
        (AccessControlMaxAge, InvalidNumber),
        (AccessControlRequestHeaders, InvalidToken, at 0),
        (AccessControlRequestMethod, InvalidToken),
        (ReferrerPolicy, InvalidToken),
        (StrictTransportSecurity, InvalidSyntax),
        (XContentTypeOptions, InvalidSyntax),
        (SecWebSocketAccept, InvalidSyntax),
        (SecWebSocketExtensions, InvalidToken),
        (SecWebSocketKey, InvalidSyntax),
        (SecWebSocketProtocol, InvalidToken),
        (SecWebSocketVersion, InvalidSyntax),
        (Authorization<Basic>, InvalidSyntax),
        (Authorization<Bearer>, InvalidSyntax),
        (ContentLength, InvalidNumber, at 0),
    );
    let multiple_values = r#"[{"bytes":[116,101,120,116,47,112,108,97,105,110],"sensitivity":"NonSensitive"},{"bytes":[116,101,120,116,47,104,116,109,108],"sensitivity":"NonSensitive"}]"#;

    // Headers whose grammars accept arbitrary field-value VCHAR still reject
    // illegal field bytes, empty line arrays, and header-specific structural violations.
    assert_rejects_with::<ContentSecurityPolicyOwned>(crlf_payload, INVALID_FIELD_VALUE);
    assert_rejects_with::<ContentSecurityPolicyOwned>("[]", EMPTY_OWNED_HEADER);
    assert_rejects_with::<ServerOwned>(crlf_payload, INVALID_FIELD_VALUE);
    assert_rejects_with::<ServerOwned>("[]", EMPTY_OWNED_HEADER);
    assert_rejects_with::<ServerOwned>(multiple_values, &header_error::<Server>(DecodeErrorKind::UnexpectedMultipleValues));
    assert_rejects_with::<UserAgentOwned>(crlf_payload, INVALID_FIELD_VALUE);
    assert_rejects_with::<UserAgentOwned>("[]", EMPTY_OWNED_HEADER);
    assert_rejects_with::<UserAgentOwned>(
        multiple_values,
        &header_error::<UserAgent>(DecodeErrorKind::UnexpectedMultipleValues),
    );
    assert_rejects_with::<SetCookieOwned>(crlf_payload, INVALID_FIELD_VALUE);
    assert_rejects_with::<SetCookieOwned>(
        r#"[{"bytes":[],"sensitivity":"Sensitive"}]"#,
        &header_error::<SetCookie>(DecodeErrorKind::InvalidSyntax),
    );
    assert_rejects_with::<ContentTypeOwned>(
        multiple_values,
        &header_error::<ContentType>(DecodeErrorKind::UnexpectedMultipleValues),
    );

    let invalid_name = serde_json::to_string("bad\nname").unwrap();
    assert_rejects_with::<FieldName>(&invalid_name, INVALID_FIELD_NAME);
    let oversized_name = serde_json::to_string(&"a".repeat(1024 * 64)).unwrap();
    assert_rejects_with::<FieldName>(&oversized_name, INVALID_FIELD_NAME);

    let extension_method = AccessControlRequestMethodOwned::try_from("CUSTOM").unwrap();
    let extension_json = serde_json::to_string(&extension_method).unwrap();
    let decoded_extension: AccessControlRequestMethodOwned = serde_json::from_str(&extension_json).unwrap();
    assert_eq!(decoded_extension.method().unwrap().as_str(), "CUSTOM");
}

#[test]
#[cfg_attr(miri, ignore = "21-header over-limit JSON matrix is covered natively")]
fn all_21_list_budget_headers_fail_fast_before_reading_trailing_element() {
    fn over_limit_payload(delimiter: char, item: &str) -> String {
        let count = MAX_CUSTOM_LIST_ITEMS + 1;
        let mut wire = String::with_capacity(count * (item.len() + 1));
        for idx in 0..count {
            if idx > 0 {
                wire.push(delimiter);
            }
            wire.push_str(item);
        }
        let first = serde_json::to_string(&FieldValue::from_bytes(wire.as_bytes()).unwrap()).unwrap();
        // Second element `{}` is intentionally missing `bytes`/`sensitivity`; streaming fail-fast must reject element 0 first.
        format!("[{first},{{}}]")
    }

    fn assert_fails_fast_case<H>(payload: &str, case: Option<&str>)
    where
        H: Field,
        H::Owned: DeserializeOwned,
    {
        let label = case.map_or_else(
            || H::name().as_str().to_owned(),
            |detail| format!("{} ({detail})", H::name().as_str()),
        );
        let err = serde_json::from_str::<H::Owned>(payload)
            .err()
            .unwrap_or_else(|| panic!("{label} must reject over-limit list"));
        let msg = err.to_string();
        let core_msg = msg.split(" at line ").next().unwrap_or(&msg);
        let expected = format!("invalid {} header: {}", H::name().as_str(), DecodeErrorKind::SourceLimitExceeded);
        assert_eq!(
            core_msg, expected,
            "{label} must fail fast on list budget instead of reporting an unrelated error: {msg}"
        );
    }

    fn assert_fails_fast<H>(payload: &str)
    where
        H: Field,
        H::Owned: DeserializeOwned,
    {
        assert_fails_fast_case::<H>(payload, None);
    }

    let comma_tokens = over_limit_payload(',', "a");
    let comma_digits = over_limit_payload(',', "1");
    let comma_etags = over_limit_payload(',', "\"a\"");
    let range_header = {
        let mut wire = String::from("bytes=");
        for idx in 0..=MAX_CUSTOM_LIST_ITEMS {
            if idx > 0 {
                wire.push(',');
            }
            wire.push_str("0-1");
        }
        let first = serde_json::to_string(&FieldValue::from_bytes(wire.as_bytes()).unwrap()).unwrap();
        format!("[{first},{{}}]")
    };
    let semicolon_ct = {
        let mut wire = String::from("text/plain");
        for _ in 0..=MAX_CUSTOM_LIST_ITEMS {
            wire.push_str(";a=1");
        }
        let first = serde_json::to_string(&FieldValue::from_bytes(wire.as_bytes()).unwrap()).unwrap();
        format!("[{first},{{}}]")
    };
    let semicolon_hsts = {
        let mut wire = String::from("max-age=60");
        for _ in 0..=MAX_CUSTOM_LIST_ITEMS {
            wire.push_str(";a=1");
        }
        let first = serde_json::to_string(&FieldValue::from_bytes(wire.as_bytes()).unwrap()).unwrap();
        format!("[{first},{{}}]")
    };
    let semicolon_ws_ext = {
        let mut wire = String::from("ext");
        for _ in 0..=MAX_CUSTOM_LIST_ITEMS {
            wire.push_str(";a=1");
        }
        let first = serde_json::to_string(&FieldValue::from_bytes(wire.as_bytes()).unwrap()).unwrap();
        format!("[{first},{{}}]")
    };

    // All 15 comma-budgeted headers
    assert_fails_fast::<CacheControl>(&comma_tokens);
    assert_fails_fast::<Accept>(&over_limit_payload(',', "a/b"));
    assert_fails_fast::<AcceptEncoding>(&comma_tokens);
    assert_fails_fast::<AcceptLanguage>(&comma_tokens);
    assert_fails_fast::<Allow>(&comma_tokens);
    assert_fails_fast::<Vary>(&comma_tokens);
    assert_fails_fast::<AcceptRanges>(&comma_tokens);
    assert_fails_fast::<Range>(&range_header);
    assert_fails_fast::<AccessControlAllowHeaders>(&comma_tokens);
    assert_fails_fast::<AccessControlAllowMethods>(&comma_tokens);
    assert_fails_fast::<AccessControlExposeHeaders>(&comma_tokens);
    assert_fails_fast::<AccessControlRequestHeaders>(&comma_tokens);
    assert_fails_fast::<ReferrerPolicy>(&over_limit_payload(',', "no-referrer"));
    assert_fails_fast::<SecWebSocketProtocol>(&comma_tokens);
    assert_fails_fast::<SecWebSocketVersion>(&comma_digits);

    // ContentLength (comma, skip_empty = false)
    assert_fails_fast::<ContentLength>(&comma_digits);

    // ContentType & StrictTransportSecurity (semicolon)
    assert_fails_fast::<ContentType>(&semicolon_ct);
    assert_fails_fast::<StrictTransportSecurity>(&semicolon_hsts);

    // IfMatch & IfNoneMatch (comma, escapes = false)
    assert_fails_fast::<IfMatch>(&comma_etags);
    assert_fails_fast::<IfNoneMatch>(&comma_etags);

    // SecWebSocketExtensions (both comma and semicolon budgets)
    assert_fails_fast_case::<SecWebSocketExtensions>(&comma_tokens, Some("comma"));
    assert_fails_fast_case::<SecWebSocketExtensions>(&semicolon_ws_ext, Some("semicolon"));
}

#[test]
fn empty_set_cookie_round_trips_without_becoming_absent() {
    let json = serde_json::to_string(&SetCookieOwned::new()).unwrap();
    let decoded: SetCookieOwned = serde_json::from_str(&json).unwrap();
    assert!(decoded.is_empty());
}

#[test]
fn fixed_payloads_pin_the_successful_serde_representation() {
    const NAME: &str = r#""x-example""#;
    const SENSITIVE_BINARY: &str = r#"{"bytes":[116,101,120,116,128],"sensitivity":"Sensitive"}"#;
    const ENCODED_VALUES: &str =
        r#"[{"bytes":[102,105,114,115,116],"sensitivity":"NonSensitive"},{"bytes":[115,101,99,111,110,100],"sensitivity":"Sensitive"}]"#;
    const USER_AGENT: &str =
        r#"[{"bytes":[101,120,97,109,112,108,101,45,99,108,105,101,110,116,47,49,46,48],"sensitivity":"NonSensitive"}]"#;
    const ACCEPT: &str = r#"[{"bytes":[116,101,120,116,47,104,116,109,108],"sensitivity":"NonSensitive"},{"bytes":[97,112,112,108,105,99,97,116,105,111,110,47,106,115,111,110],"sensitivity":"NonSensitive"}]"#;
    const SET_COOKIE: &str = r#"[{"bytes":[115,101,115,115,105,111,110,61,97,98,99],"sensitivity":"Sensitive"},{"bytes":[116,104,101,109,101,61,100,97,114,107],"sensitivity":"Sensitive"}]"#;

    let name: FieldName = serde_json::from_str(NAME).unwrap();
    assert_eq!(name.as_str(), "x-example");
    assert_eq!(serde_json::to_string(&name).unwrap(), NAME);

    let binary: FieldValue = serde_json::from_str(SENSITIVE_BINARY).unwrap();
    assert_eq!(binary.as_bytes(), b"text\x80");
    assert!(binary.is_sensitive());
    assert_eq!(serde_json::to_string(&binary).unwrap(), SENSITIVE_BINARY);

    let values: EncodedValues = serde_json::from_str(ENCODED_VALUES).unwrap();
    let lines = values.iter().collect::<Vec<_>>();
    assert_eq!(lines[0].as_bytes(), b"first");
    assert_eq!(lines[1].as_bytes(), b"second");
    assert!(!lines[0].is_sensitive());
    assert!(lines[1].is_sensitive());
    assert_eq!(serde_json::to_string(&values).unwrap(), ENCODED_VALUES);

    let user_agent: UserAgentOwned = serde_json::from_str(USER_AGENT).unwrap();
    assert_eq!(user_agent.as_bytes(), b"example-client/1.0");
    assert_eq!(serde_json::to_string(&user_agent).unwrap(), USER_AGENT);

    let accept: AcceptOwned = serde_json::from_str(ACCEPT).unwrap();
    assert_eq!(
        accept.values().map(http_headers::FieldValueRef::as_bytes).collect::<Vec<_>>(),
        [b"text/html".as_slice(), b"application/json".as_slice()]
    );
    assert_eq!(serde_json::to_string(&accept).unwrap(), ACCEPT);

    let cookies: SetCookieOwned = serde_json::from_str(SET_COOKIE).unwrap();
    assert_eq!(
        cookies.iter().map(FieldValue::as_bytes).collect::<Vec<_>>(),
        [b"session=abc".as_slice(), b"theme=dark".as_slice()]
    );
    assert!(cookies.iter().all(FieldValue::is_sensitive));
    assert_eq!(serde_json::to_string(&cookies).unwrap(), SET_COOKIE);
}

struct HostileBytesDeserializer {
    remaining: usize,
    reported: usize,
}

struct HostileBytesAccess {
    remaining: usize,
    reported: usize,
}

impl<'de> SeqAccess<'de> for HostileBytesAccess {
    type Error = ValueError;

    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        seed.deserialize(b'a'.into_deserializer()).map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.reported)
    }
}

impl<'de> Deserializer<'de> for HostileBytesDeserializer {
    type Error = ValueError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_seq(HostileBytesAccess {
            remaining: self.remaining,
            reported: self.reported,
        })
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf
        option unit unit_struct newtype_struct tuple tuple_struct map struct enum identifier
        ignored_any
    }
}

struct HostileFieldValueDeserializer {
    byte_count: usize,
    byte_hint: usize,
}

struct HostileFieldValueMap {
    state: u8,
    byte_count: usize,
    byte_hint: usize,
}

impl<'de> MapAccess<'de> for HostileFieldValueMap {
    type Error = ValueError;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error> {
        let key = match self.state {
            0 => "ignored",
            1 => "bytes",
            2 => "sensitivity",
            _ => return Ok(None),
        };
        self.state += 1;
        seed.deserialize(BorrowedBytesDeserializer::new(key.as_bytes())).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Self::Error> {
        match self.state {
            1 => seed.deserialize(0_u8.into_deserializer()),
            2 => seed.deserialize(HostileBytesDeserializer {
                remaining: self.byte_count,
                reported: self.byte_hint,
            }),
            3 => seed.deserialize("NonSensitive".into_deserializer()),
            _ => Err(serde::de::Error::custom("value requested without a key")),
        }
    }
}

impl<'de> Deserializer<'de> for HostileFieldValueDeserializer {
    type Error = ValueError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_map(visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_map(HostileFieldValueMap {
            state: 0,
            byte_count: self.byte_count,
            byte_hint: self.byte_hint,
        })
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_map(visitor)
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf
        option unit unit_struct newtype_struct seq tuple tuple_struct enum identifier ignored_any
    }
}

struct HostileValuesDeserializer {
    remaining: usize,
    reported: usize,
    byte_count: usize,
    byte_hint: usize,
}

impl<'de> SeqAccess<'de> for HostileValuesDeserializer {
    type Error = ValueError;

    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        seed.deserialize(HostileFieldValueDeserializer {
            byte_count: self.byte_count,
            byte_hint: self.byte_hint,
        })
        .map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.reported)
    }
}

impl<'de> Deserializer<'de> for HostileValuesDeserializer {
    type Error = ValueError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_seq(self)
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf
        option unit unit_struct newtype_struct tuple tuple_struct map struct enum identifier
        ignored_any
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "hostile real-limit allocation breadth is covered natively and by cargo careful; compact serde diagnostics remain interpreted"
)]
fn hostile_collection_hints_cannot_drive_unbounded_deserialization_allocations() {
    let valid = EncodedValues::deserialize(HostileValuesDeserializer {
        remaining: 1,
        reported: usize::MAX,
        byte_count: 1,
        byte_hint: usize::MAX,
    })
    .unwrap();
    assert_eq!(valid.iter().next().unwrap().as_bytes(), b"a");

    for (byte_limit, extra_byte, line_limit, extra_line) in [
        (65_536, 65_537, 128, 129),
        (
            MAX_CUSTOM_FIELD_BYTES,
            MAX_CUSTOM_FIELD_BYTES + 1,
            MAX_CUSTOM_FIELD_LINES,
            MAX_CUSTOM_FIELD_LINES + 1,
        ),
    ] {
        let byte_boundary = FieldValue::deserialize(HostileFieldValueDeserializer {
            byte_count: byte_limit,
            byte_hint: usize::MAX,
        })
        .unwrap();
        assert_eq!(byte_boundary.as_bytes().len(), byte_limit);

        let oversized_bytes = FieldValue::deserialize(HostileFieldValueDeserializer {
            byte_count: extra_byte,
            byte_hint: usize::MAX,
        })
        .unwrap();
        assert_eq!(oversized_bytes.as_bytes().len(), extra_byte);

        let line_boundary = EncodedValues::deserialize(HostileValuesDeserializer {
            remaining: line_limit,
            reported: usize::MAX,
            byte_count: 0,
            byte_hint: usize::MAX,
        })
        .unwrap();
        assert_eq!(line_boundary.len(), line_limit);

        let oversized_lines = EncodedValues::deserialize(HostileValuesDeserializer {
            remaining: extra_line,
            reported: usize::MAX,
            byte_count: 0,
            byte_hint: usize::MAX,
        })
        .unwrap();
        assert_eq!(oversized_lines.len(), extra_line);

        let oversized_typed_bytes = UserAgentOwned::deserialize(HostileValuesDeserializer {
            remaining: 1,
            reported: usize::MAX,
            byte_count: extra_byte,
            byte_hint: usize::MAX,
        });
        assert_eq!(
            oversized_typed_bytes.unwrap_err().to_string(),
            "source limit exceeded: field-value byte budget exceeded"
        );

        let line_boundary = SetCookieOwned::deserialize(HostileValuesDeserializer {
            remaining: line_limit,
            reported: usize::MAX,
            byte_count: 1,
            byte_hint: usize::MAX,
        })
        .unwrap();
        assert_eq!(line_boundary.len(), line_limit);

        let oversized_typed_lines = SetCookieOwned::deserialize(HostileValuesDeserializer {
            remaining: extra_line,
            reported: usize::MAX,
            byte_count: 1,
            byte_hint: usize::MAX,
        });
        assert_eq!(
            oversized_typed_lines.unwrap_err().to_string(),
            "source limit exceeded: field-value line budget exceeded"
        );
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "the real 64-KiB aggregate budget is covered natively and by cargo careful; source-limit parser paths remain covered by compact cases"
)]
fn typed_serde_accumulates_the_byte_budget_across_field_lines() {
    let boundary = SetCookieOwned::deserialize(HostileValuesDeserializer {
        remaining: 2,
        reported: usize::MAX,
        byte_count: 32_768,
        byte_hint: usize::MAX,
    })
    .unwrap();
    assert_eq!(boundary.len(), 2);
    assert_eq!(boundary.iter().map(|value| value.as_bytes().len()).sum::<usize>(), 65_536);
    assert!(boundary.iter().all(|value| value.as_bytes().len() == 32_768));

    let oversized = SetCookieOwned::deserialize(HostileValuesDeserializer {
        remaining: 2,
        reported: usize::MAX,
        byte_count: 32_769,
        byte_hint: usize::MAX,
    })
    .unwrap_err();
    assert_eq!(oversized.to_string(), "source limit exceeded: field-value byte budget exceeded");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "the real 1,024-item collection boundary is covered natively and by cargo careful; typed serde grammar paths remain interpreted"
)]
fn typed_serde_enforces_list_item_budgets_at_the_collection_boundary() {
    for (item_limit, extra_item) in [(1_024, 1_025), (MAX_CUSTOM_LIST_ITEMS, MAX_CUSTOM_LIST_ITEMS + 1)] {
        let boundary = std::iter::repeat_n("*/*", item_limit).collect::<Vec<_>>().join(",");
        let boundary = EncodedValues::single(FieldValue::try_from(boundary).unwrap());
        let json = serde_json::to_string(&boundary).unwrap();
        assert_eq!(serde_json::from_str::<AcceptOwned>(&json).unwrap().entries().count(), item_limit);

        let over_limit = std::iter::repeat_n("*/*", extra_item).collect::<Vec<_>>().join(",");
        let over_limit = EncodedValues::single(FieldValue::try_from(over_limit).unwrap());
        let json = serde_json::to_string(&over_limit).unwrap();
        assert!(
            serde_json::from_str::<AcceptOwned>(&json)
                .unwrap_err()
                .to_string()
                .contains("invalid accept header: source limit exceeded")
        );
    }
}

#[test]
fn typed_serde_preserves_grammar_error_kinds() {
    for (wire, expected) in [
        ("text/html;x", "invalid accept header: invalid syntax"),
        ("text/pl ain", "invalid accept header: invalid token"),
        ("text/html;x=\"bad", "invalid accept header: unterminated quoted string"),
    ] {
        let encoded = EncodedValues::single(FieldValue::from_str(wire).unwrap());
        let json = serde_json::to_string(&encoded).unwrap();
        let error = serde_json::from_str::<AcceptOwned>(&json).unwrap_err().to_string();
        assert!(error.starts_with(expected), "{error}");
    }
}

#[test]
fn field_value_deserialization_covers_sequence_metadata_and_diagnostics() {
    let sequence: FieldValue = serde_json::from_str(r#"[[97],"NonSensitive"]"#).unwrap();
    assert_eq!(sequence.as_bytes(), b"a");

    let with_unknown: FieldValue = serde_json::from_str(r#"{"ignored":0,"bytes":[97],"sensitivity":"NonSensitive"}"#).unwrap();
    assert_eq!(with_unknown.as_bytes(), b"a");

    for (invalid, expected) in [
        ("[]", "invalid length 0, expected a field value with bytes and sensitivity"),
        ("[[97]]", "invalid length 1, expected a field value with bytes and sensitivity"),
    ] {
        let error = serde_json::from_str::<FieldValue>(invalid).unwrap_err().to_string();
        let core_msg = error.split(" at line ").next().unwrap_or(&error);
        assert_eq!(core_msg, expected, "{invalid}: {error}");
    }

    for invalid in [
        r#"{"bytes":[97],"bytes":[98],"sensitivity":"NonSensitive"}"#,
        r#"{"bytes":[97],"sensitivity":"NonSensitive","sensitivity":"Sensitive"}"#,
        r#"{"sensitivity":"NonSensitive"}"#,
        r#"{"bytes":[97]}"#,
        "null",
    ] {
        assert!(serde_json::from_str::<FieldValue>(invalid).is_err(), "{invalid}");
    }
    assert!(serde_json::from_str::<FieldValue>(r#"{"bytes":"not bytes","sensitivity":"NonSensitive"}"#).is_err());
    assert!(serde_json::from_str::<EncodedValues>("null").is_err());
    let absent = serde_json::from_str::<AcceptOwned>("[]").unwrap_err();
    assert_eq!(absent.to_string(), "an owned header must contain at least one field value");

    if !cfg!(miri) {
        for byte_count in [65_536, MAX_CUSTOM_FIELD_BYTES] {
            let boundary = UserAgentOwned::deserialize(HostileValuesDeserializer {
                remaining: 1,
                reported: usize::MAX,
                byte_count,
                byte_hint: usize::MAX,
            })
            .unwrap();
            assert_eq!(boundary.as_bytes().len(), byte_count);
        }
    }
}

#[test]
fn sensitivity_deserializer_handles_u64_str_and_bytes_variants_and_empty_encoded_values() {
    struct UnitVariantAccess;

    impl<'de> VariantAccess<'de> for UnitVariantAccess {
        type Error = ValueError;

        fn unit_variant(self) -> Result<(), Self::Error> {
            Ok(())
        }

        fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, _seed: T) -> Result<T::Value, Self::Error> {
            Err(serde::de::Error::custom("unexpected newtype variant"))
        }

        fn tuple_variant<V: Visitor<'de>>(self, _len: usize, _visitor: V) -> Result<V::Value, Self::Error> {
            Err(serde::de::Error::custom("unexpected tuple variant"))
        }

        fn struct_variant<V: Visitor<'de>>(self, _fields: &'static [&'static str], _visitor: V) -> Result<V::Value, Self::Error> {
            Err(serde::de::Error::custom("unexpected struct variant"))
        }
    }

    enum VariantKey {
        U64(u64),
        Bytes(&'static [u8]),
    }

    struct EnumDeserializer(VariantKey);

    impl<'de> EnumAccess<'de> for EnumDeserializer {
        type Error = ValueError;
        type Variant = UnitVariantAccess;

        fn variant_seed<V: DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, Self::Variant), Self::Error> {
            let value = match self.0 {
                VariantKey::U64(index) => seed.deserialize(index.into_deserializer())?,
                VariantKey::Bytes(bytes) => seed.deserialize(BorrowedBytesDeserializer::new(bytes))?,
            };
            Ok((value, UnitVariantAccess))
        }
    }

    impl<'de> Deserializer<'de> for EnumDeserializer {
        type Error = ValueError;

        fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
            visitor.visit_enum(self)
        }

        forward_to_deserialize_any! {
            bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf
            option unit unit_struct newtype_struct seq tuple tuple_struct map struct enum identifier
            ignored_any
        }
    }

    assert_eq!(
        FieldSensitivity::deserialize(EnumDeserializer(VariantKey::U64(0))).unwrap(),
        FieldSensitivity::NonSensitive
    );
    assert_eq!(
        FieldSensitivity::deserialize(EnumDeserializer(VariantKey::U64(1))).unwrap(),
        FieldSensitivity::Sensitive
    );
    assert!(FieldSensitivity::deserialize(EnumDeserializer(VariantKey::U64(2))).is_err());

    assert!(serde_json::from_str::<FieldSensitivity>(r#""Unknown""#).is_err());

    assert_eq!(
        FieldSensitivity::deserialize(EnumDeserializer(VariantKey::Bytes(b"NonSensitive"))).unwrap(),
        FieldSensitivity::NonSensitive
    );
    assert_eq!(
        FieldSensitivity::deserialize(EnumDeserializer(VariantKey::Bytes(b"Sensitive"))).unwrap(),
        FieldSensitivity::Sensitive
    );
    assert!(FieldSensitivity::deserialize(EnumDeserializer(VariantKey::Bytes(b"Unknown"))).is_err());

    let empty: EncodedValues = serde_json::from_str("[]").unwrap();
    assert!(empty.is_empty());
}
