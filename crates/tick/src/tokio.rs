// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::future::poll_fn;
use std::sync::Arc;
use std::task::{Wake, Waker};
use std::time::Instant;

use ::tokio::sync::Notify;

use crate::Clock;
use crate::runtime::ClockDriver;

#[derive(Debug)]
struct DriverWake(Arc<Notify>);

impl Wake for DriverWake {
    fn wake(self: Arc<Self>) {
        self.0.notify_one();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.notify_one();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitOutcome {
    Notified,
    Deadline,
}

async fn wait_for_driver_event(notify: &Notify, next_timer: Option<Instant>) -> WaitOutcome {
    if let Some(deadline) = next_timer {
        match ::tokio::time::timeout_at(::tokio::time::Instant::from_std(deadline), notify.notified()).await {
            Ok(()) => WaitOutcome::Notified,
            Err(_) => WaitOutcome::Deadline,
        }
    } else {
        notify.notified().await;
        WaitOutcome::Notified
    }
}

async fn run_driver(
    mut driver: ClockDriver,
    notify: Arc<Notify>,
    mut now: impl FnMut() -> Instant,
    mut wait_observer: impl FnMut(Option<Instant>, Option<WaitOutcome>),
) {
    while let Ok(next_timer) = driver.advance_timers(now()) {
        let mut wait = std::pin::pin!(wait_for_driver_event(&notify, next_timer));
        let mut observed_pending = false;
        let outcome = poll_fn(|context| {
            let outcome = wait.as_mut().poll(context);
            // #[gamma::skip(logical.and_remove_left, logical.and_remove_right, logical.and_to_or, tag = "equivalent", reason = "Clock::new_tokio supplies a no-op wait_observer, so deduplicating pending notifications has no observable effect on production behavior.")]
            if outcome.is_pending() && !observed_pending {
                // Polling `wait` registered `Notify` interest, so reporting `None` now gives the
                // shutdown test a safe point to drop the clock and verify wake-on-drop.
                // #[gamma::skip(stmt.delete_assign, assign_value.default, literal.bool_flip, tag = "equivalent", reason = "Clock::new_tokio supplies a no-op wait_observer, so deduplicating pending notifications has no observable effect on production behavior.")]
                observed_pending = true;
                wait_observer(next_timer, None);
            }
            outcome
        })
        .await;
        wait_observer(next_timer, Some(outcome));
    }
}

impl Clock {
    /// Creates a clock that the Tokio runtime drives.
    ///
    /// # Panics
    ///
    /// Panics if called outside of a Tokio runtime context.
    #[must_use]
    pub fn new_tokio() -> Self {
        Self::new_tokio_core(|_, _| {}).0
    }

    fn new_tokio_core(
        wait_observer: impl FnMut(Option<Instant>, Option<WaitOutcome>) + Send + 'static,
    ) -> (Self, ::tokio::task::JoinHandle<()>) {
        // The Tokio clock is driven by a single background task that advances a shared timer
        // set. We use the shared inactive-clock variant because the single driver must observe
        // timers registered by clones on any Tokio worker.
        let notify = Arc::new(Notify::new());
        let driver_waker = Waker::from(Arc::new(DriverWake(Arc::clone(&notify))));
        let (clock, driver) = crate::runtime::InactiveClock::new_shared().activate(driver_waker);

        let join_handle = ::tokio::spawn(run_driver(driver, notify, Instant::now, wait_observer));

        (clock, join_handle)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Poll};
    use std::time::Duration;

    use super::*;

    #[derive(Debug)]
    struct CountingWake(AtomicUsize);

    fn run_with_paused_time(test: impl Future<Output = ()>) {
        testing::execute_or_terminate_process(|| {
            ::tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .start_paused(true)
                .build()
                .unwrap()
                .block_on(test);
        });
    }

    fn run_runtime_test(test: impl Future<Output = ()>) {
        testing::execute_or_terminate_process(|| {
            ::tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap()
                .block_on(test);
        });
    }

    async fn next_driver_event(
        observed_events: &mut ::tokio::sync::mpsc::UnboundedReceiver<(Option<Instant>, Option<WaitOutcome>)>,
    ) -> (Option<Instant>, Option<WaitOutcome>) {
        observed_events.recv().await.unwrap()
    }

    async fn next_driver_event_without_time_advance(
        observed_events: &mut ::tokio::sync::mpsc::UnboundedReceiver<(Option<Instant>, Option<WaitOutcome>)>,
        expected_now: ::tokio::time::Instant,
    ) -> (Option<Instant>, Option<WaitOutcome>) {
        for _ in 0..100 {
            match observed_events.try_recv() {
                Ok(event) => {
                    assert_eq!(::tokio::time::Instant::now(), expected_now);
                    return event;
                }
                Err(::tokio::sync::mpsc::error::TryRecvError::Empty) => {
                    assert_eq!(::tokio::time::Instant::now(), expected_now);
                    ::tokio::task::yield_now().await;
                }
                Err(::tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    panic!("driver event channel disconnected before the expected event");
                }
            }
        }
        panic!("driver did not publish the expected event without advancing paused time");
    }

    impl Wake for CountingWake {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn driver_wake_notifies_waiter() {
        let notify = Arc::new(Notify::new());
        let mut notified = std::pin::pin!(notify.notified());
        let mut context = Context::from_waker(Waker::noop());
        assert_eq!(notified.as_mut().poll(&mut context), Poll::Pending);

        Waker::from(Arc::new(DriverWake(Arc::clone(&notify)))).wake();

        assert_eq!(notified.as_mut().poll(&mut context), Poll::Ready(()));
    }

    #[test]
    fn driver_wake_by_ref_notifies_waiter() {
        let notify = Arc::new(Notify::new());
        let mut notified = std::pin::pin!(notify.notified());
        let mut context = Context::from_waker(Waker::noop());
        assert_eq!(notified.as_mut().poll(&mut context), Poll::Pending);
        let waker = Waker::from(Arc::new(DriverWake(Arc::clone(&notify))));

        waker.wake_by_ref();

        assert_eq!(notified.as_mut().poll(&mut context), Poll::Ready(()));
    }

    #[test]
    fn no_deadline_wait_remains_parked_without_periodic_wakes() {
        run_with_paused_time(no_deadline_wait_remains_parked_without_periodic_wakes_case());
    }

    async fn no_deadline_wait_remains_parked_without_periodic_wakes_case() {
        let notify = Notify::new();
        let mut waiter = std::pin::pin!(wait_for_driver_event(&notify, None));
        let wake_count = Arc::new(CountingWake(AtomicUsize::new(0)));
        let waker = Waker::from(Arc::clone(&wake_count));
        {
            let mut context = Context::from_waker(&waker);
            assert_eq!(waiter.as_mut().poll(&mut context), Poll::Pending);
        }

        ::tokio::time::advance(Duration::from_millis(100)).await;
        ::tokio::task::yield_now().await;
        assert_eq!(wake_count.0.load(Ordering::Relaxed), 0);

        let mut context = Context::from_waker(&waker);
        assert_eq!(waiter.as_mut().poll(&mut context), Poll::Pending);

        notify.notify_one();
        assert_eq!(wake_count.0.load(Ordering::Relaxed), 1);
        assert_eq!(waiter.as_mut().poll(&mut context), Poll::Ready(WaitOutcome::Notified));
    }

    #[test]
    fn earlier_timer_interrupts_an_established_long_deadline_wait() {
        run_with_paused_time(earlier_timer_interrupts_an_established_long_deadline_wait_case());
    }

    async fn earlier_timer_interrupts_an_established_long_deadline_wait_case() {
        let notify = Arc::new(Notify::new());
        let driver_waker = Waker::from(Arc::new(DriverWake(Arc::clone(&notify))));
        let (clock, driver) = crate::runtime::InactiveClock::new_shared().activate(driver_waker);
        let fixed_now = Instant::now();
        let (events, mut observed_events) = ::tokio::sync::mpsc::unbounded_channel();
        let driver_task = ::tokio::spawn(run_driver(
            driver,
            notify,
            move || fixed_now,
            move |deadline, outcome| {
                events.send((deadline, outcome)).unwrap();
            },
        ));

        assert_eq!(next_driver_event(&mut observed_events).await, (None, None));

        let long_deadline = fixed_now + Duration::from_secs(5);
        let long_timer = clock.register_timer(long_deadline, Waker::noop().clone());
        assert_eq!(next_driver_event(&mut observed_events).await, (None, Some(WaitOutcome::Notified)));
        assert_eq!(next_driver_event(&mut observed_events).await, (Some(long_deadline), None));

        let tokio_now = ::tokio::time::Instant::now();
        let short_deadline = fixed_now + Duration::from_millis(20);
        let short_timer = clock.register_timer(short_deadline, Waker::noop().clone());
        assert_eq!(
            next_driver_event(&mut observed_events).await,
            (Some(long_deadline), Some(WaitOutcome::Notified))
        );
        assert_eq!(next_driver_event(&mut observed_events).await, (Some(short_deadline), None));
        assert_eq!(::tokio::time::Instant::now(), tokio_now);

        driver_task.abort();
        assert!(driver_task.await.unwrap_err().is_cancelled());
        clock.unregister_timer(short_timer);
        clock.unregister_timer(long_timer);
        drop(clock);
    }

    #[test]
    fn deadline_wait_fires_at_the_exact_requested_instant() {
        run_with_paused_time(deadline_wait_fires_at_the_exact_requested_instant_case());
    }

    async fn deadline_wait_fires_at_the_exact_requested_instant_case() {
        let notify = Arc::new(Notify::new());
        let driver_waker = Waker::from(Arc::new(DriverWake(Arc::clone(&notify))));
        let (clock, driver) = crate::runtime::InactiveClock::new_shared().activate(driver_waker);
        let base_tokio = ::tokio::time::Instant::now();
        let base_std = base_tokio.into_std();
        let deadline = base_std + Duration::from_millis(37);
        let wake_count = Arc::new(CountingWake(AtomicUsize::new(0)));
        let (events, mut observed_events) = ::tokio::sync::mpsc::unbounded_channel();
        let driver_task = ::tokio::spawn(run_driver(
            driver,
            Arc::clone(&notify),
            move || base_std + ::tokio::time::Instant::now().duration_since(base_tokio),
            move |observed_deadline, outcome| {
                events.send((observed_deadline, outcome)).unwrap();
            },
        ));

        assert_eq!(
            next_driver_event_without_time_advance(&mut observed_events, base_tokio).await,
            (None, None)
        );
        let timer = clock.register_timer(deadline, Waker::from(Arc::clone(&wake_count)));
        assert_eq!(
            next_driver_event_without_time_advance(&mut observed_events, base_tokio).await,
            (None, Some(WaitOutcome::Notified))
        );
        assert_eq!(
            next_driver_event_without_time_advance(&mut observed_events, base_tokio).await,
            (Some(deadline), None)
        );

        ::tokio::time::advance(Duration::from_millis(36)).await;
        let before_deadline = base_tokio + Duration::from_millis(36);
        assert_eq!(::tokio::time::Instant::now(), before_deadline);
        notify.notify_one();
        assert_eq!(
            next_driver_event_without_time_advance(&mut observed_events, before_deadline).await,
            (Some(deadline), Some(WaitOutcome::Notified))
        );
        assert_eq!(
            next_driver_event_without_time_advance(&mut observed_events, before_deadline).await,
            (Some(deadline), None)
        );
        assert_eq!(wake_count.0.load(Ordering::Relaxed), 0);
        assert_eq!(observed_events.try_recv(), Err(::tokio::sync::mpsc::error::TryRecvError::Empty));

        ::tokio::time::advance(Duration::from_millis(1)).await;
        let at_deadline = base_tokio + Duration::from_millis(37);
        assert_eq!(
            next_driver_event_without_time_advance(&mut observed_events, at_deadline).await,
            (Some(deadline), Some(WaitOutcome::Deadline))
        );
        assert_eq!(wake_count.0.load(Ordering::Relaxed), 1);

        driver_task.abort();
        assert!(driver_task.await.unwrap_err().is_cancelled());
        clock.unregister_timer(timer);
        drop(clock);
    }

    #[cfg_attr(
        miri,
        ignore = "requires Tokio's live runtime and real-time timer setup, which Miri does not support; native and cargo careful retain driver completion coverage"
    )]
    #[test]
    fn hidden_driver_task_finishes_when_clock_is_dropped() {
        run_runtime_test(async {
            // Unit access is required because the public API intentionally hides the driver task's
            // join handle; public timing and relocation behavior is covered by integration tests.
            let (entered_wait, mut wait_observer) = ::tokio::sync::mpsc::unbounded_channel();
            let (clock, handle) = Clock::new_tokio_core(move |deadline, outcome| {
                if outcome.is_none() {
                    entered_wait.send((deadline, outcome)).unwrap();
                }
            });
            wait_observer.recv().await.unwrap();
            drop(clock);

            handle.await.unwrap();
        });
    }
}
