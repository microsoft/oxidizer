// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::Arc as StdArc;
use std::task::Waker;
use std::time::Duration;
use std::{fmt, io, thread};

use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, DriverRole};
use mio::Poll;
use performables::arc::Arc;

use self::poll_wake::PollWake;
use self::primary::PrimaryDriver;
use self::secondary::SecondaryDriver;
use crate::error::{DriverShutdownError, WrongDriverThread};
use crate::telemetry::{self, DriverOperation, DriverOutcome};
use crate::worker::{ContextState, WorkerState};

mod poll_wake;
mod primary;
mod secondary;

/// Limits each driver dispatch pass to keep worker control responsive under load.
///
/// The value is an unmeasured balance between dispatch throughput and executor
/// responsiveness. Primary polling and pending storage also use this budget
/// because the Windows implementation of `mio::Poll::poll` clears the full
/// `Events` buffer on each poll.
/// Matching the buffer to the dispatch limit avoids clearing unused slots when
/// a sparse wake interrupts a primary worker.
const COMPLETION_BUDGET: usize = 256;

/// Sizes the native poll and event queue used by the secondary helper thread.
///
/// This unmeasured throughput value lets the dedicated helper amortize native
/// poll calls and cross-thread queue transfers across readiness bursts.
const EVENT_CAPACITY: usize = 1_024;

/// Bounds how long secondary shutdown waits for its helper to finish.
///
/// This unmeasured value allows ordinary scheduler delay before returning a
/// timeout, while avoiding an unbounded join during shutdown.
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(1);

/// A Mio poll driver for one Arty worker.
///
/// Arty advances this driver as part of the worker lifecycle. The driver
/// observes readiness and reports fatal driver failures to Arty.
///
/// Shutdown closes readiness and fresh source access for live registrations.
/// Their owners retain the registered sources.
pub struct MioDriver {
    /// Active driver state until Arty calls the consuming shutdown operation.
    inner: Option<DriverInner>,
}

// Driver state is either present or consumed before shutdown. Its lock-backed
// state keeps valid transitions even when a waker callback unwinds after unlock.
impl std::panic::UnwindSafe for MioDriver {}
impl std::panic::RefUnwindSafe for MioDriver {}

impl fmt::Debug for MioDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MioDriver")
            .field("active", &self.inner.is_some())
            .finish_non_exhaustive()
    }
}

impl MioDriver {
    pub(crate) fn new(state: Arc<ContextState>, options: &DriverOptions) -> Result<(Self, Arc<WorkerState>), DriverError> {
        if options.thread().id() != thread::current().id() {
            return Err(DriverError::from_source(WrongDriverThread::new()));
        }

        let owner_waker = options.owner_waker().clone();
        let (mode, poll_waker, registry) = match options.role() {
            DriverRole::Primary => {
                // #[gamma::skip(try.propagate_to_unwrap, reason = "The operating system controls Poll construction failure and provides no deterministic fault injection.")]
                let poll = new_poll().map_err(DriverError::from_source)?;
                // #[gamma::skip(try.propagate_to_unwrap, reason = "The operating system controls native waker construction failure and provides no deterministic fault injection.")]
                let (poll_waker, _shutdown_waker) = PollWake::new_shared(poll.registry()).map_err(DriverError::from_source)?;
                let poll_waker = StdArc::new(poll_waker);
                // #[gamma::skip(try.propagate_to_unwrap, reason = "Cloning a Mio registry can fail only while the operating system duplicates its handle.")]
                let registry = clone_registry(poll.registry()).map_err(DriverError::from_source)?;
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

    fn inner(&self) -> &DriverInner {
        self.inner
            .as_ref()
            .expect("Driver::shutdown consumes the Mio driver before its inner state is removed")
    }

    fn inner_mut(&mut self) -> &mut DriverInner {
        self.inner
            .as_mut()
            .expect("Driver::shutdown consumes the Mio driver before its inner state is removed")
    }
}

/// Creates a poll endpoint; operating systems do not expose deterministic construction failures.
#[cfg_attr(coverage_nightly, coverage(off))]
fn new_poll() -> io::Result<Poll> {
    Poll::new()
}

/// Clones a poll registry; the operating system can fail only while duplicating its native handle.
#[cfg_attr(coverage_nightly, coverage(off))]
fn clone_registry(registry: &mio::Registry) -> io::Result<mio::Registry> {
    registry.try_clone()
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
            let _ = inner.shutdown();
        }
    }
}

/// Coordinates one worker's driver mode, shared state, and shutdown reporting.
struct DriverInner {
    /// Context state used to remove this driver during shutdown.
    context: Arc<ContextState>,
    /// Worker-owned registration and failure state shared with registrations.
    worker: Arc<WorkerState>,
    /// Waker that interrupts a waiting primary or secondary poller.
    poll_waker: StdArc<PollWake>,
    /// Active poll strategy selected from the Arty driver role.
    mode: DriverMode,
    /// Arty role used to classify driver telemetry.
    role: DriverRole,
    /// Worker thread represented in driver telemetry.
    thread_id: thread::ThreadId,
    /// Prevents duplicate cycle or shutdown failure events.
    failure_reported: bool,
}

impl DriverInner {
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
        worker.close_registrations();
        // #[gamma::skip(stmt.delete_call, reason = "Dropping the cleanup guard immediately after this call performs the same idempotent cleanup.")]
        cleanup.finish();
        drop(cleanup);
        let result = match mode {
            DriverMode::Primary(driver) => {
                let control_error = worker.take_failure().map(DriverShutdownError::from);
                drop(driver);
                match control_error {
                    Some(error) => Err(error),
                    None => Ok(()),
                }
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

/// Selects the poll strategy that satisfies an Arty driver role.
enum DriverMode {
    /// Polls Mio directly from the Arty worker cycle.
    Primary(PrimaryDriver),
    /// Polls Mio on a helper thread and transfers events to the worker.
    Secondary(SecondaryDriver),
}

/// Deactivates a poll waker when shutdown unwinds through user waker callbacks.
struct PollWakeDeactivation<'a>(&'a PollWake);

impl Drop for PollWakeDeactivation<'_> {
    fn drop(&mut self) {
        self.0.deactivate();
    }
}

/// Stops secondary polling and deactivates the poll waker during shutdown.
struct ShutdownCleanup<'a> {
    /// Driver mode used to decide whether a helper thread needs a stop signal.
    mode: &'a DriverMode,
    /// Poll waker shared with Arty and the native Mio poller.
    poll_waker: &'a PollWake,
    /// Whether cleanup still has to run.
    active: bool,
}

impl<'a> ShutdownCleanup<'a> {
    fn new(mode: &'a DriverMode, poll_waker: &'a PollWake) -> Self {
        Self {
            mode,
            poll_waker,
            active: true,
        }
    }

    fn finish(&mut self) {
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

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
