// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "integration-test crate has no user-facing API to document")]

use std::collections::HashSet;

use data_privacy_core::{DataClass, IntoDataClass};

#[test]
fn new_stores_taxonomy_and_name() {
    let dc = DataClass::new("contoso", "customer_id");
    assert_eq!(dc.taxonomy(), "contoso");
    assert_eq!(dc.name(), "customer_id");
}

#[test]
fn display_uses_slash_separator() {
    let dc = DataClass::new("contoso", "customer_id");
    assert_eq!(dc.to_string(), "contoso/customer_id");
}

#[test]
fn as_ref_returns_self() {
    let dc = DataClass::new("contoso", "customer_id");
    let dc_ref: &DataClass = dc.as_ref();
    assert_eq!(dc_ref, &dc);
}

#[test]
fn into_data_class_identity() {
    let dc = DataClass::new("contoso", "customer_id");
    let dc2 = dc.clone().into_data_class();
    assert_eq!(dc, dc2);
}

#[test]
fn data_class_equality_and_ordering() {
    let a = DataClass::new("a", "x");
    let b = DataClass::new("b", "x");
    assert!(a < b);
    assert_eq!(a, a.clone());
}

#[test]
fn data_class_debug() {
    let dc = DataClass::new("t", "n");
    let dbg = format!("{dc:?}");
    assert!(dbg.contains("DataClass"));
}

#[test]
fn data_class_hash() {
    let mut set = HashSet::new();
    set.insert(DataClass::new("t", "n"));
    assert!(set.contains(&DataClass::new("t", "n")));
}
