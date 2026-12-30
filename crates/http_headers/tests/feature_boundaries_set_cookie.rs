// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime round-trip coverage for the independently selectable Set-Cookie family.

use http_headers::headers::SetCookie;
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
fn set_cookie_family_round_trips_at_runtime() {
    round_trip_field::<SetCookie>("sid=abc; Secure; HttpOnly");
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
fn sensitive_borrowed_set_cookie_overrides_source_classification() {
    let cookie_source = RawSource {
        name: &FieldName::SetCookie,
        value: FieldValueRef::new(b"session=secret"),
    };
    let cookies = SetCookie::view(&cookie_source)
        .expect("valid Set-Cookie")
        .expect("Set-Cookie is present");
    let cookie_value = cookies.iter().next().unwrap();
    assert!(cookie_value.is_sensitive());
    assert!(cookie_value.try_to_field_value().unwrap().is_sensitive());
}
