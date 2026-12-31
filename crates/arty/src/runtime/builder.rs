// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use tick::runtime::InactiveClock;

use crate::runtime::bootstrap;
use crate::runtime::config::{RuntimeConfig, RuntimeName};
use crate::runtime::error::Error;
use crate::runtime::handle::Runtime;
use crate::runtime::hook::{Hook, HookFn, RegisterHook};
use crate::runtime::policy::MonitorPolicy;
use crate::runtime::thread::{Pool, RuntimePool};

/// Configures a [`Runtime`] before startup.
///
/// Create one through [`Runtime`] with [`builder`](Runtime::builder). Setters replace earlier
/// values, and [`on`](Self::on) appends hooks in registration order.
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
    /// Sets the runtime name for worker threads and monitoring.
    ///
    /// The default name is `arty`. [`build`](Self::build) rejects a name that contains a null
    /// character (`\0`).
    #[must_use]
    pub fn name(mut self, name: impl AsRef<str>) -> Self {
        self.config.name = RuntimeName::new(name);
        self
    }

    /// Registers a runtime [hook](crate::runtime::hook).
    ///
    /// Multiple hooks of the same type run in registration order. Arty clones and relocates the
    /// hook data for each worker.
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

    /// Sets the runtime's [monitoring](crate::runtime#monitoring) policy.
    ///
    /// Defaults to [`auto`](MonitorPolicy::auto).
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

    /// Sets the [`Pool`] that provides the runtime's threads.
    ///
    /// Defaults to [`ThreadPool`](crate::runtime::ThreadPool).
    #[must_use]
    pub fn thread_pool(mut self, pool: impl Pool) -> Self {
        self.config.pool = RuntimePool::from_pool(pool);
        self
    }

    /// Sets the clock used by runtime workers.
    ///
    /// The default follows system real time. Pass an [`InactiveClock`], or a `ClockControl` with
    /// the `test-util` feature for simulated time.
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

    /// Starts the thread pool and returns the [`Runtime`].
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] if the runtime name is invalid, the thread pool fails to start, or the
    /// monitor fails to start.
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
// Stored monitor configuration has no public getter.
mod tests {
    use super::*;

    #[test]
    fn monitor_policy_replaces_the_default() {
        let builder = Runtime::builder().monitor(MonitorPolicy::disabled());

        assert!(!builder.config.monitor_policy.is_enabled());
    }
}
