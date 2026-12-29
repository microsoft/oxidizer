// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Driver cycles, ordering, wake-up, and shutdown behavior.

use std::cell::Cell;
use std::future::Future as _;
use std::task::Poll;

use arty::runtime::hook::{HookFn, WorkerRun};

use crate::io::*;

fn assert_cycle_failure(error: &JoinError) {
    // Intentional implementation-detail check: verify cancellation retains the original driver cycle failure.
    assert!(
        std::iter::successors(Some(error as &(dyn StdError + 'static)), |error| (*error).source()).any(|source| {
            source
                .downcast_ref::<DriverError>()
                .is_some_and(|driver| driver.to_string() == "normal driver cycle failed")
        })
    );
}

fn cycle_failure<M: Marker>(role_plan: RolePlan)
where
    TestContext<M>: IoContext<ContextOptions = ScenarioOptions>,
{
    let _serial = serialize_invariant_test();
    let runtime = runtime(1);
    let worker = worker_schedulers(&runtime, 1).pop().unwrap();
    let scenario = Scenario::options(role_plan);
    let primary = Scenario::options(RolePlan::PreferPrimary);

    worker
        .spawn({
            let scenario = scenario.clone();
            async move |cx| {
                if matches!(role_plan, RolePlan::Secondary) {
                    cx.io().context::<TestContext<OrderedPrimary>>(move || Ok(primary)).unwrap();
                }
                cx.io().context::<TestContext<M>>(move || Ok(scenario)).unwrap();
            }
        })
        .join()
        .unwrap();
    let cancelled = worker.spawn(async |_| std::future::pending::<()>().await);
    scenario.fail_normal_cycle.store(true, Ordering::SeqCst);
    scenario.wake_owners();
    let cancellation = cancelled.join().unwrap_err();

    assert!(cancellation.is_shutdown());
    assert_cycle_failure(&cancellation);
    assert_eq!(runtime.stop().unwrap_err().to_string(), "normal driver cycle failed");
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 1);
}

#[test]
fn primary_cycle_failure_stops_runtime() {
    cycle_failure::<PrimaryCycleFailure>(RolePlan::PreferPrimary);
}

#[test]
fn a_cycle_failure_on_an_attached_thread_finishes_its_tasks_before_run_returns() {
    let _serial = serialize_invariant_test();
    let (runtime, registry) = crate::support::build_attachable(Runtime::builder(), ThreadPool::new().async_workers(1));
    let worker = registry.attach_worker().unwrap();
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    let install = worker.context().scheduler().spawn(async move |cx| {
        cx.io()
            .context::<TestContext<PrimaryCycleFailure>>({
                let scenario = scenario.clone();
                move || Ok(scenario)
            })
            .unwrap();
        // The next normal cycle of the driver that this task installed fails.
        scenario.fail_normal_cycle.store(true, Ordering::SeqCst);
    });
    let cancelled = worker.context().scheduler().spawn(async |_| std::future::pending::<()>().await);

    worker.run();

    futures::FutureExt::now_or_never(install).unwrap().unwrap();
    // The worker finished its task before `run` returned.
    let cancellation = futures::FutureExt::now_or_never(cancelled).unwrap().unwrap_err();
    assert!(cancellation.is_shutdown());
    assert_cycle_failure(&cancellation);
    assert_eq!(runtime.stop().unwrap_err().to_string(), "normal driver cycle failed");
}

thread_local! {
    /// Whether the `WorkerRun` callback of a test hook runs on this thread.
    static IN_WORKER_RUN: Cell<bool> = const { Cell::new(false) };
}

/// Sends whether it drops inside the `WorkerRun` callback of the test hook.
struct SendsHookStateOnDrop(mpsc::Sender<bool>);

impl Drop for SendsHookStateOnDrop {
    fn drop(&mut self) {
        _ = self.0.send(IN_WORKER_RUN.get());
    }
}

#[test]
fn a_cycle_failure_drops_the_tasks_of_its_worker_inside_the_worker_run_hooks() {
    let _serial = serialize_invariant_test();
    let hook = HookFn::<WorkerRun, _>::new((), |event, ()| {
        IN_WORKER_RUN.set(true);
        event.run();
        IN_WORKER_RUN.set(false);
        Ok(())
    });
    let (runtime, registry) = crate::support::build_attachable(Runtime::builder().on(hook), ThreadPool::new().async_workers(1));
    let worker = registry.attach_worker().unwrap();
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    let (dropped, dropped_inside_hook) = mpsc::channel();
    let probe = SendsHookStateOnDrop(dropped);
    let _install = worker.context().scheduler().spawn(async move |cx| {
        cx.io()
            .context::<TestContext<PrimaryCycleFailure>>({
                let scenario = scenario.clone();
                move || Ok(scenario)
            })
            .unwrap();
        scenario.fail_normal_cycle.store(true, Ordering::SeqCst);
    });
    let _pending = worker.context().scheduler().spawn(async move |_| {
        let _probe = probe;
        std::future::pending::<()>().await;
    });

    worker.run();

    assert!(dropped_inside_hook.try_recv().unwrap());
    assert_eq!(runtime.stop().unwrap_err().to_string(), "normal driver cycle failed");
}

#[test]
fn secondary_cycle_failure_stops_runtime() {
    cycle_failure::<SecondaryCycleFailure>(RolePlan::Secondary);
}

#[test]
fn secondary_only_worker_is_woken_for_another_cycle() {
    let _serial = serialize_invariant_test();
    let runtime = runtime(2);
    let workers = worker_schedulers(&runtime, 2);
    let primary = Scenario::options(RolePlan::PreferPrimary);
    let secondary = Scenario::options(RolePlan::Secondary);

    workers[0]
        .spawn(async move |cx| {
            cx.io().context::<TestContext<OrderedPrimary>>(move || Ok(primary)).unwrap();
        })
        .join()
        .unwrap();
    workers[1]
        .spawn({
            let secondary = secondary.clone();
            async move |cx| {
                cx.io()
                    .context::<TestContext<SecondaryCycleFailure>>(move || Ok(secondary))
                    .unwrap();
            }
        })
        .join()
        .unwrap();

    // Use the primary worker so task admission does not wake the secondary worker under test.
    let cancelled = workers[0].spawn(async |_| std::future::pending::<()>().await);
    secondary.fail_normal_cycle.store(true, Ordering::SeqCst);
    secondary.wake_owners();
    let cancellation = cancelled.join().unwrap_err();
    assert!(cancellation.is_shutdown());
    assert_cycle_failure(&cancellation);
    assert_eq!(runtime.stop().unwrap_err().to_string(), "normal driver cycle failed");
    assert_eq!(secondary.shutdowns.load(Ordering::SeqCst), 1);
}

#[test]
fn cycle_failure_remains_primary_when_driver_shutdown_also_fails() {
    let _serial = serialize_invariant_test();
    let runtime = runtime(1);
    let worker = worker_schedulers(&runtime, 1).pop().unwrap();
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    scenario.fail_shutdown.store(true, Ordering::SeqCst);

    worker
        .spawn({
            let scenario = scenario.clone();
            async move |cx| {
                cx.io()
                    .context::<TestContext<CycleAndShutdownFailure>>(move || Ok(scenario))
                    .unwrap();
            }
        })
        .join()
        .unwrap();
    let cancelled = worker.spawn(async |_| std::future::pending::<()>().await);
    scenario.fail_normal_cycle.store(true, Ordering::SeqCst);
    scenario.wake_owners();
    let cancellation = cancelled.join().unwrap_err();

    assert!(cancellation.is_shutdown());
    assert_cycle_failure(&cancellation);
    assert_eq!(runtime.stop().unwrap_err().to_string(), "normal driver cycle failed");
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 1);
}

#[test]
fn secondaries_execute_before_the_primary() {
    let runtime = runtime(1);
    let worker = worker_schedulers(&runtime, 1).pop().unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let recording = Arc::new(AtomicBool::new(false));
    let primary = Scenario::with_log_and_recording(RolePlan::PreferPrimary, Arc::clone(&log), Arc::clone(&recording));
    let secondary = Scenario::with_log_and_recording(RolePlan::Secondary, Arc::clone(&log), Arc::clone(&recording));

    worker
        .spawn({
            async move |cx| {
                cx.io().context::<TestContext<OrderedPrimary>>(move || Ok(primary)).unwrap();
                cx.io().context::<TestContext<OrderedSecondary>>(move || Ok(secondary)).unwrap();
            }
        })
        .join()
        .unwrap();

    log.lock().unwrap().clear();
    worker
        .spawn({
            let recording = Arc::clone(&recording);
            async move |_| recording.store(true, Ordering::SeqCst)
        })
        .join()
        .unwrap();
    wait_until(|| log.lock().unwrap().len() >= 2);
    assert_eq!(&log.lock().unwrap()[..2], &[OrderedSecondary::NAME, OrderedPrimary::NAME]);
    runtime.stop().unwrap();
}

#[test]
fn primary_wait_is_interrupted_by_new_runtime_work() {
    let runtime = runtime(1);
    let worker = worker_schedulers(&runtime, 1).pop().unwrap();
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    scenario.block_primary.store(true, Ordering::SeqCst);
    scenario.block_primary_until_woken.store(true, Ordering::SeqCst);
    let primary_wait = scenario.primary_wait_events();
    let interrupt = scenario.driver_interrupt_events();
    let control = worker
        .spawn({
            let scenario = scenario.clone();
            async move |cx| {
                cx.io().context::<TestContext<BlockingPrimary>>(move || Ok(scenario)).unwrap();
                cx.control().clone()
            }
        })
        .join()
        .unwrap();
    let release_waiter = scopeguard::guard((control, scenario.clone()), |(control, scenario)| {
        control.shutdown();
        scenario.release_driver_interrupts();
    });
    testing::recv_with_watchdog(&primary_wait).unwrap();
    // Setup can interrupt the driver; clear those events so a later observation belongs to the new submission.
    while interrupt.try_recv().is_ok() {}
    let wakes_before_submission = scenario.driver_wakes.load(Ordering::SeqCst);

    let (completed, completion) = mpsc::channel();
    worker.spawn(async move |_| completed.send(()).unwrap());
    assert_eq!(
        interrupt.try_recv(),
        Ok(()),
        "submitting work must synchronously interrupt the driver"
    );
    testing::recv_with_watchdog(&completion).unwrap();
    assert!(scenario.driver_wakes.load(Ordering::SeqCst) > wakes_before_submission);
    assert_eq!(scenario.primary_wait_timeouts.load(Ordering::SeqCst), 0);
    runtime.stop().unwrap();
    _ = scopeguard::ScopeGuard::into_inner(release_waiter);
}

#[test]
fn notification_during_first_driver_construction_prevents_primary_wait() {
    let runtime = runtime(1);
    let worker = worker_schedulers(&runtime, 1).pop().unwrap();
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    scenario.block_driver_at.store(1, Ordering::SeqCst);
    scenario.block_primary.store(true, Ordering::SeqCst);
    scenario.block_primary_until_woken.store(true, Ordering::SeqCst);
    let forbidden_wait = scenario.forbid_primary_wait();
    let registration_exit = scenario.observe_registration_exit();
    let initialization = worker.spawn({
        let scenario = scenario.clone();
        async move |cx| {
            let _registration_exit = registration_exit;
            cx.io().context::<TestContext<BlockingPrimary>>(move || Ok(scenario)).unwrap();
            std::future::pending::<()>().await;
        }
    });
    scenario.wait_until_driver_blocked();
    let (completed, completion) = mpsc::channel();
    let queued = worker.spawn({
        let scenario = scenario.clone();
        async move |_| {
            // Disarm on the worker before signaling completion because the probe covers only
            // the period before queued work runs; later idle waits are outside this assertion.
            scenario.allow_primary_wait();
            completed.send(()).unwrap();
        }
    });

    scenario.release_driver();
    testing::recv_with_watchdog(&completion).unwrap();
    assert!(matches!(forbidden_wait.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
    queued.join().unwrap();
    runtime.stop().unwrap();
    assert!(initialization.join().unwrap_err().is_shutdown());
}

#[test]
fn controlled_timer_fires_while_a_primary_driver_is_initialized() {
    let control = tick::ClockControl::new();
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .clock(control.clone())
        .build()
        .unwrap();
    let worker = worker_schedulers(&runtime, 1).pop().unwrap();
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    scenario.block_primary.store(true, Ordering::SeqCst);
    let (registered, registration) = mpsc::channel();
    let (completed, completion) = mpsc::channel();
    let task = worker.spawn(async move |cx| {
        cx.io().context::<TestContext<BlockingPrimary>>(move || Ok(scenario)).unwrap();
        let mut delay = Box::pin(cx.clock().delay(Duration::from_secs(1)));
        let mut registered = Some(registered);
        std::future::poll_fn(move |cx| match delay.as_mut().poll(cx) {
            Poll::Pending => {
                if let Some(registered) = registered.take() {
                    registered.send(()).unwrap();
                }
                Poll::Pending
            }
            Poll::Ready(()) => Poll::Ready(()),
        })
        .await;
        completed.send(()).unwrap();
    });

    testing::recv_with_watchdog(&registration).unwrap();
    control.advance(Duration::from_secs(1));
    testing::recv_with_watchdog(&completion).unwrap();
    task.join().unwrap();
    runtime.stop().unwrap();
}

#[test]
fn shutdown_failures_do_not_skip_other_drivers() {
    let runtime = runtime(1);
    let worker = worker_schedulers(&runtime, 1).pop().unwrap();
    let primary = Scenario::options(RolePlan::PreferPrimary);
    let secondary = Scenario::options(RolePlan::Secondary);
    primary.fail_shutdown.store(true, Ordering::SeqCst);
    secondary.fail_shutdown.store(true, Ordering::SeqCst);

    worker
        .spawn({
            let primary = primary.clone();
            let secondary = secondary.clone();
            async move |cx| {
                cx.io().context::<TestContext<ShutdownPrimary>>(move || Ok(primary)).unwrap();
                cx.io().context::<TestContext<ShutdownSecondary>>(move || Ok(secondary)).unwrap();
            }
        })
        .join()
        .unwrap();

    runtime.stop().unwrap();
    assert_eq!(primary.shutdowns.load(Ordering::SeqCst), 1);
    assert_eq!(secondary.shutdowns.load(Ordering::SeqCst), 1);
    assert!(primary.driver_interrupts.lock().unwrap().is_empty());
    assert!(secondary.driver_interrupts.lock().unwrap().is_empty());
}

#[test]
fn task_cancellation_runs_before_driver_shutdown() {
    struct ObserveDriverOnDrop {
        scenario: ScenarioOptions,
        dropped_tx: mpsc::Sender<bool>,
    }

    impl Drop for ObserveDriverOnDrop {
        fn drop(&mut self) {
            self.dropped_tx.send(self.scenario.shutdowns.load(Ordering::SeqCst) == 0).unwrap();
        }
    }

    let _serial = serialize_invariant_test();
    let runtime = runtime(1);
    let worker = worker_schedulers(&runtime, 1).pop().unwrap();
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    let (started_tx, started_rx) = mpsc::channel();
    let (dropped_tx, dropped_rx) = mpsc::channel();
    let task = worker.spawn({
        let scenario = scenario.clone();
        async move |cx| {
            cx.io()
                .context::<TestContext<ShutdownTaskCleanup>>({
                    let scenario = scenario.clone();
                    move || Ok(scenario)
                })
                .unwrap();
            let _observe = ObserveDriverOnDrop { scenario, dropped_tx };
            started_tx.send(()).unwrap();
            std::future::pending::<()>().await;
        }
    });
    testing::recv_with_watchdog(&started_rx).unwrap();
    drop(task);

    runtime.stop().unwrap();
    assert!(testing::recv_with_watchdog(&dropped_rx).unwrap());
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 1);
}
