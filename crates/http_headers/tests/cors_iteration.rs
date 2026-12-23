// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Borrowed iteration over owned CORS collections preserves their token lists.

#![cfg(feature = "headers-cors")]

use std::fmt::{self, Write as _};

use http_headers::FieldValue;
use http_headers::headers::{
    AccessControlAllowHeadersOwned, AccessControlAllowMethodsOwned, AccessControlExposeHeadersOwned, AccessControlRequestHeadersOwned,
};

struct RejectWriter;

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
