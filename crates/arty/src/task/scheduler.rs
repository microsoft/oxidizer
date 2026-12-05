// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::panic::Location;

use seismograph_runtime::TaskIdentity;
use thread_aware::{Thread, ThreadAware};

use crate::runtime::dispatch::{DispatcherClient, WorkerRef};
use crate::runtime::worker::asynchronous;
use crate::task::Context;
use crate::task::handle::JoinHandle;

/// Submits async tasks and blocking functions for one worker.
///
/// Get it from [`Context::scheduler`] to keep child tasks on the same worker.
/// Clones use the same worker but do not keep the runtime running. To submit
/// tasks from synchronous code, use [`RuntimeScheduler`](crate::task::RuntimeScheduler).
///
/// Relocating a scheduler changes its worker only to a ready worker of the same
/// runtime. After shutdown starts, awaiting a new task returns a
/// [`JoinError`](crate::task::JoinError) immediately. Await required results
/// before shutdown.
///
/// To preserve the caller's source location in a spawn wrapper, see
/// [Task source locations](crate::task#task-source-locations).
#[derive(Debug, Clone)]
pub struct Scheduler {
    pub(crate) dispatcher: DispatcherClient,
    binding: Binding,
}

#[derive(Debug, Clone)]
struct Binding {
    thread: Thread,
    worker: WorkerRef,
}

impl Scheduler {
    pub(crate) fn new(dispatcher: DispatcherClient, current: Thread) -> Self {
        let worker = dispatcher
            .worker(current.id())
            .expect("scheduler thread must be registered with its dispatcher");
        Self {
            dispatcher,
            binding: Binding { thread: current, worker },
        }
    }

    pub(crate) fn resolve_worker(&self, thread: &Thread) -> Option<WorkerRef> {
        self.dispatcher.owns(thread).then(|| self.dispatcher.worker(thread.id())).flatten()
    }

    pub(crate) fn relocate_to_worker(&mut self, destination: &Thread, worker: WorkerRef) {
        self.binding = Binding {
            thread: destination.clone(),
            worker,
        };
    }

    pub(crate) const fn worker(&self) -> &WorkerRef {
        &self.binding.worker
    }

    /// Submits an async task to this scheduler's worker.
    ///
    /// The factory receives a [`Context`] and creates the future on that worker,
    /// so the future need not be [`Send`]. The factory and the result must be
    /// `Send + 'static`, and the future must be `'static`. Arty does not relocate
    /// captured values or the result. To relocate data, use
    /// [`spawn_anywhere`](Self::spawn_anywhere). The [`JoinHandle`] reports panics
    /// in the factory or the future.
    ///
    /// Tasks must not block their worker. Use [`spawn_blocking`](Self::spawn_blocking)
    /// for synchronous blocking calls.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[cfg(all(feature = "macros", feature = "rt"))]
    /// # #[arty::main]
    /// # async fn main(cx: arty::task::Context) -> Result<(), arty::task::JoinError> {
    /// # use std::rc::Rc;
    /// let task = cx.scheduler().spawn(|_| {
    ///     let value = Rc::new(42);
    ///     async move { *value }
    /// });
    /// assert_eq!(task.await?, 42);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(all(feature = "macros", feature = "rt")))] fn main() {}
    /// ```
    #[track_caller]
    pub fn spawn<FF, F, R>(&self, future_factory: FF) -> JoinHandle<R>
    where
        FF: FnOnce(Context) -> F + Send + 'static,
        F: Future<Output = R> + 'static,
        R: Send + 'static,
    {
        if let Some(join_handle) = JoinHandle::try_from_shutdown(self.dispatcher.shutdown()) {
            return join_handle;
        }
        let identity = TaskIdentity::from_location(Location::caller());
        let future_factory = match self.spawn_on_current_worker(future_factory, identity) {
            Ok(join_handle) => return join_handle,
            Err(future_factory) => future_factory,
        };
        self.dispatcher.spawn_on_worker(&self.binding.worker, future_factory, identity)
    }

    fn spawn_on_current_worker<FF, F>(&self, future_factory: FF, identity: TaskIdentity) -> Result<JoinHandle<F::Output>, FF>
    where
        FF: FnOnce(Context) -> F + Send + 'static,
        F: Future + 'static,
        F::Output: Send + 'static,
    {
        asynchronous::LocalWorker::with_scheduler(|current| {
            let Some(current) = current else {
                return Err(future_factory);
            };
            if !performables::arc::Arc::ptr_eq(current.worker(), &self.binding.worker) {
                // Another worker, or a later attachment of the same thread.
                return Err(future_factory);
            }
            let options = crate::task::preparation::SpawnOptions::new(self.dispatcher.monitoring(), identity, || {
                crate::task::preparation::SpawnOptions::context(std::mem::size_of::<F>(), current.tasks().current())
            });
            let handle = current.spawn(future_factory, options);
            if !current.tasks().is_executing() {
                self.binding.worker.waker.wake_by_ref();
            }
            Ok(handle)
        })
    }

    /// Submits a task to a worker that the thread pool chooses, and relocates its data.
    ///
    /// Arty gives the task to [`Pool::submit_remote`](crate::runtime::threads::Pool::submit_remote),
    /// and the pool chooses the worker. It can choose this scheduler's worker. Arty
    /// relocates `data` from this scheduler's worker to the chosen worker before it
    /// calls `f` there. `f` is a function pointer, so pass values in `data`, for
    /// example as a tuple, instead of capturing them.
    ///
    /// The data and the result must implement [`ThreadAware`] and be `'static`. The
    /// future must be `'static` but need not be `Send`. If an Arty async worker
    /// awaits the result, Arty relocates the result to that worker. Otherwise, Arty
    /// does not relocate it.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[cfg(all(feature = "macros", feature = "rt"))]
    /// # #[arty::main]
    /// # async fn main(cx: arty::task::Context) -> Result<(), arty::task::JoinError> {
    /// cx.scheduler()
    ///     .spawn_anywhere(cx.clone(), |moved| async move {
    ///         assert_eq!(moved.thread().id(), std::thread::current().id());
    ///     })
    ///     .await?;
    /// # Ok(())
    /// # }
    /// # #[cfg(not(all(feature = "macros", feature = "rt")))] fn main() {}
    /// ```
    #[track_caller]
    pub fn spawn_anywhere<D, F, R>(&self, data: D, f: fn(D) -> F) -> JoinHandle<R>
    where
        D: ThreadAware + 'static,
        F: Future<Output = R> + 'static,
        R: ThreadAware + 'static,
    {
        let source = self.binding.thread.clone();
        self.dispatcher.place_relocating(
            move |cx| {
                let mut data = data;
                data.relocate(Some(&source), cx.thread());
                f(data)
            },
            TaskIdentity::from_location(Location::caller()),
        )
    }

    /// Submits a task to `destination` and relocates its data there.
    ///
    /// `destination` must be a worker from this runtime's
    /// [`RuntimeControl::workers`](crate::runtime::RuntimeControl::workers).
    /// Arty relocates `data` from this scheduler's worker to `destination` before
    /// it calls `f`. During shutdown, or if `destination` is invalid, Arty rejects
    /// the task.
    ///
    /// The data and the result must implement [`ThreadAware`] and be `'static`. The
    /// future must be `'static` but need not be `Send`. If an Arty async worker
    /// awaits the result, Arty relocates the result from `destination` to that
    /// worker. Otherwise, Arty does not relocate it.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[cfg(all(feature = "macros", feature = "rt"))]
    /// # #[arty::main]
    /// # async fn main(cx: arty::task::Context) -> Result<(), arty::task::JoinError> {
    /// let destination = cx.control().workers().next().unwrap();
    /// let task = cx
    ///     .scheduler()
    ///     .spawn_at(&destination, (), |()| async { std::thread::current().id() });
    /// assert_eq!(task.await?, destination.id());
    /// # Ok(())
    /// # }
    /// # #[cfg(not(all(feature = "macros", feature = "rt")))] fn main() {}
    /// ```
    #[track_caller]
    pub fn spawn_at<D, F, R>(&self, destination: &Thread, data: D, f: fn(D) -> F) -> JoinHandle<R>
    where
        D: ThreadAware + 'static,
        F: Future<Output = R> + 'static,
        R: ThreadAware + 'static,
    {
        if let Some(join_handle) = JoinHandle::try_from_shutdown(self.dispatcher.shutdown()) {
            return join_handle;
        }
        let source = self.binding.thread.clone();
        let identity = TaskIdentity::from_location(Location::caller());
        let future_factory = move |cx: Context| {
            let mut data = data;
            data.relocate(Some(&source), cx.thread());
            f(data)
        };
        self.dispatcher.with_worker(destination, |worker| match worker {
            Some(worker) => self.dispatcher.spawn_at_worker_relocating(worker, future_factory, identity),
            None => JoinHandle::invalid_destination(),
        })
    }

    /// Runs a function on a thread from a blocking pool.
    ///
    /// Use it for synchronous I/O and other calls that can stop an async worker
    /// from running tasks and timers. The function and its result must be
    /// `Send + 'static`. The runtime's blocking pool runs the function. Configure it
    /// with [`RuntimeBuilder::thread_pool`](crate::runtime::RuntimeBuilder::thread_pool).
    /// Its limits suit blocking calls, not long computations on multiple processors.
    ///
    /// The [`JoinHandle`] reports a panic in the function. The panic does not invoke
    /// the [`TaskPanic`](crate::runtime::hook::TaskPanic) hook or stop the runtime.
    /// Shutdown rejects new functions and cancels queued ones. Running functions
    /// cannot be interrupted and can finish.
    ///
    /// The function must not synchronously poll a [`JoinHandle`] of another task in
    /// its pool. This panics in the blocking pool of a [`ThreadPool`](crate::runtime::ThreadPool).
    /// [`RuntimeScheduler::block_on`](crate::task::RuntimeScheduler::block_on)
    /// also returns an error when a blocking function calls it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # #[cfg(all(feature = "macros", feature = "rt"))]
    /// # #[arty::main]
    /// # async fn main(
    /// #     cx: arty::task::Context,
    /// # ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    /// let contents = cx
    ///     .scheduler()
    ///     .spawn_blocking(|| std::fs::read_to_string("settings.toml"))
    ///     .await??;
    /// # Ok(())
    /// # }
    /// # #[cfg(not(all(feature = "macros", feature = "rt")))] fn main() {}
    /// ```
    ///
    /// The first `?` handles task failure. The second handles the file I/O error.
    #[track_caller]
    pub fn spawn_blocking<B, R>(&self, body: B) -> JoinHandle<R>
    where
        B: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        self.binding
            .worker
            .blocking_worker
            .spawn_blocking(body, TaskIdentity::from_location(Location::caller()))
    }

    #[cfg(test)]
    pub(crate) fn blocking_worker(&self) -> &performables::arc::Arc<crate::runtime::worker::blocking::Worker> {
        &self.binding.worker.blocking_worker
    }
}

impl ThreadAware for Scheduler {
    // #[gamma::skip(parameter.default_shadow, reason = "The source argument is unused; the binding and destination determine relocation.")]
    fn relocate(&mut self, _source: Option<&Thread>, destination: &Thread) {
        if self.binding.thread == *destination {
            return;
        }
        if let Some(worker) = self.resolve_worker(destination) {
            self.relocate_to_worker(destination, worker);
        }
    }
}

impl AsRef<Self> for Scheduler {
    fn as_ref(&self) -> &Self {
        self
    }
}

/// Compile-time checks that [`Scheduler::spawn_anywhere`] and [`Scheduler::spawn_at`] reject
/// results without `ThreadAware`.
///
/// ```compile_fail
/// use arty::runtime::Runtime;
///
/// struct SendOnly;
/// let runtime = Runtime::new().unwrap();
/// let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();
/// scheduler.spawn_anywhere((), |()| async { SendOnly });
/// ```
///
/// ```compile_fail
/// use arty::runtime::Runtime;
///
/// struct SendOnly;
///
/// fn example() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
///     let runtime = Runtime::new()?;
///     let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone())?;
///     let destination = runtime.scheduler().block_on(async |cx| {
///         cx.control()
///             .workers()
///             .next()
///             .ok_or_else(|| std::io::Error::other("runtime has no workers"))
///     })??;
///     scheduler.spawn_at(&destination, (), |()| async { SendOnly });
///     Ok(())
/// }
/// ```
#[cfg(doctest)]
struct ResultsMustBeThreadAware;

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Public APIs cannot inspect scheduler-registration TLS before and after teardown.
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn worker_execution_registers_the_current_scheduler() {
        let runtime = crate::runtime::Runtime::builder()
            .thread_pool(crate::runtime::ThreadPool::new().async_workers(1))
            .build()
            .unwrap();
        let registered = runtime
            .scheduler()
            .block_on(async |_| {
                assert!(asynchronous::LocalWorker::is_current());
                asynchronous::LocalWorker::has_scheduler_context()
            })
            .unwrap();

        assert!(registered);
        runtime.stop().unwrap();
    }

    #[test]
    fn worker_marker_remains_active_after_scheduler_context_is_cleared() {
        struct DropProbe(mpsc::Sender<(bool, bool)>);

        impl Drop for DropProbe {
            fn drop(&mut self) {
                self.0
                    .send((
                        !asynchronous::LocalWorker::has_scheduler_context(),
                        asynchronous::LocalWorker::is_current(),
                    ))
                    .unwrap();
            }
        }

        let runtime = crate::runtime::Runtime::builder()
            .thread_pool(crate::runtime::ThreadPool::new().async_workers(1))
            .build()
            .unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (cleared_tx, cleared_rx) = mpsc::channel();

        runtime
            .scheduler()
            .block_on(async move |cx| {
                let task = cx.scheduler().spawn(move |_| async move {
                    started_tx.send(()).unwrap();
                    let _probe = DropProbe(cleared_tx);
                    std::future::pending::<()>().await;
                });
                drop(task);
            })
            .unwrap();

        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        runtime.stop().unwrap();
        assert_eq!(cleared_rx.recv_timeout(Duration::from_secs(5)).unwrap(), (true, true));
    }
}
