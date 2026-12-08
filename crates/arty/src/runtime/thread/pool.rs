// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::runtime::thread::{BlockingTask, Error, Registry, RemoteRequest, RemoteTask};

/// Provides the threads of a runtime and places remote tasks.
///
/// Configure a custom pool on [`RuntimeBuilder`](crate::runtime::RuntimeBuilder) with
/// [`thread_pool`](crate::runtime::RuntimeBuilder::thread_pool).
/// [`ThreadPool`](crate::runtime::ThreadPool) is the default.
///
/// In [`start`](Self::start), attach worker threads through [`Registry`] and drive each returned
/// [`Worker`](crate::runtime::thread::Worker) with [`run`](crate::runtime::thread::Worker::run).
/// The pool can keep the [`Registry`] to attach more threads later. Placed async tasks arrive in
/// [`submit_remote`](Self::submit_remote), workers pull them through
/// [`request_remote`](Self::request_remote), and blocking functions arrive in
/// [`execute_blocking`](Self::execute_blocking).
///
/// The runtime drops the pool during shutdown after every
/// [`run`](crate::runtime::thread::Worker::run) and pool call returns. Release pool threads in
/// `Drop`.
///
/// # Examples
///
/// ```
/// # use std::collections::VecDeque;
/// # use std::sync::Mutex;
/// # use std::task::Waker;
/// # use arty::runtime::Runtime;
/// # use arty::runtime::thread::{self, BlockingTask, Pool, Registry, RemoteRequest, RemoteTask};
/// # #[derive(Default)]
/// # struct MyPool(Mutex<(VecDeque<RemoteTask>, Option<Waker>)>);
/// # impl MyPool {
/// #     fn enqueue(&self, task: RemoteTask) {
/// #         let (tasks, waker) = &mut *self.0.lock().unwrap();
/// #         tasks.push_back(task);
/// #         if let Some(waker) = waker {
/// #             waker.wake_by_ref();
/// #         }
/// #     }
/// #     fn dequeue(&self, request: &RemoteRequest<'_>) -> Option<RemoteTask> {
/// #         let (tasks, waker) = &mut *self.0.lock().unwrap();
/// #         *waker = Some(request.waker().clone());
/// #         tasks.pop_front()
/// #     }
/// # }
/// impl Pool for MyPool {
///     fn start(&self, registry: &Registry) -> Result<(), thread::Error> {
///         let registry = registry.clone();
///         std::thread::spawn(move || {
///             if let Ok(worker) = registry.attach_worker() { worker.run(); }
///         });
///         Ok(())
///     }
///
///     fn submit_remote(&self, task: RemoteTask) {
///         self.enqueue(task); // Store `task` and wake a worker.
///     }
///
///     fn request_remote(&self, request: &RemoteRequest<'_>) -> Option<RemoteTask> {
///         self.dequeue(request) // Save `request.waker()` and return a task.
///     }
///
///     fn execute_blocking(&self, task: BlockingTask) {
///         std::thread::spawn(move || task.run());
///     }
/// }
///
/// let runtime = Runtime::builder().thread_pool(MyPool::default()).build()?;
/// # assert_eq!(runtime.scheduler().block_on(async |_| 42)?, 42);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub trait Pool: Send + Sync + 'static {
    /// Starts the async workers.
    ///
    /// Called once while building the runtime. Attached workers can call other pool methods before
    /// `start` returns.
    ///
    /// # Errors
    ///
    /// Return an [`Error`] if startup fails. Startup then stops attached workers and fails.
    fn start(&self, registry: &Registry) -> Result<(), Error>;

    /// Queues a placed task for an async worker.
    ///
    /// Return quickly and do not block. Keep the task until [`request_remote`](Self::request_remote)
    /// returns it, and wake a sleeping worker through the waker provided by [`RemoteRequest`] or
    /// [`Worker`](crate::runtime::thread::Worker). Dropping the task cancels it.
    fn submit_remote(&self, task: RemoteTask);

    /// Returns the next placed task for the requesting worker, or `None`.
    ///
    /// Each worker calls this on its own thread when looking for work. Return quickly and do not
    /// block. During shutdown, workers drain this method to cancel remaining tasks.
    fn request_remote(&self, request: &RemoteRequest<'_>) -> Option<RemoteTask>;

    /// Runs a blocking function from `spawn_blocking`.
    ///
    /// Return quickly and do not block. Call [`run`](BlockingTask::run) on a dedicated blocking
    /// thread, not inline on an attached Arty async worker thread. Dropping the task cancels it.
    fn execute_blocking(&self, task: BlockingTask);
}
