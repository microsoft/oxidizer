// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Bounded Bolero properties for header parsing and encoding.

#![cfg(feature = "headers-all")]

use std::any::type_name;
use std::sync::LazyLock;
use std::time::Duration;
use std::{iter, slice, str};

use http_headers::headers::{
    Accept, AcceptEncoding, AcceptEncodingView, AcceptLanguage, AcceptLanguageView, AcceptRanges, AcceptRangesView, AcceptView,
    AccessControlAllowCredentials, AccessControlAllowCredentialsView, AccessControlAllowHeaders, AccessControlAllowHeadersView,
    AccessControlAllowMethods, AccessControlAllowMethodsView, AccessControlAllowOrigin, AccessControlAllowOriginView,
    AccessControlExposeHeaders, AccessControlExposeHeadersView, AccessControlMaxAge, AccessControlMaxAgeOwned, AccessControlRequestHeaders,
    AccessControlRequestHeadersView, AccessControlRequestMethod, AccessControlRequestMethodView, Allow, AllowView, Authorization,
    AuthorizationOwned, AuthorizationView, Basic, BasicCredentials, Bearer, CacheControl, CacheControlOwned, CacheControlView,
    ContentLength, ContentLengthOwned, ContentRange, ContentRangeView, ContentSecurityPolicy, ContentSecurityPolicyView, ContentType,
    ContentTypeOwned, ContentTypeView, ETag, ETagOwned, ETagView, Host, HostView, IfMatch, IfMatchView, IfModifiedSince,
    IfModifiedSinceView, IfNoneMatch, IfNoneMatchView, IfRange, IfRangeView, IfUnmodifiedSince, IfUnmodifiedSinceView, LastModified,
    LastModifiedView, Location, LocationOwned, LocationView, MediaTypeParameterView, Range, RangeView, ReferrerPolicy, ReferrerPolicyView,
    SecWebSocketAccept, SecWebSocketAcceptView, SecWebSocketExtensions, SecWebSocketExtensionsView, SecWebSocketKey, SecWebSocketKeyView,
    SecWebSocketProtocol, SecWebSocketProtocolView, SecWebSocketVersion, SecWebSocketVersionOwned, Server, ServerView, SetCookie,
    SetCookieOwned, SetCookieView, StrictTransportSecurity, StrictTransportSecurityView, UserAgent, UserAgentOwned, UserAgentView, Vary,
    VaryView, XContentTypeOptions, XContentTypeOptionsView,
};
use http_headers::sink::{EncodedValues, FieldSink, InsertError};
use http_headers::source::{FieldLines, FieldSource, MAX_CUSTOM_LIST_ITEMS};
use http_headers::{DecodeError, DecodeErrorKind, DecodeMode, Field, FieldName, FieldValue, FieldValueRef};

use self::common::TestMap;

mod common;

const BOUNDED_ITERATIONS: usize = 2_048;
const BOUNDED_TEST_TIME: Duration = Duration::from_millis(400);
const MAX_VALUE_LENGTH: usize = 512;
const MAX_FIELD_LINES_U8: u8 = 3;

static COMMA_LIST: LazyLock<FieldName> = LazyLock::new(|| FieldName::from_static("x-comma-list"));
static SEMICOLON_LIST: LazyLock<FieldName> = LazyLock::new(|| FieldName::from_static("x-semicolon-list"));

impl TestMap {
    fn new() -> Self {
        Self::default()
    }

    fn append(&mut self, name: FieldName, value: FieldValue) {
        self.0.entry(name).or_default().push(value);
    }
}

macro_rules! bounded {
    () => {
        bolero::check!()
            .with_iterations(BOUNDED_ITERATIONS)
            .with_test_time(BOUNDED_TEST_TIME)
    };
}

#[derive(Debug, Eq, PartialEq)]
enum ParseOutcome {
    Parsed(Vec<Vec<u8>>),
    Rejected(DecodeErrorKind, Option<usize>),
}

#[derive(Debug, Eq, PartialEq)]
enum DecoderOutcome {
    Absent,
    Present,
    Rejected(DecodeError),
}

#[derive(Debug, Eq, PartialEq)]
enum ContentTypeOutcome {
    Parsed {
        type_: String,
        subtype: String,
        parameters: Vec<(String, Vec<u8>)>,
    },
    Rejected(DecodeErrorKind, Option<usize>),
    Absent,
}

type DelimitedEvent = Result<Vec<u8>, (DecodeErrorKind, Option<usize>)>;

// Deliberately disagrees so the generic oracle cannot silently skip a Field.
struct AsymmetricField<const BORROWED_ACCEPTS: bool>;

impl<const BORROWED_ACCEPTS: bool> Field for AsymmetricField<BORROWED_ACCEPTS> {
    type View<'a> = ();
    type Owned = FieldValue;

    fn name() -> &'static FieldName {
        &COMMA_LIST
    }

    fn view_with<S>(_source: &S, _mode: DecodeMode) -> Result<Option<Self::View<'_>>, DecodeError>
    where
        S: FieldSource + ?Sized,
    {
        if BORROWED_ACCEPTS {
            Ok(Some(()))
        } else {
            Err(DecodeError::new(Self::name(), DecodeErrorKind::InvalidSyntax))
        }
    }

    fn owned_with<S>(_source: &S, _mode: DecodeMode) -> Result<Option<Self::Owned>, DecodeError>
    where
        S: FieldSource + ?Sized,
    {
        if BORROWED_ACCEPTS {
            Err(DecodeError::new(Self::name(), DecodeErrorKind::InvalidSyntax))
        } else {
            Ok(Some(FieldValue::from_static("member")))
        }
    }

    fn insert<S>(sink: &mut S, value: Self::Owned) -> Result<(), InsertError>
    where
        S: FieldSink + ?Sized,
    {
        sink.set_values(Self::name(), EncodedValues::single(value))
    }
}

fn valid_field_byte(byte: u8) -> u8 {
    if byte == b'\t' || byte >= b' ' && byte != 0x7f {
        byte
    } else {
        const STRUCTURAL: &[u8] = b",;\"\\ =/%#";
        STRUCTURAL[usize::from(byte) % STRUCTURAL.len()]
    }
}

fn shaped_field_value(input: &[u8]) -> FieldValue {
    let bytes: Vec<_> = input.iter().copied().take(MAX_VALUE_LENGTH).map(valid_field_byte).collect();
    FieldValue::from_bytes(&bytes).expect("the generator emits only valid field-value bytes")
}

fn shaped_field_values(input: &[u8]) -> Vec<FieldValue> {
    let (selector, input) = input.split_first().map_or((0, &[][..]), |(first, rest)| (*first, rest));
    let count = usize::from(selector % MAX_FIELD_LINES_U8) + 1;
    (0..count)
        .map(|index| {
            let start = input.len() * index / count;
            let end = input.len() * (index + 1) / count;
            shaped_field_value(&input[start..end])
        })
        .collect()
}

fn map_with_values<H: Field>(values: &[FieldValue]) -> TestMap {
    let mut map = TestMap::new();
    for value in values {
        map.append(H::name().clone(), value.clone());
    }
    map
}

fn inserted_bytes<H: Field>(header: H::Owned) -> Vec<Vec<u8>> {
    let mut map = TestMap::new();
    H::insert(&mut map, header).expect("an empty header map has capacity");
    map.get_all(H::name()).iter().map(|value| value.as_bytes().to_vec()).collect()
}

fn borrowed_outcome<H: Field>(map: &TestMap) -> ParseOutcome {
    match H::view(map) {
        Ok(Some(_view)) => ParseOutcome::Parsed(Vec::new()),
        Ok(None) => ParseOutcome::Parsed(Vec::new()),
        Err(error) => ParseOutcome::Rejected(error.kind(), error.value_index()),
    }
}

fn owned_outcome<H: Field>(map: &TestMap) -> ParseOutcome {
    match H::owned(map) {
        Ok(Some(header)) => ParseOutcome::Parsed(inserted_bytes::<H>(header)),
        Ok(None) => ParseOutcome::Parsed(Vec::new()),
        Err(error) => ParseOutcome::Rejected(error.kind(), error.value_index()),
    }
}

fn content_type_projection<'a>(
    type_: Result<&'a str, DecodeError>,
    subtype: Result<&'a str, DecodeError>,
    parameters: impl Iterator<Item = Result<MediaTypeParameterView<'a>, DecodeError>>,
) -> ContentTypeOutcome {
    let type_ = match type_ {
        Ok(type_) => type_,
        Err(error) => return ContentTypeOutcome::Rejected(error.kind(), error.value_index()),
    };
    let subtype = match subtype {
        Ok(subtype) => subtype,
        Err(error) => return ContentTypeOutcome::Rejected(error.kind(), error.value_index()),
    };
    let mut projected_parameters = Vec::new();
    for parameter in parameters {
        match parameter {
            Ok(parameter) => projected_parameters.push((parameter.name().to_owned(), parameter.value().to_vec())),
            Err(error) => return ContentTypeOutcome::Rejected(error.kind(), error.value_index()),
        }
    }
    ContentTypeOutcome::Parsed {
        type_: type_.to_owned(),
        subtype: subtype.to_owned(),
        parameters: projected_parameters,
    }
}

fn content_type_view_outcome(map: &TestMap) -> ContentTypeOutcome {
    match ContentType::view(map) {
        Ok(Some(value)) => content_type_projection(value.type_(), value.subtype(), value.parameters()),
        Ok(None) => ContentTypeOutcome::Absent,
        Err(error) => ContentTypeOutcome::Rejected(error.kind(), error.value_index()),
    }
}

fn content_type_owned_outcome(map: &TestMap) -> ContentTypeOutcome {
    match ContentType::owned(map) {
        Ok(Some(value)) => content_type_projection(value.type_(), value.subtype(), value.parameters()),
        Ok(None) => ContentTypeOutcome::Absent,
        Err(error) => ContentTypeOutcome::Rejected(error.kind(), error.value_index()),
    }
}

fn normalized_outcome<T>(result: &Result<Option<T>, DecodeError>) -> DecoderOutcome {
    match result {
        Ok(None) => DecoderOutcome::Absent,
        Ok(Some(_)) => DecoderOutcome::Present,
        Err(error) => DecoderOutcome::Rejected(*error),
    }
}

fn assert_parser_consistency<H: Field>(values: &[FieldValue]) {
    let map = map_with_values::<H>(values);
    let strict_borrowed = H::view_with(&map, DecodeMode::Strict);
    let strict_owned = H::owned_with(&map, DecodeMode::Strict);
    let relaxed_borrowed = H::view_with(&map, DecodeMode::Relaxed);
    let relaxed_owned = H::owned_with(&map, DecodeMode::Relaxed);

    if strict_owned.as_ref().is_ok_and(Option::is_some) {
        assert!(
            relaxed_owned.as_ref().is_ok_and(Option::is_some),
            "{} Strict accepted but Relaxed rejected: strict={:?}, relaxed={:?}, values={values:?}",
            type_name::<H>(),
            strict_owned.as_ref().err(),
            relaxed_owned.as_ref().err(),
        );
    }

    for (mode, borrowed, owned) in [
        (DecodeMode::Strict, strict_borrowed, strict_owned),
        (DecodeMode::Relaxed, relaxed_borrowed, relaxed_owned),
    ] {
        assert_eq!(
            normalized_outcome(&borrowed),
            normalized_outcome(&owned),
            "{} {mode:?} borrowed and owned decoders disagree: borrowed error {:?}, owned error {:?}, values {values:?}",
            type_name::<H>(),
            borrowed.as_ref().err(),
            owned.as_ref().err()
        );

        if let Ok(header) = owned {
            let encoded = header.map_or_else(Vec::new, inserted_bytes::<H>);
            let round_trip_values: Vec<_> = encoded
                .iter()
                .map(|bytes| FieldValue::from_bytes(bytes).expect("a header must encode valid FieldValue bytes"))
                .collect();
            let round_trip = map_with_values::<H>(&round_trip_values);
            let decoded = H::owned_with(&round_trip, mode).expect("encoding a decoded header must preserve acceptance in the same mode");
            let re_viewed = H::view_with(&round_trip, mode).expect("re-viewing encoded bytes must preserve acceptance in the same mode");
            assert_eq!(re_viewed.is_some(), decoded.is_some());
            // Empty lists may encode no lines and become absent on decoding.
            assert_eq!(
                decoded.map_or_else(Vec::new, inserted_bytes::<H>),
                encoded,
                "{} {mode:?} owned encode/decode round trip changed field bytes",
                type_name::<H>()
            );
        }
    }
}

trait InsertableView {
    fn insert_into_sink<S: FieldSink>(self, sink: &mut S) -> Result<(), InsertError>;
}

macro_rules! impl_insertable_view {
    ($($ty:ty),* $(,)?) => {
        $(
            impl InsertableView for $ty {
                fn insert_into_sink<S: FieldSink>(self, sink: &mut S) -> Result<(), InsertError> {
                    self.insert_into(sink)
                }
            }
        )*
    };
}

impl_insertable_view!(
    AcceptView<'_>,
    AcceptEncodingView<'_>,
    AcceptLanguageView<'_>,
    AcceptRangesView<'_>,
    AccessControlAllowCredentialsView<'_>,
    AccessControlAllowHeadersView<'_>,
    AccessControlAllowMethodsView<'_>,
    AccessControlAllowOriginView<'_>,
    AccessControlExposeHeadersView<'_>,
    AccessControlMaxAgeOwned,
    AccessControlRequestHeadersView<'_>,
    AccessControlRequestMethodView<'_>,
    AllowView<'_>,
    AuthorizationView<'_, Basic>,
    AuthorizationView<'_, Bearer>,
    CacheControlView<'_>,
    ContentLengthOwned,
    ContentRangeView<'_>,
    ContentSecurityPolicyView<'_>,
    ContentTypeView<'_>,
    ETagView<'_>,
    HostView<'_>,
    IfMatchView<'_>,
    IfModifiedSinceView<'_>,
    IfNoneMatchView<'_>,
    IfRangeView<'_>,
    IfUnmodifiedSinceView<'_>,
    LastModifiedView<'_>,
    LocationView<'_>,
    RangeView<'_>,
    ReferrerPolicyView<'_>,
    SecWebSocketAcceptView<'_>,
    SecWebSocketExtensionsView<'_>,
    SecWebSocketKeyView<'_>,
    SecWebSocketProtocolView<'_>,
    SecWebSocketVersionOwned,
    ServerView<'_>,
    SetCookieView<'_>,
    StrictTransportSecurityView<'_>,
    UserAgentView<'_>,
    VaryView<'_>,
    XContentTypeOptionsView<'_>,
);

fn assert_parser_consistency_full<H: Field>(values: &[FieldValue])
where
    for<'a> H::View<'a>: InsertableView,
{
    assert_parser_consistency::<H>(values);
    let map = map_with_values::<H>(values);
    for mode in [DecodeMode::Strict, DecodeMode::Relaxed] {
        if let (Ok(Some(view)), Ok(Some(owned))) = (H::view_with(&map, mode), H::owned_with(&map, mode)) {
            let mut view_map = TestMap::new();
            view.insert_into_sink(&mut view_map)
                .expect("decoded view must insert into an empty sink");
            // Re-decoding into an owned value and re-encoding intentionally normalizes
            // equivalent list representations (such as repeated lines vs a combined line).
            let normalized_from_view = H::owned_with(&view_map, mode)
                .expect("view.insert_into bytes must re-decode in the same mode")
                .map_or_else(Vec::new, inserted_bytes::<H>);
            let from_owned = inserted_bytes::<H>(owned);
            assert_eq!(
                normalized_from_view,
                from_owned,
                "{} {mode:?} normalized insertion encodings disagreed after owned re-decoding",
                type_name::<H>(),
            );
        }
    }
}

fn grammar_guided_values(input: &[u8], prefixes: &[&[u8]]) -> Vec<FieldValue> {
    let Some((selector, rest)) = input.split_first() else {
        return vec![FieldValue::from_static("")];
    };
    let mode = selector % 4;
    if mode == 0 || prefixes.is_empty() {
        return shaped_field_values(rest);
    }
    let prefix = prefixes[usize::from(*selector / 4) % prefixes.len()];
    let mut bytes = Vec::with_capacity(prefix.len() + rest.len().min(MAX_VALUE_LENGTH));
    bytes.extend_from_slice(prefix);
    bytes.extend(rest.iter().copied().take(MAX_VALUE_LENGTH).map(valid_field_byte));
    let first = FieldValue::from_bytes(&bytes).expect("grammar-guided prefix and tail are valid FieldValue bytes");
    if mode == 3 && !rest.is_empty() {
        let second = shaped_field_value(rest);
        vec![first, second]
    } else {
        vec![first]
    }
}

struct RawSliceSource<'a> {
    name: &'static FieldName,
    lines: Vec<FieldValueRef<'a>>,
}

impl FieldSource for RawSliceSource<'_> {
    fn lines(&self, name: &'static FieldName) -> Option<FieldLines<'_>> {
        if name == self.name {
            FieldLines::from_borrowed(name, &self.lines)
        } else {
            None
        }
    }
}

fn assert_duplicate_singleton_rejected<H: Field>(value: FieldValue) {
    let values = [value.clone(), value];
    assert_eq!(
        owned_outcome::<H>(&map_with_values::<H>(&values)),
        ParseOutcome::Rejected(DecodeErrorKind::UnexpectedMultipleValues, None)
    );
}

fn assert_absence_differs_from_empty<H: Field>() {
    assert_eq!(owned_outcome::<H>(&TestMap::new()), ParseOutcome::Parsed(Vec::new()));
    let empty = [FieldValue::from_static("")];
    assert!(
        matches!(owned_outcome::<H>(&map_with_values::<H>(&empty)), ParseOutcome::Rejected(_, _)),
        "a present empty {} value must not be treated as absence",
        H::name()
    );
}

fn assert_constructed_round_trip<H>(header: H::Owned)
where
    H: Field,
{
    let mut map = TestMap::new();
    H::insert(&mut map, header).expect("an empty header map has capacity");
    let expected: Vec<_> = map.get_all(H::name()).iter().map(|value| value.as_bytes().to_vec()).collect();
    assert_eq!(borrowed_outcome::<H>(&map), ParseOutcome::Parsed(Vec::new()));
    assert_eq!(owned_outcome::<H>(&map), ParseOutcome::Parsed(expected.clone()));

    let values: Vec<_> = expected
        .iter()
        .map(|bytes| FieldValue::from_bytes(bytes).expect("typed encoding must produce FieldValue bytes"))
        .collect();
    assert_eq!(owned_outcome::<H>(&map_with_values::<H>(&values)), ParseOutcome::Parsed(expected));
}

fn trim_ows(bytes: &[u8]) -> &[u8] {
    let start = bytes.iter().position(|byte| !matches!(byte, b' ' | b'\t')).unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !matches!(byte, b' ' | b'\t'))
        .map_or(start, |index| index + 1);
    &bytes[start..end]
}

fn reference_delimited_events(values: &[FieldValue], delimiter: u8) -> Vec<DelimitedEvent> {
    let mut events = Vec::new();
    let mut item_count = 0;
    for (value_index, value) in values.iter().enumerate() {
        let bytes = value.as_bytes();
        let mut start = 0;
        let mut quoted = false;
        let mut escaped = false;
        for (position, byte) in bytes.iter().copied().enumerate() {
            if escaped {
                escaped = false;
            } else if quoted && byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = !quoted;
            } else if !quoted && byte == delimiter {
                let item = trim_ows(&bytes[start..position]);
                if delimiter != b',' || !item.is_empty() {
                    if item_count == MAX_CUSTOM_LIST_ITEMS {
                        events.push(Err((DecodeErrorKind::SourceLimitExceeded, None)));
                        return events;
                    }
                    item_count += 1;
                    events.push(Ok(item.to_vec()));
                }
                start = position + 1;
            }
        }
        if quoted || escaped {
            // Unterminated quotes fail only the current physical line; iteration continues on the next line.
            events.push(Err((DecodeErrorKind::UnterminatedQuote, Some(value_index))));
            continue;
        }
        let item = trim_ows(&bytes[start..]);
        if delimiter != b',' || !item.is_empty() {
            if item_count == MAX_CUSTOM_LIST_ITEMS {
                events.push(Err((DecodeErrorKind::SourceLimitExceeded, None)));
                return events;
            }
            item_count += 1;
            events.push(Ok(item.to_vec()));
        }
    }
    events
}

fn actual_delimited_events(values: &[FieldValue], delimiter: u8) -> Vec<DelimitedEvent> {
    let name = if delimiter == b',' { &COMMA_LIST } else { &SEMICOLON_LIST };
    let Some(lines) = FieldLines::from_slice(name, values) else {
        return Vec::new();
    };
    let items = if delimiter == b',' {
        lines.comma_items()
    } else {
        lines.semicolon_items()
    };
    items
        .map(|event| match event {
            Ok(item) => Ok(item.to_vec()),
            Err(error) => Err((error.kind(), error.value_index())),
        })
        .collect()
}

fn token_from(input: &[u8], salt: u8) -> String {
    const TOKEN: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789!#$%&'*+-.^_`|~";
    let mut output = String::new();
    for byte in input.iter().copied().take(24) {
        output.push(char::from(TOKEN[usize::from(byte.wrapping_add(salt)) % TOKEN.len()]));
    }
    if output.is_empty() {
        output.push(char::from(TOKEN[usize::from(salt) % TOKEN.len()]));
    }
    output
}

fn token68_from(input: &[u8]) -> String {
    const TOKEN68: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-._~+/";
    let mut output = String::new();
    for byte in input.iter().copied().take(24) {
        output.push(char::from(TOKEN68[usize::from(byte) % TOKEN68.len()]));
    }
    if output.is_empty() {
        output.push('A');
    }
    output.extend(iter::repeat_n('=', usize::from(input.first().copied().unwrap_or(0) % 3)));
    output
}

fn opaque_from(input: &[u8]) -> String {
    input
        .iter()
        .copied()
        .take(32)
        .map(|byte| {
            let printable = b'!' + byte % (b'~' - b'!' + 1);
            char::from(if printable == b'"' { b'#' } else { printable })
        })
        .collect()
}

fn quoted_text_from(input: &[u8]) -> String {
    const QUOTED: &[u8] = b"abcXYZ019 ,;=";
    input
        .iter()
        .copied()
        .take(24)
        .map(|byte| char::from(QUOTED[usize::from(byte) % QUOTED.len()]))
        .collect()
}

fn bounded_bytes(input: &[u8], start: usize) -> Vec<u8> {
    input.iter().copied().skip(start).take(64).collect()
}

#[test]
#[should_panic(expected = "borrowed and owned decoders disagree")]
fn parser_consistency_rejects_borrowed_only_acceptance() {
    assert_parser_consistency::<AsymmetricField<true>>(&[FieldValue::from_static("member")]);
}

#[test]
#[should_panic(expected = "borrowed and owned decoders disagree")]
fn parser_consistency_rejects_owned_only_acceptance() {
    assert_parser_consistency::<AsymmetricField<false>>(&[FieldValue::from_static("member")]);
}

#[test]
fn parser_outcomes_distinguish_absence_presence_and_rejection() {
    let syntax_err = DecodeError::new(&COMMA_LIST, DecodeErrorKind::InvalidSyntax);
    let missing_err = DecodeError::new(&COMMA_LIST, DecodeErrorKind::MissingValue);
    assert_eq!(normalized_outcome::<()>(&Ok(None)), DecoderOutcome::Absent);
    assert_eq!(normalized_outcome(&Ok(Some(()))), DecoderOutcome::Present);
    assert_eq!(normalized_outcome::<()>(&Err(syntax_err)), DecoderOutcome::Rejected(syntax_err));
    assert_ne!(
        normalized_outcome::<()>(&Err(syntax_err)),
        normalized_outcome::<()>(&Err(missing_err)),
    );
}

#[test]
fn websocket_parity_preserves_distinct_diagnostics_and_empty_line_semantics() {
    let empty = [FieldValue::from_static(", ,")];
    let map = map_with_values::<SecWebSocketProtocol>(&empty);
    assert_eq!(
        borrowed_outcome::<SecWebSocketProtocol>(&map),
        ParseOutcome::Rejected(DecodeErrorKind::MissingValue, None)
    );
    assert_eq!(
        owned_outcome::<SecWebSocketProtocol>(&map),
        ParseOutcome::Rejected(DecodeErrorKind::MissingValue, None)
    );

    for raw in [
        &[][..],
        &[""],
        &[" \t "],
        &[", ,"],
        &["\"unterminated"],
        &["chat"],
        &["", "chat"],
        &["chat", ""],
        &[" ,\t, ", "chat", ""],
    ] {
        let values: Vec<_> = raw.iter().map(|value| FieldValue::from_static(value)).collect();
        assert_parser_consistency::<SecWebSocketProtocol>(&values);
        assert_parser_consistency::<SecWebSocketExtensions>(&values);
        assert_parser_consistency::<CacheControl>(&values);
    }
}

#[test]
#[cfg_attr(miri, ignore = "Bolero corpus replay requires filesystem access unavailable under Miri isolation")]
fn arbitrary_header_values_do_not_panic() {
    const CORE_PREFIXES: &[&[u8]] = &[
        b"Bearer ",
        b"Basic ",
        b"max-age=",
        b"text/html; ",
        b"W/\"",
        b"https://example.com/",
        b"session=",
    ];
    bounded!().for_each(|input: &[u8]| {
        let values = grammar_guided_values(input, CORE_PREFIXES);
        assert_parser_consistency_full::<Authorization<Bearer>>(&values);
        assert_parser_consistency_full::<Authorization<Basic>>(&values);
        assert_parser_consistency_full::<CacheControl>(&values);
        assert_parser_consistency_full::<ContentLength>(&values);
        assert_parser_consistency_full::<ContentType>(&values);
        assert_parser_consistency_full::<ETag>(&values);
        assert_parser_consistency_full::<Location>(&values);
        assert_parser_consistency_full::<SetCookie>(&values);
        assert_parser_consistency_full::<UserAgent>(&values);

        let basic_map = map_with_values::<Authorization<Basic>>(&values);
        let mut credentials = BasicCredentials::new();
        if let Ok(Some(authorization)) = Authorization::<Basic>::view(&basic_map) {
            let _ = authorization.extract(&mut credentials);
        }
    });
}

#[test]
#[cfg_attr(miri, ignore = "Bolero corpus replay requires filesystem access unavailable under Miri isolation")]
fn expanded_header_values_do_not_panic() {
    const NEGOTIATION_PREFIXES: &[&[u8]] = &[
        b"example.com:",
        b"[::1]:",
        "ｅｘａｍｐｌｅ．ｃｏｍ".as_bytes(),
        b"text/html;q=0.",
        b"gzip;q=0.",
        b"en-US;q=0.",
    ];
    bounded!().for_each(|input: &[u8]| {
        let values = grammar_guided_values(input, NEGOTIATION_PREFIXES);
        assert_parser_consistency_full::<Host>(&values);
        assert_parser_consistency_full::<Accept>(&values);
        assert_parser_consistency_full::<AcceptEncoding>(&values);
        assert_parser_consistency_full::<AcceptLanguage>(&values);
        assert_parser_consistency_full::<Allow>(&values);
        assert_parser_consistency_full::<Vary>(&values);
        assert_parser_consistency_full::<Server>(&values);

        // Semantic parity for Host across Strict and Relaxed (including IDNA reparse).
        let host_map = map_with_values::<Host>(&values);
        for mode in [DecodeMode::Strict, DecodeMode::Relaxed] {
            if let (Ok(Some(view)), Ok(Some(owned))) = (Host::view_with(&host_map, mode), Host::owned_with(&host_map, mode)) {
                assert_eq!(Ok(view.host()), owned.host());
                assert_eq!(Ok(view.port()), owned.port());
            }
        }
    });
}

#[test]
#[cfg_attr(miri, ignore = "Bolero corpus replay requires filesystem access unavailable under Miri isolation")]
fn conditional_and_range_headers_consistent() {
    const PREFIXES: &[&[u8]] = &[
        b"W/\"",
        b"\"",
        b"Thu, 01 Jan 1970 00:00:00 GMT",
        b"bytes=0-",
        b"bytes=-",
        b"bytes 0-1/",
        b"bytes */",
        b"bytes",
        b"none",
    ];
    bounded!().for_each(|input: &[u8]| {
        let values = grammar_guided_values(input, PREFIXES);
        assert_parser_consistency_full::<IfMatch>(&values);
        assert_parser_consistency_full::<IfNoneMatch>(&values);
        assert_parser_consistency_full::<IfModifiedSince>(&values);
        assert_parser_consistency_full::<IfUnmodifiedSince>(&values);
        assert_parser_consistency_full::<LastModified>(&values);
        assert_parser_consistency_full::<IfRange>(&values);
        assert_parser_consistency_full::<Range>(&values);
        assert_parser_consistency_full::<ContentRange>(&values);
        assert_parser_consistency_full::<AcceptRanges>(&values);
    });
}

#[test]
#[cfg_attr(miri, ignore = "Bolero corpus replay requires filesystem access unavailable under Miri isolation")]
fn cors_and_security_headers_consistent() {
    const PREFIXES: &[&[u8]] = &[
        b"https://example.com",
        b"true",
        b"GET, POST, ",
        b"max-age=31536000; ",
        b"default-src 'self'; ",
        b"nosniff",
        b"no-referrer, ",
    ];
    bounded!().for_each(|input: &[u8]| {
        let values = grammar_guided_values(input, PREFIXES);
        assert_parser_consistency_full::<AccessControlAllowOrigin>(&values);
        assert_parser_consistency_full::<AccessControlAllowCredentials>(&values);
        assert_parser_consistency_full::<AccessControlAllowHeaders>(&values);
        assert_parser_consistency_full::<AccessControlAllowMethods>(&values);
        assert_parser_consistency_full::<AccessControlExposeHeaders>(&values);
        assert_parser_consistency_full::<AccessControlMaxAge>(&values);
        assert_parser_consistency_full::<AccessControlRequestHeaders>(&values);
        assert_parser_consistency_full::<AccessControlRequestMethod>(&values);
        assert_parser_consistency_full::<StrictTransportSecurity>(&values);
        assert_parser_consistency_full::<ContentSecurityPolicy>(&values);
        assert_parser_consistency_full::<XContentTypeOptions>(&values);
        assert_parser_consistency_full::<ReferrerPolicy>(&values);
    });
}

#[test]
#[cfg_attr(miri, ignore = "Bolero corpus replay requires filesystem access unavailable under Miri isolation")]
fn websocket_headers_consistent() {
    const PREFIXES: &[&[u8]] = &[
        b"dGhlIHNhbXBsZSBub25jZQ==",
        b"s3pPLMBiTxaQ9kYGzzhZRbK+xOo=",
        b"13",
        b"chat, superchat, ",
        b"permessage-deflate; ",
    ];
    bounded!().for_each(|input: &[u8]| {
        let values = grammar_guided_values(input, PREFIXES);
        assert_parser_consistency_full::<SecWebSocketKey>(&values);
        assert_parser_consistency_full::<SecWebSocketAccept>(&values);
        assert_parser_consistency_full::<SecWebSocketVersion>(&values);
        assert_parser_consistency_full::<SecWebSocketProtocol>(&values);
        assert_parser_consistency_full::<SecWebSocketExtensions>(&values);
    });
}

#[test]
#[cfg_attr(miri, ignore = "Bolero corpus replay requires filesystem access unavailable under Miri isolation")]
fn core_primitives_and_raw_source_match_oracles() {
    bounded!().for_each(|input: &[u8]| {
        let bounded = &input[..input.len().min(MAX_VALUE_LENGTH)];

        // FieldName differential against RFC 9110 tchar + ASCII case-insensitive equality.
        let is_valid_name = !bounded.is_empty()
            && bounded
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(byte));
        assert_eq!(FieldName::try_from_bytes(bounded).is_ok(), is_valid_name);
        if let Ok(name) = FieldName::try_from_bytes(bounded) {
            let flipped: Vec<u8> = bounded
                .iter()
                .map(|byte| {
                    if byte.is_ascii_lowercase() {
                        byte.to_ascii_uppercase()
                    } else if byte.is_ascii_uppercase() {
                        byte.to_ascii_lowercase()
                    } else {
                        *byte
                    }
                })
                .collect();
            let other = FieldName::try_from_bytes(&flipped).expect("case-flipped valid FieldName stays valid");
            assert_eq!(name, other);
            assert_eq!(name.as_str(), other.as_str());
        }

        // FieldValue differential against RFC 9110 field-value byte set.
        let is_valid_value = bounded.iter().all(|byte| *byte == b'\t' || (*byte >= b' ' && *byte != 0x7f));
        assert_eq!(FieldValue::from_bytes(bounded).is_ok(), is_valid_value);

        // Borrowed and owned raw-source decoding must agree on presence, absence, and decode errors, including for control bytes.
        let raw_source = RawSliceSource {
            name: ContentType::name(),
            lines: vec![FieldValueRef::new(bounded)],
        };
        assert_eq!(
            normalized_outcome(&ContentType::view_with(&raw_source, DecodeMode::Strict)),
            normalized_outcome(&ContentType::owned_with(&raw_source, DecodeMode::Strict)),
        );
        let raw_host = RawSliceSource {
            name: Host::name(),
            lines: vec![FieldValueRef::new(bounded)],
        };
        assert_eq!(
            normalized_outcome(&Host::view_with(&raw_host, DecodeMode::Relaxed)),
            normalized_outcome(&Host::owned_with(&raw_host, DecodeMode::Relaxed)),
        );

        // ContentLength decimal u64 oracle on single valid field value.
        if let Ok(field_value) = FieldValue::from_bytes(bounded) {
            let map = map_with_values::<ContentLength>(&[field_value]);
            let trimmed = trim_ows(bounded);
            let single_decimal = !trimmed.is_empty()
                && trimmed.iter().all(u8::is_ascii_digit)
                && std::str::from_utf8(trimmed).ok().and_then(|s| s.parse::<u64>().ok()).is_some();
            if single_decimal {
                let expected = std::str::from_utf8(trimmed).unwrap().parse::<u64>().unwrap();
                assert_eq!(ContentLength::view(&map), Ok(Some(ContentLengthOwned::new(expected))));
                assert_eq!(ContentLength::owned(&map), Ok(Some(ContentLengthOwned::new(expected))));
            }
        }

        // Long label boundary (250..=256 bytes) for Host without panic or view/owned divergence.
        if let Some(&delta) = bounded.first() {
            let label_len = 250 + usize::from(delta % 7);
            let mut long_host = vec![b'a'; label_len];
            long_host.extend_from_slice(b".example");
            let value = FieldValue::from_bytes(&long_host).expect("ASCII label is a valid FieldValue");
            assert_parser_consistency_full::<Host>(&[value]);
        }

        // Compare Cache-Control decoding outcomes from HeaderMap and TestMap for values both containers can store.
        #[cfg(feature = "http")]
        if let Ok(field_value) = FieldValue::from_bytes(bounded) {
            let test_map = map_with_values::<CacheControl>(std::slice::from_ref(&field_value));
            let mut header_map = http::HeaderMap::new();
            if let Ok(hv) = http::HeaderValue::from_bytes(field_value.as_bytes()) {
                header_map.insert(http::header::CACHE_CONTROL, hv);
                assert_eq!(
                    normalized_outcome(&CacheControl::owned(&test_map)),
                    normalized_outcome(&CacheControl::owned(&header_map)),
                );
                assert_eq!(
                    normalized_outcome(&CacheControl::view(&test_map)),
                    normalized_outcome(&CacheControl::view(&header_map)),
                );
            }
        }
    });
}

#[test]
#[cfg_attr(miri, ignore = "Bolero corpus replay requires filesystem access unavailable under Miri isolation")]
fn comma_and_quoted_delimiters_match_reference() {
    let recovery_seeds = [
        vec![
            FieldValue::from_static("alpha, \"unterminated"),
            FieldValue::from_static("beta, \"c,d\""),
        ],
        vec![
            FieldValue::from_static("p0=1; \"unterminated"),
            FieldValue::from_static("p1=2; p2=\"a;b\""),
        ],
        vec![
            FieldValue::from_bytes(
                iter::repeat_n("x", MAX_CUSTOM_LIST_ITEMS + 1)
                    .collect::<Vec<_>>()
                    .join(",")
                    .as_bytes(),
            )
            .unwrap(),
            FieldValue::from_static("\"trailing-after-budget"),
        ],
    ];
    for seed in &recovery_seeds {
        assert_eq!(actual_delimited_events(seed, b','), reference_delimited_events(seed, b','));
        assert_eq!(actual_delimited_events(seed, b';'), reference_delimited_events(seed, b';'));
    }

    bounded!().for_each(|input: &[u8]| {
        let values = shaped_field_values(input);
        assert_eq!(actual_delimited_events(&values, b','), reference_delimited_events(&values, b','));
        assert_eq!(actual_delimited_events(&values, b';'), reference_delimited_events(&values, b';'));
    });
}

fn assert_content_type_cached_and_fallback_pair(cached_wire: &str, fallback_wire: &str) {
    assert_ne!(cached_wire, fallback_wire);
    assert!(cached_wire.eq_ignore_ascii_case(fallback_wire));

    let cached_value = FieldValue::from_bytes(cached_wire.as_bytes()).expect("cached Content-Type fixture is valid");
    let fallback_value = FieldValue::from_bytes(fallback_wire.as_bytes()).expect("fallback Content-Type fixture is valid");
    let cached_map = map_with_values::<ContentType>(slice::from_ref(&cached_value));
    let fallback_map = map_with_values::<ContentType>(slice::from_ref(&fallback_value));

    let cached_view = ContentType::view(&cached_map)
        .expect("cached Content-Type view decodes")
        .expect("cached Content-Type is present");
    let cached_owned = ContentType::owned(&cached_map)
        .expect("cached Content-Type owned decodes")
        .expect("cached Content-Type is present");
    let fallback_view = ContentType::view(&fallback_map)
        .expect("fallback Content-Type view decodes")
        .expect("fallback Content-Type is present");
    let fallback_owned = ContentType::owned(&fallback_map)
        .expect("fallback Content-Type owned decodes")
        .expect("fallback Content-Type is present");

    // Exact common spellings must take the cached metadata path while case-varied spellings take the fallback parser.
    assert!(!format!("{cached_view:?}").contains("Parsed("), "{cached_wire}");
    assert!(!format!("{cached_owned:?}").contains("Parsed("), "{cached_wire}");
    assert!(format!("{fallback_view:?}").contains("Parsed("), "{fallback_wire}");
    assert!(format!("{fallback_owned:?}").contains("Parsed("), "{fallback_wire}");

    assert_eq!(
        cached_view.parameter("CHARSET").expect("cached charset lookup succeeds"),
        fallback_view.parameter("CHARSET").expect("fallback charset lookup succeeds"),
        "{cached_wire} vs {fallback_wire}"
    );
    assert_eq!(
        cached_owned.parameter("CHARSET").expect("cached charset lookup succeeds"),
        fallback_owned.parameter("CHARSET").expect("fallback charset lookup succeeds"),
        "{cached_wire} vs {fallback_wire}"
    );

    let cached_view_outcome = content_type_projection(cached_view.type_(), cached_view.subtype(), cached_view.parameters());
    let cached_owned_outcome = content_type_projection(cached_owned.type_(), cached_owned.subtype(), cached_owned.parameters());
    let fallback_view_outcome = content_type_projection(fallback_view.type_(), fallback_view.subtype(), fallback_view.parameters());
    let fallback_owned_outcome = content_type_projection(fallback_owned.type_(), fallback_owned.subtype(), fallback_owned.parameters());

    assert_eq!(cached_owned_outcome, cached_view_outcome, "{cached_wire}");
    assert_eq!(fallback_owned_outcome, fallback_view_outcome, "{fallback_wire}");

    assert!(
        cached_view
            .type_()
            .expect("cached Content-Type type is valid")
            .eq_ignore_ascii_case(fallback_view.type_().expect("fallback Content-Type type is valid")),
        "{cached_wire} vs {fallback_wire}"
    );
    assert!(
        cached_view
            .subtype()
            .expect("cached Content-Type subtype is valid")
            .eq_ignore_ascii_case(fallback_view.subtype().expect("fallback Content-Type subtype is valid")),
        "{cached_wire} vs {fallback_wire}"
    );
    let cached_parameters: Vec<_> = cached_view
        .parameters()
        .map(|parameter| {
            let parameter = parameter.expect("cached Content-Type parameter is valid");
            (parameter.name().to_owned(), parameter.value().to_vec())
        })
        .collect();
    let fallback_parameters: Vec<_> = fallback_view
        .parameters()
        .map(|parameter| {
            let parameter = parameter.expect("fallback Content-Type parameter is valid");
            (parameter.name().to_owned(), parameter.value().to_vec())
        })
        .collect();
    assert_eq!(cached_parameters, fallback_parameters, "{cached_wire} vs {fallback_wire}");
}

#[test]
#[cfg_attr(miri, ignore = "Bolero corpus replay requires filesystem access unavailable under Miri isolation")]
fn content_type_cached_and_uncached_agree() {
    for (cached_wire, fallback_wire) in [
        ("application/json", "Application/json"),
        ("application/octet-stream", "Application/octet-stream"),
        ("text/html", "Text/html"),
        ("text/plain", "Text/plain"),
        ("text/css", "Text/css"),
        ("application/javascript", "Application/javascript"),
        ("application/json; charset=utf-8", "Application/json; charset=utf-8"),
        ("text/html; charset=utf-8", "Text/html; charset=utf-8"),
    ] {
        assert_content_type_cached_and_fallback_pair(cached_wire, fallback_wire);
    }

    bounded!().for_each(|input: &[u8]| {
        let value = shaped_field_value(input);
        let map = map_with_values::<ContentType>(slice::from_ref(&value));
        let view = content_type_view_outcome(&map);
        let owned = content_type_owned_outcome(&map);

        if let ContentTypeOutcome::Parsed {
            type_,
            subtype,
            parameters,
        } = &view
        {
            if let Ok(wire) = str::from_utf8(value.as_bytes())
                && let Ok(reference) = wire.parse::<headers::Mime>()
            {
                let reference_subtype = reference.suffix().map_or_else(
                    || reference.subtype().as_str().to_owned(),
                    |suffix| format!("{}+{}", reference.subtype(), suffix),
                );
                assert!(type_.eq_ignore_ascii_case(reference.type_().as_str()));
                assert!(subtype.eq_ignore_ascii_case(&reference_subtype));
            }

            if let Some(first) = value.as_bytes().first().copied()
                && first.is_ascii_alphabetic()
            {
                let mut flipped = value.as_bytes().to_vec();
                flipped[0] = if first.is_ascii_lowercase() {
                    first.to_ascii_uppercase()
                } else {
                    first.to_ascii_lowercase()
                };
                let flipped_value = FieldValue::from_bytes(&flipped).unwrap();
                let flipped_map = map_with_values::<ContentType>(slice::from_ref(&flipped_value));
                let flipped_view = content_type_view_outcome(&flipped_map);
                let flipped_owned = content_type_owned_outcome(&flipped_map);
                assert_eq!(flipped_owned, flipped_view);
                if let ContentTypeOutcome::Parsed {
                    type_: flipped_type,
                    subtype: flipped_subtype,
                    parameters: flipped_parameters,
                } = flipped_view
                {
                    assert!(type_.eq_ignore_ascii_case(&flipped_type));
                    assert!(subtype.eq_ignore_ascii_case(&flipped_subtype));
                    assert_eq!(parameters, &flipped_parameters);
                } else {
                    panic!("case-flipped media type must still parse");
                }
            }
        }
        assert_ne!(view, ContentTypeOutcome::Absent);
        assert_eq!(owned, view);
    });
}

#[test]
#[cfg_attr(miri, ignore = "Bolero corpus replay requires filesystem access unavailable under Miri isolation")]
fn scalar_and_simd_agree() {
    bounded!().with_type::<(Vec<u8>, Vec<u8>)>().for_each(|(left, right)| {
        let left = &left[..left.len().min(MAX_VALUE_LENGTH)];
        let right = &right[..right.len().min(MAX_VALUE_LENGTH)];
        let token = !left.is_empty()
            && left
                .iter()
                .copied()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte));
        let token68_data_end = left.iter().position(|byte| *byte == b'=').unwrap_or(left.len());
        let token68 = token68_data_end != 0
            && left[..token68_data_end]
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-._~+/".contains(byte))
            && left[token68_data_end..].iter().all(|byte| *byte == b'=');
        let field_value = left.iter().copied().all(|byte| byte == b'\t' || byte >= b' ' && byte != 0x7f);
        let equal = left.len() == right.len() && left.iter().zip(right).all(|(left, right)| left.eq_ignore_ascii_case(right));
        let interesting = left.iter().position(|byte| b",;\"\\ \t".contains(byte));

        assert_eq!(http_headers_simd::is_token(left), token);
        assert_eq!(http_headers_simd::is_token68(left), token68);
        assert_eq!(http_headers_simd::is_field_value(left), field_value);
        assert_eq!(http_headers_simd::eq_ignore_ascii_case(left, right), equal);
        assert_eq!(http_headers_simd::find_interesting(left), interesting);
    });
}

#[test]
#[cfg_attr(miri, ignore = "Bolero corpus replay requires filesystem access unavailable under Miri isolation")]
fn typed_round_trips() {
    bounded!().for_each(|input: &[u8]| {
        let number = input
            .iter()
            .copied()
            .take(8)
            .fold(0_u64, |value, byte| value.rotate_left(8) ^ u64::from(byte));

        let content_length = ContentLengthOwned::new(number);
        assert_eq!(content_length.get(), number);
        assert_constructed_round_trip::<ContentLength>(content_length);

        let opaque = opaque_from(input);
        let etag = if input.first().is_some_and(|byte| byte & 1 == 1) {
            ETagOwned::weak(&opaque).expect("generated opaque tags are valid")
        } else {
            ETagOwned::strong(&opaque).expect("generated opaque tags are valid")
        };
        assert_eq!(etag.opaque_tag(), Ok(opaque.as_bytes()));
        assert_constructed_round_trip::<ETag>(etag);

        let bearer_token = token68_from(input);
        let bearer = AuthorizationOwned::<Bearer>::bearer(&bearer_token).expect("generated token68 is valid");
        assert_eq!(bearer.token(), Ok(bearer_token.as_bytes()));
        assert_constructed_round_trip::<Authorization<Bearer>>(bearer);

        let mut username = bounded_bytes(input, 0);
        username.retain(|byte| *byte != b':');
        let password = bounded_bytes(input, 64);
        let basic = AuthorizationOwned::<Basic>::basic(&username, &password).expect("bounded generated credentials fit");
        let mut map = TestMap::new();
        Authorization::<Basic>::insert(&mut map, basic).expect("an empty header map has capacity");
        let authorization = Authorization::<Basic>::view(&map)
            .expect("constructed Basic authorization must decode")
            .expect("constructed Basic authorization must be present");
        let mut credentials = BasicCredentials::new();
        let credentials = authorization
            .extract(&mut credentials)
            .expect("constructed Basic credentials must extract");
        assert_eq!(credentials.username(), username);
        assert_eq!(credentials.password(), password);
        let basic = Authorization::<Basic>::owned(&map)
            .expect("constructed Basic authorization must decode")
            .expect("constructed Basic authorization must be present");
        assert_constructed_round_trip::<Authorization<Basic>>(basic);

        let type_ = token_from(input, 17);
        let subtype = token_from(input, 93);
        let parameter_text = quoted_text_from(input);
        let parameter_wire = format!("\"{parameter_text}\"");
        let content_type =
            ContentTypeOwned::try_from(format!("{type_}/{subtype}; x-note={parameter_wire}")).expect("generated media type is valid");
        assert_eq!(content_type.type_(), Ok(type_.as_str()));
        assert_eq!(content_type.subtype(), Ok(subtype.as_str()));
        assert_eq!(content_type.parameter("X-NOTE"), Ok(Some(parameter_wire.as_bytes())));
        assert_constructed_round_trip::<ContentType>(content_type);

        let cache_control = CacheControlOwned::builder()
            .no_cache()
            .max_age(Duration::from_secs(number))
            .extension_value("x-note", &parameter_wire)
            .build()
            .expect("the builder contains directives");
        assert!(cache_control.no_cache());
        assert_eq!(cache_control.max_age(), Some(Duration::from_secs(number)));
        assert!(
            cache_control
                .directives()
                .any(|directive| { directive.name() == "x-note" && directive.value() == Some(parameter_wire.as_bytes()) })
        );
        assert_constructed_round_trip::<CacheControl>(cache_control);

        let low_byte = number.to_le_bytes()[0];
        let location_wire = format!("/resource/{number:016x}?q={low_byte:02x}#section");
        let location = LocationOwned::try_from(location_wire.clone()).expect("generated URI is valid");
        assert_eq!(location.to_str(), Ok(location_wire.as_str()));
        assert_constructed_round_trip::<Location>(location);

        let first_cookie = format!("a={number:016x}; Path=/");
        let second_cookie = format!("b={low_byte:02x}; HttpOnly");
        let mut cookies = SetCookieOwned::new();
        cookies.push_str(&first_cookie).expect("generated cookie is nonempty");
        cookies.push_str(&second_cookie).expect("generated cookie is nonempty");
        assert_eq!(
            cookies.iter().map(FieldValue::as_bytes).collect::<Vec<_>>(),
            vec![first_cookie.as_bytes(), second_cookie.as_bytes()]
        );
        assert_constructed_round_trip::<SetCookie>(cookies);

        let user_agent_wire = format!("bolero-agent/{number:016x}");
        let user_agent = UserAgentOwned::try_from(user_agent_wire.clone()).expect("generated user agent is valid");
        assert_eq!(user_agent.as_bytes(), user_agent_wire.as_bytes());
        assert_constructed_round_trip::<UserAgent>(user_agent);
    });
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one corpus-style test keeps the deterministic protocol seed matrix together"
)]
fn protocol_regression_seeds() {
    let bearer_map = map_with_values::<Authorization<Bearer>>(&[FieldValue::from_static("Bearer mF_9.B5f-4.1JqM")]);
    let bearer = Authorization::<Bearer>::view(&bearer_map)
        .expect("RFC bearer example is valid")
        .expect("authorization is present");
    assert_eq!(bearer.token(), b"mF_9.B5f-4.1JqM");

    let basic_map = map_with_values::<Authorization<Basic>>(&[FieldValue::from_static("Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ==")]);
    let authorization = Authorization::<Basic>::view(&basic_map)
        .expect("RFC Basic example is valid")
        .expect("authorization is present");
    let mut credentials = BasicCredentials::new();
    let basic = authorization.extract(&mut credentials).expect("RFC Basic credentials extract");
    assert_eq!(basic.username(), b"Aladdin");
    assert_eq!(basic.password(), b"open sesame");

    let cache_map = map_with_values::<CacheControl>(&[FieldValue::from_static("no-cache, private, max-age=60, x-note=\"a,b\"")]);
    let cache = CacheControl::view(&cache_map)
        .expect("representative Cache-Control is valid")
        .expect("cache-control is present");
    assert!(cache.no_cache());
    assert_eq!(cache.max_age(), Some(Duration::from_mins(1)));
    assert!(
        cache
            .directives()
            .any(|directive| { directive.name() == "x-note" && directive.value() == Some(b"\"a,b\"".as_slice()) })
    );

    let length_map = map_with_values::<ContentLength>(&[FieldValue::from_static("42, 42")]);
    assert_eq!(ContentLength::view(&length_map), Ok(Some(ContentLengthOwned::new(42))));

    let content_type_map = map_with_values::<ContentType>(&[FieldValue::from_static("text/html; charset=utf-8; boundary=\"a,b\"")]);
    let content_type = ContentType::view(&content_type_map)
        .expect("representative Content-Type is valid")
        .expect("content-type is present");
    assert_eq!(content_type.type_(), Ok("text"));
    assert_eq!(content_type.subtype(), Ok("html"));
    assert_eq!(content_type.parameter("BOUNDARY"), Ok(Some(b"\"a,b\"".as_slice())));

    let strong_map = map_with_values::<ETag>(&[FieldValue::from_static("\"xyzzy\"")]);
    let strong = ETag::view(&strong_map)
        .expect("strong entity tag is valid")
        .expect("etag is present");
    assert!(!strong.is_weak());
    assert_eq!(strong.opaque_tag(), b"xyzzy");
    let weak_map = map_with_values::<ETag>(&[FieldValue::from_static("W/\"xyzzy\"")]);
    let weak = ETag::view(&weak_map).expect("weak entity tag is valid").expect("etag is present");
    assert!(weak.is_weak());
    assert!(strong.weak_eq(weak));

    let location_wire = "https://example.com/a%20b?q=x#frag";
    let location_map = map_with_values::<Location>(&[FieldValue::from_static(location_wire)]);
    let location = Location::view(&location_map)
        .expect("representative Location is valid")
        .expect("location is present");
    assert_eq!(location.to_str(), Ok(location_wire));

    let cookie_values = [
        FieldValue::from_static("session=abc; Path=/; Secure; HttpOnly"),
        FieldValue::from_static("theme=light; SameSite=Lax"),
    ];
    let cookie_map = map_with_values::<SetCookie>(&cookie_values);
    let cookies = SetCookie::view(&cookie_map)
        .expect("representative cookies are valid")
        .expect("set-cookie is present");
    assert_eq!(cookies.len(), 2);
    assert_eq!(
        cookies.iter().map(FieldValueRef::as_bytes).collect::<Vec<_>>(),
        cookie_values.iter().map(FieldValue::as_bytes).collect::<Vec<_>>()
    );

    let user_agent_wire = "ExampleBrowser/1.0 (compatible; TestBot/2.0)";
    let user_agent_map = map_with_values::<UserAgent>(&[FieldValue::from_static(user_agent_wire)]);
    let user_agent = UserAgent::view(&user_agent_map)
        .expect("representative User-Agent is valid")
        .expect("user-agent is present");
    assert_eq!(user_agent.to_str(), Ok(user_agent_wire));

    let values = [
        FieldValue::from_static("a, \"b,c\", d"),
        FieldValue::from_static("x=\"escaped\\\" comma, stays\"; y=z"),
    ];
    assert_eq!(
        reference_delimited_events(&values, b','),
        vec![
            Ok(b"a".to_vec()),
            Ok(b"\"b,c\"".to_vec()),
            Ok(b"d".to_vec()),
            Ok(b"x=\"escaped\\\" comma, stays\"; y=z".to_vec()),
        ]
    );
    assert_eq!(actual_delimited_events(&values, b','), reference_delimited_events(&values, b','));

    let malformed = [FieldValue::from_static("a, \"unterminated")];
    assert_eq!(
        actual_delimited_events(&malformed, b','),
        vec![Ok(b"a".to_vec()), Err((DecodeErrorKind::UnterminatedQuote, Some(0)))]
    );

    let item_limit_before_quote = [
        FieldValue::from_bytes(vec![b';'; MAX_CUSTOM_LIST_ITEMS - 1]).unwrap(),
        FieldValue::from_static(";\""),
    ];
    let mut expected_limit_events: Vec<DelimitedEvent> = iter::repeat_n(Ok(Vec::new()), MAX_CUSTOM_LIST_ITEMS).collect();
    expected_limit_events.push(Err((DecodeErrorKind::SourceLimitExceeded, None)));
    assert_eq!(reference_delimited_events(&item_limit_before_quote, b';'), expected_limit_events);
    assert_eq!(actual_delimited_events(&item_limit_before_quote, b';'), expected_limit_events);

    let all_empty = [FieldValue::from_static(",, ,\t,,")];
    assert_eq!(actual_delimited_events(&all_empty, b','), Vec::new());
    assert_eq!(
        owned_outcome::<CacheControl>(&map_with_values::<CacheControl>(&all_empty)),
        ParseOutcome::Parsed(Vec::new())
    );

    let obs_text = FieldValue::from_bytes([0x80]).expect("obs-text is a valid field value");
    let obs_user_agent_map = map_with_values::<UserAgent>(slice::from_ref(&obs_text));
    let obs_user_agent = UserAgent::view(&obs_user_agent_map)
        .expect("obs-text User-Agent bytes are a valid field value")
        .expect("user-agent is present");
    assert_eq!(
        obs_user_agent.to_str().map_err(|error| error.kind()),
        Err(DecodeErrorKind::InvalidUtf8)
    );
    assert_eq!(
        owned_outcome::<Location>(&map_with_values::<Location>(slice::from_ref(&obs_text))),
        ParseOutcome::Rejected(DecodeErrorKind::InvalidSyntax, None)
    );

    let obs_etag = FieldValue::from_bytes([b'"', 0x80, b'"']).expect("obs-text entity tag is valid");
    let obs_etag_map = map_with_values::<ETag>(&[obs_etag]);
    assert_eq!(
        ETag::view(&obs_etag_map)
            .expect("obs-text entity tag is valid")
            .expect("etag is present")
            .opaque_tag(),
        &[0x80]
    );

    let obs_content_type = FieldValue::from_bytes(b"text/plain; note=\"\x80\"").expect("obs-text quoted parameters are valid field values");
    let obs_content_type_map = map_with_values::<ContentType>(&[obs_content_type]);
    let content_type = ContentType::view(&obs_content_type_map)
        .expect("obs-text quoted parameter is valid")
        .expect("content-type is present");
    assert_eq!(content_type.parameter("note"), Ok(Some(b"\"\x80\"".as_slice())));

    let obs_cache_control = FieldValue::from_bytes(b"x-note=\"\x80\"").expect("obs-text quoted directive is a valid field value");
    assert_eq!(
        owned_outcome::<CacheControl>(&map_with_values::<CacheControl>(&[obs_cache_control])),
        ParseOutcome::Parsed(vec![b"x-note=\"\x80\"".to_vec()])
    );

    assert_duplicate_singleton_rejected::<Authorization<Bearer>>(FieldValue::from_static("Bearer abc"));
    assert_duplicate_singleton_rejected::<Authorization<Basic>>(FieldValue::from_static("Basic dXNlcjpwYXNz"));
    assert_duplicate_singleton_rejected::<ContentType>(FieldValue::from_static("text/plain"));
    assert_duplicate_singleton_rejected::<ETag>(FieldValue::from_static("\"tag\""));
    assert_duplicate_singleton_rejected::<Location>(FieldValue::from_static("/target"));
    assert_duplicate_singleton_rejected::<UserAgent>(FieldValue::from_static("agent/1"));

    let conflicting_lengths = [FieldValue::from_static("31"), FieldValue::from_static("32")];
    assert_eq!(
        owned_outcome::<ContentLength>(&map_with_values::<ContentLength>(&conflicting_lengths)),
        ParseOutcome::Rejected(DecodeErrorKind::InvalidSyntax, Some(1))
    );

    assert_absence_differs_from_empty::<Authorization<Bearer>>();
    assert_absence_differs_from_empty::<Authorization<Basic>>();
    assert_absence_differs_from_empty::<ContentLength>();
    assert_absence_differs_from_empty::<ContentType>();
    assert_absence_differs_from_empty::<ETag>();
    assert_absence_differs_from_empty::<SetCookie>();
    assert_absence_differs_from_empty::<UserAgent>();

    assert_eq!(
        owned_outcome::<CacheControl>(&map_with_values::<CacheControl>(&[FieldValue::from_static(""),])),
        ParseOutcome::Parsed(Vec::new())
    );
    assert_eq!(
        owned_outcome::<Location>(&map_with_values::<Location>(&[FieldValue::from_static("",)])),
        ParseOutcome::Parsed(vec![Vec::new()])
    );

    for length in [31, 32, 33, MAX_VALUE_LENGTH] {
        let value = FieldValue::from_bytes(vec![b'a'; length]).expect("ASCII field value is valid");
        assert_parser_consistency::<UserAgent>(slice::from_ref(&value));
        assert_parser_consistency::<SetCookie>(slice::from_ref(&value));
        assert_eq!(http_headers_simd::find_interesting(value.as_bytes()), None);
    }
}
