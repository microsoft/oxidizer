// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::runtime::Workers;
use crate::runtime::dispatch::DispatcherClient;
use crate::runtime::hook::{Hook, HookFn, RegisterHook, registration};

/// Gives control over a runtime to any thread: workers, hooks, and shutdown.
///
/// Obtain it through [`Context::control`](crate::task::Context::control) or
/// [`Runtime::control`](crate::runtime::Runtime::control). You can clone it and use it from any
/// thread. It does not keep the runtime alive and is not tied to the worker of a task. To add
/// threads to the runtime, use [`ThreadRegistry`](crate::runtime::threads::ThreadRegistry).
#[derive(Debug, Clone)]
pub struct RuntimeControl {
    dispatcher: DispatcherClient,
}

impl RuntimeControl {
    pub(crate) const fn new(dispatcher: DispatcherClient) -> Self {
        Self { dispatcher }
    }

    /// Returns an owned iterator over a snapshot of this runtime's async workers.
    ///
    /// Each call creates a new [`Workers`] snapshot, with the workers in the order in which they
    /// attached. The snapshot is empty if no worker is attached. Pass an item by reference to
    /// [`Scheduler::spawn_at`](crate::task::Scheduler::spawn_at) to select a specific worker.
    ///
    /// # Examples
    ///
    /// ```
    /// # let runtime = arty::runtime::Runtime::new()?;
    /// let workers = runtime.control().workers();
    /// assert_eq!(workers.len(), 1);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn workers(&self) -> Workers {
        self.dispatcher.workers()
    }

    /// Registers a runtime hook on every live async worker.
    ///
    /// Arty clones the hook data for each worker and relocates it there before a callback runs.
    /// If you call this method on a runtime worker, that worker applies the hook before the method
    /// returns. Other workers apply it when they process their command queues. After runtime
    /// shutdown starts, Arty ignores the registration. If the callback returns an error, the runtime
    /// stops, and [`Runtime::stop`](crate::runtime::Runtime::stop) returns that error. The callback
    /// must not panic, because Arty does not catch its panics.
    ///
    /// # Examples
    ///
    /// ```
    /// # use arty::runtime::hook::TaskPanic;
    /// # let runtime = arty::runtime::Runtime::new()?;
    /// runtime.control().on(TaskPanic::ignore());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[expect(
        private_bounds,
        reason = "RegisterHook applies hook-specific data bounds to the sealed Hook implementations"
    )]
    pub fn on<H, D>(&self, hook: impl Into<HookFn<H, D>>)
    where
        H: Hook + RegisterHook<D>,
        D: thread_aware::ThreadAware + Clone + 'static,
    {
        let hook = registration(hook.into());
        self.dispatcher.register_hook(hook);
    }

    /// Requests shutdown without blocking the calling thread.
    ///
    /// You can call this method repeatedly and from any thread. See
    /// [Shutdown](crate::runtime#shutdown) for what shutdown cancels. To wait for shutdown to
    /// finish, call [`Runtime::stop`](crate::runtime::Runtime::stop) or drop the runtime.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[cfg(all(feature = "macros", feature = "rt"))]
    /// # #[arty::main]
    /// # async fn main(cx: arty::task::Context) {
    /// cx.control().shutdown();
    /// let error = cx.scheduler().spawn(async |_| 42).await.unwrap_err();
    /// assert!(error.is_shutdown());
    /// # }
    /// # #[cfg(not(all(feature = "macros", feature = "rt")))] fn main() {}
    /// ```
    pub fn shutdown(&self) {
        let cause = self.dispatcher.stop(arty_executor::ShutdownCause::default());
        crate::runtime::worker::asynchronous::LocalWorker::begin_executor_shutdown(&self.dispatcher, cause);
    }
}
