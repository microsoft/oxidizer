// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Downstream sentinel verifying `coseva`'s `compact_str?/serde` feature
//! forwarding without pulling in `coseva`'s dev-dependencies (which enable
//! `compact_str/serde` directly).
//!
//! Run in isolation with `cargo test -p coseva_tests --test coseva_tests_compact_str_serde`.

extern crate renamed_coseva as coseva;

use compact_str::CompactString;
use coseva::config::{Headers, ParseOptions};
use coseva::format::Csv;
use coseva::stream::adapters::SliceReader;

#[test]
fn coseva_serde_feature_forwards_compact_str_serde_support() {
    let options = ParseOptions::new().headers(Headers::None);
    let mut reader = SliceReader::<Csv>::new(b"Boston,650706\n", options).expect("valid options");
    let mut line = reader.next_line().expect("parse succeeds").expect("one record");
    let (city, population): (CompactString, u64) = line.deserialized().expect("deserializes CompactString via serde");
    assert_eq!(city.as_str(), "Boston");
    assert_eq!(population, 650_706);
    assert!(!city.is_heap_allocated());
}
