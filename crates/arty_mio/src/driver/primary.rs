// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Implements primary-role polling on the Arty worker thread.
//!
//! [`PrimaryDriver`] performs a bounded, single-pass dispatch for
//! [`DriverRole::Primary`](https://docs.rs/arty_io_core/latest/arty_io_core/enum.DriverRole.html#variant.Primary). This module also
//! provides [`collect_batch`], [`poll_timeout`], and [`poll_with`]; the
//! secondary helper reuses the native poll-error policy. The
//! [`EVENT_DISPATCH_BUDGET`] bounds native collection and dispatch.
//!
//! Ref: `docs/implementation.md`, "Primary driver cycle".

use std::io;
use std::time::Duration;

use mio::event::Event;
use mio::{Events, Poll};
use performables::arc::Arc;

use crate::driver::EVENT_DISPATCH_BUDGET;
use crate::error::{NativePollFailed, WorkerFailure};
use crate::registration::RegistrationEntry;
use crate::worker::{DRIVER_WAKE_TOKEN, WorkerState};

/// Polls Mio and dispatches bounded readiness batches on a primary worker.
///
/// This driver owns its [`Poll`](https://docs.rs/mio/latest/mio/struct.Poll.html) exclusively and reuses scratch storage to
/// avoid a per-cycle allocation and a separate pending queue.
///
/// Ref: `docs/implementation.md`, "Primary driver cycle".
pub(super) struct PrimaryDriver {
    /// Owns the native Mio poller used exclusively by this worker.
    poll: Poll,
    /// Reuses a native buffer sized to [`EVENT_DISPATCH_BUDGET`], so one poll
    /// fits in one dispatch pass and sparse Windows wakes avoid unnecessary
    /// clearing of unused `Events` slots.
    events: Events,
    /// Reuses the filtered, bounded batch passed to
    /// [`WorkerState::dispatch_batch`]; it excludes [`DRIVER_WAKE_TOKEN`].
    pub(super) batch: Vec<Event>,
    /// Reuses token-to-[`RegistrationEntry`] resolution storage for
    /// [`WorkerState::dispatch_batch`].
    resolved: Vec<Option<Arc<RegistrationEntry>>>,
}

impl PrimaryDriver {
    /// Creates a primary driver with reusable buffers bounded for one dispatch.
    ///
    /// Ref: [`EVENT_DISPATCH_BUDGET`].
    pub(super) fn new(poll: Poll) -> Self {
        Self {
            poll,
            events: Events::with_capacity(EVENT_DISPATCH_BUDGET),
            batch: Vec::with_capacity(EVENT_DISPATCH_BUDGET),
            resolved: Vec::with_capacity(EVENT_DISPATCH_BUDGET),
        }
    }

    /// Runs one primary cycle with the native poll operation and batch collector.
    ///
    /// This entry point delegates the cycle state machine to
    /// [`Self::execute_cycle_with`], using [`Poll::poll`](https://docs.rs/mio/latest/mio/struct.Poll.html#method.poll) and [`collect_batch`].
    pub(super) fn execute_cycle(&mut self, worker: &Arc<WorkerState>, max_wait: Duration) -> Result<(), WorkerFailure> {
        self.execute_cycle_with(worker, max_wait, |poll, events, batch, timeout| {
            // #[gamma::skip(call_result.default, reason = "Filling the entire native OS poll buffer in one syscall is not deterministically reproducible in a unit test; collect_batch full-buffer detection and execute_cycle_with owner waking are tested directly.")]
            poll.poll(events, timeout).map(|()| collect_batch(events, batch))
        })
    }

    /// Runs the primary cycle with an injected poll operation.
    ///
    /// A retained worker failure surfaces before polling. The cycle maps
    /// `max_wait` through [`poll_timeout`], applies [`poll_with`] to ignore an
    /// interrupted poll, dispatches the resulting batch through
    /// [`WorkerState::dispatch_batch`], and calls
    /// [`WorkerState::wake_owner`] when the native event buffer filled.
    ///
    /// The injected operation makes this state machine deterministic in unit
    /// tests.
    ///
    /// Ref: `docs/implementation.md`, "Primary driver cycle".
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

    /// Exposes the injected primary cycle to unit tests.
    ///
    /// This forwards deterministic poll results and full-buffer signals to
    /// [`Self::execute_cycle_with`].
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

/// Rebuilds a dispatch batch and reports whether native event capacity filled.
///
/// The function filters [`DRIVER_WAKE_TOKEN`] so internal driver interrupts do
/// not enter registration dispatch. It measures capacity with the unfiltered
/// [`Events`](https://docs.rs/mio/latest/mio/event/struct.Events.html) iteration count, which preserves kernel queue-pressure detection
/// even when some returned events are driver wakeups.
///
/// Ref: `docs/implementation.md`, "Primary driver cycle".
pub(super) fn collect_batch(events: &Events, batch: &mut Vec<Event>) -> bool {
    batch.clear();
    batch.extend(events.iter().filter(|event| event.token() != DRIVER_WAKE_TOKEN).cloned());
    events.iter().count() == events.capacity()
}

/// Converts Arty's wait budget to the timeout accepted by [`Poll::poll`](https://docs.rs/mio/latest/mio/struct.Poll.html#method.poll).
///
/// [`Duration::MAX`] requests an indefinite Mio wait; every finite duration is
/// forwarded unchanged.
///
/// Ref: `docs/implementation.md`, "Primary driver cycle".
pub(super) fn poll_timeout(max_wait: Duration) -> Option<Duration> {
    if max_wait == Duration::MAX { None } else { Some(max_wait) }
}

/// Applies the native poll error policy shared with `SecondaryDriver`.
///
/// A successful result runs `on_success`. An
/// [`io::ErrorKind::Interrupted`] ends the cycle without work. Other I/O errors
/// are wrapped in [`NativePollFailed`] and converted into [`WorkerFailure`].
///
/// Ref: `docs/implementation.md`, "Primary driver cycle".
pub(super) fn poll_with<T>(result: io::Result<T>, on_success: impl FnOnce(T) -> Result<(), WorkerFailure>) -> Result<(), WorkerFailure> {
    match result {
        Ok(value) => on_success(value),
        Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(()),
        Err(error) => Err(NativePollFailed::from(error).into()),
    }
}
