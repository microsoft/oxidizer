// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Worker clocks advance timers and remain usable after relocation.

#![cfg(all(feature = "rt", feature = "macros"))]
#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

use std::pin::Pin;
use std::sync::{Arc, mpsc};
use std::task::{Context as PollContext, Poll, Wake, Waker};
use std::thread;
use std::time::Duration;

use arty::runtime::{Runtime, ThreadPool};
use thread_aware::Unaware;
use tick::ClockControl;

const TIMER_COUNT: usize = 8;
const CONTROLLED_TIMER_STEP: Duration = Duration::from_secs(1);

#[test]
fn many_timers_with_relocation_ensure_advanced() {
    controlled_timers(true, TIMER_COUNT);
}

#[test]
fn many_timers_ensure_advanced() {
    controlled_timers(false, TIMER_COUNT);
}

#[test]
fn timer_with_relocated_context() {
    controlled_timers(true, 1);
}

fn controlled_timers(relocate: bool, count: usize) {
    let control = ClockControl::new();
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(2))
        .clock(control.clone())
        .build()
        .unwrap();
    let context = runtime.scheduler().block_on(async |cx| cx).unwrap();
    let (registered, registration) = mpsc::channel();
    let handles: Vec<_> = (0..count)
        .map(|_| {
            let registered = registered.clone();
            if relocate {
                context.scheduler().spawn_anywhere(
                    (context.clone(), Unaware(registered)),
                    |(context, Unaware(registered))| async move {
                        let mut delay = Box::pin(context.clock().delay(CONTROLLED_TIMER_STEP));
                        std::future::poll_fn(move |cx| {
                            let poll = delay.as_mut().poll(cx);
                            if poll.is_pending() {
                                registered.send(()).unwrap();
                            }
                            poll
                        })
                        .await;
                    },
                )
            } else {
                context.scheduler().spawn(move |context| async move {
                    let mut delay = Box::pin(context.clock().delay(CONTROLLED_TIMER_STEP));
                    std::future::poll_fn(move |cx| {
                        let poll = delay.as_mut().poll(cx);
                        if poll.is_pending() {
                            registered.send(()).unwrap();
                        }
                        poll
                    })
                    .await;
                })
            }
        })
        .collect();
    drop(registered);
    for _ in 0..count {
        testing::recv_with_watchdog(&registration).unwrap();
    }

    testing::execute_or_terminate_process(move || {
        control.advance(CONTROLLED_TIMER_STEP);
        for handle in handles {
            futures::executor::block_on(handle).unwrap();
        }
        runtime.stop().unwrap();
    });
}

#[test]
fn controlled_timer_callback_submission_wakes_bound_worker() {
    struct SpawnOnWake {
        scheduler: arty::task::Scheduler,
        task_ran: mpsc::Sender<(thread::ThreadId, thread::ThreadId)>,
    }

    impl Wake for SpawnOnWake {
        fn wake(self: Arc<Self>) {
            let callback_thread = thread::current().id();
            let task_ran = self.task_ran.clone();
            drop(self.scheduler.spawn(move |_| async move {
                task_ran.send((callback_thread, thread::current().id())).unwrap();
            }));
        }
    }

    struct TimerWakeHarness {
        callback_delay: Pin<Box<tick::Delay>>,
        callback_waker: Waker,
        registration: Option<mpsc::Sender<thread::ThreadId>>,
    }

    impl Future for TimerWakeHarness {
        type Output = ();

        fn poll(self: Pin<&mut Self>, _cx: &mut PollContext<'_>) -> Poll<Self::Output> {
            let this = self.get_mut();
            if let Some(registration) = this.registration.take() {
                assert_eq!(
                    this.callback_delay
                        .as_mut()
                        .poll(&mut PollContext::from_waker(&this.callback_waker)),
                    Poll::Pending
                );
                registration.send(thread::current().id()).unwrap();
            }
            Poll::Pending
        }
    }

    let control = ClockControl::new();
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .clock(control.clone())
        .build()
        .unwrap();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();
    let (timer_registered, registration) = mpsc::channel();
    let (task_ran, completion) = mpsc::channel();
    let _timer_task = scheduler.spawn(move |cx| TimerWakeHarness {
        callback_delay: Box::pin(cx.clock().delay(CONTROLLED_TIMER_STEP)),
        callback_waker: Waker::from(Arc::new(SpawnOnWake {
            scheduler: cx.scheduler().clone(),
            task_ran,
        })),
        registration: Some(timer_registered),
    });
    let worker_thread = testing::recv_with_watchdog(&registration).unwrap();
    let control_thread = thread::current().id();

    let observed_threads = testing::execute_or_terminate_process(move || {
        control.advance(CONTROLLED_TIMER_STEP);
        let observed_threads = testing::recv_with_watchdog(&completion);
        runtime.stop().unwrap();
        observed_threads
    });

    assert_eq!(
        observed_threads.expect("the controlled timer callback submission must wake its bound worker"),
        (control_thread, worker_thread)
    );
}
