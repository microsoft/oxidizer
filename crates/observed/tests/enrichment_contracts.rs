// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public enrichment contract tests.

use observed::enrichment::EnrichmentEntry;
use observed::{Key, SinkId};

#[test]
fn key_from_static_str() {
    let key = Key::from("http.method");
    assert_eq!(key.as_str(), "http.method");
}

#[test]
fn key_display_writes_label() {
    let key = Key::from("http.method");
    assert_eq!(key.to_string(), "http.method");
}

#[test]
fn target_reflects_targeting() {
    let untargeted = EnrichmentEntry::unclassified("k", 1_i64);
    assert!(untargeted.target().is_none());

    let targeted = EnrichmentEntry::unclassified("k", 1_i64).with_target(SinkId::new("s"));
    assert_eq!(targeted.target(), Some(SinkId::new("s")));
}

#[test]
fn log_exclusion_and_metric_dimension_are_opt_in() {
    let plain = EnrichmentEntry::unclassified("k", 1_i64);
    assert!(!plain.is_excluded_from_logs());
    assert!(plain.metric_key().is_none());

    let excluded = EnrichmentEntry::unclassified("k", 1_i64).exclude_from_logs();
    assert!(excluded.is_excluded_from_logs());

    let dimension = EnrichmentEntry::unclassified("k", 1_i64).with_metric_dimension("region");
    assert_eq!(dimension.metric_key().expect("dimension key is set").as_str(), "region");
}
