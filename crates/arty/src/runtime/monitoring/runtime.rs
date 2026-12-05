// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::Mutex;

use seismograph::monitor::Monitor;
use seismograph_runtime::{Runtime, WorkerMetadata, WorkerRole};

use crate::runtime::Error;
use crate::runtime::config::RuntimeConfig;

#[cfg(test)]
thread_local! {
    static TEST_IO: std::cell::RefCell<Option<seismograph_protocol::io::MonitorIo>> = const { std::cell::RefCell::new(None) };
}

#[derive(Debug)]
pub(crate) struct Monitoring {
    monitor: Mutex<Option<Monitor>>,
    runtime: Runtime,
    late_workers: LateWorkers,
}

impl Monitoring {
    pub(crate) fn from_config(config: &RuntimeConfig, workers: usize) -> Result<Self, Error> {
        let workers = u32::try_from(workers).map_err(Error::new)?;
        let monitor = if config.monitor_policy.is_enabled() {
            let monitor_name = if config.name.as_str().is_empty() {
                "arty"
            } else {
                config.name.as_str()
            };
            let builder = Monitor::builder().name(monitor_name);
            #[cfg(test)]
            let builder = builder.io(TEST_IO
                .with_borrow(Clone::clone)
                .unwrap_or_else(|| seismograph_protocol::io::MonitorIo::new_mocked().0));
            Some(builder.start().map_err(Error::new)?)
        } else {
            None
        };
        let runtime = if config.monitor_policy.is_enabled() {
            Runtime::builder(config.name.as_str()).configured_workers(workers).build()
        } else {
            Runtime::disabled(config.name.as_str())
        };
        Ok(Self {
            monitor: Mutex::new(monitor),
            late_workers: LateWorkers::open(runtime.clone()),
            runtime,
        })
    }

    pub(crate) const fn runtime(&self) -> &Runtime {
        &self.runtime
    }

    /// Returns the gate through which workers register after the runtime started.
    pub(crate) fn late_workers(&self) -> &LateWorkers {
        &self.late_workers
    }

    pub(crate) fn finish(&self) {
        // A worker that registers after the runtime stopped would panic.
        self.late_workers.close();
        self.runtime.stop();
        let monitor = self.monitor.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        drop(monitor);
    }

    pub(crate) fn from_runtime(runtime: Runtime) -> Self {
        Self {
            monitor: Mutex::new(None),
            late_workers: LateWorkers::open(runtime.clone()),
            runtime,
        }
    }

    pub(crate) fn disabled() -> Self {
        // #[gamma::skip(literal.str_to_xyzzy, tag = "equivalent", reason = "A disabled diagnostics runtime never registers or emits its internal name.")]
        Self::from_runtime(Runtime::disabled(""))
    }

    #[cfg(test)]
    pub(crate) fn with_test_io<T>(io: seismograph_protocol::io::MonitorIo, run: impl FnOnce() -> T) -> T {
        struct Restore(Option<seismograph_protocol::io::MonitorIo>);
        impl Drop for Restore {
            fn drop(&mut self) {
                TEST_IO.set(self.0.take());
            }
        }
        let _restore = Restore(TEST_IO.replace(Some(io)));
        run()
    }
}

/// Registers the monitoring workers of blocking threads that start after the runtime started.
///
/// The threads of a blocking pool start on demand. Runtime monitoring closes this gate before it
/// stops the runtime, because registering a worker with a stopped runtime panics.
#[derive(Clone, Debug)]
pub(crate) struct LateWorkers {
    runtime: std::sync::Arc<Mutex<Option<Runtime>>>,
}

impl LateWorkers {
    /// Returns a gate through which no worker registers, for pools that no runtime monitors.
    pub(crate) fn closed() -> Self {
        Self {
            runtime: std::sync::Arc::new(Mutex::new(None)),
        }
    }

    pub(crate) fn open(runtime: Runtime) -> Self {
        Self {
            runtime: std::sync::Arc::new(Mutex::new(Some(runtime))),
        }
    }

    /// Registers the calling thread as a blocking worker, or returns `None` after monitoring stopped.
    pub(crate) fn register_blocking(&self) -> Option<seismograph_runtime::blocking::Worker> {
        let runtime = self.lock();
        Some(runtime.as_ref()?.blocking_worker(WorkerMetadata::new(WorkerRole::Blocking)))
    }

    /// Returns whether workers can still register.
    pub(crate) fn is_open(&self) -> bool {
        self.lock().is_some()
    }

    fn close(&self) {
        // Drop the runtime after the lock ends.
        drop(self.lock().take());
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Runtime>> {
        // Holders of the lock run no application code.
        self.runtime.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(all(test, not(miri)))]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use seismograph_protocol::io::{IoOperation, MonitorIo};

    use super::*;
    use crate::runtime::config::RuntimeName;
    use crate::runtime::policy::MonitorPolicy;

    fn config(name: &str) -> RuntimeConfig {
        RuntimeConfig {
            name: RuntimeName::new(name),
            monitor_policy: MonitorPolicy::enabled(),
            ..RuntimeConfig::default()
        }
    }

    #[test]
    fn monitor_start_returns_the_directory_error_without_panicking() {
        let (io, control) = MonitorIo::new_mocked();
        control.fail_next(IoOperation::CreateDirectory, std::io::Error::other("monitor directory failed"));

        let error = Monitoring::with_test_io(io, || Monitoring::from_config(&config(""), 1)).unwrap_err();

        let mut source: &dyn std::error::Error = &error;
        while let Some(inner) = source.source() {
            source = inner;
        }
        assert_eq!(source.to_string(), "monitor directory failed");
    }

    #[test]
    fn disabled_monitoring_does_not_start_monitor_io() {
        let (io, control) = MonitorIo::new_mocked();
        control.fail_next(IoOperation::CreateDirectory, std::io::Error::other("monitor must remain disabled"));
        let mut config = config("disabled");
        config.monitor_policy = MonitorPolicy::disabled();

        let monitoring = Monitoring::with_test_io(io, || Monitoring::from_config(&config, 1)).unwrap();

        assert!(monitoring.monitor.lock().unwrap().is_none());
        monitoring.finish();
    }

    #[test]
    fn finishing_ignores_a_background_monitor_failure() {
        let _monitoring = crate::runtime::monitoring::TEST_LOCK.lock().unwrap();
        let (io, control) = MonitorIo::new_mocked();
        control.fail_next(IoOperation::Accept, std::io::Error::other("monitor listener failed"));
        let monitoring = Monitoring::with_test_io(io, || Monitoring::from_config(&config(""), 1)).unwrap();
        while monitoring.monitor.lock().unwrap().as_ref().unwrap().last_error().is_none() {
            std::thread::yield_now();
        }

        monitoring.finish();
    }

    #[test]
    fn monitor_connections_keep_named_runtimes_and_supply_an_empty_name_fallback() {
        let _monitoring = crate::runtime::monitoring::TEST_LOCK.lock().unwrap();
        for (name, connection_name) in [("requests", "requests"), ("", "arty")] {
            let monitoring = Monitoring::from_config(&config(name), 1).unwrap();

            assert_eq!(
                monitoring.monitor.lock().unwrap().as_ref().unwrap().descriptor().name,
                connection_name
            );
            monitoring.finish();
        }
    }

    #[test]
    fn monitoring_reports_the_configured_worker_count() {
        let _monitoring = crate::runtime::monitoring::TEST_LOCK.lock().unwrap();
        let monitoring = Monitoring::from_config(&config("workers"), 3).unwrap();

        assert_eq!(monitoring.runtime().capture().configured_workers, 3);
        monitoring.finish();
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn an_unrepresentable_worker_count_returns_an_error() {
        Monitoring::from_config(&config(""), usize::MAX).unwrap_err();
    }
}
