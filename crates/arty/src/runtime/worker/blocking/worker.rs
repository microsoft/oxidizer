// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Admission and pool execution for blocking workers.

use std::num::NonZeroUsize;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use arty_executor::{ShutdownCause, TaskCompletion, TaskPanicPayload, discard_task_panic_payload};
use performables::arc::{Arc, Weak};
use performables::sync::mutex::Mutex;
use seismograph_runtime::TaskIdentity;
use thread_aware::Thread;

use crate::runtime::config::RuntimeName;
use crate::runtime::dispatch::{DispatcherCore, InternalSpawn};
use crate::runtime::monitoring::LateWorkers;
use crate::runtime::shutdown::{Shutdown, ShutdownState};
use crate::runtime::thread::{BlockingTask, SharedPool};
use crate::runtime::worker::blocking::queue::{Queue, QueuedJob};
use crate::runtime::worker::blocking::{LocalWorker, PoolIdentity};
use crate::task::handle::{JoinHandle, JoinHandlePool};
use crate::task::preparation::{BlockingJob, RemoteFutureFactory, SpawnOptions, prepare_blocking};

const ERR_POISONED_LOCK: &str = "poisoned lock - cannot continue execution because security and privacy guarantees can no longer be upheld";

#[derive(Clone, Copy)]
enum AttachmentMode {
    Wait,
    Detached,
}

/// Lets a new pool thread run on every processor that the process can use.
///
/// On Linux, a new thread copies the affinity mask of the thread that creates
/// it. Pools often grow on a pinned async worker, so without this reset every
/// new blocking thread would share that worker's processor.
// Each thread calls this once. Inlined, it made the thread loop too large for
// the compiler to inline the queue operations, which cost every blocking job.
// #[gamma::skip(fn_value.unit, reason = "The reset changes nothing outside Linux, and blocking_threads_do_not_inherit_the_affinity_of_a_pinned_worker checks it on Linux.")]
#[cold]
fn reset_affinity() {
    #[cfg(all(target_os = "linux", not(miri)))]
    many_cpus::SystemHardware::current().all_processors().pin_current_thread_to();
}

/// Grow-only blocking pool that retains worker handles for deterministic shutdown.
#[derive(derive_more::Debug)]
#[debug(
    "JoinableThreadPool {{ name: {:?}, in_flight_count: {}, max_count: {} }}",
    name,
    self.in_flight_count(),
    self.max_count()
)]
struct JoinableThreadPool {
    name: RuntimeName,
    stack_size: Option<usize>,
    jobs: Option<std::sync::Arc<Queue>>,
    workers: Vec<thread::JoinHandle<()>>,
    identity: PoolIdentity,
    receiver: std::sync::Arc<Queue>,
    in_flight_count: Arc<std::sync::atomic::AtomicUsize>,
    /// Registers each new thread as a blocking worker in runtime monitoring.
    monitoring: LateWorkers,
}

impl JoinableThreadPool {
    fn new(
        name: RuntimeName,
        stack_size: Option<usize>,
        thread_count: usize,
        identity: PoolIdentity,
        in_flight_count: Arc<std::sync::atomic::AtomicUsize>,
        monitoring: LateWorkers,
    ) -> Self {
        let receiver = std::sync::Arc::new(Queue::new());
        let mut pool = Self {
            name,
            stack_size,
            jobs: Some(std::sync::Arc::clone(&receiver)),
            workers: Vec::with_capacity(thread_count),
            identity,
            receiver,
            in_flight_count,
            monitoring,
        };
        // The first threads register in monitoring before the pool starts, so the runtime shows them right away.
        pool.add_threads(thread_count, AttachmentMode::Wait);
        pool
    }

    #[cfg(test)]
    fn execute<F>(&self, job: F) -> bool
    where
        F: FnOnce() + Send + 'static,
    {
        self.enqueue(QueuedJob {
            body: Box::new(job),
            shutdown: None,
            forwarded: None,
            releases_in_flight: false,
        })
    }

    fn enqueue(&self, job: QueuedJob) -> bool {
        let Some(jobs) = &self.jobs else {
            return false;
        };
        self.in_flight_count.fetch_add(1, Ordering::SeqCst);
        if !jobs.push(job) {
            self.in_flight_count.fetch_sub(1, Ordering::SeqCst);
            return false;
        }
        true
    }

    fn grow_to(&mut self, thread_count: usize) {
        self.add_threads(thread_count, AttachmentMode::Detached);
    }

    // #[gamma::skip(fn_value.tuple, option.some_to_none, tag = "synchronization", reason = "These mutations remove the startup rendezvous; deterministic ordering checks require an intrusive worker-start hook.")]
    fn attachment_channel(mode: AttachmentMode) -> (Option<std::sync::mpsc::SyncSender<()>>, Option<std::sync::mpsc::Receiver<()>>) {
        match mode {
            AttachmentMode::Wait => {
                // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "The caller still receives exactly one attachment message before returning, whether this channel is rendezvous or single-buffered.")]
                let (tx, rx) = std::sync::mpsc::sync_channel(0);
                (Some(tx), Some(rx))
            }
            AttachmentMode::Detached => (None, None),
        }
    }

    // #[gamma::skip(fn_value.unit, parameter.default_shadow, tag = "timeout", reason = "Spawning zero blocking worker threads stalls tests that wait for a blocking callback to start.")]
    fn add_threads(&mut self, thread_count: usize, attachment_mode: AttachmentMode) {
        for worker_index in self.workers.len()..thread_count {
            let receiver = std::sync::Arc::clone(&self.receiver);
            let in_flight_count = Arc::clone(&self.in_flight_count);
            let identity = Arc::clone(&self.identity);
            let monitoring = self.monitoring.clone();
            let (attached_tx, attached_rx) = Self::attachment_channel(attachment_mode);
            let name = self.name.blocking_worker(worker_index);
            let mut builder = thread::Builder::new().name(name);
            if let Some(stack_size) = self.stack_size {
                builder = builder.stack_size(stack_size);
            }
            let worker = builder
                .spawn(move || {
                    // #[gamma::skip(call.replace_with_default, stmt.delete_call, reason = "The reset changes nothing outside Linux, and blocking_threads_do_not_inherit_the_affinity_of_a_pinned_worker checks it on Linux.")]
                    reset_affinity();
                    let monitoring = monitoring.register_blocking();
                    LocalWorker::install(identity, monitoring.clone());
                    if let Some(attached_tx) = attached_tx {
                        attached_tx.send(()).expect("the blocking pool owns the worker startup receiver");
                    }
                    while let Some(job) = receiver.pop() {
                        let canceled = job
                            .shutdown
                            .as_ref()
                            .is_some_and(|shutdown| matches!(shutdown.state(), ShutdownState::Started));
                        let releases_in_flight = job.releases_in_flight;
                        let outcome = match &job.forwarded {
                            None => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                if canceled {
                                    drop(job.body);
                                } else {
                                    (job.body)();
                                }
                            })),
                            Some(pool) => BlockingTask::run_forwarded(job.body, pool, canceled),
                        };
                        if canceled || !releases_in_flight {
                            in_flight_count.fetch_sub(1, Ordering::SeqCst);
                        }
                        if let Err(panic) = outcome {
                            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
                            discard_task_panic_payload(panic);
                        }
                    }
                    if let Some(monitoring) = monitoring {
                        monitoring.thread_stopped();
                    }
                })
                .expect("blocking worker thread creation must succeed");
            if let Some(attached_rx) = attached_rx {
                attached_rx.recv().expect("a blocking worker must attach before its pool starts");
            }
            self.workers.push(worker);
        }
    }

    fn max_count(&self) -> usize {
        self.workers.len()
    }

    // #[gamma::skip(fn_value.zero, tag = "timeout", reason = "Returning zero disables pool growth and stalls integration tests waiting for a second blocking worker.")]
    fn in_flight_count(&self) -> usize {
        self.in_flight_count.load(Ordering::SeqCst)
    }

    fn shutdown_and_join(&mut self) {
        if let Some(jobs) = self.jobs.take() {
            jobs.stop();
        }
        for worker in self.workers.drain(..) {
            if let Err(panic) = worker.join() {
                discard_task_panic_payload(panic);
            }
        }
    }
}

impl Drop for JoinableThreadPool {
    fn drop(&mut self) {
        self.shutdown_and_join();
    }
}

/// Worker for blocking tasks.
///
/// Each async worker has one blocking worker for scheduling blocking tasks.
/// It sends them to the runtime's built-in pool or to a third-party [`Pool`](crate::runtime::thread::Pool).
#[derive(Debug)]
pub(crate) struct Worker {
    backend: Backend,
    remote_results: JoinHandlePool,
    /// Creates the monitoring handles of submitted functions.
    monitoring: seismograph_runtime::Runtime,
}

#[derive(derive_more::Debug)]
enum Backend {
    /// The pool of a [`ThreadPool`](crate::runtime::ThreadPool) that the builder received.
    Builtin { pool: Pool },
    /// A pool that the application supplied.
    Custom {
        pool: std::sync::Arc<SharedPool>,
        /// The async worker that submits through this blocking worker. `None` submits for the runtime.
        worker: Option<Thread>,
    },
}

impl Worker {
    /// Creates a worker that submits blocking tasks to a built-in pool.
    pub(crate) fn new(pool: Pool, runtime_shutdown: Shutdown, monitoring: seismograph_runtime::Runtime) -> Arc<Self> {
        Self::with_backend(Backend::Builtin { pool }, runtime_shutdown, monitoring)
    }

    /// Creates a worker that submits the blocking tasks of the async worker `worker` to an application pool.
    pub(crate) fn custom(
        pool: std::sync::Arc<SharedPool>,
        runtime_shutdown: Shutdown,
        worker: Option<Thread>,
        monitoring: seismograph_runtime::Runtime,
    ) -> Arc<Self> {
        Self::with_backend(Backend::Custom { pool, worker }, runtime_shutdown, monitoring)
    }

    fn with_backend(backend: Backend, runtime_shutdown: Shutdown, monitoring: seismograph_runtime::Runtime) -> Arc<Self> {
        Arc::new(Self {
            backend,
            remote_results: JoinHandlePool::new(runtime_shutdown),
            monitoring,
        })
    }

    /// Submits a blocking task to the worker.
    ///
    /// If the worker is shutting down, the worker ignores the task.
    pub(crate) fn spawn_blocking<F, R>(&self, body: F, identity: TaskIdentity) -> JoinHandle<R>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        let runtime_shutdown = self.remote_results.shutdown();
        // Both pools share one `prepare_blocking` call, so that the compiler inlines it here.
        let mut monitoring = self.monitoring.blocking_task(identity);
        if let Some(task) = &mut monitoring {
            task.spawned(|| SpawnOptions::context(size_of::<F>(), crate::runtime::worker::asynchronous::LocalWorker::current_task()));
        }
        let in_flight = match &self.backend {
            Backend::Builtin { pool } => Some(Arc::clone(&pool.in_flight_count)),
            Backend::Custom { .. } => None,
        };
        let (task, join_handle) = prepare_blocking(&self.remote_results, body, monitoring, in_flight);
        if matches!(runtime_shutdown.state(), ShutdownState::Started) {
            drop(task);
            return join_handle;
        }
        let pool = match &self.backend {
            Backend::Builtin { pool } => pool,
            Backend::Custom { pool, worker } => {
                Self::submit_custom(pool, task, runtime_shutdown, worker.as_ref());
                return join_handle;
            }
        };
        let join_handle = join_handle.blocking_pool(Arc::clone(&pool.identity));
        let job = QueuedJob {
            body: task,
            shutdown: Some(runtime_shutdown.clone()),
            forwarded: None,
            releases_in_flight: true,
        };
        if submit_while_running(runtime_shutdown, job, |job| pool.enqueue(job)) {
            pool.schedule_growth();
        }

        join_handle
    }

    /// Gives `task` to an application pool.
    #[cold]
    fn submit_custom(pool: &SharedPool, task: BlockingJob, runtime_shutdown: &Shutdown, worker: Option<&Thread>) {
        let context = pool.context();
        // Only a pool that monitoring records needs the context.
        let context = context.monitoring().is_enabled().then(|| std::sync::Arc::clone(context));
        pool.execute_blocking(BlockingTask::new(task, runtime_shutdown.clone(), context, worker.cloned()));
    }

    #[cfg(test)]
    fn builtin_pool(&self) -> &Pool {
        match &self.backend {
            Backend::Builtin { pool } => pool,
            Backend::Custom { .. } => panic!("the test uses a built-in pool"),
        }
    }

    #[cfg(test)]
    pub(crate) fn is_shutting_down(&self) -> bool {
        matches!(self.remote_results.shutdown().state(), ShutdownState::Started)
    }
}

fn submit_while_running<F>(shutdown: &Shutdown, task: F, submit: impl FnOnce(F) -> bool) -> bool {
    matches!(shutdown.state(), ShutdownState::Running) && submit(task)
}

/// Completion sink for internal blocking-pool maintenance futures.
#[derive(Debug)]
struct DiscardInternalCompletion;

impl TaskCompletion<()> for DiscardInternalCompletion {
    fn completed(self, (): ()) {}

    #[cfg_attr(coverage_nightly, coverage(off))] // Internal pool growth futures do not panic.
    fn panicked(self, panic: TaskPanicPayload, _cause: Option<ShutdownCause>) {
        discard_task_panic_payload(panic);
    }

    fn cancelled(self, _cause: ShutdownCause) {}
}

/// Packed state bits for `Pool::growth_state`: low two bits store the phase, upper bits store the generation.
const GROWTH_STATE_MASK: usize = 0b11;
const GROWTH_STATE_IDLE: usize = 0;
const GROWTH_STATE_SCHEDULING: usize = 1;
const GROWTH_STATE_SCHEDULED: usize = 2;
const GROWTH_GENERATION_STEP: usize = 4;

/// Owns a scheduled blocking-pool growth slot from creation through completion or cancellation.
///
/// If the target async worker detaches or cancels the internal growth task before it runs or
/// finishes, dropping this guard resets the pool's growth state and reschedules growth if work
/// is still queued.
struct GrowthGuard {
    pool: Pool,
    scheduling: usize,
    scheduled: usize,
    next_idle: usize,
    armed: bool,
}

impl GrowthGuard {
    const fn new(pool: Pool, base: usize) -> Self {
        Self {
            pool,
            scheduling: base.wrapping_add(GROWTH_STATE_SCHEDULING),
            scheduled: base.wrapping_add(GROWTH_STATE_SCHEDULED),
            next_idle: base.wrapping_add(GROWTH_GENERATION_STEP),
            armed: true,
        }
    }

    async fn drive(mut self, clock: &tick::Clock) {
        let mut keep_running = true;
        while keep_running {
            clock.delay(Pool::GROWTH_DELAY).await;
            self.pool.grow_if_overloaded();
            if !self.pool.needs_growth() {
                self.pool.growth_state.store(self.next_idle, Ordering::SeqCst);
                let next_scheduled = self.next_idle.wrapping_add(GROWTH_STATE_SCHEDULED);
                if self.pool.needs_growth()
                    && self
                        .pool
                        .growth_state
                        .compare_exchange(self.next_idle, next_scheduled, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                {
                    self.scheduling = self.next_idle.wrapping_add(GROWTH_STATE_SCHEDULING);
                    self.scheduled = next_scheduled;
                    self.next_idle = self.next_idle.wrapping_add(GROWTH_GENERATION_STEP);
                } else {
                    keep_running = false;
                }
            }
        }
        self.armed = false;
    }
}

impl Drop for GrowthGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self
            .pool
            .growth_state
            .compare_exchange(self.scheduled, self.next_idle, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            self.pool.schedule_growth();
        } else {
            _ = self
                .pool
                .growth_state
                .compare_exchange(self.scheduling, self.next_idle, Ordering::SeqCst, Ordering::SeqCst);
        }
    }
}

#[derive(derive_more::Debug, Clone)]
pub(crate) struct Pool {
    inner: Arc<Mutex<Option<JoinableThreadPool>>>,
    identity: PoolIdentity,
    in_flight_count: Arc<AtomicUsize>,
    growth_state: Arc<AtomicUsize>,
    #[debug(ignore)]
    dispatcher: Arc<OnceLock<Weak<DispatcherCore>>>,
    max_thread_count: NonZeroUsize,
}

impl Pool {
    /// Initial number of threads in the pool.
    ///
    /// The pool starts with one thread and grows when all existing threads remain
    /// busy with queued work for [`GROWTH_DELAY`](Self::GROWTH_DELAY).
    const INITIAL_THREAD_COUNT: usize = 1;

    /// Grace period before spawning an additional blocking thread when all current
    /// threads are busy and another task is queued.
    ///
    /// Chosen to absorb short sub-millisecond to low-millisecond bursts without
    /// permanently allocating OS threads in this grow-only pool, while still
    /// responding quickly when a blocking call stalls a worker thread.
    pub(crate) const GROWTH_DELAY: Duration = Duration::from_millis(5);

    /// Default per-pool thread limit for blocking tasks.
    const MAX_THREAD_COUNT_DEFAULT: NonZeroUsize = NonZeroUsize::new(64).expect("the default blocking thread limit is nonzero");

    /// Creates a pool without threads. Each new thread registers through `monitoring`.
    ///
    /// The pool starts a thread when [`start`](Self::start) runs or when work arrives.
    /// Without a stack size, pool threads use the default stack size of Rust threads.
    /// Without a maximum, the pool grows to 64 threads.
    pub(crate) fn new(
        name: RuntimeName,
        stack_size: Option<usize>,
        max_thread_count: Option<NonZeroUsize>,
        monitoring: LateWorkers,
    ) -> Self {
        let identity = Arc::new(());
        let in_flight_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        // #[gamma::skip(literal.int_increment, tag = "timeout", reason = "With a thread in every pool that a test creates, a thread-local destructor that drops such a pool waits for that thread under the Windows loader lock, so the test run hangs.")]
        let thread_pool = JoinableThreadPool::new(name, stack_size, 0, Arc::clone(&identity), Arc::clone(&in_flight_count), monitoring);

        Self {
            inner: Arc::new(Mutex::new(Some(thread_pool))),
            identity,
            in_flight_count,
            growth_state: Arc::new(AtomicUsize::new(GROWTH_STATE_IDLE)),
            dispatcher: Arc::new(OnceLock::new()),
            max_thread_count: max_thread_count.unwrap_or(Self::MAX_THREAD_COUNT_DEFAULT),
        }
    }

    /// Connects this pool to its runtime dispatcher so delayed growth can run on an async worker's [`Clock`](tick::Clock).
    pub(crate) fn attach_dispatcher(&self, core: &Arc<DispatcherCore>) {
        _ = self.dispatcher.set(Arc::downgrade(core));
    }

    /// Starts the first thread and returns after it registered in monitoring.
    ///
    /// Only the runtime starts its pools. A pool that a test creates has no thread to
    /// join when a thread-local destructor drops it, because Windows runs those
    /// destructors under the loader lock, and an exiting thread needs that lock.
    pub(crate) fn start(&self) {
        self.inner
            .lock_result()
            .expect(ERR_POISONED_LOCK)
            .as_mut()
            .expect("the runtime starts each pool right after it creates it, before anything can join it")
            .add_threads(Self::INITIAL_THREAD_COUNT, AttachmentMode::Wait);
    }

    #[cfg(test)]
    pub(crate) fn execute<F>(&self, f: F) -> bool
    where
        F: FnOnce() + Send + 'static,
    {
        self.enqueue(QueuedJob {
            body: Box::new(f),
            shutdown: None,
            forwarded: None,
            releases_in_flight: false,
        })
    }

    fn enqueue(&self, job: QueuedJob) -> bool {
        let pool = self.inner.lock_result().expect(ERR_POISONED_LOCK);
        let Some(pool) = pool.as_ref() else {
            // Shutdown closed the shared pool before this racing submission arrived.
            return false;
        };
        pool.enqueue(job)
    }

    /// Queues a task that the application passed to this pool through [`Pool`](crate::runtime::thread::Pool).
    #[cold]
    pub(crate) fn execute_job(&self, job: BlockingTask) {
        // The queue keeps the pool context of the job, so the job needs no closure around it.
        let (body, shutdown, forwarded) = job.into_parts();
        let job = QueuedJob {
            body,
            shutdown: Some(shutdown),
            forwarded,
            releases_in_flight: false,
        };
        // A pool that already stopped drops the job, which cancels it, and does not grow.
        self.enqueue(job);
        self.grow_if_overloaded();
    }

    pub(crate) fn join(&self) {
        // Do not keep the pool alive through retained scheduler handles, and do not
        // hold its submission lock while waiting for blocking functions to finish.
        // The pool drops at the end of this function, which stops its queue and joins its threads.
        let _pool = self.inner.lock_result().expect(ERR_POISONED_LOCK).take();
    }

    fn needs_growth(&self) -> bool {
        let pool = self.inner.lock_result().expect(ERR_POISONED_LOCK);
        pool.as_ref()
            .is_some_and(|pool| Self::thread_pool_is_overloaded(pool) && pool.max_count() < self.max_thread_count.get())
    }

    /// Schedules delayed growth on an attached async worker's [`Clock`](tick::Clock), or falls back
    /// to immediate growth when the runtime has no attached async workers or no dispatcher.
    fn schedule_growth(&self) {
        loop {
            if !self.needs_growth() {
                return;
            }
            let Some(dispatcher) = self.dispatcher.get().and_then(Weak::upgrade) else {
                self.grow_if_overloaded();
                return;
            };
            let current = self.growth_state.load(Ordering::SeqCst);
            if current & GROWTH_STATE_MASK != GROWTH_STATE_IDLE {
                return;
            }
            let scheduling = current.wrapping_add(GROWTH_STATE_SCHEDULING);
            let scheduled = current.wrapping_add(GROWTH_STATE_SCHEDULED);
            if self
                .growth_state
                .compare_exchange(current, scheduling, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return;
            }
            let guard = GrowthGuard::new(self.clone(), current);
            let factory = RemoteFutureFactory::new(move |cx, tasks| {
                let clock = cx.clock().clone();
                tasks
                    .task(TaskIdentity::from_location(std::panic::Location::caller()), async move {
                        guard.drive(&clock).await;
                    })
                    .register(DiscardInternalCompletion);
            });
            match dispatcher.spawn_internal(factory) {
                InternalSpawn::Scheduled => {
                    // Transition SCHEDULING -> SCHEDULED; if the worker already ran or dropped the
                    // guard before `spawn_internal` returned, re-check `needs_growth()` in the loop.
                    if self
                        .growth_state
                        .compare_exchange(scheduling, scheduled, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        return;
                    }
                }
                InternalSpawn::NoWorkers => {
                    self.grow_if_overloaded();
                    return;
                }
                InternalSpawn::ShuttingDown => {
                    return;
                }
            }
        }
    }

    fn grow_if_overloaded(&self) {
        let mut pool = self.inner.lock_result().expect(ERR_POISONED_LOCK);
        let Some(pool) = pool.as_mut() else {
            return;
        };
        if !Self::thread_pool_is_overloaded(pool) {
            return;
        }

        let new_thread_count = pool.max_count().saturating_add(1);
        if new_thread_count <= self.max_thread_count.get() {
            pool.grow_to(new_thread_count);
        }
    }

    fn thread_pool_is_overloaded(pool: &JoinableThreadPool) -> bool {
        pool.in_flight_count() > pool.max_count()
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Public schedulers cannot inject channel failures or inspect pool counters and ownership.
mod tests {
    use std::num::NonZeroUsize;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::channel;
    use std::thread;

    use arty_executor::ShutdownCause;
    use events_once::Event;
    use performables::arc::Arc;
    use performables::sync::mutex::Mutex;
    use testing_aids::{TEST_TIMEOUT, execute_or_abandon};

    use super::{JoinableThreadPool, LocalWorker, Pool, Worker};
    use crate::runtime::ThreadPool;
    use crate::runtime::config::RuntimeName;
    use crate::runtime::shutdown::Shutdown;

    #[test]
    fn late_shutdown_rejects_submission_and_drops_the_job_before_entering_the_pool() {
        struct Dropped<'a>(&'a AtomicBool);

        impl Drop for Dropped<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }

        let shutdown = Shutdown::default();
        shutdown.begin(ShutdownCause::default());
        let dropped = AtomicBool::new(false);
        assert!(!super::submit_while_running(&shutdown, Dropped(&dropped), |_| {
            panic!("a shutdown published before admission must not reach the pool")
        }));
        assert!(dropped.load(Ordering::Relaxed));
        let mut submissions = 0;
        assert!(super::submit_while_running(&Shutdown::default(), 53, |job| {
            submissions += 1;
            assert_eq!(job, 53);
            true
        }));
        assert_eq!(submissions, 1);
    }

    fn limit(value: usize) -> NonZeroUsize {
        NonZeroUsize::new(value).unwrap()
    }

    fn joinable_pool(thread_count: usize) -> JoinableThreadPool {
        JoinableThreadPool::new(
            RuntimeName::default(),
            None,
            thread_count,
            Arc::new(()),
            Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            crate::runtime::monitoring::LateWorkers::closed(),
        )
    }

    fn pool(max_thread_count: Option<NonZeroUsize>) -> Pool {
        let pool = Pool::new(
            RuntimeName::default(),
            None,
            max_thread_count,
            crate::runtime::monitoring::LateWorkers::closed(),
        );
        pool.start();
        pool
    }

    fn grow(pool: &Pool) -> bool {
        let mut inner = pool.inner.lock_result().unwrap();
        let Some(inner) = inner.as_mut() else {
            return false;
        };
        let new_thread_count = inner.max_count().saturating_add(1);
        if new_thread_count > pool.max_thread_count.get() {
            return false;
        }
        inner.add_threads(new_thread_count, super::AttachmentMode::Wait);
        true
    }

    fn grow_if_overloaded(pool: &Pool) {
        pool.grow_if_overloaded();
    }

    fn is_overloaded(pool: &Pool) -> bool {
        let inner = pool.inner.lock_result().unwrap();
        inner.as_ref().is_some_and(Pool::thread_pool_is_overloaded)
    }

    #[test]
    fn shutting_down_a_pool_closes_its_queue_even_without_workers() {
        let mut pool = joinable_pool(0);
        assert!(pool.execute(|| {}));
        assert_eq!(pool.in_flight_count(), 1);
        let queue = std::sync::Arc::clone(&pool.receiver);

        pool.shutdown_and_join();

        assert!(!queue.push(super::QueuedJob {
            body: Box::new(|| {}),
            shutdown: None,
            forwarded: None,
            releases_in_flight: false,
        }));
        assert!(!pool.execute(|| {}));
    }

    #[test]
    fn private_blocking_pool_tracks_in_flight_and_joined_workers_without_timers() {
        let mut pool = joinable_pool(1);
        assert_eq!(
            format!("{pool:?}"),
            "JoinableThreadPool { name: RuntimeName(\"arty\"), in_flight_count: 0, max_count: 1 }"
        );
        let (started, started_rx) = std::sync::mpsc::sync_channel(1);
        let (release, release_rx) = std::sync::mpsc::sync_channel(1);
        let (finished, finished_rx) = std::sync::mpsc::sync_channel(2);
        let first_finished = finished.clone();
        let identity = Arc::clone(&pool.identity);
        assert!(pool.execute(move || {
            assert!(LocalWorker::is_current_pool(&identity));
            assert_eq!(thread::current().name(), Some("arty-blocking-0"));
            started.send(()).unwrap();
            release_rx.recv().unwrap();
            first_finished.send(13).unwrap();
        }));
        started_rx.recv().unwrap();
        assert_eq!(pool.in_flight_count(), 1);
        assert!(pool.execute(move || finished.send(17).unwrap()));
        assert_eq!(pool.in_flight_count(), 2);
        release.send(()).unwrap();
        pool.shutdown_and_join();
        assert_eq!(pool.in_flight_count(), 0);
        assert_eq!(pool.max_count(), 0);
        assert_eq!(finished_rx.recv().unwrap(), 13);
        assert_eq!(finished_rx.recv().unwrap(), 17);
        assert!(!pool.execute(|| panic!("closed pool must not accept work")));
    }

    #[test]
    fn private_blocking_pool_contains_job_join_and_drop_panic_payloads() {
        use std::sync::Arc as StdArc;
        use std::sync::atomic::AtomicUsize;

        struct Payload(StdArc<AtomicUsize>);
        impl Drop for Payload {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
                panic!("blocking panic payload");
            }
        }
        let drops = StdArc::new(AtomicUsize::new(0));
        let mut pool = joinable_pool(1);
        assert!(pool.execute({
            let drops = StdArc::clone(&drops);
            move || std::panic::panic_any(Payload(drops))
        }));
        let (finished, observed) = std::sync::mpsc::sync_channel(1);
        assert!(pool.execute(move || finished.send(17).unwrap()));
        assert_eq!(observed.recv().unwrap(), 17);
        pool.workers.push(thread::spawn({
            let drops = StdArc::clone(&drops);
            move || std::panic::panic_any(Payload(drops))
        }));
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pool.shutdown_and_join())).unwrap();
        assert_eq!(pool.max_count(), 0);
        assert_eq!(drops.load(Ordering::Relaxed), 2);

        let mut pool = joinable_pool(0);
        let worker = thread::spawn({
            let drops = StdArc::clone(&drops);
            move || std::panic::panic_any(Payload(drops))
        });
        while !worker.is_finished() {
            thread::yield_now();
        }
        pool.workers.push(worker);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(pool))).unwrap();
        assert_eq!(drops.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn private_blocking_pool_grows_only_under_queued_pressure() {
        let pool = pool(Some(limit(2)));
        grow_if_overloaded(&pool);
        assert_eq!(pool.inner.lock_result().unwrap().as_ref().unwrap().max_count(), 1);
        pool.inner
            .lock_result()
            .unwrap()
            .as_ref()
            .unwrap()
            .in_flight_count
            .store(1, Ordering::SeqCst);
        grow_if_overloaded(&pool);
        assert_eq!(pool.inner.lock_result().unwrap().as_ref().unwrap().max_count(), 1);
        pool.inner
            .lock_result()
            .unwrap()
            .as_ref()
            .unwrap()
            .in_flight_count
            .store(2, Ordering::SeqCst);
        grow_if_overloaded(&pool);
        assert_eq!(pool.inner.lock_result().unwrap().as_ref().unwrap().max_count(), 2);
        pool.inner
            .lock_result()
            .unwrap()
            .as_ref()
            .unwrap()
            .in_flight_count
            .store(0, Ordering::SeqCst);
        grow_if_overloaded(&pool);
        assert_eq!(pool.inner.lock_result().unwrap().as_ref().unwrap().max_count(), 2);
    }

    #[test]
    fn blocking_pool_grow_increases_thread_count() {
        let blocking_pool = pool(None);
        assert!(grow(&blocking_pool));
        assert_eq!(
            blocking_pool.inner.lock_result().unwrap().as_ref().unwrap().max_count(),
            Pool::INITIAL_THREAD_COUNT + 1,
            "worker thread count must increase by one"
        );
    }

    #[test]
    fn blocking_pool_grow_to_maximum() {
        let blocking_pool = pool(Some(limit(5)));

        // Despite its name, max_count reports the current worker count.
        assert_eq!(blocking_pool.inner.lock_result().unwrap().as_ref().unwrap().max_count(), 1);
        assert!(grow(&blocking_pool)); // 2
        assert!(grow(&blocking_pool)); // 3
        assert!(grow(&blocking_pool)); // 4
        assert!(grow(&blocking_pool)); // 5
        assert!(!grow(&blocking_pool)); // The pool reached its configured limit of five threads.

        // Despite its name, max_count reports the current worker count.
        assert_eq!(blocking_pool.inner.lock_result().unwrap().as_ref().unwrap().max_count(), 5);
    }

    #[test]
    fn overloaded_pool_grows_only_to_configured_thread_limit() {
        let pool = pool(Some(limit(2)));
        pool.inner
            .lock_result()
            .unwrap()
            .as_ref()
            .unwrap()
            .in_flight_count
            .store(3, Ordering::SeqCst);

        grow_if_overloaded(&pool);
        assert_eq!(pool.inner.lock_result().unwrap().as_ref().unwrap().max_count(), 2);

        grow_if_overloaded(&pool);
        assert_eq!(pool.inner.lock_result().unwrap().as_ref().unwrap().max_count(), 2);
    }

    #[test]
    fn a_forwarded_job_grows_an_overloaded_pool() {
        let pool = pool(Some(limit(2)));
        // Overloaded also after the pool thread takes the job.
        pool.inner
            .lock_result()
            .unwrap()
            .as_ref()
            .unwrap()
            .in_flight_count
            .store(2, Ordering::SeqCst);

        pool.execute_job(crate::runtime::thread::BlockingTask::new(
            Box::new(|| {}),
            Shutdown::default(),
            None,
            None,
        ));

        assert_eq!(pool.inner.lock_result().unwrap().as_ref().unwrap().max_count(), 2);
        pool.join();
        assert_eq!(pool.in_flight_count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn blocking_pool_reports_configured_max_thread_count() {
        let pool = ThreadPool::new()
            .max_blocking_threads(4)
            .blocking_config()
            .pool(RuntimeName::default(), crate::runtime::monitoring::LateWorkers::closed());
        assert_eq!(pool.max_thread_count.get(), 4);
        pool.join();

        // The configured maximum differs from the initial count and the crate
        // default. The getter must return it without substituting either.
        assert_eq!(
            Pool::new(
                RuntimeName::default(),
                None,
                Some(limit(7)),
                crate::runtime::monitoring::LateWorkers::closed()
            )
            .max_thread_count
            .get(),
            7
        );
        assert_eq!(
            Pool::new(
                RuntimeName::default(),
                None,
                None,
                crate::runtime::monitoring::LateWorkers::closed()
            )
            .max_thread_count
            .get(),
            Pool::MAX_THREAD_COUNT_DEFAULT.get()
        );
    }

    #[test]
    fn closed_pool_rejects_work_and_cannot_grow() {
        let pool = Pool::new(
            RuntimeName::default(),
            None,
            Some(limit(2)),
            crate::runtime::monitoring::LateWorkers::closed(),
        );
        pool.join();
        let invoked = Arc::new(AtomicBool::new(false));
        assert!(!pool.execute({
            let invoked = Arc::clone(&invoked);
            move || invoked.store(true, Ordering::Relaxed)
        }));
        assert!(!invoked.load(Ordering::Relaxed));
        assert!(!grow(&pool));
        assert!(!is_overloaded(&pool));
    }

    #[cfg(not(miri))]
    #[test]
    fn runtime_releases_pool_even_when_a_scheduler_is_retained() {
        execute_or_abandon(|| {
            let runtime = crate::runtime::Runtime::builder()
                .thread_pool(crate::runtime::ThreadPool::new().async_workers(1))
                .build()
                .unwrap();
            let scheduler = runtime
                .scheduler()
                .spawn_anywhere((), |cx, ()| async move { cx.scheduler().clone() })
                .join()
                .unwrap();
            let worker = Arc::clone(scheduler.blocking_worker());
            drop(runtime);
            assert!(worker.builtin_pool().inner.lock_result().unwrap().is_none());
        })
        .unwrap();
    }

    #[test]
    fn spawn_on_worker() {
        let blocking_pool = pool(None);
        let (sender, receiver) = channel();
        blocking_pool.execute(move || {
            sender.send("joined").unwrap();
        });

        // The sender exists only in the task. If the pool drops the task,
        // `recv` returns a disconnect instead of waiting.
        let res = receiver.recv().expect("the worker pool must run the dispatched task");
        assert_eq!(res, "joined");
    }

    #[test]
    fn closed_pool_rejects_worker_submission_after_admission() {
        let pool = Pool::new(
            RuntimeName::default(),
            None,
            NonZeroUsize::new(1),
            crate::runtime::monitoring::LateWorkers::closed(),
        );
        let worker = Worker::new(pool.clone(), Shutdown::default(), seismograph_runtime::Runtime::disabled(""));
        pool.join();

        let invoked = Arc::new(AtomicBool::new(false));
        let join = worker.spawn_blocking(
            {
                let invoked = Arc::clone(&invoked);
                move || invoked.store(true, Ordering::Relaxed)
            },
            seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()),
        );

        assert!(join.join().unwrap_err().is_cancelled());
        assert!(!invoked.load(Ordering::Relaxed));
        grow_if_overloaded(&pool);
    }

    #[test]
    fn joinable_pool_attaches_blocking_worker_identity() {
        let current = Arc::new(());
        let other = Arc::new(());
        let pool = JoinableThreadPool::new(
            RuntimeName::default(),
            None,
            1,
            Arc::clone(&current),
            Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            crate::runtime::monitoring::LateWorkers::closed(),
        );
        let (observed, received) = channel();

        assert!(pool.execute(move || {
            observed
                .send((LocalWorker::is_current_pool(&current), LocalWorker::is_current_pool(&other)))
                .unwrap();
        }));

        assert_eq!(received.recv_timeout(TEST_TIMEOUT).unwrap(), (true, false));
        drop(pool);
    }

    #[test]
    fn joinable_pool_reports_in_flight_work() {
        let pool = joinable_pool(1);
        let (started, ready) = channel();
        let (release, released) = channel();
        assert!(pool.execute(move || {
            started.send(()).unwrap();
            released.recv().unwrap();
        }));
        ready.recv_timeout(TEST_TIMEOUT).unwrap();

        assert_eq!(pool.in_flight_count(), 1);
        release.send(()).unwrap();
        drop(pool);
    }

    #[test]
    fn joinable_pool_rejects_work_after_shutdown() {
        let mut pool = joinable_pool(1);
        pool.shutdown_and_join();

        assert!(!pool.execute(|| panic!("a shut down pool must reject work")));
    }

    #[test]
    fn joinable_pool_reports_closed_submission() {
        let receiver = std::sync::Arc::new(super::Queue::default());
        receiver.stop();
        let mut pool = JoinableThreadPool {
            name: RuntimeName::default(),
            stack_size: None,
            jobs: Some(std::sync::Arc::clone(&receiver)),
            workers: Vec::new(),
            identity: Arc::new(()),
            receiver,
            in_flight_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            monitoring: crate::runtime::monitoring::LateWorkers::closed(),
        };

        assert!(!pool.execute(|| {}));
        assert_eq!(pool.in_flight_count(), 0);
        pool.shutdown_and_join();
    }

    fn worker_lifecycle_threads(
        runtime_id: seismograph::recorder::runtime::RuntimeId,
    ) -> (
        std::collections::BTreeSet<seismograph::recorder::thread::ThreadId>,
        std::collections::BTreeSet<seismograph::recorder::thread::ThreadId>,
    ) {
        let bytes = seismograph::snapshot(seismograph::snapshot::SnapshotOptions::new()).unwrap();
        let decoded = seismograph::snapshot::decode(bytes.as_bytes()).unwrap();
        let mut started = std::collections::BTreeSet::new();
        let mut stopped = std::collections::BTreeSet::new();
        for event in decoded.events.events {
            if event.runtime().is_none_or(|payload| payload.runtime_id != runtime_id) {
                continue;
            }
            match event.kind {
                seismograph::recorder::event::EventKind::WorkerStarted => {
                    assert!(started.insert(event.thread_id));
                }
                seismograph::recorder::event::EventKind::WorkerStopped => {
                    assert!(stopped.insert(event.thread_id));
                }
                _ => {}
            }
        }
        (started, stopped)
    }

    struct RecordingGuard;

    impl RecordingGuard {
        fn start() -> Self {
            seismograph::recorder(
                seismograph::recorder::Configuration::default()
                    .runtime_tasks(seismograph::recorder::Policy::enabled())
                    .event_capacity_per_thread(if cfg!(miri) {
                        seismograph::recorder::EventBufferCapacity::new(64)
                    } else {
                        seismograph::recorder::EventBufferCapacity::default()
                    }),
            );
            seismograph::recorder::clear_buffers().unwrap();
            Self
        }
    }

    impl Drop for RecordingGuard {
        fn drop(&mut self) {
            seismograph::recorder(seismograph::recorder::Configuration::default());
            seismograph::recorder::clear_buffers().unwrap();
        }
    }

    #[test]
    fn joined_workers_stop_while_the_queue_is_still_owned() {
        use seismograph_runtime::Runtime;

        let _monitoring = crate::runtime::monitoring::TEST_LOCK.lock().unwrap();
        let _recording = RecordingGuard::start();
        let runtime = Runtime::builder("joined-blocking-workers").build();
        let mut pool = JoinableThreadPool::new(
            RuntimeName::default(),
            None,
            0,
            Arc::new(()),
            Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            crate::runtime::monitoring::LateWorkers::open(runtime.clone()),
        );
        let retained_queue = std::sync::Arc::clone(&pool.receiver);
        pool.add_threads(2, super::AttachmentMode::Wait);

        pool.shutdown_and_join();
        let (started, stopped) = worker_lifecycle_threads(runtime.id());
        assert_eq!(started.len(), 2);
        assert_eq!(stopped, started);
        drop(retained_queue);
    }

    #[test]
    fn a_monitored_pool_retires_its_worker_when_closed() {
        let _monitoring = crate::runtime::monitoring::TEST_LOCK.lock().unwrap();
        let _recording = RecordingGuard::start();
        let runtime = seismograph_runtime::Runtime::builder("closed-pool").build();
        let pool = Pool::new(
            RuntimeName::default(),
            None,
            Some(limit(1)),
            crate::runtime::monitoring::LateWorkers::open(runtime.clone()),
        );
        pool.start();
        let (installed_tx, installed_rx) = channel();
        assert!(pool.execute(move || {
            let id = LocalWorker::with_monitoring(|rt| rt.map(seismograph_runtime::Runtime::id));
            installed_tx.send(id).unwrap();
        }));
        assert_eq!(installed_rx.recv_timeout(TEST_TIMEOUT).unwrap(), Some(runtime.id()));
        pool.join();

        let (started, stopped) = worker_lifecycle_threads(runtime.id());
        assert_eq!(started.len(), 1);
        assert_eq!(stopped, started);
        assert!(!pool.execute(|| panic!("a closed pool must not accept work")));
    }

    #[test]
    fn joinable_pool_contains_job_panics() {
        let pool = joinable_pool(1);
        assert!(pool.execute(|| panic!("direct pool job panic")));
        let (completed, received) = channel();
        assert!(pool.execute(move || completed.send(()).unwrap()));

        received.recv_timeout(TEST_TIMEOUT).unwrap();
        drop(pool);
    }

    #[test]
    fn joinable_pool_discards_worker_panic() {
        let worker = thread::spawn(|| panic!("worker failure"));
        let receiver = std::sync::Arc::new(super::Queue::default());
        let mut pool = JoinableThreadPool {
            name: RuntimeName::default(),
            stack_size: None,
            jobs: None,
            workers: vec![worker],
            identity: Arc::new(()),
            receiver,
            in_flight_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            monitoring: crate::runtime::monitoring::LateWorkers::closed(),
        };

        pool.shutdown_and_join();
    }

    #[test]
    fn joinable_pool_debug_reports_counts() {
        let pool = joinable_pool(1);

        assert_eq!(
            format!("{pool:?}"),
            "JoinableThreadPool { name: RuntimeName(\"arty\"), in_flight_count: 0, max_count: 1 }"
        );
        drop(pool);
    }

    #[test]
    fn joinable_pool_preserves_configured_stack_size() {
        let pool = JoinableThreadPool::new(
            RuntimeName::default(),
            Some(65_536),
            0,
            Arc::new(()),
            Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            crate::runtime::monitoring::LateWorkers::closed(),
        );

        assert_eq!(pool.stack_size, Some(65_536));
        drop(pool);

        let wrapped = Pool::new(
            RuntimeName::default(),
            Some(65_536),
            None,
            crate::runtime::monitoring::LateWorkers::closed(),
        );
        assert_eq!(wrapped.inner.lock_result().unwrap().as_ref().unwrap().stack_size, Some(65_536));
        wrapped.join();
    }

    #[test]
    fn spawn_blocking_releases_in_flight_slot_before_join_completes() {
        let blocking_pool = pool(Some(limit(2)));
        let worker = Worker::new(
            blocking_pool.clone(),
            Shutdown::default(),
            seismograph_runtime::Runtime::disabled(""),
        );

        assert_eq!(
            worker
                .spawn_blocking(
                    || 42,
                    seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()),
                )
                .join()
                .unwrap(),
            42
        );
        assert_eq!(blocking_pool.in_flight_count.load(Ordering::SeqCst), 0);
        assert_eq!(blocking_pool.inner.lock_result().unwrap().as_ref().unwrap().max_count(), 1);

        assert!(
            worker
                .spawn_blocking(
                    || panic!("blocking panic"),
                    seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()),
                )
                .join()
                .unwrap_err()
                .is_panic()
        );
        assert_eq!(blocking_pool.in_flight_count.load(Ordering::SeqCst), 0);
        assert_eq!(blocking_pool.inner.lock_result().unwrap().as_ref().unwrap().max_count(), 1);

        blocking_pool.join();
    }

    #[test]
    fn schedule_growth_clears_flag_and_does_not_grow_when_dispatcher_is_shutting_down() {
        let shutdown = Shutdown::default();
        shutdown.begin(ShutdownCause::default());
        let dispatcher = crate::runtime::dispatch::DispatcherCore::empty(
            thread_aware::ThreadBuilder::default(),
            shutdown,
            Vec::new(),
            None,
            crate::runtime::testing::blocking_worker(Shutdown::default()),
            crate::runtime::thread::WorkerServices {
                name: RuntimeName::default(),
                clock: tick::runtime::InactiveClock::new_isolated(),
                io_runtime: arty_io_host::IoRuntime::new(observed::Sink::noop()),
                blocking: crate::runtime::thread::BlockingSetup::Custom(
                    std::sync::Arc::new(crate::runtime::thread::SharedPool::released()),
                ),
            },
            std::sync::Arc::new(crate::runtime::thread::SharedPool::released()),
        );
        let blocking_pool = pool(Some(limit(2)));
        blocking_pool.attach_dispatcher(&dispatcher);
        blocking_pool.in_flight_count.store(2, Ordering::SeqCst);

        blocking_pool.schedule_growth();

        assert_eq!(
            blocking_pool.growth_state.load(Ordering::SeqCst) & super::GROWTH_STATE_MASK,
            super::GROWTH_STATE_IDLE
        );
        assert_eq!(blocking_pool.inner.lock_result().unwrap().as_ref().unwrap().max_count(), 1);
        blocking_pool.join();
    }

    #[test]
    fn detaching_worker_before_first_poll_resets_growth_and_reschedules() {
        use nonempty::NonEmpty;

        use crate::runtime::dispatch::{DispatcherCore, WorkerEndpoint};
        use crate::runtime::worker::asynchronous::{SystemCommand, command_channel};

        let builder = thread_aware::ThreadBuilder::default();
        let thread1 = thread::spawn({
            let builder = builder.clone();
            move || builder.build(thread::current().id())
        })
        .join()
        .unwrap();
        let thread2 = thread::spawn(move || builder.build(thread::current().id())).join().unwrap();

        let (commands1, rx1) = command_channel();
        let (commands2, rx2) = command_channel();
        let endpoint1 = WorkerEndpoint::new(
            commands1,
            std::task::Waker::noop().clone(),
            thread1.clone(),
            crate::runtime::testing::blocking_worker(Shutdown::default()),
        );
        let endpoint2 = Arc::new(WorkerEndpoint::new(
            commands2,
            std::task::Waker::noop().clone(),
            thread2,
            crate::runtime::testing::blocking_worker(Shutdown::default()),
        ));

        let dispatcher = DispatcherCore::new(NonEmpty::new(endpoint1), Shutdown::default(), Vec::new(), None);
        let worker1 = dispatcher.worker(thread1.id()).unwrap();
        dispatcher.register(&endpoint2).unwrap();

        let blocking_pool = pool(Some(limit(2)));
        blocking_pool.attach_dispatcher(&dispatcher);
        blocking_pool.in_flight_count.store(2, Ordering::SeqCst);

        // Schedule delayed growth onto one of the attached workers without polling it.
        blocking_pool.schedule_growth();
        assert_eq!(
            blocking_pool.growth_state.load(Ordering::SeqCst) & super::GROWTH_STATE_MASK,
            super::GROWTH_STATE_SCHEDULED
        );

        let (first_worker, first_rx, second_worker, second_rx) =
            if let Ok(cmd @ SystemCommand::SpawnInternal { .. }) = rx1.system_receiver().try_recv() {
                drop(rx1);
                (worker1, cmd, endpoint2, rx2)
            } else {
                let cmd = rx2.system_receiver().try_recv().unwrap();
                assert!(matches!(cmd, SystemCommand::SpawnInternal { .. }));
                drop(rx2);
                (endpoint2, cmd, worker1, rx1)
            };

        // Detaching the first worker and dropping its unpolled growth task must reset
        // `growth_state` and reschedule onto the remaining attached worker.
        dispatcher.unregister(&first_worker);
        drop(first_rx);
        assert_eq!(
            blocking_pool.growth_state.load(Ordering::SeqCst) & super::GROWTH_STATE_MASK,
            super::GROWTH_STATE_SCHEDULED
        );
        let rescheduled = second_rx.system_receiver().try_recv().unwrap();
        assert!(matches!(rescheduled, SystemCommand::SpawnInternal { .. }));

        // Detaching the last worker and dropping its unpolled growth task must reset
        // `growth_state` to idle and fall back to immediate growth.
        dispatcher.unregister(&second_worker);
        drop(second_rx);
        drop(rescheduled);
        assert_eq!(
            blocking_pool.growth_state.load(Ordering::SeqCst) & super::GROWTH_STATE_MASK,
            super::GROWTH_STATE_IDLE
        );
        assert_eq!(blocking_pool.inner.lock_result().unwrap().as_ref().unwrap().max_count(), 2);
        blocking_pool.join();
    }

    #[test]
    fn overload_worker() {
        execute_or_abandon(move || {
            let blocking_pool = pool(None);
            let (worker_thread_started_tx, worker_thread_started_rx) = channel();
            let (worker_thread_finished_tx, worker_thread_finished_rx) = Event::<()>::boxed();

            blocking_pool.execute(move || {
                // Occupy the single initial thread so a second queued task overloads the pool.
                worker_thread_started_tx.send(()).unwrap();
                futures::executor::block_on(async {
                    worker_thread_finished_rx.await.unwrap();
                });
            });

            // First barrier: wait for the thread pool to start the first task.
            worker_thread_started_rx.recv().expect("the worker pool must start the first task");

            assert!(
                !is_overloaded(&blocking_pool),
                "worker pool must be at capacity but not overloaded with one active task"
            );

            // The blocked thread pool cannot start this task before the assertion.
            blocking_pool.execute(move || {});

            assert!(is_overloaded(&blocking_pool), "worker pool must be overloaded");

            // Now we can release the second barrier and clean up.
            worker_thread_finished_tx.send(());
            blocking_pool.join();
        })
        .unwrap();
    }

    #[test]
    fn blocking_worker_join_waits_for_tasks_to_complete() {
        let events = Arc::new(Mutex::<Vec<&str>>::new(Vec::new()));
        let (task_start_tx, task_start_rx) = channel();

        let thread_join_handle = thread::spawn({
            let events = Arc::clone(&events);
            move || {
                let worker = crate::runtime::testing::blocking_worker(Shutdown::default());

                drop(worker.spawn_blocking(
                    {
                        let events = Arc::clone(&events);
                        move || {
                            events.lock_result().unwrap().push("task started");
                            task_start_tx.send(()).unwrap();
                            events.lock_result().unwrap().push("task finished");
                        }
                    },
                    seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()),
                ));

                // The sender exists only in the blocking task. If the worker
                // drops the task, `recv` returns a disconnect instead of waiting.
                task_start_rx.recv().expect("the worker must run the blocking task");

                worker.remote_results.shutdown().begin(ShutdownCause::default());
                worker.builtin_pool().join();
                events.lock_result().unwrap().push("worker joined");
            }
        });

        execute_or_abandon(|| {
            thread_join_handle.join().unwrap();
        })
        .unwrap();

        assert_eq!(
            events.lock_result().unwrap().as_slice(),
            &["task started", "task finished", "worker joined"]
        );
    }

    #[test]
    fn blocking_worker_shutdown_prevents_new_tasks() {
        struct WorkItem {
            dropped: Arc<AtomicBool>,
            work_done: Arc<AtomicBool>,
        }

        impl WorkItem {
            fn do_work(&self) {
                self.work_done.store(true, Ordering::Release);
            }
        }

        impl Drop for WorkItem {
            fn drop(&mut self) {
                self.dropped.store(true, Ordering::Release);
            }
        }

        let dropped = Arc::new(AtomicBool::new(false));
        let work_done = Arc::new(AtomicBool::new(false));

        let worker = crate::runtime::testing::blocking_worker(Shutdown::default());

        worker.remote_results.shutdown().begin(ShutdownCause::default());

        let work_item = WorkItem {
            dropped: Arc::clone(&dropped),
            work_done: Arc::clone(&work_done),
        };

        let task = worker.spawn_blocking(
            move || {
                work_item.do_work();
            },
            seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()),
        );

        assert!(dropped.load(Ordering::Acquire));
        assert!(!work_done.load(Ordering::Acquire));
        drop(task);
    }

    #[test]
    fn runtime_shutdown_cancels_queued_work_before_worker_shutdown() {
        let runtime_shutdown = Shutdown::default();
        let worker = Worker::new(
            Pool::new(
                RuntimeName::default(),
                None,
                Some(limit(1)),
                crate::runtime::monitoring::LateWorkers::closed(),
            ),
            runtime_shutdown.clone(),
            seismograph_runtime::Runtime::disabled(""),
        );
        let (started_tx, started_rx) = channel();
        let (release_tx, release_rx) = Event::<()>::boxed();

        let running = worker.spawn_blocking(
            move || {
                started_tx.send(()).unwrap();
                futures::executor::block_on(release_rx).unwrap();
            },
            seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()),
        );
        started_rx.recv().unwrap();

        let invoked = Arc::new(AtomicBool::new(false));
        let queued = worker.spawn_blocking(
            {
                let invoked = Arc::clone(&invoked);
                move || invoked.store(true, Ordering::Release)
            },
            seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()),
        );
        runtime_shutdown.begin(ShutdownCause::default());
        release_tx.send(());

        running.join().unwrap();
        assert!(queued.join().unwrap_err().is_shutdown());
        assert!(!invoked.load(Ordering::Acquire));
        worker.remote_results.shutdown().begin(ShutdownCause::default());
        worker.builtin_pool().join();
        assert_eq!(worker.builtin_pool().in_flight_count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn runtime_shutdown_rejects_new_work_before_worker_shutdown() {
        let runtime_shutdown = Shutdown::default();
        runtime_shutdown.begin(ShutdownCause::default());
        let worker = Worker::new(
            Pool::new(
                RuntimeName::default(),
                None,
                Some(limit(1)),
                crate::runtime::monitoring::LateWorkers::closed(),
            ),
            runtime_shutdown,
            seismograph_runtime::Runtime::disabled(""),
        );
        let invoked = Arc::new(AtomicBool::new(false));

        let rejected = worker.spawn_blocking(
            {
                let invoked = Arc::clone(&invoked);
                move || invoked.store(true, Ordering::Release)
            },
            seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()),
        );

        assert!(rejected.join().unwrap_err().is_shutdown());
        assert!(!invoked.load(Ordering::Acquire));
        worker.remote_results.shutdown().begin(ShutdownCause::default());
        worker.builtin_pool().join();
    }

    #[test]
    fn worker_shutdown_rejects_same_pool_join_without_deadlock_guard() {
        let worker = Worker::new(
            Pool::new(
                RuntimeName::default(),
                None,
                Some(limit(1)),
                crate::runtime::monitoring::LateWorkers::closed(),
            ),
            Shutdown::default(),
            seismograph_runtime::Runtime::disabled(""),
        );
        LocalWorker::install(Arc::clone(&worker.builtin_pool().identity), None);
        worker.remote_results.shutdown().begin(ShutdownCause::default());

        let rejected = worker
            .spawn_blocking(
                || 7,
                seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()),
            )
            .join()
            .unwrap_err();

        assert!(rejected.is_shutdown());
        worker.builtin_pool().join();
    }
}
