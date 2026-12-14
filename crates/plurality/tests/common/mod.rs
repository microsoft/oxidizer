// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Helpers shared across the public-API integration test files.

use std::sync::Arc as StdArc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Drops increment a shared counter, so tests can assert exact drop counts.
#[allow(
    dead_code,
    reason = "integration test binaries compile the shared fixture module independently, so not every binary uses the drop counter"
)]
pub(crate) struct DropCounter(pub(crate) StdArc<AtomicUsize>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
