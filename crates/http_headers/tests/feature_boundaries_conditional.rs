// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime round-trip coverage for the independently selectable conditional family.

use http_headers::headers::{ETag, IfMatch, IfModifiedSince, IfNoneMatch, IfRange, IfUnmodifiedSince, LastModified};
use http_headers::sink::{EncodedValues, FieldSink};
use http_headers::{Field, FieldValue};

http_headers_simd_testing::define_test_map!();

fn round_trip_field<H: Field>(wire: &str)
where
    H::Owned: Clone + PartialEq + std::fmt::Debug,
{
    let mut source = TestMap::default();
    source
        .set_values(
            H::name(),
            EncodedValues::single(FieldValue::from_str(wire).expect("valid test wire")),
        )
        .expect("map accepts value");
    assert!(H::view(&source).expect("view decodes").is_some(), "{}", H::name());
    let owned = H::owned(&source).expect("owned decodes").expect("value is present");
    let mut sink = TestMap::default();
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

#[test]
fn conditional_family_round_trips_at_runtime() {
    round_trip_field::<ETag>("\"v1\"");
    round_trip_field::<IfMatch>("\"v1\"");
    round_trip_field::<IfNoneMatch>("W/\"v1\"");
    round_trip_field::<IfModifiedSince>("Sun, 06 Nov 1994 08:49:37 GMT");
    round_trip_field::<IfUnmodifiedSince>("Sun, 06 Nov 1994 08:49:37 GMT");
    round_trip_field::<IfRange>("\"v1\"");
    round_trip_field::<LastModified>("Sun, 06 Nov 1994 08:49:37 GMT");
}
