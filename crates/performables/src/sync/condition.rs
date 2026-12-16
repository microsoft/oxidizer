// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use super::mutex::{self, MutexGuard, MutexLock};
use super::wait_queue::{WaitQueue, Waiter, block_on, block_on_timeout};
use super::{Async, Mode, Sync, panic_poisoned};
use crate::telemetry::{self, EventKind};

/// A condition variable used with a [`super::mutex::Mutex`] of the same mode.
///
/// The default [`Sync`] mode uses the native condition-variable protocol.
/// Select [`Async`] to also support executor-independent asynchronous waits.
///
/// Notifications are not stored as permits for later waits. Keep the shared
/// predicate under the associated mutex and recheck it after waking.
#[derive(Debug)]
pub struct Condvar<M: Mode = Sync> {
    raw: M::CondvarState,
}

/// Internal synchronous condition-variable storage.
#[doc(hidden)]
#[derive(Debug)]
pub struct StateSync {
    inner: mutex::hal::Condvar,
}

impl StateSync {
    pub(super) const fn new() -> Self {
        Self {
            inner: mutex::hal::Condvar::new(),
        }
    }
}

/// Internal asynchronous condition-variable state.
#[doc(hidden)]
#[derive(Debug)]
pub struct StateAsync {
    generation: AtomicU64,
    waiters: WaitQueue,
}

impl StateAsync {
    /// Creates a condition variable.
    #[must_use]
    #[cfg_attr(coverage_nightly, coverage(off))] // Evaluated only by the Async Mode associated constant.
    pub(super) const fn new() -> Self {
        Self {
            generation: AtomicU64::new(0),
            waiters: WaitQueue::new(),
        }
    }
}

impl<M: Mode> Condvar<M> {
    /// Creates a condition variable with the selected synchronization mode.
    #[must_use]
    pub const fn new() -> Self {
        Self { raw: M::CONDVAR_INIT }
    }

    #[track_caller]
    fn record(&self, kind: EventKind) {
        telemetry::record(kind, std::ptr::from_ref(self).cast::<()>());
    }

    fn record_at(&self, kind: EventKind, location: &'static std::panic::Location<'static>) {
        telemetry::record_at(kind, std::ptr::from_ref(self).cast::<()>(), location);
    }
}

impl Condvar<Sync> {
    /// Releases `guard`, waits for notification, and reacquires the mutex.
    ///
    /// Always recheck the predicate: native waits may complete spuriously.
    /// As with [`std::sync::Condvar`], use one mutex with each condition variable.
    ///
    /// # Panics
    ///
    /// Panics if the reacquired mutex is poisoned, a native wait fails, or the
    /// native backend rejects use with more than one mutex.
    #[track_caller]
    pub fn wait<'mutex, T: ?Sized>(&self, guard: MutexGuard<'mutex, T>) -> MutexGuard<'mutex, T> {
        let mutex = guard.mutex();
        self.record(EventKind::CondvarContention);
        let (raw, panicking_at_acquisition) = guard.into_native();
        let (raw, _) = self.raw.inner.wait(mutex.native_state(), raw, None);
        let guard = match mutex.acquired_native(raw, panicking_at_acquisition) {
            Ok(guard) => guard,
            Err(error) => panic_poisoned(&error),
        };
        self.record(EventKind::CondvarAccess);
        guard
    }

    /// Blocks while `condition` returns `true`, checking it with the mutex held.
    ///
    /// # Panics
    ///
    /// Has the same panic conditions as [`wait`](Self::wait).
    #[track_caller]
    pub fn wait_while<'mutex, T: ?Sized, F>(&self, mut guard: MutexGuard<'mutex, T>, mut condition: F) -> MutexGuard<'mutex, T>
    where
        F: FnMut(&mut T) -> bool,
    {
        while condition(&mut *guard) {
            guard = self.wait(guard);
        }
        guard
    }

    /// Waits up to `timeout`, always reacquiring the mutex before returning.
    ///
    /// Acquiring the mutex again can finish after the deadline. A timed-out wait does not
    /// report a notification, and a non-timeout can still be spurious.
    ///
    /// # Panics
    ///
    /// Has the same panic conditions as [`wait`](Self::wait).
    #[track_caller]
    pub fn wait_timeout<'mutex, T: ?Sized>(
        &self,
        guard: MutexGuard<'mutex, T>,
        timeout: Duration,
    ) -> (MutexGuard<'mutex, T>, WaitTimeoutOutcome) {
        let mutex = guard.mutex();
        self.wait_timeout_with(guard, |raw| {
            self.raw.inner.wait(
                mutex.native_state(),
                raw,
                // #[gamma::skip(option.some_to_none, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
                Some(timeout),
            )
        })
    }

    #[track_caller]
    fn wait_timeout_with<'mutex, T: ?Sized>(
        &self,
        guard: MutexGuard<'mutex, T>,
        wait: impl FnOnce(mutex::hal::Guard<'mutex>) -> (mutex::hal::Guard<'mutex>, bool),
    ) -> (MutexGuard<'mutex, T>, WaitTimeoutOutcome) {
        let mutex = guard.mutex();
        self.record(EventKind::CondvarContention);
        let (raw, panicking_at_acquisition) = guard.into_native();
        let (raw, timed_out) = wait(raw);
        let guard = match mutex.acquired_native(raw, panicking_at_acquisition) {
            Ok(guard) => guard,
            Err(error) => panic_poisoned(&error),
        };
        if !timed_out {
            self.record(EventKind::CondvarAccess);
        }
        (guard, WaitTimeoutOutcome { timed_out })
    }

    /// Wakes one waiting thread.
    #[inline]
    #[track_caller]
    pub fn notify_one(&self) {
        self.record(EventKind::CondvarNotify);
        self.raw.inner.notify_one();
    }

    /// Wakes all waiting threads.
    #[inline]
    #[track_caller]
    pub fn notify_all(&self) {
        self.record(EventKind::CondvarNotify);
        self.raw.inner.notify_all();
    }
}

impl Condvar<Async> {
    /// Releases `guard` and returns a future that reacquires its mutex after notification.
    ///
    /// Callers must re-check their predicate after this returns because condition-variable
    /// waits may complete spuriously.
    #[track_caller]
    pub fn wait_async<'condition, 'mutex, T: ?Sized>(
        &'condition self,
        guard: MutexGuard<'mutex, T, Async>,
    ) -> CondvarWait<'condition, 'mutex, T> {
        self.wait_async_at(guard, std::panic::Location::caller())
    }

    fn wait_async_at<'condition, 'mutex, T: ?Sized>(
        &'condition self,
        guard: MutexGuard<'mutex, T, Async>,
        location: &'static std::panic::Location<'static>,
    ) -> CondvarWait<'condition, 'mutex, T> {
        let mutex = guard.mutex();
        CondvarWait {
            condition: self,
            mutex,
            generation: self.raw.generation.load(Ordering::Acquire),
            guard: Some(guard),
            waiter: None,
            lock: None,
            notified: false,
            location,
        }
    }

    /// Releases `guard`, blocks for a notification, and reacquires its mutex.
    #[track_caller]
    pub fn wait<'mutex, T: ?Sized>(&self, guard: MutexGuard<'mutex, T, Async>) -> MutexGuard<'mutex, T, Async> {
        block_on(self.wait_async(guard))
    }

    /// Waits asynchronously while `condition` returns `true`.
    #[track_caller]
    pub fn wait_while_async<'mutex, T: ?Sized, F>(
        &self,
        mut guard: MutexGuard<'mutex, T, Async>,
        mut condition: F,
    ) -> impl Future<Output = MutexGuard<'mutex, T, Async>>
    where
        F: FnMut(&mut T) -> bool,
    {
        let location = std::panic::Location::caller();
        async move {
            while condition(&mut *guard) {
                // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
                guard = self.wait_async_at(guard, location).await;
            }
            guard
        }
    }

    /// Blocks while `condition` returns `true`.
    #[track_caller]
    pub fn wait_while<'mutex, T: ?Sized, F>(
        &self,
        mut guard: MutexGuard<'mutex, T, Async>,
        mut condition: F,
    ) -> MutexGuard<'mutex, T, Async>
    where
        F: FnMut(&mut T) -> bool,
    {
        while condition(&mut *guard) {
            // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            guard = self.wait(guard);
        }
        guard
    }

    /// Releases `guard`, waits up to `timeout`, and reacquires its mutex.
    #[track_caller]
    pub fn wait_timeout<'mutex, T: ?Sized>(
        &self,
        guard: MutexGuard<'mutex, T, Async>,
        timeout: Duration,
    ) -> (MutexGuard<'mutex, T, Async>, WaitTimeoutOutcome) {
        let mutex = guard.mutex();
        match block_on_timeout(self.wait_async(guard), timeout) {
            Some(guard) => (guard, WaitTimeoutOutcome { timed_out: false }),
            None => (mutex.lock(), WaitTimeoutOutcome { timed_out: true }),
        }
    }

    /// Wakes one waiting task or thread.
    #[track_caller]
    pub fn notify_one(&self) {
        self.raw.generation.fetch_add(1, Ordering::Release);
        self.record(EventKind::CondvarNotify);
        self.raw.waiters.wake_one();
    }

    /// Wakes all waiting tasks and threads.
    #[track_caller]
    pub fn notify_all(&self) {
        // #[gamma::skip(literal.int_increment, tag = "boundary-unreachable", reason = "Waiters only compare generation values for equality. Adding two instead of one cannot appear unchanged before at least 2^63 notifications between samples.")]
        self.raw.generation.fetch_add(1, Ordering::Release);
        self.record(EventKind::CondvarNotify);
        self.raw.waiters.wake_all();
    }
}

impl<M: Mode> Default for Condvar<M> {
    fn default() -> Self {
        Self::new()
    }
}

/// A future returned by [`Condvar::wait_async`].
#[derive(Debug)]
#[must_use = "futures do nothing unless polled or awaited"]
pub struct CondvarWait<'condition, 'mutex, T: ?Sized> {
    condition: &'condition Condvar<Async>,
    mutex: &'mutex super::mutex::Mutex<T, Async>,
    generation: u64,
    guard: Option<MutexGuard<'mutex, T, Async>>,
    waiter: Option<Arc<Waiter>>,
    lock: Option<MutexLock<'mutex, T>>,
    notified: bool,
    location: &'static std::panic::Location<'static>,
}

impl<'mutex, T: ?Sized> Future for CondvarWait<'_, 'mutex, T> {
    type Output = MutexGuard<'mutex, T, Async>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if !self.notified {
            let released = self.guard.take().is_some();

            if self.condition.raw.generation.load(Ordering::Acquire) == self.generation {
                if released {
                    self.condition.record_at(EventKind::CondvarContention, self.location);
                }
                let condition = self.condition;
                let generation = self.generation;
                let waiter = Waiter::registered(&mut self.waiter, cx.waker());
                if !condition
                    .raw
                    .waiters
                    .enqueue_if_needed(&waiter, || condition.raw.generation.load(Ordering::Acquire) != generation)
                {
                    return Poll::Pending;
                }
                if let Some(waiter) = self.waiter.take() {
                    // #[gamma::skip(stmt.delete_call, reason = "The successful enqueue recheck already deactivates and unlinks the waiter and takes its waker.")]
                    condition.raw.waiters.cancel(&waiter);
                }
            }

            self.notified = true;
            // #[gamma::skip(cond.always_true, reason = "This block runs only before the first notification; lock starts None and is assigned only here.")]
            if self.lock.is_none() {
                self.lock = Some(self.mutex.lock_async_at(self.location));
            }
        }

        let lock = self.lock.as_mut().expect("notified waits always reacquire their mutex");
        match Pin::new(lock).poll(cx) {
            Poll::Ready(guard) => {
                self.waiter.take();
                self.condition.record_at(EventKind::CondvarAccess, self.location);
                Poll::Ready(guard)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<T: ?Sized> Drop for CondvarWait<'_, '_, T> {
    fn drop(&mut self) {
        if let Some(waiter) = &self.waiter
            && !self.condition.raw.waiters.cancel(waiter)
        {
            self.condition.raw.waiters.wake_one();
        }
    }
}

/// Indicates whether a timed condition-variable wait reached its deadline.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WaitTimeoutOutcome {
    timed_out: bool,
}

impl WaitTimeoutOutcome {
    /// Returns whether the wait reached its deadline before observing a notification.
    #[must_use]
    pub const fn timed_out(self) -> bool {
        self.timed_out
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    #[test]
    #[cfg(any(test, feature = "seismograph"))]
    fn native_timeout_result_controls_access_telemetry_without_parking() {
        use seismograph::recorder::event::EventKind as RecordedKind;

        let _recording = crate::telemetry_test_util::enable_recording();
        let condition = super::Condvar::default();
        let mutex = super::mutex::Mutex::new(47);
        for timed_out in [false, true] {
            let guard = mutex.lock();
            let before_wait = crate::telemetry_test_util::recorded_test_events(RecordedKind::CondvarContention);
            let before_access = crate::telemetry_test_util::recorded_test_events(RecordedKind::CondvarAccess);
            let (guard, outcome) = condition.wait_timeout_with(guard, |raw| (raw, timed_out));
            assert_eq!(*guard, 47);
            assert_eq!(outcome.timed_out(), timed_out);
            drop(guard);
            assert_eq!(
                crate::telemetry_test_util::recorded_test_events(RecordedKind::CondvarContention),
                before_wait + 1
            );
            assert_eq!(
                crate::telemetry_test_util::recorded_test_events(RecordedKind::CondvarAccess),
                before_access + usize::from(!timed_out)
            );
        }
    }

    #[test]
    fn notified_wait_does_not_reregister_after_a_generation_wrap() {
        let mutex = super::super::mutex::Mutex::<_, super::Async>::new(47);
        let condition = super::Condvar::<super::Async>::new();
        let mut wait = condition.wait_async(mutex.lock());
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(std::pin::Pin::new(&mut wait).poll(&mut context).is_pending());
        let held = mutex.lock();
        condition.notify_one();
        assert!(std::pin::Pin::new(&mut wait).poll(&mut context).is_pending());
        assert!(wait.notified);
        assert!(wait.lock.is_some());
        // Model the generation returning to its sampled value while mutex reacquisition is pending.
        condition
            .raw
            .generation
            .store(wait.generation, std::sync::atomic::Ordering::Release);
        drop(held);
        let std::task::Poll::Ready(guard) = std::pin::Pin::new(&mut wait).poll(&mut context) else {
            panic!("an already notified wait must only await mutex reacquisition");
        };
        assert_eq!(*guard, 47);
    }

    use std::sync::Arc as StdArc;
    use std::sync::atomic::AtomicUsize;
    use std::task::{Wake, Waker};

    use super::*;

    #[test]
    fn condvar_reacquisition_keeps_private_notified_state_and_drops_waiter() {
        let condition = Condvar::<Async>::new();
        let mutex = Mutex::<u32, Async>::new(7);
        let mut wait = condition.wait_async(mutex.lock());
        let mut cx = Context::from_waker(Waker::noop());
        assert!(Pin::new(&mut wait).poll(&mut cx).is_pending());
        let held = mutex.lock();
        condition.notify_one();
        assert!(Pin::new(&mut wait).poll(&mut cx).is_pending());
        assert!(wait.notified);
        drop(held);
        let Poll::Ready(guard) = Pin::new(&mut wait).poll(&mut cx) else {
            panic!("notified waiter must complete when its mutex is released");
        };
        assert!(wait.notified);
        assert!(wait.waiter.is_none());
        drop(guard);
    }
    use crate::sync::mutex::Mutex;

    #[derive(Default)]
    struct WakeCounter(AtomicUsize);

    #[test]
    fn synchronous_state_reacquires_ownership_after_timeout() {
        let state = StateSync::new();
        let mutex = Mutex::<u64>::new(7);
        let (raw, panicking_at_acquisition) = mutex.lock().into_native();
        let (raw, timed_out) = state.inner.wait(mutex.native_state(), raw, Some(Duration::ZERO));
        let mut guard = mutex.acquired_native(raw, panicking_at_acquisition).unwrap();
        *guard += 1;
        drop(guard);
        assert_eq!((timed_out, *mutex.lock()), (true, 8));
    }

    impl Wake for WakeCounter {
        fn wake(self: StdArc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn notify_one_advances_generation_and_wakes_a_waiter() {
        let mutex = Mutex::<_, Async>::new(());
        let condition = Condvar::<Async>::new();
        let counter = StdArc::new(WakeCounter::default());
        let waker = Waker::from(StdArc::clone(&counter));
        let mut context = Context::from_waker(&waker);
        let mut wait = Box::pin(condition.wait_async(mutex.lock()));
        assert!(wait.as_mut().poll(&mut context).is_pending());

        condition.notify_one();

        assert_eq!(
            (
                condition.raw.generation.load(Ordering::Relaxed),
                counter.0.load(Ordering::Relaxed),
                wait.as_mut().poll(&mut context).is_ready(),
            ),
            (1, 1, true)
        );
    }

    #[test]
    fn notified_wait_reacquires_only_after_the_mutex_is_available() {
        let mutex = Mutex::<_, Async>::new(());
        let condition = Condvar::<Async>::new();
        let mut context = Context::from_waker(Waker::noop());
        let mut wait = Box::pin(condition.wait_async(mutex.lock()));
        assert!(wait.as_mut().poll(&mut context).is_pending());
        let held = mutex.lock();

        condition.notify_one();
        assert!(wait.as_mut().poll(&mut context).is_pending());
        drop(held);

        assert!(wait.as_mut().poll(&mut context).is_ready());
    }
}
