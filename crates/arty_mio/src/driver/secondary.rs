// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runs secondary-role polling on a dedicated helper thread.
//!
//! The helper owns blocking [`Poll::poll`](https://docs.rs/mio/latest/mio/struct.Poll.html#method.poll) and transfers bounded event batches
//! to [`SecondaryDriver`] through [`SecondaryShared`] and [`SecondaryState`].
//! The design uses explicit `paused` backpressure, retains the first startup or
//! runtime failure, keeps an independent shutdown waker alive after
//! [`PollWake`] deactivation, and propagates helper panics during shutdown.
//! [`run_secondary_thread`] owns the helper loop, and
//! [`drain_secondary_events`] implements worker-side queue draining.
//!
//! Ref: `docs/implementation.md`, "Secondary driver and helper-thread
//! backpressure" and "Secondary startup and shutdown choreography".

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

/// Owns worker-side dispatch and shutdown of the secondary polling helper.
///
/// The helper performs blocking Mio polling while this handle drains queued
/// readiness in [`EVENT_DISPATCH_BUDGET`] batches without blocking the Arty
/// worker cycle.
///
/// Ref: `docs/implementation.md`, "Secondary driver and helper-thread
/// backpressure" and "Secondary startup and shutdown choreography".
pub(super) struct SecondaryDriver {
    /// Synchronizes this handle with the helper; the visibility supports
    /// white-box unit tests.
    pub(super) shared: Arc<SecondaryShared>,
    /// Consumes and joins the helper thread during shutdown.
    thread: Option<JoinHandle<()>>,
    /// Remains available to interrupt a blocked [`Poll::poll`](https://docs.rs/mio/latest/mio/struct.Poll.html#method.poll) after the public
    /// [`PollWake`] has been deactivated.
    shutdown_waker: StdArc<Waker>,
    /// Reuses storage for one [`EVENT_DISPATCH_BUDGET`] worker-side drain.
    events: Vec<Event>,
    /// Reuses token-to-[`RegistrationEntry`] storage for
    /// [`WorkerState::dispatch_batch`].
    resolved: Vec<Option<Arc<RegistrationEntry>>>,
}

impl SecondaryDriver {
    /// Spawns and handshakes with the secondary helper.
    ///
    /// Native Mio resources are created on the helper thread and transferred
    /// through a single-message channel. The bound carries one startup result.
    /// A startup failure joins the helper and propagates any panic before
    /// returning. Worker-side dispatch buffers are initialized after startup
    /// succeeds. The diagnostic helper thread name supports debugging and
    /// profiling but is not an API contract.
    ///
    /// Ref: `docs/implementation.md`, "Secondary startup and shutdown
    /// choreography".
    ///
    /// See [`receive_started_and_join`], [`run_secondary_thread`], and
    /// [`EVENT_DISPATCH_BUDGET`].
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

    /// Publishes the worker state to start helper polling.
    ///
    /// [`SecondaryShared::set_worker`] releases the helper from its attachment
    /// wait.
    ///
    /// Ref: `docs/implementation.md`, "Secondary driver and helper-thread
    /// backpressure".
    pub(super) fn attach(&self, worker: Arc<WorkerState>) {
        self.shared.set_worker(worker);
    }

    /// Drains and dispatches one nonblocking secondary worker cycle.
    ///
    /// The cycle obtains up to [`EVENT_DISPATCH_BUDGET`] events through
    /// [`drain_secondary_events`], notifies `ready` so an exhausted queue can
    /// release helper backpressure, checks
    /// [`WorkerState::take_failure`] before dispatch, and then calls
    /// [`WorkerState::dispatch_batch`]. If events remain queued, it calls
    /// [`WorkerState::wake_owner`] to request another cycle.
    ///
    /// Ref: `docs/implementation.md`, "Secondary driver and helper-thread
    /// backpressure".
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

    /// Requests helper termination and interrupts a blocked poll; repeated calls
    /// are safe.
    ///
    /// [`SecondaryShared::set_shutdown`] latches shutdown and broadcasts to
    /// `Condvar` waiters; the independent shutdown waker then interrupts any
    /// blocked [`Poll::poll`](https://docs.rs/mio/latest/mio/struct.Poll.html#method.poll).
    ///
    /// Ref: `docs/implementation.md`, "Secondary startup and shutdown
    /// choreography".
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Omitting shutdown signaling prevents the helper thread from terminating, so join blocks indefinitely.")]
    pub(super) fn request_shutdown(&self) {
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Omitting shutdown signaling prevents the helper thread from terminating, so join blocks indefinitely.")]
        self.shared.set_shutdown();
        // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "Omitting the native wake prevents the helper thread from leaving a blocked poll, so join blocks indefinitely.")]
        _ = self.shutdown_waker.wake();
    }

    /// Completes and joins secondary helper shutdown.
    ///
    /// This calls [`Self::request_shutdown`], deactivates the public
    /// [`PollWake`], joins the helper while propagating any panic through
    /// [`resume_unwind`], and returns a retained
    /// [`WorkerState::take_failure`] after a normal helper exit.
    ///
    /// Ref: `docs/implementation.md`, "Secondary startup and shutdown
    /// choreography".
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

/// Native [`PollWake`], independent [`Waker`](https://docs.rs/mio/latest/mio/struct.Waker.html), and cloned [`Registry`](https://docs.rs/mio/latest/mio/struct.Registry.html) resources
/// transferred from the helper when startup completes.
pub(super) type Started = (StdArc<PollWake>, StdArc<Waker>, Registry);

/// Startup handshake payload carrying [`Started`] or a
/// [`SecondaryCreationError`].
pub(super) type StartedResult = Result<Started, SecondaryCreationError>;

/// Runs the secondary helper's startup handshake and polling loop.
///
/// [`start_secondary`] completes startup and returns the helper-owned poll and
/// shutdown waker. Creation or channel-send failure exits early. The loop
/// pre-allocates [`Events`](https://docs.rs/mio/latest/mio/event/struct.Events.html) with [`EVENT_CAPACITY`], waits for worker attachment,
/// stops on shutdown, polls indefinitely, filters [`DRIVER_WAKE_TOKEN`], appends
/// readiness to `SecondaryState::events`, sets `paused`, wakes the owner, and
/// waits for the worker to resume it. Any loop failure is retained through
/// [`record_runtime_result`]. The shutdown waker remains alive until polling
/// and failure recording finish.
///
/// Ref: `docs/implementation.md`, "Secondary driver and helper-thread
/// backpressure" and "Secondary startup and shutdown choreography".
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

/// Completes the helper startup handshake.
///
/// This composes [`accept_creation`] with [`send_started`]. It returns the
/// helper-owned poll and shutdown waker only when creation and startup delivery
/// both succeed; otherwise it ends helper startup.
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

/// Accepts created resources or retains and sends the first creation failure.
///
/// The helper records failure in [`SecondaryShared::record_creation_failure`]
/// before sending it, preserving the cause if the startup channel closes before
/// the constructor receives it.
///
/// Ref: `docs/implementation.md`, "Secondary startup and shutdown
/// choreography".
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

/// Sends the startup resources to the constructing worker.
///
/// A closed receiver means the helper has no owner. This records
/// [`SecondaryCreationStopped`] as a fallback and returns
/// [`ControlFlow::Break`] so the helper exits instead of waiting indefinitely.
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

/// Retains a helper-loop failure after the polling loop exits.
///
/// With an attached worker, the function records the first cause in
/// [`WorkerState::record_failure`] and calls [`WorkerState::wake_owner`] when
/// that write wins. Before attachment it stores
/// [`SecondaryThreadStoppedDuringCreation`] in the shared startup fallback.
///
/// Ref: `docs/implementation.md`, "First-cause failure retention and telemetry
/// deduplication".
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

/// Receives the helper startup result and resolves channel-close fallbacks.
///
/// An explicit channel result is returned directly. On disconnection, this
/// first checks [`SecondaryShared::take_creation_failure`], then falls back to
/// [`SecondaryThreadStoppedDuringCreation`].
///
/// Ref: `docs/implementation.md`, "Secondary startup and shutdown
/// choreography".
pub(super) fn receive_started(shared: &SecondaryShared, started_rx: &Receiver<StartedResult>) -> Result<Started, SecondaryCreationError> {
    match started_rx.recv() {
        Ok(Ok(started)) => Ok(started),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(shared
            .take_creation_failure()
            .unwrap_or_else(|| SecondaryThreadStoppedDuringCreation::new().into())),
    }
}

/// Receives startup output and joins a helper that did not complete startup.
///
/// A startup failure joins the helper so no background thread leaks. If the
/// helper panicked, [`resume_unwind`] propagates that panic payload.
///
/// Ref: `docs/implementation.md`, "Secondary startup and shutdown
/// choreography".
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

/// Drains a bounded batch from the secondary event queue.
///
/// The function clears `events`, drains at most [`EVENT_DISPATCH_BUDGET`]
/// items, and updates `paused` to match whether the queue remains nonempty. The
/// returned pair indicates whether the helper may resume and whether more
/// readiness remains.
///
/// Ref: `docs/implementation.md`, "Secondary driver and helper-thread
/// backpressure".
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

/// Creates the helper poll endpoint behind `coverage(off)`.
///
/// Operating-system poll creation failures cannot be injected deterministically
/// in unit tests. See [`Poll::new`](https://docs.rs/mio/latest/mio/struct.Poll.html#method.new).
#[cfg_attr(coverage_nightly, coverage(off))]
fn new_poll() -> io::Result<Poll> {
    Poll::new()
}

/// Clones the helper registry behind `coverage(off)`.
///
/// Operating-system registry duplication failures cannot be injected
/// deterministically in unit tests. See [`Registry::try_clone`](https://docs.rs/mio/latest/mio/struct.Registry.html#method.try_clone).
#[cfg_attr(coverage_nightly, coverage(off))]
fn clone_registry(registry: &Registry) -> io::Result<Registry> {
    registry.try_clone()
}

/// Coordinates startup, queue handoff, backpressure, and shutdown.
///
/// `inner` protects `worker`, `events`, `creation_failure`, `paused`, and
/// `shutdown` as one [`SecondaryState`], so attachment, queue mutation,
/// backpressure transitions, and shutdown cannot interleave and lose a
/// notification. `ready` coordinates worker attachment, queue draining, and
/// shutdown. Every wait predicate includes the `shutdown` state, so a shutdown
/// transition releases a waiter.
///
/// Ref: `docs/implementation.md`, "Secondary driver and helper-thread
/// backpressure".
#[derive(Default)]
pub(super) struct SecondaryShared {
    /// Protects every field exchanged between the helper and worker.
    inner: Mutex<SecondaryState>,
    /// Wakes waiters on worker attachment, queue drain, or shutdown.
    ready: Condvar,
}

impl SecondaryShared {
    /// Locks shared secondary state for coordinated inspection or mutation.
    pub(super) fn state(&self) -> MutexGuard<'_, SecondaryState> {
        self.inner.lock()
    }

    /// Installs the worker once and announces attachment.
    ///
    /// The notification happens while the state lock is held, then any
    /// displaced `Option` is dropped after unlocking. The assertion protects the
    /// construction invariant that attachment occurs only once.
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

    /// Retains the first helper failure that occurs during startup.
    ///
    /// This first-write-wins fallback is read if the startup channel closes
    /// without delivering a result.
    pub(super) fn record_creation_failure(&self, error: SecondaryCreationError) {
        let mut state = self.state();
        if state.creation_failure.is_none() {
            state.creation_failure = Some(error);
        }
    }

    /// Removes the retained startup failure for channel-close handling.
    fn take_creation_failure(&self) -> Option<SecondaryCreationError> {
        self.state().creation_failure.take()
    }

    /// Waits for worker attachment or a shutdown request.
    ///
    /// The `on_wait` callback is a no-op in production and supplies a
    /// deterministic synchronization point to unit tests.
    ///
    /// Returns [`SecondaryDriverClosed`] if shutdown arrives without an
    /// attached worker.
    pub(super) fn worker(&self, on_wait: impl Fn()) -> Result<Arc<WorkerState>, SecondaryDriverClosed> {
        let state = self.ready.wait_while(self.state(), |state| {
            // #[gamma::skip(stmt.delete_call, reason = "Production supplies a no-op; the callback only gives tests a deterministic synchronization point.")]
            on_wait();
            // #[gamma::skip(logical.and_remove_right, tag = "timeout", reason = "Waiting after shutdown lets the helper miss its only termination notification.")]
            state.worker.is_none() && !state.shutdown
        });
        state.worker.clone().ok_or_else(SecondaryDriverClosed::new)
    }

    /// Clones the attached worker without waiting.
    ///
    /// Runtime failure recording uses this nonblocking lookup when the helper
    /// loop exits.
    fn try_worker(&self) -> Option<Arc<WorkerState>> {
        self.state().worker.clone()
    }

    /// Waits while helper backpressure remains active.
    ///
    /// The helper waits while `paused` is set and shutdown is false. A queue
    /// drain or shutdown releases it. The `on_wait` callback is a no-op in
    /// production and a deterministic unit-test hook.
    pub(super) fn wait_until_resumed(&self, on_wait: impl Fn()) {
        drop(self.ready.wait_while(self.state(), |state| {
            // #[gamma::skip(stmt.delete_call, reason = "Production supplies a no-op; the callback only gives tests a deterministic synchronization point.")]
            on_wait();
            // #[gamma::skip(logical.and_remove_left, logical.and_remove_right, logical.and_to_or, unary.remove_not, tag = "timeout", reason = "Changing the shutdown guard lets a resumed waiter miss its only termination notification.")]
            state.paused && !state.shutdown
        }));
    }

    /// Injects a native poll failure into the attached worker.
    ///
    /// This test-only hook records the first failure and wakes the owner when
    /// the record wins.
    #[cfg(test)]
    pub(super) fn fail(&self, error: io::Error) {
        let worker = self.try_worker().unwrap();
        if worker.record_failure(NativePollFailed::from(error)) {
            worker.wake_owner();
        }
    }

    /// Installs a worker from a unit test.
    #[cfg(test)]
    pub(super) fn set_worker_for_test(&self, worker: Arc<WorkerState>) {
        self.set_worker(worker);
    }

    /// Latches shutdown and broadcasts to every helper waiter.
    ///
    /// The monotonic state transition and broadcast prevent attachment or
    /// backpressure waiters from missing shutdown.
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Omitting the shutdown transition prevents helper waiters and the poll loop from terminating, so join blocks indefinitely.")]
    fn set_shutdown(&self) {
        let mut state = self.state();
        // #[gamma::skip(stmt.delete_assign, literal.bool_flip, tag = "timeout", reason = "Without the shutdown transition, a waiter with no worker has no other condition that can release it.")]
        state.shutdown = true;
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without this broadcast, waiters cannot observe shutdown after the state transition.")]
        self.ready.notify_all();
    }

    /// Latches shutdown from a unit test.
    #[cfg(test)]
    pub(super) fn set_shutdown_for_test(&self) {
        self.set_shutdown();
    }

    /// Reports whether shutdown has been requested.
    // #[gamma::skip(fn_value.bool_false, tag = "timeout", reason = "Never observing shutdown prevents the helper poll loop from terminating, so join blocks indefinitely.")]
    fn shutdown_requested(&self) -> bool {
        self.state().shutdown
    }
}

/// Holds mutex-protected state exchanged with the helper thread.
///
/// Ref: `docs/implementation.md`, "Secondary driver and helper-thread
/// backpressure".
pub(super) struct SecondaryState {
    /// Installs the [`WorkerState`] once after helper construction completes.
    worker: Option<Arc<WorkerState>>,
    /// Stores filtered readiness in FIFO order. It is preallocated to
    /// [`EVENT_CAPACITY`] and drained by the worker in
    /// [`EVENT_DISPATCH_BUDGET`] batches.
    pub(super) events: VecDeque<Event>,
    /// Retains the first startup failure as a channel-disconnect fallback.
    creation_failure: Option<SecondaryCreationError>,
    /// Enforces helper backpressure after queuing events. The default is the
    /// active state so the helper can enter its first poll.
    pub(super) paused: bool,
    /// Latches the monotonic shutdown request that releases `Condvar` waits.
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
