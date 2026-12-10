// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};

use mio::event::Source;
use mio::{Interest, Token};
use performables::arc::Arc;
use performables::sync::mutex::Mutex;

use crate::error::{
    ClosedRegistration, DriverClosedDuringRegistration, RegisterError, RegistrationClosed, SourceRegistrationFailed, WorkerFailure,
};
use crate::telemetry::SourceOperation;
use crate::worker::WorkerState;

/// Maps Mio event readiness to independent read and write signal bits.
///
/// The source signals come from `mio::event::Event` methods: `is_readable`,
/// `is_writable`, `is_error`, `is_read_closed`, `is_write_closed`, `is_priority`,
/// `is_aio`, and `is_lio`. The signal masks select which event methods wake
/// each readiness direction.
const READABLE: u8 = 1 << 0;
const WRITABLE: u8 = 1 << 1;
const ERROR: u8 = 1 << 2;
const READ_CLOSED: u8 = 1 << 3;
const WRITE_CLOSED: u8 = 1 << 4;
const PRIORITY: u8 = 1 << 5;
const AIO: u8 = 1 << 6;
const LIO: u8 = 1 << 7;

const READ_SIGNALS: u8 = READABLE | ERROR | READ_CLOSED | WRITE_CLOSED | PRIORITY | AIO | LIO;
const WRITE_SIGNALS: u8 = WRITABLE | ERROR | READ_CLOSED | WRITE_CLOSED | AIO | LIO;

/// Marks a native deregistration operation as finished when control leaves a scope.
struct RegistryOperation<'a>(&'a WorkerState);

impl Drop for RegistryOperation<'_> {
    // #[gamma::skip(fn_value.unit, stmt.delete_call, tag = "timeout", reason = "Leaking the active registry operation prevents shutdown from observing an idle registry.")]
    fn drop(&mut self) {
        self.0.finish_registry_operation();
    }
}

/// Marks a native registration operation and its provisional map entry for rollback.
struct RegistrationRollback<'a> {
    /// Worker that owns the provisional map entry.
    worker: &'a WorkerState,
    /// Token reserved for the provisional map entry.
    token: Token,
    /// Exact entry identity to remove if registration does not commit.
    entry: &'a Arc<RegistrationEntry>,
    /// Selects whether unwinding still must roll the registration back.
    armed: bool,
}

impl RegistrationRollback<'_> {
    fn commit(&mut self) {
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Skipping the permit release leaves shutdown waiting on a completed registration.")]
        self.worker.commit_registration();
        self.armed = false;
    }
}

impl Drop for RegistrationRollback<'_> {
    // #[gamma::skip(fn_value.unit, cond.always_false, tag = "timeout", reason = "Skipping rollback or closure leaks an active registration operation and blocks shutdown.")]
    fn drop(&mut self) {
        if self.armed {
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Skipping rollback leaves the provisional map entry active and blocks shutdown.")]
            self.worker.rollback_registration(self.token, self.entry);
            // #[gamma::skip(stmt.delete_call, reason = "A failed registration never escapes to a caller, so closing its private readiness entry has no additional observable effect after rollback removes it.")]
            self.entry.close();
        }
    }
}

/// Closes one registration even when source deregistration or telemetry panics.
struct CloseRegistration<'a>(&'a RegistrationEntry);

impl Drop for CloseRegistration<'_> {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Wakes the worker after its first retained failure leaves an operation.
struct WakeOwner<'a>(&'a WorkerState);

impl Drop for WakeOwner<'_> {
    // #[gamma::skip(fn_value.unit, stmt.delete_call, tag = "timeout", reason = "Dropping the wake can leave the owner waiting forever for a retained driver failure.")]
    fn drop(&mut self) {
        self.0.wake_owner();
    }
}

/// Describes the waiter update after the second readiness-state lock.
enum WaiterUpdate {
    /// A readiness signal became available while a replacement waker was cloned.
    Ready(Waker),
    /// Shutdown closed the registration while a replacement waker was cloned.
    Closed(Waker),
    /// The caller already owns the stored waiter, so the clone remains unused.
    Unchanged(Waker),
    /// The replacement was installed and displaced an earlier waiter.
    Replaced(Option<Waker>),
}

/// Stores readiness, waiters, and closure state for one registered source.
pub(crate) struct RegistrationEntry {
    /// Readiness and waiter state updated from worker event delivery and task polls.
    inner: Mutex<RegistrationInner>,
    /// Fast closure flag used by source access before it locks detailed state.
    closed: AtomicBool,
}

impl Default for RegistrationEntry {
    fn default() -> Self {
        Self {
            inner: Mutex::new(RegistrationInner::default()),
            closed: AtomicBool::new(false),
        }
    }
}

impl RegistrationEntry {
    pub(crate) fn notify(&self, event: &mio::event::Event) {
        self.notify_signals(event_signals(event));
    }

    fn notify_signals(&self, signals: u8) {
        let (read_waiter, write_waiter) = {
            let mut inner = self.inner.lock();
            if inner.closed {
                return;
            }
            let wake_read = signals & READ_SIGNALS != 0;
            let wake_write = signals & WRITE_SIGNALS != 0;
            if wake_read {
                inner.read_ready = true;
            }
            if wake_write {
                inner.write_ready = true;
            }
            (
                wake_read.then(|| inner.read_waiter.take()).flatten(),
                wake_write.then(|| inner.write_waiter.take()).flatten(),
            )
        };
        if let Some(waiter) = read_waiter {
            waiter.wake();
        }
        if let Some(waiter) = write_waiter {
            waiter.wake();
        }
    }

    pub(crate) fn close(&self) {
        let (read_waiter, write_waiter) = self.close_and_take_waiters();
        if let Some(waiter) = read_waiter {
            waiter.wake();
        }
        if let Some(waiter) = write_waiter {
            waiter.wake();
        }
    }

    pub(crate) fn close_and_take_waiters(&self) -> (Option<Waker>, Option<Waker>) {
        self.closed.store(true, Ordering::Release);
        let mut inner = self.inner.lock();
        inner.closed = true;
        (inner.read_waiter.take(), inner.write_waiter.take())
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub(crate) fn poll_read(&self, waker: &Waker) -> Poll<Result<(), RegistrationClosed>> {
        let replace = {
            let mut inner = self.inner.lock();
            if std::mem::take(&mut inner.read_ready) {
                return Poll::Ready(Ok(()));
            }
            // #[gamma::skip(cond.always_false, reason = "The second lock rechecks closure after cloning, so skipping this earlier fast check produces the same poll result.")]
            if inner.closed {
                return Poll::Ready(Err(ClosedRegistration::new().into()));
            }
            inner.read_waiter.as_ref().is_none_or(|waiter| !waiter.will_wake(waker))
        };
        // #[gamma::skip(cond.always_false, reason = "Re-cloning and replacing an equivalent waiter still returns Pending and remains within the documented waiter-replacement contract.")]
        if !replace {
            return Poll::Pending;
        }

        let replacement = waker.clone();
        let update = {
            let mut inner = self.inner.lock();
            if std::mem::take(&mut inner.read_ready) {
                WaiterUpdate::Ready(replacement)
            } else if inner.closed {
                WaiterUpdate::Closed(replacement)
            // #[gamma::skip(cond.always_false, reason = "Replacing an equivalent read waiter is permitted and preserves the returned Pending result.")]
            } else if inner.read_waiter.as_ref().is_some_and(|waiter| waiter.will_wake(waker)) {
                WaiterUpdate::Unchanged(replacement)
            } else {
                WaiterUpdate::Replaced(inner.read_waiter.replace(replacement))
            }
        };
        match update {
            WaiterUpdate::Ready(unused) => {
                drop(unused);
                Poll::Ready(Ok(()))
            }
            WaiterUpdate::Unchanged(unused) => {
                drop(unused);
                Poll::Pending
            }
            WaiterUpdate::Closed(unused) => {
                drop(unused);
                Poll::Ready(Err(ClosedRegistration::new().into()))
            }
            WaiterUpdate::Replaced(displaced) => {
                drop(displaced);
                Poll::Pending
            }
        }
    }

    pub(crate) fn poll_write(&self, waker: &Waker) -> Poll<Result<(), RegistrationClosed>> {
        let replace = {
            let mut inner = self.inner.lock();
            // #[gamma::skip(cond.always_false, reason = "The second lock consumes the signal and returns Ready after cloning, so skipping the earlier fast check preserves the poll result.")]
            if std::mem::take(&mut inner.write_ready) {
                return Poll::Ready(Ok(()));
            }
            // #[gamma::skip(cond.always_false, reason = "The second lock rechecks closure after cloning, so skipping this earlier fast check produces the same poll result.")]
            if inner.closed {
                return Poll::Ready(Err(ClosedRegistration::new().into()));
            }
            inner.write_waiter.as_ref().is_none_or(|waiter| !waiter.will_wake(waker))
        };
        // #[gamma::skip(cond.always_false, reason = "Re-cloning and replacing an equivalent waiter still returns Pending and remains within the documented waiter-replacement contract.")]
        if !replace {
            return Poll::Pending;
        }

        let replacement = waker.clone();
        let update = {
            let mut inner = self.inner.lock();
            if std::mem::take(&mut inner.write_ready) {
                WaiterUpdate::Ready(replacement)
            } else if inner.closed {
                WaiterUpdate::Closed(replacement)
            // #[gamma::skip(cond.always_false, reason = "Replacing an equivalent write waiter is permitted and preserves the returned Pending result.")]
            } else if inner.write_waiter.as_ref().is_some_and(|waiter| waiter.will_wake(waker)) {
                WaiterUpdate::Unchanged(replacement)
            } else {
                WaiterUpdate::Replaced(inner.write_waiter.replace(replacement))
            }
        };
        match update {
            WaiterUpdate::Ready(unused) => {
                drop(unused);
                Poll::Ready(Ok(()))
            }
            WaiterUpdate::Unchanged(unused) => {
                drop(unused);
                Poll::Pending
            }
            WaiterUpdate::Closed(unused) => {
                drop(unused);
                Poll::Ready(Err(ClosedRegistration::new().into()))
            }
            WaiterUpdate::Replaced(displaced) => {
                drop(displaced);
                Poll::Pending
            }
        }
    }
}

#[derive(Default)]
/// Readiness state protected by a registration entry's mutex.
struct RegistrationInner {
    /// One coalesced read-ready signal waiting to be consumed.
    read_ready: bool,
    /// One coalesced write-ready signal waiting to be consumed.
    write_ready: bool,
    /// Most recent task waiting for read readiness.
    read_waiter: Option<Waker>,
    /// Most recent task waiting for write readiness.
    write_waiter: Option<Waker>,
    /// Terminal closure state observed by readiness polls.
    closed: bool,
}

/// Owns one Mio source and observes its readiness on one driver.
///
/// Use at most one pending waiter for each readiness direction. Read and write
/// waiters can remain pending independently.
///
/// The owner accesses the source through ordinary Rust references. Driver
/// shutdown closes future source access and readiness waiting, but this value
/// retains ownership of the source until it drops.
pub struct Registered<S>
where
    S: Source + Send + 'static,
{
    /// Source owned and directly accessed by the registration owner.
    source: S,
    /// Worker state that owns registration metadata for this source.
    worker: Arc<WorkerState>,
    /// Token that maps native events back to this registration.
    token: Token,
    /// Shared readiness state retained by the event dispatcher.
    entry: Arc<RegistrationEntry>,
}

// Registration lock transitions complete before user wakers run. The
// registration remains either open or closed after unwinding; the source keeps
// the unwind-safety contract selected by its owner.
impl<S> std::panic::UnwindSafe for Registered<S> where S: Source + Send + std::panic::UnwindSafe + 'static {}

impl<S> std::panic::RefUnwindSafe for Registered<S> where S: Source + Send + std::panic::RefUnwindSafe + 'static {}

impl<S> fmt::Debug for Registered<S>
where
    S: Source + Send + fmt::Debug + 'static,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registered").field("token", &self.token).finish_non_exhaustive()
    }
}

impl<S> Registered<S>
where
    S: Source + Send + 'static,
{
    fn new(source: S, worker: Arc<WorkerState>, token: Token, entry: Arc<RegistrationEntry>) -> Self {
        Self {
            source,
            worker,
            token,
            entry,
        }
    }

    /// Returns the Mio token assigned to this source.
    #[must_use]
    pub const fn token(&self) -> Token {
        self.token
    }

    /// Returns a shared reference to the source while the driver is open.
    ///
    /// A source reference that was returned before shutdown can remain in use
    /// after shutdown starts.
    ///
    /// # Errors
    ///
    /// Returns [`RegistrationClosed`] if the driver is closed.
    pub fn source(&self) -> Result<&S, RegistrationClosed> {
        if self.entry.is_closed() {
            Err(ClosedRegistration::new().into())
        } else {
            Ok(&self.source)
        }
    }

    /// Returns an exclusive reference to the source while the driver is open.
    ///
    /// Read or write until the operation returns
    /// [`WouldBlock`](std::io::ErrorKind::WouldBlock). Then wait for new readiness.
    ///
    /// A source operation that starts before driver shutdown can finish after
    /// shutdown starts. The driver never accesses or drops the source.
    ///
    /// # Errors
    ///
    /// Returns [`RegistrationClosed`] if the driver is closed.
    pub fn source_mut(&mut self) -> Result<&mut S, RegistrationClosed> {
        if self.entry.is_closed() {
            Err(ClosedRegistration::new().into())
        } else {
            Ok(&mut self.source)
        }
    }

    /// Polls for read readiness or driver shutdown.
    ///
    /// Call this method only after a read operation returns
    /// [`WouldBlock`](std::io::ErrorKind::WouldBlock). A readiness signal is a hint
    /// and can be spurious. This method consumes at most one recorded read
    /// signal for this registration.
    ///
    /// A successful poll does not guarantee that a later `source` or
    /// `source_mut` call will succeed. Repeated polls can replace the pending
    /// read waiter, but a read waiter does not replace a write waiter.
    ///
    /// # Errors
    ///
    /// Returns [`RegistrationClosed`] when the driver is closed and no
    /// previously recorded read signal remains.
    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "the poll API follows Future::poll and accepts the caller's task context"
    )]
    pub fn poll_read_ready(&self, context: &mut Context<'_>) -> Poll<Result<(), RegistrationClosed>> {
        self.entry.poll_read(context.waker())
    }

    /// Polls for write readiness or driver shutdown.
    ///
    /// Call this method only after a write operation returns
    /// [`WouldBlock`](std::io::ErrorKind::WouldBlock). A readiness signal is a hint
    /// and can be spurious. This method consumes at most one recorded write
    /// signal for this registration.
    ///
    /// A successful poll does not guarantee that a later `source` or
    /// `source_mut` call will succeed. Repeated polls can replace the pending
    /// write waiter, but a write waiter does not replace a read waiter.
    ///
    /// # Errors
    ///
    /// Returns [`RegistrationClosed`] when the driver is closed and no
    /// previously recorded write signal remains.
    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "the poll API follows Future::poll and accepts the caller's task context"
    )]
    pub fn poll_write_ready(&self, context: &mut Context<'_>) -> Poll<Result<(), RegistrationClosed>> {
        self.entry.poll_write(context.waker())
    }
}

fn event_signals(event: &mio::event::Event) -> u8 {
    readiness_signals(
        event.is_readable(),
        event.is_writable(),
        // #[gamma::skip(bool_expr.negate, reason = "Mio error readiness cannot be synthesized through a portable deterministic event source.")]
        event.is_error(),
        // #[gamma::skip(bool_expr.negate, reason = "Mio read-closed readiness cannot be synthesized through a portable deterministic event source.")]
        event.is_read_closed(),
        // #[gamma::skip(bool_expr.negate, reason = "Mio write-closed readiness cannot be synthesized through a portable deterministic event source.")]
        event.is_write_closed(),
        // #[gamma::skip(bool_expr.negate, reason = "Mio priority readiness cannot be synthesized through a portable deterministic event source.")]
        event.is_priority(),
        // #[gamma::skip(bool_expr.negate, reason = "Mio AIO readiness cannot be synthesized through a portable deterministic event source.")]
        event.is_aio(),
        // #[gamma::skip(bool_expr.negate, reason = "Mio LIO readiness cannot be synthesized through a portable deterministic event source.")]
        event.is_lio(),
    )
}

/// Converts each Mio readiness predicate to the registration's independent signal bit.
#[expect(
    clippy::too_many_arguments,
    reason = "the parameters mirror Mio's independent event predicates one for one"
)]
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "the parameters mirror Mio's independent boolean event predicates one for one"
)]
fn readiness_signals(
    readable: bool,
    writable: bool,
    error: bool,
    read_closed: bool,
    write_closed: bool,
    priority: bool,
    aio: bool,
    lio: bool,
) -> u8 {
    (if readable { READABLE } else { 0 })
        | (if writable { WRITABLE } else { 0 })
        | (if error { ERROR } else { 0 })
        | (if read_closed { READ_CLOSED } else { 0 })
        | (if write_closed { WRITE_CLOSED } else { 0 })
        | (if priority { PRIORITY } else { 0 })
        | (if aio { AIO } else { 0 })
        | (if lio { LIO } else { 0 })
}

impl<S> Drop for Registered<S>
where
    S: Source + Send + 'static,
{
    fn drop(&mut self) {
        let close = CloseRegistration(&self.entry);
        if !self.worker.begin_deregistration(self.token, &self.entry) {
            return;
        }
        let operation = RegistryOperation(&self.worker);
        let failure = if let Err(error) = self.worker.registry().deregister(&mut self.source) {
            let failure = WorkerFailure::from(error);
            let first = self.worker.record_failure(failure.clone());
            Some((failure, first))
        } else {
            None
        };
        drop(operation);

        let _wake_owner = failure.as_ref().and_then(|(_, first)| first.then(|| WakeOwner(&self.worker)));
        if let Some((failure, _)) = &failure {
            self.worker.report_source_failure(SourceOperation::Deregistration, failure);
        }
        drop(close);
    }
}

pub(crate) fn register<S>(mut source: S, interest: Interest, worker: Arc<WorkerState>) -> Result<Registered<S>, RegisterError>
where
    S: Source + Send + 'static,
{
    let token = worker.allocate_token().map_err(|error| {
        let error = RegisterError::from(error);
        worker.report_source_failure(SourceOperation::Registration, &error);
        error
    })?;
    let entry = Arc::new(RegistrationEntry::default());
    worker.begin_registration(token, Arc::clone(&entry)).map_err(|error| {
        let error = RegisterError::from(error);
        worker.report_source_failure(SourceOperation::Registration, &error);
        error
    })?;
    let mut rollback = RegistrationRollback {
        worker: &worker,
        token,
        entry: &entry,
        // #[gamma::skip(literal.bool_flip, tag = "timeout", reason = "Treating a new registration transaction as committed can skip rollback during registration failure.")]
        armed: true,
    };
    if let Err(error) = worker.registry().register(&mut source, token, interest) {
        drop(rollback);
        let error = RegisterError::from(SourceRegistrationFailed::from(error));
        worker.report_source_failure(SourceOperation::Registration, &error);
        return Err(error);
    }

    // #[gamma::skip(literal.bool_flip, tag = "timeout", reason = "Reporting a successful native registration as unsuccessful can make the registration rollback path block shutdown.")]
    if !worker.finish_registration(token, &entry, true) {
        let failure = if let Err(error) = worker.registry().deregister(&mut source) {
            let failure = WorkerFailure::from(error);
            let first = worker.record_failure(failure.clone());
            Some((failure, first))
        } else {
            None
        };
        let _wake_owner = failure.as_ref().and_then(|(_, first)| first.then(|| WakeOwner(&worker)));
        drop(rollback);

        if let Some((failure, _)) = &failure {
            worker.report_source_failure(SourceOperation::Deregistration, failure);
        }
        let error = RegisterError::from(DriverClosedDuringRegistration::new());
        worker.report_source_failure(SourceOperation::Registration, &error);
        return Err(error);
    }
    rollback.commit();
    drop(rollback);
    Ok(Registered::new(source, worker, token, entry))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex as StdMutex, mpsc};
    use std::task::{RawWaker, RawWakerVTable, Wake, Waker};

    use mio::event::Source;
    use mio::{Interest, Poll, Registry, Token};
    use observed_testing::{MockProcessor, TEST_ID, test_emitter};
    use performables::arc::Arc;

    use super::{
        AIO, ERROR, LIO, PRIORITY, READ_CLOSED, READ_SIGNALS, READABLE, RegistrationEntry, WRITABLE, WRITE_CLOSED, WRITE_SIGNALS,
        readiness_signals, register,
    };
    use crate::worker::WorkerState;

    #[test]
    fn mio_signals_map_to_the_expected_directions() {
        for (signal, read, write) in [
            (READABLE, true, false),
            (WRITABLE, false, true),
            (ERROR, true, true),
            (READ_CLOSED, true, true),
            (WRITE_CLOSED, true, true),
            (PRIORITY, true, false),
            (AIO, true, true),
            (LIO, true, true),
        ] {
            assert_eq!(signal & READ_SIGNALS != 0, read);
            assert_eq!(signal & WRITE_SIGNALS != 0, write);
        }
        for (signals, expected) in [
            ((true, false, false, false, false, false, false, false), READABLE),
            ((false, true, false, false, false, false, false, false), WRITABLE),
            ((false, false, true, false, false, false, false, false), ERROR),
            ((false, false, false, true, false, false, false, false), READ_CLOSED),
            ((false, false, false, false, true, false, false, false), WRITE_CLOSED),
            ((false, false, false, false, false, true, false, false), PRIORITY),
            ((false, false, false, false, false, false, true, false), AIO),
            ((false, false, false, false, false, false, false, true), LIO),
        ] {
            assert_eq!(
                readiness_signals(
                    signals.0, signals.1, signals.2, signals.3, signals.4, signals.5, signals.6, signals.7
                ),
                expected
            );
        }
    }

    #[test]
    fn a_shared_signal_sets_both_bits_and_each_poll_takes_only_its_bit() {
        let state = RegistrationEntry::default();
        state.notify_signals(ERROR);

        assert!(matches!(state.poll_read(Waker::noop()), std::task::Poll::Ready(Ok(()))));
        assert!(state.poll_read(Waker::noop()).is_pending());
        assert!(matches!(state.poll_write(Waker::noop()), std::task::Poll::Ready(Ok(()))));
        assert!(state.poll_write(Waker::noop()).is_pending());
    }

    #[test]
    fn repeated_signals_coalesce_into_one_pending_bit() {
        let state = RegistrationEntry::default();
        state.notify_signals(READABLE);
        state.notify_signals(READABLE);

        assert!(matches!(state.poll_read(Waker::noop()), std::task::Poll::Ready(Ok(()))));
        assert!(state.poll_read(Waker::noop()).is_pending());
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn token_exhaustion_reports_registration_failure_without_registering() {
        let (sink, processor) = test_emitter(TEST_ID);
        let poll = Poll::new().unwrap();
        let worker = Arc::new(WorkerState::new(
            std::thread::current().id(),
            poll.registry().try_clone().unwrap(),
            Waker::noop().clone(),
            sink,
        ));
        worker.exhaust_token_space();

        let error = register(PanickingDeregisterSource, Interest::READABLE, worker).err().unwrap();
        assert!(error.to_string().starts_with("the Arty Mio token space is exhausted"));
        assert_source_failure(&processor, "registration");
    }

    #[test]
    fn readable_and_writable_waiters_are_independent() {
        let state = RegistrationEntry::default();
        let read = std::sync::Arc::new(WakeCount::default());
        let write = std::sync::Arc::new(WakeCount::default());
        let read_waker = Waker::from(std::sync::Arc::clone(&read));
        let write_waker = Waker::from(std::sync::Arc::clone(&write));

        assert!(state.poll_read(&read_waker).is_pending());
        assert!(state.poll_write(&write_waker).is_pending());
        state.notify_signals(READABLE);

        assert_eq!((read.count(), write.count()), (1, 0));
        assert!(matches!(state.poll_read(Waker::noop()), std::task::Poll::Ready(Ok(()))));
        assert!(state.poll_write(&write_waker).is_pending());
        assert!(state.poll_read(&read_waker).is_pending());

        state.notify_signals(WRITABLE);
        assert_eq!((read.count(), write.count()), (1, 1));
        assert!(matches!(state.poll_write(Waker::noop()), std::task::Poll::Ready(Ok(()))));
    }

    #[test]
    fn writable_signal_does_not_wake_a_read_waiter() {
        let state = RegistrationEntry::default();
        let read = std::sync::Arc::new(WakeCount::default());
        let write = std::sync::Arc::new(WakeCount::default());
        assert!(state.poll_read(&Waker::from(std::sync::Arc::clone(&read))).is_pending());
        assert!(state.poll_write(&Waker::from(std::sync::Arc::clone(&write))).is_pending());

        state.notify_signals(WRITABLE);

        assert_eq!((read.count(), write.count()), (0, 1));
        assert!(state.poll_read(Waker::noop()).is_pending());
    }

    #[test]
    fn close_wakes_both_waiters_and_makes_later_signals_inert() {
        let state = RegistrationEntry::default();
        let read = std::sync::Arc::new(WakeCount::default());
        let write = std::sync::Arc::new(WakeCount::default());
        assert!(state.poll_read(&Waker::from(std::sync::Arc::clone(&read))).is_pending());
        assert!(state.poll_write(&Waker::from(std::sync::Arc::clone(&write))).is_pending());

        state.close();
        state.notify_signals(READABLE | WRITABLE);

        assert_eq!((read.count(), write.count()), (1, 1));
        assert!(matches!(state.poll_read(Waker::noop()), std::task::Poll::Ready(Err(_))));
        assert!(matches!(state.poll_write(Waker::noop()), std::task::Poll::Ready(Err(_))));
    }

    #[test]
    fn polling_with_the_same_waker_keeps_it_unchanged() {
        let state = RegistrationEntry::default();
        let read = Waker::from(std::sync::Arc::new(WakeCount::default()));
        let write = Waker::from(std::sync::Arc::new(WakeCount::default()));

        assert!(state.poll_read(&read).is_pending());
        assert!(state.poll_read(&read).is_pending());
        assert!(state.poll_write(&write).is_pending());
        assert!(state.poll_write(&write).is_pending());
    }

    #[test]
    fn polling_for_write_with_a_different_waker_replaces_the_waiter() {
        let state = RegistrationEntry::default();
        let first = std::sync::Arc::new(WakeCount::default());
        let second = std::sync::Arc::new(WakeCount::default());

        assert!(state.poll_write(&Waker::from(std::sync::Arc::clone(&first))).is_pending());
        assert!(state.poll_write(&Waker::from(std::sync::Arc::clone(&second))).is_pending());
        state.notify_signals(WRITABLE);

        assert_eq!((first.count(), second.count()), (0, 1));
    }

    #[test]
    fn poll_rechecks_readiness_after_cloning_replacement_waker() {
        for direction in [READABLE, WRITABLE] {
            let state = std::sync::Arc::new(RegistrationEntry::default());
            let waker = clone_hook_waker({
                let state = std::sync::Arc::clone(&state);
                move |_| state.notify_signals(direction)
            });

            let result = if direction == READABLE {
                state.poll_read(&waker)
            } else {
                state.poll_write(&waker)
            };
            assert!(matches!(result, std::task::Poll::Ready(Ok(()))));
        }
    }

    #[test]
    fn poll_rechecks_closure_after_cloning_replacement_waker() {
        for read in [true, false] {
            let state = std::sync::Arc::new(RegistrationEntry::default());
            let waker = clone_hook_waker({
                let state = std::sync::Arc::clone(&state);
                move |_| state.close()
            });

            let result = if read { state.poll_read(&waker) } else { state.poll_write(&waker) };
            assert!(matches!(result, std::task::Poll::Ready(Err(_))));
        }
    }

    #[test]
    fn poll_rechecks_an_unchanged_waiter_after_cloning() {
        for read in [true, false] {
            let state = std::sync::Arc::new(RegistrationEntry::default());
            let waker = clone_hook_waker({
                let state = std::sync::Arc::clone(&state);
                move |hook: &std::sync::Arc<CloneHook>| {
                    let installed = std::sync::Arc::clone(hook).into_waker();
                    if read {
                        assert!(state.poll_read(&installed).is_pending());
                    } else {
                        assert!(state.poll_write(&installed).is_pending());
                    }
                }
            });

            let result = if read { state.poll_read(&waker) } else { state.poll_write(&waker) };
            assert!(result.is_pending());
        }
    }

    #[test]
    fn poll_replaces_a_waiter_installed_while_cloning() {
        for read in [true, false] {
            let state = std::sync::Arc::new(RegistrationEntry::default());
            let displaced = std::sync::Arc::new(WakeCount::default());
            let displaced_waker = Waker::from(std::sync::Arc::clone(&displaced));
            let waker = clone_hook_waker({
                let state = std::sync::Arc::clone(&state);
                move |_| {
                    if read {
                        assert!(state.poll_read(&displaced_waker).is_pending());
                    } else {
                        assert!(state.poll_write(&displaced_waker).is_pending());
                    }
                }
            });

            let result = if read { state.poll_read(&waker) } else { state.poll_write(&waker) };
            assert!(result.is_pending());
            state.notify_signals(if read { READABLE } else { WRITABLE });
            assert_eq!(displaced.count(), 0);
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn panicking_deregistration_still_closes_the_registration() {
        let poll = Poll::new().unwrap();
        let worker = Arc::new(WorkerState::new(
            std::thread::current().id(),
            poll.registry().try_clone().unwrap(),
            Waker::noop().clone(),
            observed::Sink::noop(),
        ));
        let token = worker.allocate_token().unwrap();
        let entry = Arc::new(RegistrationEntry::default());
        worker.begin_registration(token, Arc::clone(&entry)).unwrap();
        assert!(worker.finish_registration(token, &entry, true));
        worker.commit_registration();
        let registration = super::Registered::new(PanickingDeregisterSource, worker, token, Arc::clone(&entry));

        assert!(catch_unwind(AssertUnwindSafe(|| drop(registration))).is_err());
        assert!(matches!(entry.poll_read(Waker::noop()), std::task::Poll::Ready(Err(_))));
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn shutdown_wins_against_an_in_flight_registration() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (deregister_tx, deregister_rx) = mpsc::channel();
        let poll = Poll::new().unwrap();
        let worker = Arc::new(WorkerState::new(
            std::thread::current().id(),
            poll.registry().try_clone().unwrap(),
            Waker::noop().clone(),
            observed::Sink::noop(),
        ));
        let registration_worker = Arc::clone(&worker);
        let registration_thread = std::thread::spawn(move || {
            register(
                BlockingSource {
                    entered_tx,
                    release_rx,
                    deregister_tx,
                    fail_deregister: false,
                },
                Interest::READABLE,
                registration_worker,
            )
        });
        let registration_thread_id = registration_thread.thread().id();

        entered_rx.recv().unwrap();
        let shutdown_worker = Arc::clone(&worker);
        let shutdown_thread = std::thread::spawn(move || shutdown_worker.close_registrations());
        while !worker.registrations_are_closed() {
            std::thread::yield_now();
        }
        release_tx.send(()).unwrap();

        assert!(
            registration_thread
                .join()
                .unwrap()
                .err()
                .unwrap()
                .to_string()
                .starts_with("the Arty Mio driver closed while it registered the source")
        );
        shutdown_thread.join().unwrap();
        assert_eq!(deregister_rx.recv().unwrap(), registration_thread_id);
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn registration_closed_race_preserves_deregistration_failure() {
        let (sink, processor) = test_emitter(TEST_ID);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (deregister_tx, deregister_rx) = mpsc::channel();
        let poll = Poll::new().unwrap();
        let worker = Arc::new(WorkerState::new(
            std::thread::current().id(),
            poll.registry().try_clone().unwrap(),
            Waker::noop().clone(),
            sink,
        ));
        let registration_worker = Arc::clone(&worker);
        let registration_thread = std::thread::spawn(move || {
            register(
                BlockingSource {
                    entered_tx,
                    release_rx,
                    deregister_tx,
                    fail_deregister: true,
                },
                Interest::READABLE,
                registration_worker,
            )
        });
        let registration_thread_id = registration_thread.thread().id();
        entered_rx.recv().unwrap();
        let shutdown_worker = Arc::clone(&worker);
        let shutdown_thread = std::thread::spawn(move || shutdown_worker.close_registrations());
        while !worker.registrations_are_closed() {
            std::thread::yield_now();
        }
        release_tx.send(()).unwrap();

        assert!(registration_thread.join().unwrap().is_err());
        shutdown_thread.join().unwrap();
        assert_eq!(deregister_rx.recv().unwrap(), registration_thread_id);
        assert!(
            worker
                .take_failure()
                .unwrap()
                .to_string()
                .starts_with("scripted deregistration failure")
        );
        assert_source_failure(&processor, "registration");
        assert_source_failure(&processor, "deregistration");
    }

    fn assert_source_failure(processor: &MockProcessor, operation: &str) {
        let events = processor.events();
        let failures = events
            .iter()
            .filter(|event| event.name() == "arty.mio.source.operation_failed")
            .collect::<Vec<_>>();
        assert_eq!(
            failures
                .iter()
                .filter(|event| event
                    .dimensions()
                    .into_iter()
                    .any(|(name, value)| { name == "operation" && value == observed::Value::from(operation.to_owned()) }))
                .count(),
            1
        );
    }

    /// Scripted source that holds registration open until the shutdown race is established.
    struct BlockingSource {
        /// Signals when the native registration call starts.
        entered_tx: mpsc::Sender<()>,
        /// Keeps the registration call pending until the test releases it.
        release_rx: mpsc::Receiver<()>,
        /// Reports the thread that performs deregistration.
        deregister_tx: mpsc::Sender<std::thread::ThreadId>,
        /// Selects whether native deregistration reports a failure.
        fail_deregister: bool,
    }

    /// A source that panics during cleanup to exercise registration closure.
    struct PanickingDeregisterSource;

    #[derive(Default)]
    struct WakeCount(AtomicUsize);

    impl WakeCount {
        fn count(&self) -> usize {
            self.0.load(Ordering::Relaxed)
        }
    }

    impl Wake for WakeCount {
        fn wake(self: std::sync::Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }

        fn wake_by_ref(self: &std::sync::Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    struct CloneHook {
        action: StdMutex<Option<CloneHookAction>>,
    }

    type CloneHookAction = Box<dyn FnOnce(&std::sync::Arc<CloneHook>) + Send>;

    impl CloneHook {
        fn action(self: &std::sync::Arc<Self>) {
            let action = self.action.lock().unwrap().take();
            if let Some(action) = action {
                action(self);
            }
        }

        fn into_waker(self: std::sync::Arc<Self>) -> Waker {
            // `Arc::into_raw` transfers this strong reference to the raw waker.
            // Every vtable callback reconstructs exactly that ownership.
            let data = std::sync::Arc::into_raw(self).cast();
            // SAFETY: The raw data comes from `Arc::into_raw` and the vtable
            // preserves the one-owner-per-raw-waker contract.
            unsafe { Waker::from_raw(RawWaker::new(data, &CLONE_HOOK_VTABLE)) }
        }
    }

    fn clone_hook_waker(action: impl FnOnce(&std::sync::Arc<CloneHook>) + Send + 'static) -> Waker {
        std::sync::Arc::new(CloneHook {
            action: StdMutex::new(Some(Box::new(action))),
        })
        .into_waker()
    }

    unsafe fn clone_hook_clone(data: *const ()) -> RawWaker {
        // SAFETY: `data` was produced by `Arc::into_raw` and remains owned by
        // the original raw waker. `ManuallyDrop` preserves that ownership if
        // the callback panics.
        let hook = std::mem::ManuallyDrop::new(unsafe { std::sync::Arc::from_raw(data.cast::<CloneHook>()) });
        let clone = std::sync::Arc::clone(&hook);
        clone.action();
        RawWaker::new(std::sync::Arc::into_raw(clone).cast(), &CLONE_HOOK_VTABLE)
    }

    unsafe fn clone_hook_wake(data: *const ()) {
        // SAFETY: `data` owns the strong Arc retained for this wake callback.
        drop(unsafe { std::sync::Arc::from_raw(data.cast::<CloneHook>()) });
    }

    unsafe fn clone_hook_wake_by_ref(data: *const ()) {
        // SAFETY: `data` remains owned by the raw waker. `ManuallyDrop` avoids
        // decrementing that ownership if the callback panics.
        let hook = std::mem::ManuallyDrop::new(unsafe { std::sync::Arc::from_raw(data.cast::<CloneHook>()) });
        hook.action();
    }

    unsafe fn clone_hook_drop(data: *const ()) {
        // SAFETY: `data` owns the strong Arc retained for this raw waker.
        drop(unsafe { std::sync::Arc::from_raw(data.cast::<CloneHook>()) });
    }

    static CLONE_HOOK_VTABLE: RawWakerVTable =
        RawWakerVTable::new(clone_hook_clone, clone_hook_wake, clone_hook_wake_by_ref, clone_hook_drop);

    impl Source for PanickingDeregisterSource {
        fn register(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> std::io::Result<()> {
            Ok(())
        }

        fn reregister(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> std::io::Result<()> {
            Ok(())
        }

        fn deregister(&mut self, _registry: &Registry) -> std::io::Result<()> {
            panic!("scripted deregistration panic");
        }
    }

    impl Source for BlockingSource {
        fn register(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> std::io::Result<()> {
            self.entered_tx.send(()).unwrap();
            self.release_rx.recv().unwrap();
            Ok(())
        }

        fn reregister(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> std::io::Result<()> {
            Ok(())
        }

        fn deregister(&mut self, _registry: &Registry) -> std::io::Result<()> {
            self.deregister_tx.send(std::thread::current().id()).unwrap();
            if self.fail_deregister {
                Err(std::io::Error::other("scripted deregistration failure"))
            } else {
                Ok(())
            }
        }
    }
}
