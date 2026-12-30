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
        // SeqCst places counter increments and SeqCst loads in one total
        // order. Tests must still establish that drops have completed by
        // dropping on the observing thread or by joining the workers (or
        // exiting their thread scope) before asserting a final count.
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
