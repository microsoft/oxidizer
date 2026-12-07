// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::runtime::threads::{BlockingTask, RemoteTask, ThreadError, ThreadRegistry, WorkRequest};

/// Provides the threads of a runtime, and decides where placed tasks run.
///
/// An async worker is a thread that runs async tasks. In [`start`](Self::start), the pool makes
/// threads async workers with [`ThreadRegistry::attach_worker`], and each of them then calls
/// [`Worker::run`](crate::runtime::threads::Worker::run). The pool can keep the registry and attach
/// more threads later.
///
/// Tasks from `spawn_anywhere` and [`RuntimeScheduler::block_on`](crate::task::RuntimeScheduler::block_on)
/// reach the pool as [`RemoteTask`]s in [`submit_remote`](Self::submit_remote), and workers ask for
/// them with [`request_remote`](Self::request_remote). Tasks from `spawn` and
/// [`spawn_at`](crate::task::Scheduler::spawn_at) do not pass through the pool. Functions from
/// `spawn_blocking` reach the pool as [`BlockingTask`]s in [`execute_blocking`](Self::execute_blocking).
///
/// Register a pool with [`RuntimeBuilder::thread_pool`](crate::runtime::RuntimeBuilder::thread_pool).
/// [`ThreadPool`](crate::runtime::ThreadPool) is the default. The runtime drops the pool after it
/// stops, when every worker returned from `run` and every call into the pool returned. Release the
/// threads of the pool in its `Drop` implementation. If a worker or a blocking function drops the
/// runtime, the pool drops on a new thread.
///
/// On Linux, a thread that `execute_blocking` creates inherits the processor affinity of the calling
/// worker. Set its affinity yourself, so that it does not share the processor of that worker.
///
/// # Examples
///
/// One async worker runs all placed tasks, and each blocking function runs on a new thread:
///
/// ```
/// # use std::collections::VecDeque;
/// # use std::error::Error;
/// # use std::sync::Mutex;
/// # use std::task::Waker;
/// # use std::thread;
/// #
/// # use arty::runtime::Runtime;
/// use arty::runtime::threads::{
///     BlockingTask, Pool, RemoteTask, ThreadError, ThreadRegistry, WorkRequest,
/// };
///
/// #[derive(Default)]
/// struct OneWorker(Mutex<(VecDeque<RemoteTask>, Option<Waker>)>);
///
/// impl Pool for OneWorker {
///     fn start(&self, registry: &ThreadRegistry) -> Result<(), ThreadError> {
///         let registry = registry.clone();
///         thread::spawn(move || {
///             // A runtime that stops before the thread attaches rejects the thread.
///             if let Ok(worker) = registry.attach_worker() {
///                 worker.run();
///             }
///         });
///         Ok(())
///     }
///
///     fn submit_remote(&self, task: RemoteTask) {
///         let (tasks, waker) = &mut *self.0.lock().unwrap();
///         tasks.push_back(task);
///         if let Some(waker) = waker {
///             waker.wake_by_ref();
///         }
///     }
///
///     fn request_remote(&self, request: &WorkRequest<'_>) -> Option<RemoteTask> {
///         let (tasks, waker) = &mut *self.0.lock().unwrap();
///         *waker = Some(request.waker().clone());
///         tasks.pop_front()
///     }
///
///     fn execute_blocking(&self, task: BlockingTask) {
///         thread::spawn(move || task.run());
///     }
/// }
///
/// let runtime = Runtime::builder()
///     .thread_pool(OneWorker::default())
///     .build()?;
/// assert_eq!(runtime.scheduler().block_on(async |_| 42)?, 42);
/// # Ok::<(), Box<dyn Error>>(())
/// ```
pub trait Pool: Send + Sync + 'static {
    /// Starts the async workers.
    ///
    /// [`RuntimeBuilder::build`](crate::runtime::RuntimeBuilder::build) calls this once, and returns
    /// the runtime when this method returns. Workers can attach before or after that. A worker that
    /// attached already runs tasks, so the other methods can run before `start` returns.
    ///
    /// # Errors
    ///
    /// If the pool cannot start, return a [`ThreadError`]. `build` then stops the workers that
    /// attached, drops the pool, and returns an [`Error`](crate::runtime::Error) with the message
    /// and the source of that error.
    fn start(&self, registry: &ThreadRegistry) -> Result<(), ThreadError>;

    /// Takes a task that the runtime places, and decides which worker runs it.
    ///
    /// Arty calls this method on the thread that spawns the task, often a worker, so return quickly.
    /// Keep the task until [`request_remote`](Self::request_remote) returns it. If the worker that
    /// must run it sleeps, wake it with [`WorkRequest::waker`] or
    /// [`Worker::waker`](crate::runtime::threads::Worker::waker).
    ///
    /// Dropping the task cancels it. A panic continues in the code that spawned the task.
    fn submit_remote(&self, task: RemoteTask);

    /// Returns the next task for the worker that asks, or `None`.
    ///
    /// Each worker calls this method on its own thread at the start of each cycle and before it
    /// sleeps, and again after each task that it receives, up to a limit for each cycle. The worker
    /// runs no task during the call, so return quickly and do not block. All workers call this method
    /// all the time, so avoid a lock that they share. Find the queue of the worker through
    /// [`WorkRequest::thread`] or a thread-local value instead.
    ///
    /// When runtime shutdown reaches a worker, the worker calls this method until it returns `None`,
    /// and cancels the tasks that it receives. Tasks that the pool keeps after that are cancelled when
    /// the runtime drops the pool.
    ///
    /// If this method panics, the runtime stops, and the panic continues on the thread of the worker.
    /// That worker does not call the pool again, and the tasks that the pool keeps are cancelled
    /// when the runtime drops the pool.
    fn request_remote(&self, request: &WorkRequest<'_>) -> Option<RemoteTask>;

    /// Takes one function from `spawn_blocking`.
    ///
    /// Arty calls this method on the thread that calls `spawn_blocking`, usually a worker, so return
    /// quickly. Run the task with [`BlockingTask::run`] on a dedicated blocking thread, now or later.
    /// Do not run [`BlockingTask::run`] inline on an attached Arty async worker thread: running
    /// blocking work on an async worker is an anti-pattern that stalls polling and interferes with
    /// worker lifecycle monitoring. Dropping the task cancels it, and its `JoinHandle` reports
    /// [`JoinError::is_cancelled`](crate::task::JoinError::is_cancelled). If runtime shutdown started
    /// before the drop, for example because the pool keeps the task until the runtime drops the pool,
    /// the `JoinHandle` reports [`JoinError::is_shutdown`](crate::task::JoinError::is_shutdown) instead.
    fn execute_blocking(&self, task: BlockingTask);
}
