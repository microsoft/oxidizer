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
            pending: VecDeque::with_capacity(EVENT_CAPACITY),
            batch: Vec::with_capacity(COMPLETION_BUDGET),
            resolved: Vec::with_capacity(COMPLETION_BUDGET),
        }
    }

    pub(super) fn execute_cycle(&mut self, worker: &Arc<WorkerState>, max_wait: Duration) -> Result<(), WorkerFailure> {
        self.execute_cycle_with(worker, max_wait, |poll, events, pending, timeout| {
            poll.poll(events, timeout).map(|()| {
                pending.extend(events.iter().filter(|event| event.token() != DRIVER_WAKE_TOKEN).cloned());
                events.iter().count() == events.capacity()
            })
        })
    }

    fn execute_cycle_with(
        &mut self,
        worker: &Arc<WorkerState>,
        max_wait: Duration,
        poll: impl FnOnce(&mut Poll, &mut Events, &mut VecDeque<Event>, Option<Duration>) -> io::Result<bool>,
    ) -> Result<(), WorkerFailure> {
        if let Some(error) = worker.take_failure() {
            return Err(error);
        }

        let processed_pending = self.dispatch_pending(worker, COMPLETION_BUDGET);
        if !self.pending.is_empty() {
            worker.wake_owner();
            return Ok(());
        }

        // #[gamma::skip(call.replace_with_default, call_result.default, tag = "timeout", reason = "An unlimited native poll can stall after pending work that must resume on the next worker cycle.")]
        let timeout = poll_timeout(processed_pending, max_wait);
        let poll_result = poll(&mut self.poll, &mut self.events, &mut self.pending, timeout);
        let event_buffer_full = poll_result.as_ref().ok().copied();
        poll_with(poll_result.map(|_| ()), || {
            self.dispatch_pending(worker, COMPLETION_BUDGET);
            if !self.pending.is_empty() || event_buffer_full.expect("a successful native poll supplies the buffer-capacity result") {
                worker.wake_owner();
            }
            Ok(())
        })
    }

    #[cfg(test)]
    pub(super) fn execute_cycle_with_poll(
        &mut self,
        worker: &Arc<WorkerState>,
        max_wait: Duration,
        poll: impl FnOnce(&mut Poll, &mut Events, &mut VecDeque<Event>, Option<Duration>) -> io::Result<bool>,
    ) -> Result<(), WorkerFailure> {
        self.execute_cycle_with(worker, max_wait, poll)
    }

    fn dispatch_pending(&mut self, worker: &WorkerState, budget: usize) -> usize {
        let count = budget.min(self.pending.len());
        // #[gamma::skip(cond.always_true, reason = "Dispatching an empty batch is observable as the same no-op because WorkerState clears and returns for empty input.")]
        if count != 0 {
            self.batch.clear();
            self.batch.extend(self.pending.drain(..count));
            worker.dispatch_batch(&self.batch, &mut self.resolved);
        }
        // #[gamma::skip(expr.increment, reason = "Changing the internal processed count only chooses a zero timeout for native polling and does not alter any API result.")]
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
