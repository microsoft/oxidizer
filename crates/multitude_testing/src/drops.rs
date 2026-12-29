// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Payload fixtures that expose destructor behavior to integration tests.

use core::cell::Cell;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Records a label in the current thread's drop log when dropped.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Droppy(
    /// The label to record when this value is dropped.
    pub &'static str,
);

std::thread_local! {
    static DROPPY_LOG: Cell<Option<Vec<&'static str>>> = const { Cell::new(None) };
}

impl Drop for Droppy {
    fn drop(&mut self) {
        DROPPY_LOG.with(|cell| {
            let mut log = cell.take().unwrap_or_default();
            log.push(self.0);
            cell.set(Some(log));
        });
    }
}

impl Droppy {
    /// Removes and returns labels dropped on the current thread.
    #[must_use]
    pub fn take_log() -> Vec<&'static str> {
        DROPPY_LOG.with(|cell| cell.take().unwrap_or_default())
    }
}

/// Counts each drop of this value and its clones.
#[derive(Clone, Debug, Default)]
pub struct DropCounter(
    /// The counter shared by all clones.
    pub Arc<AtomicUsize>,
);

impl DropCounter {
    /// Creates a drop counter whose initial count is zero.
    #[must_use]
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of values dropped so far.
    #[must_use]
    #[inline]
    pub fn count(&self) -> usize {
        // Relaxed ordering is sufficient because this counter is observational
        // test state and is not used to synchronize access to other data.
        self.0.load(Ordering::Relaxed)
    }
}

impl Drop for DropCounter {
    fn drop(&mut self) {
        // Relaxed ordering is sufficient because each drop only updates an
        // independent observational count.
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}
