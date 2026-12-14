// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::VecDeque;
use std::io;
use std::ops::ControlFlow;
use std::panic::resume_unwind;
use std::sync::Arc as StdArc;
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};

use mio::event::Event;
use mio::{Events, Poll, Registry, Waker};
use performables::arc::Arc;
use performables::sync::condition::Condvar;
use performables::sync::mutex::{Mutex, MutexGuard};

use crate::driver::poll_wake::PollWake;
use crate::driver::primary::poll_with;
use crate::driver::{EVENT_CAPACITY, EVENT_DISPATCH_BUDGET};
#[cfg(test)]
use crate::error::NativePollFailed;
use crate::error::{
    PollCreationFailed, RegistryCloneFailed, SecondaryCreationError, SecondaryCreationStopped, SecondaryDriverClosed,
    SecondaryThreadSpawnFailed, SecondaryThreadStoppedDuringCreation, WakerCreationFailed, WorkerFailure,
};
use crate::registration::RegistrationEntry;
use crate::worker::{DRIVER_WAKE_TOKEN, WorkerState};

/// Runs Mio polling on a helper thread and dispatches readiness on the Arty worker.
pub(super) struct SecondaryDriver {
    /// State shared with the helper thread.
    pub(super) shared: Arc<SecondaryShared>,
    /// Helper thread that owns the blocking Mio poll loop.
    thread: Option<JoinHandle<()>>,
    /// Native waker retained until the helper exits, independently of the public waker slot.
    shutdown_waker: StdArc<Waker>,
    /// Reused events drained from shared state during one worker cycle.
    events: Vec<Event>,
    /// Reused token-to-registration resolution output for event dispatch.
    resolved: Vec<Option<Arc<RegistrationEntry>>>,
}

impl SecondaryDriver {
    pub(super) fn new() -> Result<(Self, StdArc<PollWake>, Registry), SecondaryCreationError> {
        let shared = Arc::new(SecondaryShared::default());
        // #[gamma::skip(literal.int_decrement, literal.int_increment, reason = "The channel needs a single startup result; a different bound changes backpressure without changing the API contract.")]
        let (started_tx, started_rx) = mpsc::sync_channel(1);
        // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "The diagnostic thread name is not part of the API contract.")]
        let thread_name = "arty-mio-secondary".to_owned();
        let spawn_result = thread::Builder::new().name(thread_name).spawn({
            let shared = Arc::clone(&shared);
            move || {
                let created = (|| -> Result<_, SecondaryCreationError> {
                    // #[gamma::skip(try.propagate_to_unwrap, reason = "Native Poll construction failure cannot be injected deterministically.")]
                    let poll = new_poll().map_err(PollCreationFailed::from)?;
                    // #[gamma::skip(try.propagate_to_unwrap, reason = "Native waker construction failure cannot be injected deterministically.")]
                    let (poll_waker, shutdown_waker) = PollWake::new_shared(poll.registry()).map_err(WakerCreationFailed::from)?;
                    let poll_waker = StdArc::new(poll_waker);
                    // #[gamma::skip(try.propagate_to_unwrap, reason = "Native registry cloning failure cannot be injected deterministically.")]
                    let registry = clone_registry(poll.registry()).map_err(RegistryCloneFailed::from)?;
                    Ok((poll, poll_waker, shutdown_waker, registry))
                })();
                run_secondary_thread(created, &shared, &started_tx);
            }
        });
        // #[gamma::skip(try.propagate_to_unwrap, reason = "Thread spawn failure is controlled by the operating system and cannot be injected deterministically.")]
        let thread = spawn_result.map_err(SecondaryThreadSpawnFailed::from)?;

        // #[gamma::skip(try.propagate_to_unwrap, reason = "Startup-error behavior is asserted through receive_started; this propagation only forwards its result.")]
        let ((poll_waker, shutdown_waker, registry), thread) = receive_started_and_join(&shared, &started_rx, thread)?;
        Ok((
            Self {
                shared,
                thread: Some(thread),
                shutdown_waker,
                events: Vec::with_capacity(EVENT_DISPATCH_BUDGET),
                resolved: Vec::with_capacity(EVENT_DISPATCH_BUDGET),
            },
            poll_waker,
            registry,
        ))
    }

    pub(super) fn attach(&self, worker: Arc<WorkerState>) {
        self.shared.set_worker(worker);
    }

    pub(super) fn execute_cycle(&mut self, worker: &WorkerState) -> Result<(), WorkerFailure> {
        let (_, has_events) = drain_secondary_events(&self.shared, &mut self.events);
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without this notification, a paused helper cannot resume after the worker drains the event dispatch batch.")]
        self.shared.ready.notify_one();
        if let Some(error) = worker.take_failure() {
            return Err(error);
        }
        worker.dispatch_batch(&self.events, &mut self.resolved);
        // #[gamma::skip(cond.always_true, reason = "An extra owner wake is permitted because readiness wake requests may be spurious.")]
        if has_events {
            worker.wake_owner();
        }
        Ok(())
    }

    /// Requests helper termination and interrupts a blocked native poll.
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Omitting shutdown signaling prevents the helper thread from terminating, so join blocks indefinitely.")]
    pub(super) fn request_shutdown(&self) {
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Omitting shutdown signaling prevents the helper thread from terminating, so join blocks indefinitely.")]
        self.shared.set_shutdown();
        // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "Omitting the native wake prevents the helper thread from leaving a blocked poll, so join blocks indefinitely.")]
        _ = self.shutdown_waker.wake();
    }

    pub(super) fn shutdown(mut self, poll_waker: &PollWake, worker: &WorkerState) -> Result<(), WorkerFailure> {
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Omitting the shutdown request prevents the helper thread from terminating, so join blocks indefinitely.")]
        self.request_shutdown();
        poll_waker.deactivate();
        if let Err(payload) = self
            .thread
            .take()
            .expect("the secondary helper is present until its consuming shutdown")
            .join()
        {
            resume_unwind(payload);
        }
        worker.take_failure().map_or(Ok(()), Err)
    }
}

/// Native resources transferred from the helper when startup completes.
pub(super) type Started = (StdArc<PollWake>, StdArc<Waker>, Registry);

/// Startup channel result shared by the helper and its worker driver.
pub(super) type StartedResult = Result<Started, SecondaryCreationError>;

/// Runs the secondary helper after its native resources have been created.
pub(super) fn run_secondary_thread(
    created: Result<(Poll, StdArc<PollWake>, StdArc<Waker>, Registry), SecondaryCreationError>,
    thread_shared: &Arc<SecondaryShared>,
    started_tx: &mpsc::SyncSender<StartedResult>,
) {
    let Some((mut poll, shutdown_waker)) = start_secondary(created, thread_shared, started_tx) else {
        return;
    };
    let mut events = Events::with_capacity(EVENT_CAPACITY);
    let result = (|| -> Result<(), WorkerFailure> {
        loop {
            // #[gamma::skip(try.propagate_to_unwrap, reason = "Worker absence is only possible during shutdown and is tested through helper lifecycle behavior, not as a direct fault.")]
            thread_shared.worker(|| {})?;
            // #[gamma::skip(cond.always_false, cond.negate, tag = "timeout", reason = "Missing the shutdown exit keeps the helper polling until another shutdown signal that cannot arrive, so join blocks indefinitely.")]
            if thread_shared.shutdown_requested() {
                // #[gamma::skip(loop.break_to_continue, loop.delete_break, tag = "timeout", reason = "Continuing instead of exiting prevents the helper thread from terminating, so join blocks indefinitely.")]
                break;
            }

            let result = poll.poll(&mut events, None);
            // #[gamma::skip(try.propagate_to_unwrap, reason = "Native polling failure is controlled by the operating system and cannot be injected deterministically in this helper thread.")]
            poll_with(result, |()| {
                let mut state = thread_shared.state();
                state
                    .events
                    .extend(events.iter().filter(|event| event.token() != DRIVER_WAKE_TOKEN).cloned());
                let has_events = !state.events.is_empty();
                // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "Dropping backpressure can let the helper repeatedly poll and grow the shared event queue.")]
                state.paused = has_events;
                drop(state);
                // #[gamma::skip(cond.always_true, reason = "An additional owner wake is permitted because task wake requests may be spurious.")]
                if has_events {
                    // #[gamma::skip(try.propagate_to_unwrap, reason = "Worker absence occurs only during shutdown and is covered through helper lifecycle behavior.")]
                    // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without the owner wake, a waiting owner cannot release the helper's backpressure cycle.")]
                    thread_shared.worker(|| {})?.wake_owner();
                    // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Polling without backpressure can spin while the owner is still dispatching the existing batch.")]
                    thread_shared.wait_until_resumed(|| {});
                }
                Ok(())
            })?;
        }
        Ok(())
    })();
    // #[gamma::skip(call.replace_with_default, call_result.default, stmt.delete_call, reason = "The operating system controls helper runtime poll failure, so this in-thread result transfer has no deterministic fault source.")]
    record_runtime_result(result, thread_shared);
    // Keep the native waker alive until the polling loop and its failure
    // observation have both completed.
    drop(shutdown_waker);
}

/// Starts the helper runtime after native endpoint creation succeeds.
pub(super) fn start_secondary(
    created: Result<(Poll, StdArc<PollWake>, StdArc<Waker>, Registry), SecondaryCreationError>,
    shared: &SecondaryShared,
    started: &mpsc::SyncSender<StartedResult>,
) -> Option<(Poll, StdArc<Waker>)> {
    let (poll, poll_waker, shutdown_waker, registry) = accept_creation(created, shared, started)?;
    match send_started(shared, started, poll_waker, StdArc::clone(&shutdown_waker), registry) {
        ControlFlow::Continue(()) => Some((poll, shutdown_waker)),
        ControlFlow::Break(()) => None,
    }
}

/// Accepts helper resource creation or reports the first failure to the receiver.
pub(super) fn accept_creation(
    created: Result<(Poll, StdArc<PollWake>, StdArc<Waker>, Registry), SecondaryCreationError>,
    shared: &SecondaryShared,
    started: &mpsc::SyncSender<StartedResult>,
) -> Option<(Poll, StdArc<PollWake>, StdArc<Waker>, Registry)> {
    match created {
        Ok(created) => Some(created),
        Err(error) => {
            // #[gamma::skip(stmt.delete_call, reason = "A buffered startup error is returned directly, and the shared copy is only needed when that channel cannot carry a result.")]
            shared.record_creation_failure(error.clone());
            _ = started.send(Err(error));
            None
        }
    }
}

/// Sends helper startup state and reports when the receiving constructor has gone away.
// #[gamma::skip(fn_value.continue_default, tag = "timeout", reason = "Returning the default continuation after a failed send leaves the helper without an owner that can release shutdown, so join blocks indefinitely.")]
pub(super) fn send_started(
    shared: &SecondaryShared,
    started: &mpsc::SyncSender<StartedResult>,
    poll_waker: StdArc<PollWake>,
    shutdown_waker: StdArc<Waker>,
    registry: Registry,
) -> ControlFlow<()> {
    let send_result = started.send(Ok((poll_waker, shutdown_waker, registry)));
    // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, result.is_err_to_is_ok, tag = "timeout", reason = "Ignoring a failed startup send leaves the helper waiting for an owner that no longer exists.")]
    if send_result.is_err() {
        // #[gamma::skip(stmt.delete_call, reason = "The closed receiver cannot observe this shared fallback, and it is indistinguishable from the helper-stopped fallback.")]
        shared.record_creation_failure(SecondaryCreationError::from(SecondaryCreationStopped::new()));
        ControlFlow::Break(())
    } else {
        ControlFlow::Continue(())
    }
}

/// Retains helper runtime failures at the worker or before worker attachment.
pub(super) fn record_runtime_result(result: Result<(), WorkerFailure>, shared: &SecondaryShared) {
    if let Err(error) = result {
        if let Some(worker) = shared.try_worker() {
            if worker.record_failure(error) {
                worker.wake_owner();
            }
        } else {
            // #[gamma::skip(stmt.delete_call, reason = "Before worker attachment, this fallback has the same error kind and message as receive_started's direct helper-stopped fallback.")]
            shared.record_creation_failure(SecondaryThreadStoppedDuringCreation::new().into());
        }
    }
}

/// Receives the helper startup result while retaining the first creation cause.
pub(super) fn receive_started(shared: &SecondaryShared, started_rx: &Receiver<StartedResult>) -> Result<Started, SecondaryCreationError> {
    match started_rx.recv() {
        Ok(Ok(started)) => Ok(started),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(shared
            .take_creation_failure()
            .unwrap_or_else(|| SecondaryThreadStoppedDuringCreation::new().into())),
    }
}

/// Receives startup output and joins a helper that ended before startup completed.
pub(super) fn receive_started_and_join(
    shared: &SecondaryShared,
    started_rx: &Receiver<StartedResult>,
    thread: JoinHandle<()>,
) -> Result<(Started, JoinHandle<()>), SecondaryCreationError> {
    match receive_started(shared, started_rx) {
        Ok(started) => Ok((started, thread)),
        Err(error) => {
            if let Err(payload) = thread.join() {
                resume_unwind(payload);
            }
            Err(error)
        }
    }
}

pub(super) fn drain_secondary_events(shared: &SecondaryShared, events: &mut Vec<Event>) -> (bool, bool) {
    events.clear();
    let mut state = shared.state();
    let count = EVENT_DISPATCH_BUDGET.min(state.events.len());
    events.extend(state.events.drain(..count));
    let has_events = !state.events.is_empty();
    let resume = !has_events;
    // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "Omitting backpressure state update in drain leaves the waiting helper blocked indefinitely.")]
    state.paused = has_events;
    (resume, has_events)
}

/// Creates the helper poll endpoint outside deterministic test control.
#[cfg_attr(coverage_nightly, coverage(off))]
fn new_poll() -> io::Result<Poll> {
    Poll::new()
}

/// Duplicates the helper poll registry outside deterministic test control.
#[cfg_attr(coverage_nightly, coverage(off))]
fn clone_registry(registry: &Registry) -> io::Result<Registry> {
    registry.try_clone()
}

#[derive(Default)]
/// Synchronizes the secondary helper thread with its owning Arty worker.
pub(super) struct SecondaryShared {
    /// Mutable helper state protected independently from endpoint state.
    inner: Mutex<SecondaryState>,
    /// Coordinates helper startup, event backpressure, and shutdown.
    ready: Condvar,
}

impl SecondaryShared {
    pub(super) fn state(&self) -> MutexGuard<'_, SecondaryState> {
        self.inner.lock()
    }

    fn set_worker(&self, worker: Arc<WorkerState>) {
        let displaced = {
            let mut state = self.state();
            let displaced = state.worker.replace(worker);
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without this notification, a helper waiting for attachment cannot begin observing readiness.")]
            self.ready.notify_all();
            displaced
        };
        assert!(
            displaced.is_none(),
            "secondary driver attachment happens exactly once during construction"
        );
        drop(displaced);
    }

    /// Retains the first helper failure that happens before startup completes.
    pub(super) fn record_creation_failure(&self, error: SecondaryCreationError) {
        let mut state = self.state();
        if state.creation_failure.is_none() {
            state.creation_failure = Some(error);
        }
    }

    fn take_creation_failure(&self) -> Option<SecondaryCreationError> {
        self.state().creation_failure.take()
    }

    pub(super) fn worker(&self, on_wait: impl Fn()) -> Result<Arc<WorkerState>, SecondaryDriverClosed> {
        let state = self.ready.wait_while(self.state(), |state| {
            // #[gamma::skip(stmt.delete_call, reason = "Production supplies a no-op; the callback only gives tests a deterministic synchronization point.")]
            on_wait();
            // #[gamma::skip(logical.and_remove_right, tag = "timeout", reason = "Waiting after shutdown lets the helper miss its only termination notification.")]
            state.worker.is_none() && !state.shutdown
        });
        state.worker.clone().ok_or_else(SecondaryDriverClosed::new)
    }

    fn try_worker(&self) -> Option<Arc<WorkerState>> {
        self.state().worker.clone()
    }

    pub(super) fn wait_until_resumed(&self, on_wait: impl Fn()) {
        drop(self.ready.wait_while(self.state(), |state| {
            // #[gamma::skip(stmt.delete_call, reason = "Production supplies a no-op; the callback only gives tests a deterministic synchronization point.")]
            on_wait();
            // #[gamma::skip(logical.and_remove_left, logical.and_remove_right, logical.and_to_or, unary.remove_not, tag = "timeout", reason = "Changing the shutdown guard lets a resumed waiter miss its only termination notification.")]
            state.paused && !state.shutdown
        }));
    }

    #[cfg(test)]
    pub(super) fn fail(&self, error: io::Error) {
        let worker = self.try_worker().unwrap();
        if worker.record_failure(NativePollFailed::from(error)) {
            worker.wake_owner();
        }
    }

    #[cfg(test)]
    pub(super) fn set_worker_for_test(&self, worker: Arc<WorkerState>) {
        self.set_worker(worker);
    }

    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Omitting the shutdown transition prevents helper waiters and the poll loop from terminating, so join blocks indefinitely.")]
    fn set_shutdown(&self) {
        let mut state = self.state();
        // #[gamma::skip(stmt.delete_assign, literal.bool_flip, tag = "timeout", reason = "Without the shutdown transition, a waiter with no worker has no other condition that can release it.")]
        state.shutdown = true;
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without this broadcast, waiters cannot observe shutdown after the state transition.")]
        self.ready.notify_all();
    }

    #[cfg(test)]
    pub(super) fn set_shutdown_for_test(&self) {
        self.set_shutdown();
    }

    // #[gamma::skip(fn_value.bool_false, tag = "timeout", reason = "Never observing shutdown prevents the helper poll loop from terminating, so join blocks indefinitely.")]
    fn shutdown_requested(&self) -> bool {
        self.state().shutdown
    }
}

/// Mutable state exchanged between a secondary driver and its helper thread.
pub(super) struct SecondaryState {
    /// Worker state attached after driver construction.
    worker: Option<Arc<WorkerState>>,
    /// Events waiting for the Arty worker to dispatch.
    pub(super) events: VecDeque<Event>,
    /// First helper startup failure used when the channel closes without a result.
    creation_failure: Option<SecondaryCreationError>,
    /// Prevents more polling until the worker drains queued events.
    pub(super) paused: bool,
    /// Requests helper-thread shutdown.
    shutdown: bool,
}

impl Default for SecondaryState {
    fn default() -> Self {
        Self {
            worker: None,
            events: VecDeque::with_capacity(EVENT_CAPACITY),
            creation_failure: None,
            // #[gamma::skip(literal.bool_flip, tag = "timeout", reason = "Starting paused makes the helper wait before any owner has requested backpressure.")]
            paused: false,
            shutdown: false,
        }
    }
}
