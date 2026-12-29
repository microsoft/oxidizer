// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public API coverage for the range header family.

use http_headers::headers::{AcceptRanges, ContentRange, Range};
use http_headers::sink::{EncodedValues, FieldSink};
use http_headers::{Field, FieldValue};

http_headers_simd_testing::define_test_map!();

fn assert_field<T: Field>() {}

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
fn range_family_exposes_range_headers() {
    assert_field::<AcceptRanges>();
    assert_field::<ContentRange>();
    assert_field::<Range>();
}

#[test]
fn range_family_round_trips_at_runtime() {
    round_trip_field::<AcceptRanges>("bytes");
    round_trip_field::<ContentRange>("bytes 0-9/100");
    round_trip_field::<Range>("bytes=0-9");
}
