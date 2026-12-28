// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::error::Error as StdError;
use std::task::Waker;
use std::time::Duration;

use arty_io_core::IoContext;
use arty_io_host::{ContextError, DriverHost, IoRuntime};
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
    pub(crate) fn new(runtime: &IoRuntime, dispatcher: DispatcherClient, thread: &Thread, owner_waker: Waker) -> (Self, Waker) {
        let driver_host = runtime
            .clone()
            .driver_host(thread.clone(), owner_waker)
            .expect("the worker creates its I/O host on the thread identified by its own coordinate");
        let waker = driver_host.waker();
        (
            Self {
                runtime: runtime.to_owned(),
                dispatcher,
                thread: thread.to_owned(),
                host: driver_host,
            },
            waker,
        )
    }

    /// Removes the host of the current worker. Returns `None` after thread exit destroyed it.
    pub(crate) fn uninstall() -> Option<Self> {
        LocalWorker::uninstall_driver_host()
    }

    pub(crate) fn has_primary_current() -> bool {
        LocalWorker::with_driver_host(|current| current.host.has_primary())
    }

    /// Resolves a context on a matching thread-local host.
    ///
    /// A missing host returns `options_provider` for dispatch to the assigned
    /// worker.
    pub(crate) fn try_context_current<C, F>(runtime: &IoRuntime, thread: &Thread, options_provider: F) -> ContextLookup<C, F>
    where
        C: IoContext,
        F: FnOnce() -> Result<C::ContextOptions, Box<dyn StdError + Send + Sync>>,
    {
        let mut options_provider = Some(options_provider);
        match Self::with_current(runtime, thread, |host| {
            let options_provider = options_provider.take().expect("a matching host consumes the options provider once");
            host.resolve_context::<C, _>(options_provider)
        }) {
            Some(result) => ContextLookup::Resolved(result),
            None => ContextLookup::NoMatchingHost(options_provider.expect("a non-matching host leaves the options provider available")),
        }
    }

    /// Resolves a context on the host assigned to `thread`.
    pub(crate) fn context_current_assigned<C, F>(runtime: &IoRuntime, thread: &Thread, options_provider: F) -> Result<C, Error>
    where
        C: IoContext,
        F: FnOnce() -> Result<C::ContextOptions, Box<dyn StdError + Send + Sync>>,
    {
        Self::with_current(runtime, thread, |host| host.resolve_context::<C, _>(options_provider))
            .expect("the dispatcher runs I/O access on the worker assigned to the supplied thread coordinate")
    }

    /// Applies the shared result and runtime-failure policy to a local lookup.
    fn resolve_context<C, F>(&self, options_provider: F) -> Result<C, Error>
    where
        C: IoContext,
        F: FnOnce() -> Result<C::ContextOptions, Box<dyn StdError + Send + Sync>>,
    {
        let context = self.host.context::<C, _>(options_provider).map_err(|error| match error {
            ContextError::Options(error) => Error::new(error),
            ContextError::Unavailable => runtime_error(&self.dispatcher).unwrap_or_else(Error::io_context_unavailable),
            ContextError::Driver(error) => fail_runtime(&self.dispatcher, error),
        })?;
        runtime_error(&self.dispatcher).map_or(Ok(context), Err)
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

/// Describes whether a context lookup consumed the options provider.
///
/// A matching worker-local host owns resolution. A miss returns the unused
/// provider so the caller can dispatch it to the worker selected by the thread
/// coordinate supplied to the lookup.
pub(crate) enum ContextLookup<C, F> {
    /// The matching host attempted resolution and owns the final outcome.
    Resolved(Result<C, Error>),
    /// No host matched, so the caller can dispatch the unused provider.
    NoMatchingHost(F),
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Public I/O access cannot manually install hosts or inspect their primary-driver bookkeeping.
mod tests {
    use std::cell::Cell;

    use arty_executor::Executor;
    use arty_io_core::{Cycle, Driver, DriverError, DriverOptions};
    use thread_aware::{ThreadAware, ThreadBuilder};
    use tick::runtime::InactiveClock;

    use super::*;
    use crate::io::Io;
    use crate::task::Context;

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
        executor: Option<Executor>,
    }

    impl Drop for InstalledHost {
        fn drop(&mut self) {
            LocalWorker::clear_scheduler();
            if let Some(executor) = self.executor.take() {
                executor.shutdown().trigger(arty_executor::ShutdownCause::default());
                drop(executor);
            }
            if self.installed {
                drop(RuntimeDriverHost::uninstall());
            }
        }
    }

    fn host() -> (IoRuntime, Thread, InstalledHost) {
        let thread = ThreadBuilder::default().build(std::thread::current().id());
        let runtime = IoRuntime::new(observed::Sink::noop());
        let dispatcher = DispatcherClient::for_test(&thread);
        let monitoring = dispatcher.monitoring().clone();
        let io = Io::new(runtime.clone(), dispatcher.clone(), thread.clone());
        let (clock, _clock_driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
        let context = Context::new(dispatcher.clone(), clock, io, thread.clone());
        let executor = Executor::builder().thread(thread.clone()).build();
        let (driver_host, _driver_waker) = RuntimeDriverHost::new(&runtime, dispatcher, &thread, Waker::noop().clone());
        LocalWorker::install(monitoring, context, executor.tasks(), executor.shutdown(), driver_host, Vec::new());
        (
            runtime,
            thread,
            InstalledHost {
                installed: true,
                executor: Some(executor),
            },
        )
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

        let uninstalled = RuntimeDriverHost::uninstall().unwrap();
        host.installed = false;

        assert!(RuntimeDriverHost::with_current(&runtime, &thread, |_| ()).is_none());
        drop(uninstalled);
    }

    #[test]
    fn current_context_is_returned_from_the_matching_host() {
        let (runtime, thread, _host) = host();

        let ContextLookup::Resolved(result) = RuntimeDriverHost::try_context_current::<TestContext, _>(&runtime, &thread, || Ok(false))
        else {
            panic!("matching host lookup returned the options provider");
        };
        let context = result.unwrap();

        assert_eq!(context, TestContext { fail_cycle: false });
    }

    #[test]
    fn non_matching_host_returns_unused_provider() {
        let (runtime, thread, _host) = host();
        let provider_calls = Cell::new(0);

        let ContextLookup::NoMatchingHost(provider) =
            RuntimeDriverHost::try_context_current::<TestContext, _>(&runtime, &ThreadBuilder::default().build(thread.id()), || {
                provider_calls.set(provider_calls.get() + 1);
                Ok(false)
            })
        else {
            panic!("a different thread coordinate must not consume the provider");
        };

        assert_eq!(provider_calls.get(), 0);
        assert!(!provider().unwrap());
        assert_eq!(provider_calls.get(), 1);
    }

    #[test]
    fn primary_driver_state_changes_after_context_initialization() {
        let (runtime, thread, _host) = host();
        let before_initialization = RuntimeDriverHost::has_primary_current();

        let ContextLookup::Resolved(result) = RuntimeDriverHost::try_context_current::<TestContext, _>(&runtime, &thread, || Ok(false))
        else {
            panic!("matching host lookup returned the options provider");
        };
        _ = result.unwrap();

        assert_eq!((before_initialization, RuntimeDriverHost::has_primary_current()), (false, true));
    }

    #[test]
    fn driver_cycle_failures_are_returned() {
        let (runtime, thread, _host) = host();
        let ContextLookup::Resolved(result) = RuntimeDriverHost::try_context_current::<TestContext, _>(&runtime, &thread, || Ok(true))
        else {
            panic!("matching host lookup returned the options provider");
        };
        _ = result.unwrap();

        let error = RuntimeDriverHost::execute_cycle_current(Duration::ZERO).unwrap_err();

        // Intentional implementation-detail check: verify the driver cycle cause is not silently dropped.
        let mut source = Some(&error as &dyn std::error::Error);
        let mut found = false;
        while let Some(current) = source {
            if current
                .downcast_ref::<DriverError>()
                .is_some_and(|error| error.to_string().contains("cycle failed"))
            {
                found = true;
                break;
            }
            source = current.source();
        }
        assert!(found, "driver cycle failure is missing from the error chain");
    }

    #[test]
    fn unavailable_context_returns_existing_runtime_failure() {
        let (runtime, thread, _host) = host();
        let unavailable = RuntimeDriverHost::try_context_current::<TestContext, _>(&runtime, &thread, || {
            Err(Box::new(std::io::Error::other("options failed")) as Box<dyn std::error::Error + Send + Sync>)
        });
        let ContextLookup::Resolved(result) = unavailable else {
            panic!("matching host lookup returned the options provider");
        };
        assert_eq!(result.unwrap_err().to_string(), "options failed");

        RuntimeDriverHost::with_current(&runtime, &thread, |host| {
            host.dispatcher.stop(Error::worker_panicked().into_shutdown_cause());
        });

        let error = RuntimeDriverHost::try_context_current::<TestContext, _>(&runtime, &thread, || Ok(false));
        let ContextLookup::Resolved(Err(error)) = error else {
            panic!("unavailable context should return the existing runtime failure");
        };
        assert_eq!(error.to_string(), "a runtime worker panicked");
    }
}
