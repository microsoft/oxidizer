// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};

use mio::event::Source;
use mio::{Interest, Token};
use performables::arc::Arc;
use performables::sync::mutex::Mutex;

use crate::error::{DriverClosedDuringRegistration, SourceDeregistrationFailed, SourceRegistrationFailed, WorkerFailure};
use crate::telemetry::SourceOperation;
use crate::worker::WorkerState;
use crate::{RegisterError, RegistrationClosed};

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

/// Owns one Mio source and observes its readiness on one driver.
///
/// Use at most one pending waiter for each readiness direction. Read and write
/// waiters can remain pending independently.
///
/// The owner accesses the source through ordinary Rust references. Driver
/// shutdown closes future source access and readiness waiting, but this value
/// retains ownership of the source until it drops.
///
/// Custom [`Source::register`] and [`Source::deregister`] callbacks must
/// finish without waiting for later work on the owning worker or for later
/// shutdown steps. This requirement includes rollback and drop-time
/// deregistration.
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

    /// Returns the token scoped to the owning Mio driver.
    ///
    /// This value identifies dispatch state within that driver. It is not a
    /// runtime-wide registration ID.
    #[must_use]
    #[inline]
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
            Err(RegistrationClosed::new())
        } else {
            Ok(&self.source)
        }
    }

    /// Returns an exclusive reference to the source while the driver is open.
    ///
    /// If a nonblocking read or write returns
    /// [`WouldBlock`](std::io::ErrorKind::WouldBlock), wait for readiness in
    /// that direction before retrying.
    ///
    /// A source operation that starts before driver shutdown can finish after
    /// shutdown starts. The driver never accesses or drops the source.
    ///
    /// The source remains the endpoint registered with Mio. Operate on that
    /// endpoint through this reference. Do not replace it. To change endpoints,
    /// drop this registration and register the new source separately.
    ///
    /// # Errors
    ///
    /// Returns [`RegistrationClosed`] if the driver is closed.
    pub fn source_mut(&mut self) -> Result<&mut S, RegistrationClosed> {
        if self.entry.is_closed() {
            Err(RegistrationClosed::new())
        } else {
            Ok(&mut self.source)
        }
    }

    /// Polls for read readiness or driver shutdown.
    ///
    /// After a read returns [`WouldBlock`](std::io::ErrorKind::WouldBlock), wait
    /// here before retrying. The source must have read interest to receive
    /// normal read readiness. A readiness signal is a hint and can be spurious.
    ///
    /// Notifications coalesce into one pending read signal. A successful poll
    /// consumes that signal, and later notifications can signal the same open
    /// registration again.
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
    #[inline]
    pub fn poll_read_ready(&self, context: &mut Context<'_>) -> Poll<Result<(), RegistrationClosed>> {
        self.entry.poll_read(context.waker())
    }

    /// Polls for write readiness or driver shutdown.
    ///
    /// After a write returns [`WouldBlock`](std::io::ErrorKind::WouldBlock),
    /// wait here before retrying. The source must have write interest to
    /// receive normal write readiness. A readiness signal is a hint and can be
    /// spurious.
    ///
    /// A caller that performs a nonblocking connection can wait for writable
    /// readiness before the first write. It must then check socket status to
    /// determine whether the connection succeeded or remains pending.
    ///
    /// Notifications coalesce into one pending write signal. A successful poll
    /// consumes that signal, and later notifications can signal the same open
    /// registration again.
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
    #[inline]
    pub fn poll_write_ready(&self, context: &mut Context<'_>) -> Poll<Result<(), RegistrationClosed>> {
        self.entry.poll_write(context.waker())
    }
}

impl<S> Drop for Registered<S>
where
    S: Source + Send + 'static,
{
    fn drop(&mut self) {
        let close = CloseRegistration(&self.entry);
        let Some(operation) = self.worker.begin_deregistration(self.token, &self.entry) else {
            return;
        };
        let failure = if let Err(error) = self.worker.registry().deregister(&mut self.source) {
            let failure = WorkerFailure::from(SourceDeregistrationFailed::from(error));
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

/// Selects the independent readiness state used by one poll direction.
#[derive(Clone, Copy)]
enum Direction {
    Read,
    Write,
}

/// Stores the mutually exclusive waiting and ready states for one direction.
#[derive(Default)]
enum DirectionState {
    /// No readiness hint or waiter is present.
    #[default]
    Idle,
    /// One task is waiting for readiness.
    Waiting(Waker),
    /// One readiness hint is available for the next poll.
    Ready,
}

impl DirectionState {
    fn mark_ready(&mut self) -> Option<Waker> {
        match std::mem::replace(self, Self::Ready) {
            Self::Idle | Self::Ready => None,
            Self::Waiting(waker) => Some(waker),
        }
    }

    fn take_waiter(&mut self) -> Option<Waker> {
        match std::mem::replace(self, Self::Idle) {
            Self::Idle => None,
            Self::Waiting(waker) => Some(waker),
            Self::Ready => {
                *self = Self::Ready;
                None
            }
        }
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

/// Stores readiness, waiters, and closure state for one registered source.
pub(crate) struct RegistrationEntry {
    /// Readiness and waiter state updated from worker event delivery and task polls.
    inner: Mutex<RegistrationInner>,
    /// Lock-free gate for fresh source borrows.
    ///
    /// [`Self::close_and_take_waiters`] publishes the separate readiness transition under the mutex.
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
            (
                if wake_read { inner.read.mark_ready() } else { None },
                if wake_write { inner.write.mark_ready() } else { None },
            )
        };
        // #[gamma::skip(call_result.default, reason = "wake_waiters returns unit, so replacing its result with Default::default() is an equivalent mutant.")]
        wake_waiters(<[Option<Waker>; 2]>::from((read_waiter, write_waiter)));
    }

    pub(crate) fn close(&self) {
        let (read_waiter, write_waiter) = self.close_and_take_waiters();
        // #[gamma::skip(call_result.default, reason = "wake_waiters returns unit, so replacing its result with Default::default() is an equivalent mutant.")]
        wake_waiters(<[Option<Waker>; 2]>::from((read_waiter, write_waiter)));
    }

    pub(crate) fn close_and_take_waiters(&self) -> (Option<Waker>, Option<Waker>) {
        // The release store gates fresh source access only. It does not publish
        // completion of the later mutex-protected closure or waiter removal.
        self.closed.store(true, Ordering::Release);
        let mut inner = self.inner.lock();
        inner.closed = true;
        (inner.read.take_waiter(), inner.write.take_waiter())
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub(crate) fn poll_read(&self, waker: &Waker) -> Poll<Result<(), RegistrationClosed>> {
        self.poll_direction(waker, Direction::Read)
    }

    pub(crate) fn poll_write(&self, waker: &Waker) -> Poll<Result<(), RegistrationClosed>> {
        self.poll_direction(waker, Direction::Write)
    }

    fn poll_direction(&self, waker: &Waker, direction: Direction) -> Poll<Result<(), RegistrationClosed>> {
        loop {
            let replace = {
                let mut inner = self.inner.lock();
                let closed = inner.closed;
                let state = inner.direction_mut(direction);
                match state {
                    DirectionState::Ready => {
                        *state = DirectionState::Idle;
                        return Poll::Ready(Ok(()));
                    }
                    // #[gamma::skip(match_guard.always_false, reason = "The second lock rechecks closure after cloning, so skipping this earlier fast check produces the same poll result.")]
                    _ if closed => return Poll::Ready(Err(RegistrationClosed::new())),
                    DirectionState::Waiting(waiter) => !waiter.will_wake(waker),
                    DirectionState::Idle => true,
                }
            };
            // #[gamma::skip(cond.always_false, reason = "Re-cloning and replacing an equivalent waiter still returns Pending and remains within the documented waiter-replacement contract.")]
            if !replace {
                return Poll::Pending;
            }

            let replacement = waker.clone();
            let update = {
                let mut inner = self.inner.lock();
                let closed = inner.closed;
                let state = inner.direction_mut(direction);
                match state {
                    DirectionState::Ready => WaiterUpdate::Ready(replacement),
                    _ if closed => WaiterUpdate::Closed(replacement),
                    // #[gamma::skip(match_guard.always_false, reason = "Replacing an equivalent waiter is permitted and preserves the returned Pending result.")]
                    DirectionState::Waiting(waiter) if waiter.will_wake(waker) => WaiterUpdate::Unchanged(replacement),
                    DirectionState::Waiting(waiter) => WaiterUpdate::Replaced(Some(std::mem::replace(waiter, replacement))),
                    DirectionState::Idle => {
                        *state = DirectionState::Waiting(replacement);
                        WaiterUpdate::Replaced(None)
                    }
                }
            };
            match update {
                WaiterUpdate::Ready(unused) => {
                    // Keep Ready set until this drop succeeds. A panic allows a
                    // later poll to consume the readiness hint.
                    drop(unused);
                }
                WaiterUpdate::Unchanged(unused) => {
                    drop(unused);
                    return Poll::Pending;
                }
                WaiterUpdate::Closed(unused) => {
                    drop(unused);
                    return Poll::Ready(Err(RegistrationClosed::new()));
                }
                WaiterUpdate::Replaced(displaced) => {
                    drop(displaced);
                    return Poll::Pending;
                }
            }
        }
    }
}

/// Wakes extracted waiters while preserving remaining work if one wake panics.
pub(crate) fn wake_waiters(waiters: impl IntoIterator<Item = Option<Waker>>) {
    let mut wake_waiters = WakeWaiters {
        remaining: waiters.into_iter(),
    };
    wake_waiters.wake_all();
}

/// Owns extracted waiters until each waker has run outside readiness locks.
struct WakeWaiters<I>
where
    I: Iterator<Item = Option<Waker>>,
{
    /// Extracted waiters that have not run yet.
    remaining: I,
}

impl<I> WakeWaiters<I>
where
    I: Iterator<Item = Option<Waker>>,
{
    /// Takes and wakes each remaining waker in its established order.
    fn wake_all(&mut self) {
        for waiter in self.remaining.by_ref().flatten() {
            waiter.wake();
        }
    }
}

impl<I> Drop for WakeWaiters<I>
where
    I: Iterator<Item = Option<Waker>>,
{
    fn drop(&mut self) {
        for waiter in self.remaining.by_ref().flatten() {
            // A panic brought execution here, so suppress later wake panics to
            // preserve the original payload and finish invoking every waiter.
            _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| waiter.wake()));
        }
    }
}

#[derive(Default)]
/// Readiness state protected by a registration entry's mutex.
struct RegistrationInner {
    /// Read readiness and waiter state.
    read: DirectionState,
    /// Write readiness and waiter state.
    write: DirectionState,
    /// Terminal closure state observed by readiness polls.
    closed: bool,
}

impl RegistrationInner {
    fn direction_mut(&mut self, direction: Direction) -> &mut DirectionState {
        match direction {
            Direction::Read => &mut self.read,
            Direction::Write => &mut self.write,
        }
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
            let failure = WorkerFailure::from(SourceDeregistrationFailed::from(error));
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
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc as StdArc, Mutex as StdMutex, mpsc};
    use std::task::{Poll as StdPoll, RawWaker, RawWakerVTable, Wake, Waker};

    use mio::event::Source;
    use mio::{Interest, Poll, Registry, Token};
    use observed_testing::{MockProcessor, TEST_ID, test_emitter};
    use performables::arc::Arc;

    use super::{AIO, ERROR, LIO, PRIORITY, READ_CLOSED, READABLE, RegistrationEntry, WRITABLE, WRITE_CLOSED, readiness_signals, register};
    use crate::worker::WorkerState;

    #[test]
    fn mio_signals_map_to_the_expected_directions() {
        for ((readable, writable, error, read_closed, write_closed, priority, aio, lio), signal, read, write) in [
            ((true, false, false, false, false, false, false, false), READABLE, true, false),
            ((false, true, false, false, false, false, false, false), WRITABLE, false, true),
            ((false, false, true, false, false, false, false, false), ERROR, true, true),
            ((false, false, false, true, false, false, false, false), READ_CLOSED, true, true),
            ((false, false, false, false, true, false, false, false), WRITE_CLOSED, true, true),
            ((false, false, false, false, false, true, false, false), PRIORITY, true, false),
            ((false, false, false, false, false, false, true, false), AIO, true, true),
            ((false, false, false, false, false, false, false, true), LIO, true, true),
        ] {
            let state = RegistrationEntry::default();
            let read_wake = StdArc::new(WakeCount::default());
            let write_wake = StdArc::new(WakeCount::default());
            assert!(state.poll_read(&Waker::from(StdArc::clone(&read_wake))).is_pending());
            assert!(state.poll_write(&Waker::from(StdArc::clone(&write_wake))).is_pending());

            assert_eq!(
                readiness_signals(readable, writable, error, read_closed, write_closed, priority, aio, lio),
                signal
            );
            state.notify_signals(signal);

            assert_eq!(read_wake.count(), usize::from(read));
            assert_eq!(write_wake.count(), usize::from(write));
            assert_eq!(state.poll_read(Waker::noop()).is_ready(), read);
            assert_eq!(state.poll_write(Waker::noop()).is_ready(), write);
        }
    }

    #[test]
    fn a_shared_signal_sets_both_bits_and_each_poll_takes_only_its_bit() {
        let state = RegistrationEntry::default();
        state.notify_signals(ERROR);

        assert!(matches!(state.poll_read(Waker::noop()), StdPoll::Ready(Ok(()))));
        assert!(state.poll_read(Waker::noop()).is_pending());
        assert!(matches!(state.poll_write(Waker::noop()), StdPoll::Ready(Ok(()))));
        assert!(state.poll_write(Waker::noop()).is_pending());
    }

    #[test]
    fn repeated_signals_coalesce_into_one_pending_bit() {
        let state = RegistrationEntry::default();
        state.notify_signals(READABLE);
        state.notify_signals(READABLE);

        assert!(matches!(state.poll_read(Waker::noop()), StdPoll::Ready(Ok(()))));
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
        let read = StdArc::new(WakeCount::default());
        let write = StdArc::new(WakeCount::default());
        let read_waker = Waker::from(StdArc::clone(&read));
        let write_waker = Waker::from(StdArc::clone(&write));

        assert!(state.poll_read(&read_waker).is_pending());
        assert!(state.poll_write(&write_waker).is_pending());
        state.notify_signals(READABLE);

        assert_eq!((read.count(), write.count()), (1, 0));
        assert!(matches!(state.poll_read(Waker::noop()), StdPoll::Ready(Ok(()))));
        assert!(state.poll_write(&write_waker).is_pending());
        assert!(state.poll_read(&read_waker).is_pending());

        state.notify_signals(WRITABLE);
        assert_eq!((read.count(), write.count()), (1, 1));
        assert!(matches!(state.poll_write(Waker::noop()), StdPoll::Ready(Ok(()))));
    }

    #[test]
    fn writable_signal_does_not_wake_a_read_waiter() {
        let state = RegistrationEntry::default();
        let read = StdArc::new(WakeCount::default());
        let write = StdArc::new(WakeCount::default());
        assert!(state.poll_read(&Waker::from(StdArc::clone(&read))).is_pending());
        assert!(state.poll_write(&Waker::from(StdArc::clone(&write))).is_pending());

        state.notify_signals(WRITABLE);

        assert_eq!((read.count(), write.count()), (0, 1));
        assert!(state.poll_read(Waker::noop()).is_pending());
    }

    #[test]
    fn close_wakes_both_waiters_and_makes_later_signals_inert() {
        let state = RegistrationEntry::default();
        let read = StdArc::new(WakeCount::default());
        let write = StdArc::new(WakeCount::default());
        assert!(state.poll_read(&Waker::from(StdArc::clone(&read))).is_pending());
        assert!(state.poll_write(&Waker::from(StdArc::clone(&write))).is_pending());

        state.close();
        state.notify_signals(READABLE | WRITABLE);

        assert_eq!((read.count(), write.count()), (1, 1));
        assert!(matches!(state.poll_read(Waker::noop()), StdPoll::Ready(Err(_))));
        assert!(matches!(state.poll_write(Waker::noop()), StdPoll::Ready(Err(_))));
    }

    #[test]
    fn polling_with_the_same_waker_keeps_it_unchanged() {
        let state = RegistrationEntry::default();
        let read = Waker::from(StdArc::new(WakeCount::default()));
        let write = Waker::from(StdArc::new(WakeCount::default()));

        assert!(state.poll_read(&read).is_pending());
        assert!(state.poll_read(&read).is_pending());
        assert!(state.poll_write(&write).is_pending());
        assert!(state.poll_write(&write).is_pending());
    }

    #[test]
    fn polling_for_write_with_a_different_waker_replaces_the_waiter() {
        let state = RegistrationEntry::default();
        let first = StdArc::new(WakeCount::default());
        let second = StdArc::new(WakeCount::default());

        assert!(state.poll_write(&Waker::from(StdArc::clone(&first))).is_pending());
        assert!(state.poll_write(&Waker::from(StdArc::clone(&second))).is_pending());
        state.notify_signals(WRITABLE);

        assert_eq!((first.count(), second.count()), (0, 1));
    }

    #[test]
    fn poll_rechecks_readiness_after_cloning_replacement_waker() {
        for direction in [READABLE, WRITABLE] {
            let state = StdArc::new(RegistrationEntry::default());
            let waker = clone_hook_waker({
                let state = StdArc::clone(&state);
                move |_| state.notify_signals(direction)
            });

            let result = if direction == READABLE {
                state.poll_read(&waker)
            } else {
                state.poll_write(&waker)
            };
            assert!(matches!(result, StdPoll::Ready(Ok(()))));
        }
    }

    #[test]
    fn poll_rechecks_closure_after_cloning_replacement_waker() {
        for read in [true, false] {
            let state = StdArc::new(RegistrationEntry::default());
            let waker = clone_hook_waker({
                let state = StdArc::clone(&state);
                move |_| state.close()
            });

            let result = if read { state.poll_read(&waker) } else { state.poll_write(&waker) };
            assert!(matches!(result, StdPoll::Ready(Err(_))));
        }
    }

    #[test]
    fn panicking_unused_waker_drop_preserves_readiness() {
        for direction in [READABLE, WRITABLE] {
            let state = StdArc::new(RegistrationEntry::default());
            let waker = panic_drop_clone_waker({
                let state = StdArc::clone(&state);
                move || state.notify_signals(direction)
            });

            let result = catch_unwind(AssertUnwindSafe(|| {
                if direction == READABLE {
                    state.poll_read(&waker)
                } else {
                    state.poll_write(&waker)
                }
            }));
            _ = result.unwrap_err();
            assert!(matches!(
                if direction == READABLE {
                    state.poll_read(Waker::noop())
                } else {
                    state.poll_write(Waker::noop())
                },
                StdPoll::Ready(Ok(()))
            ));
        }
    }

    #[test]
    fn poll_rechecks_an_unchanged_waiter_after_cloning() {
        for read in [true, false] {
            let state = StdArc::new(RegistrationEntry::default());
            let waker = clone_hook_waker({
                let state = StdArc::clone(&state);
                move |hook: &StdArc<CloneHook>| {
                    let installed = StdArc::clone(hook).into_waker();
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
            let state = StdArc::new(RegistrationEntry::default());
            let displaced = StdArc::new(WakeCount::default());
            let displaced_waker = Waker::from(StdArc::clone(&displaced));
            let hook = clone_hook({
                let state = StdArc::clone(&state);
                move |_| {
                    if read {
                        assert!(state.poll_read(&displaced_waker).is_pending());
                    } else {
                        assert!(state.poll_write(&displaced_waker).is_pending());
                    }
                }
            });
            let waker = StdArc::clone(&hook).into_waker();

            let result = if read { state.poll_read(&waker) } else { state.poll_write(&waker) };
            assert!(result.is_pending());
            state.notify_signals(if read { READABLE } else { WRITABLE });
            assert_eq!(displaced.count(), 0);
            assert_eq!(hook.wake_count(), 1);
        }
    }

    #[test]
    fn replacing_a_waiter_drops_a_panicking_displaced_waker_outside_the_lock() {
        let state = RegistrationEntry::default();
        let displaced = panic_drop_clone_waker(|| {});
        assert!(state.poll_read(&displaced).is_pending());

        let result = catch_unwind(AssertUnwindSafe(|| state.poll_read(Waker::noop())));
        _ = result.unwrap_err();

        state.notify_signals(READABLE);
        assert!(matches!(state.poll_read(Waker::noop()), StdPoll::Ready(Ok(()))));
    }

    #[test]
    fn waiter_wake_panic_does_not_skip_the_other_readiness_direction() {
        for close in [false, true] {
            let state = RegistrationEntry::default();
            let read = StdArc::new(PanickingWake::new("scripted read waiter panic"));
            let write = StdArc::new(PanickingWake::new("scripted write waiter panic"));
            let read_waker = Waker::from(StdArc::clone(&read));
            assert!(state.poll_read(&read_waker).is_pending());
            assert!(state.poll_write(&Waker::from(StdArc::clone(&write))).is_pending());

            let panic = catch_unwind(AssertUnwindSafe(|| {
                if close {
                    state.close();
                } else {
                    state.notify_signals(ERROR);
                }
            }));

            let payload = panic.unwrap_err();
            assert_eq!(payload.downcast_ref::<&str>(), Some(&"scripted read waiter panic"));
            assert_eq!((read.count(), write.count()), (1, 1));
        }
    }

    #[test]
    fn readiness_waiters_handoff_across_threads() {
        for (read, close) in [(true, false), (false, false), (true, true), (false, true)] {
            let state = StdArc::new(RegistrationEntry::default());
            let wake = StdArc::new(WakeCount::default());
            let (installed_tx, installed_rx) = mpsc::channel();

            std::thread::scope(|scope| {
                scope.spawn({
                    let state = StdArc::clone(&state);
                    let wake = StdArc::clone(&wake);
                    move || {
                        let waker = Waker::from(wake);
                        let result = if read { state.poll_read(&waker) } else { state.poll_write(&waker) };
                        assert!(result.is_pending());
                        installed_tx.send(()).unwrap();
                    }
                });

                installed_rx.recv().unwrap();
                if close {
                    state.close();
                } else {
                    state.notify_signals(if read { READABLE } else { WRITABLE });
                }
            });

            assert_eq!(wake.count(), 1);
            let result = if read {
                state.poll_read(Waker::noop())
            } else {
                state.poll_write(Waker::noop())
            };
            if close {
                assert!(matches!(result, StdPoll::Ready(Err(_))));
            } else {
                assert!(matches!(result, StdPoll::Ready(Ok(()))));
            }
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
        assert!(matches!(entry.poll_read(Waker::noop()), StdPoll::Ready(Err(_))));
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn shutdown_waits_for_registered_drop_deregistration() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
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
        let registration = super::Registered::new(
            BlockingDeregisterSource { entered_tx, release_rx },
            Arc::clone(&worker),
            token,
            Arc::clone(&entry),
        );

        let drop_thread = std::thread::spawn(move || drop(registration));
        entered_rx.recv().unwrap();
        let (close_checkpoint_tx, close_checkpoint_rx) = mpsc::channel();
        worker.set_close_registrations_checkpoint(close_checkpoint_tx);
        let shutdown_thread = std::thread::spawn({
            let worker = Arc::clone(&worker);
            move || {
                worker.close_registrations();
                worker.take_failure()
            }
        });
        let observed_closed = close_checkpoint_rx.recv().unwrap();
        release_tx.send(()).unwrap();

        let failure = shutdown_thread.join().unwrap().unwrap().to_string();
        assert!(observed_closed);
        assert!(failure.contains("scripted drop deregistration failure"));
        drop_thread.join().unwrap();
        assert!(matches!(entry.poll_read(Waker::noop()), StdPoll::Ready(Err(_))));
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
        let registration_thread = std::thread::spawn({
            let worker = Arc::clone(&worker);
            move || {
                register(
                    BlockingSource {
                        entered_tx,
                        release_rx,
                        deregister_tx,
                        fail_deregister: false,
                    },
                    Interest::READABLE,
                    worker,
                )
            }
        });
        let registration_thread_id = registration_thread.thread().id();

        entered_rx.recv().unwrap();
        let (close_checkpoint_tx, close_checkpoint_rx) = mpsc::channel();
        worker.set_close_registrations_checkpoint(close_checkpoint_tx);
        let shutdown_thread = std::thread::spawn({
            let worker = Arc::clone(&worker);
            move || worker.close_registrations()
        });
        let observed_closed = close_checkpoint_rx.recv().unwrap();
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
        assert!(observed_closed);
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
        let registration_thread = std::thread::spawn({
            let worker = Arc::clone(&worker);
            move || {
                register(
                    BlockingSource {
                        entered_tx,
                        release_rx,
                        deregister_tx,
                        fail_deregister: true,
                    },
                    Interest::READABLE,
                    worker,
                )
            }
        });
        let registration_thread_id = registration_thread.thread().id();
        entered_rx.recv().unwrap();
        let (close_checkpoint_tx, close_checkpoint_rx) = mpsc::channel();
        worker.set_close_registrations_checkpoint(close_checkpoint_tx);
        let shutdown_thread = std::thread::spawn({
            let worker = Arc::clone(&worker);
            move || worker.close_registrations()
        });
        let observed_closed = close_checkpoint_rx.recv().unwrap();
        release_tx.send(()).unwrap();

        assert!(registration_thread.join().unwrap().is_err());
        shutdown_thread.join().unwrap();
        assert!(observed_closed);
        assert_eq!(deregister_rx.recv().unwrap(), registration_thread_id);
        let failure = worker.take_failure().unwrap().to_string();
        assert!(failure.starts_with("the Arty Mio driver could not deregister a native source"));
        assert!(failure.contains("scripted deregistration failure"));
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

    /// A source that holds drop-time deregistration open for a shutdown race.
    struct BlockingDeregisterSource {
        /// Signals that drop entered native deregistration.
        entered_tx: mpsc::Sender<()>,
        /// Keeps native deregistration pending until the test releases it.
        release_rx: mpsc::Receiver<()>,
    }

    #[derive(Default)]
    struct WakeCount(AtomicUsize);

    impl WakeCount {
        fn count(&self) -> usize {
            self.0.load(Ordering::Relaxed)
        }
    }

    impl Wake for WakeCount {
        fn wake(self: StdArc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }

        fn wake_by_ref(self: &StdArc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Records and then panics from readiness wake to exercise cleanup.
    struct PanickingWake {
        /// Counts calls so tests can observe that every extracted waiter ran.
        count: AtomicUsize,
        /// Panic payload that identifies which waiter ran first.
        payload: &'static str,
    }

    impl PanickingWake {
        /// Creates a waiter that reports the requested panic payload.
        fn new(payload: &'static str) -> Self {
            Self {
                count: AtomicUsize::new(0),
                payload,
            }
        }

        /// Returns the number of wake requests this waiter observed.
        fn count(&self) -> usize {
            self.count.load(Ordering::Relaxed)
        }
    }

    impl Wake for PanickingWake {
        fn wake(self: StdArc<Self>) {
            self.count.fetch_add(1, Ordering::Relaxed);
            std::panic::panic_any(self.payload);
        }
    }

    struct CloneHook {
        action: StdMutex<Option<CloneHookAction>>,
        wake_count: AtomicUsize,
    }

    type CloneHookAction = Box<dyn FnOnce(&StdArc<CloneHook>) + Send>;

    impl CloneHook {
        fn action(self: &StdArc<Self>) {
            let action = self.action.lock().unwrap().take();
            if let Some(action) = action {
                action(self);
            }
        }

        fn into_waker(self: StdArc<Self>) -> Waker {
            // `Arc::into_raw` transfers this strong reference to the raw waker.
            // Every vtable callback reconstructs exactly that ownership.
            let data = StdArc::into_raw(self).cast();
            // SAFETY: The raw data comes from `Arc::into_raw` and the vtable
            // preserves the one-owner-per-raw-waker contract.
            unsafe { Waker::from_raw(RawWaker::new(data, &CLONE_HOOK_VTABLE)) }
        }

        fn wake_count(&self) -> usize {
            self.wake_count.load(Ordering::Relaxed)
        }
    }

    fn clone_hook_waker(action: impl FnOnce(&StdArc<CloneHook>) + Send + 'static) -> Waker {
        clone_hook(action).into_waker()
    }

    fn clone_hook(action: impl FnOnce(&StdArc<CloneHook>) + Send + 'static) -> StdArc<CloneHook> {
        StdArc::new(CloneHook {
            action: StdMutex::new(Some(Box::new(action))),
            wake_count: AtomicUsize::new(0),
        })
    }

    /// Runs a readiness transition when this raw waker is cloned.
    struct PanicDropCloneHook {
        /// One-time clone action shared by all raw copies.
        action: StdMutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    /// Holds ownership for one raw waker clone.
    struct PanicDropRawWaker {
        /// Shared clone action.
        hook: StdArc<PanicDropCloneHook>,
        /// Marks the cloned raw waker whose destruction must panic.
        panic_on_drop: bool,
    }

    fn panic_drop_clone_waker(action: impl FnOnce() + Send + 'static) -> Waker {
        let raw = Box::new(PanicDropRawWaker {
            hook: StdArc::new(PanicDropCloneHook {
                action: StdMutex::new(Some(Box::new(action))),
            }),
            panic_on_drop: false,
        });
        let data = Box::into_raw(raw).cast();
        // SAFETY: `data` owns one `PanicDropRawWaker`, and every vtable callback
        // preserves the raw-waker ownership contract.
        unsafe { Waker::from_raw(RawWaker::new(data, &PANIC_DROP_CLONE_VTABLE)) }
    }

    unsafe fn panic_drop_clone(data: *const ()) -> RawWaker {
        // SAFETY: `data` is owned by the original raw waker for the duration of
        // this callback, so taking a shared reference does not transfer it.
        let original = unsafe { &*data.cast::<PanicDropRawWaker>() };
        let action = original.hook.action.lock().unwrap().take();
        if let Some(action) = action {
            action();
        }
        let clone = Box::new(PanicDropRawWaker {
            hook: StdArc::clone(&original.hook),
            panic_on_drop: true,
        });
        RawWaker::new(Box::into_raw(clone).cast(), &PANIC_DROP_CLONE_VTABLE)
    }

    unsafe fn panic_drop_wake(data: *const ()) {
        // SAFETY: The wake callback owns the same raw allocation as a drop
        // callback and must release it through the drop path.
        unsafe {
            panic_drop_destroy(data);
        }
    }

    unsafe fn panic_drop_wake_by_ref(_data: *const ()) {}

    unsafe fn panic_drop_destroy(data: *const ()) {
        // SAFETY: every wake or drop callback owns its raw allocation exactly
        // once, so reconstructing this Box completes that callback's ownership.
        let raw = unsafe { Box::from_raw(data.cast::<PanicDropRawWaker>().cast_mut()) };
        assert!(!raw.panic_on_drop, "scripted clone waker drop panic");
    }

    unsafe fn clone_hook_clone(data: *const ()) -> RawWaker {
        // SAFETY: `data` was produced by `Arc::into_raw` and remains owned by
        // the original raw waker. `ManuallyDrop` preserves that ownership if
        // the callback panics.
        let hook = std::mem::ManuallyDrop::new(unsafe { StdArc::from_raw(data.cast::<CloneHook>()) });
        let clone = StdArc::clone(&hook);
        clone.action();
        RawWaker::new(StdArc::into_raw(clone).cast(), &CLONE_HOOK_VTABLE)
    }

    unsafe fn clone_hook_wake(data: *const ()) {
        // SAFETY: `data` owns the strong Arc retained for this wake callback.
        let hook = unsafe { StdArc::from_raw(data.cast::<CloneHook>()) };
        hook.wake_count.fetch_add(1, Ordering::Relaxed);
    }

    unsafe fn clone_hook_wake_by_ref(data: *const ()) {
        // SAFETY: `data` remains owned by the raw waker. `ManuallyDrop` avoids
        // decrementing that ownership if the callback panics.
        let hook = std::mem::ManuallyDrop::new(unsafe { StdArc::from_raw(data.cast::<CloneHook>()) });
        hook.wake_count.fetch_add(1, Ordering::Relaxed);
        hook.action();
    }

    unsafe fn clone_hook_drop(data: *const ()) {
        // SAFETY: `data` owns the strong Arc retained for this raw waker.
        drop(unsafe { StdArc::from_raw(data.cast::<CloneHook>()) });
    }

    static CLONE_HOOK_VTABLE: RawWakerVTable =
        RawWakerVTable::new(clone_hook_clone, clone_hook_wake, clone_hook_wake_by_ref, clone_hook_drop);
    static PANIC_DROP_CLONE_VTABLE: RawWakerVTable =
        RawWakerVTable::new(panic_drop_clone, panic_drop_wake, panic_drop_wake_by_ref, panic_drop_destroy);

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

    impl Source for BlockingDeregisterSource {
        fn register(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> std::io::Result<()> {
            Ok(())
        }

        fn reregister(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> std::io::Result<()> {
            Ok(())
        }

        fn deregister(&mut self, _registry: &Registry) -> std::io::Result<()> {
            self.entered_tx.send(()).unwrap();
            self.release_rx.recv().unwrap();
            Err(std::io::Error::other("scripted drop deregistration failure"))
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
