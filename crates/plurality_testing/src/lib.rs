// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Test fixtures for plurality integration tests.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]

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
        // Tests observe this counter from multiple threads after dropping the
        // tracked values. Sequential consistency preserves the fixture's
        // total ordering without requiring the observers to use additional
        // synchronization.
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
