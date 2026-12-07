// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::runtime::Workers;
use crate::runtime::dispatch::DispatcherClient;
use crate::runtime::hook::{Hook, HookFn, RegisterHook, registration};

/// Controls a running runtime: workers, hooks, and shutdown.
///
/// Obtain one from [`Context`](crate::task::Context) or [`Runtime`](crate::runtime::Runtime). It
/// works from any thread and does not keep the runtime alive.
#[derive(Debug, Clone)]
pub struct RuntimeControl {
    dispatcher: DispatcherClient,
}

impl RuntimeControl {
    pub(crate) const fn new(dispatcher: DispatcherClient) -> Self {
        Self { dispatcher }
    }

    /// Returns a snapshot of this runtime's attached async workers.
    ///
    /// Pass an item to [`Scheduler`](crate::task::Scheduler) via
    /// [`spawn_at`](crate::task::Scheduler::spawn_at) to target a specific worker.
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

    /// Registers a runtime [hook](crate::runtime::hook) on live and future async workers.
    ///
    /// Arty clones and relocates the hook data for each worker. On a calling worker of this
    /// runtime, the hook applies before this method returns. Registrations after shutdown starts
    /// are ignored.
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

    /// Requests [shutdown](crate::runtime#shutdown) without waiting.
    ///
    /// Safe to call repeatedly from any thread. To wait for shutdown to finish, call
    /// [`stop`](crate::runtime::Runtime::stop) on the [`Runtime`](crate::runtime::Runtime).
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
