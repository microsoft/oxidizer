// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::VecDeque;
use std::io;
use std::panic::resume_unwind;
use std::sync::Arc as StdArc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use mio::event::Event;
use mio::{Events, Poll, Registry};
use performables::arc::Arc;
use performables::sync::condition::Condvar;
use performables::sync::mutex::{Mutex, MutexGuard};

use super::poll_wake::PollWake;
use super::primary::poll_with;
use super::{COMPLETION_BUDGET, EVENT_CAPACITY, SHUTDOWN_LIMIT};
use crate::error::{
    DriverShutdownError, SecondaryCreationError, SecondaryCreationStopped, SecondaryDriverClosed, SecondaryShutdownTimeout,
    SecondaryThreadStoppedDuringCreation, WorkerFailure,
};
use crate::registration::RegistrationEntry;
use crate::worker::{DRIVER_WAKE_TOKEN, WorkerState};

/// Runs Mio polling on a helper thread and dispatches readiness on the Arty worker.
pub(super) struct SecondaryDriver {
    /// State shared with the helper thread.
    pub(super) shared: Arc<SecondaryShared>,
    /// Completion channel used to join the helper thread during shutdown.
    pub(super) finished: Receiver<()>,
    /// Helper thread that owns the blocking Mio poll loop.
    thread: Option<JoinHandle<()>>,
    /// Native waker retained until the helper exits, independently of the public waker slot.
    shutdown_waker: StdArc<mio::Waker>,
    /// Reused events drained from shared state during one worker cycle.
    events: Vec<Event>,
    /// Reused token-to-registration resolution output for event dispatch.
    resolved: Vec<Option<Arc<RegistrationEntry>>>,
}

impl SecondaryDriver {
    pub(super) fn new() -> Result<(Self, StdArc<PollWake>, Registry), SecondaryCreationError> {
        let shared = Arc::new(SecondaryShared::default());
        let thread_shared = Arc::clone(&shared);
        // #[gamma::skip(literal.int_decrement, literal.int_increment, reason = "The channel needs a single startup result; a different bound changes backpressure without changing the API contract.")]
        let (started_tx, started_rx) = mpsc::sync_channel(1);
        let (finished_tx, finished) = mpsc::channel();
        // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "The diagnostic thread name is not part of the API contract.")]
        let thread_name = "arty-mio-secondary".to_owned();
        let spawn_result = thread::Builder::new().name(thread_name).spawn(move || {
            let created = (|| -> io::Result<_> {
                // #[gamma::skip(try.propagate_to_unwrap, reason = "Native Poll construction failure cannot be injected deterministically.")]
                let poll = new_poll()?;
                // #[gamma::skip(try.propagate_to_unwrap, reason = "Native waker construction failure cannot be injected deterministically.")]
                let (poll_wake, shutdown_waker) = PollWake::new_shared(poll.registry())?;
                let poll_waker = StdArc::new(poll_wake);
                // #[gamma::skip(try.propagate_to_unwrap, reason = "Native registry cloning failure cannot be injected deterministically.")]
                let registry = clone_registry(poll.registry())?;
                Ok((poll, poll_waker, shutdown_waker, registry))
            })();
            // #[gamma::skip(call_result.default, tag = "timeout", reason = "Replacing the helper invocation with its unit default prevents the helper from publishing startup completion.")]
            run_secondary_thread(created, &thread_shared, &started_tx, &finished_tx);
        });
        // #[gamma::skip(try.propagate_to_unwrap, reason = "Thread spawn failure is controlled by the operating system and cannot be injected deterministically.")]
        let thread = spawn_result?;

        // #[gamma::skip(try.propagate_to_unwrap, reason = "Startup-error behavior is asserted through receive_started; this propagation only forwards its result.")]
        let (poll_waker, shutdown_waker, registry) = receive_started(&shared, &started_rx)?;
        Ok((
            Self {
                shared,
                finished,
                thread: Some(thread),
                shutdown_waker,
                events: Vec::with_capacity(COMPLETION_BUDGET),
                resolved: Vec::with_capacity(COMPLETION_BUDGET),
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
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without this notification, a paused helper cannot resume after the worker drains the completion batch.")]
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
    pub(super) fn request_shutdown(&self) {
        self.shared.set_shutdown();
        let _ = self.shutdown_waker.wake();
    }

    pub(super) fn shutdown(mut self, poll_waker: &PollWake, worker: &WorkerState) -> Result<(), DriverShutdownError> {
        self.shutdown_with_limit(poll_waker, worker, SHUTDOWN_LIMIT)
    }

    pub(super) fn shutdown_with_limit(
        &mut self,
        _poll_waker: &PollWake,
        worker: &WorkerState,
        limit: Duration,
    ) -> Result<(), DriverShutdownError> {
        self.request_shutdown();
        let result: Result<(), DriverShutdownError> = match wait_for_finished(self.finished.recv_timeout(limit)) {
            Ok(()) => {
                if let Some(thread) = self.thread.take()
                    && let Err(payload) = thread.join()
                {
                    resume_unwind(payload);
                }
                Ok(())
            }
            Err(error) => Err(error),
        };
        if let Some(error) = worker.take_failure() {
            return Err(error.into());
        }
        result
    }
}

/// Converts native channel completion states to secondary shutdown outcomes.
pub(super) fn wait_for_finished(result: Result<(), RecvTimeoutError>) -> Result<(), DriverShutdownError> {
    match result {
        Ok(()) | Err(RecvTimeoutError::Disconnected) => Ok(()),
        Err(RecvTimeoutError::Timeout) => Err(SecondaryShutdownTimeout::new().into()),
    }
}

/// Startup channel result shared by the helper and its worker driver.
pub(super) type StartedResult = Result<(StdArc<PollWake>, StdArc<mio::Waker>, Registry), SecondaryCreationError>;

/// Runs the secondary helper after its native resources have been created.
pub(super) fn run_secondary_thread(
    created: io::Result<(Poll, StdArc<PollWake>, StdArc<mio::Waker>, Registry)>,
    thread_shared: &Arc<SecondaryShared>,
    started_tx: &mpsc::SyncSender<StartedResult>,
    finished_tx: &mpsc::Sender<()>,
) {
    let Some((mut poll, shutdown_waker)) = start_secondary(created, thread_shared, started_tx, finished_tx) else {
        return;
    };
    let mut events = Events::with_capacity(EVENT_CAPACITY);
    let result = (|| -> Result<(), WorkerFailure> {
        loop {
            // #[gamma::skip(try.propagate_to_unwrap, reason = "Worker absence is only possible during shutdown and is tested through helper lifecycle behavior, not as a direct fault.")]
            thread_shared.worker(|| {})?;
            if thread_shared.shutdown_requested() {
                break;
            }

            let result = poll.poll(&mut events, None);
            // #[gamma::skip(try.propagate_to_unwrap, reason = "Native polling failure is controlled by the operating system and cannot be injected deterministically in this helper thread.")]
            poll_with(result, || {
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
    let _ = finished_tx.send(());
}

/// Starts the helper runtime after native endpoint creation succeeds.
pub(super) fn start_secondary(
    created: io::Result<(Poll, StdArc<PollWake>, StdArc<mio::Waker>, Registry)>,
    shared: &SecondaryShared,
    started: &mpsc::SyncSender<StartedResult>,
    finished: &mpsc::Sender<()>,
) -> Option<(Poll, StdArc<mio::Waker>)> {
    let (poll, poll_waker, shutdown_waker, registry) = accept_creation(created, shared, started, finished)?;
    send_started(shared, started, finished, poll_waker, StdArc::clone(&shutdown_waker), registry).then_some((poll, shutdown_waker))
}

/// Accepts helper resource creation or reports the first failure to the receiver.
pub(super) fn accept_creation(
    created: io::Result<(Poll, StdArc<PollWake>, StdArc<mio::Waker>, Registry)>,
    shared: &SecondaryShared,
    started: &mpsc::SyncSender<StartedResult>,
    finished: &mpsc::Sender<()>,
) -> Option<(Poll, StdArc<PollWake>, StdArc<mio::Waker>, Registry)> {
    match created {
        Ok(created) => Some(created),
        Err(error) => {
            let error = SecondaryCreationError::from(error);
            // #[gamma::skip(stmt.delete_call, reason = "A buffered startup error is returned directly, and the shared copy is only needed when that channel cannot carry a result.")]
            shared.record_creation_failure(error.clone());
            let _ = started.send(Err(error));
            let _ = finished.send(());
            None
        }
    }
}

/// Sends helper startup state and reports when the receiving constructor has gone away.
// #[gamma::skip(fn_value.bool_true, tag = "timeout", reason = "Returning success after the startup receiver closes can leave the helper waiting for an owner that no longer exists.")]
pub(super) fn send_started(
    shared: &SecondaryShared,
    started: &mpsc::SyncSender<StartedResult>,
    finished: &mpsc::Sender<()>,
    poll_waker: StdArc<PollWake>,
    shutdown_waker: StdArc<mio::Waker>,
    registry: Registry,
) -> bool {
    let send_result = started.send(Ok((poll_waker, shutdown_waker, registry)));
    // #[gamma::skip(fn_value.bool_true, fn_value.bool_false, cond.always_false, cond.always_true, cond.negate, result.is_err_to_is_ok, tag = "timeout", reason = "Ignoring a failed startup send leaves the helper waiting for an owner that no longer exists.")]
    if send_result.is_err() {
        // #[gamma::skip(stmt.delete_call, reason = "The closed receiver cannot observe this shared fallback, and it is indistinguishable from the helper-stopped fallback.")]
        shared.record_creation_failure(SecondaryCreationError::from(SecondaryCreationStopped::new()));
        let _ = finished.send(());
        false
    } else {
        true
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
pub(super) fn receive_started(
    shared: &SecondaryShared,
    started_rx: &Receiver<StartedResult>,
) -> Result<(StdArc<PollWake>, StdArc<mio::Waker>, Registry), SecondaryCreationError> {
    match started_rx.recv() {
        Ok(Ok(started)) => Ok(started),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(shared
            .take_creation_failure()
            .unwrap_or_else(|| SecondaryThreadStoppedDuringCreation::new().into())),
    }
}

pub(super) fn drain_secondary_events(shared: &SecondaryShared, events: &mut Vec<Event>) -> (bool, bool) {
    events.clear();
    let mut state = shared.state();
    let count = COMPLETION_BUDGET.min(state.events.len());
    events.extend(state.events.drain(..count));
    let has_events = !state.events.is_empty();
    let resume = !has_events;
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
        let worker = self.try_worker().expect("the test attaches a worker before recording a failure");
        if worker.record_failure(error) {
            worker.wake_owner();
        }
    }

    #[cfg(test)]
    pub(super) fn set_worker_for_test(&self, worker: Arc<WorkerState>) {
        self.set_worker(worker);
    }

    fn set_shutdown(&self) {
        let mut state = self.state();
        state.shutdown = true;
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without this broadcast, waiters cannot observe shutdown after the state transition.")]
        self.ready.notify_all();
    }

    #[cfg(test)]
    pub(super) fn set_shutdown_for_test(&self) {
        self.set_shutdown();
    }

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
