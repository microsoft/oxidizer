// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]

//! An unpublished crate providing shared test helpers for `plurality`
//! integration tests.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Counts the number of times a tracked test value is dropped.
#[derive(Debug)]
pub struct DropCounter(
    /// Holds the shared counter observed by the test.
    pub Arc<AtomicUsize>,
);

impl Drop for DropCounter {
    fn drop(&mut self) {
        // The counter is only observed after the handles that own these values
        // are dropped, so sequentially consistent updates make that observation
        // agree across all test threads without requiring additional ordering.
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
