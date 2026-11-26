// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::task::Waker;
use std::time::Duration;

use arty_io_core::IoContext;
use arty_io_host::{DriverHost, IoRuntime};
use thread_aware::Thread;

use super::handle::{fail_runtime, runtime_error};
use crate::runtime::Error;
use crate::runtime::dispatch::DispatcherClient;
use crate::runtime::worker::asynchronous::LocalWorker;

/// Adapter between a task worker's lifecycle and `arty_io_host`.
///
/// The adapter owns the host in worker TLS so lookup does not extend its
/// lifetime beyond worker shutdown. It also binds lookups to one runtime and
/// worker and translates fatal host failures into Arty runtime shutdown.
#[derive(Debug)]
pub(crate) struct RuntimeDriverHost {
    runtime: IoRuntime,
    dispatcher: DispatcherClient,
    thread: Thread,
    host: DriverHost,
}

impl RuntimeDriverHost {
    pub(crate) fn install(runtime: &IoRuntime, dispatcher: DispatcherClient, thread: &Thread, owner_waker: Waker) -> Waker {
        let driver_host = runtime
            .clone()
            .driver_host(thread.clone(), owner_waker)
            .expect("the worker creates its I/O host on the thread identified by its own coordinate");
        let waker = driver_host.waker();
        let host = Self {
            runtime: runtime.to_owned(),
            dispatcher,
            thread: thread.to_owned(),
            host: driver_host,
        };
        LocalWorker::install_driver_host(host);
        waker
    }

    pub(crate) fn uninstall() -> Self {
        LocalWorker::uninstall_driver_host()
    }

    pub(crate) fn has_primary_current() -> bool {
        LocalWorker::with_driver_host(|current| current.host.has_primary())
    }

    /// Resolves a context on a matching thread-local host.
    ///
    /// A missing host leaves `options_provider` available for dispatch to the
    /// assigned worker.
    pub(crate) fn try_context_current<C>(
        runtime: &IoRuntime,
        thread: &Thread,
        options_provider: &mut Option<impl FnOnce() -> C::ContextOptions>,
    ) -> Option<Result<C, Error>>
    where
        C: IoContext,
    {
        Self::with_current(runtime, thread, |host| {
            let context = host
                .host
                .context_with::<C>(
                    options_provider
                        .take()
                        .expect("a matching driver host consumes the options provider"),
                )
                .map_err(|error| fail_runtime(&host.dispatcher, error))?;
            runtime_error(&host.dispatcher).map_or(Ok(context), Err)
        })
    }

    fn with_current<R>(runtime: &IoRuntime, thread: &Thread, f: impl FnOnce(&Self) -> R) -> Option<R> {
        LocalWorker::try_with_driver_host(|current| (current.runtime == *runtime && current.thread == *thread).then(|| f(current)))
            .flatten()
    }

    pub(crate) fn execute_cycle_current(max_wait: Duration) -> Result<(), Error> {
        LocalWorker::with_driver_host(|current| {
            current
                .host
                .execute_cycle(max_wait)
                .map_err(|error| fail_runtime(&current.dispatcher, error))
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Public I/O access cannot manually install hosts or inspect their primary-driver bookkeeping.
mod tests {
    use std::error::Error as _;

    use arty_io_core::{Cycle, Driver, DriverError, DriverOptions};
    use thread_aware::{ThreadAware, ThreadBuilder};

    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct TestContext {
        fail_cycle: bool,
    }

    impl ThreadAware for TestContext {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    impl IoContext for TestContext {
        type ContextOptions = bool;
        type Driver = TestDriver;

        fn new(options: Self::ContextOptions) -> Self {
            Self { fail_cycle: options }
        }

        fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
            Ok(TestDriver {
                fail_cycle: self.fail_cycle,
            })
        }
    }

    struct TestDriver {
        fail_cycle: bool,
    }

    impl Driver for TestDriver {
        fn waker(&self) -> Waker {
            Waker::noop().clone()
        }

        fn execute_cycle(&mut self, _cycle: &mut Cycle) -> Result<(), DriverError> {
            if self.fail_cycle {
                return Err(DriverError::from_message("cycle failed"));
            }
            Ok(())
        }

        fn shutdown(self) -> Result<(), DriverError> {
            Ok(())
        }
    }

    struct InstalledHost {
        installed: bool,
    }

    impl Drop for InstalledHost {
        fn drop(&mut self) {
            if self.installed {
                drop(RuntimeDriverHost::uninstall());
            }
        }
    }

    fn host() -> (IoRuntime, Thread, InstalledHost) {
        LocalWorker::attach();
        let thread = ThreadBuilder::default().build(std::thread::current().id());
        let runtime = IoRuntime::new(observed::Sink::noop());
        let dispatcher = DispatcherClient::for_test(&thread);
        let _ = RuntimeDriverHost::install(&runtime, dispatcher, &thread, Waker::noop().clone());
        (runtime, thread, InstalledHost { installed: true })
    }

    #[test]
    fn current_host_requires_matching_runtime_and_thread() {
        let (runtime, thread, _host) = host();

        assert!(RuntimeDriverHost::with_current(&runtime, &thread, |_| ()).is_some());

        let other_runtime = IoRuntime::new(observed::Sink::noop());
        assert!(RuntimeDriverHost::with_current(&other_runtime, &thread, |_| ()).is_none());

        let other_thread = ThreadBuilder::default().build(std::thread::current().id());
        assert!(RuntimeDriverHost::with_current(&runtime, &other_thread, |_| ()).is_none());
    }

    #[test]
    fn uninstall_removes_current_host() {
        let (runtime, thread, mut host) = host();

        let uninstalled = RuntimeDriverHost::uninstall();
        host.installed = false;

        assert!(RuntimeDriverHost::with_current(&runtime, &thread, |_| ()).is_none());
        drop(uninstalled);
    }

    #[test]
    fn current_context_is_returned_from_the_matching_host() {
        let (runtime, thread, _host) = host();

        let mut options_provider = Some(|| false);
        let context = RuntimeDriverHost::try_context_current::<TestContext>(&runtime, &thread, &mut options_provider)
            .unwrap()
            .unwrap();

        assert_eq!(context, TestContext { fail_cycle: false });
    }

    #[test]
    fn primary_driver_state_changes_after_context_initialization() {
        let (runtime, thread, _host) = host();
        let before_initialization = RuntimeDriverHost::has_primary_current();

        let mut options_provider = Some(|| false);
        RuntimeDriverHost::try_context_current::<TestContext>(&runtime, &thread, &mut options_provider)
            .unwrap()
            .unwrap();

        assert_eq!((before_initialization, RuntimeDriverHost::has_primary_current()), (false, true));
    }

    #[test]
    fn driver_cycle_failures_are_returned() {
        let (runtime, thread, _host) = host();
        let mut options_provider = Some(|| true);
        RuntimeDriverHost::try_context_current::<TestContext>(&runtime, &thread, &mut options_provider)
            .unwrap()
            .unwrap();

        let error = RuntimeDriverHost::execute_cycle_current(Duration::ZERO).unwrap_err();

        assert_eq!(error.source().unwrap().to_string(), "cycle failed");
    }
}
