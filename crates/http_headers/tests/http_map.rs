// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! `http::HeaderMap` integration tests.

#![cfg(feature = "headers-all")]
#![cfg(feature = "http")]

use std::sync::LazyLock;

use http::{HeaderMap, HeaderValue};
use http_headers::headers::{
    Accept, AcceptRanges, AccessControlAllowOrigin, AccessControlAllowOriginOwned, AccessControlRequestMethod,
    AccessControlRequestMethodOwned, Allow, CacheControl, ContentRange, ContentType, IfMatch, IfRange, Range, SetCookie, SetCookieOwned,
    UserAgent,
};
use http_headers::sink::{
    EncodedValues, FieldEncodeOutput, FieldEncoder, FieldSink as _, FieldSinkExt, FieldValueWriter, InsertError, InsertErrorKind,
};
use http_headers::source::FieldSource;
use http_headers::{
    DecodeError, DecodeErrorKind, DecodeMode, Field, FieldName, FieldSensitivity, FieldValue, FieldValueRef, SingleValueField,
};

static TRACE_ID: LazyLock<FieldName> = LazyLock::new(|| FieldName::from_static("x-trace-id"));

struct TraceId(FieldValue);

struct BytesEncoder {
    expected: usize,
    bytes: &'static [u8],
    sensitive: bool,
}

impl FieldEncoder for BytesEncoder {
    fn encode<O>(self, output: &mut O) -> Result<(), InsertError>
    where
        O: FieldEncodeOutput,
    {
        let sensitivity = if self.sensitive {
            FieldSensitivity::Sensitive
        } else {
            FieldSensitivity::NonSensitive
        };
        let mut writer = output.begin_value(self.expected, sensitivity)?;
        writer.write_bytes(self.bytes)?;
        writer.finish()
    }
}

#[derive(Clone, Copy)]
#[expect(
    dead_code,
    reason = "the field proves the view carries the borrowed ref; decode_owned uses the owned value"
)]
struct TraceIdView<'a>(FieldValueRef<'a>);

impl SingleValueField for TraceId {
    type View<'a> = TraceIdView<'a>;
    type Owned = Self;

    fn name() -> &'static FieldName {
        &TRACE_ID
    }

    fn decode_view(value: FieldValueRef<'_>) -> Result<Self::View<'_>, DecodeError> {
        Ok(TraceIdView(value))
    }

    fn decode_owned(value: FieldValue) -> Result<Self::Owned, DecodeError> {
        Ok(Self(value))
    }

    fn as_field_value(value: &Self::Owned) -> &FieldValue {
        &value.0
    }

    fn into_field_value(value: Self::Owned) -> FieldValue {
        value.0
    }
}

#[test]
fn known_and_custom_names_reach_the_same_storage() {
    let mut map = HeaderMap::new();
    map.insert(http::header::USER_AGENT, HeaderValue::from_static("client/1"));
    map.insert("x-trace-id", HeaderValue::from_static("abc"));

    assert!(map.contains(&FieldName::UserAgent));
    assert!(map.contains(&TRACE_ID));
    assert_eq!(
        FieldSource::lines(&map, <TraceId as Field>::name())
            .expect("trace ID present")
            .len(),
        1
    );
    assert_eq!(
        FieldSource::lines(&map, <UserAgent as Field>::name())
            .expect("user agent present")
            .len(),
        1
    );
    assert_eq!(
        UserAgent::view(&map)
            .expect("valid user agent")
            .expect("user agent present")
            .as_bytes(),
        b"client/1"
    );
}

#[test]
fn borrowed_singleton_rejects_multiple_http_field_lines() {
    let mut map = HeaderMap::new();
    map.insert(http::header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    map.append(http::header::CONTENT_TYPE, HeaderValue::from_static("application/json"));

    let error = ContentType::view(&map).unwrap_err();

    assert_eq!(error.kind(), DecodeErrorKind::UnexpectedMultipleValues);
}

#[test]
fn repeated_negotiation_errors_preserve_their_error_details() {
    let mut map = HeaderMap::new();
    map.append(http::header::ACCEPT, HeaderValue::from_static("text/plain"));
    map.append(http::header::ACCEPT, HeaderValue::from_static("\"unterminated"));

    let error = Accept::owned(&map).expect_err("an unterminated quote must be rejected");
    assert_eq!(error.kind(), DecodeErrorKind::UnterminatedQuote);
    assert_eq!(error.value_index(), Some(1));

    map.insert(http::header::ACCEPT, HeaderValue::from_static("invalid"));
    let error = Accept::owned(&map).expect_err("an invalid media range must be rejected");
    assert_eq!(error.kind(), DecodeErrorKind::InvalidSyntax);
}

#[test]
fn setting_empty_values_removes_the_header() {
    let mut map = HeaderMap::new();
    map.insert(http::header::USER_AGENT, HeaderValue::from_static("client/1"));
    map.set_values(<UserAgent as Field>::name(), EncodedValues::new())
        .expect("removal always fits");

    assert!(!map.contains(&FieldName::UserAgent));
}

#[test]
fn repeated_field_lines_survive_a_round_trip() {
    let mut map = HeaderMap::new();
    let mut encoded = EncodedValues::new();
    encoded.push(FieldValue::from_static("a=1"));
    encoded.push(FieldValue::from_static("b=2"));
    map.set_values(<SetCookie as Field>::name(), encoded)
        .expect("an empty map has capacity");

    assert_eq!(map.get_all(http::header::SET_COOKIE).iter().count(), 2);
    assert_eq!(SetCookie::view(&map).expect("valid cookies").expect("cookies present").len(), 2);
}

fn assert_sensitive_cookie_values(map: &HeaderMap, expected: &[&[u8]]) {
    let values = map.get_all(http::header::SET_COOKIE).iter().collect::<Vec<_>>();
    assert_eq!(values.iter().map(|value| value.as_bytes()).collect::<Vec<_>>(), expected);
    for value in values {
        assert!(value.is_sensitive());
        let debug = format!("{value:?}");
        assert!(
            !debug
                .as_bytes()
                .windows(value.as_bytes().len())
                .any(|bytes| bytes == value.as_bytes())
        );
    }
}

#[test]
fn typed_cookie_replacement_restores_cleared_sensitivity() {
    let mut map = HeaderMap::new();
    map.append(http::header::SET_COOKIE, HeaderValue::from_static("stale=1"));

    let mut replacement = SetCookieOwned::new();
    replacement.push_str("replacement-secret=first").expect("valid cookie");
    replacement.push_str("replacement-secret=second").expect("valid cookie");
    replacement
        .iter_mut()
        .for_each(|value| value.set_sensitivity(FieldSensitivity::NonSensitive));

    SetCookie::insert(&mut map, replacement).expect("the map has capacity");

    assert_sensitive_cookie_values(
        &map,
        &[b"replacement-secret=first".as_slice(), b"replacement-secret=second".as_slice()],
    );
}

#[test]
fn fluent_cookie_append_preserves_lines_and_restores_cleared_sensitivity() {
    let mut map = HeaderMap::new();
    let mut first = SetCookieOwned::new();
    first.push_str("a=1").expect("valid cookie");
    first.push_str("b=2").expect("valid cookie");
    first
        .iter_mut()
        .for_each(|value| value.set_sensitivity(FieldSensitivity::NonSensitive));
    let mut second = SetCookieOwned::new();
    second.push_str("c=3").expect("valid cookie");
    second.push_str("d=4").expect("valid cookie");
    second
        .iter_mut()
        .for_each(|value| value.set_sensitivity(FieldSensitivity::NonSensitive));

    map.append_set_cookie(first)
        .expect("an empty map has capacity")
        .append_set_cookie(second)
        .expect("the map has capacity");

    assert_sensitive_cookie_values(&map, &[b"a=1".as_slice(), b"b=2".as_slice(), b"c=3".as_slice(), b"d=4".as_slice()]);
}

#[test]
fn deferred_map_encoding_covers_numeric_writer_and_custom_removal() {
    let mut map = HeaderMap::new();
    map.set_content_length(42)
        .expect("numeric field fits")
        .set_access_control_max_age(600)
        .expect("numeric field fits");
    assert_eq!(map[http::header::CONTENT_LENGTH], "42");

    map.set_encoded(
        &TRACE_ID,
        BytesEncoder {
            expected: 3,
            bytes: b"abc",
            sensitive: true,
        },
    )
    .expect("custom value fits");
    assert!(map[TRACE_ID.as_str()].is_sensitive());
    map.remove_values(&TRACE_ID);
    assert!(!map.contains_key(TRACE_ID.as_str()));
}

#[test]
fn deferred_map_rejects_bad_encoders_without_replacement() {
    let mut map = HeaderMap::new();
    map.insert(http::header::USER_AGENT, HeaderValue::from_static("original"));

    for (encoder, expected_kind) in [
        BytesEncoder {
            expected: 2,
            bytes: b"x",
            sensitive: false,
        },
        BytesEncoder {
            expected: 1,
            bytes: b"\n",
            sensitive: false,
        },
        BytesEncoder {
            expected: 0,
            bytes: b"x",
            sensitive: false,
        },
        BytesEncoder {
            expected: usize::MAX,
            bytes: b"x",
            sensitive: false,
        },
    ]
    .into_iter()
    .zip([
        InsertErrorKind::InvalidEncoding,
        InsertErrorKind::InvalidValue,
        InsertErrorKind::InvalidEncoding,
        InsertErrorKind::CapacityExceeded,
    ]) {
        assert_eq!(
            map.set_encoded(&FieldName::UserAgent, encoder),
            Err(InsertError::new(expected_kind))
        );
        assert_eq!(map[http::header::USER_AGENT], "original");
    }
}

#[test]
fn validated_map_uses_optimized_token_list_decoders() {
    let mut map = HeaderMap::new();
    map.insert(http::header::ALLOW, HeaderValue::from_static("GET"));

    assert!(Allow::view(&map).expect("valid borrowed list").is_some());
    assert!(Allow::owned(&map).expect("valid owned list").is_some());
    assert!(
        Allow::owned_with(&map, DecodeMode::Relaxed)
            .expect("valid relaxed owned list")
            .is_some()
    );

    map.insert(http::header::ALLOW, HeaderValue::from_static("GET, bad token"));
    Allow::owned(&map).expect_err("a token-list member cannot contain a space");
}

#[test]
fn custom_http_header_name_with_quote_does_not_panic_in_map_adapter() {
    static QUOTE_NAME: LazyLock<FieldName> = LazyLock::new(|| FieldName::from(http::HeaderName::from_lowercase(b"x\"y").unwrap()));
    let quote_name: &'static FieldName = &QUOTE_NAME;
    let mut map = HeaderMap::new();
    map.set_values(quote_name, EncodedValues::single(FieldValue::from_static("ok")))
        .unwrap();
    assert_eq!(map.lines(quote_name).unwrap().len(), 1);
    assert_eq!(map.lines(quote_name).unwrap().repeated().next().unwrap().as_bytes(), b"ok");
    map.set_encoded(quote_name, FieldValueRef::new(b"updated")).unwrap();
    assert_eq!(map.lines(quote_name).unwrap().repeated().next().unwrap().as_bytes(), b"updated");
    map.remove_values(quote_name);
    assert!(map.lines(quote_name).is_none());
}

#[test]
fn sensitivity_and_redacted_debug_are_preserved_across_headers() {
    let mut sensitive = HeaderValue::from_static("bytes");
    sensitive.set_sensitive(true);
    let mut map = HeaderMap::new();
    map.insert(http::header::ACCEPT_RANGES, sensitive);
    let view = AcceptRanges::view(&map).unwrap().unwrap();
    let owned = AcceptRanges::owned(&map).unwrap().unwrap();
    let mut out = HeaderMap::new();
    view.insert_into(&mut out).unwrap();
    assert!(out[http::header::ACCEPT_RANGES].is_sensitive());
    let mut out_owned = HeaderMap::new();
    AcceptRanges::insert(&mut out_owned, owned).unwrap();
    assert!(out_owned[http::header::ACCEPT_RANGES].is_sensitive());

    let mut cc = HeaderValue::from_static("private, no-store");
    cc.set_sensitive(true);
    map.insert(http::header::CACHE_CONTROL, cc);
    let cc_owned = CacheControl::owned(&map).unwrap().unwrap();
    let mut cc_out = HeaderMap::new();
    CacheControl::insert(&mut cc_out, cc_owned).unwrap();
    assert!(cc_out[http::header::CACHE_CONTROL].is_sensitive());

    let mut repeated_cc = HeaderMap::new();
    repeated_cc.append(http::header::CACHE_CONTROL, HeaderValue::from_static("private"));
    let mut sensitive_second = HeaderValue::from_static("no-store");
    sensitive_second.set_sensitive(true);
    repeated_cc.append(http::header::CACHE_CONTROL, sensitive_second);
    let repeated_cc_owned = CacheControl::owned(&repeated_cc).unwrap().unwrap();
    let mut repeated_cc_out = HeaderMap::new();
    CacheControl::insert(&mut repeated_cc_out, repeated_cc_owned).unwrap();
    let repeated_cc_values: Vec<_> = repeated_cc_out.get_all(http::header::CACHE_CONTROL).iter().collect();
    assert_eq!(repeated_cc_values.len(), 1);
    assert_eq!(repeated_cc_values[0].as_bytes(), b"private, no-store");
    assert!(repeated_cc_values[0].is_sensitive());

    let mut method = HeaderValue::from_static("POST");
    method.set_sensitive(true);
    map.insert(http::header::ACCESS_CONTROL_REQUEST_METHOD, method);
    let m_view = AccessControlRequestMethod::view(&map).unwrap().unwrap();
    let m_owned = AccessControlRequestMethod::owned(&map).unwrap().unwrap();
    assert!(!format!("{m_view:?}").contains("POST"));
    assert!(!format!("{m_owned:?}").contains("POST"));
    let mut m_out = HeaderMap::new();
    AccessControlRequestMethod::insert(&mut m_out, m_owned).unwrap();
    assert!(m_out[http::header::ACCESS_CONTROL_REQUEST_METHOD].is_sensitive());

    let mut if_match = HeaderValue::from_static("*");
    if_match.set_sensitive(true);
    map.insert(http::header::IF_MATCH, if_match);
    let im_view = IfMatch::view(&map).unwrap().unwrap();
    let mut im_out = HeaderMap::new();
    im_view.insert_into(&mut im_out).unwrap();
    assert!(im_out[http::header::IF_MATCH].is_sensitive());

    let mut if_range = HeaderValue::from_static("\"secret-etag\"");
    if_range.set_sensitive(true);
    map.insert(http::header::IF_RANGE, if_range);
    let if_range_view = IfRange::view(&map).unwrap().unwrap();
    let if_range_owned = IfRange::owned(&map).unwrap().unwrap();
    assert!(!format!("{if_range_view:?}").contains("secret-etag"));
    assert!(!format!("{if_range_owned:?}").contains("secret-etag"));

    let mut range = HeaderValue::from_static("secret-unit=0-1");
    range.set_sensitive(true);
    map.insert(http::header::RANGE, range);
    let r_view = Range::view(&map).unwrap().unwrap();
    let r_owned = Range::owned(&map).unwrap().unwrap();
    assert!(!format!("{r_view:?}").contains("secret-unit"));
    assert!(!format!("{r_owned:?}").contains("secret-unit"));

    let mut cr = HeaderValue::from_static("secret-unit 0-1/2");
    cr.set_sensitive(true);
    map.insert(http::header::CONTENT_RANGE, cr);
    let content_range_view = ContentRange::view(&map).unwrap().unwrap();
    let content_range_owned = ContentRange::owned(&map).unwrap().unwrap();
    assert!(!format!("{content_range_view:?}").contains("secret-unit"));
    assert!(!format!("{content_range_owned:?}").contains("secret-unit"));

    // Use a non-default port retained by non-sensitive Debug as the redaction canary.
    let plain_acao = AccessControlAllowOriginOwned::from_origin("https://public.example:49151").unwrap();
    assert!(format!("{plain_acao:?}").contains("49151"));
    assert!(format!("{:?}", plain_acao.as_view()).contains("49151"));
    let mut acao = HeaderValue::from_static("https://secret.example:49151");
    acao.set_sensitive(true);
    map.insert(http::header::ACCESS_CONTROL_ALLOW_ORIGIN, acao);
    let acao_view = AccessControlAllowOrigin::view(&map).unwrap().unwrap();
    let acao_owned = AccessControlAllowOrigin::owned(&map).unwrap().unwrap();
    assert!(!format!("{acao_view:?}").contains("secret.example"));
    assert!(!format!("{acao_view:?}").contains("49151"));
    assert!(!format!("{acao_owned:?}").contains("secret.example"));
    assert!(!format!("{acao_owned:?}").contains("49151"));
}

#[test]
fn conditional_tag_view_forwarding_preserves_field_line_boundaries() {
    let tags = (0..130).map(|i| format!("\"t{i}\"")).collect::<Vec<_>>().join(", ");
    let mut map = HeaderMap::new();
    map.insert(http::header::IF_MATCH, HeaderValue::from_str(&tags).unwrap());
    let view = IfMatch::view(&map).unwrap().unwrap();
    let mut out = HeaderMap::new();
    view.insert_into(&mut out).unwrap();
    assert_eq!(out.get_all(http::header::IF_MATCH).iter().count(), 1);
    assert_eq!(out[http::header::IF_MATCH], tags.as_str());
}

#[test]
fn conditional_tag_view_forwarding_preserves_repeated_field_lines() {
    let mut map = HeaderMap::new();
    map.append(http::header::IF_MATCH, HeaderValue::from_static("\"first\""));
    map.append(http::header::IF_MATCH, HeaderValue::from_static("\"second\", W/\"third\""));
    let view = IfMatch::view(&map).unwrap().unwrap();
    let mut out = HeaderMap::new();
    view.insert_into(&mut out).unwrap();
    assert_eq!(
        out.get_all(http::header::IF_MATCH)
            .iter()
            .map(HeaderValue::as_bytes)
            .collect::<Vec<_>>(),
        [b"\"first\"".as_slice(), b"\"second\", W/\"third\"".as_slice()]
    );
}

#[test]
fn access_control_request_methods_order_by_wire_bytes() {
    let delete = AccessControlRequestMethodOwned::try_from("DELETE").unwrap();
    let foo = AccessControlRequestMethodOwned::try_from("FOO").unwrap();
    let get = AccessControlRequestMethodOwned::try_from("GET").unwrap();
    assert!(delete < foo);
    assert!(foo < get);
}

#[test]
fn append_encoded_handles_empty_and_multi_value_encoders() {
    let mut map = HeaderMap::new();
    map.append_encoded(&TRACE_ID, EncodedValues::new()).unwrap();
    assert!(!map.contains_key(TRACE_ID.as_str()));

    let multi = EncodedValues::from_vec(vec![FieldValue::from_static("first"), FieldValue::from_static("second")]);
    map.append_encoded(&TRACE_ID, multi).unwrap();
    assert_eq!(
        map.get_all(TRACE_ID.as_str()).iter().map(HeaderValue::as_bytes).collect::<Vec<_>>(),
        [b"first".as_slice(), b"second".as_slice()]
    );
}
