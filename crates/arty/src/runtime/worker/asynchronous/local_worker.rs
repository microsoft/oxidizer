// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc as StdArc;

use arty_executor::{Shutdown as ExecutorShutdown, ShutdownCause, TaskSet};
use performables::arc::Arc;
use seismograph_runtime::TaskIdentity;
use thread_aware::Thread;

use crate::io::RuntimeDriverHost;
use crate::runtime::dispatch::{DispatcherClient, WorkerRef};
use crate::runtime::hook::{
    self, ErasedHookFn, HookRegistration, LocalHook, LocalHookGuard, LocalHookStorage, TaskObservers, TaskPanic, TaskSpawn, WorkerRun,
};
use crate::runtime::worker::{self, WorkerMarker};
use crate::task::Context;
use crate::task::handle::{JoinHandle, JoinHandlePool};
use crate::task::preparation::{register_factory, start_async_monitoring};

thread_local! {
    static CURRENT: RefCell<Option<LocalWorker>> = const { RefCell::new(None) };
    static FACTORY_TASK: Cell<Option<TaskIdentity>> = const { Cell::new(None) };
    static SPAWN_HOOKS: LocalHookStorage<TaskSpawn> = const { RefCell::new(None) };
    static PANIC_HOOKS: LocalHookStorage<TaskPanic> = const { RefCell::new(None) };
    static RUN_HOOKS: LocalHookStorage<WorkerRun<'static>> = const { RefCell::new(None) };
}

struct FactoryTaskGuard(Option<TaskIdentity>);

impl Drop for FactoryTaskGuard {
    fn drop(&mut self) {
        _ = FACTORY_TASK.try_with(|slot| slot.set(self.0));
    }
}

static LOCAL_SPAWN_HOOK: LocalHook<TaskSpawn> = LocalHook { hooks: &SPAWN_HOOKS };
static LOCAL_PANIC_HOOK: LocalHook<TaskPanic> = LocalHook { hooks: &PANIC_HOOKS };
static LOCAL_RUN_HOOK: LocalHook<WorkerRun<'static>> = LocalHook { hooks: &RUN_HOOKS };

/// Asynchronous worker state that remains attached throughout thread teardown.
#[derive(Debug)]
pub(crate) struct LocalWorker {
    /// The monitoring worker. `install_scheduler` sets it after the thread attached.
    monitoring: Option<seismograph_runtime::Runtime>,
    scheduler: Option<SchedulerContext>,
    driver_host: Option<RuntimeDriverHost>,
    spawn_hooks: Option<LocalHookGuard<TaskSpawn>>,
    panic_hooks: Option<LocalHookGuard<TaskPanic>>,
    run_hooks: Option<LocalHookGuard<WorkerRun<'static>>>,
}

impl LocalWorker {
    fn new() -> Self {
        Self {
            monitoring: None,
            scheduler: None,
            driver_host: None,
            spawn_hooks: None,
            panic_hooks: None,
            run_hooks: None,
        }
    }

    pub(crate) fn attach() {
        worker::WorkerMarker::attach();
        CURRENT.with_borrow_mut(|current| {
            assert!(current.is_none(), "a task local worker is already attached to this thread");
            *current = Some(Self::new());
        });
    }

    /// Ends the attachment of the current thread, so that it can attach again later.
    ///
    /// The worker must already have cleared its scheduler and uninstalled its I/O driver host.
    /// Dropping the monitoring worker marks it stopped.
    pub(crate) fn detach() {
        let detached = CURRENT.try_with(|current| current.borrow_mut().take());
        if let Ok(Some(local)) = detached {
            debug_assert!(
                local.scheduler.is_none() && local.driver_host.is_none(),
                "a detaching worker releases its scheduler and I/O driver host first"
            );
            drop(local);
        }
        worker::WorkerMarker::detach();
    }

    /// Removes what an attach that failed part way installed on this thread, then detaches it.
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "December 1 campaign: this mutation exceeded the test timeout")]
    pub(crate) fn abandon() {
        let installed = Self::with_current_mut(|current| {
            current.map(|current| {
                (
                    current.scheduler.take(),
                    current.spawn_hooks.take(),
                    current.panic_hooks.take(),
                    current.run_hooks.take(),
                    current.driver_host.take(),
                    current.monitoring.take(),
                )
            })
        });
        drop(installed);
        Self::detach();
    }

    /// Attaches this thread if needed and installs a worker, for tests that create workers directly.
    #[cfg(test)]
    pub(crate) fn install(
        monitoring: seismograph_runtime::Runtime,
        context: Context,
        tasks: TaskSet,
        executor_shutdown: ExecutorShutdown,
        driver_host: RuntimeDriverHost,
        hook_registrations: Vec<HookRegistration>,
    ) {
        Self::attach_for_test();
        Self::install_scheduler(
            monitoring,
            context,
            tasks,
            executor_shutdown,
            driver_host,
            hook_registrations,
            Rc::default(),
        );
    }

    /// Attaches this thread unless it is attached, for tests that create workers directly.
    #[cfg(test)]
    pub(crate) fn attach_for_test() {
        if !Self::is_current() {
            Self::attach();
        }
    }

    /// Installs the monitoring worker, the scheduler, the I/O driver host, and the hooks of a new
    /// worker on this thread.
    ///
    /// `run_hooks_changed` becomes `true` when a [`WorkerRun`] hook arrives, so
    /// that the worker can leave its run and enter it again inside the new hook.
    pub(super) fn install_scheduler(
        monitoring: seismograph_runtime::Runtime,
        context: Context,
        tasks: TaskSet,
        executor_shutdown: ExecutorShutdown,
        driver_host: RuntimeDriverHost,
        hook_registrations: Vec<HookRegistration>,
        run_hooks_changed: Rc<Cell<bool>>,
    ) {
        let results = JoinHandlePool::new(context.dispatcher().shutdown().clone());
        let scheduler = SchedulerContext {
            context,
            tasks,
            executor_shutdown,
            results,
            has_spawn_hooks: Cell::new(false),
            run_hooks_changed,
        };
        let spawn_hooks = LOCAL_SPAWN_HOOK.initialize();
        let panic_hooks = LOCAL_PANIC_HOOK.initialize();
        let run_hooks = LOCAL_RUN_HOOK.initialize();
        Self::with_current_mut(|current| {
            let current = current.expect("task worker startup attaches its local worker before installing the scheduler");
            assert!(
                current.scheduler.is_none() && current.driver_host.is_none(),
                "a scheduler is already installed on this task worker"
            );
            current.monitoring = Some(monitoring);
            current.scheduler = Some(scheduler);
            current.driver_host = Some(driver_host);
            current.spawn_hooks = Some(spawn_hooks);
            current.panic_hooks = Some(panic_hooks);
            current.run_hooks = Some(run_hooks);
        });
        for hook in hook_registrations {
            Self::install_hook(hook, None);
        }
    }

    pub(crate) fn is_current() -> bool {
        CURRENT.try_with(|current| current.borrow().is_some()).unwrap_or(false)
    }

    pub(crate) fn current_thread() -> Option<Thread> {
        Self::with_scheduler(|current| current.map(|current| current.context.thread().clone()))
    }

    pub(crate) fn current_task() -> Option<TaskIdentity> {
        FACTORY_TASK
            .try_with(Cell::get)
            .ok()
            .flatten()
            .or_else(|| Self::with_scheduler(|current| current.and_then(|current| current.tasks.current())))
    }

    pub(crate) fn with_factory_task<R>(identity: TaskIdentity, body: impl FnOnce() -> R) -> R {
        let previous = FACTORY_TASK.try_with(|slot| slot.replace(Some(identity))).ok().flatten();
        let _guard = FactoryTaskGuard(previous);
        body()
    }

    pub(crate) fn with_monitoring<R>(run: impl FnOnce(Option<&seismograph_runtime::Runtime>) -> R) -> R {
        Self::with_current(|current| run(current.and_then(|current| current.monitoring.as_ref())))
    }

    pub(crate) fn with_scheduler<R>(f: impl FnOnce(Option<&SchedulerContext>) -> R) -> R {
        Self::with_current(|current| f(current.and_then(|current| current.scheduler.as_ref())))
    }

    pub(crate) fn try_spawn<FF, F>(worker: &WorkerRef, future_factory: FF, identity: TaskIdentity) -> Result<JoinHandle<F::Output>, FF>
    where
        FF: FnOnce(Context) -> F,
        F: Future + 'static,
        F::Output: Send + 'static,
    {
        Self::with_scheduler(|current| {
            // The endpoint identifies the attachment, even if the same thread attached again.
            let Some(current) = current.filter(|current| Arc::ptr_eq(current.context.scheduler().worker(), worker)) else {
                return Err(future_factory);
            };
            let context = &current.context;
            let dispatcher = context.dispatcher();
            if let Some(handle) = JoinHandle::try_from_shutdown(dispatcher.shutdown()) {
                return Ok(handle);
            }
            let tasks = &current.tasks;
            let monitoring = start_async_monitoring::<F>(dispatcher.monitoring(), identity, || {
                FACTORY_TASK.get().or_else(|| tasks.current())
            });
            let observers = if current.has_spawn_hooks.get() {
                match Self::execute_spawn_hooks(context.thread().clone(), identity) {
                    Ok(observers) => observers,
                    Err(error) => return Ok(JoinHandle::shutdown(dispatcher.core().fail(error.into_runtime_error()))),
                }
            } else {
                None
            };
            let (handle, result_tx) = current.results.handle();
            let future_factory = move |cx: &Context| future_factory(cx.clone());
            register_factory(tasks, context, identity, monitoring, observers, (future_factory, result_tx));
            if !tasks.is_executing() {
                worker.waker.wake_by_ref();
            }
            Ok(handle)
        })
    }

    pub(crate) fn begin_executor_shutdown(dispatcher: &DispatcherClient, cause: ShutdownCause) {
        _ = CURRENT.try_with(|current| {
            let current = current.borrow();
            let Some(current) = current.as_ref().and_then(|current| current.scheduler.as_ref()) else {
                return;
            };
            if dispatcher.owns(current.context.thread()) {
                current.executor_shutdown.trigger(cause);
            }
        });
    }

    pub(crate) fn on_spawn(identity: TaskIdentity) -> Result<Option<TaskObservers>, hook::Error> {
        let Some(origin) = Self::with_scheduler(|current| {
            let current = current?;
            current.has_spawn_hooks.get().then(|| current.context.thread().clone())
        }) else {
            return Ok(None);
        };
        Self::execute_spawn_hooks(origin, identity)
    }

    /// Runs the `TaskSpawn` hooks of this worker until one of them returns an error.
    #[cold]
    fn execute_spawn_hooks(origin: Thread, identity: TaskIdentity) -> Result<Option<TaskObservers>, hook::Error> {
        debug_assert!(
            SPAWN_HOOKS.with_borrow(|hooks| hooks.as_ref().is_some_and(|hooks| !hooks.is_empty())),
            "the scheduler flag tracks installed spawn hooks"
        );
        let mut event = TaskSpawn::new(Some(origin), identity);
        LOCAL_SPAWN_HOOK.execute(&mut event)?;
        Ok(event.into_observers())
    }

    pub(crate) fn on_panic(panic: arty_executor::TaskPanicPayload) -> (arty_executor::PanicAction, arty_executor::TaskPanicPayload) {
        let Some(dispatcher) = Self::with_scheduler(|current| current.map(|current| current.context.dispatcher().clone())) else {
            return TaskPanic::new(panic).into_parts();
        };
        let mut event = TaskPanic::new(panic);
        if let Err(error) = LOCAL_PANIC_HOOK.execute(&mut event) {
            // The runtime stops with the error, whatever response the hooks selected.
            _ = dispatcher.core().fail(error.into_runtime_error());
        }
        event.into_parts()
    }

    pub(crate) fn install_hook(hook: HookRegistration, source: Option<&Thread>) {
        match hook {
            HookRegistration::TaskSpawn(hook) => {
                let destination = Self::with_scheduler(|current| {
                    let current = current.expect("a running worker retains its scheduler while processing hook registration");
                    current.context.thread().clone()
                });
                LOCAL_SPAWN_HOOK.install(hook, source, &destination);
                Self::with_scheduler(|current| {
                    current
                        .expect("a running worker retains its scheduler while processing hook registration")
                        .has_spawn_hooks
                        .set(true);
                });
            }
            HookRegistration::TaskPanic(hook) => {
                let destination = Self::with_scheduler(|current| {
                    let current = current.expect("a running worker retains its scheduler while processing hook registration");
                    current.context.thread().clone()
                });
                LOCAL_PANIC_HOOK.install(hook, source, &destination);
            }
            HookRegistration::WorkerRun(hook) => {
                let destination = Self::with_scheduler(|current| {
                    let current = current.expect("a running worker retains its scheduler while processing hook registration");
                    current.run_hooks_changed.set(true);
                    current.context.thread().clone()
                });
                LOCAL_RUN_HOOK.install(hook, source, &destination);
            }
        }
    }

    /// Runs `drive` inside the callbacks of the [`WorkerRun`] hooks of this worker.
    ///
    /// The callbacks nest in the order of installation. If a callback returns `Ok`
    /// without driving the worker, the worker runs after the callback returns, so
    /// `drive` runs exactly once. If a callback returns an error, the later callbacks
    /// and `drive` do not run, and this returns the first error.
    pub(crate) fn run_wrapped(thread: &Thread, drive: &mut dyn FnMut()) -> Result<(), hook::Error> {
        let hooks = Self::with_scheduler(|current| {
            let current =
                current.expect("run starts and resumes only a worker that did not stop, and only a stop or a detach clears the scheduler");
            // Hooks that arrive from now on make the worker leave this run.
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without the reset, the worker leaves every run at its first cycle after a WorkerRun hook arrived, so it never runs a task.")]
            current.run_hooks_changed.set(false);
            RUN_HOOKS.with_borrow(|hooks| StdArc::clone(hooks.as_ref().expect("a running worker retains its installed hooks")))
        });
        wrap_run(&hooks, thread, drive)
    }

    pub(crate) fn clear_scheduler() {
        let (scheduler, spawn_hooks, panic_hooks, run_hooks) = Self::with_current_mut(|current| {
            current
                .map(|current| {
                    (
                        current.scheduler.take(),
                        current.spawn_hooks.take(),
                        current.panic_hooks.take(),
                        current.run_hooks.take(),
                    )
                })
                .unwrap_or_default()
        });
        drop(scheduler);
        drop(spawn_hooks);
        drop(panic_hooks);
        drop(run_hooks);
    }

    /// Returns `None` if thread exit already destroyed the local worker together with its host.
    pub(crate) fn uninstall_driver_host() -> Option<RuntimeDriverHost> {
        Self::with_current_mut(|current| {
            current.map(|current| {
                current
                    .driver_host
                    .take()
                    .expect("the task worker must uninstall the I/O driver host that it installed")
            })
        })
    }

    pub(crate) fn with_driver_host<R>(f: impl FnOnce(&RuntimeDriverHost) -> R) -> R {
        Self::with_current(|current| current.and_then(|current| current.driver_host.as_ref()).map(f))
            .expect("the task worker must install its I/O driver host before running")
    }

    pub(crate) fn try_with_driver_host<R>(f: impl FnOnce(&RuntimeDriverHost) -> R) -> Option<R> {
        only_on_worker(WorkerMarker::is_current(), || {
            Self::with_current(|current| current.and_then(|current| current.driver_host.as_ref().map(f)))
        })
    }

    #[cfg(test)]
    pub(crate) fn has_scheduler_context() -> bool {
        Self::with_scheduler(|current| current.is_some())
    }

    fn with_current<R>(f: impl FnOnce(Option<&Self>) -> R) -> R {
        let mut f = Some(f);
        CURRENT
            .try_with(|current| {
                let current = current.borrow();
                f.take().expect("the local-worker callback is invoked exactly once")(current.as_ref())
            })
            .unwrap_or_else(|_| f.take().expect("the local-worker callback is invoked exactly once")(None))
    }

    // A `Worker` in thread-local storage can detach after thread exit destroyed
    // this storage. The callback then receives `None`.
    fn with_current_mut<R>(f: impl FnOnce(Option<&mut Self>) -> R) -> R {
        let mut f = Some(f);
        CURRENT
            .try_with(|current| f.take().expect("the local-worker callback is invoked exactly once")(current.borrow_mut().as_mut()))
            .unwrap_or_else(|_| f.take().expect("the local-worker callback is invoked exactly once")(None))
    }
}

fn only_on_worker<R>(current_worker: bool, access: impl FnOnce() -> Option<R>) -> Option<R> {
    if !current_worker {
        return None;
    }
    access()
}

#[cfg(test)]
mod driver_access_tests {
    #[test]
    fn unmarked_driver_access_never_invokes_the_tls_accessor() {
        for marked in [false, true] {
            let mut accesses = 0;
            let result = super::only_on_worker(marked, || {
                accesses += 1;
                Some(59)
            });
            assert_eq!(result, marked.then_some(59));
            assert_eq!(accesses, usize::from(marked));
        }
    }
}

/// Runs the first hook of `hooks` around the remaining hooks, and the innermost hook around `drive`.
///
/// Returns the first error of a callback. An inner callback fails first, because it runs inside the
/// outer one.
fn wrap_run(hooks: &[StdArc<ErasedHookFn<WorkerRun<'static>>>], thread: &Thread, drive: &mut dyn FnMut()) -> Result<(), hook::Error> {
    let Some((outer, inner)) = hooks.split_first() else {
        drive();
        return Ok(());
    };
    let mut inner_result = Ok(());
    let outer_result = {
        let mut next = || inner_result = wrap_run(inner, thread, drive);
        let mut event = WorkerRun::new(thread, &mut next);
        let result = outer.execute(&mut event);
        if result.is_ok() {
            // Drives the worker if the callback returned without doing so.
            event.run();
        }
        result
    };
    inner_result.and(outer_result)
}

/// Task worker state available while direct task registration is safe.
#[derive(Debug)]
pub(crate) struct SchedulerContext {
    context: Context,
    tasks: TaskSet,
    executor_shutdown: ExecutorShutdown,
    results: JoinHandlePool,
    has_spawn_hooks: Cell<bool>,
    // Shared with the worker loop, which checks it in each cycle.
    run_hooks_changed: Rc<Cell<bool>>,
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
// Public tasks cannot install partial TLS registrations or inspect local queue routing.
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::task::{Poll, Waker};

    use arty_executor::Executor;
    use nonempty::NonEmpty;
    use thread_aware::{ThreadAware, ThreadBuilder};
    use tick::runtime::InactiveClock;

    use super::*;
    use crate::runtime::dispatch::{DispatcherCore, WorkerEndpoint};
    use crate::runtime::hook::{HookFn, registration};
    use crate::runtime::shutdown::Shutdown;
    use crate::runtime::testing::{JobQueue, QueuePool, blocking_worker, worker_endpoint};
    use crate::runtime::thread::{RemoteTask, SharedPool};

    fn monitoring_worker() -> seismograph_runtime::Runtime {
        seismograph_runtime::Runtime::builder("").build()
    }

    #[derive(Clone)]
    struct ReentrantSpawnProbe {
        relocation_saw_no_observers: Arc<AtomicBool>,
        callbacks: Arc<AtomicUsize>,
    }

    impl ThreadAware for ReentrantSpawnProbe {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {
            self.relocation_saw_no_observers.store(
                LocalWorker::on_spawn(TaskIdentity::from_location(std::panic::Location::caller()))
                    .unwrap()
                    .is_none(),
                Ordering::Release,
            );
        }
    }

    fn test_dispatcher(endpoints: NonEmpty<WorkerEndpoint>, shutdown: Shutdown) -> Arc<DispatcherCore> {
        DispatcherCore::new(endpoints, shutdown, Vec::new(), None)
    }

    #[test]
    fn panic_without_installed_scheduler_defaults_to_shutdown() {
        let (action, panic) = LocalWorker::on_panic(Box::new(42_u32));

        assert_eq!(action, arty_executor::PanicAction::Shutdown);
        assert_eq!(*panic.downcast::<u32>().unwrap(), 42);
    }

    #[test]
    fn no_spawn_hooks_skip_event_creation_without_a_scheduler() {
        let _guard = LOCAL_SPAWN_HOOK.initialize();

        assert!(
            LocalWorker::on_spawn(TaskIdentity::from_location(std::panic::Location::caller()))
                .unwrap()
                .is_none()
        );
    }

    /// Hook data that records the worker of its hook instance. Arty relocates
    /// the data of each worker-local hook instance to that worker.
    #[derive(Clone)]
    struct SpawnSources {
        worker: Option<std::thread::ThreadId>,
        seen: Arc<Mutex<Vec<Option<std::thread::ThreadId>>>>,
    }

    impl ThreadAware for SpawnSources {
        fn relocate(&mut self, _source: Option<&Thread>, destination: &Thread) {
            self.worker = Some(destination.id());
        }
    }

    #[test]
    fn dispatcher_uses_worker_local_spawn_hooks_for_remote_submission() {
        let outcome = std::thread::spawn(|| {
            let builder = ThreadBuilder::default();
            let destination_builder = builder.clone();
            let source = builder.build(std::thread::current().id());
            let destination = std::thread::spawn(move || destination_builder.build(std::thread::current().id()))
                .join()
                .unwrap();
            let sources = Arc::new(Mutex::new(Vec::new()));
            let hook = registration(HookFn::<TaskSpawn, _>::new(
                SpawnSources {
                    worker: None,
                    seen: Arc::clone(&sources),
                },
                |_event, sources| {
                    sources.seen.lock().unwrap().push(sources.worker);
                    Ok(())
                },
            ));
            let shutdown = Shutdown::default();
            let (source_commands, source_rx) = crate::runtime::worker::asynchronous::command_channel();
            let (destination_commands, destination_rx) = crate::runtime::worker::asynchronous::command_channel();
            let endpoint = |commands, thread: &Thread| {
                worker_endpoint(commands, Waker::noop().clone(), thread.clone(), blocking_worker(shutdown.clone()))
            };
            let core = DispatcherCore::new(
                NonEmpty::from_vec(vec![
                    endpoint(source_commands, &source),
                    endpoint(destination_commands, &destination),
                ])
                .unwrap(),
                shutdown,
                vec![hook.clone()],
                None,
            );
            // Members are [source, destination], so ticket 0 selects the source and ticket 1 the destination.
            let source_worker = core.worker(source.id()).unwrap();
            let destination_worker = core.worker(destination.id()).unwrap();
            let dispatcher = DispatcherClient::new(Arc::clone(&core));
            let io_runtime = arty_io_host::IoRuntime::new(observed::Sink::noop());
            let io = crate::io::Io::new(io_runtime.clone(), dispatcher.clone(), source.clone());
            let (clock, _clock_driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
            let context = Context::new(dispatcher.clone(), clock, io, source.clone());
            let executor = Executor::builder().thread(source.clone()).build();
            let (driver_host, _driver_waker) = RuntimeDriverHost::new(&io_runtime, dispatcher, &source, Waker::noop().clone());
            LocalWorker::install(
                monitoring_worker(),
                context,
                executor.tasks(),
                executor.shutdown(),
                driver_host,
                vec![hook],
            );

            let identity = || TaskIdentity::from_location(std::panic::Location::caller());
            let _task = core.spawn_remote_relocating(Some(&destination_worker), |_| async {}, identity());
            let queued = destination_rx.spawn_receiver().try_recv().is_ok();
            // A task for the current worker also goes through its queue.
            let _task = core.spawn_remote_relocating(Some(&source_worker), |_| async {}, identity());
            let queued_to_current_worker = source_rx.spawn_receiver().try_recv().is_ok();
            // A placed task goes to the thread pool, not to a queue.
            let _task = core.spawn_remote_relocating(None, |_| async {}, identity());
            let placed_in_the_pool = source_rx.spawn_receiver().try_recv().is_err() && destination_rx.spawn_receiver().try_recv().is_err();

            LocalWorker::clear_scheduler();
            let (scheduler_cleared, retained_scheduler, retained_spawn_hooks, retained_panic_hooks) =
                LocalWorker::with_current_mut(|current| {
                    let current = current.expect("the test worker remains attached until thread teardown");
                    let cleared = current.scheduler.is_none() && current.spawn_hooks.is_none() && current.panic_hooks.is_none();
                    (
                        cleared,
                        current.scheduler.take(),
                        current.spawn_hooks.take(),
                        current.panic_hooks.take(),
                    )
                });
            if !scheduler_cleared {
                std::mem::forget(retained_scheduler);
                drop(retained_spawn_hooks);
                drop(retained_panic_hooks);
            }
            let observed_sources = sources.lock().unwrap().clone();
            (
                queued,
                queued_to_current_worker,
                placed_in_the_pool,
                observed_sources,
                source.id(),
                scheduler_cleared,
            )
        })
        .join()
        .unwrap();

        let (queued, queued_to_current_worker, placed_in_the_pool, sources, source_id, scheduler_cleared) = outcome;
        assert!(
            scheduler_cleared,
            "clear_scheduler must release all worker-local registrations before thread teardown"
        );
        assert!(queued);
        assert!(queued_to_current_worker);
        assert!(placed_in_the_pool);
        assert_eq!(sources, [Some(source_id), Some(source_id), Some(source_id)]);
    }

    #[test]
    fn spawn_hook_flag_changes_after_first_hook_installation() {
        let (relocation_saw_no_observers, callbacks) = std::thread::spawn(|| {
            let thread = ThreadBuilder::default().build(std::thread::current().id());
            let shutdown = Shutdown::default();
            let (commands, _command_rx) = crate::runtime::worker::asynchronous::command_channel();
            let core = test_dispatcher(
                NonEmpty::new(worker_endpoint(
                    commands,
                    Waker::noop().clone(),
                    thread.clone(),
                    blocking_worker(shutdown.clone()),
                )),
                shutdown,
            );
            let dispatcher = DispatcherClient::new(core);
            let io_runtime = arty_io_host::IoRuntime::new(observed::Sink::noop());
            let io = crate::io::Io::new(io_runtime.clone(), dispatcher.clone(), thread.clone());
            let (clock, _clock_driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
            let context = Context::new(dispatcher.clone(), clock, io, thread.clone());
            let executor = Executor::builder().thread(thread.clone()).build();
            let relocation_saw_no_observers = Arc::new(AtomicBool::new(false));
            let callbacks = Arc::new(AtomicUsize::new(0));
            let (driver_host, _driver_waker) = RuntimeDriverHost::new(&io_runtime, dispatcher, &thread, Waker::noop().clone());
            LocalWorker::install(
                monitoring_worker(),
                context,
                executor.tasks(),
                executor.shutdown(),
                driver_host,
                Vec::new(),
            );

            assert!(
                LocalWorker::on_spawn(TaskIdentity::from_location(std::panic::Location::caller()))
                    .unwrap()
                    .is_none()
            );
            LocalWorker::install_hook(
                registration(HookFn::<TaskSpawn, _>::new(
                    ReentrantSpawnProbe {
                        relocation_saw_no_observers: Arc::clone(&relocation_saw_no_observers),
                        callbacks: Arc::clone(&callbacks),
                    },
                    |_event, probe| {
                        probe.callbacks.fetch_add(1, Ordering::Relaxed);
                        Ok(())
                    },
                )),
                None,
            );
            assert!(
                LocalWorker::on_spawn(TaskIdentity::from_location(std::panic::Location::caller()))
                    .unwrap()
                    .is_none()
            );

            LocalWorker::clear_scheduler();
            (
                relocation_saw_no_observers.load(Ordering::Acquire),
                callbacks.load(Ordering::Relaxed),
            )
        })
        .join()
        .unwrap();

        assert!(relocation_saw_no_observers);
        assert_eq!(callbacks, 1);
    }

    #[test]
    fn local_factory_panic_triggers_local_executor_shutdown_immediately() {
        let (executor_shutdown_triggered, dispatcher_shutdown_started, task_panicked) = std::thread::spawn(|| {
            let thread = ThreadBuilder::default().build(std::thread::current().id());
            let shutdown = Shutdown::default();
            let (commands, _command_rx) = crate::runtime::worker::asynchronous::command_channel();
            let core = test_dispatcher(
                NonEmpty::new(worker_endpoint(
                    commands,
                    Waker::noop().clone(),
                    thread.clone(),
                    blocking_worker(shutdown.clone()),
                )),
                shutdown.clone(),
            );
            let dispatcher = DispatcherClient::new(core);
            let io_runtime = arty_io_host::IoRuntime::new(observed::Sink::noop());
            let io = crate::io::Io::new(io_runtime.clone(), dispatcher.clone(), thread.clone());
            let (clock, _clock_driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
            let context = Context::new(dispatcher.clone(), clock, io, thread.clone());
            let executor = Executor::builder().thread(thread.clone()).build();
            let (driver_host, _driver_waker) = RuntimeDriverHost::new(&io_runtime, dispatcher, &thread, Waker::noop().clone());
            LocalWorker::install(
                monitoring_worker(),
                context.clone(),
                executor.tasks(),
                executor.shutdown(),
                driver_host,
                Vec::new(),
            );

            let worker = context.scheduler().worker();
            let mut join = std::pin::pin!(
                LocalWorker::try_spawn(
                    worker,
                    |_| -> std::future::Ready<()> { panic!("local factory shutdown trigger") },
                    TaskIdentity::from_location(std::panic::Location::caller()),
                )
                .ok()
                .unwrap()
            );
            let executor_shutdown_triggered = executor.shutdown().is_triggered();
            let dispatcher_shutdown_started = shutdown.cause().is_some();
            let task_panicked = matches!(
                join.as_mut().poll(&mut std::task::Context::from_waker(Waker::noop())),
                Poll::Ready(Err(error)) if error.is_panic()
            );

            LocalWorker::clear_scheduler();
            (executor_shutdown_triggered, dispatcher_shutdown_started, task_panicked)
        })
        .join()
        .unwrap();

        assert!(executor_shutdown_triggered);
        assert!(dispatcher_shutdown_started);
        assert!(task_panicked);
    }

    #[test]
    fn a_placed_task_starts_where_a_worker_takes_it_and_checks_owner_and_shutdown() {
        let observations = std::thread::spawn(|| {
            let identity = || TaskIdentity::from_location(std::panic::Location::caller());
            let thread = ThreadBuilder::default().build(std::thread::current().id());
            let jobs = std::sync::Arc::new(JobQueue::default());
            let shutdown = Shutdown::default();
            let (commands, command_rx) = crate::runtime::worker::asynchronous::command_channel();
            let core = DispatcherCore::with_pool(
                NonEmpty::new(worker_endpoint(
                    commands,
                    Waker::noop().clone(),
                    thread.clone(),
                    blocking_worker(shutdown.clone()),
                )),
                shutdown.clone(),
                Vec::new(),
                None,
                std::sync::Arc::new(SharedPool::new(Box::new(QueuePool(std::sync::Arc::clone(&jobs))))),
            );
            let dispatcher = DispatcherClient::new(Arc::clone(&core));
            let io_runtime = arty_io_host::IoRuntime::new(observed::Sink::noop());
            let io = crate::io::Io::new(io_runtime.clone(), dispatcher.clone(), thread.clone());
            let (clock, _clock_driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
            let context = Context::new(dispatcher.clone(), clock, io, thread.clone());
            let mut executor = Executor::builder().thread(thread.clone()).build();
            let (driver_host, _driver_waker) = RuntimeDriverHost::new(&io_runtime, dispatcher, &thread, Waker::noop().clone());
            LocalWorker::install(
                monitoring_worker(),
                context.clone(),
                executor.tasks(),
                executor.shutdown(),
                driver_host,
                Vec::new(),
            );

            let mut join = std::pin::pin!(core.spawn_remote_relocating(None, |_| async { 42 }, identity()));
            let placed_without_a_command = command_rx.spawn_receiver().try_recv().is_err() && !executor.has_tasks();
            jobs.next().unwrap().start(&context, &executor.tasks());
            _ = executor.execute_cycle();
            let result = matches!(
                join.as_mut().poll(&mut std::task::Context::from_waker(Waker::noop())),
                Poll::Ready(Ok(42))
            );
            let (mut foreign, foreign_job) = job_of_another_runtime();
            foreign_job.start(&context, &executor.tasks());
            let foreign_job_cancelled = !executor.has_tasks()
                && matches!(
                    std::pin::pin!(&mut foreign).poll(&mut std::task::Context::from_waker(Waker::noop())),
                    Poll::Ready(Err(error)) if error.is_cancelled()
                );
            shutdown.begin(ShutdownCause::default());
            let mut rejected = std::pin::pin!(core.spawn_remote_relocating(None, |_| async { 11 }, identity()));
            let rejected_after_shutdown = matches!(
                rejected.as_mut().poll(&mut std::task::Context::from_waker(Waker::noop())),
                Poll::Ready(Err(error)) if error.is_shutdown()
            );
            let rejection_not_submitted = jobs.next().is_none();
            LocalWorker::clear_scheduler();
            let (scheduler_cleared, retained_scheduler, retained_hooks) = LocalWorker::with_current_mut(|current| {
                let current = current.expect("the test worker remains attached until thread teardown");
                let cleared = current.scheduler.is_none() && current.panic_hooks.is_none();
                (cleared, current.scheduler.take(), current.panic_hooks.take())
            });
            drop(retained_scheduler);
            drop(retained_hooks);
            [
                ("a placed task goes to the pool, not to a queue", placed_without_a_command),
                ("the worker that takes the job runs the task", result),
                ("a job of another runtime is cancelled", foreign_job_cancelled),
                ("shutdown rejects placement", rejected_after_shutdown),
                ("a rejected task does not reach the pool", rejection_not_submitted),
                ("scheduler cleanup releases worker-local state", scheduler_cleared),
            ]
        })
        .join()
        .unwrap();
        for (description, observed) in observations {
            assert!(observed, "{description}");
        }
    }

    /// Places a task in another runtime, and returns its join handle and its remote task.
    fn job_of_another_runtime() -> (JoinHandle<i32>, RemoteTask) {
        let thread = ThreadBuilder::default().build(std::thread::current().id());
        let jobs = std::sync::Arc::new(JobQueue::default());
        let (commands, _receiver) = crate::runtime::worker::asynchronous::command_channel();
        let core = DispatcherCore::with_pool(
            NonEmpty::new(worker_endpoint(
                commands,
                Waker::noop().clone(),
                thread,
                blocking_worker(Shutdown::default()),
            )),
            Shutdown::default(),
            Vec::new(),
            None,
            std::sync::Arc::new(SharedPool::new(Box::new(QueuePool(std::sync::Arc::clone(&jobs))))),
        );
        let join = core.spawn_remote(None, |_| async { 9 }, TaskIdentity::from_location(std::panic::Location::caller()));
        (join, jobs.next().unwrap())
    }
    thread_local! {
        static EXTERNAL_OWNER: ExternalOwner = const { ExternalOwner };
    }

    struct ExternalOwner;

    impl Drop for ExternalOwner {
        fn drop(&mut self) {
            assert!(LocalWorker::try_with_driver_host(|_| ()).is_none());
        }
    }

    #[test]
    fn external_lookup_does_not_access_destroyed_worker_slot() {
        std::thread::spawn(|| {
            EXTERNAL_OWNER.with(|_| {});
            LocalWorker::with_scheduler(|_| ());
        })
        .join()
        .unwrap();
    }
}
