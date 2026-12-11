// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg(feature = "rt")]

//! Task failure and shutdown are results, not unwinds or permanently pending joins.

mod support;

use std::error::Error as _;
use std::future::{pending, poll_fn, ready};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::task::{Context as PollContext, Poll, Waker};

use arty::runtime::hook::{HookFn, TaskPanic, TaskSpawn};
use arty::runtime::{Runtime, RuntimeBuilder, ShutdownCause, ThreadPool};
use arty::task::JoinError;
#[cfg(feature = "macros")]
use arty::task::{Context, JoinHandle};
use support::JoinHandleExt as _;
use testing_aids::TEST_TIMEOUT;
use thread_aware::Unaware;

#[cfg(test)]
fn runtime_builder() -> RuntimeBuilder {
    Runtime::builder().thread_pool(ThreadPool::new().async_workers(1).max_blocking_threads(1))
}

#[cfg(test)]
fn runtime() -> Runtime {
    runtime_builder().build().unwrap()
}

#[test]
fn failure_kinds_are_distinct_and_thread_safe() {
    static_assertions::assert_impl_all!(JoinError: std::error::Error, Send, Sync);
    let runtime = runtime_builder().on(TaskPanic::ignore()).build().unwrap();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();
    let panic = scheduler
        .spawn(async |_| std::panic::panic_any(std::cell::Cell::new(42)))
        .join()
        .unwrap_err();
    assert!(panic.is_panic());
    assert!(!panic.is_shutdown());
    assert!(!panic.is_invalid_destination());
    assert_eq!(panic.to_string(), "task panicked");

    runtime.stop().unwrap();
    let shutdown = scheduler.spawn(async |_| ()).join().unwrap_err();
    assert!(!shutdown.is_panic());
    assert!(shutdown.is_shutdown());
    assert!(!shutdown.is_invalid_destination());
    assert_eq!(shutdown.to_string(), "runtime is shutting down");
    assert!(format!("{shutdown:?}").contains("is_shutdown: true"));
    assert!(shutdown.source().is_none());
}

#[cfg(feature = "macros")]
#[arty::test(workers = 1, panic = ignore)]
async fn async_and_blocking_panics_are_join_errors(cx: Context) {
    let scheduler = cx.scheduler();
    let handles: [JoinHandle<()>; 3] = [
        scheduler.spawn(|_| -> std::future::Ready<()> { panic!("factory panic") }),
        scheduler.spawn(async |_| panic!("poll panic")),
        scheduler.spawn_blocking(|| panic!("blocking panic")),
    ];
    for handle in handles {
        let error = handle.await.unwrap_err();
        assert!(error.is_panic());
        assert!(!error.is_shutdown());
        assert_eq!(error.shutdown_cause(), None);
        assert!(error.source().is_none());
    }
    assert_eq!(scheduler.spawn(async |_| 42).await.unwrap(), 42);
}

#[test]
fn blocking_callback_cannot_wait_for_blocking_work() {
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1).max_blocking_threads(2))
        .build()
        .unwrap();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();
    let nested_scheduler = scheduler.clone();
    let outer = scheduler.spawn_blocking(move || {
        let mut inner = Vec::with_capacity(6);
        for _ in 0..6 {
            inner.push(nested_scheduler.spawn_blocking(|| 7));
        }
        let first = inner.into_iter().next().unwrap();
        catch_unwind(AssertUnwindSafe(|| first.join())).is_err()
    });

    assert!(outer.join().unwrap());
    runtime.stop().unwrap();
}

#[test]
fn blocking_callback_block_on_rejects_before_factory_invocation() {
    let caller = runtime();
    let target = Arc::new(runtime());
    let captured = Arc::clone(&target);
    let invoked = Arc::new(AtomicBool::new(false));
    let invoked_by_factory = Arc::clone(&invoked);
    let outcome = caller
        .scheduler()
        .spawn_blocking(move || {
            captured.scheduler().block_on(move |_| {
                invoked_by_factory.store(true, Ordering::Relaxed);
                async { 7 }
            })
        })
        .join()
        .unwrap();

    assert_eq!(outcome.unwrap_err().to_string(), "block_on cannot be called from an Arty worker");
    assert!(!invoked.load(Ordering::Relaxed));
    caller.stop().unwrap();
    Arc::try_unwrap(target).unwrap().stop().unwrap();
}

#[test]
fn shutdown_rejects_a_direct_worker_submission_before_factory_invocation() {
    let runtime = runtime();
    let invoked = Arc::new(AtomicBool::new(false));
    let factory_invoked = Arc::clone(&invoked);

    runtime
        .scheduler()
        .block_on(move |cx| async move {
            cx.control().shutdown();
            let rejected = cx.scheduler().spawn(move |_| {
                factory_invoked.store(true, Ordering::Release);
                async {}
            });
            assert!(rejected.await.unwrap_err().is_shutdown());
        })
        .unwrap();
    runtime.stop().unwrap();

    assert!(!invoked.load(Ordering::Acquire));
}

#[test]
fn a_spawn_hook_can_stop_the_worker_before_it_calls_the_factory() {
    let runtime = runtime();
    runtime
        .scheduler()
        .block_on(async |cx| {
            cx.control()
                .on(HookFn::<TaskSpawn, _>::new(Unaware(cx.control().clone()), |_, Unaware(control)| {
                    control.shutdown();
                    Ok(())
                }));
            let rejected = cx.scheduler().spawn(|_| -> std::future::Ready<()> {
                panic!("a stopped worker must not call the factory");
            });
            assert_eq!(rejected.await.unwrap_err().shutdown_cause(), Some(ShutdownCause::Requested));
        })
        .unwrap();
    runtime.stop().unwrap();
}

#[test]
fn shutdown_cancels_a_direct_worker_submission_before_poll() {
    let runtime = runtime();
    let invoked = Arc::new(AtomicBool::new(false));
    let polled = Arc::new(AtomicBool::new(false));
    let factory_invoked = Arc::clone(&invoked);
    let future_polled = Arc::clone(&polled);

    runtime
        .scheduler()
        .block_on(move |cx| async move {
            let control = cx.control().clone();
            drop(cx.scheduler().spawn(move |_| {
                factory_invoked.store(true, Ordering::Release);
                async move {
                    future_polled.store(true, Ordering::Release);
                }
            }));
            control.shutdown();
        })
        .unwrap();
    runtime.stop().unwrap();

    assert!(invoked.load(Ordering::Acquire));
    assert!(!polled.load(Ordering::Acquire));
}

#[test]
fn shutdown_rejects_blocking_work_before_worker_teardown() {
    let runtime = runtime();

    let result = runtime
        .scheduler()
        .block_on(async |cx| {
            cx.control().shutdown();
            cx.scheduler().spawn_blocking(|| 42).await
        })
        .unwrap();

    if result.is_ok() {
        std::mem::forget(runtime);
        panic!("blocking work must be rejected after shutdown starts");
    }
    runtime.stop().unwrap();
    let error = result.unwrap_err();
    assert!(error.is_shutdown());
    assert!(!error.is_panic());
    assert_eq!(error.shutdown_cause(), Some(ShutdownCause::Requested));
    assert!(error.source().is_none());
}

#[test]
fn shutdown_between_same_worker_tasks_skips_later_poll() {
    let runtime = runtime();
    let invoked = Arc::new(AtomicBool::new(false));
    let polled = Arc::new(AtomicBool::new(false));
    let (stopper, skipped) = runtime
        .scheduler()
        .block_on({
            let invoked = Arc::clone(&invoked);
            let polled = Arc::clone(&polled);
            move |cx| async move {
                let stopper = cx.scheduler().spawn(async |cx| {
                    cx.control().shutdown();
                });
                let skipped = cx.scheduler().spawn(move |_| {
                    invoked.store(true, Ordering::Release);
                    async move {
                        polled.store(true, Ordering::Release);
                    }
                });
                (stopper, skipped)
            }
        })
        .unwrap();

    stopper.join().unwrap();
    let error = skipped.join().unwrap_err();
    assert!(error.is_shutdown());
    assert_eq!(error.shutdown_cause(), Some(ShutdownCause::Requested));
    assert!(error.source().is_none());
    runtime.stop().unwrap();
    assert!(invoked.load(Ordering::Acquire));
    assert!(!polled.load(Ordering::Acquire));
}

#[test]
fn current_worker_stop_cancels_an_awakened_task_before_repolling() {
    let runtime = runtime();
    let polls = Arc::new(AtomicUsize::new(0));
    let (waker_tx, waker_rx) = mpsc::channel();
    let task = runtime
        .scheduler()
        .spawn_anywhere(Unaware((Arc::clone(&polls), waker_tx)), |_, Unaware((polls, waker_tx))| {
            let mut waker_tx = Some(waker_tx);
            poll_fn(move |cx| {
                polls.fetch_add(1, Ordering::SeqCst);
                if let Some(waker_tx) = waker_tx.take() {
                    waker_tx.send(cx.waker().clone()).unwrap();
                }
                Poll::<()>::Pending
            })
        });
    let task_waker = waker_rx.recv_timeout(TEST_TIMEOUT).unwrap();

    runtime
        .scheduler()
        .spawn_anywhere(Unaware(task_waker), |cx, Unaware(task_waker)| async move {
            task_waker.wake_by_ref();
            cx.control().shutdown();
        })
        .join()
        .unwrap();

    assert!(task.join().unwrap_err().is_shutdown());
    runtime.stop().unwrap();
    assert_eq!(polls.load(Ordering::SeqCst), 1);
}

#[test]
fn shutdown_between_remote_tasks_skips_later_poll() {
    let runtime = runtime();
    let invoked = Arc::new(AtomicBool::new(false));
    let polled = Arc::new(AtomicBool::new(false));
    let (stopper, skipped) = runtime
        .scheduler()
        .block_on({
            let invoked = Arc::clone(&invoked);
            let polled = Arc::clone(&polled);
            move |cx| async move {
                let stopper = cx.scheduler().spawn_anywhere(cx.clone(), |cx| async move {
                    cx.control().shutdown();
                });
                let skipped = cx
                    .scheduler()
                    .spawn_anywhere(Unaware((invoked, polled)), |Unaware((invoked, polled))| {
                        invoked.store(true, Ordering::Release);
                        async move {
                            polled.store(true, Ordering::Release);
                        }
                    });
                (stopper, skipped)
            }
        })
        .unwrap();

    stopper.join().unwrap();
    let error = skipped.join().unwrap_err();
    assert!(error.is_shutdown());
    assert_eq!(error.shutdown_cause(), Some(ShutdownCause::Requested));
    runtime.stop().unwrap();
    assert!(invoked.load(Ordering::Acquire));
    assert!(!polled.load(Ordering::Acquire));
}

#[test]
fn external_shutdown_after_registration_keeps_ready_task() {
    let runtime = runtime();
    let control = support::runtime_control(&runtime);
    let invoked = Arc::new(AtomicBool::new(false));
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (blocker, skipped) = runtime
        .scheduler()
        .block_on({
            let invoked = Arc::clone(&invoked);
            move |cx| async move {
                let blocker = cx.scheduler().spawn(move |_| {
                    let mut started_tx = Some(started_tx);
                    poll_fn(move |_| {
                        if let Some(started_tx) = started_tx.take() {
                            started_tx.send(()).unwrap();
                        }
                        release_rx.recv().unwrap();
                        Poll::Ready(())
                    })
                });
                let skipped = cx.scheduler().spawn(move |_| {
                    invoked.store(true, Ordering::Release);
                    async {}
                });
                (blocker, skipped)
            }
        })
        .unwrap();
    started_rx.recv_timeout(TEST_TIMEOUT).unwrap();

    std::thread::spawn(move || control.shutdown()).join().unwrap();
    release_tx.send(()).unwrap();

    blocker.join().unwrap();
    skipped.join().unwrap();
    assert!(invoked.load(Ordering::Acquire));
    runtime.stop().unwrap();
}

#[test]
fn external_shutdown_system_command_precedes_queued_spawn_command() {
    let runtime = runtime();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();
    let control = support::runtime_control(&runtime);
    let invoked = Arc::new(AtomicBool::new(false));
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let blocker = scheduler.spawn(move |_| {
        let mut started_tx = Some(started_tx);
        poll_fn(move |_| {
            if let Some(started_tx) = started_tx.take() {
                started_tx.send(()).unwrap();
            }
            release_rx.recv().unwrap();
            Poll::Ready(())
        })
    });
    started_rx.recv_timeout(TEST_TIMEOUT).unwrap();

    let skipped = scheduler.spawn({
        let invoked = Arc::clone(&invoked);
        move |_| {
            invoked.store(true, Ordering::Release);
            async {}
        }
    });
    control.shutdown();
    release_tx.send(()).unwrap();

    blocker.join().unwrap();
    assert!(skipped.join().unwrap_err().is_shutdown());
    assert!(!invoked.load(Ordering::Acquire));
    runtime.stop().unwrap();
}

#[test]
fn stop_rejects_remote_and_blocking_factories_immediately() {
    runtime()
        .scheduler()
        .block_on(async |cx| {
            cx.control().shutdown();
            let invoked = Arc::new(AtomicBool::new(false));
            let remote = cx.scheduler().spawn({
                let invoked = Arc::clone(&invoked);
                move |_| {
                    invoked.store(true, Ordering::Relaxed);
                    ready(42)
                }
            });
            let blocking = cx.scheduler().spawn_blocking({
                let invoked = Arc::clone(&invoked);
                move || {
                    invoked.store(true, Ordering::Relaxed);
                    42
                }
            });
            let mut context = PollContext::from_waker(Waker::noop());
            for outcome in [pin!(remote).poll(&mut context), pin!(blocking).poll(&mut context)] {
                let Poll::Ready(Err(error)) = outcome else {
                    panic!("rejected submissions must be immediately ready with an error");
                };
                assert!(error.is_shutdown());
            }
            assert!(!invoked.load(Ordering::Relaxed));
        })
        .unwrap();
}

#[test]
fn shutdown_cancels_pending_async_work_and_destroys_its_future() {
    struct Dropped(mpsc::Sender<()>);
    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.send(()).unwrap();
        }
    }

    let runtime = runtime();
    let (started, receive_start) = mpsc::channel();
    let (dropped, receive_drop) = mpsc::channel();
    let task = runtime
        .scheduler()
        .spawn_anywhere(Unaware((started, dropped)), |_, Unaware((started, dropped))| async move {
            let guard = Dropped(dropped);
            started.send(()).unwrap();
            pending::<()>().await;
            drop(guard);
        });
    receive_start.recv_timeout(TEST_TIMEOUT).unwrap();
    runtime.stop().unwrap();
    assert!(task.join().unwrap_err().is_shutdown());
    receive_drop.recv_timeout(TEST_TIMEOUT).unwrap();
}

#[test]
fn queued_blocking_work_is_cancelled_but_running_work_finishes() {
    let runtime = runtime();
    let control = support::runtime_control(&runtime);
    let scheduler = runtime.scheduler();
    let (started, receive_start) = mpsc::channel();
    let (release, receive_release) = mpsc::channel();
    let running = scheduler.spawn_blocking(move || {
        started.send(()).unwrap();
        receive_release.recv().unwrap();
        42
    });
    receive_start.recv_timeout(TEST_TIMEOUT).unwrap();
    let invoked = Arc::new(AtomicBool::new(false));
    let queued = scheduler.spawn_blocking({
        let invoked = Arc::clone(&invoked);
        move || invoked.store(true, Ordering::Relaxed)
    });
    control.shutdown();
    assert!(scheduler.spawn_blocking(|| 7).join().unwrap_err().is_shutdown());
    release.send(()).unwrap();
    assert_eq!(running.join().unwrap(), 42);
    assert!(queued.join().unwrap_err().is_shutdown());
    assert!(!invoked.load(Ordering::Relaxed));
    runtime.stop().unwrap();
}

#[test]
fn blocking_callback_can_poll_rejected_blocking_join_after_shutdown() {
    let runtime = runtime();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();
    let nested_scheduler = scheduler.clone();
    let control = support::runtime_control(&runtime);
    let callback = scheduler.spawn_blocking(move || {
        control.shutdown();
        nested_scheduler.spawn_blocking(|| 7).join()
    });

    let rejected = callback.join().unwrap().unwrap_err();

    assert!(rejected.is_shutdown());
    runtime.stop().unwrap();
}

#[test]
fn root_execution_returns_errors_and_preserves_borrowed_storage() {
    let runtime = runtime_builder().on(TaskPanic::ignore()).build().unwrap();
    assert!(
        runtime
            .scheduler()
            .block_on(async |_| panic!("root panic"))
            .unwrap_err()
            .source()
            .unwrap()
            .downcast_ref::<JoinError>()
            .unwrap()
            .is_panic()
    );
    support::runtime_control(&runtime).shutdown();
    let mut value = 0;
    assert!(
        runtime
            .scheduler()
            .block_on(async |_| value = 42)
            .unwrap_err()
            .source()
            .unwrap()
            .downcast_ref::<JoinError>()
            .unwrap()
            .is_shutdown()
    );
    assert_eq!(value, 0);
    runtime.stop().unwrap();
}

#[test]
fn join_error_is_a_thread_safe_error() {
    static_assertions::assert_impl_all!(JoinError: std::error::Error, Send, Sync);
}

#[test]
fn shutdown_discards_queued_async_factories_before_invocation() {
    let (queued, invoked) = runtime()
        .scheduler()
        .block_on(async |cx| {
            let invoked = Arc::new(AtomicBool::new(false));
            let queued = cx.scheduler().spawn_anywhere(Unaware(Arc::clone(&invoked)), |Unaware(invoked)| {
                invoked.store(true, Ordering::Relaxed);
                ready(())
            });
            cx.control().shutdown();
            (queued, invoked)
        })
        .unwrap();
    assert!(queued.join().unwrap_err().is_shutdown());
    assert!(!invoked.load(Ordering::Relaxed));
}

#[test]
fn cancelling_the_root_returns_a_shutdown_error() {
    let result = runtime().scheduler().block_on(async |cx| {
        cx.control().shutdown();
        pending::<()>().await;
    });
    assert!(
        result
            .unwrap_err()
            .source()
            .unwrap()
            .downcast_ref::<JoinError>()
            .unwrap()
            .is_shutdown()
    );
}

#[cfg(feature = "macros")]
#[arty::test]
#[should_panic(expected = "runtime is shutting down")]
async fn macro_boundary_reports_root_cancellation(cx: arty::task::Context) {
    cx.control().shutdown();
    pending::<()>().await;
}
