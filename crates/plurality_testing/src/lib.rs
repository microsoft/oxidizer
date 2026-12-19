// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Test fixtures for plurality integration tests.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]
#![expect(missing_debug_implementations, reason = "private test fixture")]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Counts drops through a shared atomic counter.
pub struct DropCounter(pub Arc<AtomicUsize>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        // SeqCst preserves the original test fixture's total ordering contract.
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
