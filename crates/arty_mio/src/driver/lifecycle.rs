// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Owns the role-neutral Mio driver lifecycle.
//!
//! This module defines [`MioDriver`] and its active state, [`DriverInner`],
//! and constructs role-specific [`DriverMode`] resources with rollback on install
//! failure. It also owns first-cause failure telemetry deduplication and the
//! RAII teardown guards [`ShutdownCleanup`] and [`PollWakeDeactivation`].
//!
//! Ref: `docs/implementation.md`, "Driver roles, bounded dispatch, and
//! backpressure", "First-cause failure retention and telemetry deduplication",
//! and "Secondary startup and shutdown choreography".

use std::any::type_name;
use std::io;
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::sync::Arc as StdArc;
use std::task::Waker;
use std::thread::{self, ThreadId};

use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, DriverRole};
use mio::{Poll, Registry};
use performables::arc::Arc;

use crate::driver::poll_wake::PollWake;
use crate::driver::primary::PrimaryDriver;
use crate::driver::secondary::SecondaryDriver;
use crate::error::{PollCreationFailed, RegistryCloneFailed, WakerCreationFailed, WrongDriverThread};
use crate::telemetry::{self, DriverOperation, DriverOutcome};
use crate::worker::{ContextState, WorkerState};

/// A Mio readiness driver hosted by one Arty worker.
///
/// Arty creates and advances the driver through [`arty_io_core::Driver`](https://docs.rs/arty_io_core/latest/arty_io_core/trait.Driver.html). A
/// worker hosts at most one instance. The driver observes operating-system
/// readiness for sources registered through [`crate::MioContext`] and reports
/// fatal driver failures, including unrecoverable native poll errors and
/// drop-time deregistration failures, to Arty so it can coordinate runtime
/// shutdown.
///
/// Primary and secondary driver roles have the same public behavior.
///
/// Shutdown closes registration admission and waits without a timeout for
/// in-flight [`mio::event::Source`](https://docs.rs/mio/latest/mio/event/trait.Source.html) registration and deregistration callbacks to
/// return. A custom `Source` callback must therefore finish without depending on
/// worker progress, readiness dispatch, or synchronous shutdown of this driver.
/// Shutdown also closes readiness delivery and fresh source access, returning
/// [`crate::RegistrationClosed`] to live [`crate::Registered`] handles while
/// their owners retain the registered sources.
///
/// If a secondary driver's background polling thread panics, the panic
/// propagates when Arty shuts down the driver.
///
/// Dropping the driver without calling [`Driver::shutdown`](https://docs.rs/arty_io_core/latest/arty_io_core/trait.Driver.html#tymethod.shutdown) still performs
/// shutdown cleanup and discards any shutdown error.
pub struct MioDriver {
    /// Holds active state until [`Driver::shutdown`](https://docs.rs/arty_io_core/latest/arty_io_core/trait.Driver.html#tymethod.shutdown) or the `Drop` fallback
    /// consumes and shuts it down; [`DriverInner`] owns the remaining lifecycle.
    inner: Option<DriverInner>,
}

// The driver state is either present or consumed before shutdown. Internal
// mutex-guarded state preserves valid transitions and cannot be poisoned by a
// waker callback because shutdown releases its locks before invoking user code.
impl UnwindSafe for MioDriver {}
impl RefUnwindSafe for MioDriver {}

impl std::fmt::Debug for MioDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("active", &self.inner.is_some())
            .finish_non_exhaustive()
    }
}

impl MioDriver {
    /// Constructs a driver and worker state for the calling worker thread.
    ///
    /// Construction rejects a thread mismatch between `DriverOptions::thread`
    /// and the current thread. It creates native polling resources for
    /// [`DriverRole::Primary`](https://docs.rs/arty_io_core/latest/arty_io_core/enum.DriverRole.html#variant.Primary) or spawns a helper through
    /// [`SecondaryDriver`] for the secondary role, then builds [`WorkerState`],
    /// attaches it to a secondary helper when needed, and installs it in
    /// [`ContextState`].
    ///
    /// If installation fails, cleanup closes provisional registrations, runs
    /// [`ShutdownCleanup`], and shuts down any secondary helper. The original
    /// install error remains the first cause even if cleanup also fails.
    /// Successful construction emits the driver-started telemetry event.
    ///
    /// Ref: `docs/implementation.md`, "Secondary startup and shutdown
    /// choreography".
    pub(crate) fn new(state: Arc<ContextState>, options: &DriverOptions) -> Result<(Self, Arc<WorkerState>), DriverError> {
        if options.thread().id() != thread::current().id() {
            return Err(DriverError::from_source(WrongDriverThread::new()));
        }

        let owner_waker = options.owner_waker().clone();
        let (mode, poll_waker, registry) = match options.role() {
            DriverRole::Primary => {
                // #[gamma::skip(try.propagate_to_unwrap, reason = "The operating system controls Poll construction failure and provides no deterministic fault injection.")]
                let poll = new_poll().map_err(PollCreationFailed::from).map_err(DriverError::from_source)?;
                // #[gamma::skip(try.propagate_to_unwrap, reason = "The operating system controls native waker construction failure and provides no deterministic fault injection.")]
                let (poll_waker, _shutdown_waker) = PollWake::new_shared(poll.registry())
                    .map_err(WakerCreationFailed::from)
                    .map_err(DriverError::from_source)?;
                let poll_waker = StdArc::new(poll_waker);
                // #[gamma::skip(try.propagate_to_unwrap, reason = "Cloning a Mio registry can fail only while the operating system duplicates its handle.")]
                let registry = clone_registry(poll.registry())
                    .map_err(RegistryCloneFailed::from)
                    .map_err(DriverError::from_source)?;
                (DriverMode::Primary(PrimaryDriver::new(poll)), poll_waker, registry)
            }
            DriverRole::Secondary => {
                // #[gamma::skip(try.propagate_to_unwrap, reason = "Secondary creation failures depend on operating-system and thread-creation conditions outside deterministic control.")]
                let (driver, poll_waker, registry) = SecondaryDriver::new().map_err(DriverError::from_source)?;
                (DriverMode::Secondary(driver), poll_waker, registry)
            }
        };

        let role = options.role();
        let thread_id = options.thread().id();
        let worker = Arc::new(WorkerState::new(thread_id, registry, owner_waker, state.sink().clone()));
        if let DriverMode::Secondary(driver) = &mode {
            driver.attach(Arc::clone(&worker));
        }
        if let Err(error) = state.install(Arc::clone(&worker)) {
            let mut cleanup = ShutdownCleanup::new(&mode, &poll_waker);
            // #[gamma::skip(stmt.delete_call, reason = "The failed construction owns no registrations, so closing the provisional registry has no caller-observable behavior.")]
            worker.close_registrations();
            // #[gamma::skip(stmt.delete_call, reason = "Dropping the cleanup guard immediately after this call performs the same idempotent cleanup.")]
            cleanup.finish();
            drop(cleanup);
            let cleanup_result = match mode {
                DriverMode::Primary(_) => Ok(()),
                DriverMode::Secondary(driver) => driver.shutdown(&poll_waker, &worker),
            };
            // Preserve the install failure as the first cause if cleanup also reports an error.
            // #[gamma::skip(stmt.delete_assign, reason = "Explicitly observing the discarded cleanup result does not change the first install error returned to the caller.")]
            _ = cleanup_result;
            return Err(DriverError::from_source(error));
        }

        let driver = Self {
            inner: Some(DriverInner {
                context: state,
                worker: Arc::clone(&worker),
                poll_waker,
                mode,
                role,
                thread_id,
                failure_reported: false,
            }),
        };
        telemetry::report_driver_started(worker.sink(), role, thread_id);
        Ok((driver, worker))
    }

    /// Borrows the active [`DriverInner`].
    ///
    /// [`Driver::shutdown`](https://docs.rs/arty_io_core/latest/arty_io_core/trait.Driver.html#tymethod.shutdown) consumes the driver and is the only path other than
    /// `Drop` that removes the active state.
    fn inner(&self) -> &DriverInner {
        self.inner
            .as_ref()
            .expect("Driver::shutdown consumes the Mio driver before its inner state is removed")
    }

    /// Mutably borrows the active [`DriverInner`].
    ///
    /// [`Driver::shutdown`](https://docs.rs/arty_io_core/latest/arty_io_core/trait.Driver.html#tymethod.shutdown) consumes the driver and is the only path other than
    /// `Drop` that removes the active state.
    fn inner_mut(&mut self) -> &mut DriverInner {
        self.inner
            .as_mut()
            .expect("Driver::shutdown consumes the Mio driver before its inner state is removed")
    }
}

impl Driver for MioDriver {
    fn waker(&self) -> Waker {
        Waker::from(StdArc::clone(&self.inner().poll_waker))
    }

    // Inlining removes a forwarding call on the driver cycle hot path measured by the driver benchmarks.
    #[inline]
    fn execute_cycle(&mut self, cycle: &mut Cycle) -> Result<(), DriverError> {
        self.inner_mut().execute_cycle(cycle)
    }

    fn shutdown(mut self) -> Result<(), DriverError> {
        self.inner
            .take()
            .expect("the Driver trait calls shutdown at most once because shutdown consumes self")
            .shutdown()
    }
}

impl Drop for MioDriver {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            _ = inner.shutdown();
        }
    }
}

/// Coordinates one worker's polling mode, shared state, and shutdown reporting.
///
/// Ref: `docs/implementation.md`, "First-cause failure retention and telemetry
/// deduplication" and "Secondary startup and shutdown choreography".
struct DriverInner {
    /// Runtime-wide state used to remove this worker at shutdown start.
    context: Arc<ContextState>,
    /// Owns the registration table and first-cause failure shared with
    /// [`crate::Registered`] handles.
    worker: Arc<WorkerState>,
    /// Provides the [`PollWake`] that Arty shares with a waiting poller.
    poll_waker: StdArc<PollWake>,
    /// Selects the active polling strategy.
    mode: DriverMode,
    /// Tags lifecycle and failure telemetry with the assigned [`DriverRole`](https://docs.rs/arty_io_core/latest/arty_io_core/enum.DriverRole.html).
    role: DriverRole,
    /// Identifies the owning worker thread in telemetry.
    thread_id: ThreadId,
    /// Prevents one driver failure from producing both cycle and shutdown
    /// telemetry events.
    failure_reported: bool,
}

impl DriverInner {
    /// Executes one cycle with the active [`DriverMode`].
    ///
    /// This converts a worker failure into `DriverError` and emits at most one
    /// [`DriverOperation::Cycle`] failure event by latching
    /// `failure_reported`.
    ///
    /// Ref: `docs/implementation.md`, "First-cause failure retention and
    /// telemetry deduplication".
    fn execute_cycle(&mut self, cycle: &Cycle) -> Result<(), DriverError> {
        let result = match &mut self.mode {
            DriverMode::Primary(driver) => driver.execute_cycle(&self.worker, cycle.max_wait()),
            DriverMode::Secondary(driver) => driver.execute_cycle(&self.worker),
        }
        .map_err(DriverError::from_source);
        if let Err(error) = &result
            && !self.failure_reported
        {
            telemetry::report_driver_failed(self.worker.sink(), self.role, self.thread_id, DriverOperation::Cycle, error);
            self.failure_reported = true;
        }
        result
    }

    /// Performs ordered, unwind-safe teardown of the worker driver.
    ///
    /// Teardown removes the worker from [`ContextState`], arms
    /// [`ShutdownCleanup`], closes registrations through
    /// [`WorkerState::close_registrations`], and finishes cleanup before
    /// dismantling the polling mode. Registration closure stops admission,
    /// waits without a timeout for in-flight native registry operations, closes
    /// live entries, and wakes their waiters.
    ///
    /// Primary teardown takes any retained failure and drops its poller.
    /// Secondary teardown signals and deactivates its waker, joins the helper,
    /// resumes a helper panic, and takes any retained failure. If shutdown
    /// failed and no earlier cycle report exists, teardown emits
    /// [`DriverOperation::Shutdown`] failure telemetry. It always emits a
    /// stopped event with the resulting [`DriverOutcome`].
    ///
    /// Ref: `docs/implementation.md`, "Secondary startup and shutdown
    /// choreography".
    fn shutdown(self) -> Result<(), DriverError> {
        let Self {
            context,
            worker,
            poll_waker,
            mode,
            role,
            thread_id,
            failure_reported,
        } = self;
        context.remove(&worker);
        let mut cleanup = ShutdownCleanup::new(&mode, &poll_waker);
        // Registration callbacks must finish without worker progress because shutdown waits for their permits before registry cleanup can complete.
        worker.close_registrations();
        // #[gamma::skip(stmt.delete_call, reason = "Dropping the cleanup guard immediately after this call performs the same idempotent cleanup.")]
        cleanup.finish();
        drop(cleanup);
        let result = match mode {
            DriverMode::Primary(driver) => {
                let control_error = worker.take_failure().map_or(Ok(()), Err);
                drop(driver);
                control_error
            }
            DriverMode::Secondary(driver) => driver.shutdown(&poll_waker, &worker),
        }
        .map_err(DriverError::from_source);
        if let Err(error) = &result
            && !failure_reported
        {
            telemetry::report_driver_failed(worker.sink(), role, thread_id, DriverOperation::Shutdown, error);
        }
        let outcome = if result.is_ok() {
            DriverOutcome::Succeeded
        } else {
            DriverOutcome::Failed
        };
        telemetry::report_driver_stopped(worker.sink(), role, thread_id, outcome);
        result
    }
}

/// Selects direct or helper-thread polling for the Arty driver role.
///
/// This keeps the [`MioDriver`] lifecycle uniform across
/// [`DriverRole`](https://docs.rs/arty_io_core/latest/arty_io_core/enum.DriverRole.html) values.
///
/// Ref: `docs/implementation.md`, "Driver roles, bounded dispatch, and
/// backpressure".
pub(super) enum DriverMode {
    /// Polls Mio directly during the worker's cycle through [`PrimaryDriver`].
    Primary(PrimaryDriver),
    /// Polls Mio on a helper and transfers events through [`SecondaryDriver`].
    Secondary(SecondaryDriver),
}

/// Ensures shutdown cleanup runs if teardown unwinds.
///
/// The guard deactivates [`PollWake`] and signals a secondary helper even when
/// a user readiness waker unwinds during
/// [`WorkerState::close_registrations`].
///
/// Ref: `docs/implementation.md`, "Secondary startup and shutdown
/// choreography".
pub(super) struct ShutdownCleanup<'a> {
    /// Identifies whether a secondary helper needs a shutdown signal.
    mode: &'a DriverMode,
    /// Holds the public poll waker that teardown must deactivate.
    poll_waker: &'a PollWake,
    /// Tracks completion so `finish` and `Drop` cannot repeat cleanup.
    active: bool,
}

impl<'a> ShutdownCleanup<'a> {
    /// Arms an active cleanup guard for the current driver mode.
    pub(super) fn new(mode: &'a DriverMode, poll_waker: &'a PollWake) -> Self {
        Self {
            mode,
            poll_waker,
            active: true,
        }
    }

    /// Completes the guarded shutdown cleanup at most once.
    ///
    /// This disarms the guard, arms [`PollWakeDeactivation`] before any
    /// potentially unwinding operation, and requests helper shutdown for
    /// [`DriverMode::Secondary`].
    pub(super) fn finish(&mut self) {
        // #[gamma::skip(cond.always_false, reason = "The mutation preserves normal active cleanup and makes no caller-visible change on the first finish call.")]
        if !self.active {
            return;
        }
        // #[gamma::skip(stmt.delete_assign, literal.bool_flip, reason = "Repeating an idempotent waker deactivation and shutdown request is permitted by their public behavior.")]
        self.active = false;
        let _deactivate = PollWakeDeactivation(self.poll_waker);
        if let DriverMode::Secondary(driver) = self.mode {
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Skipping this wake can leave a secondary helper blocked when later shutdown control unwinds before reaching the driver.")]
            driver.request_shutdown();
        }
    }
}

impl Drop for ShutdownCleanup<'_> {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Deactivates a poll waker on drop during shutdown.
///
/// This guard keeps [`PollWake::deactivate`] active if a surrounding shutdown
/// step or user waker callback unwinds.
///
/// Ref: `docs/implementation.md`, "Secondary startup and shutdown
/// choreography".
pub(super) struct PollWakeDeactivation<'a>(
    /// Holds the [`PollWake`] that the guard deactivates.
    pub(super) &'a PollWake,
);

impl Drop for PollWakeDeactivation<'_> {
    fn drop(&mut self) {
        self.0.deactivate();
    }
}

/// Creates a poll endpoint behind the `coverage(off)` isolation boundary.
///
/// Operating-system handle creation failures cannot be injected
/// deterministically in unit tests. See [`Poll::new`](https://docs.rs/mio/latest/mio/struct.Poll.html#method.new).
#[cfg_attr(coverage_nightly, coverage(off))]
fn new_poll() -> io::Result<Poll> {
    Poll::new()
}

/// Clones a registry behind the `coverage(off)` isolation boundary.
///
/// Operating-system handle duplication failures cannot be injected
/// deterministically in unit tests. See [`Registry::try_clone`](https://docs.rs/mio/latest/mio/struct.Registry.html#method.try_clone).
#[cfg_attr(coverage_nightly, coverage(off))]
fn clone_registry(registry: &Registry) -> io::Result<Registry> {
    registry.try_clone()
}
