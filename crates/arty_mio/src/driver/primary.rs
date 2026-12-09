// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::VecDeque;
use std::io;
use std::time::Duration;

use mio::event::Event;
use mio::{Events, Poll};
use performables::arc::Arc;

use super::{COMPLETION_BUDGET, EVENT_CAPACITY};
use crate::error::WorkerFailure;
use crate::registration::RegistrationEntry;
use crate::worker::{DRIVER_WAKE_TOKEN, WorkerState};

/// Runs Mio polling and bounded event dispatch directly on a primary worker.
pub(super) struct PrimaryDriver {
    /// Native Mio poller owned for this worker.
    poll: Poll,
    /// Reused buffer that Mio fills during each poll.
    events: Events,
    /// Events that remain after the cycle completion budget is exhausted.
    pub(super) pending: VecDeque<Event>,
    /// Reused slice for one bounded dispatch pass.
    batch: Vec<Event>,
    /// Reused token-to-registration resolution output for a dispatch pass.
    resolved: Vec<Option<Arc<RegistrationEntry>>>,
}

impl PrimaryDriver {
    pub(super) fn new(poll: Poll) -> Self {
        Self {
            poll,
            events: Events::with_capacity(EVENT_CAPACITY),
            pending: VecDeque::new(),
            batch: Vec::with_capacity(COMPLETION_BUDGET),
            resolved: Vec::with_capacity(COMPLETION_BUDGET),
        }
    }

    pub(super) fn execute_cycle(&mut self, worker: &Arc<WorkerState>, max_wait: Duration) -> Result<(), WorkerFailure> {
        if let Some(error) = worker.take_failure() {
            return Err(error);
        }

        let processed_pending = self.dispatch_pending(worker, COMPLETION_BUDGET);
        if !self.pending.is_empty() {
            worker.wake_owner();
            return Ok(());
        }

        let timeout = poll_timeout(processed_pending, max_wait);
        let result = self.poll.poll(&mut self.events, timeout);
        poll_with(result, || {
            self.pending
                .extend(self.events.iter().filter(|event| event.token() != DRIVER_WAKE_TOKEN).cloned());
            self.dispatch_pending(worker, COMPLETION_BUDGET);
            if !self.pending.is_empty() || self.events.iter().count() == self.events.capacity() {
                worker.wake_owner();
            }
            Ok(())
        })
    }

    fn dispatch_pending(&mut self, worker: &WorkerState, budget: usize) -> usize {
        let count = budget.min(self.pending.len());
        if count != 0 {
            self.batch.clear();
            self.batch.extend(self.pending.drain(..count));
            worker.dispatch_batch(&self.batch, &mut self.resolved);
        }
        count
    }
}

/// Selects a zero wait after pending dispatch so native readiness cannot stall that work.
pub(super) fn poll_timeout(processed_pending: usize, max_wait: Duration) -> Option<Duration> {
    if processed_pending != 0 {
        // #[gamma::skip(option.some_to_none, tag = "timeout", reason = "Using an unlimited poll after a partial batch can block a worker that must finish pending events.")]
        Some(Duration::ZERO)
    } else if max_wait == Duration::MAX {
        None
    } else {
        Some(max_wait)
    }
}

/// Runs successful event processing and ignores an interrupted native poll.
pub(super) fn poll_with(result: io::Result<()>, on_success: impl FnOnce() -> Result<(), WorkerFailure>) -> Result<(), WorkerFailure> {
    match result {
        Ok(()) => on_success(),
        Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(()),
        Err(error) => Err(error.into()),
    }
}
