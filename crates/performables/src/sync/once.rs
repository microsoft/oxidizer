// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::UnsafeCell;
use std::convert::Infallible;
use std::ops::Deref;
use std::panic::Location;
use std::pin::Pin;
use std::sync::OnceLock as StdOnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};
use std::{fmt, mem};

use super::wait_queue::block_on;
use super::{Async, Mode, Sync};
use crate::sync::raw_mutex::{RawMutex, RawMutexGuard};
use crate::sync::slot_list::{Key, SlotList};
use crate::telemetry::{self, EventKind};

/// A thread-safe cell that stores a value once.
///
/// The default [`Sync`] mode, `OnceLock<T>` or `OnceLock<T, Sync>`, has
/// blocking calls only. [`get_or_init`](Self::get_or_init) runs one
/// initializer, and other callers block their thread until it completes, as
/// with [`std::sync::OnceLock`].
///
/// The [`Async`] mode, `OnceLock<T, Async>`, has the same blocking calls. It
/// also has [`get_or_init_async`](OnceLock::get_or_init_async) and
/// [`get_or_try_init_async`](OnceLock::get_or_try_init_async). Their
/// initializer returns a future, and callers that wait for it do not block
/// their thread. The initializers of an `Async` cell run one at a time, in the
/// order in which their callers started to wait, whether the callers block or
/// await. When the cell stores a value, every waiting caller wakes and returns
/// it.
///
/// If an initializer of an `Async` cell returns an error or panics, or if its
/// caller drops the future, the initializer stores no value. If the cell is
/// still empty, the earliest waiting caller then runs its own initializer. A
/// panic does not make the cell unusable. [`set`](OnceLock::set) can store a
/// value while an initializer runs. The first stored value wins.
///
/// A read of a stored value does not lock or allocate. An initialization
/// without waiting callers does not allocate, apart from what the initializer
/// allocates. A blocking `get_or_init` on an `Async` cell is the exception: it
/// uses the cached waker of its thread, and the first such use on a thread
/// allocates that waker. In an `Async` cell, the first caller that waits
/// allocates the wait list, and the cell keeps it until the cell drops or
/// [`take`](OnceLock::take) empties the cell.
///
/// Rust cannot select the mode from the arguments of `OnceLock::new`. Name the
/// type, for example `static CONFIG: OnceLock<Config> = OnceLock::new();` or
/// `OnceLock::<Config, Async>::new()`.
///
/// # Examples
///
/// Tasks share one asynchronously loaded configuration:
///
/// ```
/// use performables::sync::Async;
/// use performables::sync::once::OnceLock;
///
/// struct Config {
///     region: String,
/// }
///
/// async fn load_config() -> std::io::Result<Config> {
///     // A real service awaits a file or network read here.
///     Ok(Config {
///         region: String::from("westus"),
///     })
/// }
///
/// async fn region(config: &OnceLock<Config, Async>) -> std::io::Result<&str> {
///     // Concurrent calls share one load. After an error, the next call loads again.
///     let config = config.get_or_try_init_async(load_config).await?;
///     Ok(&config.region)
/// }
/// # let config = OnceLock::new();
/// # let mut context = std::task::Context::from_waker(std::task::Waker::noop());
/// # let answer = std::pin::pin!(region(&config)).poll(&mut context);
/// # assert!(matches!(answer, std::task::Poll::Ready(Ok("westus"))));
/// ```
pub struct OnceLock<T, M: Mode = Sync> {
    value: StdOnceLock<T>,
    state: M::OnceState,
}

/// Internal state of a [`Sync`] cell.
#[doc(hidden)]
#[derive(Debug)]
pub struct StateSync {
    // Set while an initializer runs, so that a concurrent caller records contention.
    initializing: AtomicBool,
}

impl StateSync {
    pub(super) const fn new() -> Self {
        Self {
            initializing: AtomicBool::new(false),
        }
    }
}

/// Internal state of an [`Async`] cell.
#[doc(hidden)]
#[derive(Debug)]
pub struct StateAsync {
    initialization: RawMutex<Initialization>,
}

impl StateAsync {
    pub(super) const fn new() -> Self {
        Self {
            initialization: RawMutex::new(Initialization::new()),
        }
    }
}

impl<T, M: Mode> OnceLock<T, M> {
    /// Creates an empty cell.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            value: StdOnceLock::new(),
            state: M::ONCE_INIT,
        }
    }

    /// Returns the stored value, if initialized.
    ///
    /// This method does not wait for a running initializer.
    #[track_caller]
    pub fn get(&self) -> Option<&T> {
        let value = self.value.get();
        if value.is_some() {
            self.record(EventKind::OnceAccess);
        }
        value
    }

    /// Returns mutable access to the stored value, if initialized.
    pub fn get_mut(&mut self) -> Option<&mut T> {
        self.value.get_mut()
    }

    /// Stores `value` if the cell is empty.
    ///
    /// In a `Sync` cell, this method waits while another call runs its
    /// initializer. It stores `value` only if that initializer did not store a
    /// value. In an `Async` cell, this method does not wait for a running
    /// initializer. The initializer continues if `set` stores its value first.
    /// If the initializer then produces a value, the cell drops that value, and
    /// its caller returns the value that `set` stored. If a fallible
    /// initializer fails instead, its caller receives the error. Waiting
    /// callers wake and return the value that `set` stored.
    ///
    /// # Errors
    ///
    /// Returns `value` when the cell already holds a value.
    #[track_caller]
    pub fn set(&self, value: T) -> Result<(), T> {
        self.value.set(value)?;
        self.record(EventKind::OnceInitialize);
        M::once_stored(self);
        Ok(())
    }

    /// Returns the stored value, initializing it with `initialize` if needed.
    ///
    /// If the cell is empty and no initializer runs, this call runs
    /// `initialize`. If another call runs its initializer, this call blocks the
    /// thread until that call completes. In an `Async` cell, this call waits in
    /// the same queue as the async initializers. Do not call it on an executor
    /// thread that must run for the running initializer to finish.
    ///
    /// Do not call this method for the same cell from inside `initialize`.
    ///
    /// # Panics
    ///
    /// Panics if `initialize` panics. The initializer stores no value. In an
    /// `Async` cell, if the cell is still empty, the earliest waiting call then
    /// runs its own initializer.
    #[track_caller]
    pub fn get_or_init<F>(&self, initialize: F) -> &T
    where
        F: FnOnce() -> T,
    {
        if let Some(value) = self.value.get() {
            // Match std's unused-initializer drop before the access event.
            drop(initialize);
            self.record(EventKind::OnceAccess);
            return value;
        }
        M::once_initialize(self, initialize)
    }

    /// Blocks until the cell is initialized and returns the stored value.
    #[track_caller]
    pub fn wait(&self) -> &T {
        self.wait_with(StdOnceLock::wait)
    }

    /// Runs a blocking wait through a caller-supplied operation so tests can
    /// deterministically establish contention before the underlying wait.
    #[track_caller]
    fn wait_with<'a>(&'a self, wait: impl FnOnce(&'a StdOnceLock<T>) -> &'a T) -> &'a T {
        if self.value.get().is_none() {
            self.record(EventKind::OnceContention);
        }
        let value = wait(&self.value);
        self.record(EventKind::OnceAccess);
        value
    }

    /// Takes the stored value, leaving the cell empty.
    ///
    /// A future that was leaked (never dropped) can keep the initializer turn
    /// or a place in the wait queue of an `Async` cell. `take` ends both, so
    /// the next call can run its initializer.
    pub fn take(&mut self) -> Option<T> {
        // `&mut self` rules out a live call, so a turn or a waiter that remains
        // belongs to a leaked future.
        self.state = M::ONCE_INIT;
        self.value.take()
    }

    /// Consumes the cell and returns its stored value.
    pub fn into_inner(self) -> Option<T> {
        self.value.into_inner()
    }

    fn peek(&self) -> Option<&T> {
        self.value.get()
    }

    #[track_caller]
    fn record(&self, kind: EventKind) {
        telemetry::record(kind, std::ptr::from_ref(self).cast::<()>());
    }

    fn record_at(&self, kind: EventKind, location: &'static Location<'static>) {
        telemetry::record_at(kind, std::ptr::from_ref(self).cast::<()>(), location);
    }
}

impl<T> OnceLock<T, Sync> {
    #[cold]
    #[track_caller]
    pub(super) fn initialize_native<F>(&self, initialize: F) -> &T
    where
        F: FnOnce() -> T,
    {
        let location = Location::caller();
        let initializing = &self.state.initializing;
        if initializing.load(Ordering::Acquire) {
            self.record_at(EventKind::OnceContention, location);
        }

        let value = self.value.get_or_init(|| {
            initializing.store(true, Ordering::Release);
            let reset = InitializingReset(initializing);
            let value = initialize();
            self.record_at(EventKind::OnceInitialize, location);
            drop(reset);
            value
        });
        self.record_at(EventKind::OnceAccess, location);
        value
    }
}

impl<T, M: Mode> Default for OnceLock<T, M> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Clone, M: Mode> Clone for OnceLock<T, M> {
    fn clone(&self) -> Self {
        self.value.get().cloned().map_or_else(Self::new, Self::from)
    }
}

impl<T: fmt::Debug, M: Mode> fmt::Debug for OnceLock<T, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut tuple = f.debug_tuple("OnceLock");
        match self.value.get() {
            Some(value) => tuple.field(value),
            None => tuple.field(&format_args!("<uninit>")),
        };
        tuple.finish()
    }
}

impl<T: PartialEq, M: Mode> PartialEq for OnceLock<T, M> {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl<T: Eq, M: Mode> Eq for OnceLock<T, M> {}

impl<T, M: Mode> From<T> for OnceLock<T, M> {
    fn from(value: T) -> Self {
        Self {
            value: StdOnceLock::from(value),
            state: M::ONCE_INIT,
        }
    }
}

struct InitializingReset<'a>(&'a AtomicBool);

impl Drop for InitializingReset<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// A lazily initialized value.
pub struct LazyLock<T, F = fn() -> T> {
    value: OnceLock<T, Sync>,
    initialize: UnsafeCell<Option<F>>,
}

// SAFETY: ownership of the initializer and initialized value can move between threads.
unsafe impl<T: Send, F: Send> Send for LazyLock<T, F> {}
// SAFETY: `OnceLock` serializes initialization and only the initializer accesses `initialize`.
unsafe impl<T: Send + std::marker::Sync, F: Send> std::marker::Sync for LazyLock<T, F> {}

impl<T, F> LazyLock<T, F>
where
    F: FnOnce() -> T,
{
    /// Creates a lazily initialized value.
    #[must_use]
    pub const fn new(initialize: F) -> Self {
        Self {
            value: OnceLock::new(),
            initialize: UnsafeCell::new(Some(initialize)),
        }
    }

    /// Forces initialization and returns the value.
    ///
    /// # Panics
    ///
    /// Panics if an earlier initialization attempt panicked.
    #[track_caller]
    pub fn force(this: &Self) -> &T {
        this.value.get_or_init(|| {
            // SAFETY: `OnceLock` invokes this closure exclusively.
            let initialize = unsafe { &mut *this.initialize.get() }
                .take()
                .expect("a panicking LazyLock initializer permanently consumes the initializer");
            initialize()
        })
    }
}

impl<T, F> Deref for LazyLock<T, F>
where
    F: FnOnce() -> T,
{
    type Target = T;

    #[track_caller]
    fn deref(&self) -> &Self::Target {
        Self::force(self)
    }
}

impl<T: fmt::Debug, F> fmt::Debug for LazyLock<T, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.value.peek() {
            Some(value) => f.debug_tuple("LazyLock").field(value).finish(),
            None => f.write_str("LazyLock(<uninitialized>)"),
        }
    }
}

impl<T: Default> Default for LazyLock<T> {
    fn default() -> Self {
        Self::new(T::default)
    }
}

impl<T> OnceLock<T, Async> {
    /// Returns the stored value, initializing it with `initialize` if needed.
    ///
    /// If the cell is empty and no initializer runs, this call runs `initialize`
    /// and awaits its future. If another call runs its initializer, this call
    /// waits without blocking the thread. It then returns the stored value and
    /// does not run `initialize`.
    ///
    /// If you drop the returned future while its initializer runs, the
    /// initializer stores no value. If the cell is still empty, the earliest
    /// waiting call then runs its own initializer. If you drop the returned
    /// future while it waits, it leaves the queue, and the other waiting calls
    /// keep their order. [`set`](OnceLock::set) can store a value while an
    /// initializer runs. The first stored value wins.
    ///
    /// Do not call this method for the same cell from inside `initialize`. The
    /// inner call waits for the outer call, so neither call completes.
    ///
    /// # Panics
    ///
    /// Panics if `initialize` or its future panics. The panic does not reach
    /// other callers. The initializer stores no value. If the cell is still
    /// empty, the earliest waiting call runs its own initializer.
    #[expect(
        clippy::future_not_send,
        reason = "the future is Send for Send + Sync values and Send initializers, and local executors can use others"
    )]
    #[track_caller]
    pub fn get_or_init_async<F, Fut>(&self, initialize: F) -> impl Future<Output = &T>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        let initialized = self.get_or_try_init_at(move || async move { Ok::<T, Infallible>(initialize().await) }, Location::caller());
        async move {
            let Ok(value) = initialized.await;
            value
        }
    }

    /// Returns the stored value, initializing it with the fallible `initialize` if needed.
    ///
    /// This method works like [`get_or_init_async`](Self::get_or_init_async). If
    /// the initializer future returns an error, it stores no value. If the cell
    /// is still empty, the earliest waiting call then runs its own initializer.
    ///
    /// # Errors
    ///
    /// Returns the error of the initializer future. Only the call that ran the
    /// initializer receives the error. It receives the error even if
    /// [`set`](OnceLock::set) stored a value while the initializer ran.
    ///
    /// # Panics
    ///
    /// Panics if `initialize` or its future panics. The panic does not reach
    /// other callers. The initializer stores no value. If the cell is still
    /// empty, the earliest waiting call runs its own initializer.
    #[expect(
        clippy::future_not_send,
        reason = "the future is Send for Send + Sync values and Send initializers, and local executors can use others"
    )]
    #[track_caller]
    pub fn get_or_try_init_async<E, F, Fut>(&self, initialize: F) -> impl Future<Output = Result<&T, E>>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        self.get_or_try_init_at(initialize, Location::caller())
    }

    #[expect(
        clippy::future_not_send,
        reason = "the future is Send for Send + Sync values and Send initializers, and local executors can use others"
    )]
    async fn get_or_try_init_at<E, F, Fut>(&self, initialize: F, location: &'static Location<'static>) -> Result<&T, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        // The block ends `waited` before the initializer await, keeping it out of the future.
        // `_turn` ends the turn when it drops: on return, on error, on panic, or on cancellation.
        let _turn = {
            let waited = match self.value.get() {
                Some(value) => Waited::Stored(value),
                None => {
                    Wait {
                        cell: self,
                        key: None,
                        location,
                    }
                    .await
                }
            };
            match waited {
                Waited::Stored(value) => {
                    // Match the blocking path: drop the unused initializer before recording access.
                    drop(initialize);
                    self.record_at(EventKind::OnceAccess, location);
                    return Ok(value);
                }
                Waited::Turn(initializing) => initializing,
            }
        };
        let initialized = initialize().await?;
        let mut stored = false;
        // `set` can store a value first. The cell then drops `initialized`.
        let value = self.value.get_or_init(|| {
            stored = true;
            initialized
        });
        if stored {
            self.record_at(EventKind::OnceInitialize, location);
        }
        self.record_at(EventKind::OnceAccess, location);
        Ok(value)
    }

    // Runs a blocking initializer in the turn order of the async initializers.
    #[cold]
    #[track_caller]
    pub(super) fn initialize_in_turn<F>(&self, initialize: F) -> &T
    where
        F: FnOnce() -> T,
    {
        let initialized = self.get_or_try_init_at(move || std::future::ready(Ok::<T, Infallible>(initialize())), Location::caller());
        let Ok(value) = block_on(initialized);
        value
    }

    // Wakes the callers that wait for a value that `set` stored.
    pub(super) fn wake_waiters(&self) {
        self.wake_all(self.state.initialization.lock());
    }

    /// Ends an initializer turn after success, error, panic or cancellation.
    ///
    /// While the cell is empty, the earliest waiter receives the turn. A new
    /// caller cannot start an initializer before that waiter resumes. Otherwise,
    /// every waiter wakes and returns the stored value.
    fn end_turn<'a>(&'a self, mut initialization: RawMutexGuard<'a, Initialization>) {
        if self.value.get().is_none()
            && let Some(next) = initialization.pop()
        {
            initialization.turn = Turn::Granted;
            drop(initialization);
            next.wake();
        } else {
            initialization.turn = Turn::Idle;
            self.wake_all(initialization);
        }
    }

    // Waker code can re-enter the cell, so no waker runs while the lock is held.
    fn wake_all<'a>(&'a self, mut initialization: RawMutexGuard<'a, Initialization>) {
        loop {
            let next = initialization.pop();
            drop(initialization);
            let Some(next) = next else {
                return;
            };
            next.wake();
            initialization = self.state.initialization.lock();
        }
    }
}

/// The initializer turn and the callers that wait for it.
#[derive(Debug)]
struct Initialization {
    turn: Turn,
    // Boxed on first contention, so cells without waiters stay small.
    waiters: Option<Box<SlotList<Waker>>>,
}

impl Initialization {
    const fn new() -> Self {
        Self {
            turn: Turn::Idle,
            waiters: None,
        }
    }

    fn push(&mut self, waker: Waker) -> Key {
        self.waiters.get_or_insert_with(|| Box::new(SlotList::new())).push_back(waker)
    }

    fn waiter(&mut self, key: Key) -> Option<&mut Waker> {
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "Keys come only from push, which boxes the list. Only take removes the list while the cell lives, and take needs exclusive access, so a call that holds a key always finds the list.")]
        self.waiters.as_mut()?.get_mut(key)
    }

    fn remove(&mut self, key: Key) -> Option<Waker> {
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "Keys come only from push, which boxes the list. Only take removes the list while the cell lives, and take needs exclusive access, so a call that holds a key always finds the list.")]
        self.waiters.as_mut()?.remove(key)
    }

    fn pop(&mut self) -> Option<Waker> {
        self.waiters.as_mut()?.pop_front()
    }
}

/// Which caller, if any, can run an initializer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Turn {
    /// No initializer runs. The next caller can start one.
    Idle,
    /// A caller runs its initializer.
    Running,
    /// An ended turn passed to the earliest waiter, which has not resumed yet.
    Granted,
}

/// How a caller continues after [`Wait`] completes.
enum Waited<'a, T> {
    /// The cell holds this value.
    Stored(&'a T),
    /// The caller runs its initializer.
    Turn(Initializing<'a, T>),
}

/// The turn to run an initializer. Dropping it ends the turn.
struct Initializing<'a, T> {
    cell: &'a OnceLock<T, Async>,
}

impl<T> Drop for Initializing<'_, T> {
    fn drop(&mut self) {
        self.cell.end_turn(self.cell.state.initialization.lock());
    }
}

/// Waits until the cell holds a value or the caller can run its initializer.
struct Wait<'a, T> {
    cell: &'a OnceLock<T, Async>,
    // Set while this caller is queued, and after a waker removed it but before it resumes.
    key: Option<Key>,
    location: &'static Location<'static>,
}

impl<'a, T> Future for Wait<'a, T> {
    type Output = Waited<'a, T>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        // Waker code can re-enter the cell, so the waker is cloned without the
        // lock. Declared outside the loop, an unused clone drops after the guard.
        let mut clone = None;
        loop {
            let mut initialization = this.cell.state.initialization.lock();
            let mut granted = false;
            if let Some(key) = this.key {
                if let Some(registered) = initialization.waiter(key) {
                    if registered.will_wake(cx.waker()) {
                        return Poll::Pending;
                    }
                    if let Some(waker) = clone.take() {
                        let replaced = mem::replace(registered, waker);
                        drop(initialization);
                        drop(replaced);
                        return Poll::Pending;
                    }
                } else {
                    // A waker removed this caller. Either the cell holds a value, or
                    // this caller received the turn of an initializer that did not finish.
                    this.key = None;
                    granted = initialization.turn == Turn::Granted;
                }
            }
            if
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "A queued caller gets here only on its first pass with a new waker. With an empty cell the turn is never Idle while callers queue, so the block falls through to the clone. With a stored value, wake_all still wakes this caller, so returning now only ends its wait one poll sooner.")]
            this.key.is_none() {
                if let Some(value) = this.cell.value.get() {
                    // The turn no longer matters: callers return the value, and
                    // only `take` can empty the cell, which starts a fresh turn.
                    return Poll::Ready(Waited::Stored(value));
                }
                if granted || initialization.turn == Turn::Idle {
                    initialization.turn = Turn::Running;
                    return Poll::Ready(Waited::Turn(Initializing { cell: this.cell }));
                }
                if let Some(waker) = clone.take() {
                    this.key = Some(initialization.push(waker));
                    drop(initialization);
                    this.cell.record_at(EventKind::OnceContention, this.location);
                    return Poll::Pending;
                }
            }
            drop(initialization);
            // #[gamma::skip(stmt.delete_assign, option.some_to_none, tag = "timeout", reason = "Without the clone, a call that must queue or replace its waker repeats this loop forever within one poll, and no test code runs that could stop it.")]
            clone = Some(cx.waker().clone());
        }
    }
}

impl<T> Drop for Wait<'_, T> {
    fn drop(&mut self) {
        let Some(key) = self.key else {
            return;
        };
        let mut initialization = self.cell.state.initialization.lock();
        let removed = initialization.remove(key);
        // #[gamma::skip(logical.and_remove_right, tag = "equivalent", reason = "A removed caller sees a turn that is not granted only while the cell holds a value. Ending the turn then sets Idle early, which does not show because take resets the turn, and wakes only callers that wake_all wakes anyway.")]
        if removed.is_none() && initialization.turn == Turn::Granted {
            // This caller received a turn but no longer runs an initializer.
            self.cell.end_turn(initialization);
        } else {
            drop(initialization);
        }
        drop(removed);
    }
}

#[cfg(test)]
mod tests {
    use std::future::ready;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::pin::pin;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::task::{Context, Poll, Waker};

    use super::{Async, OnceLock, StateAsync, StateSync, StdOnceLock, Sync, Turn};
    use crate::sync::test_waker::{WakerCounts, counting_waker};

    #[cfg(any(test, feature = "seismograph"))]
    #[test]
    fn blocking_wait_records_contention_only_while_empty() {
        use seismograph::recorder::event::EventKind;

        let capture = crate::telemetry_test_util::EventCapture::new();
        let cell = OnceLock::<_>::new();
        let before_contention = capture.count(EventKind::OnceContention);
        let before_access = capture.count(EventKind::OnceAccess);

        assert_eq!(
            cell.wait_with(|raw| {
                raw.set(17).unwrap();
                raw.wait()
            }),
            &17
        );
        assert_eq!(capture.count(EventKind::OnceContention), before_contention + 1);
        assert_eq!(capture.count(EventKind::OnceAccess), before_access + 1);

        assert_eq!(cell.wait(), &17);
        assert_eq!(capture.count(EventKind::OnceContention), before_contention + 1);
        assert_eq!(capture.count(EventKind::OnceAccess), before_access + 2);
    }

    #[cfg(any(test, feature = "seismograph"))]
    #[test]
    fn initializing_private_flag_records_exactly_one_contention_event() {
        use seismograph::recorder::event::EventKind;

        let capture = crate::telemetry_test_util::EventCapture::new();
        let count = || capture.count(EventKind::OnceContention);
        let before = count();
        let cell = OnceLock::<_>::new();
        cell.state.initializing.store(true, Ordering::Release);
        assert_eq!(cell.get_or_init(|| 7), &7);
        assert!(!cell.state.initializing.load(Ordering::Acquire));
        assert_eq!(count() - before, 1);
        assert_eq!(cell.get_or_init(|| panic!("the initialized value must be reused")), &7);
        assert_eq!(count() - before, 1);
    }

    #[test]
    fn once_initializing_flag_is_true_only_during_initializer() {
        let cell = OnceLock::<_, Sync> {
            value: StdOnceLock::new(),
            state: StateSync::new(),
        };
        assert!(!cell.state.initializing.load(Ordering::Acquire));
        assert_eq!(
            *cell.get_or_init(|| {
                assert!(cell.state.initializing.load(Ordering::Acquire));
                7
            }),
            7
        );
        assert!(!cell.state.initializing.load(Ordering::Acquire));
    }

    #[test]
    fn a_blocking_initializer_of_an_async_cell_ends_its_turn() {
        let cell = OnceLock::<_, Async> {
            value: StdOnceLock::new(),
            state: StateAsync::new(),
        };
        assert_eq!(cell.get_or_init(|| 7), &7);
        // A later async initializer can start at once, as no turn stays taken.
        assert_eq!(cell.state.initialization.lock().turn, Turn::Idle);
    }

    #[test]
    fn take_ends_a_turn_and_a_wait_that_leaked_futures_left_behind() {
        let mut cell = OnceLock::<u32, Async>::new();
        let counts = Arc::new(WakerCounts::default());
        {
            // A leaked initializer future keeps the turn, and a leaked waiting
            // future keeps its waker in the queue.
            let mut initialization = cell.state.initialization.lock();
            initialization.turn = Turn::Running;
            initialization.push(counting_waker(&counts));
        }
        assert_eq!(cell.take(), None);
        // The stale waker drops without a wake.
        assert_eq!((counts.wakes(), Arc::strong_count(&counts)), (0, 1));
        let mut next = pin!(cell.get_or_init_async(|| ready(2)));
        assert_eq!(next.as_mut().poll(&mut Context::from_waker(Waker::noop())), Poll::Ready(&2));
    }

    #[test]
    fn successful_set_stores_the_value_and_rejects_replacement() {
        let once = OnceLock::<_>::new();

        assert_eq!(once.set(7), Ok(()));
        assert_eq!(once.get(), Some(&7));
        assert_eq!(once.set(9), Err(9));
    }

    #[test]
    fn equality_distinguishes_different_values() {
        assert_ne!(OnceLock::<_>::from(7), OnceLock::from(9));
    }

    #[test]
    fn panicking_initializer_clears_the_initializing_marker() {
        let once = OnceLock::<usize>::new();

        let panic = catch_unwind(AssertUnwindSafe(|| {
            once.get_or_init(|| panic!("initializer panic"));
        }));

        assert!(panic.is_err());
        assert!(!once.state.initializing.load(Ordering::Acquire));
    }
}
