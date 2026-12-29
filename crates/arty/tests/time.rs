// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Worker clocks advance timers and remain usable after relocation.

#![cfg(all(feature = "rt", feature = "macros"))]
#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

use std::sync::mpsc;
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
    let source_thread_id = context.thread().id();
    let (registered, registration) = mpsc::channel();
    let handles: Vec<_> = (0..count)
        .map(|_| {
            let registered = registered.clone();
            if relocate {
                let destination = context.control().workers().find(|worker| worker != context.thread()).unwrap();
                context.scheduler().spawn_at(
                    &destination,
                    (context.clone(), Unaware((registered, source_thread_id))),
                    |(context, Unaware((registered, source_thread_id)))| async move {
                        assert_eq!(context.thread().id(), std::thread::current().id());
                        assert_ne!(context.thread().id(), source_thread_id);
                        let mut delay = Box::pin(context.clock().delay(CONTROLLED_TIMER_STEP));
                        let mut registered = Some(registered);
                        std::future::poll_fn(move |cx| {
                            let poll = delay.as_mut().poll(cx);
                            if poll.is_pending()
                                && let Some(registered) = registered.take()
                            {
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
                    let mut registered = Some(registered);
                    std::future::poll_fn(move |cx| {
                        let poll = delay.as_mut().poll(cx);
                        if poll.is_pending()
                            && let Some(registered) = registered.take()
                        {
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
