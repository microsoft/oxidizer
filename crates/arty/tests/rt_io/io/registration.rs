// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Registration serialization, role consistency, and nested registration.

use crate::io::*;

fn assert_io_source(error: &(dyn StdError + 'static), message: &str) {
    // Intentional implementation-detail check: verify registration failures retain the provider I/O cause.
    assert!(std::iter::successors(Some(error), |error| (*error).source()).any(|source| {
        source
            .downcast_ref::<StdIoError>()
            .is_some_and(|source| source.kind() == std::io::ErrorKind::Other && source.to_string() == message)
    }));
}

#[test]
fn options_failure_marks_context_unavailable_without_claiming_primary() {
    let runtime = runtime(1);
    let worker = worker_schedulers(&runtime, 1).pop().unwrap();
    let failed = Scenario::options(RolePlan::PreferPrimary);
    let next = Scenario::options(RolePlan::PreferPrimary);
    // Task joins order the observation; it requires atomic access but does not synchronize other state.
    let provider_calls = Arc::new(AtomicUsize::new(0));

    let error = worker
        .spawn(async |cx| {
            cx.io()
                .context::<TestContext<OptionsFailure>>(|| {
                    Err(Box::new(StdIoError::other("options failed")) as Box<dyn StdError + Send + Sync>)
                })
                .unwrap_err()
        })
        .join()
        .unwrap();
    assert_io_source(&error, "options failed");

    worker
        .spawn({
            let next = next.clone();
            async move |cx| {
                cx.io().context::<TestContext<CacheContext>>(move || Ok(next)).unwrap();
            }
        })
        .join()
        .unwrap();
    worker
        .spawn({
            let provider_calls = Arc::clone(&provider_calls);
            async move |cx| {
                let error = cx
                    .io()
                    .context::<TestContext<OptionsFailure>>(move || {
                        provider_calls.fetch_add(1, Ordering::SeqCst);
                        Ok(failed)
                    })
                    .unwrap_err();
                assert_eq!(error.to_string(), "I/O context is unavailable because initialization failed");
            }
        })
        .join()
        .unwrap();

    assert_eq!(next.roles(), vec![DriverRole::Primary]);
    assert_eq!(provider_calls.load(Ordering::SeqCst), 0);
    runtime.stop().unwrap();
}

#[test]
fn nested_lookup_handles_unavailable_context_and_claims_primary_for_next_type() {
    let runtime = runtime(1);
    let next = Scenario::options(RolePlan::PreferPrimary);

    runtime
        .scheduler()
        .block_on({
            let next = next.clone();
            async move |cx| {
                let error = cx
                    .io()
                    .context::<TestContext<OptionsFailure>>(|| {
                        Err(Box::new(StdIoError::other("options failed")) as Box<dyn StdError + Send + Sync>)
                    })
                    .unwrap_err();
                assert_eq!(error.to_string(), "options failed");

                let io = cx.io().clone();
                cx.io()
                    .context::<TestContext<NestedOptionsFailureRecovery>>(move || {
                        let error = io
                            .context::<TestContext<OptionsFailure>>(|| Ok(Scenario::options(RolePlan::PreferPrimary)))
                            .unwrap_err();
                        assert_eq!(error.to_string(), "I/O context is unavailable because initialization failed");
                        Ok(next)
                    })
                    .unwrap();
            }
        })
        .unwrap();

    assert_eq!(next.roles(), vec![DriverRole::Primary]);
    runtime.stop().unwrap();
}

#[test]
fn other_worker_observes_unavailable_after_options_failure() {
    let runtime = runtime(WORKERS);
    let workers = worker_schedulers(&runtime, WORKERS);
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    let next = Scenario::options(RolePlan::PreferPrimary);
    // Both task joins order the observation; it requires atomic access but does not synchronize other state.
    let provider_calls = Arc::new(AtomicUsize::new(0));

    let first = workers[0]
        .spawn(async move |cx| {
            cx.io()
                .context::<TestContext<OptionsFailure>>(move || {
                    Err(Box::new(StdIoError::other("options failed")) as Box<dyn StdError + Send + Sync>)
                })
                .unwrap_err()
        })
        .join()
        .unwrap();

    let second = workers[1]
        .spawn({
            let provider_calls = Arc::clone(&provider_calls);
            async move |cx| {
                cx.io()
                    .context::<TestContext<OptionsFailure>>(move || {
                        provider_calls.fetch_add(1, Ordering::SeqCst);
                        Ok(scenario)
                    })
                    .unwrap_err()
            }
        })
        .join()
        .unwrap();

    assert_eq!(first.to_string(), "options failed");
    assert_eq!(second.to_string(), "I/O context is unavailable because initialization failed");
    assert_eq!(provider_calls.load(Ordering::SeqCst), 0);

    workers[0]
        .spawn({
            let next = next.clone();
            async move |cx| cx.io().context::<TestContext<CacheContext>>(move || Ok(next)).unwrap()
        })
        .join()
        .unwrap();
    assert_eq!(next.roles(), vec![DriverRole::Primary]);
    runtime.stop().unwrap();
}

/// Options type that proves a provider can consume a move-only result.
struct MoveOnlyOptions;

/// Minimal context that accepts move-only options.
#[derive(Clone)]
struct MoveOnlyContext;

impl ThreadAware for MoveOnlyContext {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

impl IoContext for MoveOnlyContext {
    type ContextOptions = MoveOnlyOptions;
    type Driver = MoveOnlyDriver;

    fn new(_options: Self::ContextOptions) -> Self {
        Self
    }

    fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
        Ok(MoveOnlyDriver)
    }
}

/// Minimal driver that keeps the move-only provider test focused on options.
struct MoveOnlyDriver;

impl Driver for MoveOnlyDriver {
    fn waker(&self) -> Waker {
        Waker::noop().clone()
    }

    fn execute_cycle(&mut self, _cycle: &mut Cycle) -> Result<(), DriverError> {
        Ok(())
    }

    fn shutdown(self) -> Result<(), DriverError> {
        Ok(())
    }
}

#[test]
fn context_accepts_move_only_options_provider() {
    let runtime = runtime(1);
    let provider_calls = Arc::new(AtomicUsize::new(0));
    let options = MoveOnlyOptions;

    runtime
        .scheduler()
        .block_on({
            let provider_calls = Arc::clone(&provider_calls);
            async move |cx| {
                cx.io()
                    .context::<MoveOnlyContext>(move || {
                        // Task completion orders this observation; the counter publishes no other state.
                        provider_calls.fetch_add(1, Ordering::Relaxed);
                        Ok(options)
                    })
                    .unwrap();
            }
        })
        .unwrap();

    assert_eq!(provider_calls.load(Ordering::Relaxed), 1);
    runtime.stop().unwrap();
}

#[test]
fn each_worker_initializes_its_driver_on_first_retrieval() {
    let runtime = runtime(WORKERS);
    let workers = worker_schedulers(&runtime, WORKERS);
    let scenario = Scenario::options(RolePlan::PreferPrimary);

    let first = workers[0]
        .spawn({
            let scenario = scenario.clone();
            async move |cx| cx.io().context::<TestContext<CacheContext>>(move || Ok(scenario))
        })
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(
        first.thread.as_ref().unwrap().id(),
        workers[0].spawn(async |cx| cx.thread().id()).join().unwrap()
    );
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(scenario.option_relocations.load(Ordering::SeqCst), 0);

    assert_eq!(scenario.context_constructions.load(Ordering::SeqCst), 1);

    workers[0]
        .spawn(async |cx| {
            cx.io()
                .context::<TestContext<CacheContext>>(|| Ok(Scenario::options(RolePlan::PreferPrimary)))
                .unwrap();
        })
        .join()
        .unwrap();
    workers[1]
        .spawn({
            let scenario = scenario.clone();
            async move |cx| {
                assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), 1);
                cx.io()
                    .context::<TestContext<CacheContext>>(|| Ok(Scenario::options(RolePlan::PreferPrimary)))
                    .unwrap();
            }
        })
        .join()
        .unwrap();

    assert_eq!(scenario.context_constructions.load(Ordering::SeqCst), 1);
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), WORKERS);
    assert_eq!(scenario.driver_workers().len(), WORKERS);
    assert!(scenario.roles().iter().all(|role| *role == DriverRole::Primary));
    runtime.stop().unwrap();
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), WORKERS);
}

#[test]
fn runtime_registries_are_isolated() {
    let first_runtime = runtime(1);
    let second_runtime = runtime(1);
    let first = Scenario::options(RolePlan::PreferPrimary);
    let second = Scenario::options(RolePlan::PreferPrimary);

    first_runtime
        .scheduler()
        .block_on({
            let first = first.clone();
            async move |cx| {
                cx.io().context::<TestContext<IsolatedContext>>(move || Ok(first)).unwrap();
            }
        })
        .unwrap();
    second_runtime
        .scheduler()
        .block_on({
            let second = second.clone();
            async move |cx| {
                cx.io().context::<TestContext<IsolatedContext>>(move || Ok(second)).unwrap();
            }
        })
        .unwrap();

    assert_eq!(first.context_constructions.load(Ordering::SeqCst), 1);
    assert_eq!(second.context_constructions.load(Ordering::SeqCst), 1);
    assert_eq!(first.roles(), vec![DriverRole::Primary]);
    assert_eq!(second.roles(), vec![DriverRole::Primary]);
    first_runtime.stop().unwrap();
    second_runtime.stop().unwrap();
}

#[test]
fn waiting_registration_observes_another_workers_failure() {
    let runtime = runtime(WORKERS);
    let workers = worker_schedulers(&runtime, WORKERS);
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    scenario.block_driver_at.store(1, Ordering::SeqCst);
    scenario.fail_driver_at.store(1, Ordering::SeqCst);
    let (first_outcome_tx, first_outcome_rx) = mpsc::channel();
    let (second_outcome_tx, second_outcome_rx) = mpsc::channel();

    let first = workers[0].spawn({
        let scenario = scenario.clone();
        let registration_exit = scenario.observe_registration_exit();
        async move |cx| {
            let _registration_exit = registration_exit;
            let outcome = cx
                .io()
                .context::<TestContext<ConcurrentFirstFailure>>(move || Ok(scenario))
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
                .context::<TestContext<ConcurrentFirstFailure>>(move || Ok(scenario))
                .map_or_else(|error| error.to_string(), |_| "ok".to_owned());
            second_outcome_tx.send(outcome).unwrap();
        }
    });
    let second_outcome = second_outcome_rx.recv_timeout(TEST_TIMEOUT);
    scenario.release_driver();

    assert_eq!(first_outcome_rx.recv_timeout(TEST_TIMEOUT).unwrap(), "driver construction failed");
    assert_eq!(second_outcome.unwrap(), "ok");
    let _ = first.join();
    let _ = second.join();
    assert_eq!(runtime.stop().unwrap_err().to_string(), "driver construction failed");
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), WORKERS);
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 1);
}

#[test]
fn cached_context_skips_provider_during_other_worker_driver_setup() {
    let runtime = runtime(WORKERS);
    let workers = worker_schedulers(&runtime, WORKERS);
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    // Both task joins order the observation; it requires atomic access but does not synchronize other state.
    let provider_calls = Arc::new(AtomicUsize::new(0));
    scenario.block_driver_at.store(1, Ordering::SeqCst);
    let (second_done_tx, second_done_rx) = mpsc::channel();

    let first = workers[0].spawn({
        let scenario = scenario.clone();
        let provider_calls = Arc::clone(&provider_calls);
        let registration_exit = scenario.observe_registration_exit();
        async move |cx| {
            let _registration_exit = registration_exit;
            cx.io()
                .context::<TestContext<ConcurrentSameContext>>(move || {
                    provider_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(scenario)
                })
                .unwrap();
        }
    });
    // The shared context exists before the second request, but this worker
    // still has not finished creating its local driver.
    scenario.wait_until_driver_blocked();

    let second = workers[1].spawn({
        let scenario = scenario.clone();
        let provider_calls = Arc::clone(&provider_calls);
        async move |cx| {
            cx.io()
                .context::<TestContext<ConcurrentSameContext>>(move || {
                    provider_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(scenario)
                })
                .unwrap();
            second_done_tx.send(()).unwrap();
        }
    });
    let second_done = second_done_rx.recv_timeout(TEST_TIMEOUT);
    scenario.release_driver();
    second_done.unwrap();

    first.join().unwrap();
    second.join().unwrap();
    // Both task joins establish that no provider invocation can still occur.
    assert_eq!(provider_calls.load(Ordering::SeqCst), 1);
    assert_eq!(scenario.context_constructions.load(Ordering::SeqCst), 1);
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), WORKERS);
    assert_eq!(scenario.driver_workers().len(), WORKERS);
    assert!(scenario.roles().iter().all(|role| *role == DriverRole::Primary));
    runtime.stop().unwrap();
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), WORKERS);
}

#[test]
fn nested_context_retrieval_returns_error_and_stops_the_runtime() {
    let runtime = runtime(1);
    let scenario = Scenario::options(RolePlan::PreferPrimary);

    let error = runtime
        .scheduler()
        .block_on({
            let scenario = scenario.clone();
            async move |cx| {
                scenario.register_self_from_context(cx.io().clone());
                cx.io().context::<TestContext<RecursiveContext>>(move || Ok(scenario))
            }
        })
        .unwrap()
        .unwrap_err();

    // Intentional implementation-detail check: verify the nested initialization failure reaches the caller.
    assert!(
        std::iter::successors(Some(&error as &(dyn StdError + 'static)), |error| (*error).source())
            .any(<dyn StdError + 'static>::is::<DriverError>)
    );
    assert_eq!(scenario.context_constructions.load(Ordering::SeqCst), 1);
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(
        runtime.stop().unwrap_err().to_string(),
        "I/O context retrieval cannot be nested during initialization"
    );
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 1);
}

#[test]
fn inconsistent_primary_role_on_another_worker_is_rejected() {
    let runtime = runtime(WORKERS);
    let workers = worker_schedulers(&runtime, WORKERS);
    let scenario = Scenario::options(RolePlan::Inconsistent);
    scenario.fail_shutdown.store(true, Ordering::SeqCst);

    workers[0]
        .spawn({
            let scenario = scenario.clone();
            async move |cx| {
                cx.io().context::<TestContext<InconsistentPrimary>>(move || Ok(scenario)).unwrap();
            }
        })
        .join()
        .unwrap();
    let error = workers[1]
        .spawn({
            let scenario = scenario.clone();
            async move |cx| {
                cx.io()
                    .context::<TestContext<InconsistentPrimary>>(move || Ok(scenario))
                    .unwrap_err()
                    .to_string()
            }
        })
        .join()
        .unwrap();

    assert!(error.contains("driver does not support assigned role Primary"));
    assert!(
        runtime
            .stop()
            .unwrap_err()
            .to_string()
            .contains("driver does not support assigned role Primary")
    );
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 1);
}

#[test]
fn racing_registrations_select_one_consistent_primary() {
    // Repeated iterations sample both competing registration orders without
    // turning this integration test into an open-ended stress workload.
    for _ in 0..16 {
        race_primary_registration_once();
    }
}

#[test]
fn additional_drivers_are_secondary_on_every_worker() {
    let runtime = runtime(WORKERS);
    let workers = worker_schedulers(&runtime, WORKERS);
    let primary = Scenario::options(RolePlan::PreferPrimary);
    let first_additional = Scenario::options(RolePlan::PreferPrimary);
    let second_additional = Scenario::options(RolePlan::PreferPrimary);

    workers[0]
        .spawn({
            let primary = primary.clone();
            let first_additional = first_additional.clone();
            let second_additional = second_additional.clone();
            async move |cx| {
                cx.io().context::<TestContext<CacheContext>>(move || Ok(primary)).unwrap();
                cx.io()
                    .context::<TestContext<AdditionalSecondaryA>>(move || Ok(first_additional))
                    .unwrap();
                cx.io()
                    .context::<TestContext<AdditionalSecondaryB>>(move || Ok(second_additional))
                    .unwrap();
            }
        })
        .join()
        .unwrap();
    for worker in &workers {
        worker
            .spawn(async |cx| {
                cx.io()
                    .context::<TestContext<CacheContext>>(|| Ok(Scenario::options(RolePlan::PreferPrimary)))
                    .unwrap();
                cx.io()
                    .context::<TestContext<AdditionalSecondaryA>>(|| Ok(Scenario::options(RolePlan::PreferPrimary)))
                    .unwrap();
                cx.io()
                    .context::<TestContext<AdditionalSecondaryB>>(|| Ok(Scenario::options(RolePlan::PreferPrimary)))
                    .unwrap();
            })
            .join()
            .unwrap();
    }

    assert!(primary.roles().iter().all(|role| *role == DriverRole::Primary));
    for additional in [&first_additional, &second_additional] {
        assert_eq!(additional.driver_workers().len(), WORKERS);
        assert_eq!(additional.driver_attempts.load(Ordering::SeqCst), WORKERS);
        assert!(additional.roles().iter().all(|role| *role == DriverRole::Secondary));
    }
    runtime.stop().unwrap();
}

#[test]
fn driver_can_reject_the_assigned_primary_role() {
    let runtime = runtime(1);
    let scenario = Scenario::options(RolePlan::Secondary);

    let error = runtime
        .scheduler()
        .block_on({
            let scenario = scenario.clone();
            async move |cx| {
                cx.io()
                    .context::<TestContext<ReservedSecondary>>(move || Ok(scenario))
                    .unwrap_err()
                    .to_string()
            }
        })
        .unwrap();

    assert!(error.contains("driver does not support assigned role Primary"));
    assert!(
        runtime
            .stop()
            .unwrap_err()
            .to_string()
            .contains("driver does not support assigned role Primary")
    );
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 0);
}

fn race_primary_registration_once() {
    let runtime = runtime(WORKERS);
    let workers = worker_schedulers(&runtime, WORKERS);
    let first = Scenario::options(RolePlan::PreferPrimary);
    let second = Scenario::options(RolePlan::PreferPrimary);
    let barrier = Arc::new(Barrier::new(WORKERS));

    let first_registration = workers[0].spawn({
        let first = first.clone();
        let barrier = Arc::clone(&barrier);
        async move |cx| {
            barrier.wait();
            cx.io().context::<TestContext<RacePrimaryA>>(move || Ok(first)).unwrap();
        }
    });
    let second_registration = workers[1].spawn({
        let second = second.clone();
        let barrier = Arc::clone(&barrier);
        async move |cx| {
            barrier.wait();
            cx.io().context::<TestContext<RacePrimaryB>>(move || Ok(second)).unwrap();
        }
    });
    first_registration.join().unwrap();
    second_registration.join().unwrap();
    for worker in &workers {
        worker
            .spawn(async |cx| {
                cx.io()
                    .context::<TestContext<RacePrimaryA>>(|| Ok(Scenario::options(RolePlan::PreferPrimary)))
                    .unwrap();
                cx.io()
                    .context::<TestContext<RacePrimaryB>>(|| Ok(Scenario::options(RolePlan::PreferPrimary)))
                    .unwrap();
            })
            .join()
            .unwrap();
    }

    let first_roles = first.roles();
    let second_roles = second.roles();
    assert_eq!(first_roles.len(), WORKERS);
    assert_eq!(second_roles.len(), WORKERS);
    assert_eq!(first.driver_workers().len(), WORKERS);
    assert_eq!(second.driver_workers().len(), WORKERS);
    assert!(first_roles.iter().all(|role| *role == first_roles[0]));
    assert!(second_roles.iter().all(|role| *role == second_roles[0]));
    assert_ne!(first_roles[0], second_roles[0]);
    assert_eq!(
        [first_roles[0], second_roles[0]]
            .into_iter()
            .filter(|role| *role == DriverRole::Primary)
            .count(),
        1
    );
    runtime.stop().unwrap();
}
