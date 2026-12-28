// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]
#![allow(clippy::panic, clippy::unwrap_used, missing_docs, reason = "Test code")]

//! Test utilities for the HTTP header crates.

mod test_map;
mod test_support;
#[cfg(test)]
mod test_support_tests;

pub use test_support::{case_partners, lane_bytes, lanes};
