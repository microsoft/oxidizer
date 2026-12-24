// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime clock callbacks wake work on the correct worker.

use std::pin::Pin;
use std::sync::{Arc, mpsc};
use std::task::{Context as PollContext, Poll, Wake, Waker};
use std::thread;
use std::time::Duration;

use arty::runtime::{Runtime, ThreadPool};
use tick::ClockControl;

const CONTROLLED_TIMER_STEP: Duration = Duration::from_secs(1);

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

    // Clock advancement stays on this thread for the identity assertion; the watchdog also bounds runtime teardown.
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
