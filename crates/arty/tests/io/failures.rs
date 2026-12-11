// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Initialization failures and shutdown races.

use crate::*;

#[test]
fn provider_panic_passes_through_on_the_assigned_worker() {
    let runtime = runtime(1);
    let provider_calls = Arc::new(AtomicUsize::new(0));

    let panic = runtime
        .scheduler()
        .block_on(async |cx| {
            catch_unwind(AssertUnwindSafe(|| {
                cx.io()
                    .context::<TestContext<CacheContext>>(|| panic!("local options provider failed"))
                    .unwrap();
            }))
            .unwrap_err()
        })
        .unwrap();

    assert_eq!(*panic.downcast::<&str>().unwrap(), "local options provider failed");
    let error = runtime
        .scheduler()
        .block_on({
            let provider_calls = Arc::clone(&provider_calls);
            async move |cx| {
                cx.io()
                    .context::<TestContext<CacheContext>>(move || {
                        provider_calls.fetch_add(1, Ordering::SeqCst);
                        Ok(Scenario::options(RolePlan::PreferPrimary))
                    })
                    .unwrap_err()
            }
        })
        .unwrap();
    assert_eq!(error.to_string(), "I/O context is unavailable because initialization failed");
    assert_eq!(provider_calls.load(Ordering::SeqCst), 0);
    runtime.stop().unwrap();
}

#[test]
fn scheduler_spawn_methods_accept_io_errors_as_outputs() {
    let runtime = runtime(1);
    let cx = runtime.scheduler().block_on(async |cx| cx).unwrap();
    let io = cx.io().clone();
    let worker = cx.thread().clone();

    let anywhere = cx.scheduler().spawn_anywhere(io.clone(), |io| async move {
        io.context::<TestContext<OptionsFailure>>(|| {
            Err(Box::new(std::io::Error::other("options failed")) as Box<dyn std::error::Error + Send + Sync>)
        })
    });
    assert_eq!(anywhere.join().unwrap().unwrap_err().to_string(), "options failed");

    let at = cx.scheduler().spawn_at(&worker, io, |io| async move {
        io.context::<TestContext<SpawnAtOptionsFailure>>(|| {
            Err(Box::new(std::io::Error::other("options failed")) as Box<dyn std::error::Error + Send + Sync>)
        })
    });
    assert_eq!(at.join().unwrap().unwrap_err().to_string(), "options failed");
    runtime.stop().unwrap();
}

#[test]
fn external_initialization_failure_is_returned_and_stops_runtime() {
    let runtime = runtime(1);
    let cx = runtime.scheduler().block_on(async |cx| cx).unwrap();
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    scenario.fail_driver_at.store(1, Ordering::SeqCst);

    let error = {
        let scenario = scenario.clone();
        thread::spawn(move || {
            cx.io()
                .context::<TestContext<ExternalConstructionFailure>>(move || Ok(scenario))
                .unwrap_err()
                .to_string()
        })
        .join()
        .unwrap()
    };

    assert_eq!(error, "driver construction failed");
    assert_eq!(runtime.stop().unwrap_err().to_string(), "driver construction failed");
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 0);
}

#[test]
fn context_reports_driver_construction_failure_and_stops_runtime() {
    let runtime = runtime(1);
    let worker = worker_schedulers(&runtime, 1).pop().unwrap();
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    scenario.fail_driver_at.store(1, Ordering::SeqCst);

    let error = worker
        .spawn({
            let scenario = scenario.clone();
            async move |cx| {
                cx.io()
                    .context::<TestContext<ConstructionFailure>>(move || Ok(scenario))
                    .unwrap_err()
                    .to_string()
            }
        })
        .join()
        .unwrap();
    assert_eq!(error, "driver construction failed");
    assert_eq!(runtime.stop().unwrap_err().to_string(), "driver construction failed");
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 0);
}

#[test]
fn driver_failure_is_attached_to_tasks_cancelled_by_shutdown() {
    let runtime = runtime(1);
    let worker = worker_schedulers(&runtime, 1).pop().unwrap();
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    scenario.fail_driver_at.store(1, Ordering::SeqCst);
    let (started_tx, started_rx) = mpsc::channel();
    let pending = worker.spawn(move |_| async move {
        started_tx.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    started_rx.recv_timeout(testing_aids::TEST_TIMEOUT).unwrap();

    let failure = worker.spawn({
        async move |cx| {
            cx.io()
                .context::<TestContext<ConstructionFailure>>(move || Ok(scenario))
                .unwrap_err()
                .to_string()
        }
    });

    assert_eq!(failure.join().unwrap(), "driver construction failed");
    let cancellation = pending.join().unwrap_err();
    assert!(cancellation.is_shutdown());
    assert!(!cancellation.is_panic());
    assert_eq!(cancellation.shutdown_cause(), None);
    let rejected = worker.spawn(async |_| 42).join().unwrap_err();
    assert!(rejected.is_shutdown());
    assert!(!rejected.is_panic());
    assert_eq!(rejected.shutdown_cause(), None);
    let shutdown = cancellation
        .source()
        .unwrap()
        .downcast_ref::<arty_executor::ShutdownError>()
        .unwrap();
    assert_eq!(shutdown.to_string(), "driver construction failed");
    assert!(std::ptr::addr_eq(
        shutdown.inner(),
        rejected
            .source()
            .unwrap()
            .downcast_ref::<arty_executor::ShutdownError>()
            .unwrap()
            .inner()
    ));
    let mut source = Some(shutdown.inner());
    let mut driver_error_found = false;
    while let Some(error) = source {
        driver_error_found |= error.downcast_ref::<DriverError>().is_some();
        source = error.source();
    }
    assert!(driver_error_found);
    assert_eq!(runtime.stop().unwrap_err().to_string(), "driver construction failed");
}

#[cfg(feature = "macros")]
#[arty::test]
#[should_panic(expected = "runtime is shutting down: driver construction failed")]
async fn macro_panic_includes_the_runtime_shutdown_cause(cx: arty::task::Context) {
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    scenario.fail_driver_at.store(1, Ordering::SeqCst);

    let error = cx
        .io()
        .context::<TestContext<ConstructionFailure>>(move || Ok(scenario))
        .unwrap_err();
    assert_eq!(error.to_string(), "driver construction failed");
    std::future::pending::<()>().await;
}

#[test]
fn context_returns_error_after_requesting_shutdown_on_initialization_failure() {
    let runtime = runtime(1);
    let worker = worker_schedulers(&runtime, 1).pop().unwrap();
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    scenario.fail_driver_at.store(1, Ordering::SeqCst);

    let failed = worker
        .spawn(async move |cx| cx.io().context::<TestContext<GetFailure>>(move || Ok(scenario)).is_err())
        .join()
        .unwrap();
    assert!(failed);
    assert_eq!(runtime.stop().unwrap_err().to_string(), "driver construction failed");
}

#[test]
fn worker_driver_construction_failure_stops_an_already_registered_context() {
    let runtime = runtime(WORKERS);
    let workers = worker_schedulers(&runtime, WORKERS);
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    scenario.fail_driver_at.store(2, Ordering::SeqCst);

    workers[0]
        .spawn({
            let scenario = scenario.clone();
            async move |cx| {
                cx.io()
                    .context::<TestContext<LateConstructionFailure>>(move || Ok(scenario))
                    .unwrap();
            }
        })
        .join()
        .unwrap();
    let error = workers[1]
        .spawn({
            let scenario = scenario.clone();
            async move |cx| {
                cx.io()
                    .context::<TestContext<LateConstructionFailure>>(move || Ok(scenario))
                    .unwrap_err()
                    .to_string()
            }
        })
        .join()
        .unwrap();

    assert_eq!(error, "driver construction failed");
    assert_eq!(runtime.stop().unwrap_err().to_string(), "driver construction failed");
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 1);
}

#[test]
fn shutdown_during_first_registration_is_not_reported_as_driver_failure() {
    let runtime = runtime(1);
    let control = support::runtime_control(&runtime);
    let worker = worker_schedulers(&runtime, 1).pop().unwrap();
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    scenario.block_driver_at.store(1, Ordering::SeqCst);
    let (outcome_tx, outcome_rx) = mpsc::channel();

    let initialization = worker.spawn({
        let scenario = scenario.clone();
        async move |cx| {
            let outcome = cx
                .io()
                .context::<TestContext<ShutdownDuringFirstRegistration>>(move || Ok(scenario))
                .map_or_else(|error| error.to_string(), |_| "ok".to_owned());
            outcome_tx.send(outcome).unwrap();
        }
    });
    scenario.wait_until_driver_blocked();
    control.shutdown();
    scenario.release_driver();

    assert_eq!(
        outcome_rx.recv_timeout(testing_aids::TEST_TIMEOUT).unwrap(),
        "the runtime is shutting down"
    );
    let _ = initialization.join();
    runtime.stop().unwrap();
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 1);
}

#[test]
fn shutdown_during_late_initialization_is_observed_by_the_request() {
    let runtime = runtime(WORKERS);
    let control = support::runtime_control(&runtime);
    let workers = worker_schedulers(&runtime, WORKERS);
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    scenario.block_driver_at.store(2, Ordering::SeqCst);

    workers[0]
        .spawn({
            let scenario = scenario.clone();
            async move |cx| {
                cx.io()
                    .context::<TestContext<ShutdownDuringLateInitialization>>(move || Ok(scenario))
                    .unwrap();
            }
        })
        .join()
        .unwrap();

    let (outcome_tx, outcome_rx) = mpsc::channel();
    let initialization = workers[1].spawn({
        let scenario = scenario.clone();
        async move |cx| {
            let outcome = cx
                .io()
                .context::<TestContext<ShutdownDuringLateInitialization>>(move || Ok(scenario))
                .map_or_else(|error| error.to_string(), |_| "ok".to_owned());
            outcome_tx.send(outcome).unwrap();
        }
    });
    scenario.wait_until_driver_blocked();
    control.shutdown();
    scenario.release_driver();

    assert_eq!(
        outcome_rx.recv_timeout(testing_aids::TEST_TIMEOUT).unwrap(),
        "the runtime is shutting down"
    );
    let _ = initialization.join();
    runtime.stop().unwrap();
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), WORKERS);
}

#[test]
fn concurrent_worker_initialization_failure_is_reported_consistently() {
    const CONCURRENT_WORKERS: usize = 3;

    // One worker owns the context while two others initialize it concurrently.
    if many_cpus::SystemHardware::current().processors().len() < CONCURRENT_WORKERS {
        return;
    }
    let runtime = runtime(CONCURRENT_WORKERS);
    let workers = worker_schedulers(&runtime, CONCURRENT_WORKERS);
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    scenario.block_driver_at.store(2, Ordering::SeqCst);
    scenario.fail_driver_at.store(3, Ordering::SeqCst);

    workers[0]
        .spawn({
            let scenario = scenario.clone();
            async move |cx| {
                cx.io().context::<TestContext<ConcurrentLateFailure>>(move || Ok(scenario)).unwrap();
            }
        })
        .join()
        .unwrap();

    let (outcome_tx, outcome_rx) = mpsc::channel();
    let blocked_initialization = workers[1].spawn({
        let scenario = scenario.clone();
        async move |cx| {
            cx.io()
                .context::<TestContext<ConcurrentLateFailure>>(move || Ok(scenario))
                .map_or_else(|error| error.to_string(), |_| "ok".to_owned())
        }
    });
    scenario.wait_until_driver_blocked();

    let failed_initialization = workers[2].spawn({
        let scenario = scenario.clone();
        async move |cx| {
            let outcome = cx
                .io()
                .context::<TestContext<ConcurrentLateFailure>>(move || Ok(scenario))
                .map_or_else(|error| error.to_string(), |_| "ok".to_owned());
            outcome_tx.send(outcome).unwrap();
        }
    });

    assert_eq!(
        outcome_rx.recv_timeout(testing_aids::TEST_TIMEOUT).unwrap(),
        "driver construction failed"
    );
    let _ = failed_initialization.join();
    scenario.release_driver();
    assert_eq!(blocked_initialization.join().unwrap(), "driver construction failed");
    assert_eq!(runtime.stop().unwrap_err().to_string(), "driver construction failed");
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 2);
}

#[test]
fn concurrent_failures_preserve_the_first_shutdown_cause() {
    let runtime = runtime(WORKERS);
    let workers = worker_schedulers(&runtime, WORKERS);
    let first = Scenario::options(RolePlan::PreferPrimary);
    let second = Scenario::options(RolePlan::Secondary);
    first.fail_driver_at.store(1, Ordering::SeqCst);
    second.fail_driver_at.store(1, Ordering::SeqCst);
    first.block_driver_at.store(1, Ordering::SeqCst);
    second.block_driver_at.store(1, Ordering::SeqCst);
    first.set_driver_failure_message("first environmental failure");
    second.set_driver_failure_message("second environmental failure");

    let first_failure = workers[0].spawn({
        let first = first.clone();
        async move |cx| {
            cx.io()
                .context::<TestContext<ConcurrentFailureA>>(move || Ok(first))
                .unwrap_err()
                .to_string()
        }
    });
    first.wait_until_driver_blocked();
    let second_failure = workers[1].spawn({
        let second = second.clone();
        async move |cx| {
            cx.io()
                .context::<TestContext<ConcurrentFailureB>>(move || Ok(second))
                .unwrap_err()
                .to_string()
        }
    });
    second.wait_until_driver_blocked();

    first.release_driver();
    assert_eq!(first_failure.join().unwrap(), "first environmental failure");
    second.release_driver();
    assert_eq!(second_failure.join().unwrap(), "second environmental failure");
    assert_eq!(runtime.stop().unwrap_err().to_string(), "first environmental failure");
    assert_eq!(first.driver_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(second.driver_attempts.load(Ordering::SeqCst), 1);
}

#[test]
fn shutdown_does_not_couple_independent_worker_initialization() {
    let runtime = runtime(WORKERS);
    let control = support::runtime_control(&runtime);
    let workers = worker_schedulers(&runtime, WORKERS);
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    scenario.block_driver_at.store(1, Ordering::SeqCst);
    let (first_outcome_tx, first_outcome_rx) = mpsc::channel();
    let (second_outcome_tx, second_outcome_rx) = mpsc::channel();

    let first = workers[0].spawn({
        let scenario = scenario.clone();
        async move |cx| {
            let outcome = cx
                .io()
                .context::<TestContext<ShutdownWhileWaiting>>(move || Ok(scenario))
                .map_or_else(|error| error.to_string(), |_| "ok".to_owned());
            first_outcome_tx.send(outcome).unwrap();
        }
    });
    scenario.wait_until_driver_blocked();

    let second = workers[1].spawn({
        let scenario = scenario.clone();
        async move |cx| {
            let outcome = cx
                .io()
                .context::<TestContext<ShutdownWhileWaiting>>(move || Ok(scenario))
                .map_or_else(|error| error.to_string(), |_| "ok".to_owned());
            second_outcome_tx.send(outcome).unwrap();
        }
    });
    let second_outcome = second_outcome_rx.recv_timeout(testing_aids::TEST_TIMEOUT);
    control.shutdown();
    scenario.release_driver();

    assert_eq!(
        first_outcome_rx.recv_timeout(testing_aids::TEST_TIMEOUT).unwrap(),
        "the runtime is shutting down"
    );
    assert_eq!(second_outcome.unwrap(), "ok");
    let _ = first.join();
    let _ = second.join();
    runtime.stop().unwrap();
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), WORKERS);
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), WORKERS);
}
