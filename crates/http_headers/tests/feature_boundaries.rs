// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration coverage for core no-default-features APIs, standalone Serde,
//! and every independently selectable `headers-*` family.

use std::collections::HashMap;

#[cfg(feature = "headers-cache-control")]
use http_headers::headers::CacheControl;
#[cfg(feature = "headers-content-length")]
use http_headers::headers::ContentLength;
#[cfg(feature = "headers-content-type")]
use http_headers::headers::ContentType;
#[cfg(any(feature = "headers-conditional", feature = "headers-etag"))]
use http_headers::headers::ETag;
#[cfg(feature = "headers-location")]
use http_headers::headers::Location;
#[cfg(feature = "headers-set-cookie")]
use http_headers::headers::SetCookie;
#[cfg(feature = "headers-user-agent")]
use http_headers::headers::UserAgent;
#[cfg(feature = "headers-negotiation")]
use http_headers::headers::{Accept, AcceptEncoding, AcceptLanguage, Allow, Host, Server, Vary};
#[cfg(feature = "headers-range")]
use http_headers::headers::{AcceptRanges, ContentRange, Range};
#[cfg(feature = "headers-cors")]
use http_headers::headers::{
    AccessControlAllowCredentials, AccessControlAllowHeaders, AccessControlAllowMethods, AccessControlAllowOrigin,
    AccessControlExposeHeaders, AccessControlMaxAge, AccessControlRequestHeaders, AccessControlRequestMethod,
};
#[cfg(feature = "headers-authorization")]
use http_headers::headers::{Authorization, Basic, Bearer};
#[cfg(feature = "headers-security")]
use http_headers::headers::{ContentSecurityPolicy, ReferrerPolicy, StrictTransportSecurity, XContentTypeOptions};
#[cfg(feature = "headers-conditional")]
use http_headers::headers::{IfMatch, IfModifiedSince, IfNoneMatch, IfRange, IfUnmodifiedSince, LastModified};
#[cfg(feature = "headers-websocket")]
use http_headers::headers::{SecWebSocketAccept, SecWebSocketExtensions, SecWebSocketKey, SecWebSocketProtocol, SecWebSocketVersion};
use http_headers::sink::{EncodedValues, FieldSink, InsertError};
use http_headers::source::{FieldLines, FieldSource};
use http_headers::{FieldName, FieldSensitivity, FieldValue};

#[derive(Default)]
struct FamilyMap(HashMap<FieldName, Vec<FieldValue>>);

impl FieldSource for FamilyMap {
    fn lines(&self, name: &'static FieldName) -> Option<FieldLines<'_>> {
        let values = self.0.get(name)?;
        FieldLines::from_slice(name, values)
    }
}

impl FieldSink for FamilyMap {
    fn set_values(&mut self, name: &'static FieldName, values: EncodedValues) -> Result<(), InsertError> {
        self.0.insert(name.clone(), values.into_iter().collect());
        Ok(())
    }

    fn append_values(&mut self, name: &'static FieldName, values: EncodedValues) -> Result<(), InsertError> {
        self.0.entry(name.clone()).or_default().extend(values);
        Ok(())
    }

    fn remove_values(&mut self, name: &'static FieldName) {
        self.0.remove(name);
    }
}

#[cfg(any(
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
fn round_trip_field<H: http_headers::Field>(wire: &str)
where
    H::Owned: Clone + PartialEq + std::fmt::Debug,
{
    let mut source = FamilyMap::default();
    source
        .set_values(
            H::name(),
            EncodedValues::single(FieldValue::from_str(wire).expect("valid test wire")),
        )
        .expect("map accepts value");
    assert!(H::view(&source).expect("view decodes").is_some(), "{}", H::name());
    let owned = H::owned(&source).expect("owned decodes").expect("value is present");
    let mut sink = FamilyMap::default();
    H::insert(&mut sink, owned.clone()).expect("insert succeeds");
    assert!(H::view(&sink).expect("re-decoded view succeeds").is_some(), "{}", H::name());
    let round_tripped = H::owned(&sink)
        .expect("re-decoded owned succeeds")
        .expect("re-decoded value is present");
    assert_eq!(round_tripped, owned, "{}", H::name());
    let encoded: Vec<&[u8]> = sink
        .0
        .get(H::name())
        .expect("inserted header is present")
        .iter()
        .map(FieldValue::as_bytes)
        .collect();
    assert_eq!(encoded, vec![wire.as_bytes()], "{}", H::name());
    H::remove(&mut sink);
    assert!(H::view(&sink).expect("removed field returns None").is_none(), "{}", H::name());
}

#[cfg(all(
    feature = "serde",
    any(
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
    )
))]
fn round_trip_field_serde<H: http_headers::Field>(wire: &str)
where
    H::Owned: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let mut source = FamilyMap::default();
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
fn core_types_work_without_any_header_family_features() {
    let mut map = FamilyMap::default();
    let name = FieldName::from_static("x-core-check");
    let mut value = FieldValue::from_static("core-value");
    value.set_sensitivity(FieldSensitivity::Sensitive);
    map.set_values(&FieldName::ContentType, EncodedValues::single(value))
        .expect("sink accepts value");
    let lines = map.lines(&FieldName::ContentType).expect("lines present");
    let line = lines.repeated().next().expect("one line");
    assert_eq!(line.as_bytes(), b"core-value");
    assert_eq!(
        lines.comma_items().collect::<Result<Vec<_>, _>>().unwrap(),
        [b"core-value".as_slice()]
    );
    assert!(line.is_sensitive());
    assert_eq!(name.as_str(), "x-core-check");
    assert!(!FieldValue::from_str("\n").expect_err("newline is invalid").to_string().is_empty());
}

#[cfg(feature = "serde")]
#[test]
fn core_types_round_trip_through_serde_without_http() {
    let name = FieldName::from_static("x-serde-standalone");
    let decoded_name: FieldName = serde_json::from_str(&serde_json::to_string(&name).expect("serialize name")).expect("deserialize name");
    assert_eq!(decoded_name, name);

    let mut value = FieldValue::from_static("secret-token");
    value.set_sensitivity(FieldSensitivity::Sensitive);
    let decoded_value: FieldValue =
        serde_json::from_str(&serde_json::to_string(&value).expect("serialize value")).expect("deserialize value");
    assert_eq!(decoded_value, value);
    assert!(decoded_value.is_sensitive());
}

#[cfg(feature = "headers-authorization")]
#[test]
fn authorization_family_round_trips_at_runtime() {
    round_trip_field::<Authorization<Basic>>("Basic dXNlcjpwYXNz");
    round_trip_field::<Authorization<Bearer>>("Bearer tok_123");
    #[cfg(feature = "serde")]
    {
        round_trip_field_serde::<Authorization<Basic>>("Basic dXNlcjpwYXNz");
        round_trip_field_serde::<Authorization<Bearer>>("Bearer tok_123");
    }
}

#[cfg(feature = "headers-cache-control")]
#[test]
fn cache_control_family_round_trips_at_runtime() {
    round_trip_field::<CacheControl>("public, max-age=60");
    #[cfg(feature = "serde")]
    round_trip_field_serde::<CacheControl>("public, max-age=60");
}

#[cfg(feature = "headers-conditional")]
#[test]
fn conditional_family_round_trips_at_runtime() {
    round_trip_field::<ETag>("\"v1\"");
    round_trip_field::<IfMatch>("\"v1\"");
    round_trip_field::<IfNoneMatch>("W/\"v1\"");
    round_trip_field::<IfModifiedSince>("Sun, 06 Nov 1994 08:49:37 GMT");
    round_trip_field::<IfUnmodifiedSince>("Sun, 06 Nov 1994 08:49:37 GMT");
    round_trip_field::<IfRange>("\"v1\"");
    round_trip_field::<LastModified>("Sun, 06 Nov 1994 08:49:37 GMT");
    #[cfg(feature = "serde")]
    {
        round_trip_field_serde::<IfMatch>("\"v1\"");
        round_trip_field_serde::<LastModified>("Sun, 06 Nov 1994 08:49:37 GMT");
    }
}

#[cfg(feature = "headers-content-length")]
#[test]
fn content_length_family_round_trips_at_runtime() {
    round_trip_field::<ContentLength>("42");
    #[cfg(feature = "serde")]
    round_trip_field_serde::<ContentLength>("42");
}

#[cfg(feature = "headers-content-type")]
#[test]
fn content_type_family_round_trips_at_runtime() {
    round_trip_field::<ContentType>("application/json; charset=utf-8");
    #[cfg(feature = "serde")]
    round_trip_field_serde::<ContentType>("application/json; charset=utf-8");
}

#[cfg(feature = "headers-cors")]
#[test]
fn cors_family_round_trips_at_runtime() {
    round_trip_field::<AccessControlAllowCredentials>("true");
    round_trip_field::<AccessControlAllowHeaders>("x-a, x-b");
    round_trip_field::<AccessControlAllowMethods>("GET, POST");
    round_trip_field::<AccessControlAllowOrigin>("https://example.com");
    round_trip_field::<AccessControlExposeHeaders>("x-exposed");
    round_trip_field::<AccessControlMaxAge>("600");
    round_trip_field::<AccessControlRequestHeaders>("x-req");
    round_trip_field::<AccessControlRequestMethod>("POST");
    #[cfg(feature = "serde")]
    round_trip_field_serde::<AccessControlAllowOrigin>("https://example.com");
}

#[cfg(feature = "headers-etag")]
#[test]
fn etag_family_round_trips_at_runtime() {
    round_trip_field::<ETag>("\"etag-only\"");
    #[cfg(feature = "serde")]
    round_trip_field_serde::<ETag>("\"etag-only\"");
}

#[cfg(feature = "headers-location")]
#[test]
fn location_family_round_trips_at_runtime() {
    round_trip_field::<Location>("https://example.com/next");
    #[cfg(feature = "serde")]
    round_trip_field_serde::<Location>("https://example.com/next");
}

#[cfg(feature = "headers-negotiation")]
#[test]
fn negotiation_family_round_trips_at_runtime() {
    round_trip_field::<Accept>("text/html;q=0.9, */*;q=0.1");
    round_trip_field::<AcceptEncoding>("gzip, br;q=0.8");
    round_trip_field::<AcceptLanguage>("en-US, fr;q=0.5");
    round_trip_field::<Allow>("GET, HEAD");
    round_trip_field::<Host>("example.com:8080");
    round_trip_field::<Server>("demo/1.0");
    round_trip_field::<Vary>("accept-encoding");
    #[cfg(feature = "serde")]
    {
        round_trip_field_serde::<Host>("example.com:8080");
        round_trip_field_serde::<Server>("demo/1.0");
    }
}

#[cfg(feature = "headers-range")]
#[test]
fn range_family_round_trips_at_runtime() {
    round_trip_field::<AcceptRanges>("bytes");
    round_trip_field::<ContentRange>("bytes 0-9/100");
    round_trip_field::<Range>("bytes=0-9");
    #[cfg(feature = "serde")]
    {
        round_trip_field_serde::<AcceptRanges>("bytes");
        round_trip_field_serde::<ContentRange>("bytes 0-9/100");
        round_trip_field_serde::<Range>("bytes=0-9");
    }
}

#[cfg(feature = "headers-security")]
#[test]
fn security_family_round_trips_at_runtime() {
    round_trip_field::<ContentSecurityPolicy>("default-src 'self'");
    round_trip_field::<ReferrerPolicy>("no-referrer");
    round_trip_field::<StrictTransportSecurity>("max-age=31536000; includeSubDomains");
    round_trip_field::<XContentTypeOptions>("nosniff");
    #[cfg(feature = "serde")]
    round_trip_field_serde::<StrictTransportSecurity>("max-age=31536000");
}

#[cfg(feature = "headers-set-cookie")]
#[test]
fn set_cookie_family_round_trips_at_runtime() {
    round_trip_field::<SetCookie>("sid=abc; Secure; HttpOnly");
    #[cfg(feature = "serde")]
    round_trip_field_serde::<SetCookie>("sid=abc; Secure; HttpOnly");
}

#[cfg(feature = "headers-user-agent")]
#[test]
fn user_agent_family_round_trips_at_runtime() {
    round_trip_field::<UserAgent>("client/1.0");
    #[cfg(feature = "serde")]
    round_trip_field_serde::<UserAgent>("client/1.0");
}

#[cfg(feature = "headers-websocket")]
#[test]
fn websocket_family_round_trips_at_runtime() {
    round_trip_field::<SecWebSocketAccept>("s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    round_trip_field::<SecWebSocketExtensions>("permessage-deflate");
    round_trip_field::<SecWebSocketKey>("dGhlIHNhbXBsZSBub25jZQ==");
    round_trip_field::<SecWebSocketProtocol>("chat, superchat");
    round_trip_field::<SecWebSocketVersion>("13");
    #[cfg(feature = "serde")]
    round_trip_field_serde::<SecWebSocketProtocol>("chat, superchat");
}
