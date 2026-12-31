// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(missing_docs, reason = "test module")]

//! Integration tests for [`anyspawn_azure::Runtime`].
//!
//! These drive the runtime adapter on Tokio, using a paused Tokio clock and a
//! manually advanced `tick` clock where time control is part of the scenario.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use anyspawn::Spawner;
use anyspawn_azure::Runtime;
use azure_core::async_runtime::AsyncRuntime;
use azure_core::time::Duration as AzureDuration;
use tick::{Clock, ClockControl};
struct AbortDrop(mpsc::Sender<()>);

impl Drop for AbortDrop {
    fn drop(&mut self) {
        _ = self.0.send(());
    }
}

#[test]
fn runtime_spawn_runs_task_to_completion() {
    // Leave Tokio I/O disabled: Miri on Windows does not support the I/O driver's initialization.
    let native = tokio::runtime::Builder::new_current_thread().build().unwrap();
    native.block_on(async {
        let runtime = Runtime::new(Spawner::new_tokio(None), Clock::new_tokio());
        let ran = Arc::new(AtomicBool::new(false));
        let ran_in_task = Arc::clone(&ran);

        let task = runtime.spawn(Box::pin(async move {
            ran_in_task.store(true, Ordering::SeqCst);
        }));
        task.await.unwrap();

        assert!(ran.load(Ordering::SeqCst));
    });
}

#[test]
fn runtime_spawn_preserves_task_panics_as_join_errors() {
    // Leave Tokio I/O disabled: Miri on Windows does not support the I/O driver's initialization.
    let native = tokio::runtime::Builder::new_current_thread().build().unwrap();
    native.block_on(async {
        let runtime = Runtime::new(Spawner::new_tokio(None), Clock::new_tokio());
        let error = runtime.spawn(Box::pin(async { panic!("task failed") })).await.unwrap_err();

        let error = error.downcast_ref::<anyspawn::JoinError>().unwrap();
        assert!(error.is_panic());
        assert!(!error.is_cancelled());
    });
}

#[test]
fn runtime_shutdown_preserves_the_join_error() {
    // Leave Tokio I/O disabled: Miri on Windows does not support the I/O driver's initialization.
    let native = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let runtime = {
        let _entered = native.enter();
        Runtime::new(Spawner::new_tokio(native.handle().clone()), Clock::new_tokio())
    };
    let task = runtime.spawn(Box::pin(std::future::pending::<()>()));
    drop(native);

    let error = futures::executor::block_on(task).unwrap_err();
    let error = error.downcast_ref::<anyspawn::JoinError>().unwrap();
    assert!(error.is_cancelled());
    assert!(!error.is_panic());
}

#[cfg(feature = "azure-identity")]
#[test]
fn executor_reports_shutdown_as_an_io_error_without_running_the_command() {
    use std::ffi::OsStr;

    use azure_identity::Executor;

    // Leave Tokio I/O disabled: Miri on Windows does not support the I/O driver's initialization.
    let native = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let runtime = {
        let _entered = native.enter();
        Runtime::new(Spawner::new_tokio(native.handle().clone()), Clock::new_tokio())
    };
    drop(native);

    let error = futures::executor::block_on(runtime.run(OsStr::new("not-started"), &[])).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::Other);
    assert!(
        error
            .get_ref()
            .unwrap()
            .downcast_ref::<anyspawn::JoinError>()
            .unwrap()
            .is_cancelled()
    );
}

#[test]
fn runtime_abort_resolves_without_waiting() {
    testing::execute_or_terminate_process(|| {
        // Leave Tokio I/O disabled: Miri on Windows does not support the I/O driver's initialization.
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(async {
                let runtime = Runtime::new(Spawner::new_tokio(None), Clock::new_tokio());
                let (dropped, task_dropped) = mpsc::channel();
                let (started_tx, started_rx) = tokio::sync::oneshot::channel();
                let guard = AbortDrop(dropped);
                let mut task = runtime.spawn(Box::pin(async move {
                    let _guard = guard;
                    started_tx.send(()).unwrap();
                    std::future::pending::<()>().await;
                }));

                started_rx.await.unwrap();
                task.abort();
                // Under paused Tokio time, the runtime drains all runnable tasks (including the
                // aborted task) before auto-advancing the simulated clock. If `abort()` failed to
                // wake the task (e.g., under mutation testing), the runtime becomes idle and
                // immediately advances simulated time so the test fails deterministically without
                // real-time waiting or hanging.
                let outcome = tokio::time::timeout(Duration::from_secs(1), &mut task)
                    .await
                    .expect("aborted task should complete before simulated time advances");
                outcome.unwrap();
                task_dropped.try_recv().expect("aborted task should have dropped its guard");
            });
    });
}

#[test]
fn runtime_sleep_completes_when_the_clock_advances() {
    /// Records whether polling registered a wake through the controlled clock.
    struct WakeFlag(AtomicBool);

    impl std::task::Wake for WakeFlag {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let control = ClockControl::new();
    let runtime = Runtime::new(Spawner::new_tokio(None), control.to_clock());
    let delay = AzureDuration::milliseconds(1);
    let mut sleep = runtime.sleep(delay);
    let woken = Arc::new(WakeFlag(AtomicBool::new(false)));
    let waker = Waker::from(Arc::clone(&woken));
    let mut context = Context::from_waker(&waker);

    assert!(matches!(sleep.as_mut().poll(&mut context), Poll::Pending));
    assert!(!woken.0.load(Ordering::SeqCst));
    control.advance(Duration::try_from(delay).unwrap());
    assert!(woken.0.load(Ordering::SeqCst));
    assert!(matches!(sleep.as_mut().poll(&mut context), Poll::Ready(())));
}

#[test]
fn runtime_yield_now_yields_once_then_completes() {
    use std::task::{Context, Poll};

    use futures::task::noop_waker;

    let runtime = Runtime::new(Spawner::new_tokio(None), ClockControl::new().to_clock());
    let mut future = runtime.yield_now();

    let waker = noop_waker();
    let mut cx = Context::from_waker(&waker);

    // The first poll must yield (Pending) before the future completes.
    assert_eq!(future.as_mut().poll(&mut cx), Poll::Pending);
    assert_eq!(future.as_mut().poll(&mut cx), Poll::Ready(()));
}

#[test]
fn runtime_converts_into_dyn_runtime() {
    // Leave Tokio I/O disabled: Miri on Windows does not support the I/O driver's initialization.
    let native = tokio::runtime::Builder::new_current_thread().build().unwrap();
    native.block_on(async {
        let runtime: Arc<dyn AsyncRuntime> = Runtime::new(Spawner::new_tokio(None), Clock::new_tokio()).into();

        runtime.spawn(Box::pin(async {})).await.unwrap();
    });
}

#[test]
fn runtime_accessors_round_trip() {
    // Leave Tokio I/O disabled: Miri on Windows does not support the I/O driver's initialization.
    let native = tokio::runtime::Builder::new_current_thread().build().unwrap();
    native.block_on(async {
        let runtime = Runtime::new(Spawner::new_tokio(None), Clock::new_tokio());

        // `spawner` and `clock` expose the wrapped components; rebuild from them.
        let runtime = Runtime::new(runtime.spawner().clone(), runtime.clock().clone());

        runtime.yield_now().await;
    });
}
