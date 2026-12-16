// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Owns driver creation, event cycles, shutdown, and lifecycle reporting.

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

/// Hosts Mio readiness processing for one Arty worker.
///
/// Arty creates, advances, and shuts down the driver through
/// [`arty_io_core::Driver`](https://docs.rs/arty_io_core/latest/arty_io_core/trait.Driver.html). During shutdown, new
/// registrations fail and existing registrations become closed. Custom source
/// callbacks must not wait for worker progress.
pub struct MioDriver {
    /// Owns active lifecycle state until shutdown.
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
    /// Creates a driver and worker state on the configured worker thread.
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

    /// Borrows active driver state.
    fn inner(&self) -> &DriverInner {
        self.inner
            .as_ref()
            .expect("Driver::shutdown consumes the Mio driver before its inner state is removed")
    }

    /// Mutably borrows active driver state.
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

/// Coordinates one worker's polling mode and shutdown.
struct DriverInner {
    /// Removes this worker from context lookup during shutdown.
    context: Arc<ContextState>,
    /// Owns registrations and the first worker failure.
    worker: Arc<WorkerState>,
    /// Lets Arty interrupt a blocked native poll.
    poll_waker: StdArc<PollWake>,
    /// Selects primary or secondary polling.
    mode: DriverMode,
    /// Identifies the driver's role in telemetry.
    role: DriverRole,
    /// Identifies the worker thread in telemetry.
    thread_id: ThreadId,
    /// Prevents duplicate cycle and shutdown failure events.
    failure_reported: bool,
}

impl DriverInner {
    /// Runs one cycle with the active polling mode.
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

    /// Closes registrations and stops the worker's polling resources.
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

/// Selects direct worker polling or helper-thread polling.
pub(super) enum DriverMode {
    /// Polls Mio on the worker thread.
    Primary(PrimaryDriver),
    /// Polls Mio on a helper thread.
    Secondary(SecondaryDriver),
}

/// Ensures shutdown cleanup runs if driver teardown unwinds.
pub(super) struct ShutdownCleanup<'a> {
    /// Selects whether cleanup must stop a helper thread.
    mode: &'a DriverMode,
    /// Supplies the poll waker that cleanup deactivates.
    poll_waker: &'a PollWake,
    /// Prevents repeated cleanup.
    active: bool,
}

impl<'a> ShutdownCleanup<'a> {
    /// Arms cleanup for the active driver mode.
    pub(super) fn new(mode: &'a DriverMode, poll_waker: &'a PollWake) -> Self {
        Self {
            mode,
            poll_waker,
            active: true,
        }
    }

    /// Completes shutdown cleanup at most once.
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

/// Deactivates a poll waker on drop.
pub(super) struct PollWakeDeactivation<'a>(
    /// Supplies the waker to deactivate.
    pub(super) &'a PollWake,
);

impl Drop for PollWakeDeactivation<'_> {
    fn drop(&mut self) {
        self.0.deactivate();
    }
}

/// Creates a native poll endpoint.
#[cfg_attr(coverage_nightly, coverage(off))]
fn new_poll() -> io::Result<Poll> {
    Poll::new()
}

/// Clones a native registry.
#[cfg_attr(coverage_nightly, coverage(off))]
fn clone_registry(registry: &Registry) -> io::Result<Registry> {
    registry.try_clone()
}
