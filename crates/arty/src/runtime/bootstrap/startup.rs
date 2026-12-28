// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use arty_io_host::IoRuntime;
use thread_aware::ThreadBuilder;
use tick::runtime::InactiveClock;

use crate::runtime::config::{PoolChoice, RuntimeConfig};
use crate::runtime::dispatch::{DispatcherClient, DispatcherCore};
use crate::runtime::error::Error;
use crate::runtime::handle::Runtime;
use crate::runtime::monitoring::Monitoring;
use crate::runtime::shutdown::Shutdown;
use crate::runtime::thread::{BlockingSetup, SharedPool, WorkerServices};

pub(crate) fn build(config: RuntimeConfig, clock: &InactiveClock) -> Result<Runtime, Error> {
    config.name.validate()?;
    let monitored = config.monitor_policy.is_enabled();
    let monitoring = Monitoring::from_config(&config)?;
    let RuntimeConfig {
        name,
        pool,
        hook_registrations,
        ..
    } = config;
    let late_workers = monitoring.late_workers().clone();
    let (pool, blocking, builtin_pool) = match pool {
        PoolChoice::Default(pool) => {
            let builtin = pool.blocking_config().pool(name.clone(), late_workers.clone());
            let blocking = BlockingSetup::Builtin(builtin.clone());
            (std::sync::Arc::new(SharedPool::new(Box::new(pool))), blocking, Some(builtin))
        }
        PoolChoice::Custom(pool) => {
            let pool = std::sync::Arc::new(SharedPool::new(pool));
            (std::sync::Arc::clone(&pool), BlockingSetup::Custom(pool), None)
        }
    };
    // Without monitoring, the threads of an application pool do not register.
    if
    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Without monitoring, the threads register with a disabled diagnostics runtime, which reports nothing, so only the cost differs.")]
    monitored {
        blocking.enable_monitoring(&late_workers);
    }
    let hook_registrations = hook_registrations.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    let shutdown = Shutdown::default();
    // `RuntimeScheduler` submits blocking jobs through this worker, without an async worker.
    let runtime_blocking = blocking.worker(&shutdown, None, monitoring.runtime());
    let services = WorkerServices {
        name,
        clock: clock.clone(),
        io_runtime: IoRuntime::new(observed::Sink::noop()),
        blocking,
    };
    let core = DispatcherCore::empty(
        ThreadBuilder::default(),
        shutdown,
        hook_registrations,
        Some(monitoring),
        runtime_blocking,
        services,
        std::sync::Arc::clone(&pool),
    );
    if let Some(builtin_pool) = builtin_pool {
        builtin_pool.attach_dispatcher(&core);
    }
    let dispatcher = DispatcherClient::new(core);
    let runtime = Runtime::with_dispatcher(dispatcher);
    match pool.start(runtime.registry()) {
        Ok(()) => Ok(runtime),
        // Dropping the runtime stops the workers that attached and releases the
        // thread pool before the error returns.
        Err(error) => Err(error.into_runtime_error()),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
// The public builder cannot inject monitor I/O failures.
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::runtime::policy::MonitorPolicy;
    use crate::runtime::thread::{self, BlockingTask, Pool, Registry, RemoteRequest, RemoteTask};

    /// Records whether the runtime started it.
    struct Started(Arc<AtomicBool>);

    impl Pool for Started {
        fn start(&self, _: &Registry) -> Result<(), thread::Error> {
            self.0.store(true, Ordering::SeqCst);
            Ok(())
        }

        fn submit_remote(&self, _task: RemoteTask) {}

        fn request_remote(&self, _request: &RemoteRequest<'_>) -> Option<RemoteTask> {
            None
        }

        fn execute_blocking(&self, task: BlockingTask) {
            task.run();
        }
    }

    #[test]
    fn monitor_start_failure_returns_before_starting_the_thread_pool() {
        use seismograph_protocol::io::{IoOperation, MonitorIo};

        let (io, control) = MonitorIo::new_mocked();
        control.fail_next(
            IoOperation::CreateDirectory,
            std::io::Error::other("runtime monitor startup failed"),
        );
        let started = Arc::new(AtomicBool::new(false));
        let result = crate::runtime::monitoring::Monitoring::with_test_io(io, || {
            build(
                RuntimeConfig {
                    pool: PoolChoice::Custom(Box::new(Started(Arc::clone(&started)))),
                    monitor_policy: MonitorPolicy::enabled(),
                    ..RuntimeConfig::default()
                },
                &InactiveClock::new_isolated(),
            )
        });

        let error = result.err().unwrap();
        assert!(!started.load(Ordering::SeqCst));
        let mut source: &dyn std::error::Error = &error;
        while let Some(inner) = source.source() {
            source = inner;
        }
        assert_eq!(source.to_string(), "runtime monitor startup failed");
    }
}
