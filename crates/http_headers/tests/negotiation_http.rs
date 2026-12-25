// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Negotiation behavior remains identical through the HTTP adapter.

#![expect(clippy::unwrap_used, reason = "test failures provide sufficient context")]

use std::iter;

use http_headers::headers::{
    Accept, AcceptEncoding, AcceptLanguage, Allow, AllowOwned, FieldNameView, MethodView, QualityView, Vary, VaryOwned,
};
use http_headers::source::{FieldLines, FieldSource, MAX_CUSTOM_FIELD_BYTES, MAX_CUSTOM_FIELD_LINES, MAX_CUSTOM_LIST_ITEMS};
use http_headers::{DecodeError, DecodeErrorKind, DecodeMode, Field, FieldName, FieldValueRef};

struct BorrowedSource<'a>(&'a [FieldValueRef<'a>]);

impl FieldSource for BorrowedSource<'_> {
    fn lines(&self, name: &'static FieldName) -> Option<FieldLines<'_>> {
        FieldLines::from_borrowed(name, self.0)
    }
}

fn assert_error<H: Field>(lines: &[FieldValueRef<'_>], expected: DecodeErrorKind) {
    let source = BorrowedSource(lines);
    for mode in [DecodeMode::Strict, DecodeMode::Relaxed] {
        assert_eq!(H::view_with(&source, mode).err().unwrap(), DecodeError::new(H::name(), expected));
        assert_eq!(H::owned_with(&source, mode).err().unwrap(), DecodeError::new(H::name(), expected));
    }
}

fn quality(value: &[u8]) -> QualityView<'_> {
    QualityView::parse(value, DecodeMode::Relaxed).unwrap()
}

#[test]
fn http_sources_have_the_same_semantics_and_preserve_wire_forwarding() {
    use http::{HeaderMap, HeaderValue, header};

    let mut map = HeaderMap::new();
    let mut first = HeaderValue::from_static("GZIP;q=0.500, *;q=0");
    first.set_sensitive(true);
    map.append(header::ACCEPT_ENCODING, first);
    map.append(header::ACCEPT_ENCODING, HeaderValue::from_static("identity;q=1"));
    let view = AcceptEncoding::view(&map).unwrap().unwrap();
    let owned = AcceptEncoding::owned(&map).unwrap().unwrap();
    assert_eq!(view.entries().collect::<Vec<_>>(), owned.entries().collect::<Vec<_>>());
    assert_eq!(view.entries().next().unwrap().quality(), quality(b".5"));
    let mut forwarded = HeaderMap::new();
    AcceptEncoding::insert(&mut forwarded, owned).unwrap();
    assert_eq!(map, forwarded);
    assert!(forwarded[header::ACCEPT_ENCODING].is_sensitive());
    map.insert(header::ACCEPT, HeaderValue::from_static("text/plain;p=\"a,b\";q=0.125;flag"));
    let accept = Accept::view(&map).unwrap().unwrap();
    let entry = accept.entries().next().unwrap();
    assert_eq!(entry.parameters().next().unwrap().value().unwrap().to_decoded_bytes(), b"a,b");
    assert_eq!(entry.extensions().next().unwrap().value(), None);
    map.insert(header::ACCEPT_LANGUAGE, HeaderValue::from_static("fr-CH;q=0.75, *;q=0"));
    let language = AcceptLanguage::view(&map).unwrap().unwrap();
    assert_eq!(language.entries().next().unwrap().range().primary().unwrap().as_str(), "fr");
    assert_eq!(
        language.entries().next().unwrap().quality().to_quality().unwrap().thousandths(),
        750
    );
    let mut invalid = HeaderMap::new();
    invalid.append(header::ACCEPT, HeaderValue::from_static("text/plain"));
    invalid.append(header::ACCEPT, HeaderValue::from_static("text/html;p=\"unterminated"));
    let view_error = Accept::view(&invalid).unwrap_err();
    let owned_error = Accept::owned(&invalid).unwrap_err();
    assert_eq!(view_error.kind(), DecodeErrorKind::UnterminatedQuote);
    assert_eq!(owned_error.kind(), DecodeErrorKind::UnterminatedQuote);
    assert_eq!(view_error.value_index(), None);
    assert_eq!(owned_error.value_index(), Some(1));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "the retained HTTP adapter's real 64-KiB and 1,024-item exemptions are runtime-limit stress covered natively and by cargo careful"
)]
fn http_views_still_exempt_the_retained_adapter_from_all_custom_budgets() {
    macro_rules! unlimited {
        ($header:ty, $http_name:expr, $member:expr) => {{
            let line_count = MAX_CUSTOM_FIELD_LINES + 1;
            let per_line = if cfg!(miri) {
                (MAX_CUSTOM_FIELD_BYTES / line_count + 2).div_ceil($member.len() + 1)
            } else {
                128
            };
            let wire = iter::repeat_n($member, per_line).collect::<Vec<_>>().join(",");
            assert!(wire.len() * line_count > MAX_CUSTOM_FIELD_BYTES);
            assert!(per_line * line_count > MAX_CUSTOM_LIST_ITEMS);
            let mut map = http::HeaderMap::new();
            for _ in 0..line_count {
                map.append($http_name, http::HeaderValue::from_str(&wire).unwrap());
            }
            let view = <$header>::view(&map).unwrap().unwrap();
            for _ in 0..2 {
                assert_eq!(view.entries().count(), per_line * line_count);
                assert_eq!(view.items().count(), per_line * line_count);
            }
            let custom = vec![FieldValueRef::new(wire.as_bytes()); line_count];
            assert_error::<$header>(&custom, DecodeErrorKind::SourceLimitExceeded);
        }};
    }
    unlimited!(Accept, http::header::ACCEPT, "text/plain;q=1");
    unlimited!(AcceptEncoding, http::header::ACCEPT_ENCODING, "gzip;q=1");
    unlimited!(AcceptLanguage, http::header::ACCEPT_LANGUAGE, "en;q=1");
}

#[test]
fn http_conversions_and_round_trips_preserve_typed_members() {
    use http::HeaderMap;

    assert_eq!(MethodView::GET.try_to_method().unwrap(), http::Method::GET);
    assert_eq!(MethodView::new("CUSTOM").unwrap().try_to_method().unwrap().as_str(), "CUSTOM");
    assert_eq!(
        FieldNameView::new("X-Custom").unwrap().try_to_http_header_name().unwrap().as_str(),
        "x-custom"
    );
    let mut map = HeaderMap::new();
    Allow::insert(&mut map, AllowOwned::from_methods([MethodView::GET, MethodView::HEAD])).unwrap();
    assert_eq!(
        Allow::view(&map).unwrap().unwrap().methods().collect::<Vec<_>>(),
        [MethodView::GET, MethodView::HEAD]
    );
    Vary::insert(
        &mut map,
        VaryOwned::from_field_names([FieldNameView::new("Accept-Encoding").unwrap()]),
    )
    .unwrap();
    assert_eq!(
        Vary::view(&map).unwrap().unwrap().entries().next().unwrap().as_str(),
        "Accept-Encoding"
    );
}
