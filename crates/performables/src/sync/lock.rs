// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::UnsafeCell;
use std::fmt;
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll};

use super::{Async, Mode, Sync};

mod hal;
mod native;

use super::panic_poisoned;
use super::wait_queue::{WaitQueue, Waiter, block_on};
use crate::Error;
use crate::telemetry::{self, EventKind};

const WRITER: usize = 1 << (usize::BITS - 1);
const WAITERS: usize = WRITER >> 1;
const READERS: usize = WAITERS - 1;

/// A reader-writer lock with a compile-time synchronization strategy.
///
/// The default [`Sync`] mode uses a compact native blocking lock. Select
/// [`Async`] to additionally use [`read_async`](RwLock::read_async) and
/// [`write_async`](RwLock::write_async).
///
/// Uncontended reads and writes use atomic operations and do not allocate.
/// Windows and Linux use crate-owned atomic state with address-based parking;
/// other targets retain the standard library's blocking backend.
/// The lock is poisoned when an exclusive write guard is dropped during an
/// unwind that began after the guard was acquired. Read guards never poison it.
pub struct RwLock<T: ?Sized, M: Mode = Sync> {
    // As for Mutex, a common UnsafeCell permits generic const construction
    // without per-mode constructor ambiguity. Each sealed strategy retains
    // native or atomic ownership evidence before accessing this cell.
    raw: M::RwLockState,
    value: UnsafeCell<T>,
}

/// Internal synchronous reader-writer lock state.
#[doc(hidden)]
#[derive(Debug)]
pub struct StateSync {
    inner: hal::RwLock,
}

impl StateSync {
    pub(super) const fn new() -> Self {
        Self { inner: hal::RwLock::new() }
    }
}

/// Internal evidence of synchronous shared ownership.
#[doc(hidden)]
#[derive(Debug)]
pub struct ReadGuardSync<'a> {
    inner: hal::ReadGuard<'a>,
}

/// Internal evidence of synchronous exclusive ownership.
#[doc(hidden)]
#[derive(Debug)]
pub struct WriteGuardSync<'a> {
    inner: hal::WriteGuard<'a>,
}

/// Internal asynchronous reader-writer lock ownership state.
#[doc(hidden)]
#[derive(Debug)]
pub struct StateAsync {
    state: AtomicUsize,
    poisoned: AtomicBool,
    waiters: WaitQueue,
}

impl StateAsync {
    #[cfg_attr(coverage_nightly, coverage(off))] // Evaluated only by the Async Mode associated constant.
    pub(super) const fn new() -> Self {
        Self {
            state: AtomicUsize::new(0),
            poisoned: AtomicBool::new(false),
            waiters: WaitQueue::new(),
        }
    }
}

// SAFETY: ownership of `T` can move with the lock when `T: Send`.
unsafe impl<T: ?Sized + Send, M: Mode> Send for RwLock<T, M> {}
// SAFETY: shared access requires `T: Sync`; exclusive access is serialized.
unsafe impl<T: ?Sized + Send + std::marker::Sync, M: Mode> std::marker::Sync for RwLock<T, M> {}

impl<T, M: Mode> RwLock<T, M> {
    /// Creates an unlocked reader-writer lock containing `value`.
    #[must_use]
    pub const fn new(value: T) -> Self {
        Self {
            raw: M::RWLOCK_INIT,
            value: UnsafeCell::new(value),
        }
    }
}

#[expect(clippy::type_complexity, reason = "poison errors retain the acquired mode-specific guard")]
impl<T: ?Sized, M: Mode> RwLock<T, M> {
    /// Blocks until shared access is acquired.
    ///
    /// Do not block an executor thread needed to release a conflicting guard.
    ///
    /// # Panics
    ///
    /// Panics after acquisition if a writer poisoned the lock.
    /// Panics if native parking fails or too many readers hold the lock.
    #[track_caller]
    pub fn read(&self) -> RwLockReadGuard<'_, T, M> {
        match self.read_result() {
            Ok(guard) => guard,
            Err(error) => panic_poisoned(&error),
        }
    }

    /// Blocks for shared access, returning a usable guard on poison.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] containing the acquired guard when poisoned.
    #[track_caller]
    pub fn read_result(&self) -> Result<RwLockReadGuard<'_, T, M>, Error<RwLockReadGuard<'_, T, M>>> {
        M::rwlock_read(self)
    }

    /// Attempts shared access without waiting.
    ///
    /// # Panics
    ///
    /// Panics after a successful acquisition if the lock is poisoned.
    #[must_use]
    #[track_caller]
    pub fn try_read(&self) -> Option<RwLockReadGuard<'_, T, M>> {
        match self.try_read_result() {
            Ok(guard) => guard,
            Err(error) => panic_poisoned(&error),
        }
    }

    /// Attempts shared access without waiting, returning a usable guard on poison.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] containing the acquired guard when poisoned.
    #[track_caller]
    pub fn try_read_result(&self) -> Result<Option<RwLockReadGuard<'_, T, M>>, Error<RwLockReadGuard<'_, T, M>>> {
        M::rwlock_try_read(self)
    }

    /// Blocks until exclusive access is acquired.
    ///
    /// Do not block an executor thread needed to release a conflicting guard.
    ///
    /// # Panics
    ///
    /// Panics after acquisition if a writer poisoned the lock.
    /// Panics if native parking fails.
    #[track_caller]
    pub fn write(&self) -> RwLockWriteGuard<'_, T, M> {
        match self.write_result() {
            Ok(guard) => guard,
            Err(error) => panic_poisoned(&error),
        }
    }

    /// Blocks for exclusive access, returning a usable guard on poison.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] containing the acquired guard when poisoned.
    #[track_caller]
    pub fn write_result(&self) -> Result<RwLockWriteGuard<'_, T, M>, Error<RwLockWriteGuard<'_, T, M>>> {
        M::rwlock_write(self)
    }

    /// Attempts exclusive access without waiting.
    ///
    /// # Panics
    ///
    /// Panics after a successful acquisition if the lock is poisoned.
    #[must_use]
    #[track_caller]
    pub fn try_write(&self) -> Option<RwLockWriteGuard<'_, T, M>> {
        match self.try_write_result() {
            Ok(guard) => guard,
            Err(error) => panic_poisoned(&error),
        }
    }

    /// Attempts exclusive access without waiting, returning a usable guard on poison.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] containing the acquired guard when poisoned.
    #[track_caller]
    pub fn try_write_result(&self) -> Result<Option<RwLockWriteGuard<'_, T, M>>, Error<RwLockWriteGuard<'_, T, M>>> {
        M::rwlock_try_write(self)
    }

    /// Returns whether a writer poisoned this lock.
    #[must_use]
    pub fn is_poisoned(&self) -> bool {
        M::rwlock_is_poisoned(self)
    }

    /// Clears poisoning after the protected value has been repaired.
    #[track_caller]
    pub fn clear_poison(&self) {
        M::rwlock_clear_poison(self);
    }

    #[track_caller]
    fn record(&self, kind: EventKind) {
        telemetry::record(kind, std::ptr::from_ref(self).cast::<()>());
    }

    fn record_at(&self, kind: EventKind, location: &'static std::panic::Location<'static>) {
        telemetry::record_at(kind, std::ptr::from_ref(self).cast::<()>(), location);
    }

    fn record_without_location(&self, kind: EventKind) {
        telemetry::record_without_location(kind, std::ptr::from_ref(self).cast::<()>());
    }
}

impl<T, M: Mode> RwLock<T, M> {
    /// Consumes the lock and returns its value.
    #[must_use]
    pub fn into_inner(self) -> T {
        self.value.into_inner()
    }

    /// Returns mutable access without locking because the lock is exclusively borrowed.
    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }
}

#[expect(clippy::type_complexity, reason = "poison errors retain the acquired asynchronous guard")]
impl<T: ?Sized> RwLock<T, Async> {
    /// Returns a future that acquires shared access.
    ///
    /// # Panics
    ///
    /// Polling the returned future panics after acquiring the lock if a writer
    /// poisoned it.
    #[track_caller]
    pub fn read_async(&self) -> RwLockRead<'_, T> {
        RwLockRead {
            result: RwLockReadFuture::new(self, std::panic::Location::caller()),
        }
    }

    /// Returns a future that acquires shared access and reports poisoning.
    #[expect(
        clippy::future_not_send,
        reason = "local executors can use locks containing non-Send or non-Sync values"
    )]
    #[track_caller]
    pub fn read_async_result(
        &self,
    ) -> impl Future<Output = Result<RwLockReadGuard<'_, T, Async>, Error<RwLockReadGuard<'_, T, Async>>>> + fmt::Debug {
        RwLockReadFuture::new(self, std::panic::Location::caller())
    }

    /// Returns a future that acquires exclusive access.
    ///
    /// # Panics
    ///
    /// Polling the returned future panics after acquiring the lock if a writer
    /// poisoned it.
    #[track_caller]
    pub fn write_async(&self) -> RwLockWrite<'_, T> {
        RwLockWrite {
            result: RwLockWriteFuture::new(self, std::panic::Location::caller()),
        }
    }

    /// Returns a future that acquires exclusive access and reports poisoning.
    #[expect(
        clippy::future_not_send,
        reason = "local executors can use locks containing non-Send or non-Sync values"
    )]
    #[track_caller]
    pub fn write_async_result(
        &self,
    ) -> impl Future<Output = Result<RwLockWriteGuard<'_, T, Async>, Error<RwLockWriteGuard<'_, T, Async>>>> + fmt::Debug {
        RwLockWriteFuture::new(self, std::panic::Location::caller())
    }

    /// Blocks until shared access is acquired and reports poisoning.
    ///
    /// The uncontended path does not allocate. This method must not be called
    /// from an executor thread that is required to release a conflicting guard.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] with the acquired read guard if a writer
    /// poisoned the lock.
    #[track_caller]
    pub(super) fn read_result_inner(&self) -> Result<RwLockReadGuard<'_, T, Async>, Error<RwLockReadGuard<'_, T, Async>>> {
        if self.try_acquire_read() {
            return self.acquired_read(std::panic::Location::caller());
        }

        self.wait_read_with_recorded_contention(block_on)
    }

    #[track_caller]
    fn wait_read_with_recorded_contention<'a, R>(&'a self, wait: impl FnOnce(RwLockReadFuture<'a, T>) -> R) -> R {
        let location = std::panic::Location::caller();
        self.record_at(EventKind::RwLockReadContention, location);
        wait(RwLockReadFuture {
            lock: self,
            waiter: None,
            contention_recorded: true,
            location,
        })
    }

    /// Blocks until exclusive access is acquired and reports poisoning.
    ///
    /// The uncontended path does not allocate. This method must not be called
    /// from an executor thread that is required to release a conflicting guard.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] with the acquired write guard if a writer
    /// poisoned the lock.
    #[track_caller]
    pub(super) fn write_result_inner(&self) -> Result<RwLockWriteGuard<'_, T, Async>, Error<RwLockWriteGuard<'_, T, Async>>> {
        self.write_result_with(block_on)
    }

    #[track_caller]
    fn write_result_with<'a>(
        &'a self,
        wait: impl FnOnce(RwLockWriteFuture<'a, T>) -> Result<RwLockWriteGuard<'a, T, Async>, Error<RwLockWriteGuard<'a, T, Async>>>,
    ) -> Result<RwLockWriteGuard<'a, T, Async>, Error<RwLockWriteGuard<'a, T, Async>>> {
        let location = std::panic::Location::caller();
        if self.try_acquire_write() {
            return self.acquired_write(location);
        }

        self.record_at(EventKind::RwLockWriteContention, location);
        wait(RwLockWriteFuture {
            lock: self,
            waiter: None,
            contention_recorded: true,
            location,
        })
    }

    /// Attempts to acquire shared access without waiting and reports poisoning.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] with the acquired read guard if the lock was
    /// successfully acquired after a writer poisoned it.
    #[track_caller]
    pub(super) fn try_read_result_inner(&self) -> Result<Option<RwLockReadGuard<'_, T, Async>>, Error<RwLockReadGuard<'_, T, Async>>> {
        if self.try_acquire_read() {
            self.acquired_read(std::panic::Location::caller()).map(Some)
        } else {
            self.record(EventKind::RwLockReadContention);
            Ok(None)
        }
    }

    /// Attempts to acquire exclusive access without waiting and reports poisoning.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] with the acquired write guard if the lock was
    /// successfully acquired after a writer poisoned it.
    #[track_caller]
    pub(super) fn try_write_result_inner(&self) -> Result<Option<RwLockWriteGuard<'_, T, Async>>, Error<RwLockWriteGuard<'_, T, Async>>> {
        if self.try_acquire_write() {
            self.acquired_write(std::panic::Location::caller()).map(Some)
        } else {
            self.record(EventKind::RwLockWriteContention);
            Ok(None)
        }
    }

    /// Returns whether the reader-writer lock is poisoned.
    ///
    /// The value can change immediately after this method returns when another
    /// thread holds the lock for writing.
    #[must_use]
    pub(super) fn is_poisoned_inner(&self) -> bool {
        self.raw.poisoned.load(Ordering::Acquire)
    }

    /// Clears the lock's poison state after the protected value is repaired.
    #[track_caller]
    pub(super) fn clear_poison_inner(&self) {
        // AcqRel pairs with poison observations and publishes the cleared state
        // to acquisitions that subsequently check it.
        if self.raw.poisoned.swap(false, Ordering::AcqRel) {
            self.record(EventKind::LockPoisonCleared);
        }
    }

    fn try_acquire_read(&self) -> bool {
        // A speculative increment can carry a saturated reader count into
        // WAITERS before rollback. Only enqueue may set that bit, after the
        // lazy wait-queue state is published, so reject overflow before writing.
        self.raw
            .state
            .try_update(Ordering::Acquire, Ordering::Relaxed, |state| {
                (state & WRITER == 0 && state & READERS != READERS).then(|| state + 1)
            })
            .is_ok()
    }

    fn try_acquire_write(&self) -> bool {
        match self.raw.state.compare_exchange(0, WRITER, Ordering::Acquire, Ordering::Relaxed) {
            Ok(_) => true,
            Err(WAITERS) => self
                .raw
                .state
                .compare_exchange(WAITERS, WAITERS + WRITER, Ordering::Acquire, Ordering::Relaxed)
                .is_ok(),
            Err(_) => false,
        }
    }

    fn acquired_read(
        &self,
        location: &'static std::panic::Location<'static>,
    ) -> Result<RwLockReadGuard<'_, T, Async>, Error<RwLockReadGuard<'_, T, Async>>> {
        self.record_at(EventKind::RwLockReadAccess, location);
        let guard = RwLockReadGuard {
            lock: self,
            raw: (),
            marker: PhantomData,
        };
        if self.is_poisoned() {
            self.record_at(EventKind::LockPoisonObserved, location);
            Err(Error::poisoned(guard))
        } else {
            Ok(guard)
        }
    }

    fn acquired_write(
        &self,
        location: &'static std::panic::Location<'static>,
    ) -> Result<RwLockWriteGuard<'_, T, Async>, Error<RwLockWriteGuard<'_, T, Async>>> {
        self.record_at(EventKind::RwLockWriteAccess, location);
        let guard = RwLockWriteGuard {
            lock: self,
            panicking_at_acquisition: std::thread::panicking(),
            raw: (),
            marker: PhantomData,
        };
        if self.is_poisoned() {
            self.record_at(EventKind::LockPoisonObserved, location);
            Err(Error::poisoned(guard))
        } else {
            Ok(guard)
        }
    }

    fn poison(&self) {
        // Release publishes the poison transition before any later Acquire
        // observation; the lock's release/acquire pair orders the protected data.
        if self
            .raw
            .poisoned
            .compare_exchange(false, true, Ordering::Release, Ordering::Relaxed)
            .is_ok()
        {
            self.record_without_location(EventKind::LockPoisoned);
        }
    }

    fn unlock_read(&self) {
        let previous = self.raw.state.fetch_sub(1, Ordering::Release);
        if previous & READERS == 1 && previous & WAITERS == WAITERS {
            self.wake_waiters();
        }
        self.record_without_location(EventKind::RwLockReadRelease);
    }

    fn unlock_write(&self) {
        let previous = self.raw.state.fetch_and(!WRITER, Ordering::Release);
        if previous & WAITERS == WAITERS {
            self.wake_waiters();
        }
        self.record_without_location(EventKind::RwLockWriteRelease);
    }

    fn wake_waiters(&self) {
        self.raw.waiters.wake_all_marked(|| {
            self.raw.state.fetch_and(!WAITERS, Ordering::Release);
        });
    }
}

impl<T: Default, M: Mode> Default for RwLock<T, M> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: ?Sized + fmt::Debug, M: Mode> fmt::Debug for RwLock<T, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("RwLock");
        match self.try_read_result() {
            Ok(Some(value)) => debug.field("value", &&*value).field("poisoned", &false),
            Ok(None) => debug.field("value", &"<write-locked>").field("poisoned", &self.is_poisoned()),
            Err(error) => debug.field("value", &&**error.get_ref()).field("poisoned", &true),
        };
        debug.finish()
    }
}

/// A future that acquires shared access to an [`RwLock`].
#[derive(Debug)]
#[must_use = "futures do nothing unless polled or awaited"]
pub struct RwLockRead<'a, T: ?Sized> {
    result: RwLockReadFuture<'a, T>,
}

impl<'a, T: ?Sized> Future for RwLockRead<'a, T> {
    type Output = RwLockReadGuard<'a, T, Async>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match Pin::new(&mut self.result).poll(cx) {
            Poll::Ready(Ok(guard)) => Poll::Ready(guard),
            Poll::Ready(Err(error)) => panic_poisoned(&error),
            Poll::Pending => Poll::Pending,
        }
    }
}

#[must_use = "futures do nothing unless polled or awaited"]
struct RwLockReadFuture<'a, T: ?Sized> {
    lock: &'a RwLock<T, Async>,
    waiter: Option<Arc<Waiter>>,
    contention_recorded: bool,
    location: &'static std::panic::Location<'static>,
}

impl<'a, T: ?Sized> Future for RwLockReadFuture<'a, T> {
    type Output = Result<RwLockReadGuard<'a, T, Async>, Error<RwLockReadGuard<'a, T, Async>>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.lock.try_acquire_read() {
            if let Some(waiter) = self.waiter.take() {
                self.lock.raw.waiters.cancel_marked(&waiter, || {
                    self.lock.raw.state.fetch_and(!WAITERS, Ordering::Release);
                });
            }
            return Poll::Ready(self.lock.acquired_read(self.location));
        }

        if self.contention_recorded {
            return self.poll_registered(cx);
        }
        self.lock.record_at(EventKind::RwLockReadContention, self.location);
        self.contention_recorded = true;
        self.poll_registered(cx)
    }
}

#[expect(
    clippy::type_complexity,
    reason = "polling retains an acquired guard on both successful and poisoned acquisition"
)]
impl<'a, T: ?Sized> RwLockReadFuture<'a, T> {
    const fn new(lock: &'a RwLock<T, Async>, location: &'static std::panic::Location<'static>) -> Self {
        Self {
            lock,
            waiter: None,
            contention_recorded: false,
            location,
        }
    }

    fn poll_registered(&mut self, cx: &Context<'_>) -> Poll<Result<RwLockReadGuard<'a, T, Async>, Error<RwLockReadGuard<'a, T, Async>>>> {
        let lock = self.lock;
        let waiter = Waiter::registered(&mut self.waiter, cx.waker());
        if lock.raw.waiters.enqueue_if_needed_marked(
            &waiter,
            || {
                lock.raw.state.fetch_or(WAITERS, Ordering::Release);
            },
            || lock.try_acquire_read(),
            || {
                lock.raw.state.fetch_and(!WAITERS, Ordering::Release);
            },
        ) {
            self.waiter.take();
            Poll::Ready(lock.acquired_read(self.location))
        } else {
            Poll::Pending
        }
    }
}

impl<T: ?Sized> fmt::Debug for RwLockReadFuture<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RwLockReadFuture").finish_non_exhaustive()
    }
}

impl<T: ?Sized> Drop for RwLockReadFuture<'_, T> {
    fn drop(&mut self) {
        if let Some(waiter) = &self.waiter {
            self.lock.raw.waiters.cancel_marked(waiter, || {
                self.lock.raw.state.fetch_and(!WAITERS, Ordering::Release);
            });
        }
    }
}

/// A future that acquires exclusive access to an [`RwLock`].
#[derive(Debug)]
#[must_use = "futures do nothing unless polled or awaited"]
pub struct RwLockWrite<'a, T: ?Sized> {
    result: RwLockWriteFuture<'a, T>,
}

impl<'a, T: ?Sized> Future for RwLockWrite<'a, T> {
    type Output = RwLockWriteGuard<'a, T, Async>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match Pin::new(&mut self.result).poll(cx) {
            Poll::Ready(Ok(guard)) => Poll::Ready(guard),
            Poll::Ready(Err(error)) => panic_poisoned(&error),
            Poll::Pending => Poll::Pending,
        }
    }
}

#[must_use = "futures do nothing unless polled or awaited"]
struct RwLockWriteFuture<'a, T: ?Sized> {
    lock: &'a RwLock<T, Async>,
    waiter: Option<Arc<Waiter>>,
    contention_recorded: bool,
    location: &'static std::panic::Location<'static>,
}

impl<'a, T: ?Sized> Future for RwLockWriteFuture<'a, T> {
    type Output = Result<RwLockWriteGuard<'a, T, Async>, Error<RwLockWriteGuard<'a, T, Async>>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.lock.try_acquire_write() {
            if let Some(waiter) = self.waiter.take() {
                self.lock.raw.waiters.cancel_marked(&waiter, || {
                    self.lock.raw.state.fetch_and(!WAITERS, Ordering::Release);
                });
            }
            return Poll::Ready(self.lock.acquired_write(self.location));
        }

        if self.contention_recorded {
            return self.poll_registered(cx);
        }
        self.lock.record_at(EventKind::RwLockWriteContention, self.location);
        self.contention_recorded = true;
        self.poll_registered(cx)
    }
}

#[expect(
    clippy::type_complexity,
    reason = "polling retains an acquired guard on both successful and poisoned acquisition"
)]
impl<'a, T: ?Sized> RwLockWriteFuture<'a, T> {
    const fn new(lock: &'a RwLock<T, Async>, location: &'static std::panic::Location<'static>) -> Self {
        Self {
            lock,
            waiter: None,
            contention_recorded: false,
            location,
        }
    }

    fn poll_registered(&mut self, cx: &Context<'_>) -> Poll<Result<RwLockWriteGuard<'a, T, Async>, Error<RwLockWriteGuard<'a, T, Async>>>> {
        let lock = self.lock;
        let waiter = Waiter::registered(&mut self.waiter, cx.waker());
        if lock.raw.waiters.enqueue_if_needed_marked(
            &waiter,
            || {
                lock.raw.state.fetch_or(WAITERS, Ordering::Release);
            },
            || lock.try_acquire_write(),
            || {
                lock.raw.state.fetch_and(!WAITERS, Ordering::Release);
            },
        ) {
            self.waiter.take();
            Poll::Ready(lock.acquired_write(self.location))
        } else {
            Poll::Pending
        }
    }
}

impl<T: ?Sized> fmt::Debug for RwLockWriteFuture<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RwLockWriteFuture").finish_non_exhaustive()
    }
}

impl<T: ?Sized> Drop for RwLockWriteFuture<'_, T> {
    fn drop(&mut self) {
        if let Some(waiter) = &self.waiter {
            self.lock.raw.waiters.cancel_marked(waiter, || {
                self.lock.raw.state.fetch_and(!WAITERS, Ordering::Release);
            });
        }
    }
}

/// Shared ownership of an [`RwLock`] using the same synchronization mode.
///
/// Native [`Sync`] guards cannot be transferred to another thread.
///
/// ```compile_fail
/// use performables::sync::lock::RwLock;
/// let lock = RwLock::<u64>::new(7);
/// let guard = lock.read();
/// std::thread::scope(|scope| {
///     scope.spawn(move || drop(guard));
/// });
/// ```
pub struct RwLockReadGuard<'a, T: ?Sized, M: Mode = Sync> {
    lock: &'a RwLock<T, M>,
    raw: M::RwLockReadGuard<'a>,
    marker: PhantomData<&'a T>,
}

impl<T: ?Sized, M: Mode> Deref for RwLockReadGuard<'_, T, M> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the sealed strategy acquires shared ownership before
        // constructing this guard; that ownership excludes all writers.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T: ?Sized> RwLockReadGuard<'_, T, Async> {
    pub(super) fn release_inner(&self) {
        self.lock.unlock_read();
    }
}

impl<T: ?Sized, M: Mode> Drop for RwLockReadGuard<'_, T, M> {
    fn drop(&mut self) {
        M::rwlock_release_read(self, super::sealed::Release::new());
    }
}

impl<T: ?Sized + fmt::Debug, M: Mode> fmt::Debug for RwLockReadGuard<'_, T, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

impl<T: ?Sized + fmt::Display, M: Mode> fmt::Display for RwLockReadGuard<'_, T, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&**self, f)
    }
}

/// Exclusive ownership of an [`RwLock`] using the same synchronization mode.
///
/// Native [`Sync`] guards cannot be transferred to another thread.
///
/// ```compile_fail
/// use performables::sync::lock::RwLock;
/// let lock = RwLock::<u64>::new(7);
/// let guard = lock.write();
/// std::thread::scope(|scope| {
///     scope.spawn(move || drop(guard));
/// });
/// ```
pub struct RwLockWriteGuard<'a, T: ?Sized, M: Mode = Sync> {
    lock: &'a RwLock<T, M>,
    raw: M::RwLockWriteGuard<'a>,
    panicking_at_acquisition: bool,
    marker: PhantomData<&'a mut T>,
}

impl<T: ?Sized, M: Mode> Deref for RwLockWriteGuard<'_, T, M> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: only the sealed strategies construct this guard, after
        // acquiring exclusive ownership of the raw lock.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T: ?Sized, M: Mode> DerefMut for RwLockWriteGuard<'_, T, M> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: exclusive lock ownership excludes other guards, and &mut
        // self excludes simultaneous access through this guard.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T: ?Sized> RwLockWriteGuard<'_, T, Async> {
    pub(super) fn release_inner(&self) {
        if !self.panicking_at_acquisition && std::thread::panicking() {
            self.lock.poison();
        }
        self.lock.unlock_write();
    }
}

impl<T: ?Sized, M: Mode> Drop for RwLockWriteGuard<'_, T, M> {
    fn drop(&mut self) {
        M::rwlock_release_write(self, super::sealed::Release::new());
    }
}

impl<T: ?Sized + fmt::Debug, M: Mode> fmt::Debug for RwLockWriteGuard<'_, T, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

impl<T: ?Sized + fmt::Display, M: Mode> fmt::Display for RwLockWriteGuard<'_, T, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&**self, f)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use crate::telemetry_test_util::EventCapture;

    #[test]
    #[cfg(any(test, feature = "seismograph"))]
    fn blocking_async_rwlock_pre_records_each_contention_once_before_waiting() {
        use seismograph::recorder::event::EventKind as RecordedKind;

        let capture = EventCapture::new();
        let lock = super::RwLock::<_, crate::sync::Async>::new(11);
        let held = lock.write();
        let before_read = capture.count(RecordedKind::RwLockReadContention);
        lock.wait_read_with_recorded_contention(|mut future| {
            assert!(future.contention_recorded);
            let mut context = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(std::pin::Pin::new(&mut future).poll(&mut context).is_pending());
            assert!(std::pin::Pin::new(&mut future).poll(&mut context).is_pending());
        });
        drop(held);
        assert_eq!(capture.count(RecordedKind::RwLockReadContention), before_read + 1);
        let held = lock.read();
        let before_write = capture.count(RecordedKind::RwLockWriteContention);
        let guard = lock.write_result_with(|mut future| {
            assert!(future.contention_recorded);
            let mut context = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(std::pin::Pin::new(&mut future).poll(&mut context).is_pending());
            assert!(std::pin::Pin::new(&mut future).poll(&mut context).is_pending());
            drop(held);
            let Poll::Ready(result) = Pin::new(&mut future).poll(&mut context) else {
                panic!("released reader must allow the queued writer to acquire");
            };
            result
        });
        assert_eq!(*guard.unwrap(), 11);
        assert_eq!(capture.count(RecordedKind::RwLockWriteContention), before_write + 1);
    }

    use std::sync::Arc as StdArc;
    use std::task::{Wake, Waker};

    use super::*;

    #[test]
    fn blocking_result_methods_enter_the_injected_wait_path() {
        testing::execute_or_terminate_process(|| {
            let lock = StdArc::new(RwLock::<_, Async>::new(11));
            let writer = lock.write();
            let read_lock = StdArc::clone(&lock);
            let (read_parked_sender, read_parked_receiver) = std::sync::mpsc::channel();
            let reader = std::thread::spawn(move || {
                crate::sync::effects::with_park(
                    move || {
                        read_parked_sender.send(()).unwrap();
                        std::thread::park();
                    },
                    || assert_eq!(*read_lock.read_result().unwrap(), 11),
                );
            });
            read_parked_receiver.recv().unwrap();
            drop(writer);
            reader.join().unwrap();

            let reader = lock.read();
            let write_lock = StdArc::clone(&lock);
            let (write_parked_sender, write_parked_receiver) = std::sync::mpsc::channel();
            let writer = std::thread::spawn(move || {
                crate::sync::effects::with_park(
                    move || {
                        write_parked_sender.send(()).unwrap();
                        std::thread::park();
                    },
                    || assert_eq!(*write_lock.write_result().unwrap(), 11),
                );
            });
            write_parked_receiver.recv().unwrap();
            drop(reader);
            writer.join().unwrap();
        });
    }

    #[test]
    fn uncontended_async_rwlock_writer_does_not_wait() {
        let lock = RwLock::<_, Async>::new(11);
        let guard = lock
            .write_result_with(|_| panic!("writing to an unheld lock must not wait"))
            .unwrap();
        assert_eq!(*guard, 11);
        assert!(lock.try_read().is_none());
    }

    #[test]
    fn rwlock_ready_completion_drops_private_waiters_before_future_drop() {
        let lock = RwLock::<u32, Async>::new(7);
        let held = lock.write();
        let mut read = lock.read_async();
        let mut cx = Context::from_waker(Waker::noop());
        assert!(Pin::new(&mut read).poll(&mut cx).is_pending());
        assert!(read.result.waiter.is_some());
        drop(held);
        let Poll::Ready(reader) = Pin::new(&mut read).poll(&mut cx) else {
            panic!("released writer must complete the queued read");
        };
        assert!(read.result.waiter.is_none());
        let mut write = lock.write_async();
        assert!(Pin::new(&mut write).poll(&mut cx).is_pending());
        assert!(write.result.waiter.is_some());
        drop(reader);
        let Poll::Ready(writer) = Pin::new(&mut write).poll(&mut cx) else {
            panic!("released reader must complete the queued write");
        };
        assert!(write.result.waiter.is_none());
        drop(writer);
    }

    #[derive(Default)]
    struct WakeCounter(AtomicUsize);

    impl Wake for WakeCounter {
        fn wake(self: StdArc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn synchronous_state_retains_exclusion_across_ownership_transitions() {
        let state = StateSync::new();
        let mut reader = state.inner.read();
        let writer_blocked = state.inner.try_write().is_none();
        state.inner.read_unlock(&mut reader);
        let mut writer = state.inner.try_write().unwrap();
        let reader_blocked = state.inner.try_read().is_none();
        state.inner.write_unlock(&mut writer);
        let mut reader = state.inner.try_read().unwrap();
        state.inner.read_unlock(&mut reader);
        assert_eq!((writer_blocked, reader_blocked, state.inner.is_poisoned()), (true, true, false));
    }

    #[test]
    fn native_try_acquisitions_report_success_and_poison() {
        let lock = RwLock::<_, Sync>::new(0);
        drop(lock.try_write_result_native().unwrap().unwrap());
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = lock.write();
            panic!("poison native writer");
        }));

        drop(lock.try_read_result_native().unwrap_err().into_inner());
        drop(lock.try_write_result_native().unwrap_err().into_inner());
    }

    #[test]
    fn native_guard_destruction_releases_both_ownership_modes() {
        let lock = RwLock::<_, Sync>::new(0);
        let reader = lock.read();
        assert!(lock.try_write().is_none());
        drop(reader);
        let writer = lock.write();
        assert!(lock.try_read().is_none());
        drop(writer);
        assert!(lock.try_write().is_some());
    }

    #[test]
    fn writer_acquires_state_with_registered_waiters() {
        let lock = RwLock::<_, Async>::new(());
        lock.raw.state.store(WAITERS, Ordering::Relaxed);

        assert!(lock.try_acquire_write());
        lock.raw.state.store(0, Ordering::Relaxed);
    }

    #[test]
    fn read_acquisition_preserves_waiter_flags_and_rejects_saturation() {
        let lock = RwLock::<_, Async>::new(());
        let states = [0, WAITERS, WRITER, WAITERS | WRITER, READERS, WAITERS | READERS];
        let actual = states.map(|state| {
            lock.raw.state.store(state, Ordering::Relaxed);
            (lock.try_acquire_read(), lock.raw.state.load(Ordering::Relaxed))
        });

        assert_eq!(
            actual,
            [
                (true, 1),
                (true, WAITERS | 1),
                (false, WRITER),
                (false, WAITERS | WRITER),
                (false, READERS),
                (false, WAITERS | READERS),
            ],
        );
    }

    #[test]
    #[cfg_attr(coverage_nightly, coverage(off))] // Failure arms deliberately remain unreachable.
    fn lock_release_during_waiter_registration_completes_acquisition() {
        let lock = RwLock::<_, Async>::new(());
        let context = Context::from_waker(Waker::noop());
        let mut read = RwLockReadFuture::new(&lock, std::panic::Location::caller());
        let Poll::Ready(Ok(read_guard)) = read.poll_registered(&context) else {
            panic!("an unlocked rwlock must complete read registration immediately");
        };
        assert_eq!(lock.raw.state.load(Ordering::Relaxed), 1);
        drop(read_guard);

        let mut write = RwLockWriteFuture::new(&lock, std::panic::Location::caller());
        let Poll::Ready(Ok(write_guard)) = write.poll_registered(&context) else {
            panic!("an unlocked rwlock must complete write registration immediately");
        };
        assert_eq!(lock.raw.state.load(Ordering::Relaxed), WRITER);
        drop(write_guard);
    }

    #[test]
    fn registration_success_releases_both_private_waiter_handles() {
        let lock = RwLock::<_, Async>::new(19);
        let context = Context::from_waker(Waker::noop());
        let mut read = RwLockReadFuture::new(&lock, std::panic::Location::caller());
        let Poll::Ready(Ok(guard)) = read.poll_registered(&context) else {
            panic!("registration must acquire an unlocked read guard");
        };
        assert_eq!(*guard, 19);
        assert!(read.waiter.is_none());
        drop(guard);
        let mut write = RwLockWriteFuture::new(&lock, std::panic::Location::caller());
        let Poll::Ready(Ok(guard)) = write.poll_registered(&context) else {
            panic!("registration must acquire an unlocked write guard");
        };
        assert_eq!(*guard, 19);
        assert!(write.waiter.is_none());
        drop(guard);
        assert_eq!(lock.raw.state.load(Ordering::Acquire), 0);
    }

    #[test]
    fn last_reader_clears_the_waiter_marker_and_wakes_waiters() {
        let lock = RwLock::<_, Async>::new(());
        lock.raw.state.store(WAITERS | 1, Ordering::Relaxed);
        let waiter = StdArc::new(Waiter::new());
        let counter = StdArc::new(WakeCounter::default());
        waiter.register(&Waker::from(StdArc::clone(&counter)));
        assert!(!lock.raw.waiters.enqueue_if_needed(&waiter, || false));

        lock.unlock_read();

        assert_eq!((lock.raw.state.load(Ordering::Relaxed), counter.0.load(Ordering::Relaxed)), (0, 1));
    }

    #[test]
    fn nonfinal_reader_preserves_the_waiter_marker_without_waking() {
        let lock = RwLock::<_, Async>::new(());
        lock.raw.state.store(WAITERS | 2, Ordering::Relaxed);
        let waiter = StdArc::new(Waiter::new());
        let counter = StdArc::new(WakeCounter::default());
        waiter.register(&Waker::from(StdArc::clone(&counter)));
        assert!(!lock.raw.waiters.enqueue_if_needed(&waiter, || false));

        lock.unlock_read();

        assert_eq!(
            (lock.raw.state.load(Ordering::Relaxed), counter.0.load(Ordering::Relaxed)),
            (WAITERS | 1, 0)
        );
    }

    #[test]
    fn writer_unlock_clears_state_and_wakes_all_waiters() {
        let lock = RwLock::<_, Async>::new(());
        lock.raw.state.store(WAITERS | WRITER, Ordering::Relaxed);
        let first_waiter = StdArc::new(Waiter::new());
        let first = StdArc::new(WakeCounter::default());
        first_waiter.register(&Waker::from(StdArc::clone(&first)));
        assert!(!lock.raw.waiters.enqueue_if_needed(&first_waiter, || false));
        let second_waiter = StdArc::new(Waiter::new());
        let second = StdArc::new(WakeCounter::default());
        second_waiter.register(&Waker::from(StdArc::clone(&second)));
        assert!(!lock.raw.waiters.enqueue_if_needed(&second_waiter, || false));

        lock.unlock_write();

        assert_eq!(
            (
                lock.raw.state.load(Ordering::Relaxed),
                first.0.load(Ordering::Relaxed),
                second.0.load(Ordering::Relaxed),
            ),
            (0, 1, 1)
        );
    }

    #[test]
    fn dropping_pending_futures_removes_the_waiter_marker() {
        let lock = RwLock::<_, Async>::new(());
        let writer = lock.try_write().unwrap();
        let mut context = Context::from_waker(Waker::noop());
        let mut read = Box::pin(lock.read_async_result());
        assert!(read.as_mut().poll(&mut context).is_pending());
        drop(read);
        assert_eq!(lock.raw.state.load(Ordering::Relaxed), WRITER);
        drop(writer);

        let reader = lock.try_read().unwrap();
        let mut write = Box::pin(lock.write_async_result());
        assert!(write.as_mut().poll(&mut context).is_pending());
        drop(write);
        assert_eq!(lock.raw.state.load(Ordering::Relaxed), 1);
        drop(reader);
    }

    #[test]
    #[cfg_attr(coverage_nightly, coverage(off))] // Failure arm deliberately remains unreachable.
    fn successful_read_after_registration_clears_only_the_waiter_marker() {
        let lock = RwLock::<_, Async>::new(());
        let _writer = std::mem::ManuallyDrop::new(lock.try_write().unwrap());
        let mut context = Context::from_waker(Waker::noop());
        let mut read = Box::pin(lock.read_async_result());
        assert!(read.as_mut().poll(&mut context).is_pending());
        lock.raw.state.store(WAITERS, Ordering::Release);

        let Poll::Ready(Ok(read_guard)) = read.as_mut().poll(&mut context) else {
            panic!("released writer must allow the registered reader to acquire");
        };

        assert_eq!(lock.raw.state.load(Ordering::Relaxed), 1);
        drop(read_guard);
    }

    #[test]
    #[cfg_attr(coverage_nightly, coverage(off))] // Failure arm deliberately remains unreachable.
    fn successful_write_after_registration_clears_only_the_waiter_marker() {
        let lock = RwLock::<_, Async>::new(());
        let _reader = std::mem::ManuallyDrop::new(lock.try_read().unwrap());
        let mut context = Context::from_waker(Waker::noop());
        let mut write = Box::pin(lock.write_async_result());
        assert!(write.as_mut().poll(&mut context).is_pending());
        lock.raw.state.store(WAITERS, Ordering::Release);

        let Poll::Ready(Ok(write_guard)) = write.as_mut().poll(&mut context) else {
            panic!("released reader must allow the registered writer to acquire");
        };

        assert_eq!(lock.raw.state.load(Ordering::Relaxed), WRITER);
        drop(write_guard);
    }

    #[test]
    fn dropping_guards_releases_read_and_write_ownership() {
        let lock = RwLock::<_, Async>::new(());
        let read = lock.try_read().unwrap();
        drop(read);
        assert_eq!(lock.raw.state.load(Ordering::Relaxed), 0);

        let write = lock.try_write().unwrap();
        drop(write);
        assert_eq!(lock.raw.state.load(Ordering::Relaxed), 0);
    }
}
