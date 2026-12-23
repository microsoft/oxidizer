// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Coverage for public API conformance guarantees.

#![cfg(feature = "headers-all")]

use std::collections::hash_map::DefaultHasher;
use std::fmt::{self, Write as _};
use std::hash::{Hash, Hasher};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use http_headers::headers::*;
use http_headers::sink::{EncodedValues, FieldSink, FieldSinkExt, InsertError, InsertErrorKind, ValueRefsEncoder};
use http_headers::source::{FieldLines, FieldSource, MAX_CUSTOM_FIELD_BYTES, MAX_CUSTOM_LIST_ITEMS};
use http_headers::{
    CustomFieldName, DecodeError, DecodeErrorKind, DecodeMode, FieldName, FieldSensitivity, FieldValue, FieldValueRef, InvalidFieldName,
    InvalidFieldValue,
};

macro_rules! assert_field_value_conversion {
    ($owned:ty, $wire:literal) => {{
        let from = FieldValue::from(<$owned>::try_from($wire).expect("valid fixture"));
        let into: FieldValue = <$owned>::try_from($wire).expect("valid fixture").into();
        let shim = <$owned>::try_from($wire).expect("valid fixture").into_field_value();
        assert_eq!(from, $wire);
        assert_eq!(into, $wire);
        assert_eq!(shim, $wire);
    }};
}

struct RejectWriter;

impl fmt::Write for RejectWriter {
    fn write_str(&mut self, _value: &str) -> fmt::Result {
        Err(fmt::Error)
    }
}

#[test]
fn all_21_owned_single_value_types_support_standard_conversion() {
    assert_field_value_conversion!(StrictTransportSecurityOwned, "max-age=60");
    assert_field_value_conversion!(IfRangeOwned, "\"revision\"");
    assert_field_value_conversion!(XContentTypeOptionsOwned, "nosniff");
    assert_field_value_conversion!(IfModifiedSinceOwned, "Sat, 29 Oct 1994 19:43:31 GMT");
    assert_field_value_conversion!(IfUnmodifiedSinceOwned, "Sat, 29 Oct 1994 19:43:31 GMT");
    assert_field_value_conversion!(LastModifiedOwned, "Sat, 29 Oct 1994 19:43:31 GMT");
    assert_field_value_conversion!(RangeOwned, "bytes=0-9");
    assert_field_value_conversion!(ContentRangeOwned, "bytes 0-9/10");
    assert_field_value_conversion!(LocationOwned, "https://example.com/people");
    assert_field_value_conversion!(ContentTypeOwned, "application/json");
    let bearer = AuthorizationOwned::<Bearer>::bearer("abc.def").expect("valid bearer credentials");
    let bearer_from = FieldValue::from(bearer.clone());
    let bearer_into: FieldValue = bearer.clone().into();
    let bearer_shim = bearer.into_field_value();
    for value in [&bearer_from, &bearer_into, &bearer_shim] {
        assert_eq!(value.as_bytes(), b"Bearer abc.def");
        assert!(value.is_sensitive());
    }

    let basic = AuthorizationOwned::<Basic>::basic(b"user", b"pass").expect("valid basic credentials");
    let basic_from = FieldValue::from(basic.clone());
    let basic_into: FieldValue = basic.clone().into();
    let basic_shim = basic.into_field_value();
    for value in [&basic_from, &basic_into, &basic_shim] {
        assert_eq!(value.as_bytes(), b"Basic dXNlcjpwYXNz");
        assert!(value.is_sensitive());
    }
    assert_field_value_conversion!(ETagOwned, "\"revision\"");
    assert_field_value_conversion!(UserAgentOwned, "client/1");
    assert_field_value_conversion!(HostOwned, "example.com");
    assert_field_value_conversion!(ServerOwned, "example/1");
    assert_field_value_conversion!(SecWebSocketKeyOwned, "dGhlIHNhbXBsZSBub25jZQ==");
    assert_field_value_conversion!(SecWebSocketAcceptOwned, "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    assert_field_value_conversion!(AccessControlAllowOriginOwned, "https://example.com");
    assert_field_value_conversion!(AccessControlAllowCredentialsOwned, "true");
    assert_field_value_conversion!(AccessControlMaxAgeOwned, "600");
    assert_field_value_conversion!(AccessControlRequestMethodOwned, "DELETE");
}

#[test]
fn collection_displays_propagate_formatter_failures() {
    let ranges = AcceptRangesOwned::from_units(["bytes"]).expect("valid range unit");
    assert!(write!(&mut RejectWriter, "{ranges}").is_err());

    let methods = AccessControlAllowMethodsOwned::from_methods(["GET"]).expect("valid method");
    assert!(write!(&mut RejectWriter, "{methods}").is_err());
}

#[test]
fn all_11_ascii_owned_types_display_canonical_values() {
    assert_eq!(AllowOwned::try_from("GET, HEAD").expect("valid methods").to_string(), "GET, HEAD");
    assert_eq!(
        VaryOwned::try_from("accept, origin").expect("valid field names").to_string(),
        "accept, origin"
    );
    assert_eq!(
        AcceptRangesOwned::from_units(["bytes", "items"])
            .expect("valid range units")
            .to_string(),
        "bytes, items"
    );
    assert_eq!(
        AccessControlAllowHeadersOwned::from_header_names(["content-type", "x-trace-id"])
            .expect("valid header names")
            .to_string(),
        "content-type, x-trace-id"
    );
    assert_eq!(
        AccessControlAllowMethodsOwned::from_methods(["GET", "POST"])
            .expect("valid methods")
            .to_string(),
        "GET, POST"
    );
    assert_eq!(
        AccessControlExposeHeadersOwned::from_header_names(["etag", "x-trace-id"])
            .expect("valid header names")
            .to_string(),
        "etag, x-trace-id"
    );
    assert_eq!(
        AccessControlRequestHeadersOwned::from_header_names(["content-type", "authorization"])
            .expect("valid header names")
            .to_string(),
        "content-type, authorization"
    );
    assert_eq!(
        ReferrerPolicyOwned::new(ReferrerPolicyValue::NoReferrer)
            .with_fallback(ReferrerPolicyValue::StrictOrigin)
            .to_string(),
        "no-referrer, strict-origin"
    );
    assert_eq!(
        SecWebSocketExtensionsOwned::builder()
            .extension("permessage-deflate")
            .parameter_flag("client_max_window_bits")
            .build()
            .expect("nonempty extension list")
            .to_string(),
        "permessage-deflate; client_max_window_bits"
    );
    assert_eq!(
        SecWebSocketProtocolOwned::new("chat")
            .expect("valid protocol")
            .with_protocol("superchat")
            .expect("valid protocol")
            .to_string(),
        "chat, superchat"
    );
    assert_eq!(SecWebSocketVersionOwned::new(13).with_version(8).to_string(), "8, 13");
}

struct EmptySource;

impl FieldSource for EmptySource {
    fn lines(&self, _name: &'static FieldName) -> Option<FieldLines<'_>> {
        None
    }
}

fn assert_debug<T: std::fmt::Debug>() {}

macro_rules! assert_inherent_operations {
    ($(($header:ty, $owned:ty, $sample:literal)),+ $(,)?) => {
        $(
            assert_debug::<$header>();
            assert!(<$header>::view(&EmptySource).unwrap().is_none());
            assert!(<$header>::owned(&EmptySource).unwrap().is_none());

            let name = <$header as http_headers::Field>::name();
            let mut seed = TestStore::default();
            seed.set_values(name, EncodedValues::single(http_headers::FieldValue::from_static($sample)))
                .unwrap();
            let owned: $owned = <$header>::owned(&seed).unwrap().unwrap();

            // Verify insert and remove on custom TestStore sink.
            let sample: &str = $sample;
            let mut custom_sink = TestStore::default();
            <$header>::insert(&mut custom_sink, owned.clone()).unwrap();
            let stored: Vec<_> = custom_sink.lines(name).unwrap().repeated().collect();
            assert_eq!(stored.len(), 1, "expected 1 line for {name}");
            assert_eq!(stored[0].as_bytes(), sample.as_bytes(), "wire mismatch for {name}");
            assert!(<$header>::view(&custom_sink).unwrap().is_some());
            <$header>::remove(&mut custom_sink);
            assert!(custom_sink.lines(name).is_none(), "remove failed for {name}");

            // Verify insert and remove on http::HeaderMap sink.
            #[cfg(feature = "http")]
            {
                let mut header_map = http::HeaderMap::new();
                <$header>::insert(&mut header_map, owned).unwrap();
                let stored: Vec<_> = header_map.lines(name).unwrap().repeated().collect();
                assert_eq!(stored.len(), 1, "expected 1 line in HeaderMap for {name}");
                assert_eq!(stored[0].as_bytes(), sample.as_bytes(), "HeaderMap wire mismatch for {name}");
                assert!(<$header>::view(&header_map).unwrap().is_some());
                <$header>::remove(&mut header_map);
                assert!(header_map.lines(name).is_none(), "HeaderMap remove failed for {name}");
            }
        )+
    };
}

#[test]
fn all_42_built_in_instantiations_expose_inherent_operations() {
    assert_inherent_operations!(
        (CacheControl, CacheControlOwned, "private, max-age=60"),
        (Accept, AcceptOwned, "text/html"),
        (AcceptEncoding, AcceptEncodingOwned, "gzip"),
        (AcceptLanguage, AcceptLanguageOwned, "en-US"),
        (Allow, AllowOwned, "GET, POST"),
        (Host, HostOwned, "example.com:443"),
        (Server, ServerOwned, "example/1.0"),
        (Vary, VaryOwned, "accept-encoding, origin"),
        (AcceptRanges, AcceptRangesOwned, "bytes"),
        (ContentRange, ContentRangeOwned, "bytes 0-1/2"),
        (Range, RangeOwned, "bytes=0-1"),
        (ETag, ETagOwned, "\"a\""),
        (Location, LocationOwned, "/docs"),
        (UserAgent, UserAgentOwned, "client/1"),
        (ContentType, ContentTypeOwned, "application/json"),
        (IfMatch, IfMatchOwned, "\"a\""),
        (IfNoneMatch, IfNoneMatchOwned, "W/\"a\""),
        (IfModifiedSince, IfModifiedSinceOwned, "Sun, 06 Nov 1994 08:49:37 GMT"),
        (IfUnmodifiedSince, IfUnmodifiedSinceOwned, "Sun, 06 Nov 1994 08:49:37 GMT"),
        (IfRange, IfRangeOwned, "\"a\""),
        (LastModified, LastModifiedOwned, "Sun, 06 Nov 1994 08:49:37 GMT"),
        (AccessControlAllowCredentials, AccessControlAllowCredentialsOwned, "true"),
        (AccessControlAllowHeaders, AccessControlAllowHeadersOwned, "content-type, x-request-id"),
        (AccessControlAllowMethods, AccessControlAllowMethodsOwned, "GET, POST"),
        (AccessControlAllowOrigin, AccessControlAllowOriginOwned, "https://example.com"),
        (AccessControlExposeHeaders, AccessControlExposeHeadersOwned, "etag, x-request-id"),
        (AccessControlMaxAge, AccessControlMaxAgeOwned, "600"),
        (AccessControlRequestHeaders, AccessControlRequestHeadersOwned, "content-type, x-request-id"),
        (AccessControlRequestMethod, AccessControlRequestMethodOwned, "POST"),
        (ContentSecurityPolicy, ContentSecurityPolicyOwned, "default-src 'self'"),
        (ReferrerPolicy, ReferrerPolicyOwned, "no-referrer"),
        (StrictTransportSecurity, StrictTransportSecurityOwned, "max-age=60; includeSubDomains"),
        (XContentTypeOptions, XContentTypeOptionsOwned, "nosniff"),
        (SecWebSocketAccept, SecWebSocketAcceptOwned, "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="),
        (SecWebSocketExtensions, SecWebSocketExtensionsOwned, "permessage-deflate"),
        (SecWebSocketKey, SecWebSocketKeyOwned, "dGhlIHNhbXBsZSBub25jZQ=="),
        (SecWebSocketProtocol, SecWebSocketProtocolOwned, "chat, superchat"),
        (SecWebSocketVersion, SecWebSocketVersionOwned, "13"),
        (Authorization<Basic>, AuthorizationOwned<Basic>, "Basic Zm9vOmJhcg=="),
        (Authorization<Bearer>, AuthorizationOwned<Bearer>, "Bearer token"),
        (SetCookie, SetCookieOwned, "a=1"),
        (ContentLength, ContentLengthOwned, "42"),
    );
}

fn generic_owned<H: http_headers::Field>(source: &EmptySource) -> Result<Option<H::Owned>, DecodeError> {
    H::owned(source)
}

#[test]
fn generic_field_behavior_is_retained() {
    assert!(generic_owned::<UserAgent>(&EmptySource).expect("absence is valid").is_none());
}

#[test]
fn borrowed_byte_input_constructors_accept_owned_values() {
    assert_eq!(
        FieldName::try_from_bytes(Vec::from(&b"Accept"[..])).expect("valid name"),
        FieldName::Accept
    );
    assert_eq!(
        FieldValue::from_bytes(Vec::from(&b"gzip"[..])).expect("valid bytes").as_bytes(),
        b"gzip"
    );
    assert_eq!(
        AuthorizationOwned::<Basic>::basic(Vec::from(&b"user"[..]), Vec::from(&b"pass"[..]))
            .expect("valid credentials")
            .encoded_credentials(),
        Ok(b"dXNlcjpwYXNz".as_slice())
    );
    assert_eq!(
        ContentSecurityPolicyOwned::from_bytes(Vec::from(&b"img-src *"[..]))
            .expect("valid policy")
            .policies()
            .next(),
        Some(b"img-src *".as_slice())
    );
}

#[test]
fn borrowed_text_input_constructors_accept_owned_values() {
    assert_eq!(
        FieldValue::from_str(String::from("gzip")).expect("valid string").as_bytes(),
        b"gzip"
    );
    assert_eq!(
        FieldValue::from(ContentTypeOwned::new(String::from("application"), String::from("json")).expect("valid media type"),).as_bytes(),
        b"application/json"
    );
    assert_eq!(
        AuthorizationOwned::<Bearer>::bearer(String::from("abc.def"))
            .expect("valid token")
            .token(),
        Ok(b"abc.def".as_slice())
    );
    assert_eq!(
        ContentSecurityPolicyOwned::new(String::from("default-src 'self'"))
            .expect("valid policy")
            .policies()
            .next(),
        Some(b"default-src 'self'".as_slice())
    );
    assert_eq!(
        RangeOwned::extension(String::from("items"), String::from("1-5"))
            .expect("valid extension")
            .as_field_value()
            .as_bytes(),
        b"items=1-5"
    );
    assert_eq!(
        ContentRangeOwned::extension(String::from("items"), String::from("0-9/100"))
            .expect("valid extension")
            .as_field_value()
            .as_bytes(),
        b"items 0-9/100"
    );
    assert_eq!(
        AccessControlAllowOriginOwned::from_origin(String::from("https://example.com"))
            .expect("valid origin")
            .origin(),
        Ok(Some("https://example.com"))
    );
    assert!(!ETagOwned::strong(String::from("revision")).expect("valid tag").is_weak());
    assert!(ETagOwned::weak(String::from("revision")).expect("valid tag").is_weak());
    assert!(
        ETagOwned::try_from_wire(String::from("W/\"revision\""))
            .expect("valid wire tag")
            .is_weak()
    );
    assert_eq!(
        SecWebSocketProtocolOwned::new(String::from("chat"))
            .expect("valid protocol")
            .selected(),
        Ok("chat")
    );
    assert_eq!(
        HostOwned::new(String::from("example.com")).expect("valid host").to_str(),
        Ok("example.com")
    );
    assert_eq!(
        HostOwned::with_port(String::from("example.com"), 443).expect("valid host").to_str(),
        Ok("example.com:443")
    );
}

#[test]
fn semantic_arguments_and_build_time_validation_preserve_output() {
    let known = ContentRangeOwned::bytes(0, 9, CompleteLength::from(10)).expect("valid byte range");
    assert_eq!(known.as_field_value().as_bytes(), b"bytes 0-9/10");
    let unknown = ContentRangeOwned::bytes(0, 9, CompleteLength::Unknown).expect("valid byte range");
    assert_eq!(unknown.as_field_value().as_bytes(), b"bytes 0-9/*");

    let cache = CacheControlOwned::builder()
        .extension("stale-if-error", ExtensionValue::Value("30"))
        .extension_flag("immutable-extension")
        .build()
        .expect("valid cache extensions");
    let cache_directives = cache
        .directives()
        .map(|directive| directive.as_bytes().to_vec())
        .collect::<Vec<_>>();
    assert_eq!(
        cache_directives,
        [b"stale-if-error=30".as_slice(), b"immutable-extension"].map(<[u8]>::to_vec)
    );
    CacheControlOwned::builder()
        .extension_value("bad name", "bad value")
        .build()
        .expect_err("malformed cache extension must fail at build");
    let mut sink = TestStore::default();
    assert_eq!(
        sink.set_encoded(
            &FieldName::CacheControl,
            CacheControlOwned::builder().extension_value("bad name", "bad value"),
        ),
        Err(InsertError::new(InsertErrorKind::InvalidValue))
    );
    assert!(sink.lines(&FieldName::CacheControl).is_none());

    sink.set_encoded(
        &FieldName::SetCookie,
        ValueRefsEncoder::new([FieldValueRef::new(b"a=1")]).with_sensitivity(FieldSensitivity::Sensitive),
    )
    .expect("sensitive value references encode");
    let cookie_lines: Vec<_> = sink.lines(&FieldName::SetCookie).unwrap().repeated().collect();
    assert_eq!(cookie_lines.len(), 1);
    assert_eq!(cookie_lines[0].as_bytes(), b"a=1");
    assert!(cookie_lines[0].is_sensitive());
    SetCookie::insert(&mut sink, SetCookieOwned::new()).expect("an empty cookie collection removes the field");
    assert!(sink.lines(&FieldName::SetCookie).is_none());

    let hsts = StrictTransportSecurityOwned::builder(Duration::from_mins(1))
        .extension("report", ExtensionValue::Value("audit"))
        .extension_flag("future")
        .build()
        .expect("valid HSTS extensions");
    assert_eq!(hsts.as_field_value().as_bytes(), b"max-age=60; report=audit; future");
    StrictTransportSecurityOwned::builder(Duration::from_mins(1))
        .extension_flag("preload")
        .build()
        .expect_err("reserved HSTS extension must fail at build");

    let websocket = SecWebSocketExtensionsOwned::builder()
        .extension("permessage-deflate")
        .parameter("server_max_window_bits", ExtensionValue::Value("15"))
        .quoted_parameter("mode", "fast")
        .build()
        .expect("valid WebSocket extension");
    assert_eq!(
        websocket.to_string(),
        "permessage-deflate; server_max_window_bits=15; mode=\"fast\""
    );
    SecWebSocketExtensionsOwned::builder()
        .parameter_flag("orphan")
        .build()
        .expect_err("orphan parameter must fail at build");

    CacheControlOwned::builder()
        .extension_flag("x=y")
        .build()
        .expect_err("flag names containing equals must not become valued extensions");
    StrictTransportSecurityOwned::builder(Duration::from_mins(1))
        .extension_flag("x=y")
        .build()
        .expect_err("flag names containing equals must not become valued extensions");

    assert!(!FieldSensitivity::NonSensitive.is_sensitive());
    assert!(FieldSensitivity::Sensitive.is_sensitive());
}

fn hash_of<T: Hash>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn as_str_ref<T: AsRef<str>>(value: &T) -> &str {
    value.as_ref()
}

fn assert_size_hint_sound<I: Iterator>(mut iter: I, expect_bounded: bool) -> Vec<I::Item> {
    let mut hints = Vec::new();
    let mut items = Vec::new();
    loop {
        hints.push(iter.size_hint());
        match iter.next() {
            Some(item) => items.push(item),
            None => break,
        }
    }
    let total = items.len();
    for (yielded, (lower, upper)) in hints.into_iter().enumerate() {
        let remaining = total - yielded;
        assert!(lower <= remaining, "lower {lower} exceeded remaining {remaining}");
        if expect_bounded {
            assert!(upper.is_some(), "expected finite upper bound at step {yielded}");
        }
        if let Some(upper) = upper {
            assert!(remaining <= upper, "remaining {remaining} exceeded upper {upper}");
        }
    }
    assert_eq!(iter.size_hint(), (0, Some(0)));
    items
}

#[test]
fn content_type_view_and_accept_entry_implement_eq_and_hash() {
    let mut plain = TestStore::default();
    plain
        .set_encoded(
            &FieldName::ContentType,
            ValueRefsEncoder::new([FieldValueRef::new(b"text/html; charset=utf-8")]),
        )
        .unwrap();
    let mut sensitive = TestStore::default();
    sensitive
        .set_encoded(
            &FieldName::ContentType,
            ValueRefsEncoder::new([FieldValueRef::new(b"text/html; charset=utf-8")]).with_sensitivity(FieldSensitivity::Sensitive),
        )
        .unwrap();
    let mut different = TestStore::default();
    different
        .set_encoded(
            &FieldName::ContentType,
            ValueRefsEncoder::new([FieldValueRef::new(b"application/json")]),
        )
        .unwrap();

    let plain_view = ContentType::view(&plain).unwrap().unwrap();
    let sensitive_view = ContentType::view(&sensitive).unwrap().unwrap();
    let different_view = ContentType::view(&different).unwrap().unwrap();

    assert_eq!(plain_view, sensitive_view);
    assert_eq!(hash_of(&plain_view), hash_of(&sensitive_view));
    assert_ne!(plain_view, different_view);

    let parsed = AcceptOwned::try_from("text/html; level=1; q=0.8; ext=2").unwrap();
    let wire_entry = parsed.entries().next().unwrap();

    let params = [NegotiationParameter::new(
        NegotiationToken::new("level").unwrap(),
        Some(NegotiationParameterValue::parse(b"1").unwrap()),
    )];
    let exts = [NegotiationParameter::new(
        NegotiationToken::new("ext").unwrap(),
        Some(NegotiationParameterValue::parse(b"2").unwrap()),
    )];
    let q800 = QualityView::from(Quality::try_from(800_u16).unwrap());
    let constructed = AcceptEntry::new(MediaRange::parse("text/html").unwrap(), &params, Some(q800), &exts).unwrap();

    assert_eq!(wire_entry, constructed);
    assert_eq!(hash_of(&wire_entry), hash_of(&constructed));

    let swapped = AcceptEntry::new(MediaRange::parse("text/html").unwrap(), &exts, Some(q800), &params).unwrap();
    assert_ne!(wire_entry, swapped);

    let only_param = AcceptEntry::new(MediaRange::parse("text/html").unwrap(), &params, Some(q800), &[]).unwrap();
    let only_ext = AcceptEntry::new(MediaRange::parse("text/html").unwrap(), &[], Some(q800), &params).unwrap();
    assert_ne!(only_param, only_ext);

    let explicit_max_q = AcceptOwned::try_from("text/html; q=1").unwrap();
    let omitted_q = AcceptOwned::try_from("text/html").unwrap();
    assert_ne!(explicit_max_q.entries().next().unwrap(), omitted_q.entries().next().unwrap());
}

#[test]
fn guaranteed_ascii_public_types_implement_display() {
    assert_eq!(
        AcceptEncodingOwned::try_from("gzip, br;q=0.5").unwrap().to_string(),
        "gzip, br;q=0.5"
    );
    assert_eq!(
        AcceptLanguageOwned::try_from("en-US, fr;q=0.7").unwrap().to_string(),
        "en-US, fr;q=0.7"
    );

    let encoding = AcceptEncodingOwned::try_from("gzip, br;q=0.5").unwrap();
    let encoding_entries: Vec<String> = encoding.entries().map(|entry| entry.to_string()).collect();
    assert_eq!(encoding_entries, ["gzip", "br;q=0.5"]);

    let language = AcceptLanguageOwned::try_from("en-US, fr;q=0.7").unwrap();
    let language_entries: Vec<String> = language.entries().map(|entry| entry.to_string()).collect();
    assert_eq!(language_entries, ["en-US", "fr;q=0.7"]);

    let mut map = TestStore::default();
    map.set_values(
        &FieldName::AccessControlAllowOrigin,
        EncodedValues::single(FieldValue::from_static("https://[::ffff:c000:201]:8443")),
    )
    .unwrap();
    let origin_view = AccessControlAllowOrigin::view(&map).unwrap().unwrap();
    assert_eq!(origin_view.kind().to_string(), "https://[::ffff:c000:201]:8443");
    assert_eq!(AccessControlAllowOriginKind::Wildcard.to_string(), "*");
    assert_eq!(AccessControlAllowOriginKind::Null.to_string(), "null");

    let ipv4_mapped = Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0xc000, 0x0201);
    assert_eq!(OriginHost::Ipv6(ipv4_mapped).to_string(), "[::ffff:c000:201]");
    assert_eq!(OriginHost::Ipv4(Ipv4Addr::LOCALHOST).to_string(), "127.0.0.1");

    let domain_origin = AccessControlAllowOriginOwned::from_origin("https://example.com").unwrap();
    let mut origin_map = TestStore::default();
    AccessControlAllowOrigin::insert(&mut origin_map, domain_origin).unwrap();
    if let AccessControlAllowOriginKind::Origin(parts) = AccessControlAllowOrigin::view(&origin_map).unwrap().unwrap().kind() {
        assert_eq!(parts.host().to_string(), "example.com");
    } else {
        panic!("expected tuple origin");
    }

    let host_v6 = HostOwned::try_from("[2001:db8::1]:8080").unwrap();
    assert_eq!(host_v6.kind().to_string(), "[2001:db8::1]");
    let host_vfuture = HostOwned::try_from("[v1.fe80::a]").unwrap();
    assert_eq!(host_vfuture.kind().to_string(), "[v1.fe80::a]");
    let host_v4 = HostOwned::try_from("127.0.0.1").unwrap();
    assert_eq!(host_v4.kind().to_string(), "127.0.0.1");
    let host_name = HostOwned::try_from("example.com").unwrap();
    assert_eq!(host_name.kind().to_string(), "example.com");

    assert_eq!(ReferrerPolicyValue::NoReferrer.to_string(), "no-referrer");
    assert_eq!(
        ReferrerPolicyValue::StrictOriginWhenCrossOrigin.to_string(),
        "strict-origin-when-cross-origin"
    );
    let policy = ReferrerPolicyOwned::try_from("no-referrer, future-policy").unwrap();
    let tokens: Vec<String> = policy.tokens().map(|token| token.unwrap().to_string()).collect();
    assert_eq!(tokens, ["no-referrer", "future-policy"]);
}

#[test]
fn numeric_conversions_and_as_ref_str_implementations_match_accessors() {
    let length = ContentLengthOwned::from(42_u64);
    assert_eq!(u64::from(length), 42);

    let max_age = AccessControlMaxAgeOwned::from(600_u64);
    assert_eq!(u64::from(max_age), 600);
    assert_eq!(Duration::from(max_age), Duration::from_mins(10));

    let quality = Quality::try_from(750_u16).unwrap();
    assert_eq!(u16::from(quality), 750);
    let _ = Quality::try_from(1001_u16).unwrap_err();

    let host = HostOwned::try_from("example.com:443").unwrap();
    let port = host.port_view().unwrap();
    assert_eq!(u16::try_from(port).unwrap(), 443);
    assert_eq!(as_str_ref(&port), "443");
    if let HostKind::RegisteredName(name) = host.kind() {
        assert_eq!(as_str_ref(&name), "example.com");
    } else {
        panic!("expected registered name");
    }
    let bad_port_host = HostOwned::try_from("example.com:99999").unwrap();
    let bad_port = bad_port_host.port_view().unwrap();
    let _ = u16::try_from(bad_port).unwrap_err();

    let location = LocationOwned::try_from("https://example.com/a").unwrap();
    assert_eq!(as_str_ref(&location.uri_reference()), "https://example.com/a");

    let mut origin_map = TestStore::default();
    origin_map
        .set_values(
            &FieldName::AccessControlAllowOrigin,
            EncodedValues::single(FieldValue::from_static("https://example.com")),
        )
        .unwrap();
    let origin_view = AccessControlAllowOrigin::view(&origin_map).unwrap().unwrap();
    assert_eq!(as_str_ref(&origin_view), "https://example.com");
    if let AccessControlAllowOriginKind::Origin(origin) = origin_view.kind() {
        assert_eq!(as_str_ref(&origin), "https://example.com");
        assert_eq!(as_str_ref(&origin.scheme()), "https");
        if let OriginHost::Domain(domain) = origin.host() {
            assert_eq!(as_str_ref(&domain), "example.com");
        } else {
            panic!("expected domain");
        }
    } else {
        panic!("expected tuple origin");
    }

    let mut creds_map = TestStore::default();
    AccessControlAllowCredentials::insert(&mut creds_map, AccessControlAllowCredentialsOwned::allow()).unwrap();
    let creds_view = AccessControlAllowCredentials::view(&creds_map).unwrap().unwrap();
    assert_eq!(as_str_ref(&creds_view), "true");

    let token = NegotiationToken::new("html").unwrap();
    assert_eq!(as_str_ref(&token), "html");
    let range = LanguageRange::parse("en-US").unwrap();
    assert_eq!(as_str_ref(&range), "en-US");
    let coding = ContentCoding::parse("gzip").unwrap();
    assert_eq!(as_str_ref(&coding), "gzip");

    let vary = VaryOwned::try_from("accept-encoding").unwrap();
    let vary_entry = vary.entries().next().unwrap();
    assert_eq!(as_str_ref(&vary_entry), "accept-encoding");

    assert_eq!(as_str_ref(&ReferrerPolicyValue::Origin), "origin");
    let policy = ReferrerPolicyOwned::try_from("origin").unwrap();
    let policy_token = policy.tokens().next().unwrap().unwrap();
    assert_eq!(as_str_ref(&policy_token), "origin");
}

#[test]
fn insert_error_converts_from_expected_error_types() {
    let invalid_value = FieldValue::from_bytes(b"bad\r\nvalue").unwrap_err();
    assert_eq!(InsertError::from(invalid_value).kind(), InsertErrorKind::InvalidValue);

    let mut bytes = Vec::<u8>::new();
    let reserve_err = bytes.try_reserve(usize::MAX).unwrap_err();
    assert_eq!(InsertError::from(reserve_err).kind(), InsertErrorKind::AllocationFailed);

    #[cfg(feature = "http")]
    {
        let invalid_header_value = http::HeaderValue::from_bytes(b"bad\r\nvalue").unwrap_err();
        assert_eq!(InsertError::from(invalid_header_value).kind(), InsertErrorKind::InvalidValue);
    }
}

#[test]
fn field_lines_into_iterator_and_iterator_size_hints_are_sound() {
    let single = FieldLines::single(&FieldName::Vary, b"accept, origin");
    let via_ref: Vec<&[u8]> = (&single).into_iter().map(FieldValueRef::as_bytes).collect();
    let via_val: Vec<&[u8]> = single.into_iter().map(FieldValueRef::as_bytes).collect();
    assert_eq!(via_ref, [b"accept, origin".as_slice()]);
    assert_eq!(via_val, via_ref);

    let stored = [FieldValue::from_static("a, b"), FieldValue::from_static("c, d")];
    let slice_lines = FieldLines::from_slice(&FieldName::Vary, &stored).unwrap();
    let slice_via_val: Vec<&[u8]> = slice_lines.into_iter().map(FieldValueRef::as_bytes).collect();
    assert_eq!(slice_via_val, [b"a, b".as_slice(), b"c, d".as_slice()]);

    let single = FieldLines::single(&FieldName::Vary, b"a, b, , c");
    let items = assert_size_hint_sound(single.comma_items(), true);
    assert_eq!(items.into_iter().map(Result::unwrap).collect::<Vec<_>>(), [b"a", b"b", b"c"]);

    let semi = FieldLines::single(&FieldName::ContentType, b"text/html;;");
    let semi_items = assert_size_hint_sound(semi.semicolon_items(), true);
    assert_eq!(
        semi_items.into_iter().map(Result::unwrap).collect::<Vec<_>>(),
        [b"text/html".as_slice(), b"", b""]
    );

    let quoted_err = FieldLines::single(&FieldName::Vary, b"a, \"unterminated");
    let err_items = assert_size_hint_sound(quoted_err.comma_items(), true);
    assert_eq!(err_items.len(), 2);
    assert_eq!(*err_items[0].as_ref().unwrap(), b"a");
    assert_eq!(err_items[1].as_ref().unwrap_err().kind(), DecodeErrorKind::UnterminatedQuote);

    let oversized = vec![b'a'; MAX_CUSTOM_FIELD_BYTES + 1];
    let oversized_lines = FieldLines::single(&FieldName::Vary, &oversized);
    let oversized_iter = oversized_lines.comma_items();
    assert_eq!(oversized_iter.size_hint(), (1, Some(1)));
    let oversized_items = assert_size_hint_sound(oversized_iter, true);
    assert_eq!(oversized_items.len(), 1);
    assert_eq!(
        oversized_items[0].as_ref().unwrap_err().kind(),
        DecodeErrorKind::SourceLimitExceeded
    );

    let many = std::iter::repeat_n("a", MAX_CUSTOM_LIST_ITEMS + 10).collect::<Vec<_>>().join(",");
    let many_lines = FieldLines::single(&FieldName::Vary, many.as_bytes());
    let many_iter = many_lines.comma_items();
    assert!(many_iter.size_hint().1.unwrap() <= MAX_CUSTOM_LIST_ITEMS + 1);
    let many_items = assert_size_hint_sound(many_iter, true);
    assert_eq!(many_items.len(), MAX_CUSTOM_LIST_ITEMS + 1);
    assert_eq!(
        many_items.last().unwrap().as_ref().unwrap_err().kind(),
        DecodeErrorKind::SourceLimitExceeded
    );

    #[cfg(feature = "http")]
    {
        let mut header_map = http::HeaderMap::new();
        header_map.append(http::header::VARY, http::HeaderValue::from_static("a, b"));
        header_map.append(http::header::VARY, http::HeaderValue::from_static("c"));
        let http_lines = FieldLines::from_http(&FieldName::Vary, header_map.get_all(http::header::VARY)).unwrap();
        let http_items = assert_size_hint_sound(http_lines.comma_items(), false);
        assert_eq!(http_items.into_iter().map(Result::unwrap).collect::<Vec<_>>(), [b"a", b"b", b"c"]);
    }

    let methods = AccessControlAllowMethodsOwned::from_methods(["GET", "POST", "DELETE"]).unwrap();
    let method_items = assert_size_hint_sound((&methods).into_iter(), true);
    assert_eq!(method_items.len(), 3);

    let headers = AccessControlAllowHeadersOwned::from_header_names(["content-type", "x-trace"]).unwrap();
    let header_items = assert_size_hint_sound((&headers).into_iter(), true);
    assert_eq!(header_items.len(), 2);

    let accept = AcceptOwned::try_from("text/html; a=1; b=2; q=0.5; ext=3").unwrap();
    let entry = accept.entries().next().unwrap();
    assert_eq!(assert_size_hint_sound(entry.parameters(), true).len(), 2);
    assert_eq!(assert_size_hint_sound(entry.extensions(), true).len(), 1);
    let bare_accept = AcceptOwned::try_from("text/html").unwrap();
    let bare_entry = bare_accept.entries().next().unwrap();
    assert_eq!(bare_entry.parameters().size_hint(), (0, Some(0)));
    assert_eq!(assert_size_hint_sound(bare_entry.parameters(), true).len(), 0);
    let params = [NegotiationParameter::new(
        NegotiationToken::new("a").unwrap(),
        Some(NegotiationParameterValue::parse(b"1").unwrap()),
    )];
    let component_entry = AcceptEntry::new(MediaRange::parse("text/html").unwrap(), &params, None, &[]).unwrap();
    assert_eq!(component_entry.parameters().size_hint(), (1, Some(1)));
    assert_eq!(assert_size_hint_sound(component_entry.parameters(), true).len(), 1);

    let ws = SecWebSocketExtensionsOwned::try_from("permessage-deflate; client_max_window_bits; server_max_window_bits=15").unwrap();
    let ws_ext = ws.extensions().next().unwrap().unwrap();
    let ws_params = assert_size_hint_sound(ws_ext.parameters(), true);
    assert_eq!(ws_params.len(), 2);
    assert!(ws_params.into_iter().all(|param| param.is_ok()));

    let ws_empty = SecWebSocketExtensionsOwned::try_from("permessage-deflate").unwrap();
    let ws_empty_ext = ws_empty.extensions().next().unwrap().unwrap();
    assert_eq!(ws_empty_ext.parameters().size_hint(), (0, Some(0)));
    assert!(assert_size_hint_sound(ws_empty_ext.parameters(), true).is_empty());
}

#[test]
fn inherent_descriptor_operations_work_without_importing_field_trait() {
    assert_eq!(UserAgent::name(), &FieldName::UserAgent);
    assert_eq!(Location::name(), &FieldName::Location);
    assert_eq!(Host::name(), &FieldName::Host);

    let mut store = TestStore::default();
    UserAgent::insert(&mut store, UserAgentOwned::try_from("agent/1").unwrap()).unwrap();
    let view = UserAgent::view_with(&store, DecodeMode::Relaxed).unwrap().unwrap();
    assert_eq!(view.to_str().unwrap(), "agent/1");
    let owned = UserAgent::owned_with(&store, DecodeMode::Strict).unwrap().unwrap();
    assert_eq!(owned.as_bytes(), b"agent/1");
}

#[test]
fn checked_utf8_accessors_use_to_str() {
    let raw = FieldValue::from_bytes(b"hello").unwrap();
    assert_eq!(raw.to_str().unwrap(), "hello");
    let non_utf8 = FieldValue::from_bytes([0xff]).unwrap();
    non_utf8.to_str().unwrap_err();
    FieldValueRef::new(&[0xff]).to_str().unwrap_err();

    assert_eq!(HostOwned::try_from("example.com:443").unwrap().to_str().unwrap(), "example.com:443");
    assert_eq!(LocationOwned::try_from("/items/1").unwrap().to_str().unwrap(), "/items/1");
    assert_eq!(
        AccessControlAllowOriginOwned::try_from("https://example.com")
            .unwrap()
            .to_str()
            .unwrap(),
        "https://example.com"
    );
}

#[test]
fn set_cookie_opaque_iterators_support_all_iteration_modes_and_redact_debug() {
    let empty = SetCookieOwned::new();
    let mut empty_into: SetCookieIntoIter = empty.into_iter();
    assert_eq!(empty_into.len(), 0);
    assert!(empty_into.next().is_none());
    assert!(empty_into.next_back().is_none());
    assert!(empty_into.next().is_none());

    let mut single = SetCookieOwned::new();
    single.push_str("secret=only").unwrap();
    let single_into: SetCookieIntoIter = single.clone().into_iter();
    let debug = format!("{single_into:?}");
    assert!(!debug.contains("secret=only"));
    assert!(!debug.contains("secret"));
    assert_eq!(single_into.len(), 1);
    let mut rev_single = single.into_iter();
    assert_eq!(rev_single.next_back().unwrap().as_bytes(), b"secret=only");
    assert!(rev_single.next().is_none());
    assert!(rev_single.next_back().is_none());

    let mut multi = SetCookieOwned::new();
    multi.push_str("a=secret1").unwrap();
    multi.push_str(String::from("b=secret2")).unwrap();
    multi.push_str("c=secret3").unwrap();

    let iter: SetCookieIter<'_> = multi.iter();
    let iter_debug = format!("{iter:?}");
    for secret in ["secret1", "secret2", "secret3"] {
        assert!(!iter_debug.contains(secret), "SetCookieIter Debug leaked {secret:?}: {iter_debug}");
    }
    assert_eq!(iter.len(), 3);
    assert_eq!(
        multi.iter().rev().map(FieldValue::as_bytes).collect::<Vec<_>>(),
        [b"c=secret3".as_slice(), b"b=secret2", b"a=secret1"]
    );

    let mut iter_mut: SetCookieIterMut<'_> = multi.iter_mut();
    let mut_debug = format!("{iter_mut:?}");
    for secret in ["secret1", "secret2", "secret3"] {
        assert!(!mut_debug.contains(secret), "SetCookieIterMut Debug leaked {secret:?}: {mut_debug}");
    }
    assert_eq!(iter_mut.len(), 3);
    *iter_mut.next().unwrap() = FieldValue::from_static("a=updated");
    *iter_mut.next_back().unwrap() = FieldValue::from_static("c=updated");
    assert_eq!(iter_mut.len(), 1);
    assert_eq!(iter_mut.next().unwrap().as_bytes(), b"b=secret2");
    assert!(iter_mut.next().is_none());

    let owned_iter: SetCookieIntoIter = multi.into_iter();
    let owned_debug = format!("{owned_iter:?}");
    for secret in ["a=updated", "secret2", "c=updated"] {
        assert!(
            !owned_debug.contains(secret),
            "SetCookieIntoIter Debug leaked {secret:?}: {owned_debug}"
        );
    }
    assert_eq!(
        owned_iter.rev().map(|value| value.as_bytes().to_vec()).collect::<Vec<_>>(),
        [b"c=updated".to_vec(), b"b=secret2".to_vec(), b"a=updated".to_vec()]
    );
}

#[test]
fn set_cookie_opaque_iterators_pin_auto_traits() {
    use std::panic::{RefUnwindSafe, UnwindSafe};

    fn assert_all_auto_traits<T: Send + Sync + Unpin + UnwindSafe + RefUnwindSafe>() {}
    fn assert_send_sync_unpin_ref_unwind_safe<T: Send + Sync + Unpin + RefUnwindSafe>() {}

    trait AmbiguousIfUnwindSafe<A> {
        fn probe() {}
    }
    impl<T: ?Sized> AmbiguousIfUnwindSafe<()> for T {}
    impl<T: ?Sized + UnwindSafe> AmbiguousIfUnwindSafe<u8> for T {}

    assert_all_auto_traits::<SetCookieIter<'_>>();
    assert_all_auto_traits::<SetCookieIntoIter>();

    assert_send_sync_unpin_ref_unwind_safe::<SetCookieIterMut<'_>>();
    // Mutable-reference iteration is intentionally `!UnwindSafe`.
    let _ = <SetCookieIterMut<'_> as AmbiguousIfUnwindSafe<_>>::probe;
}

#[test]
fn cors_from_field_values_and_aligned_iterators_accept_generic_iterators() {
    assert_eq!(
        AccessControlAllowHeadersOwned::from_field_values([]).unwrap_err().kind(),
        DecodeErrorKind::MissingValue
    );
    let single = AccessControlAllowHeadersOwned::from_field_values([FieldValue::from_static("X-Trace")]).unwrap();
    assert_eq!(single.header_names().map(FieldNameView::as_str).collect::<Vec<_>>(), ["X-Trace"]);

    let exposed =
        AccessControlExposeHeadersOwned::from_field_values([FieldValue::from_static("ETag"), FieldValue::from_static("X-Request-Id")])
            .unwrap();
    assert_eq!(
        exposed.header_names().map(FieldNameView::as_str).collect::<Vec<_>>(),
        ["ETag", "X-Request-Id"]
    );

    let requested = AccessControlRequestHeadersOwned::from_field_values([FieldValue::from_static("content-type")]).unwrap();
    assert_eq!(
        requested.header_names().map(FieldNameView::as_str).collect::<Vec<_>>(),
        ["content-type"]
    );

    let methods = AccessControlAllowMethodsOwned::from_field_values([FieldValue::from_static("GET, POST")]).unwrap();
    assert_eq!(methods.methods().map(MethodView::as_str).collect::<Vec<_>>(), ["GET", "POST"]);
}

#[derive(Default)]
struct TestStore {
    name: Option<&'static FieldName>,
    values: Vec<FieldValue>,
}

impl FieldSource for TestStore {
    fn lines(&self, name: &'static FieldName) -> Option<FieldLines<'_>> {
        (self.name == Some(name))
            .then(|| FieldLines::from_slice(name, &self.values))
            .flatten()
    }
}

impl FieldSink for TestStore {
    fn set_values(&mut self, name: &'static FieldName, values: EncodedValues) -> Result<(), InsertError> {
        if values.is_empty() {
            self.remove_values(name);
        } else {
            self.name = Some(name);
            self.values = values.into_iter().collect();
        }
        Ok(())
    }

    fn append_values(&mut self, name: &'static FieldName, values: EncodedValues) -> Result<(), InsertError> {
        if !values.is_empty() {
            if self.name != Some(name) {
                self.name = Some(name);
                self.values.clear();
            }
            self.values.extend(values);
        }
        Ok(())
    }

    fn remove_values(&mut self, name: &'static FieldName) {
        if self.name == Some(name) {
            self.name = None;
            self.values.clear();
        }
    }
}

#[test]
fn mut_ref_forwarding_impls_work_for_concrete_and_trait_object_sinks() {
    fn write_and_read<S: FieldSink>(mut sink: S) {
        sink.set_values(&FieldName::UserAgent, EncodedValues::single(FieldValue::from_static("first")))
            .unwrap();
        sink.append_values(&FieldName::UserAgent, EncodedValues::single(FieldValue::from_static("second")))
            .unwrap();
        assert!(FieldSource::contains(&sink, &FieldName::UserAgent));
        assert_eq!(FieldSource::lines(&sink, &FieldName::UserAgent).unwrap().into_iter().count(), 2);
        sink.remove_values(&FieldName::UserAgent);
        assert!(!FieldSource::contains(&sink, &FieldName::UserAgent));
    }

    let mut store = TestStore::default();
    write_and_read(&mut store);

    let mut dyn_sink: &mut dyn FieldSink = &mut store;
    write_and_read(&mut dyn_sink);
    UserAgent::insert(&mut dyn_sink, UserAgentOwned::try_from("via-dyn").unwrap()).unwrap();
    assert_eq!(UserAgent::view(&dyn_sink).unwrap().unwrap().to_str().unwrap(), "via-dyn");
    dyn_sink.set_content_length(42).unwrap();
    assert_eq!(ContentLength::view(&dyn_sink).unwrap(), Some(ContentLengthOwned::new(42)));
}

#[test]
fn generalized_string_methods_accept_owned_strings() {
    let extensions = SecWebSocketExtensionsOwned::builder()
        .extension(String::from("permessage-deflate"))
        .parameter_value(String::from("server_max_window_bits"), String::from("15"))
        .quoted_parameter(String::from("mode"), String::from("fast"))
        .build()
        .unwrap();
    let extension = extensions.extensions().next().unwrap().unwrap();
    assert_eq!(extension.name(), "permessage-deflate");
    let params = extension
        .parameters()
        .map(|param| {
            let param = param.unwrap();
            (param.name(), param.value_str().unwrap())
        })
        .collect::<Vec<_>>();
    assert_eq!(params, [("server_max_window_bits", Some("15")), ("mode", Some("\"fast\""))]);

    let csp = ContentSecurityPolicyOwned::new("default-src 'self'")
        .unwrap()
        .with_policy(String::from("script-src 'none'"))
        .unwrap();
    assert_eq!(csp.policies().count(), 2);

    let protocol = SecWebSocketProtocolOwned::new("chat")
        .unwrap()
        .with_protocol(String::from("superchat"))
        .unwrap();
    assert_eq!(protocol.protocols().collect::<Result<Vec<_>, _>>().unwrap(), ["chat", "superchat"]);

    let content_type = ContentTypeOwned::try_from("text/html; charset=utf-8").unwrap();
    assert_eq!(content_type.parameter(String::from("CHARSET")).unwrap(), Some(b"utf-8".as_slice()));
    let mut store = TestStore::default();
    ContentType::insert(&mut store, content_type).unwrap();
    let content_type_view = ContentType::view(&store).unwrap().unwrap();
    assert_eq!(
        content_type_view.parameter(String::from("Charset")).unwrap(),
        Some(b"utf-8".as_slice())
    );

    assert!(FieldNameView::new("X-Trace").unwrap().eq_ignore_ascii_case(String::from("x-trace")));
    assert!(LanguageRange::parse("en-US").unwrap().eq_ignore_ascii_case(String::from("EN-us")));
    assert!(NegotiationToken::new("gzip").unwrap().eq_ignore_ascii_case(String::from("GZIP")));
}

#[test]
fn custom_field_name_hides_representation_and_sealed_errors_preserve_traits() {
    fn hash_of(value: &impl Hash) -> u64 {
        let mut hasher = DefaultHasher::new();
        value.hash(&mut hasher);
        hasher.finish()
    }

    let custom_name = FieldName::try_from_bytes(b"X-Trace-Id").unwrap();
    let FieldName::Custom(custom) = &custom_name else {
        panic!("expected FieldName::Custom");
    };
    let custom: &CustomFieldName = custom;
    assert_eq!(custom.as_str(), "x-trace-id");
    assert_eq!(custom.as_bytes(), b"x-trace-id");
    assert_eq!(AsRef::<str>::as_ref(custom), "x-trace-id");
    assert_eq!(AsRef::<[u8]>::as_ref(custom), b"x-trace-id");
    assert_eq!(custom.to_string(), "x-trace-id");
    assert_eq!(custom, "X-TRACE-ID");
    assert_eq!(custom, &"X-TRACE-ID");
    assert_eq!("X-TRACE-ID", custom);
    assert_eq!(custom.clone(), *custom);
    assert_eq!(hash_of(custom), hash_of(&custom.clone()));

    let name_err: InvalidFieldName = FieldName::try_from_bytes(b"bad name").unwrap_err();
    assert_eq!(name_err, name_err);
    assert_eq!(hash_of(&name_err), hash_of(&name_err));
    assert_eq!(name_err.to_string(), "invalid HTTP field name");

    let value_err: InvalidFieldValue = FieldValue::from_bytes(b"\r\n").unwrap_err();
    assert_eq!(value_err, value_err);
    assert_eq!(hash_of(&value_err), hash_of(&value_err));
    assert_eq!(value_err.to_string(), "invalid HTTP field value");

    let method_err: InvalidMethod = MethodView::new("bad method").unwrap_err();
    assert_eq!(method_err, method_err);
    assert_eq!(hash_of(&method_err), hash_of(&method_err));
    assert_eq!(method_err.to_string(), "invalid HTTP method");
}
