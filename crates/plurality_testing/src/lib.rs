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
        // Retain the original fixture ordering; callers observe the count after the relevant joins or drops.
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
