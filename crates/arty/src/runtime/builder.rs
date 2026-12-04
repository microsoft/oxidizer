// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::Any;

use tick::runtime::InactiveClock;

use crate::runtime::config::{PoolChoice, RuntimeConfig, RuntimeName};
use crate::runtime::error::Error;
use crate::runtime::handle::Runtime;
use crate::runtime::hook::{Hook, HookFn, RegisterHook};
use crate::runtime::policy::MonitorPolicy;
use crate::runtime::threads::Pool;
use crate::runtime::{ThreadPool, bootstrap};

/// Configures workers and clocks before starting a runtime.
///
/// Obtain a builder from [`Runtime::builder`]. A new builder holds the
/// [runtime defaults](crate::runtime#defaults), and [`build`](Self::build) starts the workers.
/// Setters replace any earlier value, and [`on`](Self::on) appends hooks in registration order.
/// Configuring a builder does not start threads.
///
/// # Examples
///
/// ```
/// # use arty::runtime::{Runtime, ThreadPool};
/// let runtime = Runtime::builder()
///     .thread_pool(ThreadPool::new().async_workers(4).max_blocking_threads(4))
///     .build()?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug)]
pub struct RuntimeBuilder {
    config: RuntimeConfig,
    clock: InactiveClock,
}

impl RuntimeBuilder {
    /// Sets the runtime name used in worker thread names and monitoring.
    ///
    /// The default name is `arty`. A [`ThreadPool`] names its async threads `<name>-async-<index>`,
    /// with indices that start at zero, and its blocking threads `<name>-blocking-<thread index>`.
    /// Other pools name their own threads. Empty names are valid. [`build`](Self::build) rejects a
    /// name that contains a null character (`\0`). Operating systems can truncate thread names in
    /// diagnostic tools.
    #[must_use]
    pub fn name(mut self, name: impl AsRef<str>) -> Self {
        self.config.name = RuntimeName::new(name);
        self
    }

    /// Registers a runtime hook with relocatable callback data.
    ///
    /// Arty clones the hook data for each worker and relocates it there before a callback runs.
    /// Registering another hook of the same type appends it after the earlier ones. If the callback
    /// returns an error, the runtime stops, and [`Runtime::stop`](crate::runtime::Runtime::stop)
    /// returns that error. The callback must not panic, because Arty does not catch its panics. See
    /// [`hook`](crate::runtime::hook) for the available hooks.
    ///
    /// # Examples
    ///
    /// ```
    /// # use arty::runtime::Runtime;
    /// # use arty::runtime::hook::TaskPanic;
    /// let builder = Runtime::builder().on(TaskPanic::ignore());
    /// ```
    #[must_use]
    #[expect(
        private_bounds,
        reason = "RegisterHook applies hook-specific data bounds to the sealed Hook implementations"
    )]
    pub fn on<H, D>(mut self, hook: impl Into<HookFn<H, D>>) -> Self
    where
        H: Hook + RegisterHook<D>,
        D: thread_aware::ThreadAware + Clone + 'static,
    {
        self.config
            .hook_registrations
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(crate::runtime::hook::registration(hook.into()));
        self
    }

    /// Sets the runtime's monitoring configuration.
    ///
    /// The default is [`MonitorPolicy::auto`]. With monitoring enabled, [`build`](Self::build)
    /// starts a local connection for the Seismograph CLI. Monitoring does not change which tasks
    /// run. See [Monitoring](crate::runtime#monitoring).
    ///
    /// # Examples
    ///
    /// ```
    /// # use arty::runtime::Runtime;
    /// # use arty::runtime::policy::MonitorPolicy;
    /// let builder = Runtime::builder().monitor(MonitorPolicy::enabled());
    /// ```
    #[must_use]
    pub fn monitor(mut self, policy: MonitorPolicy) -> Self {
        self.config.monitor_policy = policy;
        self
    }

    /// Sets the pool that provides the runtime's threads.
    ///
    /// The pool starts the async workers and runs the functions from `spawn_blocking`. The default
    /// is [`ThreadPool::new`]. Pass a configured [`ThreadPool`], or any [`Pool`] to control the
    /// threads yourself.
    #[must_use]
    pub fn thread_pool(mut self, mut pool: impl Pool) -> Self {
        // The runtime runs the blocking functions of a `ThreadPool` itself, so that
        // monitoring and wait detection know its threads.
        self.config.pool = match (&mut pool as &mut dyn Any).downcast_mut::<ThreadPool>() {
            Some(default) => PoolChoice::Default(std::mem::take(default)),
            None => PoolChoice::Custom(Box::new(pool)),
        };
        self
    }

    /// Sets the clock used by runtime workers.
    ///
    /// The default follows real time. Pass an [`InactiveClock`] or, with `test-util` enabled, a
    /// `ClockControl` to choose a different time source. Workers wake tasks when their timers
    /// expire. With controlled time, use `ClockControl` to advance time yourself or automatically.
    /// See the [`time`](crate::time) module.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(all(feature = "rt", feature = "test-util"))] {
    /// # use arty::runtime::Runtime;
    /// # use arty::time::ClockControl;
    /// let builder = Runtime::builder().clock(ClockControl::new());
    /// # }
    /// # }
    /// ```
    #[must_use]
    pub fn clock(mut self, clock: impl Into<InactiveClock>) -> Self {
        self.clock = clock.into();
        self
    }

    /// Starts the thread pool and returns the runtime.
    ///
    /// Calls [`Pool::start`] on the calling thread. A [`ThreadPool`] returns after its workers are
    /// ready to receive tasks.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the runtime name contains a null character (`\0`), if the thread pool
    /// fails to start, or if monitoring is enabled and the local monitor cannot start. A
    /// [`ThreadPool`] fails when it cannot start a thread.
    pub fn build(self) -> Result<Runtime, Error> {
        bootstrap::build(self.config, &self.clock)
    }
}

impl RuntimeBuilder {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            clock: InactiveClock::new_isolated(),
            config: RuntimeConfig::default(),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Stored monitor configuration and unbuilt pools have no public getters.
mod tests {
    use super::*;
    use crate::runtime::thread_pool::AsyncWorkers;
    use crate::runtime::threads::{BlockingTask, RemoteTask, ThreadError, ThreadRegistry, WorkRequest};

    /// A pool that starts no worker and runs each blocking function on the calling thread.
    struct Inline;

    impl Pool for Inline {
        fn start(&self, _: &ThreadRegistry) -> Result<(), ThreadError> {
            Ok(())
        }

        fn submit_remote(&self, _task: RemoteTask) {}

        fn request_remote(&self, _request: &WorkRequest<'_>) -> Option<RemoteTask> {
            None
        }

        fn execute_blocking(&self, task: BlockingTask) {
            task.run();
        }
    }

    #[test]
    fn a_thread_pool_keeps_its_settings_for_the_runtime() {
        let builder = Runtime::builder().thread_pool(ThreadPool::new().async_workers(2).max_blocking_threads(1));
        assert!(matches!(
            &builder.config.pool,
            PoolChoice::Default(pool) if pool.async_worker_count() == AsyncWorkers::Count(2)
                && pool.blocking_config() == ThreadPool::new().max_blocking_threads(1).blocking_config()
        ));
        assert!(!builder.config.monitor_policy.is_enabled());
    }

    #[test]
    fn a_later_thread_pool_replaces_an_earlier_one() {
        let builder = Runtime::builder()
            .thread_pool(ThreadPool::new().async_workers(1))
            .thread_pool(ThreadPool::per_processor());
        assert!(matches!(
            &builder.config.pool,
            PoolChoice::Default(pool) if pool.async_worker_count() == AsyncWorkers::PerProcessor
        ));
    }

    #[test]
    fn another_pool_replaces_the_default_one() {
        let builder = Runtime::builder().thread_pool(Inline);
        assert!(matches!(builder.config.pool, PoolChoice::Custom(_)));
    }

    #[test]
    fn monitor_policy_replaces_the_default() {
        let builder = Runtime::builder().monitor(MonitorPolicy::disabled());

        assert!(!builder.config.monitor_policy.is_enabled());
    }
}
