// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Relocation of runtime-bound `ContextHandle<C>` values across workers.

use arty::io::ContextHandle;

use crate::io::*;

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
#[should_panic(expected = "ThreadAware::relocate must be called on the destination thread")]
fn relocating_context_handle_on_wrong_thread_panics() {
    let runtime = runtime(WORKERS);
    let workers = worker_schedulers(&runtime, WORKERS);
    let scenario = Scenario::options(RolePlan::PreferPrimary);

    let (origin, mut handle) = workers[0]
        .spawn(async move |cx| {
            let handle = cx.io().context::<TestContext<CacheContext>>(move || Ok(scenario)).unwrap();
            (cx.thread().clone(), handle)
        })
        .join()
        .unwrap();
    let target = workers[1].spawn(async |cx| cx.thread().clone()).join().unwrap();

    // Violating the `ThreadAware::relocate` contract by calling it from a non-destination thread panics.
    handle.relocate(Some(&origin), &target);
}

#[test]
fn relocating_context_handle_to_foreign_runtime_leaves_handle_unchanged() {
    let source_runtime = runtime(1);
    let foreign_runtime = runtime(1);
    let scenario = Scenario::options(RolePlan::PreferPrimary);

    let (source_thread, handle) = source_runtime
        .scheduler()
        .block_on({
            let scenario = scenario.clone();
            async move |cx| {
                let handle = cx.io().context::<TestContext<CacheContext>>(move || Ok(scenario)).unwrap();
                (cx.thread().clone(), handle)
            }
        })
        .unwrap();

    let relocated = foreign_runtime
        .scheduler()
        .block_on({
            let source_thread = source_thread.clone();
            async move |cx| {
                let mut handle = handle;
                handle.relocate(Some(&source_thread), cx.thread());
                handle
            }
        })
        .unwrap();

    assert_eq!(relocated.into_inner().thread.unwrap().id(), source_thread.id());
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), 1);

    source_runtime.stop().unwrap();
    foreign_runtime.stop().unwrap();
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 1);
}

#[test]
#[ignore = "flaky test on linux-arm64 where relocation can complete before observing runtime shutdown; re-enable once relocation and runtime shutdown observation are coordinated deterministically without depending on thread scheduling"]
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
    // The driver failure starts cooperative shutdown, so the task can complete before
    // cancellation. `runtime.stop()` must surface the fatal driver construction error.
    _ = workers[0]
        .spawn(async move |cx| {
            cx.scheduler()
                .spawn_at(&target, handle, |relocated| async move {
                    _ = relocated;
                })
                .await
        })
        .join();

    let error = runtime.stop().unwrap_err();
    assert!(error.to_string().contains("driver construction failed"));
}

#[test]
fn relocating_context_handle_during_shutdown_does_not_initialize_driver() {
    struct RelocateOnDrop {
        origin: Thread,
        target: Thread,
        handle: ContextHandle<TestContext<CacheContext>>,
        relocated: Arc<AtomicBool>,
    }

    impl Drop for RelocateOnDrop {
        fn drop(&mut self) {
            self.handle.relocate(Some(&self.origin), &self.target);
            self.relocated.store(true, Ordering::SeqCst);
        }
    }

    let runtime = runtime(WORKERS);
    let workers = worker_schedulers(&runtime, WORKERS);
    let scenario = Scenario::options(RolePlan::PreferPrimary);

    // Initialize only worker 0's driver.
    let (origin, handle) = workers[0]
        .spawn({
            let scenario = scenario.clone();
            async move |cx| {
                let handle = cx.io().context::<TestContext<CacheContext>>(move || Ok(scenario)).unwrap();
                (cx.thread().clone(), handle)
            }
        })
        .join()
        .unwrap();
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), 1);

    let (ready_tx, ready_rx) = mpsc::channel();
    let relocated = Arc::new(AtomicBool::new(false));
    let handle = thread_aware::Unaware(handle);

    // Park a task on worker 1 without relocating `handle`; when `runtime.stop()` cancels
    // the task on worker 1, its drop guard relocates `handle` onto worker 1 during shutdown.
    let task = workers[1].spawn({
        let relocated = Arc::clone(&relocated);
        async move |cx| {
            let _guard = RelocateOnDrop {
                origin,
                target: cx.thread().clone(),
                handle: handle.0,
                relocated,
            };
            ready_tx.send(()).unwrap();
            std::future::pending::<()>().await;
        }
    });
    ready_rx.recv().unwrap();

    runtime.stop().unwrap();
    _ = task.join();

    // Relocating during shutdown must not initialize a new driver on worker 1.
    assert!(relocated.load(Ordering::SeqCst));
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 1);
}
