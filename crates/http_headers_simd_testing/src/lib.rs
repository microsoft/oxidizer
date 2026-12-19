// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]
#![allow(clippy::panic, clippy::unwrap_used, missing_docs, reason = "Test code")]

//! Test utilities for `http_headers_simd`.

mod test_support;
#[cfg(test)]
mod test_support_tests;

pub use test_support::*;
