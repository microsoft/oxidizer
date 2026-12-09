// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::ops::Range;
use std::sync::Arc;

use thread_aware::Thread;

/// An owned iterator over a snapshot of a runtime's worker identities.
///
/// Obtain one from [`RuntimeControl`](crate::runtime::RuntimeControl). The snapshot reflects the
/// workers at the time of that call and does not keep the runtime alive. Pass an item by reference
/// to [`Scheduler`](crate::task::Scheduler) via [`spawn_at`](crate::task::Scheduler::spawn_at).
#[derive(Debug)]
pub struct Workers {
    inner: Arc<[Thread]>,
    remaining: Range<usize>,
}

impl Workers {
    pub(crate) fn new(inner: Arc<[Thread]>) -> Self {
        let remaining = 0..inner.len();
        Self { inner, remaining }
    }
}

impl Iterator for Workers {
    type Item = Thread;

    fn next(&mut self) -> Option<Self::Item> {
        self.remaining.next().map(|index| self.inner[index].clone())
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.remaining.size_hint()
    }
}

impl ExactSizeIterator for Workers {}
