// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Relocation of runtime-bound `ContextHandle<C>` values across workers.

use arty::io::ContextHandle;

use crate::*;

assert_impl_all!(ContextHandle<TestContext<CacheContext>>: Clone, Send, ThreadAware, fmt::Debug);

#[test]
fn relocating_context_handle_to_uninitialized_worker_initializes_destination_driver() {
    let runtime = runtime(WORKERS);
    let workers = worker_schedulers(&runtime, WORKERS);
    let scenario = Scenario::options(RolePlan::PreferPrimary);

    // Initialize only worker 0's driver via `Io::context`.
    let (origin, handle) = workers[0]
        .spawn({
            let scenario = scenario.clone();
            async move |cx| {
                let handle = cx.io().context::<TestContext<CacheContext>>(move || Ok(scenario)).unwrap();
                (cx.thread().id(), handle)
            }
        })
        .join()
        .unwrap();

    assert_eq!(handle.thread.as_ref().unwrap().id(), origin);
    assert!(format!("{handle:?}").contains("ContextHandle"));
    let cloned = handle.clone();
    assert_eq!(cloned.thread.as_ref().unwrap().id(), origin);
    assert_eq!(scenario.context_constructions.load(Ordering::SeqCst), 1);
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), 1);

    let target = workers[1].spawn(async |cx| cx.thread().clone()).join().unwrap();

    // Moving the handle onto worker 1 must lazily create worker 1's driver during relocation.
    let relocated_thread = workers[0]
        .spawn({
            let target = target.clone();
            async move |cx| {
                cx.scheduler()
                    .spawn_at(&target, handle, |relocated| async move { relocated.into_inner().thread.unwrap() })
                    .await
                    .unwrap()
            }
        })
        .join()
        .unwrap();

    assert_ne!(origin, target.id());
    assert_eq!(relocated_thread.id(), target.id());
    assert_eq!(scenario.context_constructions.load(Ordering::SeqCst), 1);
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), 2);
    assert_eq!(scenario.initialized.load(Ordering::SeqCst), 2);

    runtime.stop().unwrap();
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 2);
}

#[test]
fn relocating_context_handle_from_non_worker_thread_initializes_destination_driver() {
    let runtime = runtime(WORKERS);
    let workers = worker_schedulers(&runtime, WORKERS);
    let scenario = Scenario::options(RolePlan::PreferPrimary);

    let (origin, mut handle) = workers[0]
        .spawn({
            let scenario = scenario.clone();
            async move |cx| {
                let handle = cx.io().context::<TestContext<CacheContext>>(move || Ok(scenario)).unwrap();
                (cx.thread().clone(), handle)
            }
        })
        .join()
        .unwrap();
    let target = workers[1].spawn(async |cx| cx.thread().clone()).join().unwrap();

    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), 1);

    // Relocating on a non-worker thread dispatches driver initialization to worker 1 synchronously.
    handle.relocate(Some(&origin), &target);

    assert_eq!(handle.thread.as_ref().unwrap().id(), target.id());
    assert_eq!(scenario.context_constructions.load(Ordering::SeqCst), 1);
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), 2);
    assert_eq!(scenario.initialized.load(Ordering::SeqCst), 2);

    runtime.stop().unwrap();
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 2);
}

#[test]
fn relocating_context_handle_to_foreign_runtime_leaves_handle_unchanged() {
    let source_runtime = runtime(1);
    let foreign_runtime = runtime(1);
    let scenario = Scenario::options(RolePlan::PreferPrimary);

    let (source_thread, mut handle) = source_runtime
        .scheduler()
        .block_on({
            let scenario = scenario.clone();
            async move |cx| {
                let handle = cx.io().context::<TestContext<CacheContext>>(move || Ok(scenario)).unwrap();
                (cx.thread().clone(), handle)
            }
        })
        .unwrap();
    let foreign_thread = foreign_runtime.scheduler().block_on(async |cx| cx.thread().clone()).unwrap();

    handle.relocate(Some(&source_thread), &foreign_thread);

    assert_eq!(handle.into_inner().thread.unwrap().id(), source_thread.id());
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), 1);

    source_runtime.stop().unwrap();
    foreign_runtime.stop().unwrap();
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 1);
}

#[test]
fn relocating_context_handle_when_destination_driver_fails_shuts_down_runtime() {
    let runtime = runtime(WORKERS);
    let workers = worker_schedulers(&runtime, WORKERS);
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    scenario.fail_driver_at.store(2, Ordering::SeqCst);

    let target = workers[1].spawn(async |cx| cx.thread().clone()).join().unwrap();
    let handle = workers[0]
        .spawn(async move |cx| cx.io().context::<TestContext<CacheContext>>(move || Ok(scenario)).unwrap())
        .join()
        .unwrap();

    // Moving to worker 1 triggers the failing second driver attempt during relocation,
    // which is fatal and terminates the runtime.
    let join_result = workers[0]
        .spawn(async move |cx| {
            cx.scheduler()
                .spawn_at(&target, handle, |relocated| async move {
                    _ = relocated;
                })
                .await
        })
        .join();
    assert!(join_result.is_err() || join_result.unwrap().is_err());

    let error = runtime.stop().unwrap_err();
    assert!(error.to_string().contains("driver construction failed"));
}
