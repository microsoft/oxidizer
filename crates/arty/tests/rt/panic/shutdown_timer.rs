// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! A timer installed during cancellation runs only after task retirement.

use std::future::pending;
use std::pin::Pin;
use std::sync::{Arc, mpsc};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use arty::runtime::hook::TaskPanic;
use arty::runtime::{Runtime, ThreadPool};
use arty::time::Clock;
use thread_aware::Unaware;
use tick::{ClockControl, Delay};

use crate::support::JoinHandleExt as _;

struct PanicWake;

impl Wake for PanicWake {
    fn wake(self: Arc<Self>) {
        panic!("final shutdown timer callback");
    }
}

struct WorkerPanicWake(mpsc::Sender<()>);

impl Wake for WorkerPanicWake {
    fn wake(self: Arc<Self>) {
        self.0.send(()).unwrap();
        panic!("worker timer callback");
    }
}

fn shutdown_cause<'a>(error: &'a (dyn std::error::Error + 'static)) -> &'a arty_executor::ShutdownError {
    // Intentional implementation-detail check: keep the first panic cause observable across shutdown propagation.
    std::iter::successors(Some(error), |error| (*error).source())
        .find_map(|error| error.downcast_ref::<arty_executor::ShutdownError>())
        .unwrap()
}

struct CancellationTimer {
    clock: Clock,
    control: ClockControl,
    started: Option<mpsc::Sender<Waker>>,
    retained_timer: mpsc::Sender<Delay>,
    dropped: mpsc::Sender<()>,
}

impl Future for CancellationTimer {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if let Some(started) = self.started.take() {
            started.send(cx.waker().clone()).unwrap();
        }
        Poll::Pending
    }
}

impl Drop for CancellationTimer {
    fn drop(&mut self) {
        // Enable one-step advancement only after registration. This makes the
        // timer due at the worker's final sample without moving earlier time reads.
        let duration = Duration::from_nanos(1);
        let mut timer = self.clock.delay(duration);
        let waker = Waker::from(Arc::new(PanicWake));
        assert!(Pin::new(&mut timer).poll(&mut Context::from_waker(&waker)).is_pending());
        _ = self.control.clone().auto_advance(duration);
        // Transfer the delay to the test thread so its drop does not unregister
        // the timer before worker shutdown wakes it; the test drops it after shutdown.
        self.retained_timer.send(timer).unwrap();
        self.dropped.send(()).unwrap();
    }
}

#[test]
fn final_timer_panic_reports_worker_failure_after_joining_blocking_work() {
    timer_case(true);
}

#[test]
fn final_timer_without_escaped_task_waker_reports_joined_worker_failure() {
    timer_case(false);
}

#[test]
fn worker_panic_cause_reaches_other_task() {
    testing::execute_or_abandon(|| {
        let (runtime, control) = timer_runtime();
        let (started, ready) = mpsc::channel();
        let task = runtime
            .scheduler()
            .spawn_anywhere(Unaware(started), |_, Unaware(started)| async move {
                started.send(()).unwrap();
                pending::<()>().await;
            });
        testing::recv_with_watchdog(&ready).unwrap();
        let (panicked, panic_observed) = mpsc::channel();
        let (retained_timer, retained_timer_observer) = mpsc::channel();
        let timer = runtime.scheduler().spawn_anywhere(
            Unaware((panicked, retained_timer, control)),
            |cx, Unaware((panicked, retained_timer, control))| async move {
                // ZERO completes without registering, so use a positive delay
                // backed by the deterministic advancing clock.
                let duration = Duration::from_nanos(1);
                let mut timer = cx.clock().delay(duration);
                let waker = Waker::from(Arc::new(WorkerPanicWake(panicked)));
                assert!(Pin::new(&mut timer).poll(&mut Context::from_waker(&waker)).is_pending());
                retained_timer.send(timer).unwrap();
                _ = control.auto_advance(duration);
            },
        );
        timer.join().unwrap();
        let retained_timer = testing::recv_with_watchdog(&retained_timer_observer).unwrap();
        testing::recv_with_watchdog(&panic_observed).unwrap();

        let error = task.join().unwrap_err();

        assert!(error.is_shutdown());
        // A worker panic is a runtime failure, not a contained task panic.
        assert_eq!(error.shutdown_cause(), None);
        let stop = runtime.stop().unwrap_err();
        assert_eq!(stop.to_string(), "a runtime worker panicked");
        let task_cause = shutdown_cause(&error);
        let stop_cause = shutdown_cause(&stop);
        // Intentional implementation-detail check: keep the first panic cause observable across shutdown propagation.
        assert!(std::ptr::addr_eq(task_cause.inner(), stop_cause.inner()));
        drop(retained_timer);
    })
    .unwrap();
}

fn timer_case(retain_waker: bool) {
    let (runtime, control) = timer_runtime();
    let (started, ready) = mpsc::channel();
    let (dropped, retired) = mpsc::channel();
    let (retained_timer, retained_timer_observer) = mpsc::channel();
    let task = runtime.scheduler().spawn_anywhere(
        Unaware((started, retained_timer, dropped, control)),
        |cx, Unaware((started, retained_timer, dropped, control))| CancellationTimer {
            clock: cx.clock().clone(),
            control,
            started: Some(started),
            retained_timer,
            dropped,
        },
    );
    let retained = testing::recv_with_watchdog(&ready).unwrap();
    let retained = if retain_waker {
        Some(retained)
    } else {
        drop(retained);
        None
    };
    let (blocking_started, blocking_ready) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let (finished, completed) = mpsc::channel();
    let blocking = runtime.scheduler().spawn_blocking(move || {
        blocking_started.send(()).unwrap();
        testing::recv_with_watchdog(&gate).unwrap();
        finished.send(()).unwrap();
        42
    });
    testing::recv_with_watchdog(&blocking_ready).unwrap();
    let stopper = std::thread::spawn(move || runtime.stop());
    testing::recv_with_watchdog(&retired).unwrap();
    let retained_timer = testing::recv_with_watchdog(&retained_timer_observer).unwrap();
    release.send(()).unwrap();
    assert!(stopper.join().unwrap().is_err());
    testing::recv_with_watchdog(&completed).unwrap();
    assert_eq!(blocking.join().unwrap(), 42);
    assert!(task.join().unwrap_err().is_shutdown());
    if let Some(retained) = retained {
        retained.wake_by_ref();
        let consuming = retained.clone();
        consuming.wake();
        drop(retained);
    }
    drop(retained_timer);
}

fn timer_runtime() -> (Runtime, ClockControl) {
    let control = ClockControl::new();
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1).max_blocking_threads(1))
        .clock(control.clone())
        .on(TaskPanic::ignore())
        .build()
        .unwrap();
    (runtime, control)
}
