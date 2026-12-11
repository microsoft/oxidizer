// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::type_name;
use std::fmt;

use arty_io_core::{DriverError, IoContext};
use arty_io_host::IoRuntime;
use performables::arc::Arc;
use performables::sync::channel;
use thread_aware::{Thread, ThreadAware};

use super::driver_host::{ContextLookup, RuntimeDriverHost};
use crate::runtime::Error;
use crate::runtime::dispatch::{DispatcherClient, WorkerRef};
use crate::runtime::worker::asynchronous::LocalWorker;
use crate::task::Context;

/// Provides access to an Arty runtime's I/O contexts.
///
/// Obtain this value from [`Context`](crate::task::Context) and pass it to an
/// I/O library's endpoint builder. The library keeps the concrete context and
/// options types private. A clone inherits the source handle's current worker
/// assignment when it is created. [Relocation](crate::core::ThreadAware)
/// updates that assignment when the clone moves to another worker in the same
/// runtime. Access fails when the assigned worker is no longer available. A
/// non-worker thread can call [`context`](Self::context), which blocks while
/// the assigned worker handles the request.
#[derive(Clone)]
pub struct Io {
    runtime: IoRuntime,
    dispatcher: DispatcherClient,
    thread: Thread,
}

impl Io {
    pub(crate) fn new(runtime: IoRuntime, dispatcher: DispatcherClient, thread: Thread) -> Self {
        Self {
            runtime,
            dispatcher,
            thread,
        }
    }

    /// Resolves the runtime's context of type `C`.
    ///
    /// An I/O library calls this method internally, and keeps `C` and its options out of its
    /// public API.
    ///
    /// The first request for a context type runs its `options_provider`.
    /// Success sets the options for every worker in the runtime. If the options
    /// provider returns an error, Arty keeps that error as the source of the
    /// returned [`Error`].
    ///
    /// An options provider error is non-fatal for the runtime. It means that
    /// the I/O driver is unavailable, for example because required hardware or
    /// device drivers are missing. That context type stays unavailable for the
    /// lifetime of this runtime and is not retried. It does not claim the
    /// primary driver role. Concurrent waiters and later callers receive an
    /// error without running their options providers, while the runtime remains
    /// available for other tasks and other I/O context types.
    ///
    /// Once the options provider succeeds, the runtime has committed to
    /// providing that I/O service. Failure to create or operate a worker's
    /// driver is fatal: the runtime shuts down because it can no longer
    /// reliably service user tasks. An options provider panic or context
    /// constructor panic also prevents another initialization and does not
    /// claim the primary driver role, while the panic itself follows the
    /// runtime's panic handling rules (see
    /// [`TaskPanic`](crate::runtime::hook::TaskPanic) and the
    /// [panic guide](https://github.com/microsoft/oxidizer/blob/main/crates/arty/docs/PANICS.md)).
    /// Calls that reuse a ready context do not run their options providers.
    ///
    /// While Arty runs the options provider, a nested context request can reuse
    /// a driver that is ready on the worker identified by this `Io` value's
    /// thread coordinate. It can also observe an unavailable context type
    /// without stopping the runtime. A nested request that must initialize
    /// another driver returns an error and requests runtime shutdown.
    ///
    /// Arty moves the options provider to the worker identified by this `Io`
    /// value's thread coordinate. For a call from a thread that does not run an
    /// Arty worker, that worker can run on a different thread. `Send` permits
    /// this move, and `'static` keeps queued access from borrowing data that
    /// can expire before the worker runs it.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] in these cases:
    ///
    /// - Arty cannot create or operate the worker's driver. Arty then requests
    ///   runtime shutdown.
    /// - The runtime is shutting down.
    /// - This `Io` value does not belong to an active worker.
    /// - Another Arty async worker, of this or a different runtime, calls this method.
    /// - A nested context request needs to initialize another driver. Arty then
    ///   also requests runtime shutdown.
    /// - `options_provider` returns an error, or this context type is already
    ///   unavailable after an earlier returned options provider error. Neither
    ///   returned error stops the runtime.
    ///
    /// A driver error stops the runtime. When a call from outside an Arty worker
    /// reaches a panicking options provider or context constructor, the worker
    /// and runtime stop, and the call returns an error instead of the panic
    /// payload. That path does not use the task panic hook.
    ///
    /// # Panics
    ///
    /// Panics from `options_provider`, context construction, and broken internal
    /// assumptions propagate when this call runs directly on the assigned Arty
    /// worker. An uncaught task panic then follows the runtime's task-panic
    /// policy.
    pub fn context<C>(
        &self,
        options_provider: impl FnOnce() -> Result<C::ContextOptions, Box<dyn std::error::Error + Send + Sync>> + Send + 'static,
    ) -> Result<C, Error>
    where
        C: IoContext,
    {
        if let Some(error) = runtime_error(&self.dispatcher) {
            return Err(error);
        }

        let options_provider = match RuntimeDriverHost::try_context_current(&self.runtime, &self.thread, options_provider) {
            ContextLookup::Resolved(result) => return result,
            ContextLookup::NoMatchingHost(options_provider) => options_provider,
        };
        if LocalWorker::is_current() {
            return Err(Error::io_outside_worker());
        }
        // A thread that attached again on another NUMA node is another `Thread`, and its worker
        // cannot serve this value.
        let Some(worker) = self
            .dispatcher
            .worker(self.thread.id())
            .filter(|worker| worker.thread == self.thread)
        else {
            return Err(Error::io_outside_worker());
        };
        self.dispatch_context_to_worker(&worker, options_provider)
    }

    /// Dispatches resolution to the worker selected by this `Io` value.
    ///
    /// The caller is on a thread that does not run an Arty worker. The
    /// dispatcher uses `self.thread` to select a worker and this method waits
    /// on the caller's thread for that worker's result.
    fn dispatch_context_to_worker<C>(
        &self,
        worker: &WorkerRef,
        options_provider: impl FnOnce() -> Result<C::ContextOptions, Box<dyn std::error::Error + Send + Sync>> + Send + 'static,
    ) -> Result<C, Error>
    where
        C: IoContext,
    {
        let (result_tx, result_rx) = channel::unbounded();
        let io = self.clone();
        let access = Box::new(
            move |_: &Context| match RuntimeDriverHost::try_context_current(&io.runtime, &io.thread, options_provider) {
                ContextLookup::Resolved(result) => _ = result_tx.send(result),
                ContextLookup::NoMatchingHost(_) => {
                    unreachable!("the dispatcher invokes I/O access on the worker identified by the Io thread coordinate")
                }
            },
        );
        self.dispatcher.access_io(worker, access)?;
        receive_context(&result_rx, &self.dispatcher)
    }
}

impl fmt::Debug for Io {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("thread", &self.thread)
            .finish_non_exhaustive()
    }
}

impl ThreadAware for Io {
    // #[gamma::skip(parameter.default_shadow, reason = "The source coordinate is deliberately unused; relocation resolves ownership from the destination.")]
    fn relocate(&mut self, _source: Option<&Thread>, destination: &Thread) {
        if self.dispatcher.owns(destination) {
            self.thread = destination.clone();
        }
    }
}

fn receive_context<C>(receiver: &channel::Receiver<Result<C, Error>>, dispatcher: &DispatcherClient) -> Result<C, Error> {
    receiver
        .recv()
        .map_err(|disconnected| runtime_error(dispatcher).unwrap_or_else(|| Error::new(disconnected)))?
}

pub(super) fn runtime_error(dispatcher: &DispatcherClient) -> Option<Error> {
    Error::from_shutdown(dispatcher.shutdown())
}

pub(super) fn fail_runtime(dispatcher: &DispatcherClient, error: DriverError) -> Error {
    let error = Arc::new(error);
    let cause = dispatcher.stop(Error::io_failure(Arc::clone(&error)).into_shutdown_cause());
    crate::runtime::worker::asynchronous::LocalWorker::begin_executor_shutdown(dispatcher, cause);
    Error::io_failure(error)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
// This teardown check installs a private worker marker on a thread that is not otherwise an Arty worker.
mod tests {
    use std::cell::RefCell;
    use std::error::Error as _;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::task::Waker;

    use arty_io_core::{Cycle, Driver, DriverOptions};

    use super::*;
    use crate::runtime::worker::WorkerMarker;

    thread_local! {
        static IO_ON_DROP: RefCell<Option<IoOnDrop>> = const { RefCell::new(None) };
    }

    struct IoOnDrop {
        io: Io,
        completed: mpsc::Sender<()>,
    }

    impl Drop for IoOnDrop {
        fn drop(&mut self) {
            self.io.context::<TestContext>(|| Ok(())).unwrap();
            self.completed.send(()).unwrap();
        }
    }

    #[derive(Clone)]
    struct TestContext;

    impl ThreadAware for TestContext {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    impl IoContext for TestContext {
        type ContextOptions = ();
        type Driver = TestDriver;

        fn new((): Self::ContextOptions) -> Self {
            Self
        }

        fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
            Ok(TestDriver)
        }
    }

    /// Options type that proves options providers can return values that cannot be cloned.
    struct MoveOnlyOptions;

    /// Minimal context used to exercise move-only options provider results.
    #[derive(Clone)]
    struct MoveOnlyContext;

    impl ThreadAware for MoveOnlyContext {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    impl IoContext for MoveOnlyContext {
        type ContextOptions = MoveOnlyOptions;
        type Driver = TestDriver;

        fn new(_options: Self::ContextOptions) -> Self {
            Self
        }

        fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
            Ok(TestDriver)
        }
    }

    struct TestDriver;

    impl Driver for TestDriver {
        fn waker(&self) -> Waker {
            Waker::noop().clone()
        }

        fn execute_cycle(&mut self, _cycle: &mut Cycle) -> Result<(), DriverError> {
            Ok(())
        }

        fn shutdown(self) -> Result<(), DriverError> {
            Ok(())
        }
    }

    #[test]
    fn abandoned_context_access_preserves_shutdown_or_channel_error() {
        for stopped in [false, true] {
            let thread = thread_aware::ThreadBuilder::default().build(std::thread::current().id());
            let dispatcher = DispatcherClient::for_test(&thread);
            let cause = arty_executor::ShutdownError::new(std::io::Error::other("context worker stopped"));
            if stopped {
                dispatcher.stop(cause.clone());
            }
            let (sender, receiver) = channel::unbounded::<Result<TestContext, Error>>();
            drop(sender);

            let error = receive_context(&receiver, &dispatcher).err().unwrap();

            if stopped {
                let shutdown = error
                    .source()
                    .unwrap()
                    .source()
                    .unwrap()
                    .downcast_ref::<arty_executor::ShutdownError>()
                    .unwrap();
                assert!(std::ptr::eq(
                    shutdown.inner().downcast_ref::<std::io::Error>().unwrap(),
                    cause.inner().downcast_ref::<std::io::Error>().unwrap(),
                ));
            } else {
                assert!(error.source().unwrap().downcast_ref::<performables::Error>().unwrap().is_closed());
            }
        }
    }

    #[test]
    fn context_accepts_move_only_options_provider() {
        let runtime = crate::runtime::Runtime::builder().build().unwrap();
        let provider_calls = Arc::new(AtomicUsize::new(0));

        runtime
            .scheduler()
            .block_on({
                let provider_calls = Arc::clone(&provider_calls);
                async move |cx| {
                    cx.io()
                        .context::<MoveOnlyContext>(move || {
                            provider_calls.fetch_add(1, Ordering::SeqCst);
                            Ok(MoveOnlyOptions)
                        })
                        .unwrap();
                }
            })
            .unwrap();

        // `block_on` does not return until the task and options provider finish.
        assert_eq!(provider_calls.load(Ordering::SeqCst), 1);
        runtime.stop().unwrap();
    }

    #[test]
    fn blocking_marker_io_lookup_survives_scheduler_slot_teardown() {
        let runtime = crate::runtime::Runtime::builder().build().unwrap();
        let context = runtime.scheduler().block_on(async |cx| cx).unwrap();
        let scheduler = context.scheduler().clone();
        let io = context.io().clone();
        let (completed, observed) = mpsc::channel();

        std::thread::spawn(move || {
            IO_ON_DROP.with(|owner| {
                assert!(owner.replace(Some(IoOnDrop { io, completed })).is_none());
            });
            WorkerMarker::attach();
            scheduler.spawn(async |_| {}).join().unwrap();
        })
        .join()
        .unwrap();

        observed.recv_timeout(testing_aids::TEST_TIMEOUT).unwrap();
        runtime.stop().unwrap();
    }

    #[test]
    fn a_thread_that_attached_on_another_numa_node_rejects_an_old_io_without_a_worker_failure() {
        let runtime = crate::runtime::Runtime::builder().build().unwrap();
        let context = runtime.scheduler().block_on(async |cx| cx).unwrap();
        let mut io = context.io().clone();
        // The same OS thread with another NUMA node, as after the worker thread attaches again
        // on another memory region. Only the remaining coordinates select a worker.
        let builder = io.dispatcher.core().thread_builder().clone();
        io.thread = [0, 1]
            .into_iter()
            .map(|node| builder.clone().with_numa_node(node).build(io.thread.id()))
            .find(|thread| *thread != io.thread)
            .unwrap();

        let error = io.context::<TestContext>(|| Ok(())).err().unwrap();

        assert_eq!(error.to_string(), Error::io_outside_worker().to_string());
        runtime.stop().unwrap();
    }
}
