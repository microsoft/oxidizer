// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::runtime::RuntimeControl;
use crate::runtime::builder::RuntimeBuilder;
use crate::runtime::dispatch::DispatcherClient;
use crate::runtime::error::Error;
use crate::runtime::threads::ThreadRegistry;
use crate::task::RuntimeScheduler;

/// Owns an Arty runtime, its thread pool, and its shutdown.
///
/// Use this type to run async tasks from synchronous code. Submit tasks or block on them through
/// [`scheduler`](Self::scheduler). When the required tasks finish, call [`stop`](Self::stop).
/// Schedulers and [`Context`](crate::task::Context) values do not keep the runtime running after
/// this value is dropped.
///
/// # Drop
///
/// Dropping this value [shuts down](crate::runtime#shutdown) the runtime and waits like
/// [`stop`](Self::stop), but it cannot return shutdown errors. It waits only for threads that run
/// an async worker in [`Worker::run`](crate::runtime::threads::Worker::run) at that time. A worker
/// that did not run yet stops when its thread calls `run` or drops its
/// [`Worker`](crate::runtime::threads::Worker).
///
/// Dropping this value in an Arty task, on a blocking worker, or on an attached thread panics.
/// Keep it on a thread that is not an Arty worker. From worker code, use
/// [`RuntimeControl::shutdown`](crate::runtime::RuntimeControl::shutdown).
///
/// # Examples
///
/// ```
/// # use arty::runtime::Runtime;
/// let runtime = Runtime::new()?;
/// let answer = runtime.scheduler().block_on(async |_| 42)?;
/// assert_eq!(answer, 42);
/// runtime.stop()?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(derive_more::Debug)]
pub struct Runtime {
    scheduler: RuntimeScheduler,
    control: RuntimeControl,
    registry: ThreadRegistry,
    shutdown_on_drop: bool,
}

impl Runtime {
    /// Creates and starts a runtime with the [default configuration](crate::runtime#defaults).
    ///
    /// Equivalent to [`Runtime::builder().build()`](RuntimeBuilder::build).
    ///
    /// # Errors
    ///
    /// See [`RuntimeBuilder::build`]. The default worker count and blocking-pool limit are valid.
    ///
    /// # Panics
    ///
    /// Panics if worker creation or initialization fails.
    pub fn new() -> Result<Self, Error> {
        RuntimeBuilder::new().build()
    }

    /// Returns a [`RuntimeBuilder`] that configures a runtime before its workers start.
    #[must_use]
    pub fn builder() -> RuntimeBuilder {
        RuntimeBuilder::new()
    }

    /// Borrows the scheduler that lets the thread pool choose a worker for new tasks.
    ///
    /// Use it to submit tasks from outside the runtime. Inside a task,
    /// [`Context::scheduler`](crate::task::Context::scheduler) keeps child tasks on the worker of
    /// their parent.
    #[must_use]
    #[inline]
    pub fn scheduler(&self) -> &RuntimeScheduler {
        &self.scheduler
    }

    /// Borrows runtime-wide control: list workers, register hooks, and request shutdown.
    ///
    /// Inside a task, use [`Context::control`](crate::task::Context::control).
    #[must_use]
    #[inline]
    pub fn control(&self) -> &RuntimeControl {
        &self.control
    }

    /// Borrows the thread registry, which the runtime passes to `Pool::start`.
    pub(crate) const fn registry(&self) -> &ThreadRegistry {
        &self.registry
    }

    /// Returns the runtime's monitoring handle for collection tests.
    ///
    /// Returns `None` when monitoring is disabled. Capture from a separate
    /// thread, not from an Arty worker that must answer the collection request.
    /// This does not change the process-wide recorder.
    #[cfg(all(test, not(miri)))]
    #[must_use]
    pub(crate) fn monitoring(&self) -> seismograph_runtime::Runtime {
        self.scheduler.dispatcher.monitoring().clone()
    }

    /// Takes ownership of this runtime, requests shutdown, and waits for its workers to stop.
    ///
    /// `Ok(())` means that shutdown is complete. See [Shutdown](crate::runtime#shutdown) for what
    /// shutdown cancels. To request shutdown without taking ownership or waiting, use
    /// [`RuntimeControl::shutdown`](crate::runtime::RuntimeControl::shutdown).
    ///
    /// # Errors
    ///
    /// Returns an error if a worker panicked, a hook callback returned an error, or an I/O driver
    /// failed during startup or normal operation. I/O driver shutdown failures and monitoring
    /// teardown add no error. It reports a failure only after all workers stop. To receive a task
    /// failure, await its [`JoinHandle`](crate::task::JoinHandle).
    ///
    /// # Panics
    ///
    /// Panics if called from an Arty task, a blocking worker, or an attached thread. Worker code
    /// must use [`RuntimeControl::shutdown`](crate::runtime::RuntimeControl::shutdown).
    pub fn stop(mut self) -> Result<(), Error> {
        // #[gamma::skip(call.replace_with_default, call_result.default, tag = "timeout", reason = "December 1 campaign: this mutation exceeded the test timeout")]
        self.stop_with(on_runtime_thread(), Self::wait)
    }

    // #[gamma::skip(parameter.default_shadow, tag = "timeout", reason = "The November 4 afternoon campaign timed out when resetting current_worker made a worker try to join itself.")]
    fn stop_with(&mut self, current_worker: bool, wait: impl FnOnce(&mut Self) -> Result<(), Error>) -> Result<(), Error> {
        let cause = self.scheduler.dispatcher.stop(arty_executor::ShutdownCause::default());
        if
        // #[gamma::skip(cond.always_false, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        current_worker {
            crate::runtime::worker::asynchronous::LocalWorker::begin_executor_shutdown(&self.scheduler.dispatcher, cause);
            self.shutdown_on_drop = false;
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            panic_shutdown_from_worker("Runtime::stop");
        }
        self.shutdown_on_drop = false;
        wait(self)
    }

    fn wait(&mut self) -> Result<(), Error> {
        let core = performables::arc::Arc::clone(self.scheduler.dispatcher.core());
        // Threads that drive a worker stop it on their own thread. A worker that
        // no thread drives stops when its thread drives it again or drops it.
        // #[gamma::skip(stmt.delete_call, reason = "Without the wait, stop can return before a thread leaves run or attach; no test can observe that order without timing.")]
        core.wait_until_idle();
        // Dropping the pool releases its threads. A `ThreadPool` joins its async
        // worker threads here.
        // #[gamma::skip(stmt.delete_call, reason = "For an application pool, shutdown_blocking releases the same pool next. A ThreadPool joins worker threads that already left run, and no test can observe that join without timing.")]
        core.pool().release();
        core.shutdown_blocking();
        self.scheduler.dispatcher.release_retained_hooks();
        self.scheduler.dispatcher.finish_monitoring();
        if let Some(error) = self.scheduler.dispatcher.shutdown().error().or_else(|| core.failure()) {
            return Err(Error::shutdown_failure(error));
        }
        Ok(())
    }

    pub(crate) fn with_dispatcher(dispatcher: DispatcherClient) -> Self {
        Self {
            control: RuntimeControl::new(dispatcher.clone()),
            registry: ThreadRegistry::new(dispatcher.clone()),
            scheduler: RuntimeScheduler::new(dispatcher),
            shutdown_on_drop: true,
        }
    }

    /// Drops the thread pool on a new thread, because the pool can wait for the calling thread.
    ///
    /// For example, a `ThreadPool` joins its async worker threads, which
    /// include the calling thread when an async worker drops the runtime.
    #[cold]
    fn release_pool_elsewhere(&self) {
        let core = performables::arc::Arc::clone(self.scheduler.dispatcher.core());
        // If no thread starts, the pool leaks instead of a drop that can wait forever.
        let pool = std::mem::ManuallyDrop::new(std::sync::Arc::clone(core.pool()));
        // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "December 1 campaign: this mutation exceeded the test timeout")]
        _ = std::thread::Builder::new().spawn(move || {
            let pool = std::mem::ManuallyDrop::into_inner(pool);
            // The pool drops only after every worker stopped and every call into the pool returned.
            // #[gamma::skip(stmt.delete_call, reason = "Without the wait, the pool can drop before a worker stops; no test can observe that order without timing.")]
            core.wait_until_idle();
            pool.release();
        });
    }
}

/// Returns whether the calling thread is an Arty async worker or runs a blocking function.
fn on_runtime_thread() -> bool {
    // #[gamma::skip(logical.or_remove_right, tag = "timeout", reason = "Without the blocking check, a runtime that a blocking function drops waits for that function, so the regression test hangs.")]
    crate::runtime::worker::WorkerMarker::is_current() || crate::runtime::threads::BlockingTask::is_running_here()
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let on_runtime_thread = on_runtime_thread();
        // #[gamma::skip(cond.always_true, reason = "Off a runtime thread, both this thread and the new thread release the pool, and a race decides which drops it.")]
        if on_runtime_thread {
            self.release_pool_elsewhere();
        }
        if !self.shutdown_on_drop {
            return;
        }

        let cause = self.scheduler.dispatcher.stop(arty_executor::ShutdownCause::default());
        if on_runtime_thread {
            crate::runtime::worker::asynchronous::LocalWorker::begin_executor_shutdown(&self.scheduler.dispatcher, cause);
            // #[gamma::skip(cond.always_false, tag = "oom", reason = "The November 4 afternoon campaign exceeded its memory limit when this guard no longer prevented another panic during worker unwinding.")]
            if std::thread::panicking() {
                return;
            }
            panic_shutdown_from_worker("Runtime drop");
        }
        let _ = self.wait();
    }
}

#[cold]
#[inline(never)]
#[expect(clippy::panic, reason = "runtime ownership on a worker is a programming error")]
fn panic_shutdown_from_worker(operation: &str) -> ! {
    panic!("{operation} cannot run on an Arty worker; use RuntimeControl::shutdown")
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
// These checks inject runtime failures or join a worker thread after consuming the runtime.
mod tests {
    #[test]
    fn worker_stop_disarms_drop_shutdown_before_reporting_the_programming_error() {
        let shutdown = crate::runtime::shutdown::Shutdown::default();
        let endpoint = worker_endpoint(
            crate::runtime::worker::asynchronous::command_channel().0,
            Waker::noop().clone(),
            ThreadBuilder::default().build(thread::current().id()),
            Worker::new(
                Pool::new(
                    crate::runtime::config::RuntimeName::default(),
                    None,
                    None,
                    crate::runtime::monitoring::LateWorkers::closed(),
                ),
                shutdown.clone(),
                seismograph_runtime::Runtime::disabled(""),
            ),
        );
        let dispatcher = DispatcherClient::new(DispatcherCore::new(nonempty::NonEmpty::new(endpoint), shutdown, Vec::new(), None));
        let mut runtime = Runtime::with_dispatcher(dispatcher);
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            runtime.stop_with(true, |_| panic!("worker stop must not join its own workers"))
        }));
        let armed = runtime.shutdown_on_drop;
        runtime.shutdown_on_drop = false;
        _ = panic.unwrap_err();
        assert!(!armed);
    }

    use std::future::poll_fn;
    use std::sync::{Arc as StdArc, Mutex};
    use std::task::{Poll, Waker};
    use std::thread;

    use performables::sync::channel;
    use thread_aware::ThreadBuilder;

    use super::*;
    use crate::runtime::ThreadPool;
    use crate::runtime::dispatch::DispatcherCore;
    use crate::runtime::testing::{JobQueue, worker_endpoint};
    use crate::runtime::threads::{RemoteTask, ThreadError, WorkRequest};
    use crate::runtime::worker::blocking::{Pool, Worker};
    use crate::task::JoinError;

    #[test]
    fn authoritative_shutdown_failure_precedes_later_failures() {
        let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(0)).build().unwrap();
        let dispatcher = runtime.scheduler().dispatcher.clone();
        dispatcher.stop(Error::new(std::io::Error::other("first runtime failure")).into_shutdown_cause());
        dispatcher.stop(Error::worker_panicked().into_shutdown_cause());

        assert_eq!(runtime.stop().unwrap_err().to_string(), "first runtime failure");
    }

    #[test]
    fn task_worker_stop_panics() {
        let (runtime, joiner) = single_worker_runtime();
        let scheduler = worker_scheduler(&runtime);

        let error = scheduler.spawn(async move |_| runtime.stop()).join().unwrap_err();

        assert_programming_error(error, "Runtime::stop");
        joiner.join();
    }

    #[test]
    fn ignored_task_worker_stop_skips_a_later_active_task() {
        let (runtime, joiner) = single_worker_runtime_with(crate::runtime::hook::TaskPanic::ignore());
        let scheduler = worker_scheduler(&runtime);
        let (stopper_initialized, stopper_waker) = channel::unbounded();
        let (later_initialized, later_waker) = channel::unbounded();
        let invoked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let invoked_by_task = std::sync::Arc::clone(&invoked);
        let stopper = scheduler.spawn(move |_| {
            let mut runtime = Some(runtime);
            let mut initialized = Some(stopper_initialized);
            poll_fn(move |cx| {
                if let Some(initialized) = initialized.take() {
                    initialized.send(cx.waker().clone()).unwrap();
                    return Poll::<Result<(), Error>>::Pending;
                }
                runtime.take().unwrap().stop()?;
                Poll::Ready(Ok(()))
            })
        });
        let later = scheduler.spawn(move |_| {
            let mut initialized = Some(later_initialized);
            poll_fn(move |cx| {
                if let Some(initialized) = initialized.take() {
                    initialized.send(cx.waker().clone()).unwrap();
                    return Poll::Pending;
                }
                invoked_by_task.store(true, std::sync::atomic::Ordering::Release);
                Poll::Ready(())
            })
        });
        let stopper_waker = stopper_waker.recv().unwrap();
        let later_waker = later_waker.recv().unwrap();

        scheduler
            .spawn(move |_| async move {
                stopper_waker.wake_by_ref();
                later_waker.wake_by_ref();
            })
            .join()
            .unwrap();

        assert_programming_error(stopper.join().unwrap_err(), "Runtime::stop");
        assert!(later.join().unwrap_err().is_shutdown());
        assert!(!invoked.load(std::sync::atomic::Ordering::Acquire));
        joiner.join();
    }

    #[test]
    fn ignored_task_worker_drop_skips_a_later_active_task() {
        let (runtime, joiner) = single_worker_runtime_with(crate::runtime::hook::TaskPanic::ignore());
        let scheduler = worker_scheduler(&runtime);
        let (stopper_initialized, stopper_waker) = channel::unbounded();
        let (later_initialized, later_waker) = channel::unbounded();
        let invoked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let invoked_by_task = std::sync::Arc::clone(&invoked);
        let stopper = scheduler.spawn(move |_| {
            let mut runtime = Some(runtime);
            let mut initialized = Some(stopper_initialized);
            poll_fn(move |cx| {
                if let Some(initialized) = initialized.take() {
                    initialized.send(cx.waker().clone()).unwrap();
                    return Poll::Pending;
                }
                drop(runtime.take());
                Poll::Ready(())
            })
        });
        let later = scheduler.spawn(move |_| {
            let mut initialized = Some(later_initialized);
            poll_fn(move |cx| {
                if let Some(initialized) = initialized.take() {
                    initialized.send(cx.waker().clone()).unwrap();
                    return Poll::Pending;
                }
                invoked_by_task.store(true, std::sync::atomic::Ordering::Release);
                Poll::Ready(())
            })
        });
        let stopper_waker = stopper_waker.recv().unwrap();
        let later_waker = later_waker.recv().unwrap();

        scheduler
            .spawn(move |_| async move {
                stopper_waker.wake_by_ref();
                later_waker.wake_by_ref();
            })
            .join()
            .unwrap();

        assert_programming_error(stopper.join().unwrap_err(), "Runtime drop");
        assert!(later.join().unwrap_err().is_shutdown());
        assert!(!invoked.load(std::sync::atomic::Ordering::Acquire));
        joiner.join();
    }

    #[test]
    fn blocking_worker_stop_panics() {
        let (runtime, joiner) = single_worker_runtime();
        let scheduler = worker_scheduler(&runtime);

        let error = scheduler.spawn_blocking(move || runtime.stop()).join().unwrap_err();

        assert_programming_error(error, "Runtime::stop");
        joiner.join();
    }

    #[test]
    fn task_worker_owner_drop_panics() {
        let (runtime, joiner) = single_worker_runtime();
        let scheduler = worker_scheduler(&runtime);

        let error = scheduler.spawn(async move |_| drop(runtime)).join().unwrap_err();

        assert_programming_error(error, "Runtime drop");
        joiner.join();
    }

    #[test]
    fn blocking_worker_owner_drop_panics() {
        let (runtime, joiner) = single_worker_runtime();
        let scheduler = worker_scheduler(&runtime);

        let error = scheduler.spawn_blocking(move || drop(runtime)).join().unwrap_err();

        assert_programming_error(error, "Runtime drop");
        joiner.join();
    }

    fn assert_programming_error(error: JoinError, operation: &str) {
        assert!(error.is_panic());
        let panic = error.into_panic().expect("the join error was checked as a panic");
        let message = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .expect("runtime ownership panic uses a string payload");
        assert!(message.contains(operation));
        assert!(message.contains("RuntimeControl::shutdown"));
    }

    fn worker_scheduler(runtime: &Runtime) -> crate::task::Scheduler {
        runtime
            .scheduler()
            .spawn_anywhere((), |cx, ()| async move { cx.scheduler().clone() })
            .join()
            .unwrap()
    }

    /// Joins the worker thread of a runtime that a test consumed.
    struct WorkerThread(StdArc<Mutex<Option<thread::JoinHandle<()>>>>);

    impl WorkerThread {
        fn join(self) {
            self.0.lock().unwrap().take().unwrap().join().unwrap();
        }
    }

    fn single_worker_runtime() -> (Runtime, WorkerThread) {
        single_worker_runtime_with(crate::runtime::hook::TaskPanic::shutdown())
    }

    /// Starts one member worker on a thread that the test can join after the runtime is gone.
    ///
    /// Blocking functions run on a `ThreadPool` with one blocking thread.
    struct SingleWorker {
        thread: StdArc<Mutex<Option<thread::JoinHandle<()>>>>,
        blocking: ThreadPool,
        jobs: StdArc<JobQueue>,
    }

    impl crate::runtime::threads::Pool for SingleWorker {
        fn start(&self, registry: &ThreadRegistry) -> Result<(), ThreadError> {
            let registry = registry.clone();
            let jobs = StdArc::clone(&self.jobs);
            let (attached_tx, attached_rx) = std::sync::mpsc::channel();
            let thread = thread::spawn(move || {
                let worker = registry.attach_worker().unwrap();
                jobs.register(worker.waker());
                attached_tx.send(()).unwrap();
                drop(attached_tx);
                worker.run();
            });
            *self.thread.lock().unwrap() = Some(thread);
            attached_rx.recv().map_err(ThreadError::new)?;
            Ok(())
        }

        fn submit_remote(&self, task: RemoteTask) {
            self.jobs.submit_remote(task);
        }

        fn request_remote(&self, _request: &WorkRequest<'_>) -> Option<RemoteTask> {
            self.jobs.next()
        }

        fn execute_blocking(&self, task: crate::runtime::threads::BlockingTask) {
            self.blocking.execute_blocking(task);
        }
    }

    fn single_worker_runtime_with(
        panic: impl Into<crate::runtime::hook::HookFn<crate::runtime::hook::TaskPanic, ()>>,
    ) -> (Runtime, WorkerThread) {
        let slot = StdArc::new(Mutex::new(None));
        let runtime = Runtime::builder()
            .thread_pool(SingleWorker {
                thread: StdArc::clone(&slot),
                blocking: ThreadPool::new().max_blocking_threads(1),
                jobs: StdArc::default(),
            })
            .on(panic)
            .build()
            .unwrap();
        (runtime, WorkerThread(slot))
    }
}
