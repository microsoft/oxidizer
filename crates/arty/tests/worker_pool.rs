// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Third-party thread pools and attached threads.

#![cfg(feature = "rt")]
#![cfg(not(miri))] // pure safe third-party thread-pool attachment contracts are covered natively and under cargo careful; arty core and arty_executor tests cover Miri.

mod support;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::error::Error as StdError;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::task::{Poll, Waker};
use std::{io, thread};

use arty::runtime::hook::{HookFn, TaskObserver, TaskSpawn, WorkerRun};
use arty::runtime::policy::MonitorPolicy;
use arty::runtime::thread::{BlockingTask, Error, Pool, Registry, RemoteRequest, RemoteTask, Worker};
use arty::runtime::{Runtime, RuntimeControl, ShutdownCause, ThreadPool};
use testing_aids::TEST_TIMEOUT;
use thread_aware::{Thread, ThreadAware, Unaware};

use crate::support::{JoinHandleExt as _, WithBlocking, attachable_runtime, build_attachable, spawn_worker};

type StartResult = Result<(), Error>;

/// Gives placed tasks to the registered workers in turn. Each worker has its own queue.
#[derive(Default)]
struct RoundRobin(Mutex<RoundRobinState>);

#[derive(Default)]
struct RoundRobinState {
    workers: Vec<(thread::ThreadId, Waker, VecDeque<RemoteTask>)>,
    next: usize,
}

impl RoundRobin {
    /// Adds the worker of the calling thread.
    fn register(&self, worker: &Worker) {
        self.0.lock().expect("no test thread panics while it holds the lock").workers.push((
            thread::current().id(),
            worker.waker().clone(),
            VecDeque::new(),
        ));
    }

    fn submit_remote(&self, task: RemoteTask) {
        let mut state = self.0.lock().expect("no test thread panics while it holds the lock");
        let count = state.workers.len();
        // Without workers, the task drops, which cancels it.
        if count == 0 {
            return;
        }
        let index = state.next % count;
        state.next = state.next.wrapping_add(1);
        let (_, waker, jobs) = &mut state.workers[index];
        jobs.push_back(task);
        let waker = waker.clone();
        drop(state);
        waker.wake();
    }

    fn request_remote(&self, request: &RemoteRequest<'_>) -> Option<RemoteTask> {
        let mut state = self.0.lock().expect("no test thread panics while it holds the lock");
        let (_, _, jobs) = state.workers.iter_mut().find(|(id, _, _)| *id == request.thread().id())?;
        jobs.pop_front()
    }
}

/// Starts member threads with names that the pool selects, and gives them placed tasks in turn.
struct NamedThreads {
    count: usize,
    threads: Mutex<Vec<thread::JoinHandle<()>>>,
    placement: Arc<RoundRobin>,
}

impl Pool for NamedThreads {
    fn start(&self, registry: &Registry) -> StartResult {
        for index in 0..self.count {
            let registry = registry.clone();
            let placement = Arc::clone(&self.placement);
            let (attached_tx, attached_rx) = mpsc::channel();
            let thread = thread::Builder::new().name(format!("pool-{index}")).spawn(move || {
                let worker = registry.attach_worker().expect("the runtime accepts workers while its pool starts");
                placement.register(&worker);
                attached_tx.send(()).expect("the pool waits for each worker to attach");
                worker.run();
            })?;
            self.threads
                .lock()
                .expect("no test thread panics while it holds the lock")
                .push(thread);
            attached_rx.recv_timeout(TEST_TIMEOUT).map_err(Error::new)?;
        }
        Ok(())
    }

    fn submit_remote(&self, task: RemoteTask) {
        self.placement.submit_remote(task);
    }

    fn request_remote(&self, request: &RemoteRequest<'_>) -> Option<RemoteTask> {
        self.placement.request_remote(request)
    }

    fn execute_blocking(&self, task: BlockingTask) {
        task.run();
    }
}

impl Drop for NamedThreads {
    fn drop(&mut self) {
        let threads = self.threads.get_mut().expect("no test thread panics while it holds the lock");
        for thread in threads.drain(..) {
            thread.join().expect("pool threads do not panic");
        }
    }
}

#[test]
fn a_third_party_pool_selects_the_threads_that_run_placed_tasks() {
    let runtime = Runtime::builder()
        .thread_pool(NamedThreads {
            count: 2,
            threads: Mutex::new(Vec::new()),
            placement: Arc::default(),
        })
        .build()
        .unwrap();

    assert_eq!(runtime.control().workers().len(), 2);
    let mut names: Vec<String> = (0..4)
        .map(|_| {
            runtime
                .scheduler()
                .spawn_anywhere((), |_, ()| async { thread::current().name().unwrap().to_owned() })
                .join()
                .unwrap()
        })
        .collect();
    names.sort();
    names.dedup();
    assert_eq!(names, ["pool-0", "pool-1"]);
    runtime.stop().unwrap();
}

/// The tasks that wait in a `OneQueue`, and the waker of its worker.
#[derive(Default)]
struct Queue {
    jobs: VecDeque<RemoteTask>,
    waker: Option<Waker>,
}

/// Starts one worker and keeps placed tasks in one queue.
#[derive(Default)]
struct OneQueue {
    queue: Arc<Mutex<Queue>>,
    thread: Mutex<Option<thread::JoinHandle<()>>>,
}

impl Pool for OneQueue {
    fn start(&self, registry: &Registry) -> StartResult {
        let registry = registry.clone();
        let (attached_tx, attached_rx) = mpsc::channel();
        let thread = thread::spawn(move || {
            let worker = registry.attach_worker().expect("the runtime accepts workers while its pool starts");
            attached_tx.send(()).expect("start waits for the worker to attach");
            worker.run();
        });
        *self.thread.lock().expect("no test thread panics while it holds the lock") = Some(thread);
        attached_rx.recv_timeout(TEST_TIMEOUT).map_err(Error::new)?;
        Ok(())
    }

    fn submit_remote(&self, task: RemoteTask) {
        let mut queue = self.queue.lock().expect("no test thread panics while it holds the lock");
        queue.jobs.push_back(task);
        let waker = queue.waker.clone();
        drop(queue);
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn request_remote(&self, request: &RemoteRequest<'_>) -> Option<RemoteTask> {
        let mut queue = self.queue.lock().expect("no test thread panics while it holds the lock");
        // The worker asks before it sleeps, so a task that arrives before the first request still runs.
        queue.waker = Some(request.waker().clone());
        queue.jobs.pop_front()
    }

    fn execute_blocking(&self, task: BlockingTask) {
        task.run();
    }
}

impl Drop for OneQueue {
    fn drop(&mut self) {
        let thread = self.thread.get_mut().expect("no test thread panics while it holds the lock").take();
        thread.expect("the pool started").join().expect("the worker thread does not panic");
    }
}

#[test]
fn a_task_that_waits_in_the_pool_ends_when_shutdown_reaches_its_worker() {
    let runtime = Runtime::builder().thread_pool(OneQueue::default()).build().unwrap();
    // Keep the only worker busy, so that the next task waits in the pool.
    let (release, gate) = mpsc::channel::<()>();
    let (entered_tx, entered) = mpsc::channel();
    let busy = runtime
        .scheduler()
        .spawn_anywhere(Unaware((gate, entered_tx)), |_, Unaware((gate, entered))| async move {
            entered.send(()).unwrap();
            gate.recv().unwrap();
        });
    entered.recv_timeout(TEST_TIMEOUT).unwrap();
    let waiting = runtime.scheduler().spawn_anywhere((), |_, ()| async {});

    runtime.control().shutdown();
    release.send(()).unwrap();

    // The worker cancels the task when it stops, before the runtime drops the pool.
    let (joined, result) = mpsc::channel();
    thread::spawn(move || joined.send(waiting.join()).unwrap());
    assert!(result.recv_timeout(TEST_TIMEOUT).unwrap().unwrap_err().is_shutdown());
    drop(busy);
    runtime.stop().unwrap();
}

#[test]
fn shutdown_during_a_pool_request_cancels_the_task_before_poll() {
    struct ShutdownOnRequest {
        job: Mutex<Option<RemoteTask>>,
        control: Arc<OnceLock<RuntimeControl>>,
    }

    impl Pool for ShutdownOnRequest {
        fn start(&self, _registry: &Registry) -> StartResult {
            Ok(())
        }

        fn submit_remote(&self, task: RemoteTask) {
            assert!(self.job.lock().unwrap().replace(task).is_none());
        }

        fn request_remote(&self, _request: &RemoteRequest<'_>) -> Option<RemoteTask> {
            let job = self.job.lock().unwrap().take()?;
            self.control.get().unwrap().shutdown();
            Some(job)
        }

        fn execute_blocking(&self, _task: BlockingTask) {}
    }

    let control = Arc::new(OnceLock::new());
    let (runtime, registry) = build_attachable(
        Runtime::builder(),
        ShutdownOnRequest {
            job: Mutex::default(),
            control: Arc::clone(&control),
        },
    );
    control.set(runtime.control().clone()).unwrap();

    let polled = Arc::new(AtomicBool::new(false));
    let task = runtime
        .scheduler()
        .spawn_anywhere(Unaware(Arc::clone(&polled)), |_, Unaware(polled)| async move {
            polled.store(true, Ordering::Release);
        });
    registry.attach_worker().unwrap().run();
    assert_eq!(task.join().unwrap_err().shutdown_cause(), Some(ShutdownCause::Requested));
    assert!(!polled.load(Ordering::Acquire));
    runtime.stop().unwrap();
}

/// Attaches one member worker, and then fails to start.
struct FailingStart(Arc<Mutex<Option<thread::JoinHandle<()>>>>);

impl Pool for FailingStart {
    fn start(&self, registry: &Registry) -> StartResult {
        let registry = registry.clone();
        let (attached_tx, attached_rx) = mpsc::channel();
        let thread = thread::spawn(move || {
            let worker = registry.attach_worker().expect("the runtime accepts workers while its pool starts");
            attached_tx.send(()).expect("start waits for the worker to attach");
            worker.run();
        });
        attached_rx.recv_timeout(TEST_TIMEOUT).map_err(Error::new)?;
        *self.0.lock().expect("no test thread panics while it holds the lock") = Some(thread);
        Err(io::Error::other("the second processor is offline").into())
    }

    fn submit_remote(&self, _task: RemoteTask) {}

    fn request_remote(&self, _request: &RemoteRequest<'_>) -> Option<RemoteTask> {
        None
    }

    fn execute_blocking(&self, task: BlockingTask) {
        task.run();
    }
}

#[test]
fn a_start_error_stops_attached_workers_and_returns_from_build() {
    let started = Arc::new(Mutex::new(None));

    let error = Runtime::builder()
        .thread_pool(FailingStart(Arc::clone(&started)))
        .build()
        .unwrap_err();

    assert_eq!(error.to_string(), "the second processor is offline");
    assert!(error.source().unwrap().downcast_ref::<io::Error>().is_some());
    let thread = started.lock().unwrap().take().unwrap();
    // The thread ends only after `run` returned, because build stopped the runtime.
    thread.join().unwrap();
}

#[test]
fn a_thread_error_shows_and_returns_its_source() {
    let error = Error::from(io::Error::other("no processor is available"));

    assert_eq!(error.to_string(), "no processor is available");
    assert!(error.source().unwrap().downcast_ref::<io::Error>().is_some());
}

/// Requests runtime shutdown through a worker, and then starts the workers of a `ThreadPool`.
struct StartsAfterShutdown(ThreadPool);

impl Pool for StartsAfterShutdown {
    fn start(&self, registry: &Registry) -> StartResult {
        let worker = registry.attach_worker()?;
        worker.context().control().shutdown();
        drop(worker);
        self.0.start(registry)
    }

    fn submit_remote(&self, task: RemoteTask) {
        self.0.submit_remote(task);
    }

    fn request_remote(&self, request: &RemoteRequest<'_>) -> Option<RemoteTask> {
        self.0.request_remote(request)
    }

    fn execute_blocking(&self, task: BlockingTask) {
        self.0.execute_blocking(task);
    }
}

#[test]
fn a_thread_pool_that_starts_after_shutdown_began_fails_the_build() {
    let error = Runtime::builder()
        .thread_pool(StartsAfterShutdown(ThreadPool::new()))
        .build()
        .unwrap_err();

    assert_eq!(error.to_string(), "the runtime is shutting down");
}

#[test]
fn an_attached_thread_runs_the_tasks_that_start_on_it() {
    let (runtime, registry) = attachable_runtime();
    let (cx, thread) = spawn_worker(&registry);

    let ran_on = cx.scheduler().spawn(async |_| thread::current().id()).join().unwrap();

    assert_eq!(ran_on, thread.thread().id());
    runtime.stop().unwrap();
    thread.join().unwrap();
}

#[test]
fn a_thread_pool_without_workers_cancels_placed_tasks() {
    let (runtime, registry) = build_attachable(Runtime::builder(), ThreadPool::new().async_workers(0));

    let error = runtime.scheduler().spawn_anywhere((), |_, ()| async {}).join().unwrap_err();
    assert!(error.is_cancelled());
    assert_eq!(runtime.control().workers().len(), 0);

    let worker = registry.attach_worker().unwrap();
    assert_eq!(runtime.control().workers().collect::<Vec<_>>(), [worker.context().thread().clone()]);
    // A `ThreadPool` gives placed tasks only to the threads that it started.
    let error = worker.context().scheduler().spawn_anywhere((), |()| async {}).join().unwrap_err();
    assert!(error.is_cancelled());

    drop(worker);
    assert_eq!(runtime.control().workers().len(), 0);
    runtime.stop().unwrap();
}

#[test]
fn a_thread_of_another_runtime_is_no_destination_after_that_thread_attaches_here() {
    let (other, other_registry) = attachable_runtime();
    let foreign = other_registry.attach_worker().unwrap().context().thread().clone();
    let (runtime, registry) = attachable_runtime();
    let worker = registry.attach_worker().unwrap();

    // The identity names this thread, but as a worker of the other runtime.
    let placed = worker.context().scheduler().spawn_at::<(), _, ()>(&foreign, (), |()| async {});

    assert!(placed.join().unwrap_err().is_invalid_destination());
    drop(worker);
    runtime.stop().unwrap();
    other.stop().unwrap();
}

#[test]
fn dropping_a_worker_that_never_ran_cancels_its_tasks_and_the_runtime_keeps_running() {
    let (runtime, registry) = attachable_runtime();
    let worker = registry.attach_worker().unwrap();
    let pending = worker.context().scheduler().spawn(async |_| std::future::pending::<()>().await);

    drop(worker);

    let error = pending.join().unwrap_err();
    assert!(error.is_cancelled());
    assert!(!error.is_shutdown());
    assert_eq!(runtime.scheduler().block_on(async |_| 42).unwrap(), 42);
    runtime.stop().unwrap();
}

#[test]
fn a_submission_that_a_detaching_worker_discards_stays_cancelled_after_the_runtime_stops() {
    struct OnCancel {
        capture: std::sync::Weak<()>,
        saw_capture_drop: AtomicBool,
    }

    impl std::task::Wake for OnCancel {
        fn wake(self: Arc<Self>) {
            self.saw_capture_drop.store(self.capture.upgrade().is_none(), Ordering::Relaxed);
        }
    }

    let (runtime, registry) = attachable_runtime();
    let worker = registry.attach_worker().unwrap();
    let scheduler = worker.context().scheduler().clone();
    let capture = Arc::new(());
    let on_cancel = Arc::new(OnCancel {
        capture: Arc::downgrade(&capture),
        saw_capture_drop: AtomicBool::new(false),
    });
    // A submission from another thread waits for this thread to drive the worker.
    let mut queued = thread::spawn(move || scheduler.spawn(move |_| async move { drop(capture) }))
        .join()
        .unwrap();
    let waker = Waker::from(Arc::clone(&on_cancel));
    assert!(
        std::pin::Pin::new(&mut queued)
            .poll(&mut std::task::Context::from_waker(&waker))
            .is_pending()
    );

    drop(worker);
    assert!(on_cancel.saw_capture_drop.load(Ordering::Relaxed));
    runtime.stop().unwrap();

    let error = queued.join().unwrap_err();
    assert!(error.is_cancelled());
    assert!(!error.is_shutdown());
}

#[test]
fn a_job_that_the_pool_drops_stays_cancelled_after_the_runtime_stops() {
    let runtime = Runtime::builder()
        .thread_pool(WithBlocking {
            workers: ThreadPool::new(),
            execute: drop::<BlockingTask>,
        })
        .build()
        .unwrap();
    let dropped = runtime.scheduler().spawn_blocking(|| ());

    runtime.stop().unwrap();

    let error = dropped.join().unwrap_err();
    assert!(error.is_cancelled());
    assert!(!error.is_shutdown());
}

thread_local! {
    static KEPT_WORKER: RefCell<Option<Worker>> = const { RefCell::new(None) };
}

#[test]
fn a_worker_in_thread_local_storage_detaches_when_its_thread_exits() {
    let (runtime, registry) = attachable_runtime();

    let pending = thread::spawn(move || {
        // Thread exit destroys storage in reverse order of first use. Using this
        // slot first lets Arty's own thread-local state go before the worker.
        KEPT_WORKER.with(|_| ());
        let worker = registry.attach_worker().unwrap();
        let pending = worker.context().scheduler().spawn(async |_| std::future::pending::<()>().await);
        KEPT_WORKER.set(Some(worker));
        pending
    })
    .join()
    .unwrap();

    assert!(pending.join().unwrap_err().is_cancelled());
    assert_eq!(runtime.scheduler().block_on(async |_| 42).unwrap(), 42);
    runtime.stop().unwrap();
}

#[test]
fn a_thread_attaches_once_at_a_time_and_can_attach_again() {
    let (runtime, registry) = attachable_runtime();
    let first = registry.attach_worker().unwrap();
    let stale = first.context().clone();
    let error = registry.attach_worker().unwrap_err();
    assert_eq!(
        error.to_string(),
        "the thread is already an Arty worker or runs a blocking function"
    );
    drop(first);

    let second = registry.attach_worker().unwrap();
    let task = second.context().scheduler().spawn(async |_| 7);
    let mut stale_scheduler = stale.scheduler().clone();
    stale_scheduler.relocate(None, stale.thread());
    let stale_task = stale_scheduler.spawn(async |_| ());

    // The second attachment runs its task on this thread until another thread stops the runtime.
    let stopper = thread::spawn(move || {
        let value = task.join();
        let stale_result = stale_task.join();
        runtime.stop().unwrap();
        (value, stale_result)
    });
    second.run();
    let (value, stale_result) = stopper.join().unwrap();
    assert_eq!(value.unwrap(), 7);
    assert!(stale_result.unwrap_err().is_cancelled());
}

/// Hook data whose first relocation panics, as the setup of a worker can fail.
#[derive(Clone)]
struct FailFirstSetup(Arc<AtomicBool>);

impl ThreadAware for FailFirstSetup {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {
        assert!(!self.0.swap(false, Ordering::SeqCst), "worker setup failed");
    }
}

#[test]
fn a_panic_during_attach_leaves_no_worker_and_the_thread_can_attach_again() {
    let (runtime, registry) = build_attachable(
        Runtime::builder().on(HookFn::<WorkerRun, _>::new(
            FailFirstSetup(Arc::new(AtomicBool::new(true))),
            |_event, _fail| Ok(()),
        )),
        ThreadPool::new().async_workers(0),
    );

    let attach = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| registry.attach_worker()));

    let panic = attach.err().unwrap();
    assert_eq!(*panic.downcast::<&str>().unwrap(), "worker setup failed");
    assert_eq!(runtime.control().workers().len(), 0);
    let worker = registry.attach_worker().unwrap();
    assert_eq!(runtime.control().workers().len(), 1);
    drop(worker);
    runtime.stop().unwrap();
}

#[test]
fn a_worker_that_detaches_after_shutdown_reports_shutdown_for_its_tasks() {
    let (runtime, registry) = attachable_runtime();
    let worker = registry.attach_worker().unwrap();
    let pending = worker.context().scheduler().spawn(async |_| std::future::pending::<()>().await);

    // `stop` does not wait for a worker that no thread drives.
    thread::spawn(move || runtime.stop()).join().unwrap().unwrap();
    drop(worker);

    let error = pending.join().unwrap_err();
    assert!(error.is_shutdown());
    assert!(!error.is_cancelled());
}

#[test]
fn run_returns_when_shutdown_reaches_the_worker() {
    let (runtime, registry) = attachable_runtime();
    let worker = registry.attach_worker().unwrap();
    drop(worker.context().scheduler().spawn(async |cx| cx.control().shutdown()));

    worker.run();

    registry.attach_worker().unwrap_err();
    runtime.stop().unwrap();
}

#[test]
fn shutdown_that_reaches_a_worker_finishes_its_tasks_before_run_returns() {
    let (runtime, registry) = attachable_runtime();
    let worker = registry.attach_worker().unwrap();
    let task = worker.context().scheduler().spawn(async |_| std::future::pending::<()>().await);
    // Another thread starts shutdown, so that only the worker itself stops its tasks.
    let control = runtime.control().clone();
    thread::spawn(move || control.shutdown()).join().unwrap();

    worker.run();

    assert!(futures::FutureExt::now_or_never(task).unwrap().unwrap_err().is_shutdown());
    runtime.stop().unwrap();
}

#[derive(Clone)]
struct Attached(Arc<Mutex<Vec<thread::ThreadId>>>);

impl ThreadAware for Attached {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

#[test]
fn worker_run_hooks_run_on_threads_that_attach_later() {
    let attached = Attached(Arc::new(Mutex::new(Vec::new())));
    let (runtime, registry) = build_attachable(
        Runtime::builder().on(HookFn::<WorkerRun, _>::new(attached.clone(), |event, attached| {
            attached.0.lock().unwrap().push(event.thread().id());
            event.run();
            Ok(())
        })),
        ThreadPool::new().async_workers(0),
    );
    assert!(attached.0.lock().unwrap().is_empty());

    let (cx, thread) = spawn_worker(&registry);
    // The task runs inside the hook, so the hook already ran when the task ends.
    cx.scheduler().spawn(async |_| ()).join().unwrap();

    assert_eq!(*attached.0.lock().unwrap(), [thread.thread().id()]);
    runtime.stop().unwrap();
    thread.join().unwrap();
}

#[test]
fn an_attached_thread_hands_blocking_work_to_the_pool() {
    let (runtime, registry) = build_attachable(Runtime::builder(), ThreadPool::new().async_workers(0).max_blocking_threads(1));
    let (cx, worker_thread) = spawn_worker(&registry);

    let (output, blocking_thread) = cx
        .scheduler()
        .spawn(async |cx| {
            cx.scheduler()
                .spawn_blocking(|| (20 * 2 + 1, thread::current().id()))
                .await
                .expect("the runtime runs during the call")
        })
        .join()
        .unwrap();

    assert_eq!(output, 41);
    assert_ne!(blocking_thread, worker_thread.thread().id());
    runtime.stop().unwrap();
    worker_thread.join().unwrap();
}

thread_local! {
    /// Whether this thread runs a blocking function that `CallerRuns` started here.
    static RUNS_INLINE_JOB: Cell<bool> = const { Cell::new(false) };
}

/// Starts no async worker, and runs a blocking function on the thread that
/// submits it. A function that a blocking function of this pool submits goes to
/// `fallback` instead.
struct CallerRuns<P> {
    fallback: P,
}

impl<P: Pool> Pool for CallerRuns<P> {
    fn start(&self, _: &Registry) -> StartResult {
        Ok(())
    }

    fn submit_remote(&self, _task: RemoteTask) {}

    fn request_remote(&self, _request: &RemoteRequest<'_>) -> Option<RemoteTask> {
        None
    }

    fn execute_blocking(&self, task: BlockingTask) {
        if RUNS_INLINE_JOB.get() {
            self.fallback.execute_blocking(task);
        } else {
            RUNS_INLINE_JOB.set(true);
            task.run();
            RUNS_INLINE_JOB.set(false);
        }
    }
}

#[test]
fn an_attached_caller_runs_its_blocking_function_and_a_pool_runs_nested_work() {
    let (runtime, registry) = build_attachable(
        Runtime::builder(),
        CallerRuns {
            fallback: ThreadPool::new().max_blocking_threads(1),
        },
    );
    let (cx, worker_thread) = spawn_worker(&registry);

    let (outer, nested) = cx
        .scheduler()
        .spawn(async |cx| {
            let scheduler = cx.scheduler().clone();
            cx.scheduler()
                .spawn_blocking(move || {
                    let nested = scheduler.spawn_blocking(|| thread::current().id());
                    (thread::current().id(), nested.join().unwrap())
                })
                .await
                .unwrap()
        })
        .join()
        .unwrap();

    assert_eq!(outer, worker_thread.thread().id());
    assert_ne!(nested, worker_thread.thread().id());
    runtime.stop().unwrap();
    worker_thread.join().unwrap();
}

#[test]
fn a_caller_runs_pool_executes_jobs_on_the_submitting_thread() {
    let submitters = Arc::new(Mutex::new(Vec::new()));
    let runtime = Runtime::builder()
        .thread_pool(WithBlocking {
            workers: ThreadPool::new(),
            execute: {
                let submitters = Arc::clone(&submitters);
                move |job: BlockingTask| {
                    submitters.lock().unwrap().push(thread::current().id());
                    job.run();
                }
            },
        })
        .build()
        .unwrap();

    let (worker_thread, blocking_thread) = runtime
        .scheduler()
        .block_on(async |cx| {
            let blocking_thread = cx.scheduler().spawn_blocking(|| thread::current().id()).await.unwrap();
            (cx.thread().id(), blocking_thread)
        })
        .unwrap();

    assert_eq!(blocking_thread, worker_thread);
    let here = thread::current().id();
    assert_eq!(runtime.scheduler().spawn_blocking(|| thread::current().id()).join().unwrap(), here);
    assert_eq!(*submitters.lock().unwrap(), [worker_thread, here]);
    runtime.stop().unwrap();
}

#[test]
fn a_job_names_the_worker_of_the_scheduler_that_submitted_it() {
    let workers = Arc::new(Mutex::new(Vec::new()));
    let runtime = Runtime::builder()
        .thread_pool(WithBlocking {
            workers: ThreadPool::new(),
            execute: {
                let workers = Arc::clone(&workers);
                move |job: BlockingTask| {
                    workers.lock().unwrap().push(job.worker().cloned());
                    job.run();
                }
            },
        })
        .build()
        .unwrap();
    let (scheduler, worker) = runtime
        .scheduler()
        .block_on(async |cx| (cx.scheduler().clone(), cx.thread().clone()))
        .unwrap();

    // This thread is not a worker, so only the scheduler can name the worker.
    scheduler.spawn_blocking(|| ()).join().unwrap();
    runtime.scheduler().spawn_blocking(|| ()).join().unwrap();

    assert_eq!(*workers.lock().unwrap(), [Some(worker), None]);
    runtime.stop().unwrap();
}

#[test]
fn block_on_is_rejected_inside_a_job_of_a_third_party_pool() {
    // Monitoring gives each job a pool context. Without it, the job runs without one.
    let runtime = Arc::new(
        Runtime::builder()
            .monitor(MonitorPolicy::disabled())
            .thread_pool(WithBlocking {
                workers: ThreadPool::new(),
                execute: BlockingTask::run,
            })
            .build()
            .unwrap(),
    );

    let rejected = runtime
        .scheduler()
        .spawn_blocking({
            let runtime = Arc::clone(&runtime);
            move || runtime.scheduler().block_on(async |_| ()).is_err()
        })
        .join()
        .unwrap();

    assert!(rejected);
    Arc::into_inner(runtime).unwrap().stop().unwrap();
}

#[test]
fn a_blocking_function_cannot_attach_its_thread_also_after_a_nested_function_returned() {
    let (runtime, registry) = build_attachable(
        Runtime::builder(),
        WithBlocking {
            workers: ThreadPool::new(),
            execute: BlockingTask::run,
        },
    );
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();
    let inner = scheduler.clone();

    // The pool runs both functions on this thread, one inside the other.
    let attached = scheduler
        .spawn_blocking(move || {
            inner.spawn_blocking(|| ()).join().unwrap();
            registry.attach_worker().map(drop)
        })
        .join()
        .unwrap();

    assert_eq!(
        attached.unwrap_err().to_string(),
        "the thread is already an Arty worker or runs a blocking function"
    );
    runtime.stop().unwrap();
}

/// Keeps jobs until the test runs them. When the runtime drops the pool, the
/// pool runs the jobs that remain.
struct DeferredPool {
    workers: ThreadPool,
    jobs: Arc<Mutex<Vec<BlockingTask>>>,
    drops: Arc<AtomicUsize>,
}

impl Pool for DeferredPool {
    fn start(&self, registry: &Registry) -> StartResult {
        self.workers.start(registry)
    }

    fn submit_remote(&self, task: RemoteTask) {
        self.workers.submit_remote(task);
    }

    fn request_remote(&self, request: &RemoteRequest<'_>) -> Option<RemoteTask> {
        self.workers.request_remote(request)
    }

    fn execute_blocking(&self, task: BlockingTask) {
        self.jobs.lock().expect("no test thread panics while it holds the lock").push(task);
    }
}

impl Drop for DeferredPool {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
        let jobs = std::mem::take(&mut *self.jobs.lock().expect("no test thread panics while it holds the lock"));
        jobs.into_iter().for_each(BlockingTask::run);
    }
}

#[test]
fn a_pool_selects_when_jobs_run_and_a_dropped_job_is_cancelled() {
    let jobs = Arc::new(Mutex::new(Vec::new()));
    let drops = Arc::new(AtomicUsize::new(0));
    let runtime = Runtime::builder()
        .thread_pool(DeferredPool {
            workers: ThreadPool::new(),
            jobs: Arc::clone(&jobs),
            drops: Arc::clone(&drops),
        })
        .build()
        .unwrap();
    // Handles that outlive the runtime must not keep the pool alive.
    let retained_control = runtime.control().clone();
    let retained_scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let submit = || {
        let calls = Arc::clone(&calls);
        runtime.scheduler().spawn_blocking(move || calls.fetch_add(1, Ordering::SeqCst))
    };
    let (ran, dropped, late) = (submit(), submit(), submit());
    let mut taken = std::mem::take(&mut *jobs.lock().unwrap()).into_iter();

    taken.next().unwrap().run();
    drop(taken.next().unwrap());
    jobs.lock().unwrap().extend(taken);

    assert_eq!(ran.join().unwrap(), 0);
    let error = dropped.join().unwrap_err();
    assert!(error.is_cancelled());
    assert_eq!(error.to_string(), "task was cancelled while the runtime kept running");
    runtime.stop().unwrap();
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert!(late.join().unwrap_err().is_shutdown());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(retained_scheduler.spawn_blocking(|| ()).join().unwrap_err().is_shutdown());
    drop((retained_control, retained_scheduler));
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

/// Starts the async workers of a `ThreadPool`, runs each job on a new thread,
/// and reports the thread that drops the pool.
struct ReportsItsDrop {
    workers: ThreadPool,
    dropped: mpsc::Sender<thread::ThreadId>,
}

impl Pool for ReportsItsDrop {
    fn start(&self, registry: &Registry) -> StartResult {
        self.workers.start(registry)
    }

    fn submit_remote(&self, task: RemoteTask) {
        self.workers.submit_remote(task);
    }

    fn request_remote(&self, request: &RemoteRequest<'_>) -> Option<RemoteTask> {
        self.workers.request_remote(request)
    }

    fn execute_blocking(&self, task: BlockingTask) {
        drop(thread::spawn(move || task.run()));
    }
}

impl Drop for ReportsItsDrop {
    fn drop(&mut self) {
        _ = self.dropped.send(thread::current().id());
    }
}

#[test]
fn a_runtime_that_its_own_blocking_function_drops_releases_its_pool_on_a_new_thread() {
    let (dropped, pool_dropped) = mpsc::channel();
    let runtime = Runtime::builder()
        .thread_pool(ReportsItsDrop {
            workers: ThreadPool::new(),
            dropped,
        })
        .build()
        .unwrap();
    let (scheduler, worker_thread) = runtime
        .scheduler()
        .block_on(async |cx| (cx.scheduler().clone(), cx.thread().id()))
        .unwrap();
    let (reported, report) = mpsc::channel();

    // Dropping the runtime inside one of its blocking functions panics.
    drop(scheduler.spawn_blocking(move || {
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(runtime))).is_err();
        reported.send((thread::current().id(), panicked)).unwrap();
    }));
    let (blocking_thread, panicked) = report.recv().unwrap();
    drop(scheduler);
    let pool_thread = pool_dropped.recv().unwrap();

    assert!(panicked);
    assert!(![thread::current().id(), worker_thread, blocking_thread].contains(&pool_thread));
}

#[test]
fn stop_drops_the_pool_before_it_returns_also_while_a_scheduler_exists() {
    let (dropped, pool_dropped) = mpsc::channel();
    let runtime = Runtime::builder()
        .thread_pool(ReportsItsDrop {
            workers: ThreadPool::new(),
            dropped,
        })
        .build()
        .unwrap();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();

    runtime.stop().unwrap();

    assert_eq!(pool_dropped.try_recv().unwrap(), thread::current().id());
    drop(scheduler);
}

#[test]
fn a_pool_that_drops_a_job_that_owns_the_last_runtime_does_not_wait_for_itself() {
    let runtime = Runtime::builder()
        .thread_pool(WithBlocking {
            workers: ThreadPool::new(),
            execute: drop::<BlockingTask>,
        })
        .build()
        .unwrap();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();

    // The pool drops the job inside `execute_blocking`, and the job owns the runtime. The
    // runtime must not wait on this thread for the `execute_blocking` call that drops it.
    let cancelled = scheduler.spawn_blocking(move || drop(runtime));

    assert!(cancelled.join().is_err());
}

/// Runs the workers of a `ThreadPool`, and drops each placed task once `drop_tasks` is `true`.
struct DropsTasks {
    workers: ThreadPool,
    drop_tasks: Arc<AtomicBool>,
}

impl Pool for DropsTasks {
    fn start(&self, registry: &Registry) -> StartResult {
        self.workers.start(registry)
    }

    fn submit_remote(&self, task: RemoteTask) {
        if !self.drop_tasks.load(Ordering::Relaxed) {
            self.workers.submit_remote(task);
        }
    }

    fn request_remote(&self, request: &RemoteRequest<'_>) -> Option<RemoteTask> {
        self.workers.request_remote(request)
    }

    fn execute_blocking(&self, task: BlockingTask) {
        task.run();
    }
}

#[test]
fn a_pool_that_drops_a_task_that_owns_the_last_runtime_does_not_wait_for_itself() {
    let drop_tasks = Arc::new(AtomicBool::new(false));
    let runtime = Runtime::builder()
        .thread_pool(DropsTasks {
            workers: ThreadPool::new(),
            drop_tasks: Arc::clone(&drop_tasks),
        })
        .build()
        .unwrap();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();
    drop_tasks.store(true, Ordering::Relaxed);

    // The pool drops the task inside `submit_remote`, and the task owns the runtime. The
    // runtime must not wait on this thread for the `submit_remote` call that drops it.
    let cancelled = scheduler.spawn_anywhere(Unaware(runtime), |Unaware(runtime)| async move { drop(runtime) });

    assert!(cancelled.join().is_err());
}

/// A task observer that owns a runtime.
struct OwnsRuntime {
    _runtime: Runtime,
}

impl ThreadAware for OwnsRuntime {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

impl TaskObserver for OwnsRuntime {
    fn poll_start(&mut self) {}

    fn poll_end(&mut self, _outcome: Poll<()>) {}
}

#[test]
fn a_pool_that_drops_a_task_whose_observer_owns_the_last_runtime_does_not_wait_for_itself() {
    let drop_tasks = Arc::new(AtomicBool::new(false));
    let slot = Arc::new(Mutex::new(None));
    let runtime = Runtime::builder()
        .on(HookFn::<TaskSpawn, _>::new(Unaware(Arc::clone(&slot)), |event, slot| {
            let runtime = slot.0.lock().unwrap().take();
            if let Some(runtime) = runtime {
                event.observe(OwnsRuntime { _runtime: runtime });
            }
            Ok(())
        }))
        .thread_pool(DropsTasks {
            workers: ThreadPool::new(),
            drop_tasks: Arc::clone(&drop_tasks),
        })
        .build()
        .unwrap();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();
    drop_tasks.store(true, Ordering::Relaxed);
    *slot.lock().unwrap() = Some(runtime);

    // The hook moves the runtime into an observer of the task. The pool drops the task inside
    // `submit_remote`, and the runtime must not wait on this thread for that call.
    let cancelled = scheduler.spawn_anywhere(Unaware(()), |_| async {});

    assert!(cancelled.join().is_err());
}

#[test]
fn a_custom_pool_can_forward_jobs_to_a_thread_pool() {
    let fallback = ThreadPool::new().max_blocking_threads(1);
    let runtime = Runtime::builder()
        .thread_pool(WithBlocking {
            workers: ThreadPool::new(),
            execute: move |job: BlockingTask| fallback.execute_blocking(job),
        })
        .build()
        .unwrap();

    let first = runtime.scheduler().spawn_blocking(|| thread::current().id()).join().unwrap();
    let second = runtime.scheduler().spawn_blocking(|| thread::current().id()).join().unwrap();

    assert_eq!(first, second);
    assert_ne!(first, thread::current().id());
    runtime.stop().unwrap();
}

/// Keeps jobs, and forwards them to a `ThreadPool` when the runtime drops the pool.
struct ForwardWhenDropped {
    blocking: ThreadPool,
    jobs: Mutex<Vec<BlockingTask>>,
}

impl Pool for ForwardWhenDropped {
    fn start(&self, _: &Registry) -> StartResult {
        Ok(())
    }

    fn submit_remote(&self, _task: RemoteTask) {}

    fn request_remote(&self, _request: &RemoteRequest<'_>) -> Option<RemoteTask> {
        None
    }

    fn execute_blocking(&self, task: BlockingTask) {
        self.jobs.lock().expect("no test thread panics while it holds the lock").push(task);
    }
}

impl Drop for ForwardWhenDropped {
    fn drop(&mut self) {
        let jobs = std::mem::take(self.jobs.get_mut().expect("no test thread panics while it holds the lock"));
        for job in jobs {
            self.blocking.execute_blocking(job);
        }
    }
}

#[test]
fn a_job_forwarded_to_a_thread_pool_after_shutdown_is_cancelled() {
    let runtime = Runtime::builder()
        .thread_pool(ForwardWhenDropped {
            blocking: ThreadPool::new(),
            jobs: Mutex::new(Vec::new()),
        })
        .build()
        .unwrap();
    let job = runtime.scheduler().spawn_blocking(|| 7);

    // The runtime drops the pool when it stops, so the job reaches the `ThreadPool` after shutdown.
    runtime.stop().unwrap();

    assert!(job.join().unwrap_err().is_shutdown());
}

#[test]
#[cfg_attr(
    miri,
    ignore = "the unmonitored variant covers this cancellation under Miri; the native and cargo careful suites run this test"
)]
fn a_monitored_job_forwarded_to_a_thread_pool_after_shutdown_is_cancelled() {
    // With monitoring, the job carries the context of the forwarding pool to the `ThreadPool`.
    let runtime = Runtime::builder()
        .monitor(MonitorPolicy::enabled())
        .thread_pool(ForwardWhenDropped {
            blocking: ThreadPool::new(),
            jobs: Mutex::new(Vec::new()),
        })
        .build()
        .unwrap();
    let job = runtime.scheduler().spawn_blocking(|| 7);

    runtime.stop().unwrap();

    assert!(job.join().unwrap_err().is_shutdown());
}

/// Starts its `ThreadPool` twice.
struct StartsTwice(ThreadPool);

impl Pool for StartsTwice {
    fn start(&self, registry: &Registry) -> StartResult {
        self.0.start(registry)?;
        self.0.start(registry)
    }

    fn submit_remote(&self, task: RemoteTask) {
        self.0.submit_remote(task);
    }

    fn request_remote(&self, request: &RemoteRequest<'_>) -> Option<RemoteTask> {
        self.0.request_remote(request)
    }

    fn execute_blocking(&self, task: BlockingTask) {
        task.run();
    }
}

#[test]
fn a_thread_pool_starts_only_once() {
    let error = Runtime::builder().thread_pool(StartsTwice(ThreadPool::new())).build().unwrap_err();

    assert!(error.to_string().contains("a ThreadPool can start only once"), "{error}");
}

/// Starts the workers of two `ThreadPool`s, and gives every placed task to the second one.
struct TwoPools {
    first: ThreadPool,
    second: ThreadPool,
}

impl Pool for TwoPools {
    fn start(&self, registry: &Registry) -> StartResult {
        self.first.start(registry)?;
        self.second.start(registry)
    }

    fn submit_remote(&self, task: RemoteTask) {
        self.second.submit_remote(task);
    }

    fn request_remote(&self, request: &RemoteRequest<'_>) -> Option<RemoteTask> {
        self.first.request_remote(request).or_else(|| self.second.request_remote(request))
    }

    fn execute_blocking(&self, task: BlockingTask) {
        task.run();
    }
}

#[test]
fn a_thread_pool_gives_its_tasks_only_to_the_workers_that_it_started() {
    let runtime = Runtime::builder()
        .thread_pool(TwoPools {
            first: ThreadPool::new().async_workers(1),
            second: ThreadPool::new().async_workers(1),
        })
        .build()
        .unwrap();
    // The first pool starts first, so its worker comes first in attach order.
    let workers: Vec<Thread> = runtime.control().workers().collect();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();
    // Keep the worker of the second pool busy, so that the next task waits in the queue of that pool.
    let (release, gate) = mpsc::channel::<()>();
    let (entered_tx, entered) = mpsc::channel();
    let busy = runtime
        .scheduler()
        .spawn_anywhere(Unaware((gate, entered_tx)), |_, Unaware((gate, entered))| async move {
            entered.send(()).unwrap();
            gate.recv().unwrap();
        });
    entered.recv_timeout(TEST_TIMEOUT).unwrap();
    let waiting = runtime.scheduler().spawn_anywhere((), |_, ()| async { thread::current().id() });

    // The worker of the first pool asks both pools for work when it runs this task.
    scheduler.spawn_at(&workers[0], (), |()| async {}).join().unwrap();
    release.send(()).unwrap();
    busy.join().unwrap();

    assert_eq!(waiting.join().unwrap(), workers[1].id());
    runtime.stop().unwrap();
}

/// A stack size for pool threads, and the size of a stack frame that needs it.
///
/// The frame does not fit on the default stack of a Rust thread, also not when
/// mutation testing raises that default to 16 MiB with `RUST_MIN_STACK`.
const LARGE_STACK: usize = 64 * 1024 * 1024;
const LARGE_FRAME: usize = 24 * 1024 * 1024;

#[expect(
    clippy::large_stack_arrays,
    clippy::large_stack_frames,
    reason = "the frame must not fit on a default thread stack"
)]
fn use_a_large_stack_frame() -> usize {
    let buffer = [1_u8; LARGE_FRAME];
    std::hint::black_box(&buffer).len()
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Miri does not limit thread stacks; the native and cargo careful suites run this test"
)]
fn blocking_threads_use_the_stack_size_of_the_thread_pool() {
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().stack_size(LARGE_STACK))
        .build()
        .unwrap();

    let length = runtime.scheduler().spawn_blocking(use_a_large_stack_frame).join().unwrap();

    assert_eq!(length, LARGE_FRAME);
    runtime.stop().unwrap();
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Miri does not limit thread stacks; the native and cargo careful suites run this test"
)]
fn async_workers_use_the_stack_size_of_the_thread_pool() {
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().stack_size(LARGE_STACK))
        .build()
        .unwrap();

    let length = runtime.scheduler().block_on(async |_| use_a_large_stack_frame()).unwrap();

    assert_eq!(length, LARGE_FRAME);
    runtime.stop().unwrap();
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Miri cannot query processor affinity; the native and cargo careful suites run this test"
)]
fn a_thread_pool_pins_each_async_worker_and_the_worker_records_its_memory_region() {
    use many_cpus::SystemHardware;

    fn numa_node(region: u32) -> thread_aware::NumaNode {
        thread_aware::ThreadBuilder::default()
            .with_numa_node(region)
            .build(thread::current().id())
            .numa_node()
            .clone()
    }

    let (runtime, registry) = attachable_runtime();
    let (pinned, recorded, region) = runtime
        .scheduler()
        .block_on(async |cx| {
            let hardware = SystemHardware::current();
            (
                hardware.is_thread_processor_pinned(),
                cx.thread().numa_node().clone(),
                hardware.current_memory_region_id(),
            )
        })
        .unwrap();
    // This thread is not pinned, so its worker records region 0.
    let worker = registry.attach_worker().unwrap();
    let attached_node = worker.context().thread().numa_node().clone();
    drop(worker);
    runtime.stop().unwrap();

    assert!(pinned);
    assert_eq!(recorded, numa_node(region));
    assert_eq!(attached_node, numa_node(0));
}

#[cfg(all(target_os = "linux", not(miri)))]
#[test]
fn blocking_threads_do_not_inherit_the_affinity_of_a_pinned_worker() {
    use many_cpus::SystemHardware;

    fn allowed_processors() -> usize {
        SystemHardware::current()
            .all_processors()
            .to_builder()
            .where_available_for_current_thread()
            .take_all()
            .map_or(0, |processors| processors.len())
    }

    thread::spawn(|| {
        let all_processors = SystemHardware::current().all_processors();
        all_processors
            .to_builder()
            .take(std::num::NonZeroUsize::MIN)
            .unwrap()
            .pin_current_thread_to();

        let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
        let (worker, blocking) = runtime
            .scheduler()
            .block_on(async |cx| {
                let blocking = cx.scheduler().spawn_blocking(allowed_processors).await.unwrap();
                (allowed_processors(), blocking)
            })
            .unwrap();

        assert_eq!(worker, 1);
        assert_eq!(blocking, all_processors.len());
        runtime.stop().unwrap();
    })
    .join()
    .unwrap();
}

/// A thread pool whose `request_remote` panics in every call. Its thread reports how
/// `Worker::run` ended.
struct PanicsInEveryRequest(Mutex<Option<mpsc::Sender<thread::Result<()>>>>);

impl Pool for PanicsInEveryRequest {
    fn start(&self, registry: &Registry) -> StartResult {
        let registry = registry.clone();
        let report = self
            .0
            .lock()
            .expect("no test thread panics while it holds the lock")
            .take()
            .ok_or_else(|| Error::new("the runtime starts its pool once"))?;
        thread::spawn(move || {
            let worker = registry.attach_worker().expect("the runtime accepts workers while its pool starts");
            _ = report.send(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker.run())));
        });
        Ok(())
    }

    fn submit_remote(&self, _task: RemoteTask) {}

    #[expect(clippy::panic, reason = "this pool fails in every request")]
    fn request_remote(&self, _request: &RemoteRequest<'_>) -> Option<RemoteTask> {
        std::panic::panic_any("the pool fails in every request")
    }

    fn execute_blocking(&self, task: BlockingTask) {
        thread::spawn(move || task.run());
    }
}

#[test]
fn a_pool_that_panics_in_every_request_stops_the_runtime_and_the_panic_continues_on_the_worker() {
    let (report, ended) = mpsc::channel();
    let runtime = Runtime::builder()
        .thread_pool(PanicsInEveryRequest(Mutex::new(Some(report))))
        .build()
        .unwrap();

    let panic = ended.recv_timeout(TEST_TIMEOUT).unwrap().unwrap_err();

    assert_eq!(panic.downcast_ref::<&str>(), Some(&"the pool fails in every request"));
    assert_eq!(runtime.stop().unwrap_err().to_string(), "a runtime worker panicked");
}
