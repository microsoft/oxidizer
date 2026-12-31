// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::panic::Location;

use seismograph_runtime::TaskIdentity;
use thread_aware::{Thread, ThreadAware};

use crate::runtime::dispatch::{DispatcherClient, WorkerRef};
use crate::runtime::worker::LocalWorker;
use crate::task::Context;
use crate::task::handle::JoinHandle;

/// Submits async tasks and blocking functions for one worker.
///
/// Obtain one from [`Context`]. Clones target the same worker and do not keep the runtime running.
/// Relocating a scheduler rebinds it only to another worker of the same runtime.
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

    /// Spawns an async task on this scheduler's worker.
    ///
    /// The factory runs on that worker, so the returned future can be non-[`Send`].
    /// On that worker, Arty can call the factory before `spawn` returns.
    /// Nested `spawn` calls inside a factory can therefore run on the same stack,
    /// so avoid deep synchronous spawn chains inside factories.
    /// From another thread, Arty queues the factory for the worker.
    /// Arty does not relocate captured values or the result.
    /// Use [`spawn_blocking`](Self::spawn_blocking) for blocking calls.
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
        let identity = TaskIdentity::from_location(Location::caller());
        match LocalWorker::try_spawn(&self.binding.worker, future_factory, identity) {
            Ok(join_handle) => join_handle,
            Err(future_factory) => self
                .dispatcher
                .core()
                .spawn_remote(Some(&self.binding.worker), future_factory, identity),
        }
    }

    /// Spawns a task on a worker that the thread pool chooses, and relocates `data` and the result.
    ///
    /// Arty relocates `data` from this scheduler's worker to the chosen worker before calling `f`.
    /// When an Arty worker awaits the [`JoinHandle`], Arty relocates the result to that worker.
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
        self.spawn_relocating(None, data, f, TaskIdentity::from_location(Location::caller()))
    }

    /// Spawns a task on `destination`, and relocates `data` and the result.
    ///
    /// `destination` must be a worker listed by [`RuntimeControl`](crate::runtime::RuntimeControl).
    /// Otherwise the [`JoinHandle`] reports an invalid destination. Arty relocates `data` to
    /// `destination` before calling `f`, and relocates the result to any Arty worker that awaits
    /// it.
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
        let identity = TaskIdentity::from_location(Location::caller());
        self.dispatcher.with_worker(destination, |worker| match worker {
            Some(worker) => self.spawn_relocating(Some(worker), data, f, identity),
            None => JoinHandle::try_from_shutdown(self.dispatcher.shutdown()).unwrap_or_else(JoinHandle::invalid_destination),
        })
    }

    fn spawn_relocating<D, F, R>(&self, worker: Option<&WorkerRef>, data: D, f: fn(D) -> F, identity: TaskIdentity) -> JoinHandle<R>
    where
        D: ThreadAware + 'static,
        F: Future<Output = R> + 'static,
        R: ThreadAware + 'static,
    {
        let source = self.binding.thread.clone();
        let future_factory = move |cx: &Context| {
            let mut data = data;
            data.relocate(Some(&source), cx.thread());
            f(data)
        };
        self.dispatcher.core().spawn_remote_relocating(worker, future_factory, identity)
    }

    /// Runs a blocking function on the runtime's blocking pool.
    ///
    /// Use this method for blocking I/O or other calls that can stall an async worker. Arty
    /// provides only minimal configuration for its default blocking pool. If you need more control
    /// over how a pool schedules blocking functions, use an external crate such as `vicinal`. A
    /// panic in `body` returns through the [`JoinHandle`] without invoking
    /// [`TaskPanic`](crate::runtime::hook::TaskPanic) or stopping the runtime. On a
    /// [`ThreadPool`](crate::runtime::ThreadPool), `body` must not wait for another blocking function
    /// of the same runtime, because the wait can block forever.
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
    #[track_caller]
    pub fn spawn_blocking<B, R>(&self, body: B) -> JoinHandle<R>
    where
        B: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        self.dispatcher
            .core()
            .spawn_blocking(body, Location::caller(), Some(&self.binding.thread))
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
                assert!(LocalWorker::is_current());
                LocalWorker::with_scheduler(|current| current.is_some())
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
                    .send((!LocalWorker::with_scheduler(|current| current.is_some()), LocalWorker::is_current()))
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

        testing::recv_with_watchdog(&started_rx).unwrap();
        runtime.stop().unwrap();
        assert_eq!(testing::recv_with_watchdog(&cleared_rx).unwrap(), (true, true));
    }
}
