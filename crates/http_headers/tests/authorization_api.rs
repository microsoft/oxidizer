// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public Authorization behavior that does not require the HTTP adapter.

use http_headers::headers::{Authorization, AuthorizationOwned, Basic, Bearer};
use http_headers::sink::{EncodedValues, FieldSink};
use http_headers::source::{FieldLines, FieldSource};
use http_headers::{Field, FieldName, FieldValue, FieldValueRef};

http_headers_simd_testing::define_test_map!();

#[expect(clippy::unwrap_used, reason = "test failures provide sufficient context")]
fn round_trip_field<H: Field>(wire: &str)
where
    H::Owned: Clone + PartialEq + std::fmt::Debug,
{
    let mut source = TestMap::default();
    source
        .set_values(H::name(), EncodedValues::single(FieldValue::from_str(wire).unwrap()))
        .unwrap();
    assert!(H::view(&source).unwrap().is_some());
    let owned = H::owned(&source).unwrap().unwrap();
    let mut sink = TestMap::default();
    H::insert(&mut sink, owned.clone()).unwrap();
    assert!(H::view(&sink).unwrap().is_some());
    assert_eq!(H::owned(&sink).unwrap().unwrap(), owned);
    assert_eq!(
        sink.0.get(H::name()).unwrap().iter().map(FieldValue::as_bytes).collect::<Vec<_>>(),
        [wire.as_bytes()]
    );
    H::remove(&mut sink);
    assert!(H::view(&sink).unwrap().is_none());
}

#[test]
fn basic_constructor_matches_rfc_encoding() {
    let authorization = AuthorizationOwned::<Basic>::basic(b"Aladdin", b"open sesame").expect("valid basic credentials");
    assert_eq!(authorization.as_field_value().as_bytes(), b"Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ==");
}

#[test]
fn authorization_family_round_trips_at_runtime() {
    round_trip_field::<Authorization<Basic>>("Basic dXNlcjpwYXNz");
    round_trip_field::<Authorization<Bearer>>("Bearer tok_123");
}

struct RawSource<'a> {
    name: &'static FieldName,
    value: FieldValueRef<'a>,
}

impl FieldSource for RawSource<'_> {
    fn lines(&self, name: &'static FieldName) -> Option<FieldLines<'_>> {
        (name == self.name)
            .then(|| FieldLines::from_borrowed(name, std::slice::from_ref(&self.value)))
            .flatten()
    }
}

#[test]
fn sensitive_borrowed_authorization_overrides_source_classification() {
    let authorization_source = RawSource {
        name: &FieldName::Authorization,
        value: FieldValueRef::new(b"Basic dXNlcjpwYXNz"),
    };
    let authorization = Authorization::<Basic>::view(&authorization_source)
        .expect("valid authorization")
        .expect("authorization is present");
    let authorization_value = authorization.as_field_value();
    assert!(authorization_value.is_sensitive());
    assert!(authorization_value.try_to_field_value().unwrap().is_sensitive());
}
