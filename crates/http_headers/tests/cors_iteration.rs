// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Borrowed iteration over owned CORS collections preserves their token lists.

use std::fmt::{self, Write as _};

use http_headers::headers::{
    AccessControlAllowCredentials, AccessControlAllowHeaders, AccessControlAllowHeadersOwned, AccessControlAllowMethods,
    AccessControlAllowMethodsOwned, AccessControlAllowOrigin, AccessControlExposeHeaders, AccessControlExposeHeadersOwned,
    AccessControlMaxAge, AccessControlRequestHeaders, AccessControlRequestHeadersOwned, AccessControlRequestMethod,
};
use http_headers::sink::{EncodedValues, FieldSink};
use http_headers::{Field, FieldValue};

http_headers_simd_testing::define_test_map!();

struct RejectWriter;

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
fn cors_family_round_trips_at_runtime() {
    round_trip_field::<AccessControlAllowCredentials>("true");
    round_trip_field::<AccessControlAllowHeaders>("x-a, x-b");
    round_trip_field::<AccessControlAllowMethods>("GET, POST");
    round_trip_field::<AccessControlAllowOrigin>("https://example.com");
    round_trip_field::<AccessControlExposeHeaders>("x-exposed");
    round_trip_field::<AccessControlMaxAge>("600");
    round_trip_field::<AccessControlRequestHeaders>("x-req");
    round_trip_field::<AccessControlRequestMethod>("POST");
}

impl fmt::Write for RejectWriter {
    fn write_str(&mut self, _text: &str) -> fmt::Result {
        Err(fmt::Error)
    }
}

#[test]
fn borrowed_owned_collection_iteration_keeps_order_case_duplicates_and_wildcards() {
    macro_rules! check {
        ($owned:ty, $method:ident, $first:literal, $last:literal, $expected:expr, $canaries:expr) => {{
            let value = <$owned>::from_field_values([
                FieldValue::from_static($first),
                FieldValue::from_static(""),
                FieldValue::from_static($last),
            ])
            .unwrap();
            let expected = $expected;
            assert_eq!(value.$method().map(|item| item.as_str()).collect::<Vec<_>>(), expected);
            assert_eq!((&value).into_iter().map(|item| item.as_str()).collect::<Vec<_>>(), expected);
            let mut seen = Vec::new();
            for item in &value {
                seen.push(item.as_str());
            }
            assert_eq!(seen, expected);
            assert_eq!(value.field_values().count(), 3);
            assert_eq!(value.len(), expected.len());
            let mut iter = (&value).into_iter();
            let live_debug = format!("{iter:?}");
            for canary in $canaries {
                assert!(!live_debug.contains(canary), "live iterator Debug disclosed {canary}: {live_debug}");
            }
            for expected in expected {
                assert_eq!(iter.next().unwrap().as_str(), expected);
            }
            assert!(iter.next().is_none());
            assert!(iter.next().is_none());
            assert_eq!(write!(&mut RejectWriter, "{:?}", value.$method()), Err(fmt::Error));
        }};
    }
    check!(
        AccessControlAllowHeadersOwned,
        header_names,
        " \t, X-Trace,, content-type ,",
        "x-trace,*,",
        ["X-Trace", "content-type", "x-trace", "*"],
        ["X-Trace", "content-type", "x-trace"]
    );
    check!(
        AccessControlExposeHeadersOwned,
        header_names,
        " \t, X-Trace,, content-type ,",
        "x-trace,*,",
        ["X-Trace", "content-type", "x-trace", "*"],
        ["X-Trace", "content-type", "x-trace"]
    );
    check!(
        AccessControlRequestHeadersOwned,
        header_names,
        " \t, X-Trace,, content-type ,",
        "x-trace,*,",
        ["X-Trace", "content-type", "x-trace", "*"],
        ["X-Trace", "content-type", "x-trace"]
    );
    check!(
        AccessControlAllowMethodsOwned,
        methods,
        " \t, GET,, get ,",
        "X-CUSTOM,*,GET",
        ["GET", "get", "X-CUSTOM", "*", "GET"],
        ["GET", "get", "X-CUSTOM"]
    );
}

#[test]
fn permitted_empty_collections_are_empty_borrowed_iterators() {
    macro_rules! check {
        ($owned:ty, $method:ident) => {{
            for value in [
                <$owned>::empty(),
                <$owned>::from_field_values([FieldValue::from_static(" ,,\t"), FieldValue::from_static("")]).unwrap(),
            ] {
                let mut iter = (&value).into_iter();
                assert!(iter.next().is_none());
                assert!(iter.next().is_none());
                assert_eq!(value.$method().count(), 0);
            }
        }};
    }
    check!(AccessControlAllowHeadersOwned, header_names);
    check!(AccessControlExposeHeadersOwned, header_names);
    check!(AccessControlAllowMethodsOwned, methods);
}
