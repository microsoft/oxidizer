// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! I/O access from ordinary threads and non-Arty runtimes.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::io::*;

thread_local! {
    static IO_ON_DROP: RefCell<Option<IoOnDrop>> = const { RefCell::new(None) };
}

struct IoOnDrop {
    io: Io,
    options: ScenarioOptions,
    completed: mpsc::Sender<thread::ThreadId>,
}

impl Drop for IoOnDrop {
    fn drop(&mut self) {
        let context = self
            .io
            .context::<TestContext<CacheContext>>({
                let options = self.options.clone();
                move || Ok(options)
            })
            .unwrap();
        self.completed.send(context.thread.as_ref().unwrap().id()).unwrap();
    }
}

#[test]
fn context_clone_initializes_and_accesses_io_from_a_non_runtime_thread() {
    let runtime = runtime(1);
    let cx = runtime.scheduler().block_on(async |cx| cx).unwrap();
    let worker = cx.thread().id();
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    let cached_provider_called = Arc::new(AtomicBool::new(false));
    let (factory_thread_tx, factory_thread_rx) = mpsc::channel();
    let external = {
        let scenario = scenario.clone();
        let cached_provider_called = Arc::clone(&cached_provider_called);
        thread::spawn(move || {
            let external = thread::current().id();
            let first = cx.io().context::<TestContext<CacheContext>>(move || {
                factory_thread_tx.send(thread::current().id()).unwrap();
                Ok(scenario)
            });
            let second = cx
                .io()
                .context::<TestContext<CacheContext>>(move || {
                    cached_provider_called.store(true, Ordering::SeqCst);
                    Ok(Scenario::options(RolePlan::Secondary))
                })
                .unwrap();
            let first = first.unwrap();
            (external, first.thread.as_ref().unwrap().id(), second.thread.as_ref().unwrap().id())
        })
        .join()
        .unwrap()
    };

    assert_ne!(external.0, worker);
    assert_eq!(factory_thread_rx.recv_timeout(TEST_TIMEOUT).unwrap(), worker);
    assert_eq!(external.1, worker);
    assert_eq!(external.2, worker);
    assert_eq!(scenario.context_constructions.load(Ordering::SeqCst), 1);
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), 1);
    // The joined thread is not an Arty worker and cannot perform more work.
    assert!(!cached_provider_called.load(Ordering::SeqCst));
    assert!(scenario.option_workers().is_empty());
    runtime.stop().unwrap();
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 1);
}

/// Options that must stay on the worker where the provider creates them.
struct NonSendOptions {
    local: Rc<Cell<usize>>,
    provider_thread: thread::ThreadId,
}

static_assertions::assert_not_impl_any!(NonSendOptions: Send, Clone);

/// A sendable context that records where its non-send options were consumed.
#[derive(Clone)]
struct NonSendOptionsContext {
    consumed_value: usize,
    provider_thread: thread::ThreadId,
    constructor_thread: thread::ThreadId,
}

impl ThreadAware for NonSendOptionsContext {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

impl IoContext for NonSendOptionsContext {
    type ContextOptions = NonSendOptions;
    type Driver = NonSendOptionsDriver;

    fn new(options: Self::ContextOptions) -> Self {
        options.local.set(options.local.get() + 1);
        Self {
            consumed_value: options.local.get(),
            provider_thread: options.provider_thread,
            constructor_thread: thread::current().id(),
        }
    }

    fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
        Ok(NonSendOptionsDriver)
    }
}

/// A no-op driver for the non-send options dispatch test.
struct NonSendOptionsDriver;

impl Driver for NonSendOptionsDriver {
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
fn non_send_options_are_constructed_and_consumed_on_assigned_worker() {
    let runtime = runtime(1);
    let cx = runtime.scheduler().block_on(async |cx| cx).unwrap();
    let worker = cx.thread().id();

    let context = thread::spawn(move || {
        cx.io()
            .context::<NonSendOptionsContext>(|| {
                Ok(NonSendOptions {
                    local: Rc::new(Cell::new(0)),
                    provider_thread: thread::current().id(),
                })
            })
            .unwrap()
    })
    .join()
    .unwrap();

    assert_eq!(context.provider_thread, worker);
    assert_eq!(context.constructor_thread, worker);
    assert_eq!(context.consumed_value, 1);
    runtime.stop().unwrap();
}

#[test]
fn provider_panic_from_non_worker_thread_returns_error_and_stops_runtime() {
    let runtime = runtime(1);
    let cx = runtime.scheduler().block_on(async |cx| cx).unwrap();

    let error = thread::spawn(move || {
        cx.io()
            .context::<TestContext<ExternalConstructionFailure>>(|| panic!("external options provider failed"))
            .unwrap_err()
    })
    .join()
    .unwrap();

    assert_eq!(error.to_string(), "a runtime worker panicked");
    assert!(!error.to_string().contains("external options provider failed"));
    assert_eq!(runtime.stop().unwrap_err().to_string(), "a runtime worker panicked");
}

#[test]
fn options_error_from_non_worker_thread_marks_context_unavailable_but_keeps_runtime_healthy() {
    let runtime = runtime(1);
    let cx = runtime.scheduler().block_on(async |cx| cx).unwrap();
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    // The thread join orders the observation; it requires atomic access but does not synchronize other state.
    let provider_calls = Arc::new(AtomicUsize::new(0));

    let (error, unavailable, context) = thread::spawn({
        let provider_calls = Arc::clone(&provider_calls);
        let scenario = scenario.clone();
        move || {
            let error = cx
                .io()
                .context::<TestContext<OptionsFailure>>(|| {
                    Err(Box::new(StdIoError::other("external options failed")) as Box<dyn StdError + Send + Sync>)
                })
                .unwrap_err();
            let unavailable = cx
                .io()
                .context::<TestContext<OptionsFailure>>(move || {
                    provider_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(Scenario::options(RolePlan::Secondary))
                })
                .unwrap_err();
            let context = cx.io().context::<TestContext<CacheContext>>(move || Ok(scenario)).unwrap();
            (error, unavailable, context)
        }
    })
    .join()
    .unwrap();

    // Intentional implementation-detail check: verify external options failures retain their I/O cause.
    assert!(
        std::iter::successors(Some(&error as &(dyn StdError + 'static)), |error| (*error).source()).any(|source| {
            source
                .downcast_ref::<StdIoError>()
                .is_some_and(|source| source.to_string() == "external options failed")
        })
    );
    assert_eq!(unavailable.to_string(), "I/O context is unavailable because initialization failed");
    assert_eq!(provider_calls.load(Ordering::SeqCst), 0);
    assert!(context.thread.is_some());
    runtime.stop().unwrap();
    assert_eq!(scenario.context_constructions.load(Ordering::SeqCst), 1);
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(scenario.roles(), vec![DriverRole::Primary]);
}

#[test]
fn thread_local_io_lookup_survives_scheduler_slot_teardown() {
    let runtime = runtime(1);
    let context = runtime.scheduler().block_on(async |context| context).unwrap();
    let worker = context.thread().id();
    let scheduler = context.scheduler().clone();
    let (completed, observed) = mpsc::channel();

    thread::spawn(move || {
        IO_ON_DROP.with(|owner| {
            assert!(
                owner
                    .replace(Some(IoOnDrop {
                        io: context.io().clone(),
                        options: Scenario::options(RolePlan::PreferPrimary),
                        completed,
                    }))
                    .is_none()
            );
        });
        scheduler.spawn(async |_| {}).join().unwrap();
    })
    .join()
    .unwrap();

    assert_eq!(observed.recv_timeout(TEST_TIMEOUT).unwrap(), worker);
    runtime.stop().unwrap();
}

#[test]
fn stopped_runtime_is_reported_before_external_io_dispatch() {
    let runtime = runtime(1);
    let cx = runtime.scheduler().block_on(async |cx| cx).unwrap();
    runtime.stop().unwrap();

    let error = cx
        .io()
        .context::<TestContext<ExternalConstructionFailure>>(|| Ok(Scenario::options(RolePlan::PreferPrimary)))
        .unwrap_err();

    assert_eq!(error.to_string(), "the runtime is shutting down");
    assert!(format!("{:?}", cx.io()).contains("Io"));
}

#[test]
fn concurrent_external_access_registers_one_context_and_driver() {
    let runtime = runtime(1);
    let cx = runtime.scheduler().block_on(async |cx| cx).unwrap();
    let worker = cx.thread().id();
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    let barrier = Arc::new(Barrier::new(2));

    #[expect(
        clippy::needless_collect,
        reason = "all threads must be spawned before any barrier participant is joined"
    )]
    let accesses: Vec<_> = (0..2)
        .map(|_| {
            let cx = cx.clone();
            let scenario = scenario.clone();
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                barrier.wait();
                cx.io()
                    .context::<TestContext<ConcurrentExternal>>(move || Ok(scenario))
                    .unwrap()
                    .thread
                    .as_ref()
                    .unwrap()
                    .id()
            })
        })
        .collect();
    let context_workers: Vec<_> = accesses.into_iter().map(|access| access.join().unwrap()).collect();

    assert_eq!(context_workers, vec![worker; 2]);
    assert_eq!(scenario.context_constructions.load(Ordering::SeqCst), 1);
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), 1);
    runtime.stop().unwrap();
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 1);
}

#[test]
fn external_io_access_precedes_an_earlier_queued_spawn() {
    let runtime = runtime(1);
    let cx = runtime.scheduler().block_on(async |cx| cx).unwrap();
    let scheduler = cx.scheduler().clone();
    let notification_observer = Scenario::options(RolePlan::PreferPrimary);
    let _driver = cx
        .io()
        .context::<TestContext<CacheContext>>({
            let notification_observer = notification_observer.clone();
            move || Ok(notification_observer)
        })
        .unwrap();
    let (blocker_started_tx, blocker_started_rx) = mpsc::channel();
    let (release_blocker_tx, release_blocker_rx) = mpsc::channel();
    let blocker = scheduler.spawn(move |_| {
        blocker_started_tx.send(()).unwrap();
        release_blocker_rx.recv().unwrap();
        async {}
    });
    blocker_started_rx.recv_timeout(TEST_TIMEOUT).unwrap();

    let external_scenario = Scenario::options(RolePlan::PreferPrimary);
    let spawn_observed_context = Arc::new(AtomicBool::new(false));
    let skipped = scheduler.spawn({
        let external_scenario = external_scenario.clone();
        let spawn_observed_context = Arc::clone(&spawn_observed_context);
        move |_| {
            spawn_observed_context.store(
                external_scenario.context_constructions.load(Ordering::SeqCst) == 1,
                Ordering::SeqCst,
            );
            async {}
        }
    });
    let wakes_before_access = notification_observer.driver_wakes.load(Ordering::SeqCst);
    let external = thread::spawn({
        let io = cx.io().clone();
        move || {
            io.context::<TestContext<SystemBeforeSpawn>>({
                let scenario = external_scenario;
                move || Ok(scenario)
            })
            .unwrap()
        }
    });
    wait_until(|| notification_observer.driver_wakes.load(Ordering::SeqCst) > wakes_before_access);
    release_blocker_tx.send(()).unwrap();

    blocker.join().unwrap();
    let _context = external.join().unwrap();
    skipped.join().unwrap();
    assert!(spawn_observed_context.load(Ordering::SeqCst));
    runtime.stop().unwrap();
}

#[test]
fn external_access_from_a_running_futures_executor_uses_the_bound_worker() {
    let runtime = runtime(1);
    let cx = runtime.scheduler().block_on(async |cx| cx).unwrap();
    let scenario = Scenario::options(RolePlan::PreferPrimary);

    let context = futures::executor::block_on({
        let scenario = scenario.clone();
        async { cx.io().context::<TestContext<NestedExecutorAccess>>(move || Ok(scenario)) }
    })
    .unwrap();
    assert_eq!(context.thread.as_ref().unwrap().id(), cx.thread().id());
    assert_eq!(scenario.context_constructions.load(Ordering::SeqCst), 1);
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), 1);

    cx.io()
        .context::<TestContext<NestedExecutorAccess>>(|| Ok(Scenario::options(RolePlan::PreferPrimary)))
        .unwrap();
    runtime.stop().unwrap();
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 1);
}

#[test]
fn shutdown_during_external_initialization_unblocks_without_io_failure() {
    let runtime = runtime(1);
    let cx = runtime.scheduler().block_on(async |cx| cx).unwrap();
    let control = cx.control().clone();
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    scenario.block_driver_at.store(1, Ordering::SeqCst);

    let external = {
        let scenario = scenario.clone();
        thread::spawn(move || {
            cx.io()
                .context::<TestContext<ExternalShutdownDuringInitialization>>(move || Ok(scenario))
                .map_or_else(|error| error.to_string(), |_| "ok".to_owned())
        })
    };
    scenario.wait_until_driver_blocked();
    control.shutdown();
    scenario.release_driver();

    assert_eq!(external.join().unwrap(), "the runtime is shutting down");
    runtime.stop().unwrap();
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 1);
}

#[test]
fn external_access_racing_shutdown_returns_shutdown() {
    let runtime = runtime(1);
    let cx = runtime.scheduler().block_on(async |cx| cx).unwrap();
    let control = cx.control().clone();
    let worker = cx.scheduler().clone();
    let (blocker_started_tx, blocker_started_rx) = mpsc::channel();
    let (release_blocker_tx, release_blocker_rx) = mpsc::channel();
    let blocker = worker.spawn(move |_| {
        blocker_started_tx.send(()).unwrap();
        release_blocker_rx.recv().unwrap();
        async {}
    });
    blocker_started_rx.recv_timeout(TEST_TIMEOUT).unwrap();

    let scenario = Scenario::options(RolePlan::PreferPrimary);
    let external = thread::spawn(move || {
        cx.io()
            .context::<TestContext<QueuedExternalShutdown>>(move || Ok(scenario))
            .unwrap_err()
            .to_string()
    });
    control.shutdown();
    release_blocker_tx.send(()).unwrap();

    assert_eq!(external.join().unwrap(), "the runtime is shutting down");
    let _ = blocker.join();
    runtime.stop().unwrap();
}

#[test]
fn relocation_to_a_foreign_runtime_preserves_the_original_worker_binding() {
    let original_runtime = runtime(1);
    let foreign_runtime = runtime(1);
    let (mut io, source, original_worker) = original_runtime
        .scheduler()
        .block_on(async |cx| (cx.io().clone(), cx.thread().clone(), cx.scheduler().clone()))
        .unwrap();
    let rejected_options = Scenario::options(RolePlan::PreferPrimary);

    let (io, error) = foreign_runtime
        .scheduler()
        .block_on({
            let rejected_options = rejected_options.clone();
            async move |cx| {
                io.relocate(Some(&source), cx.thread());
                let error = io
                    .context::<TestContext<ForeignRelocationContext>>(move || Ok(rejected_options))
                    .unwrap_err()
                    .to_string();
                (io, error)
            }
        })
        .unwrap();
    assert!(error.contains("cross between Arty workers"));
    assert_eq!(rejected_options.context_constructions.load(Ordering::SeqCst), 0);

    let scenario = Scenario::options(RolePlan::PreferPrimary);
    original_worker
        .spawn({
            let scenario = scenario.clone();
            async move |_| {
                io.context::<TestContext<ForeignRelocationContext>>(move || Ok(scenario)).unwrap();
            }
        })
        .join()
        .unwrap();

    foreign_runtime.stop().unwrap();
    original_runtime.stop().unwrap();
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), 1);
}

#[test]
fn io_access_from_another_worker_is_rejected_without_registration() {
    let runtime = runtime(WORKERS);
    let workers = worker_schedulers(&runtime, WORKERS);
    let io = workers[0].spawn(async |cx| cx.io().clone()).join().unwrap();
    let rejected_options = Scenario::options(RolePlan::PreferPrimary);

    let error = workers[1]
        .spawn({
            let rejected_options = rejected_options.clone();
            async move |_| {
                io.context::<TestContext<SameRuntimeCrossWorker>>(move || Ok(rejected_options))
                    .unwrap_err()
                    .to_string()
            }
        })
        .join()
        .unwrap();

    assert!(error.contains("cross between Arty workers"));
    assert_eq!(rejected_options.context_constructions.load(Ordering::SeqCst), 0);
    runtime.stop().unwrap();
}

#[test]
fn reciprocal_worker_io_access_is_rejected_without_deadlock() {
    let runtime = runtime(WORKERS);
    let workers = worker_schedulers(&runtime, WORKERS);
    let first_io = workers[0].spawn(async |cx| cx.io().clone()).join().unwrap();
    let second_io = workers[1].spawn(async |cx| cx.io().clone()).join().unwrap();
    let barrier = Arc::new(Barrier::new(WORKERS));
    let options = Scenario::options(RolePlan::PreferPrimary);

    let first = workers[0].spawn({
        let barrier = Arc::clone(&barrier);
        let options = options.clone();
        async move |_| {
            barrier.wait();
            second_io
                .context::<TestContext<SameRuntimeCrossWorker>>(move || Ok(options))
                .unwrap_err()
                .to_string()
        }
    });
    let second = workers[1].spawn({
        let barrier = Arc::clone(&barrier);
        let options = options.clone();
        async move |_| {
            barrier.wait();
            first_io
                .context::<TestContext<SameRuntimeCrossWorker>>(move || Ok(options))
                .unwrap_err()
                .to_string()
        }
    });

    assert!(first.join().unwrap().contains("cross between Arty workers"));
    assert!(second.join().unwrap().contains("cross between Arty workers"));
    assert_eq!(options.context_constructions.load(Ordering::SeqCst), 0);
    runtime.stop().unwrap();
}

#[test]
fn context_clone_accesses_io_from_a_tokio_runtime_thread() {
    let runtime = runtime(1);
    let cx = runtime.scheduler().block_on(async |cx| cx).unwrap();
    let bound_worker = cx.thread().id();
    let scenario = Scenario::options(RolePlan::PreferPrimary);
    let tokio = tokio::runtime::Builder::new_current_thread().build().unwrap();

    let (tokio_thread, context_worker) = tokio.block_on({
        let scenario = scenario.clone();
        async move {
            let tokio_thread = thread::current().id();
            let context = cx.io().context::<TestContext<TokioExternalAccess>>(move || Ok(scenario)).unwrap();
            (tokio_thread, context.thread.as_ref().unwrap().id())
        }
    });

    assert_ne!(tokio_thread, bound_worker);
    assert_eq!(context_worker, bound_worker);
    assert_eq!(scenario.context_constructions.load(Ordering::SeqCst), 1);
    assert_eq!(scenario.driver_attempts.load(Ordering::SeqCst), 1);
    runtime.stop().unwrap();
    assert_eq!(scenario.shutdowns.load(Ordering::SeqCst), 1);
}
