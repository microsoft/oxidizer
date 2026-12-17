// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Owns registered sources and delivers independent read and write readiness.

use std::fmt;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};

use mio::event::Source;
use mio::{Interest, Registry, Token};
use performables::arc::Arc;
use performables::sync::mutex::Mutex;

use crate::error::{
    ConcurrentReadinessWaiter, DriverClosedDuringRegistration, SourceDeregistrationFailed, SourceRegistrationFailed, WorkerFailure,
};
use crate::telemetry::SourceOperation;
use crate::worker::WorkerState;
use crate::{ReadinessError, RegisterError, RegistrationClosed};

/// Wakes read readiness.
const READABLE: u8 = 1 << 0;
/// Wakes write readiness.
const WRITABLE: u8 = 1 << 1;
/// Wakes both readiness directions.
const ERROR: u8 = 1 << 2;
/// Wakes both readiness directions despite referring to read closure.
const READ_CLOSED: u8 = 1 << 3;
/// Wakes both readiness directions despite referring to write closure.
const WRITE_CLOSED: u8 = 1 << 4;
/// Wakes only read readiness.
const PRIORITY: u8 = 1 << 5;
/// Wakes both readiness directions.
const AIO: u8 = 1 << 6;
/// Wakes both readiness directions.
const LIO: u8 = 1 << 7;

/// Selects read-only, shared, and priority signals for read readiness.
const READ_SIGNALS: u8 = READABLE | ERROR | READ_CLOSED | WRITE_CLOSED | PRIORITY | AIO | LIO;
/// Selects write-only and shared signals for write readiness.
const WRITE_SIGNALS: u8 = WRITABLE | ERROR | READ_CLOSED | WRITE_CLOSED | AIO | LIO;

/// Owns a registered Mio [`Source`](https://docs.rs/mio/latest/mio/event/trait.Source.html).
///
/// [`MioContext::register`](crate::MioContext::register) creates this handle.
/// The caller performs all protocol I/O, retries, and cancellation through
/// [`Self::source`] or [`Self::source_mut`]. Do not replace the registered
/// source through `source_mut`. Drop this value and register the replacement
/// instead.
///
/// Read and write readiness support at most one pending waiter each. Canceling
/// a wait does not unregister the source.
///
/// [`Self::read_ready`] and [`Self::write_ready`] deliver independent progress
/// hints. [`Self::poll_read_ready`] and [`Self::poll_write_ready`] provide the
/// corresponding polling APIs.
///
/// Custom [`Source::register`](https://docs.rs/mio/latest/mio/event/trait.Source.html#tymethod.register) and [`Source::deregister`](https://docs.rs/mio/latest/mio/event/trait.Source.html#tymethod.deregister) implementations must
/// complete without waiting for progress from the associated worker. This
/// requirement includes registration rollback and deregistration during drop.
///
/// Errors that occur while creating a registration are non-fatal. Native
/// registration I/O errors and token exhaustion return `RegisterError` without
/// failing the driver. Fatal post-registration failures affect driver
/// bookkeeping. They record a driver failure and terminate the Arty runtime.
/// A native source deregistration failure during drop is one example.
///
/// # Examples
///
/// ```no_run
/// use arty_mio::Registered;
/// use mio::net::UdpSocket;
///
/// async fn receive(mut registration: Registered<UdpSocket>) -> std::io::Result<()> {
///     let mut buffer = [0; 1024];
///     loop {
///         match registration
///             .source_mut()
///             .map_err(std::io::Error::other)?
///             .recv_from(&mut buffer)
///         {
///             Ok((_length, _)) => return Ok(()),
///             Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
///                 registration
///                     .read_ready()
///                     .await
///                     .map_err(std::io::Error::other)?;
///             }
///             Err(error) => return Err(error),
///         }
///     }
/// }
/// ```
pub struct Registered<S>
where
    S: Source + Send + 'static,
{
    /// Owns the caller's source.
    source: S,
    /// Retains the driver for deregistration.
    worker: Arc<WorkerState>,
    /// Identifies this registration within the driver.
    token: Token,
    /// Stores readiness and closure independently from the source.
    entry: Arc<RegistrationEntry>,
}

// Readiness transitions complete before user wakers run. After an unwind, the
// entry remains coherently open or closed and `S` supplies the source contract.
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
    /// Constructs the owner handle after registration succeeds.
    fn new(source: S, worker: Arc<WorkerState>, token: Token, entry: Arc<RegistrationEntry>) -> Self {
        Self {
            source,
            worker,
            token,
            entry,
        }
    }

    /// Borrows the source while the registration remains open.
    ///
    /// A borrow acquired before closure remains valid for its Rust lifetime.
    ///
    /// Use [`Self::source_mut`] when the I/O operation requires exclusive access.
    ///
    /// # Errors
    ///
    /// Returns [`RegistrationClosed`] once driver shutdown has closed this
    /// registration.
    pub fn source(&self) -> Result<&S, RegistrationClosed> {
        if self.entry.is_closed() {
            Err(RegistrationClosed::new())
        } else {
            Ok(&self.source)
        }
    }

    /// Mutably borrows the source while the registration remains open.
    ///
    /// After an I/O attempt returns
    /// [`WouldBlock`](std::io::ErrorKind::WouldBlock), wait for the matching
    /// readiness before another attempt.
    ///
    /// A borrow acquired before closure remains valid for its Rust lifetime.
    ///
    /// Keep the registered source in place. To change sources, drop this
    /// registration and create another one.
    ///
    /// # Errors
    ///
    /// Returns [`RegistrationClosed`] once driver shutdown has closed this
    /// registration.
    pub fn source_mut(&mut self) -> Result<&mut S, RegistrationClosed> {
        if self.entry.is_closed() {
            Err(RegistrationClosed::new())
        } else {
            Ok(&mut self.source)
        }
    }

    /// Waits for a read readiness hint.
    ///
    /// Call this after a read returns
    /// [`WouldBlock`](std::io::ErrorKind::WouldBlock). The registration must
    /// include [`Interest::READABLE`](https://docs.rs/mio/latest/mio/struct.Interest.html#associatedconstant.READABLE).
    ///
    /// Readiness is only a progress hint. A retry can still return
    /// `WouldBlock`. Canceling the wait does not unregister the source.
    /// At most one read readiness wait may be pending on this registration at
    /// a time.
    ///
    /// # Errors
    ///
    /// Returns [`ReadinessError`] if the registration is closed or another
    /// read readiness waiter is already pending.
    #[inline]
    pub fn read_ready(&self) -> impl Future<Output = Result<(), ReadinessError>> + Send + use<'_, S> {
        ReadinessFuture {
            entry: &self.entry,
            direction: Direction::Read,
            waiter_id: None,
        }
    }

    /// Waits for a write readiness hint.
    ///
    /// Call this after a write returns
    /// [`WouldBlock`](std::io::ErrorKind::WouldBlock), or while a nonblocking
    /// connection is pending. The registration must include
    /// [`Interest::WRITABLE`](https://docs.rs/mio/latest/mio/struct.Interest.html#associatedconstant.WRITABLE).
    ///
    /// Readiness is only a progress hint. A retry can still return
    /// `WouldBlock`. Canceling the wait does not unregister the source. A
    /// writable socket can still contain a pending or failed connection.
    /// At most one write readiness wait may be pending on this registration at
    /// a time.
    ///
    /// # Errors
    ///
    /// Returns [`ReadinessError`] if the registration is closed or another
    /// write readiness waiter is already pending.
    #[inline]
    pub fn write_ready(&self) -> impl Future<Output = Result<(), ReadinessError>> + Send + use<'_, S> {
        ReadinessFuture {
            entry: &self.entry,
            direction: Direction::Write,
            waiter_id: None,
        }
    }

    /// Polls for a read readiness hint.
    ///
    /// Call this after a read returns
    /// [`WouldBlock`](std::io::ErrorKind::WouldBlock). The registration must
    /// include [`Interest::READABLE`](https://docs.rs/mio/latest/mio/struct.Interest.html#associatedconstant.READABLE).
    ///
    /// Readiness is only a progress hint. A retry can still return
    /// `WouldBlock`, and repeated notifications coalesce.
    ///
    /// At most one read readiness wait may be pending on this registration at
    /// a time. Replacing its waker does not change a pending write waiter.
    /// Canceling the wait does not unregister the source.
    ///
    /// Shutdown is eventually consistent. A poll may still complete with `Ok(())`
    /// during or shortly after shutdown.
    ///
    /// # Errors
    ///
    /// Returns `Poll::Ready(Err(ReadinessError))` if the registration is closed
    /// or another read readiness waiter is already pending.
    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "the poll API follows Future::poll and accepts the caller's task context"
    )]
    #[inline]
    pub fn poll_read_ready(&self, context: &mut Context<'_>) -> Poll<Result<(), ReadinessError>> {
        self.entry.poll_read(context.waker())
    }

    /// Polls for a write readiness hint.
    ///
    /// Call this after a write returns
    /// [`WouldBlock`](std::io::ErrorKind::WouldBlock), or while a nonblocking
    /// connection is pending. The registration must include
    /// [`Interest::WRITABLE`](https://docs.rs/mio/latest/mio/struct.Interest.html#associatedconstant.WRITABLE). A writable socket can still
    /// contain a pending or failed connection, so check its status.
    ///
    /// Readiness is only a progress hint. A retry can still return
    /// `WouldBlock`, and repeated notifications coalesce. At most one write
    /// readiness wait may be pending on this registration at a time. Replacing
    /// its waker does not change a pending read waiter.
    ///
    /// Shutdown is eventually consistent. A poll may still complete with `Ok(())`
    /// during or shortly after shutdown.
    ///
    /// # Errors
    ///
    /// Returns `Poll::Ready(Err(ReadinessError))` if the registration is closed
    /// or another write readiness waiter is already pending.
    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "the poll API follows Future::poll and accepts the caller's task context"
    )]
    #[inline]
    pub fn poll_write_ready(&self, context: &mut Context<'_>) -> Poll<Result<(), ReadinessError>> {
        self.entry.poll_write(context.waker())
    }
}

/// Future returned by [`Registered::read_ready`] and [`Registered::write_ready`].
///
/// Tracks its waiter identity so a second concurrent future fails immediately
/// instead of stranding the active waiter, and clears its slot on drop if
/// canceled while pending.
struct ReadinessFuture<'a> {
    /// Registration entry supplying readiness and closure state.
    entry: &'a RegistrationEntry,
    /// Readiness direction observed by this future.
    direction: Direction,
    /// Waiter identifier held while this future owns the direction's waiter slot.
    waiter_id: Option<u64>,
}

impl Future for ReadinessFuture<'_> {
    type Output = Result<(), ReadinessError>;

    #[inline]
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.as_mut().get_mut();
        this.entry.poll_future_direction(cx.waker(), this.direction, &mut this.waiter_id)
    }
}

impl Drop for ReadinessFuture<'_> {
    fn drop(&mut self) {
        // Normal completion clears `waiter_id`, so this only locks when a
        // pending future is dropped before completing.
        if let Some(waiter_id) = self.waiter_id.take() {
            self.entry.clear_waiter(self.direction, waiter_id);
        }
    }
}

impl<S> Drop for Registered<S>
where
    S: Source + Send + 'static,
{
    fn drop(&mut self) {
        // CloseRegistration makes entry closure panic-safe. A deregistration
        // permit is acquired only while admission is open, the first failure is
        // retained before telemetry, and the owner is woken after the scope ends.
        // Ref: docs/implementation.md, "Deregistration on drop" and
        // "First-cause failure retention and telemetry deduplication".
        let close = CloseRegistration(&self.entry);
        let Some(operation) = self.worker.begin_deregistration(self.token, &self.entry) else {
            return;
        };
        let failure = if let Err(error) = operation.registry().deregister(&mut self.source) {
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

/// Rolls back an unfinished native registration if its owner unwinds or returns.
struct RegistrationRollback<'a> {
    /// Worker that owns the provisional entry and operation permit.
    worker: &'a WorkerState,
    /// Keeps the native registry alive until the operation completes.
    registry: Option<Arc<Registry>>,
    /// Identifies the provisional entry.
    token: Token,
    /// Verifies that rollback removes the intended entry.
    entry: &'a Arc<RegistrationEntry>,
    /// Selects whether destruction performs rollback.
    armed: bool,
}

impl RegistrationRollback<'_> {
    /// Borrows the registry retained by this operation.
    fn registry(&self) -> &Registry {
        self.registry
            .as_deref()
            .expect("an unfinished registration retains its registry until its operation permit is released")
    }

    /// Commits the registration and disables rollback.
    fn commit(&mut self) {
        drop(self.registry.take());
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Skipping the permit release leaves shutdown waiting on a completed registration.")]
        self.worker.commit_registration();
        self.armed = false;
    }
}

impl Drop for RegistrationRollback<'_> {
    // #[gamma::skip(fn_value.unit, cond.always_false, tag = "timeout", reason = "Skipping rollback or closure leaks an active registration operation and blocks shutdown.")]
    fn drop(&mut self) {
        if self.armed {
            drop(self.registry.take());
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Skipping rollback leaves the provisional map entry active and blocks shutdown.")]
            self.worker.rollback_registration(self.token, self.entry);
            // #[gamma::skip(stmt.delete_call, reason = "A failed registration never escapes to a caller, so closing its private readiness entry has no additional observable effect after rollback removes it.")]
            self.entry.close();
        }
    }
}

/// Closes a registration while its owner performs drop-time cleanup.
struct CloseRegistration<'a>(&'a RegistrationEntry);

impl Drop for CloseRegistration<'_> {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Wakes the worker owner after cleanup retains a first failure.
struct WakeOwner<'a>(&'a WorkerState);

impl Drop for WakeOwner<'_> {
    // #[gamma::skip(fn_value.unit, stmt.delete_call, tag = "timeout", reason = "Dropping the wake can leave the owner waiting forever for a retained driver failure.")]
    fn drop(&mut self) {
        self.0.wake_owner();
    }
}

/// Carries replaced or unused wakers outside the readiness lock.
enum WaiterUpdate {
    /// Readiness arrived before the replacement was installed.
    Ready(Waker),
    /// Closure arrived before the replacement was installed.
    Closed(Waker),
    /// Another waiter claimed the direction before the replacement was installed.
    Concurrent(Waker),
    /// The stored waker did not change.
    Unchanged(Waker),
    /// The replacement was installed.
    Replaced(Option<Waker>),
}

/// Selects one independent readiness direction.
#[derive(Clone, Copy)]
enum Direction {
    /// Selects the state that consumes read and shared readiness signals.
    Read,
    /// Selects the state that consumes write and shared readiness signals.
    Write,
}

/// Stores one direction's waiter or coalesced readiness hint.
#[derive(Default)]
enum DirectionState {
    /// Stores neither a waiter nor readiness.
    #[default]
    Idle,
    /// Stores the pending waiter. `id` is `Some` for a [`ReadinessFuture`]
    /// waiter and `None` for a direct `poll_*_ready` waiter.
    Waiting { id: Option<u64>, waker: Waker },
    /// Stores one readiness hint.
    Ready,
}

impl DirectionState {
    /// Records one readiness hint and returns the waiter to wake.
    fn mark_ready(&mut self) -> Option<Waker> {
        match std::mem::replace(self, Self::Ready) {
            Self::Idle | Self::Ready => None,
            Self::Waiting { waker, .. } => Some(waker),
        }
    }

    /// Takes a waiter while preserving readiness.
    fn take_waiter(&mut self) -> Option<Waker> {
        match std::mem::replace(self, Self::Idle) {
            Self::Idle => None,
            Self::Waiting { waker, .. } => Some(waker),
            Self::Ready => {
                *self = Self::Ready;
                None
            }
        }
    }
}

/// Converts a Mio event into an internal signal mask.
fn event_signals(event: &mio::event::Event) -> u8 {
    readiness_signals(
        event.is_readable(),
        event.is_writable(),
        event.is_error(),
        event.is_read_closed(),
        event.is_write_closed(),
        event.is_priority(),
        event.is_aio(),
        event.is_lio(),
    )
}

/// Converts readiness predicates to an internal signal mask.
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

/// Stores readiness, waiters, and closure separately from the source.
pub(crate) struct RegistrationEntry {
    /// Protects readiness, waiters, and closure transitions.
    inner: Mutex<RegistrationInner>,
    /// Stops new source borrows during shutdown.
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
    /// Records readiness from a Mio event.
    pub(crate) fn notify(&self, event: &mio::event::Event) {
        self.notify_signals(event_signals(event));
    }

    /// Records direction-specific readiness and wakes any waiters.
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

    /// Closes readiness and wakes pending waiters.
    pub(crate) fn close(&self) {
        let (read_waiter, write_waiter) = self.close_and_take_waiters();
        // #[gamma::skip(call_result.default, reason = "wake_waiters returns unit, so replacing its result with Default::default() is an equivalent mutant.")]
        wake_waiters(<[Option<Waker>; 2]>::from((read_waiter, write_waiter)));
    }

    /// Stops source access, closes readiness, and takes pending waiters.
    pub(crate) fn close_and_take_waiters(&self) -> (Option<Waker>, Option<Waker>) {
        // The release store gates fresh source access only. It does not publish
        // completion of the later mutex-protected closure or waiter removal.
        self.closed.store(true, Ordering::Release);
        let mut inner = self.inner.lock();
        inner.closed = true;
        (inner.read.take_waiter(), inner.write.take_waiter())
    }

    /// Reports whether new source borrows are closed.
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Delivers stored read readiness before reporting registration closure.
    pub(crate) fn poll_read(&self, waker: &Waker) -> Poll<Result<(), ReadinessError>> {
        self.poll_direct_direction(waker, Direction::Read)
    }

    /// Delivers stored write readiness before reporting registration closure.
    pub(crate) fn poll_write(&self, waker: &Waker) -> Poll<Result<(), ReadinessError>> {
        self.poll_direct_direction(waker, Direction::Write)
    }

    /// Clears a pending [`ReadinessFuture`] waiter if it still owns `direction`.
    fn clear_waiter(&self, direction: Direction, my_id: u64) {
        let displaced = {
            let mut inner = self.inner.lock();
            let state = inner.direction_mut(direction);
            match state {
                DirectionState::Waiting { id: Some(stored_id), .. } if *stored_id == my_id => state.take_waiter(),
                _ => None,
            }
        };
        drop(displaced);
    }

    /// Polls one readiness direction on behalf of a [`ReadinessFuture`].
    fn poll_future_direction(&self, waker: &Waker, direction: Direction, waiter_id: &mut Option<u64>) -> Poll<Result<(), ReadinessError>> {
        loop {
            let replace = {
                let mut inner = self.inner.lock();
                let closed = inner.closed;
                let state = inner.direction_mut(direction);
                match state {
                    DirectionState::Ready => {
                        *state = DirectionState::Idle;
                        *waiter_id = None;
                        return Poll::Ready(Ok(()));
                    }
                    // #[gamma::skip(match_guard.always_false, reason = "The second lock rechecks closure after cloning, so skipping this earlier fast check produces the same poll result.")]
                    _ if closed => {
                        *waiter_id = None;
                        return Poll::Ready(Err(ReadinessError::from(RegistrationClosed::new())));
                    }
                    DirectionState::Waiting { id, waker: waiter } => {
                        if waiter_id.is_some() && *id == *waiter_id {
                            !waiter.will_wake(waker)
                        } else {
                            *waiter_id = None;
                            return Poll::Ready(Err(ReadinessError::from(ConcurrentReadinessWaiter::new())));
                        }
                    }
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
                let next_id = *waiter_id;
                match inner.direction_mut(direction) {
                    DirectionState::Ready => WaiterUpdate::Ready(replacement),
                    _ if closed => {
                        *waiter_id = None;
                        WaiterUpdate::Closed(replacement)
                    }
                    // #[gamma::skip(match_guard.always_false, reason = "Replacing an equivalent waiter is permitted and preserves the returned Pending result.")]
                    DirectionState::Waiting { id, waker: waiter } if next_id.is_some() && *id == next_id && waiter.will_wake(waker) => {
                        WaiterUpdate::Unchanged(replacement)
                    }
                    DirectionState::Waiting { id, waker: waiter } if next_id.is_some() && *id == next_id => {
                        WaiterUpdate::Replaced(Some(std::mem::replace(waiter, replacement)))
                    }
                    DirectionState::Waiting { .. } => {
                        *waiter_id = None;
                        WaiterUpdate::Concurrent(replacement)
                    }
                    DirectionState::Idle => {
                        let id = next_id.unwrap_or_else(|| inner.allocate_waiter_id());
                        *waiter_id = Some(id);
                        *inner.direction_mut(direction) = DirectionState::Waiting {
                            id: Some(id),
                            waker: replacement,
                        };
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
                    return Poll::Ready(Err(ReadinessError::from(RegistrationClosed::new())));
                }
                WaiterUpdate::Concurrent(unused) => {
                    drop(unused);
                    return Poll::Ready(Err(ReadinessError::from(ConcurrentReadinessWaiter::new())));
                }
                WaiterUpdate::Replaced(displaced) => {
                    drop(displaced);
                    return Poll::Pending;
                }
            }
        }
    }

    /// Polls one readiness direction via `poll_read_ready` / `poll_write_ready`.
    fn poll_direct_direction(&self, waker: &Waker, direction: Direction) -> Poll<Result<(), ReadinessError>> {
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
                    _ if closed => return Poll::Ready(Err(ReadinessError::from(RegistrationClosed::new()))),
                    DirectionState::Waiting { id: Some(_), .. } => {
                        return Poll::Ready(Err(ReadinessError::from(ConcurrentReadinessWaiter::new())));
                    }
                    DirectionState::Waiting { id: None, waker: waiter } => !waiter.will_wake(waker),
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
                    DirectionState::Waiting { id: Some(_), .. } => WaiterUpdate::Concurrent(replacement),
                    // #[gamma::skip(match_guard.always_false, reason = "Replacing an equivalent waiter is permitted and preserves the returned Pending result.")]
                    DirectionState::Waiting { id: None, waker: waiter } if waiter.will_wake(waker) => WaiterUpdate::Unchanged(replacement),
                    DirectionState::Waiting { id: None, waker: waiter } => {
                        WaiterUpdate::Replaced(Some(std::mem::replace(waiter, replacement)))
                    }
                    DirectionState::Idle => {
                        *state = DirectionState::Waiting {
                            id: None,
                            waker: replacement,
                        };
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
                    return Poll::Ready(Err(ReadinessError::from(RegistrationClosed::new())));
                }
                WaiterUpdate::Concurrent(unused) => {
                    drop(unused);
                    return Poll::Ready(Err(ReadinessError::from(ConcurrentReadinessWaiter::new())));
                }
                WaiterUpdate::Replaced(displaced) => {
                    drop(displaced);
                    return Poll::Pending;
                }
            }
        }
    }
}

/// Wakes extracted waiters and continues if a wake panics.
pub(crate) fn wake_waiters(waiters: impl IntoIterator<Item = Option<Waker>>) {
    let mut wake_waiters = WakeWaiters {
        remaining: waiters.into_iter(),
    };
    wake_waiters.wake_all();
}

/// Continues waking remaining waiters if an earlier wake panics.
struct WakeWaiters<I>
where
    I: Iterator<Item = Option<Waker>>,
{
    /// Contains waiters that have not received a wake.
    remaining: I,
}

impl<I> WakeWaiters<I>
where
    I: Iterator<Item = Option<Waker>>,
{
    /// Wakes every remaining waiter.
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

/// Protects per-direction readiness and closure for one registration.
#[derive(Default)]
struct RegistrationInner {
    /// Stores read readiness and its waiter.
    read: DirectionState,
    /// Stores write readiness and its waiter.
    write: DirectionState,
    /// Allocates unique waiter identifiers for pending [`ReadinessFuture`] instances.
    next_waiter_id: u64,
    /// Marks readiness as closed.
    closed: bool,
}

impl RegistrationInner {
    /// Allocates the next waiter identifier.
    fn allocate_waiter_id(&mut self) -> u64 {
        let id = self.next_waiter_id;
        self.next_waiter_id = self.next_waiter_id.wrapping_add(1);
        id
    }

    /// Selects the readiness state for one direction.
    fn direction_mut(&mut self, direction: Direction) -> &mut DirectionState {
        match direction {
            Direction::Read => &mut self.read,
            Direction::Write => &mut self.write,
        }
    }
}

/// Registers a source and rolls back incomplete native registration.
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
    let registry = worker.begin_registration(token, Arc::clone(&entry)).map_err(|error| {
        let error = RegisterError::from(error);
        worker.report_source_failure(SourceOperation::Registration, &error);
        error
    })?;
    let mut rollback = RegistrationRollback {
        worker: &worker,
        registry: Some(registry),
        token,
        entry: &entry,
        // #[gamma::skip(literal.bool_flip, tag = "timeout", reason = "Treating a new registration transaction as committed can skip rollback during registration failure.")]
        armed: true,
    };
    if let Err(error) = rollback.registry().register(&mut source, token, interest) {
        drop(rollback);
        let error = RegisterError::from(SourceRegistrationFailed::from(error));
        worker.report_source_failure(SourceOperation::Registration, &error);
        return Err(error);
    }

    // #[gamma::skip(literal.bool_flip, tag = "timeout", reason = "Reporting a successful native registration as unsuccessful can make the registration rollback path block shutdown.")]
    if !worker.finish_registration(token, &entry, true) {
        let failure = if let Err(error) = rollback.registry().deregister(&mut source) {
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
    use std::cell::Cell;
    use std::marker::PhantomData;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc as StdArc, Mutex as StdMutex, mpsc};
    use std::task::{Poll as StdPoll, RawWaker, RawWakerVTable, Wake, Waker};
    use std::time::Duration;

    use mio::event::Source;
    use mio::{Events, Interest, Poll, Registry, Token};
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
            if read {
                assert!(matches!(state.poll_read(Waker::noop()), StdPoll::Ready(Ok(()))));
            } else {
                assert!(state.poll_read(Waker::noop()).is_pending());
            }
            if write {
                assert!(matches!(state.poll_write(Waker::noop()), StdPoll::Ready(Ok(()))));
            } else {
                assert!(state.poll_write(Waker::noop()).is_pending());
            }
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn readable_mio_event_does_not_wake_a_write_waiter() {
        let mut poll = Poll::new().unwrap();
        let waker = mio::Waker::new(poll.registry(), Token(0)).unwrap();
        let mut events = Events::with_capacity(1);
        waker.wake().unwrap();
        poll.poll(&mut events, Some(Duration::ZERO)).unwrap();
        let event = events.iter().next().unwrap();
        assert!(event.is_readable());
        assert!(!event.is_writable());
        assert!(!event.is_error());
        assert!(!event.is_read_closed());
        assert!(!event.is_write_closed());
        assert!(!event.is_priority());
        assert!(!event.is_aio());
        assert!(!event.is_lio());
        assert_eq!(super::event_signals(event), super::READABLE);

        let state = RegistrationEntry::default();
        let write_wake = StdArc::new(WakeCount::default());
        assert!(state.poll_write(&Waker::from(StdArc::clone(&write_wake))).is_pending());

        state.notify(event);

        assert_eq!(write_wake.count(), 0);
        assert!(state.poll_write(Waker::noop()).is_pending());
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
    fn writable_mio_event_does_not_wake_a_read_waiter() {
        let state = RegistrationEntry::default();
        let read = StdArc::new(WakeCount::default());
        assert!(state.poll_read(&Waker::from(StdArc::clone(&read))).is_pending());

        state.notify_signals(WRITABLE);

        assert_eq!(read.count(), 0);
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
    fn readiness_futures_are_send_without_a_sync_source() {
        fn assert_send(_: impl Send) {}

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
        let registration = super::Registered::new(NotSyncSource::default(), worker, token, entry);

        assert_send(registration.read_ready());
        assert_send(registration.write_ready());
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
                    .any(|(name, value)| { name == "io.driver.operation" && value == observed::Value::from(operation.to_owned()) }))
                .count(),
            1
        );
    }

    /// Holds native registration open so tests can establish a shutdown race.
    struct BlockingSource {
        /// Test channel that observes entry into native registration.
        entered_tx: mpsc::Sender<()>,
        /// Test channel that controls completion of native registration.
        release_rx: mpsc::Receiver<()>,
        /// Test channel that reports the unregistering thread.
        deregister_tx: mpsc::Sender<std::thread::ThreadId>,
        /// Selects the scripted deregistration outcome.
        fail_deregister: bool,
    }

    /// Panics during native deregistration to exercise panic-safe closure.
    struct PanickingDeregisterSource;

    /// Models a source that can move between threads but cannot be shared.
    #[derive(Default)]
    struct NotSyncSource {
        /// Prevents `Sync` through the source's owned state.
        _not_sync: PhantomData<Cell<()>>,
    }

    impl Source for NotSyncSource {
        fn register(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> std::io::Result<()> {
            Ok(())
        }

        fn reregister(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> std::io::Result<()> {
            Ok(())
        }

        fn deregister(&mut self, _registry: &Registry) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Holds drop-time deregistration open to exercise shutdown coordination.
    struct BlockingDeregisterSource {
        /// Test channel that observes entry into native deregistration.
        entered_tx: mpsc::Sender<()>,
        /// Test channel that controls deregistration completion.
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

    /// Records a wake and then panics to verify the remaining cleanup path.
    struct PanickingWake {
        /// Counts wake invocations for the test's cleanup assertion.
        count: AtomicUsize,
        /// Scripted payload that distinguishes the panicking waiter.
        payload: &'static str,
    }

    impl PanickingWake {
        /// Creates a waiter with the supplied panic payload.
        fn new(payload: &'static str) -> Self {
            Self {
                count: AtomicUsize::new(0),
                payload,
            }
        }

        /// Reports the number of recorded wake attempts.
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

    /// Triggers a scripted state transition when the raw waker is cloned.
    struct PanicDropCloneHook {
        /// Clone action shared once by all raw waker copies.
        action: StdMutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    /// Owns one raw waker allocation for clone and drop-path tests.
    struct PanicDropRawWaker {
        /// Clone hook retained by each raw allocation.
        hook: StdArc<PanicDropCloneHook>,
        /// Selects whether destroying this allocation runs the scripted panic.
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
