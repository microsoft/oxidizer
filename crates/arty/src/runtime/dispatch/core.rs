// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared worker routing and shutdown state.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc as StdArc, Condvar, Mutex, OnceLock};
use std::task::Waker;
use std::thread::ThreadId;

use arc_swap::ArcSwap;
use arty_executor::{ShutdownCause, ShutdownError};
use foldhash::HashMap;
#[cfg(test)]
use nonempty::NonEmpty;
use performables::arc::Arc;
use seismograph_runtime::TaskIdentity;
use seismograph_runtime::asynchronous::Task as MonitoredTask;
use thread_aware::{Owner, Thread, ThreadAware, ThreadBuilder};

use crate::runtime::hook::{self, HookRegistration, RetainedHooks, TaskObservers, TaskSpawn};
use crate::runtime::monitoring::Monitoring;
use crate::runtime::shutdown::{Shutdown, ShutdownState};
use crate::runtime::thread::{RemoteTask, SharedPool, WorkerServices};
use crate::runtime::worker::ThreadContext;
use crate::runtime::worker::asynchronous::{CommandSender, LocalWorker, QueuedFactory, QueuedIoAccess, SpawnCommand, SystemCommand};
use crate::runtime::worker::blocking::Worker;
use crate::runtime::{Error, Workers};
use crate::task::Context;
use crate::task::handle::{JoinHandle, JoinHandlePool};
use crate::task::preparation::{
    RemoteFutureFactory, SpawnOptions, prepare_remote, prepare_remote_fallback, prepare_remote_in, prepare_remote_relocating,
    prepare_remote_relocating_fallback, prepare_remote_relocating_in,
};

#[derive(Debug)]
pub(crate) struct WorkerEndpoint {
    pub(crate) commands: CommandSender,
    pub(crate) waker: Waker,
    pub(crate) thread: Thread,
    pub(crate) blocking_worker: Arc<Worker>,
}

impl WorkerEndpoint {
    pub(crate) const fn new(commands: CommandSender, waker: Waker, thread: Thread, blocking_worker: Arc<Worker>) -> Self {
        Self {
            commands,
            waker,
            thread,
            blocking_worker,
        }
    }
}

/// One attached async worker, resolved once and then used without another lookup.
pub(crate) type WorkerRef = Arc<WorkerEndpoint>;

/// The threads of the attached workers, in attach order.
#[derive(Debug, Default)]
struct WorkerThreads(StdArc<[Thread]>);

#[derive(Debug, Default)]
struct Registry {
    attached: Vec<WorkerRef>,
    /// Every hook in registration order, for workers that attach later. The
    /// records are shared, so that reading them under the lock runs no hook code.
    hooks: Vec<StdArc<Mutex<HookRegistration>>>,
    closed: bool,
}

struct ObservedSubmission {
    identity: TaskIdentity,
    future_size: usize,
    capture_parent: bool,
    task: Option<MonitoredTask>,
    has_hooks: bool,
}

/// Directs commands to specific workers.
///
/// The dispatcher knows every attached worker and how to reach it, and gives the
/// tasks that the runtime places to the thread pool. `Runtime` and task contexts
/// send commands to workers through it, as function calls that it delivers through
/// message channels. Threads attach and detach at run time, so readers use an
/// immutable snapshot that writers replace.
#[derive(derive_more::Debug)]
pub(crate) struct DispatcherCore {
    // Completion senders can publish the cause before dispatcher coordination.
    // This separate flag elects the one worker broadcaster.
    shutdown_signaled: AtomicBool,

    owner: Owner,
    thread_builder: ThreadBuilder,

    registry: Mutex<Registry>,
    // Hot paths read these without a lock.
    #[debug(ignore)]
    threads: ArcSwap<WorkerThreads>,
    #[debug(ignore)]
    attached: ArcSwap<HashMap<ThreadId, WorkerRef>>,

    retained_hooks: RetainedHooks,

    /// Decides which worker runs each task that the runtime places.
    pool: StdArc<SharedPool>,

    remote_results: JoinHandlePool,
    monitoring: Monitoring,

    /// Blocking worker for submissions without an async worker.
    runtime_blocking: Arc<Worker>,
    #[debug(ignore)]
    services: Option<Mutex<WorkerServices>>,

    /// Number of threads inside `Worker::run` or `Registry::attach_worker`.
    driving: Mutex<usize>,
    idle: Condvar,
    /// The first failure of Arty code on a thread that drove a worker, or of a hook callback.
    failure: OnceLock<ShutdownError>,
}

impl DispatcherCore {
    /// Creates a dispatcher whose given endpoints are attached, without a thread pool.
    /// Used by tests that drive workers directly.
    #[cfg(test)]
    pub(crate) fn new(
        worker_endpoints: NonEmpty<WorkerEndpoint>,
        shutdown: Shutdown,
        hook_registrations: Vec<HookRegistration>,
        monitoring: Option<Monitoring>,
    ) -> Arc<Self> {
        Self::with_pool(
            worker_endpoints,
            shutdown,
            hook_registrations,
            monitoring,
            StdArc::new(SharedPool::released()),
        )
    }

    /// Creates a dispatcher whose given endpoints are attached, with the thread pool `pool`.
    #[cfg(test)]
    pub(crate) fn with_pool(
        worker_endpoints: NonEmpty<WorkerEndpoint>,
        shutdown: Shutdown,
        hook_registrations: Vec<HookRegistration>,
        monitoring: Option<Monitoring>,
        pool: StdArc<SharedPool>,
    ) -> Arc<Self> {
        let owner = worker_endpoints.first().thread.owner().clone();
        assert!(
            worker_endpoints.iter().all(|endpoint| endpoint.thread.owner() == &owner),
            "each runtime worker must have the same runtime owner"
        );
        let runtime_blocking = Arc::clone(&worker_endpoints.first().blocking_worker);
        let core = Self::with_owner(
            owner,
            ThreadBuilder::default(),
            shutdown,
            hook_registrations,
            monitoring,
            runtime_blocking,
            None,
            pool,
        );
        {
            let mut registry = core.lock_registry();
            for endpoint in worker_endpoints {
                registry.attached.push(Arc::new(endpoint));
            }
            core.publish(&registry);
        }
        assert_eq!(
            core.attached.load().len(),
            core.lock_registry().attached.len(),
            "each runtime worker must have a distinct thread ID"
        );
        core
    }

    /// Creates a dispatcher without workers. Threads attach through `Registry::attach_worker`.
    pub(crate) fn empty(
        thread_builder: ThreadBuilder,
        shutdown: Shutdown,
        hook_registrations: Vec<HookRegistration>,
        monitoring: Option<Monitoring>,
        runtime_blocking: Arc<Worker>,
        services: WorkerServices,
        pool: StdArc<SharedPool>,
    ) -> Arc<Self> {
        let owner = thread_builder.build(std::thread::current().id()).owner().clone();
        Self::with_owner(
            owner,
            thread_builder,
            shutdown,
            hook_registrations,
            monitoring,
            runtime_blocking,
            Some(Mutex::new(services)),
            pool,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the dispatcher wires the independently owned parts of a runtime"
    )]
    fn with_owner(
        owner: Owner,
        thread_builder: ThreadBuilder,
        shutdown: Shutdown,
        hook_registrations: Vec<HookRegistration>,
        monitoring: Option<Monitoring>,
        runtime_blocking: Arc<Worker>,
        services: Option<Mutex<WorkerServices>>,
        pool: StdArc<SharedPool>,
    ) -> Arc<Self> {
        Arc::new(Self {
            shutdown_signaled: AtomicBool::new(false),
            owner,
            thread_builder,
            registry: Mutex::new(Registry {
                hooks: hook_registrations
                    .iter()
                    .cloned()
                    .map(|hook| StdArc::new(Mutex::new(hook)))
                    .collect(),
                ..Registry::default()
            }),
            threads: ArcSwap::from_pointee(WorkerThreads::default()),
            attached: ArcSwap::from_pointee(HashMap::default()),
            retained_hooks: RetainedHooks::new(hook_registrations),
            pool,
            remote_results: JoinHandlePool::new(shutdown),
            monitoring: monitoring.unwrap_or_else(Monitoring::disabled),
            runtime_blocking,
            services,
            // #[gamma::skip(literal.int_increment, tag = "timeout", reason = "December 1 campaign: this mutation exceeded the test timeout")]
            driving: Mutex::new(0),
            idle: Condvar::new(),
            failure: OnceLock::new(),
        })
    }

    fn lock_registry(&self) -> std::sync::MutexGuard<'_, Registry> {
        // Registry updates never run user code while they hold the lock.
        self.registry.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Replaces the lists that hot paths read. The caller holds the registry lock.
    fn publish(&self, registry: &Registry) {
        let threads = registry.attached.iter().map(|endpoint| endpoint.thread.clone()).collect();
        self.threads.store(StdArc::new(WorkerThreads(threads)));
        let attached = registry
            .attached
            .iter()
            .map(|endpoint| (endpoint.thread.id(), Arc::clone(endpoint)))
            .collect();
        self.attached.store(StdArc::new(attached));
    }

    pub(crate) fn thread_builder(&self) -> &ThreadBuilder {
        &self.thread_builder
    }

    pub(crate) fn with_services<R>(&self, f: impl FnOnce(&mut WorkerServices) -> R) -> R {
        let services = self
            .services
            .as_ref()
            .expect("only runtimes that a builder created attach threads or release a blocking pool, and those have services");
        f(&mut services.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    /// Registers an attached worker and returns every hook that it must install, in order.
    ///
    /// Fails after shutdown started, so that no worker attaches after the shutdown broadcast.
    /// Shutdown starts before it closes the registry and takes the workers to notify.
    pub(crate) fn register(&self, endpoint: &WorkerRef) -> Result<Vec<HookRegistration>, Error> {
        let hooks = {
            let mut registry = self.lock_registry();
            if matches!(self.shutdown().state(), ShutdownState::Started) {
                return Err(self.runtime_shutting_down_error());
            }
            registry.attached.push(Arc::clone(endpoint));
            self.publish(&registry);
            registry.hooks.clone()
        };
        // Hook data can run application code when it is cloned, so clone outside the lock.
        Ok(hooks
            .iter()
            .map(|hook| hook.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone())
            .collect())
    }

    /// Removes a detaching worker. Later lookups no longer find it.
    pub(crate) fn unregister(&self, endpoint: &WorkerRef) {
        let mut registry = self.lock_registry();
        let Some(position) = registry.attached.iter().position(|attached| Arc::ptr_eq(attached, endpoint)) else {
            return;
        };
        registry.attached.remove(position);
        self.publish(&registry);
    }

    pub(crate) fn enter_driving(&self) {
        let mut driving = self.driving.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // #[gamma::skip(literal.int_increment, tag = "timeout", reason = "December 1 campaign: this mutation exceeded the test timeout")]
        *driving = driving.checked_add(1).expect("fewer threads than usize::MAX drive workers");
    }

    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "December 1 campaign: this mutation exceeded the test timeout")]
    pub(crate) fn exit_driving(&self) {
        let mut driving = self.driving.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // #[gamma::skip(stmt.delete_assign, literal.int_decrement, literal.int_increment, tag = "timeout", reason = "December 1 campaign: this mutation exceeded the test timeout")]
        *driving = driving.checked_sub(1).expect("each thread that stops driving started driving");
        // #[gamma::skip(cond.always_false, cond.negate, relational.eq_to_ne, literal.int_increment, tag = "timeout", reason = "December 1 campaign: this mutation exceeded the test timeout")]
        // #[gamma::skip(cond.always_true, reason = "An extra notification is harmless, because a waiting thread checks the count again.")]
        if *driving == 0 {
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "December 1 campaign: this mutation exceeded the test timeout")]
            self.idle.notify_all();
        }
    }

    /// Records `error` as a failure of the runtime, and starts shutdown with it.
    ///
    /// Shutdown reports the first failure even when another cause started shutdown first.
    pub(crate) fn fail(&self, error: Error) -> ShutdownCause {
        let error = ShutdownError::new(error);
        _ = self.failure.set(error.clone());
        self.stop_inner(error.into())
    }

    /// Returns the first failure that [`fail`](Self::fail) recorded.
    pub(crate) fn failure(&self) -> Option<ShutdownError> {
        self.failure.get().cloned()
    }

    /// Waits until no thread drives a worker of this runtime.
    // #[gamma::skip(fn_value.unit, reason = "Without the wait, stop can return before a thread leaves run or attach; no test can observe that order without timing.")]
    pub(crate) fn wait_until_idle(&self) {
        let mut driving = self.driving.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // #[gamma::skip(relational.gt_to_lt, literal.int_increment, reason = "Without the wait, stop can return before a thread leaves run or attach; no test can observe that order without timing.")]
        // #[gamma::skip(relational.gt_to_ge, cond.negate, tag = "timeout", reason = "December 1 campaign: this mutation exceeded the test timeout")]
        while *driving > 0 {
            // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "December 1 campaign: this mutation exceeded the test timeout")]
            driving = self.idle.wait(driving).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// Releases the blocking pool after shutdown started.
    ///
    /// Joins the threads of a built-in pool, or drops a third-party pool.
    pub(crate) fn shutdown_blocking(&self) {
        let setup = self.with_services(|services| services.blocking.clone());
        // Releasing can run application code and wait for threads, so it runs outside the lock.
        setup.release();
    }

    pub(crate) fn monitoring(&self) -> &seismograph_runtime::Runtime {
        self.monitoring.runtime()
    }

    pub(crate) fn finish_monitoring(&self) {
        self.monitoring.finish();
    }

    pub(crate) fn stop_inner(&self, cause: ShutdownCause) -> ShutdownCause {
        self.shutdown().begin(cause);
        self.monitoring().stopping();
        let cause = self.shutdown().cause().unwrap_or_default();
        // Shutdown stores the cause independently. This atomic only elects the
        // broadcaster. Observing `true` does not mean notification is complete.
        if self.shutdown_signaled.swap(true, Ordering::AcqRel) {
            return cause;
        }

        // Close the registry first, so that every worker either receives the
        // broadcast or fails to attach.
        let endpoints: Vec<WorkerRef> = {
            let mut registry = self.lock_registry();
            registry.closed = true;
            registry.attached.iter().map(Arc::clone).collect()
        };
        for endpoint in &endpoints {
            // A closed channel means that the worker no longer accepts commands.
            _ = endpoint.commands.system_sender().send(SystemCommand::Shutdown);
            endpoint.waker.wake_by_ref();
        }
        cause
    }

    pub(crate) fn release_retained_hooks(&self) {
        let hooks = self.retained_hooks.clear();
        let log = std::mem::take(&mut self.lock_registry().hooks);
        // Hook data can hold a Context or register hooks from its destructor.
        // Runtime shutdown calls this only after every driven worker has stopped.
        drop(hooks);
        drop(log);
    }

    /// Returns the thread pool, which decides where placed tasks run.
    pub(crate) const fn pool(&self) -> &StdArc<SharedPool> {
        &self.pool
    }

    /// Gives a task to the thread pool, which decides which worker runs it.
    pub(crate) fn place<FF, F>(
        &self,
        future_factory: FF,
        future_size: usize,
        identity: TaskIdentity,
        capture_parent: bool,
    ) -> JoinHandle<F::Output>
    where
        FF: FnOnce(Context) -> F + Send + 'static,
        F: Future + 'static,
        F::Output: Send + 'static,
    {
        if let Some(join_handle) = JoinHandle::try_from_shutdown(self.shutdown()) {
            drop(future_factory);
            return join_handle;
        }
        let task = self.monitoring().async_task(identity);
        let has_hooks = self.retained_hooks.has_task_spawn();
        if task.is_none() && !has_hooks {
            // The queue of the thread pool is not visible, so the task counts as queued from now on.
            let (future_factory, join_handle) =
                prepare_remote(&self.remote_results, future_factory, SpawnOptions::from_parts(identity, None, None));
            self.submit(future_factory);
            return join_handle;
        }
        self.place_observed(
            future_factory,
            ObservedSubmission {
                identity,
                future_size,
                capture_parent,
                task,
                has_hooks,
            },
        )
    }

    #[cold]
    fn place_observed<FF, F>(&self, future_factory: FF, observed: ObservedSubmission) -> JoinHandle<F::Output>
    where
        FF: FnOnce(Context) -> F + Send + 'static,
        F: Future + 'static,
        F::Output: Send + 'static,
    {
        let mut future_factory = Some(future_factory);
        let mut observed = Some(observed);
        let prepared = ThreadContext::try_with(|ctx| {
            let observed = observed.take().expect("try_with invokes its callback once");
            let options = self.build_remote_options_in(ctx, observed)?;
            let factory = future_factory.take().expect("try_with invokes its callback once");
            Ok(prepare_remote_in(ctx.factories(), &self.remote_results, factory, options))
        });
        let (future_factory, join_handle) = match prepared {
            Ok(Ok(prepared)) => prepared,
            Ok(Err(error)) => return self.reject_after_hook_failure(error),
            Err(_) => {
                let observed = observed.take().expect("unavailable TLS did not invoke the callback");
                let options = match self.build_remote_options_without_context(observed) {
                    Ok(options) => options,
                    Err(error) => return self.reject_after_hook_failure(error),
                };
                let factory = future_factory.take().expect("unavailable TLS did not invoke the callback");
                prepare_remote_fallback(&self.remote_results, factory, options)
            }
        };
        self.submit(future_factory);
        join_handle
    }

    /// Gives a task to the thread pool, and relocates its result from the worker that runs it.
    pub(crate) fn place_relocating<FF, F>(&self, future_factory: FF, identity: TaskIdentity) -> JoinHandle<F::Output>
    where
        FF: FnOnce(Context) -> F + Send + 'static,
        F: Future + 'static,
        F::Output: ThreadAware + 'static,
    {
        if let Some(join_handle) = JoinHandle::try_from_shutdown(self.shutdown()) {
            drop(future_factory);
            return join_handle;
        }
        let task = self.monitoring().async_task(identity);
        let has_hooks = self.retained_hooks.has_task_spawn();
        let (future_factory, join_handle) = if task.is_none() && !has_hooks {
            // The queue of the thread pool is not visible, so the task counts as queued from now on.
            prepare_remote_relocating(&self.remote_results, future_factory, SpawnOptions::from_parts(identity, None, None))
        } else {
            match self.prepare_relocating_observed(
                future_factory,
                ObservedSubmission {
                    identity,
                    future_size: size_of::<F>(),
                    capture_parent: true,
                    task,
                    has_hooks,
                },
            ) {
                Ok(prepared) => prepared,
                Err(error) => return self.reject_after_hook_failure(error),
            }
        };
        self.submit(future_factory);
        join_handle
    }

    fn submit(&self, future_factory: RemoteFutureFactory) {
        let job = RemoteTask::new(QueuedFactory::new(future_factory), self.owner.clone());
        // A pool that the runtime released drops the job, which cancels the task.
        self.pool.submit_remote(job);
    }

    pub(crate) fn spawn_at_worker_relocating<FF, F>(
        &self,
        worker: &WorkerRef,
        future_factory: FF,
        identity: TaskIdentity,
    ) -> JoinHandle<F::Output>
    where
        FF: FnOnce(Context) -> F + Send + 'static,
        F: Future + 'static,
        F::Output: ThreadAware + 'static,
    {
        if let Some(join_handle) = JoinHandle::try_from_shutdown(self.shutdown()) {
            drop(future_factory);
            return join_handle;
        }
        let task = self.monitoring().async_task(identity);
        let has_hooks = self.retained_hooks.has_task_spawn();
        let (future_factory, join_handle) = if task.is_none() && !has_hooks {
            prepare_remote_relocating(&self.remote_results, future_factory, SpawnOptions::from_parts(identity, None, None))
        } else {
            match self.prepare_relocating_observed(
                future_factory,
                ObservedSubmission {
                    identity,
                    future_size: size_of::<F>(),
                    capture_parent: true,
                    task,
                    has_hooks,
                },
            ) {
                Ok(prepared) => prepared,
                Err(error) => return self.reject_after_hook_failure(error),
            }
        };
        Self::send_prepared(worker, future_factory);
        join_handle
    }

    #[cold]
    fn prepare_relocating_observed<FF, F>(
        &self,
        future_factory: FF,
        observed: ObservedSubmission,
    ) -> Result<(RemoteFutureFactory, JoinHandle<F::Output>), hook::Error>
    where
        FF: FnOnce(Context) -> F + Send + 'static,
        F: Future + 'static,
        F::Output: ThreadAware + 'static,
    {
        let mut future_factory = Some(future_factory);
        let mut observed = Some(observed);
        ThreadContext::try_with(|ctx| {
            let observed = observed.take().expect("try_with invokes its callback once");
            let options = self.build_remote_options_in(ctx, observed)?;
            let factory = future_factory.take().expect("try_with invokes its callback once");
            Ok(prepare_remote_relocating_in(
                ctx.factories(),
                &self.remote_results,
                factory,
                options,
            ))
        })
        .unwrap_or_else(|_| {
            let observed = observed.take().expect("unavailable TLS did not invoke the callback");
            let options = self.build_remote_options_without_context(observed)?;
            let factory = future_factory.take().expect("unavailable TLS did not invoke the callback");
            Ok(prepare_remote_relocating_fallback(&self.remote_results, factory, options))
        })
    }

    /// Returns the attached worker that runs on `thread_id`.
    pub(crate) fn worker(&self, thread_id: ThreadId) -> Option<WorkerRef> {
        self.attached.load().get(&thread_id).cloned()
    }

    /// Calls `f` with the attached worker of this runtime that runs on `thread`.
    ///
    /// Unlike [`worker`](Self::worker), this does not change the reference count
    /// of the worker, which other threads also use.
    pub(crate) fn with_worker<R>(&self, thread: &Thread, f: impl FnOnce(Option<&WorkerRef>) -> R) -> R {
        if
        // #[gamma::skip(cond.always_false, tag = "timeout", reason = "A thread of another runtime then becomes a destination, and its task never runs here, so the test run hangs.")]
        !self.owns(thread) {
            return f(None);
        }
        f(self.attached.load().get(&thread.id()))
    }

    pub(crate) fn workers(&self) -> Workers {
        Workers::new(StdArc::clone(&self.threads.load().0))
    }

    pub(crate) fn owns(&self, thread: &Thread) -> bool {
        &self.owner == thread.owner()
    }

    pub(crate) fn access_io(&self, worker: &WorkerRef, access: Box<dyn FnOnce(&Context) + Send>) -> Result<(), Error> {
        if matches!(self.shutdown().state(), ShutdownState::Started) {
            return Err(self.runtime_shutting_down_error());
        }
        let send_result = worker.commands.system_sender().send(SystemCommand::AccessIo {
            access: QueuedIoAccess::new(access),
        });
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        worker.waker.wake_by_ref();
        send_result.map_err(|_error| self.runtime_shutting_down_error())
    }

    pub(crate) fn register_hook(&self, hook: HookRegistration) {
        if matches!(self.shutdown().state(), ShutdownState::Started) {
            return;
        }

        // Clone before taking the retention lock because application Clone code
        // can register another hook.
        let delivery = hook.clone();
        // Workers that attach later read the log. A retained hook keeps its
        // original, so the log needs a clone. Other hooks move into the log.
        let logged = if hook.is_retained() {
            let logged = hook.clone();
            // Retain the caller's original before a callback runs or a command can
            // reach another worker. retain_hook releases the lock before delivery.
            if !self.retain_hook(hook) {
                return;
            }
            logged
        } else {
            hook
        };
        let logged = StdArc::new(Mutex::new(logged));
        let hook = delivery;
        // Log the hook for workers that attach later, and take the workers that
        // attached earlier, in one step. Each worker receives the hook once.
        let endpoints: Vec<WorkerRef> = {
            let mut registry = self.lock_registry();
            if registry.closed {
                return;
            }
            registry.hooks.push(logged);
            registry.attached.iter().map(Arc::clone).collect()
        };
        let source = LocalWorker::current_thread().filter(|thread| self.owns(thread));
        let mut remote = endpoints
            .iter()
            .filter(|endpoint| source.as_ref().is_none_or(|source| source != &endpoint.thread))
            .peekable();
        if let Some(source) = &source {
            if remote.peek().is_none() {
                LocalWorker::install_hook(hook, Some(source));
                return;
            }
            LocalWorker::install_hook(hook.clone(), Some(source));
        }
        while let Some(endpoint) = remote.next() {
            // The prepared clone becomes the final worker's data. Earlier
            // workers receive clones, so application Clone runs once per worker.
            if remote.peek().is_none() {
                _ = endpoint.commands.system_sender().send(SystemCommand::RegisterHook {
                    hook,
                    source: source.clone(),
                });
                endpoint.waker.wake_by_ref();
                break;
            }
            _ = endpoint.commands.system_sender().send(SystemCommand::RegisterHook {
                hook: hook.clone(),
                source: source.clone(),
            });
            endpoint.waker.wake_by_ref();
        }
    }

    fn retain_hook(&self, hook: HookRegistration) -> bool {
        if matches!(self.shutdown().state(), ShutdownState::Started) {
            return false;
        }
        self.retained_hooks.push(hook)
    }

    fn runtime_shutting_down_error(&self) -> Error {
        Error::from_shutdown(self.shutdown()).unwrap_or_else(Error::runtime_shutting_down)
    }

    pub(crate) const fn shutdown(&self) -> &Shutdown {
        self.remote_results.shutdown()
    }

    /// Returns the blocking worker for submissions without an async worker.
    pub(crate) fn runtime_blocking_worker(&self) -> Arc<Worker> {
        Arc::clone(&self.runtime_blocking)
    }

    #[cfg(test)]
    pub(crate) fn spawn_on_worker<FF, F>(&self, worker: &WorkerRef, future_factory: FF, identity: TaskIdentity) -> JoinHandle<F::Output>
    where
        FF: FnOnce(Context) -> F + Send + 'static,
        F: Future + 'static,
        F::Output: Send + 'static,
    {
        if let Some(join_handle) = JoinHandle::try_from_shutdown(self.shutdown()) {
            drop(future_factory);
            return join_handle;
        }
        let mut future_factory = Some(future_factory);
        ThreadContext::try_with(|ctx| {
            let factory = future_factory.take().expect("try_with invokes its callback once");
            self.spawn_on_worker_in(ctx, worker, factory, identity)
        })
        .unwrap_or_else(|_| {
            let factory = future_factory.take().expect("unavailable TLS did not invoke the callback");
            self.spawn_on_worker_without_context(worker, factory, identity)
        })
    }

    pub(crate) fn spawn_on_worker_in<FF, F>(
        &self,
        ctx: &ThreadContext,
        worker: &WorkerRef,
        future_factory: FF,
        identity: TaskIdentity,
    ) -> JoinHandle<F::Output>
    where
        FF: FnOnce(Context) -> F + Send + 'static,
        F: Future + 'static,
        F::Output: Send + 'static,
    {
        let task = self.monitoring().async_task(identity);
        let has_hooks = self.retained_hooks.has_task_spawn();
        let options = if task.is_none() && !has_hooks {
            SpawnOptions::from_parts(identity, None, None)
        } else {
            match self.build_remote_options_in(
                ctx,
                ObservedSubmission {
                    identity,
                    future_size: size_of::<F>(),
                    capture_parent: true,
                    task,
                    has_hooks,
                },
            ) {
                Ok(options) => options,
                Err(error) => {
                    drop(future_factory);
                    return self.reject_after_hook_failure(error);
                }
            }
        };
        let (future_factory, join_handle) = prepare_remote_in(ctx.factories(), &self.remote_results, future_factory, options);
        Self::send_prepared(worker, future_factory);
        join_handle
    }

    #[cold]
    pub(crate) fn spawn_on_worker_without_context<FF, F>(
        &self,
        worker: &WorkerRef,
        future_factory: FF,
        identity: TaskIdentity,
    ) -> JoinHandle<F::Output>
    where
        FF: FnOnce(Context) -> F + Send + 'static,
        F: Future + 'static,
        F::Output: Send + 'static,
    {
        let task = self.monitoring().async_task(identity);
        let has_hooks = self.retained_hooks.has_task_spawn();
        let options = if task.is_none() && !has_hooks {
            SpawnOptions::from_parts(identity, None, None)
        } else {
            match self.build_remote_options_without_context(ObservedSubmission {
                identity,
                future_size: size_of::<F>(),
                capture_parent: true,
                task,
                has_hooks,
            }) {
                Ok(options) => options,
                Err(error) => {
                    drop(future_factory);
                    return self.reject_after_hook_failure(error);
                }
            }
        };
        let (future_factory, join_handle) = prepare_remote_fallback(&self.remote_results, future_factory, options);
        Self::send_prepared(worker, future_factory);
        join_handle
    }

    #[cold]
    fn build_remote_options_in(&self, ctx: &ThreadContext, mut observed: ObservedSubmission) -> Result<SpawnOptions, hook::Error> {
        if let Some(task) = &mut observed.task {
            task.spawned(|| {
                let parent = if observed.capture_parent { ctx.current_task() } else { None };
                SpawnOptions::context(observed.future_size, parent)
            });
        }
        let observers = if observed.has_hooks {
            self.submission_observers_in(ctx, observed.identity)?
        } else {
            None
        };
        Ok(SpawnOptions::from_parts(observed.identity, observed.task, observers))
    }

    #[cold]
    fn build_remote_options_without_context(&self, mut observed: ObservedSubmission) -> Result<SpawnOptions, hook::Error> {
        if let Some(task) = &mut observed.task {
            task.spawned(|| SpawnOptions::context(observed.future_size, None));
        }
        let observers = if observed.has_hooks {
            self.retained_hooks.execute_task_spawn(|| TaskSpawn::new(None, observed.identity))?
        } else {
            None
        };
        Ok(SpawnOptions::from_parts(observed.identity, observed.task, observers))
    }

    /// Runs the `TaskSpawn` hooks on the submitting thread, until one of them returns an error.
    fn submission_observers_in(&self, ctx: &ThreadContext, identity: TaskIdentity) -> Result<Option<TaskObservers>, hook::Error> {
        if let Some(result) = ctx.try_on_spawn_if_owned(self, identity) {
            return result;
        }
        self.retained_hooks.execute_task_spawn(|| TaskSpawn::new(None, identity))
    }

    /// Stops the runtime after a `TaskSpawn` hook returned `error`, and rejects the task.
    #[cold]
    fn reject_after_hook_failure<T: Send + 'static>(&self, error: hook::Error) -> JoinHandle<T> {
        JoinHandle::shutdown(self.fail(error.into_runtime_error()))
    }

    fn send_prepared(worker: &WorkerRef, future_factory: RemoteFutureFactory) {
        // A worker can close its channel before this send if shutdown already
        // reached that worker, or if its thread detached. The join handle detects
        // the disconnection.
        _ = worker.commands.spawn_sender().send(SpawnCommand {
            future_factory: QueuedFactory::new(future_factory),
        });
        worker.waker.wake_by_ref();
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// These checks inject inconsistent endpoints and inspect commands before any worker runs.
mod tests {
    use std::error::Error as _;
    use std::pin::pin;
    use std::sync::atomic::AtomicUsize;
    use std::task;
    use std::task::Poll;

    use super::*;
    use crate::runtime::dispatch::{DispatcherClient, test_threads};
    use crate::runtime::hook::{HookFn, TaskPanic, WorkerRun, registration};
    use crate::runtime::testing::blocking_worker;
    use crate::runtime::thread::{self, BlockingTask, RemoteRequest};
    use crate::runtime::worker::asynchronous::{CommandReceiver, command_channel};

    #[derive(Default)]
    struct WakeCounter(AtomicUsize);

    /// A thread pool that keeps every task that the dispatcher places.
    struct Recording(StdArc<Mutex<Vec<RemoteTask>>>);

    impl thread::Pool for Recording {
        fn start(&self, _registry: &thread::Registry) -> Result<(), thread::Error> {
            Ok(())
        }

        fn submit_remote(&self, task: RemoteTask) {
            self.0.lock().unwrap().push(task);
        }

        fn request_remote(&self, _request: &RemoteRequest<'_>) -> Option<RemoteTask> {
            None
        }

        fn execute_blocking(&self, task: BlockingTask) {
            task.run();
        }
    }

    impl std::task::Wake for WakeCounter {
        fn wake(self: StdArc<Self>) {
            self.wake_by_ref();
        }

        fn wake_by_ref(self: &StdArc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn private_io_access_wakes_its_destination() {
        let threads = test_threads(3);
        let counter = StdArc::new(WakeCounter::default());
        let (mut first, rx) = endpoint(&threads[0]);
        first.waker = Waker::from(StdArc::clone(&counter));
        let (second, _second_rx) = endpoint(&threads[1]);
        let (third, _third_rx) = endpoint(&threads[2]);
        let core = DispatcherCore::new(
            NonEmpty::from_vec(vec![first, second, third]).unwrap(),
            Shutdown::default(),
            Vec::new(),
            None,
        );
        core.access_io(&core.worker(threads[0].id()).unwrap(), Box::new(|_| {})).unwrap();
        assert!(matches!(rx.system_receiver().try_recv().unwrap(), SystemCommand::AccessIo { .. }));
        assert_eq!(counter.0.load(Ordering::Relaxed), 1);
        let client = DispatcherClient::new(core);
        assert_eq!(format!("{client:?}"), std::any::type_name::<DispatcherClient>());
    }

    #[test]
    fn the_worker_list_follows_attach_and_detach_in_attach_order() {
        let threads = test_threads(4);
        let (endpoints, _receivers): (Vec<_>, Vec<_>) = threads[..2].iter().map(endpoint).unzip();
        let core = DispatcherCore::new(NonEmpty::from_vec(endpoints).unwrap(), Shutdown::default(), Vec::new(), None);
        let (third, _third_rx) = endpoint(&threads[2]);
        let (fourth, _fourth_rx) = endpoint(&threads[3]);
        let first = core.worker(threads[0].id()).unwrap();
        let (third, fourth) = (Arc::new(third), Arc::new(fourth));
        let listed = |core: &DispatcherCore| core.workers().collect::<Vec<_>>();

        assert_eq!(listed(&core), threads[..2]);
        core.register(&third).unwrap();
        core.register(&fourth).unwrap();
        core.unregister(&first);
        assert_eq!(listed(&core), threads[1..]);
        assert!(core.worker(threads[0].id()).is_none());
        // A worker that already detached is not found, and the lists stay the same.
        core.unregister(&first);
        assert_eq!(listed(&core), threads[1..]);
        assert_eq!(core.lock_registry().attached.len(), 3);
    }

    #[test]
    fn placed_tasks_go_to_the_pool() {
        let threads = test_threads(1);
        let jobs = StdArc::new(Mutex::new(Vec::new()));
        let pool = StdArc::new(SharedPool::new(Box::new(Recording(StdArc::clone(&jobs)))));
        let core = DispatcherCore::with_pool(NonEmpty::new(endpoint(&threads[0]).0), Shutdown::default(), Vec::new(), None, pool);

        let _outside = spawn_for_test(&core, |_| async {});
        let _relocating = core.place_relocating(|_| async {}, TaskIdentity::from_location(std::panic::Location::caller()));

        assert_eq!(jobs.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_released_pool_cancels_placed_tasks() {
        let threads = test_threads(1);
        let core = DispatcherCore::new(NonEmpty::new(endpoint(&threads[0]).0), Shutdown::default(), Vec::new(), None);

        let mut join = pin!(spawn_for_test(&core, |_| async {}));

        let Poll::Ready(Err(error)) = join.as_mut().poll(&mut task::Context::from_waker(Waker::noop())) else {
            panic!("a dropped job must cancel its task at once");
        };
        assert!(error.is_cancelled());
    }

    fn endpoint(thread: &Thread) -> (WorkerEndpoint, CommandReceiver) {
        let (commands, command_rx) = command_channel();
        (
            WorkerEndpoint::new(
                commands,
                Waker::noop().clone(),
                thread.clone(),
                blocking_worker(Shutdown::default()),
            ),
            command_rx,
        )
    }

    fn spawn_for_test<FF, F>(dispatcher: &Arc<DispatcherCore>, future_factory: FF) -> JoinHandle<F::Output>
    where
        FF: FnOnce(Context) -> F + Send + 'static,
        F: Future + 'static,
        F::Output: Send + 'static,
    {
        dispatcher.place(
            future_factory,
            size_of::<F>(),
            TaskIdentity::from_location(std::panic::Location::caller()),
            false,
        )
    }

    #[test]
    fn dispatcher_retains_only_hooks_that_require_retention() {
        let threads = test_threads(1);
        let (worker, _worker_rx) = endpoint(&threads[0]);
        let worker_run = registration(HookFn::<WorkerRun, _>::new((), |_event, ()| Ok(())));
        let panic = registration(HookFn::<TaskPanic, _>::new((), |_event, ()| Ok(())));
        let dispatcher = DispatcherCore::new(
            NonEmpty::new(worker),
            Shutdown::default(),
            vec![worker_run.clone(), panic.clone()],
            None,
        );

        assert_eq!(dispatcher.retained_hooks.len(), 1);
        dispatcher.register_hook(worker_run.clone());
        dispatcher.register_hook(panic);
        assert_eq!(dispatcher.retained_hooks.len(), 2);
        dispatcher.register_hook(worker_run);
        assert_eq!(dispatcher.retained_hooks.len(), 3);
    }

    struct RegisterOnClone(Arc<DispatcherCore>);

    impl Clone for RegisterOnClone {
        fn clone(&self) -> Self {
            self.0
                .register_hook(registration(HookFn::<WorkerRun, _>::new((), |_event, ()| Ok(()))));
            Self(self.0.clone())
        }
    }

    impl ThreadAware for RegisterOnClone {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    struct StopOnClone(Arc<DispatcherCore>);

    impl Clone for StopOnClone {
        fn clone(&self) -> Self {
            self.0.stop_inner(ShutdownCause::default());
            Self(self.0.clone())
        }
    }

    impl ThreadAware for StopOnClone {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    #[test]
    fn retained_hook_allows_registration_from_clone() {
        let threads = test_threads(1);
        let (worker, _worker_rx) = endpoint(&threads[0]);
        let dispatcher = DispatcherCore::new(NonEmpty::new(worker), Shutdown::default(), Vec::new(), None);
        let hook = registration(HookFn::<WorkerRun, _>::new(RegisterOnClone(dispatcher.clone()), |_event, _data| {
            Ok(())
        }));

        // Registration clones a retained hook twice: once for delivery and once
        // for the log that later workers read. Each clone registers one more hook.
        dispatcher.register_hook(hook);
        assert_eq!(dispatcher.retained_hooks.len(), 3);

        dispatcher.stop_inner(ShutdownCause::default());
        assert!(!dispatcher.retain_hook(registration(HookFn::<WorkerRun, _>::new((), |_event, ()| Ok(())))));
        assert_eq!(dispatcher.retained_hooks.len(), 3);
        dispatcher.release_retained_hooks();
        assert_eq!(dispatcher.retained_hooks.len(), 0);
    }

    #[test]
    fn shutdown_from_clone_prevents_retention_and_delivery() {
        let threads = test_threads(1);
        let (worker, worker_rx) = endpoint(&threads[0]);
        let dispatcher = DispatcherCore::new(NonEmpty::new(worker), Shutdown::default(), Vec::new(), None);
        let hook = registration(HookFn::<WorkerRun, _>::new(StopOnClone(dispatcher.clone()), |_event, _data| Ok(())));

        dispatcher.register_hook(hook);

        assert_eq!(dispatcher.retained_hooks.len(), 0);
        assert!(matches!(worker_rx.system_receiver().try_recv().unwrap(), SystemCommand::Shutdown));
        worker_rx.system_receiver().try_recv().unwrap_err();
    }

    #[test]
    fn panic_hook_is_queued_before_its_original_capture_can_stop_the_runtime() {
        struct StopOnOriginalDrop(Option<Arc<DispatcherCore>>);

        impl Clone for StopOnOriginalDrop {
            fn clone(&self) -> Self {
                Self(None)
            }
        }

        impl Drop for StopOnOriginalDrop {
            fn drop(&mut self) {
                if let Some(dispatcher) = &self.0 {
                    dispatcher.stop_inner(ShutdownCause::default());
                }
            }
        }

        impl ThreadAware for StopOnOriginalDrop {
            fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
        }

        let threads = test_threads(1);
        let (worker, worker_rx) = endpoint(&threads[0]);
        let dispatcher = DispatcherCore::new(NonEmpty::new(worker), Shutdown::default(), Vec::new(), None);
        // TaskPanic hooks are not retained, and their cloned data is inert. Only dropping
        // the original can stop the dispatcher, so the command order tests registration.
        let hook = HookFn::<TaskPanic, _>::new(StopOnOriginalDrop(Some(dispatcher.clone())), |_event, _data| Ok(()));

        dispatcher.register_hook(registration(hook));
        // The original stays in the log for threads that attach later. Releasing the log drops it.
        dispatcher.release_retained_hooks();

        let receiver = worker_rx.system_receiver();
        assert!(matches!(
            receiver.try_recv().unwrap(),
            SystemCommand::RegisterHook {
                hook: HookRegistration::TaskPanic(_),
                ..
            }
        ));
        assert!(matches!(receiver.try_recv().unwrap(), SystemCommand::Shutdown));
        receiver.try_recv().unwrap_err();
    }

    #[test]
    #[should_panic(expected = "same runtime owner")]
    fn dispatcher_rejects_mixed_runtime_owners() {
        let first = test_threads(1).remove(0);
        let second = test_threads(1).remove(0);

        DispatcherCore::new(
            NonEmpty::from_vec(vec![endpoint(&first).0, endpoint(&second).0]).unwrap(),
            Shutdown::default(),
            Vec::new(),
            None,
        );
    }

    #[test]
    fn same_thread_placement_selects_matching_worker() {
        let threads = test_threads(2);
        let (first, first_rx) = endpoint(&threads[0]);
        let (second, second_rx) = endpoint(&threads[1]);
        let dispatcher = DispatcherCore::new(
            NonEmpty::from_vec(vec![first, second]).unwrap(),
            Shutdown::default(),
            Vec::new(),
            None,
        );

        let worker = dispatcher.worker(threads[1].id()).unwrap();
        dispatcher.spawn_on_worker(&worker, |_| async {}, TaskIdentity::from_location(std::panic::Location::caller()));

        assert_eq!((drain_spawn(&first_rx).len(), drain_spawn(&second_rx).len()), (0, 1),);
    }

    #[test]
    fn submissions_to_a_worker_after_shutdown_report_shutdown_without_a_command() {
        // The schedulers check for shutdown first, so only a shutdown that starts after that check reaches the core.
        let threads = test_threads(1);
        let (only, worker_rx) = endpoint(&threads[0]);
        let dispatcher = DispatcherCore::new(NonEmpty::new(only), Shutdown::default(), Vec::new(), None);
        let worker = dispatcher.worker(threads[0].id()).unwrap();
        dispatcher.shutdown().begin(ShutdownCause::default());
        let identity = TaskIdentity::from_location(std::panic::Location::caller());

        let spawned = dispatcher.spawn_on_worker(&worker, |_| async {}, identity);
        let relocating = dispatcher.spawn_at_worker_relocating(&worker, |_| async {}, identity);

        assert!(spawned.join().unwrap_err().is_shutdown());
        assert!(relocating.join().unwrap_err().is_shutdown());
        assert!(drain_spawn(&worker_rx).is_empty());
    }

    #[test]
    fn unregistered_thread_has_no_worker_index() {
        let threads = test_threads(2);
        let dispatcher = DispatcherCore::new(NonEmpty::new(endpoint(&threads[0]).0), Shutdown::default(), Vec::new(), None);

        assert!(dispatcher.worker(threads[1].id()).is_none());
    }

    #[test]
    fn shutdown_state_is_shared_with_dispatcher_client() {
        let threads = test_threads(1);
        let core = DispatcherCore::new(NonEmpty::new(endpoint(&threads[0]).0), Shutdown::default(), Vec::new(), None);
        let client = DispatcherClient::new(Arc::clone(&core));
        let shutdown = client.shutdown();

        core.stop_inner(ShutdownCause::default());

        assert_eq!(shutdown.state(), ShutdownState::Started);
    }

    #[test]
    fn io_access_after_shutdown_is_rejected() {
        let threads = test_threads(1);
        let (worker, rx) = endpoint(&threads[0]);
        let dispatcher = DispatcherCore::new(NonEmpty::new(worker), Shutdown::default(), Vec::new(), None);
        dispatcher.stop_inner(ShutdownCause::default());
        let invoked = Arc::new(AtomicBool::new(false));

        assert!(
            dispatcher
                .access_io(
                    &dispatcher.worker(threads[0].id()).unwrap(),
                    Box::new({
                        let invoked = Arc::clone(&invoked);
                        move |_| invoked.store(true, Ordering::Relaxed)
                    }),
                )
                .is_err()
        );

        // Rejection is synchronous and the callback publishes no other data.
        assert!(!invoked.load(Ordering::Relaxed));
        assert!(matches!(drain_system(&rx).as_slice(), [SystemCommand::Shutdown]));
    }

    #[test]
    fn worker_failure_is_attached_to_rejected_task_joins() {
        let threads = test_threads(1);
        let dispatcher = DispatcherCore::new(NonEmpty::new(endpoint(&threads[0]).0), Shutdown::default(), Vec::new(), None);
        dispatcher.stop_inner(ShutdownError::new(Error::worker_panicked()).into());

        let mut join = pin!(spawn_for_test(&dispatcher, |_| async {}));
        let Poll::Ready(Err(error)) = join.as_mut().poll(&mut task::Context::from_waker(Waker::noop())) else {
            panic!("shutdown rejection must be immediately ready");
        };
        let shutdown = error
            .source()
            .unwrap()
            .downcast_ref::<ShutdownError>()
            .expect("caused shutdown exposes ShutdownError");

        assert_eq!(shutdown.to_string(), "a runtime worker panicked");
    }

    #[test]
    fn dispatcher_stop_sends_one_stop_command_and_wakes_each_worker_once() {
        let threads = test_threads(2);
        let (mut worker1, worker1_rx) = endpoint(&threads[0]);
        let (mut worker2, worker2_rx) = endpoint(&threads[1]);
        let wake1 = StdArc::new(WakeCounter::default());
        let wake2 = StdArc::new(WakeCounter::default());
        worker1.waker = Waker::from(StdArc::clone(&wake1));
        worker2.waker = Waker::from(StdArc::clone(&wake2));

        let dispatcher = DispatcherCore::new(
            NonEmpty::from_vec(vec![worker1, worker2]).unwrap(),
            Shutdown::default(),
            Vec::new(),
            None,
        );

        assert_eq!(drain_system(&worker1_rx).len(), 0);
        assert_eq!(drain_system(&worker2_rx).len(), 0);

        dispatcher.stop_inner(ShutdownCause::default());

        assert_eq!(drain_system(&worker1_rx).len(), 1);
        assert_eq!(drain_system(&worker2_rx).len(), 1);
        // The dispatcher invokes these wakers inline. The counters publish no other state.
        assert_eq!(wake1.0.load(Ordering::Relaxed), 1);
        assert_eq!(wake2.0.load(Ordering::Relaxed), 1);

        // A second stop call neither sends commands nor wakes workers.
        dispatcher.stop_inner(ShutdownCause::default());

        assert_eq!(drain_system(&worker1_rx).len(), 0);
        assert_eq!(drain_system(&worker2_rx).len(), 0);
        assert_eq!(wake1.0.load(Ordering::Relaxed), 1);
        assert_eq!(wake2.0.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn dispatcher_stop_updates_its_registered_runtime() {
        use seismograph_runtime::snapshot::RuntimeState;

        let _monitoring = crate::runtime::monitoring::TEST_LOCK.lock().unwrap();
        let runtime = seismograph_runtime::Runtime::builder("dispatcher-stop").build();
        let threads = test_threads(1);
        let (worker, _worker_rx) = endpoint(&threads[0]);
        let core = DispatcherCore::new(
            NonEmpty::new(worker),
            Shutdown::default(),
            Vec::new(),
            Some(crate::runtime::monitoring::Monitoring::from_runtime(runtime.clone())),
        );
        let client = DispatcherClient::new(core);

        client.stop(ShutdownCause::default());

        assert_eq!(runtime.capture().state, RuntimeState::Stopping);
    }

    #[test]
    fn spawn_after_command_channel_closed_returns_disconnected_join_handle() {
        // After a worker closes its command channel during shutdown, later
        // spawn requests return disconnected join handles.

        let threads = test_threads(1);
        let (worker, command_rx) = endpoint(&threads[0]);

        let dispatcher = DispatcherCore::new(NonEmpty::new(worker), Shutdown::default(), Vec::new(), None);

        dispatcher.stop_inner(ShutdownCause::default());

        // Drain the shutdown command.
        assert!(matches!(command_rx.system_receiver().try_recv(), Ok(SystemCommand::Shutdown)));

        // Close the command channel.
        drop(command_rx);

        let join_handle = spawn_for_test(&dispatcher, |_| async move {});
        let join_handle = pin!(join_handle);

        let mut cx = task::Context::from_waker(Waker::noop());
        let Poll::Ready(Err(error)) = join_handle.poll(&mut cx) else {
            panic!("a disconnected join must report shutdown");
        };
        assert!(error.is_shutdown());
    }

    fn shutdown_dispatcher() -> (Arc<DispatcherCore>, DispatcherClient, Shutdown) {
        let thread = test_threads(1).remove(0);
        let shutdown = Shutdown::default();
        let core = DispatcherCore::new(NonEmpty::new(endpoint(&thread).0), shutdown.clone(), Vec::new(), None);
        let client = DispatcherClient::new(Arc::clone(&core));
        (core, client, shutdown)
    }

    #[test]
    fn published_shutdown_cause_is_shared_with_dispatcher_and_client() {
        let (core, client, shutdown) = shutdown_dispatcher();
        let cause = ShutdownCause::panic(&"task panic");
        let expected = cause.as_error().unwrap().clone();

        shutdown.begin(cause);

        for state in [core.shutdown(), client.shutdown(), &shutdown] {
            assert_eq!(state.state(), ShutdownState::Started);
            assert!(std::ptr::addr_eq(state.error().unwrap().inner(), expected.inner()));
        }
    }

    #[test]
    fn direct_shutdown_publication_starts_shutdown() {
        let (core, _client, shutdown) = shutdown_dispatcher();

        core.shutdown().begin(ShutdownCause::default());

        assert_eq!(shutdown.state(), ShutdownState::Started);
    }

    fn drain_system(worker_rx: &CommandReceiver) -> Vec<SystemCommand> {
        let mut commands = Vec::new();
        commands.extend(std::iter::from_fn(|| worker_rx.system_receiver().try_recv().ok()));
        commands
    }

    fn drain_spawn(worker_rx: &CommandReceiver) -> Vec<SpawnCommand> {
        let mut commands = Vec::new();
        commands.extend(std::iter::from_fn(|| worker_rx.spawn_receiver().try_recv().ok()));
        commands
    }
}
