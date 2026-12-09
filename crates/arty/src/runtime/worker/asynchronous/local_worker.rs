// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::Cell;
use std::rc::Rc;

use arty_executor::{PanicAction, Shutdown as ExecutorShutdown, ShutdownCause, TaskPanicPayload, TaskSet};
use seismograph_runtime::TaskIdentity;
use thread_aware::Thread;

use crate::io::RuntimeDriverHost;
use crate::runtime::dispatch::{DispatcherClient, WorkerRef};
use crate::runtime::hook::{self, ErasedHookFn, HookRegistration, LocalHooks, TaskObservers, TaskPanic, TaskSpawn, WorkerRun};
use crate::runtime::worker::{AttachedWorker, ThreadContext};
use crate::task::Context;
use crate::task::handle::{JoinHandle, JoinHandlePool};
use crate::task::preparation::{DeferredTaskFactory, SpawnOptions};

/// Asynchronous worker state stored inside [`ThreadContext`].
#[derive(Debug)]
pub(crate) struct LocalWorker {
    scheduler: Option<SchedulerContext>,
    driver_host: Option<RuntimeDriverHost>,
    /// The monitoring worker. `install_scheduler` sets it after the thread attached.
    monitoring: Option<seismograph_runtime::Runtime>,
}

impl LocalWorker {
    const fn new() -> Self {
        Self {
            scheduler: None,
            driver_host: None,
            monitoring: None,
        }
    }

    pub(crate) fn scheduler(&self) -> Option<&SchedulerContext> {
        self.scheduler.as_ref()
    }

    pub(crate) fn attach() {
        ThreadContext::attach_worker(AttachedWorker::Async(Self::new()));
    }

    /// Ends the attachment of the current thread, so that it can attach again later.
    ///
    /// The worker must already have cleared its scheduler and uninstalled its I/O driver host.
    /// Dropping the monitoring worker marks it stopped.
    pub(crate) fn detach() {
        let detached = ThreadContext::take_worker();
        if let Some(AttachedWorker::Async(local)) = detached {
            debug_assert!(
                local.scheduler.is_none() && local.driver_host.is_none(),
                "a detaching worker releases its scheduler and I/O driver host first"
            );
            drop(local);
        }
        ThreadContext::detach_flag();
    }

    /// Removes what an attach that failed part way installed on this thread, then detaches it.
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "December 1 campaign: this mutation exceeded the test timeout")]
    pub(crate) fn abandon() {
        let detached = ThreadContext::take_worker();
        drop(detached);
        ThreadContext::detach_flag();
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
            thread: context.thread().clone(),
            context,
            tasks,
            executor_shutdown,
            results,
            spawn_hooks: LocalHooks::new(),
            panic_hooks: LocalHooks::new(),
            run_hooks: LocalHooks::new(),
            run_hooks_changed,
        };
        Self::with_current_mut(|current| {
            let current = current.expect("task worker startup attaches its local worker before installing the scheduler");
            assert!(
                current.scheduler.is_none() && current.driver_host.is_none(),
                "a scheduler is already installed on this task worker"
            );
            current.monitoring = Some(monitoring);
            current.scheduler = Some(scheduler);
            current.driver_host = Some(driver_host);
        });
        for hook in hook_registrations {
            Self::install_hook(hook, None);
        }
    }

    pub(crate) fn is_current() -> bool {
        ThreadContext::is_async_worker()
            && ThreadContext::try_with(|ctx| matches!(ctx.worker().borrow().as_ref(), Some(AttachedWorker::Async(_)))).unwrap_or(false)
    }

    pub(crate) fn current_thread() -> Option<Thread> {
        if !ThreadContext::is_async_worker() {
            return None;
        }
        Self::with_scheduler(|current| current.map(|current| current.thread().clone()))
    }

    pub(crate) fn current_task() -> Option<TaskIdentity> {
        if !ThreadContext::is_async_worker() {
            return None;
        }
        Self::with_scheduler(|current| current.and_then(|current| current.tasks().current()))
    }

    pub(crate) fn with_monitoring<R>(run: impl FnOnce(Option<&seismograph_runtime::Runtime>) -> R) -> R {
        Self::with_current(|current| run(current.and_then(|current| current.monitoring.as_ref())))
    }

    pub(crate) fn with_scheduler<R>(f: impl FnOnce(Option<&SchedulerContext>) -> R) -> R {
        Self::with_current(|current| f(current.and_then(|current| current.scheduler.as_ref())))
    }

    pub(crate) fn begin_executor_shutdown(dispatcher: &DispatcherClient, cause: ShutdownCause) {
        let shutdown = Self::with_scheduler(|current| {
            let current = current?;
            dispatcher.owns(current.thread()).then(|| current.executor_shutdown.clone())
        });
        if let Some(shutdown) = shutdown {
            shutdown.trigger(cause);
        }
    }

    pub(crate) fn on_panic(panic: TaskPanicPayload) -> (PanicAction, TaskPanicPayload) {
        let Some((dispatcher, hooks)) = Self::with_scheduler(|current| {
            let current = current?;
            Some((current.context.dispatcher().clone(), current.panic_hooks.snapshot()))
        }) else {
            return TaskPanic::new(panic).into_parts();
        };
        let mut event = TaskPanic::new(panic);
        if let Some(hooks) = hooks
            && let Err(error) = hooks.iter().try_for_each(|hook| hook.execute(&mut event))
        {
            // The runtime stops with the error, whatever response the hooks selected.
            _ = dispatcher.core().fail(error.into_runtime_error());
        }
        event.into_parts()
    }

    pub(crate) fn install_hook(hook: HookRegistration, source: Option<&Thread>) {
        Self::with_scheduler(|current| {
            let current = current.expect("a running worker retains its scheduler while processing hook registration");
            match hook {
                HookRegistration::TaskSpawn(hook) => current.spawn_hooks.install(hook, source, &current.thread),
                HookRegistration::TaskPanic(hook) => current.panic_hooks.install(hook, source, &current.thread),
                HookRegistration::WorkerRun(hook) => {
                    current.run_hooks.install(hook, source, &current.thread);
                    current.run_hooks_changed.set(true);
                }
            }
        });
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
            current.run_hooks.snapshot()
        });
        if let Some(hooks) = hooks {
            wrap_run(&hooks, thread, drive)
        } else {
            drive();
            Ok(())
        }
    }

    pub(crate) fn clear_scheduler() {
        let scheduler = Self::with_current_mut(|current| current.and_then(|current| current.scheduler.take()));
        drop(scheduler);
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
        only_on_worker(ThreadContext::is_async_worker(), || {
            Self::with_current(|current| current.and_then(|current| current.driver_host.as_ref().map(f)))
        })
    }

    #[cfg(test)]
    pub(crate) fn has_scheduler_context() -> bool {
        Self::with_scheduler(|current| current.is_some())
    }

    fn with_current<R>(f: impl FnOnce(Option<&Self>) -> R) -> R {
        let mut f = Some(f);
        ThreadContext::try_with(|ctx| {
            let worker = ctx.worker().borrow();
            let local = match worker.as_ref() {
                Some(AttachedWorker::Async(local)) => Some(local),
                Some(AttachedWorker::Blocking(_)) | None => None,
            };
            f.take().expect("the local-worker callback is invoked exactly once")(local)
        })
        .unwrap_or_else(|_| f.take().expect("the local-worker callback is invoked exactly once")(None))
    }

    // A `Worker` in thread-local storage can detach after thread exit destroyed
    // this storage. The callback then receives `None`.
    fn with_current_mut<R>(f: impl FnOnce(Option<&mut Self>) -> R) -> R {
        let mut f = Some(f);
        ThreadContext::try_with(|ctx| {
            let mut worker = ctx.worker().borrow_mut();
            let local = match worker.as_mut() {
                Some(AttachedWorker::Async(local)) => Some(local),
                Some(AttachedWorker::Blocking(_)) | None => None,
            };
            f.take().expect("the local-worker callback is invoked exactly once")(local)
        })
        .unwrap_or_else(|_| f.take().expect("the local-worker callback is invoked exactly once")(None))
    }
}

/// Runs a cloned `TaskSpawn` hook snapshot until one of the hooks returns an error.
pub(crate) fn execute_spawn_hook_snapshot(
    hooks: &[Rc<ErasedHookFn<TaskSpawn>>],
    origin: Option<Thread>,
    identity: TaskIdentity,
) -> Result<Option<TaskObservers>, hook::Error> {
    let mut event = TaskSpawn::new(origin, identity);
    for hook in hooks {
        hook.execute(&mut event)?;
    }
    Ok(event.into_observers())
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
fn wrap_run(hooks: &[Rc<ErasedHookFn<WorkerRun<'static>>>], thread: &Thread, drive: &mut dyn FnMut()) -> Result<(), hook::Error> {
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
    thread: Thread,
    context: Context,
    tasks: TaskSet,
    executor_shutdown: ExecutorShutdown,
    results: JoinHandlePool,
    spawn_hooks: LocalHooks<TaskSpawn>,
    panic_hooks: LocalHooks<TaskPanic>,
    run_hooks: LocalHooks<WorkerRun<'static>>,
    // Shared with the worker loop, which checks it in each cycle.
    run_hooks_changed: Rc<Cell<bool>>,
}

impl SchedulerContext {
    pub(crate) const fn thread(&self) -> &Thread {
        &self.thread
    }

    /// Returns the endpoint of this worker. It identifies one attachment of the thread.
    pub(crate) fn worker(&self) -> &WorkerRef {
        self.context.scheduler().worker()
    }

    pub(crate) const fn tasks(&self) -> &TaskSet {
        &self.tasks
    }

    pub(crate) const fn spawn_hooks(&self) -> &LocalHooks<TaskSpawn> {
        &self.spawn_hooks
    }

    pub(crate) fn spawn<FF, F>(&self, future_factory: FF, options: SpawnOptions) -> JoinHandle<F::Output>
    where
        FF: FnOnce(Context) -> F + Send + 'static,
        F: Future + 'static,
        F::Output: Send + 'static,
    {
        if !self.spawn_hooks.is_empty() {
            return self.spawn_observed(future_factory, options);
        }

        let (handle, result_tx) = self.results.handle();
        let inner = DeferredTaskFactory::new(future_factory, self.context.clone());
        options.register(&self.thread, &self.tasks, inner, result_tx);
        handle
    }

    #[cold]
    fn spawn_observed<FF, F>(&self, future_factory: FF, options: SpawnOptions) -> JoinHandle<F::Output>
    where
        FF: FnOnce(Context) -> F + Send + 'static,
        F: Future + 'static,
        F::Output: Send + 'static,
    {
        let mut event = TaskSpawn::new(Some(self.thread.clone()), options.identity());
        if let Err(error) = self.spawn_hooks.execute(&mut event) {
            // The runtime stops with the error of the hook, and the task does not start.
            return JoinHandle::shutdown(self.context.dispatcher().core().fail(error.into_runtime_error()));
        }
        let observers = event.into_observers();
        let (handle, result_tx) = self.results.handle();
        let inner = DeferredTaskFactory::new(future_factory, self.context.clone());
        options.observed_by(observers).register(&self.thread, &self.tasks, inner, result_tx);
        handle
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
// Public tasks cannot install partial TLS registrations or inspect local queue routing.
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::task::{Poll, Waker};

    use nonempty::NonEmpty;
    use performables::arc::Arc;
    use thread_aware::{ThreadAware, ThreadBuilder};
    use tick::runtime::InactiveClock;

    use super::*;
    use crate::runtime::dispatch::{DispatcherCore, WorkerEndpoint};
    use crate::runtime::hook::{HookFn, registration};
    use crate::runtime::shutdown::Shutdown;
    use crate::runtime::testing::{JobQueue, QueuePool, blocking_worker, worker_endpoint};
    use crate::runtime::thread::{RemoteTask, SharedPool};
    use crate::runtime::worker::WorkerExecutor;

    fn monitoring_worker() -> seismograph_runtime::Runtime {
        seismograph_runtime::Runtime::builder("").build()
    }

    fn on_spawn(identity: TaskIdentity) -> Result<Option<TaskObservers>, hook::Error> {
        let Some((origin, hooks)) = LocalWorker::with_scheduler(|current| {
            let current = current?;
            let hooks = current.spawn_hooks.snapshot()?;
            Some((current.thread.clone(), hooks))
        }) else {
            return Ok(None);
        };
        execute_spawn_hook_snapshot(&hooks, Some(origin), identity)
    }

    #[derive(Clone)]
    struct ReentrantSpawnProbe {
        relocation_saw_no_observers: Arc<AtomicBool>,
        callbacks: Arc<AtomicUsize>,
    }

    impl ThreadAware for ReentrantSpawnProbe {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {
            self.relocation_saw_no_observers.store(
                on_spawn(TaskIdentity::from_location(std::panic::Location::caller()))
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
        assert!(
            on_spawn(TaskIdentity::from_location(std::panic::Location::caller()))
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
            let executor = WorkerExecutor::builder().build();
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
            let _task = core.spawn_at_worker_relocating(&destination_worker, |_| async {}, identity());
            let queued = destination_rx.spawn_receiver().try_recv().is_ok();
            // A task for the current worker also goes through its queue.
            let _task = core.spawn_at_worker_relocating(&source_worker, |_| async {}, identity());
            let queued_to_current_worker = source_rx.spawn_receiver().try_recv().is_ok();
            // A placed task goes to the thread pool, not to a queue.
            let _task = core.place_relocating(|_| async {}, identity());
            let placed_in_the_pool = source_rx.spawn_receiver().try_recv().is_err() && destination_rx.spawn_receiver().try_recv().is_err();

            LocalWorker::clear_scheduler();
            let (scheduler_cleared, retained_scheduler) = LocalWorker::with_current_mut(|current| {
                let current = current.expect("the test worker remains attached until thread teardown");
                let cleared = current.scheduler.is_none();
                (cleared, current.scheduler.take())
            });
            if !scheduler_cleared {
                std::mem::forget(retained_scheduler);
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
            let executor = WorkerExecutor::builder().build();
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
                on_spawn(TaskIdentity::from_location(std::panic::Location::caller()))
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
                on_spawn(TaskIdentity::from_location(std::panic::Location::caller()))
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
            let mut executor = WorkerExecutor::builder().build();
            let (driver_host, _driver_waker) = RuntimeDriverHost::new(&io_runtime, dispatcher, &thread, Waker::noop().clone());
            LocalWorker::install(
                monitoring_worker(),
                context.clone(),
                executor.tasks(),
                executor.shutdown(),
                driver_host,
                Vec::new(),
            );

            let mut join = std::pin::pin!(core.place_relocating(|_| async { 42 }, identity()));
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
            let mut rejected = std::pin::pin!(core.place_relocating(|_| async { 11 }, identity()));
            let rejected_after_shutdown = matches!(
                rejected.as_mut().poll(&mut std::task::Context::from_waker(Waker::noop())),
                Poll::Ready(Err(error)) if error.is_shutdown()
            );
            let rejection_not_submitted = jobs.next().is_none();
            LocalWorker::clear_scheduler();
            let (scheduler_cleared, retained_scheduler) = LocalWorker::with_current_mut(|current| {
                let current = current.expect("the test worker remains attached until thread teardown");
                let cleared = current.scheduler.is_none();
                (cleared, current.scheduler.take())
            });
            drop(retained_scheduler);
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
        let join = core.place(
            |_| async { 9 },
            0,
            TaskIdentity::from_location(std::panic::Location::caller()),
            false,
        );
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
