// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(missing_docs, reason = "test module")]
#![cfg(not(miri))] // Miri cannot run tokio's runtime or spawn OS processes.

//! Integration tests for [`anyspawn_azure::Runtime`].
//!
//! These drive the runtime adapter on a real Tokio spawner and clock.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyspawn::Spawner;
use anyspawn_azure::Runtime;
use azure_core::async_runtime::AsyncRuntime;
use azure_core::time::Duration;
use tick::Clock;

#[tokio::test]
async fn runtime_spawn_runs_task_to_completion() {
    let runtime = Runtime::new(Spawner::new_tokio(None), Clock::new_tokio());
    let ran = Arc::new(AtomicBool::new(false));
    let ran_in_task = Arc::clone(&ran);

    let task = runtime.spawn(Box::pin(async move {
        ran_in_task.store(true, Ordering::SeqCst);
    }));
    task.await.unwrap();

    assert!(ran.load(Ordering::SeqCst));
}

#[tokio::test]
async fn runtime_spawn_preserves_task_panics_as_join_errors() {
    let runtime = Runtime::new(Spawner::new_tokio(None), Clock::new_tokio());
    let error = runtime.spawn(Box::pin(async { panic!("task failed") })).await.unwrap_err();

    let error = error.downcast_ref::<anyspawn::JoinError>().unwrap();
    assert!(error.is_panic());
    assert!(!error.is_cancelled());
}

#[test]
fn runtime_shutdown_preserves_the_join_error() {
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

    let native = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let runtime = {
        let _entered = native.enter();
        Runtime::new(Spawner::new_tokio(native.handle().clone()), Clock::new_tokio())
    };
    drop(native);

    // A path that ends with `.exe` reaches the spawner without a Windows lookup.
    let error = futures::executor::block_on(runtime.run(OsStr::new("./not-started.exe"), &[])).unwrap_err();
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

#[cfg(all(feature = "azure-identity", windows))]
#[test]
fn executor_reports_a_missing_windows_program_as_not_found_without_running_it() {
    use std::ffi::OsStr;

    use azure_identity::Executor;

    let native = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let runtime = {
        let _entered = native.enter();
        Runtime::new(Spawner::new_tokio(native.handle().clone()), Clock::new_tokio())
    };
    // A dropped runtime would fail any spawn, so `NotFound` comes from the lookup.
    drop(native);

    let error = futures::executor::block_on(runtime.run(OsStr::new("anyspawn-azure-missing-program"), &[])).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
}

#[tokio::test]
async fn runtime_abort_resolves_without_waiting() {
    let runtime = Runtime::new(Spawner::new_tokio(None), Clock::new_tokio());

    // The task never completes on its own; aborting must wake the waiter so the
    // await resolves rather than hanging forever. The timeout bounds the wait so
    // a broken `abort` fails the test promptly instead of hanging.
    let task = runtime.spawn(Box::pin(std::future::pending::<()>()));
    task.abort();

    tokio::time::timeout(std::time::Duration::from_secs(10), task)
        .await
        .expect("abort should wake the waiter so the task resolves promptly")
        .unwrap();
}

#[tokio::test]
async fn runtime_sleep_completes() {
    let runtime = Runtime::new(Spawner::new_tokio(None), Clock::new_tokio());

    runtime.sleep(Duration::milliseconds(1)).await;
}

#[tokio::test]
async fn runtime_yield_now_yields_once_then_completes() {
    use std::task::{Context, Poll};

    use futures::task::noop_waker;

    let runtime = Runtime::new(Spawner::new_tokio(None), Clock::new_tokio());
    let mut future = runtime.yield_now();

    let waker = noop_waker();
    let mut cx = Context::from_waker(&waker);

    // The first poll must yield (Pending) before the future completes.
    assert_eq!(future.as_mut().poll(&mut cx), Poll::Pending);
    assert_eq!(future.as_mut().poll(&mut cx), Poll::Ready(()));
}

#[tokio::test]
async fn runtime_converts_into_dyn_runtime() {
    let runtime: Arc<dyn AsyncRuntime> = Runtime::new(Spawner::new_tokio(None), Clock::new_tokio()).into();

    runtime.spawn(Box::pin(async {})).await.unwrap();
}

#[tokio::test]
async fn runtime_accessors_round_trip() {
    let runtime = Runtime::new(Spawner::new_tokio(None), Clock::new_tokio());

    // `spawner` and `clock` expose the wrapped components; rebuild from them.
    let runtime = Runtime::new(runtime.spawner().clone(), runtime.clock().clone());

    runtime.yield_now().await;
}

#[cfg(feature = "azure-identity")]
#[tokio::test]
async fn runtime_executor_runs_command() {
    use std::ffi::OsStr;

    use azure_identity::Executor;

    let runtime = Runtime::new(Spawner::new_tokio(None), Clock::new_tokio());

    #[cfg(windows)]
    let output = runtime
        .run(OsStr::new("cmd"), &[OsStr::new("/C"), OsStr::new("echo hello")])
        .await
        .unwrap();
    #[cfg(not(windows))]
    let output = runtime
        .run(OsStr::new("/bin/sh"), &[OsStr::new("-c"), OsStr::new("echo hello")])
        .await
        .unwrap();

    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("hello"));
}

#[cfg(feature = "azure-identity")]
#[tokio::test]
async fn runtime_converts_into_dyn_executor() {
    use std::ffi::OsStr;

    use azure_identity::Executor;

    let executor: Arc<dyn Executor> = Runtime::new(Spawner::new_tokio(None), Clock::new_tokio()).into();

    #[cfg(windows)]
    let output = executor
        .run(OsStr::new("cmd"), &[OsStr::new("/C"), OsStr::new("echo hello")])
        .await
        .unwrap();
    #[cfg(not(windows))]
    let output = executor
        .run(OsStr::new("/bin/sh"), &[OsStr::new("-c"), OsStr::new("echo hello")])
        .await
        .unwrap();

    assert!(output.status.success());
}
