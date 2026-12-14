// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::io;
use std::time::Duration;

use mio::event::Event;
use mio::{Events, Poll};
use performables::arc::Arc;

use crate::driver::EVENT_DISPATCH_BUDGET;
use crate::error::{NativePollFailed, WorkerFailure};
use crate::registration::RegistrationEntry;
use crate::worker::{DRIVER_WAKE_TOKEN, WorkerState};

/// Runs Mio polling and bounded event dispatch directly on a primary worker.
pub(super) struct PrimaryDriver {
    /// Native Mio poller owned for this worker.
    poll: Poll,
    /// Reused buffer that Mio fills during each poll.
    events: Events,
    /// Reused buffer for one bounded event dispatch.
    pub(super) batch: Vec<Event>,
    /// Reused token-to-registration resolution output for event dispatch.
    resolved: Vec<Option<Arc<RegistrationEntry>>>,
}

impl PrimaryDriver {
    pub(super) fn new(poll: Poll) -> Self {
        Self {
            poll,
            events: Events::with_capacity(EVENT_DISPATCH_BUDGET),
            batch: Vec::with_capacity(EVENT_DISPATCH_BUDGET),
            resolved: Vec::with_capacity(EVENT_DISPATCH_BUDGET),
        }
    }

    pub(super) fn execute_cycle(&mut self, worker: &Arc<WorkerState>, max_wait: Duration) -> Result<(), WorkerFailure> {
        self.execute_cycle_with(worker, max_wait, |poll, events, batch, timeout| {
            // #[gamma::skip(call_result.default, reason = "Filling the entire native OS poll buffer in one syscall is not deterministically reproducible in a unit test; collect_batch full-buffer detection and execute_cycle_with owner waking are tested directly.")]
            poll.poll(events, timeout).map(|()| collect_batch(events, batch))
        })
    }

    fn execute_cycle_with(
        &mut self,
        worker: &Arc<WorkerState>,
        max_wait: Duration,
        poll: impl FnOnce(&mut Poll, &mut Events, &mut Vec<Event>, Option<Duration>) -> io::Result<bool>,
    ) -> Result<(), WorkerFailure> {
        if let Some(error) = worker.take_failure() {
            return Err(error);
        }

        let poll_result = poll(&mut self.poll, &mut self.events, &mut self.batch, poll_timeout(max_wait));
        poll_with(poll_result, |event_buffer_full| {
            worker.dispatch_batch(&self.batch, &mut self.resolved);
            // #[gamma::skip(cond.always_true, reason = "An extra owner wake is permitted because driver wake requests may be spurious.")]
            if event_buffer_full {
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
        poll: impl FnOnce(&mut Poll, &mut Events, &mut Vec<Event>, Option<Duration>) -> io::Result<bool>,
    ) -> Result<(), WorkerFailure> {
        self.execute_cycle_with(worker, max_wait, poll)
    }
}

/// Clears a dispatch batch, refills it from native events, and reports capacity pressure.
pub(super) fn collect_batch(events: &Events, batch: &mut Vec<Event>) -> bool {
    batch.clear();
    batch.extend(events.iter().filter(|event| event.token() != DRIVER_WAKE_TOKEN).cloned());
    events.iter().count() == events.capacity()
}

/// Selects no timeout only for an unlimited Arty wait.
pub(super) fn poll_timeout(max_wait: Duration) -> Option<Duration> {
    if max_wait == Duration::MAX { None } else { Some(max_wait) }
}

/// Runs successful event processing and ignores an interrupted native poll.
pub(super) fn poll_with<T>(result: io::Result<T>, on_success: impl FnOnce(T) -> Result<(), WorkerFailure>) -> Result<(), WorkerFailure> {
    match result {
        Ok(value) => on_success(value),
        Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(()),
        Err(error) => Err(NativePollFailed::from(error).into()),
    }
}
