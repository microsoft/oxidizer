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

/// Access to the I/O contexts of an Arty runtime.
///
/// Get it from [`Context`](crate::task::Context), and pass it to the endpoint builder of an I/O
/// library, which keeps its concrete context and option types private. A clone keeps the worker
/// assignment. [Relocation](crate::core::ThreadAware) to another worker of the same runtime moves
/// the assignment there. If the thread of the assigned worker attaches again, a clone reaches the
/// new worker, unless the thread now records another NUMA node. Context access then fails, as it
/// does after the worker is gone. A thread outside Arty can call [`context`](Self::context) on a
/// clone. The call blocks that thread until the assigned worker responds.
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

    /// Returns the runtime's context of type `C`, creating it on the first request.
    ///
    /// An I/O library calls this method internally, and keeps `C` and its options out of its
    /// public API.
    ///
    /// `options_provider` creates the configuration for a new context. Arty
    /// calls it when it attempts to initialize the runtime's first context of
    /// type `C`.
    ///
    /// Arty creates each context type once per runtime. The first successful
    /// initialization determines that context's options. Calls that reuse an
    /// initialized context do not call their options providers.
    ///
    /// While Arty runs the options provider, a nested context lookup can reuse a
    /// driver that is ready on the worker identified by this `Io` value's thread
    /// coordinate. A lookup that must initialize another driver returns an
    /// error.
    ///
    /// Arty moves the options provider to the worker identified by this `Io`
    /// value's thread coordinate. For a call from a thread that does not run an
    /// Arty worker, that worker can run on a different thread. `Send` permits
    /// this move, and `'static` keeps queued access from borrowing data that
    /// can expire before the worker runs it.
    ///
    /// # Panics
    ///
    /// Panics if context access cannot complete. This can occur during shutdown,
    /// when called from another Arty async worker, or when driver creation fails.
    /// When this method runs on the worker identified by this `Io` value's
    /// thread coordinate, panics from `options_provider`, the I/O library,
    /// runtime-reporting code, or broken internal assumptions pass through this
    /// method. When the call originates on a thread that is not an Arty worker,
    /// a provider panic stops the worker and the caller receives a separate
    /// context-access panic.
    #[must_use]
    pub fn context<C>(&self, options_provider: impl FnOnce() -> C::ContextOptions + Send + 'static) -> C
    where
        C: IoContext,
    {
        match self.try_context(options_provider) {
            Ok(context) => context,
            Err(error) => panic_context(&error),
        }
    }

    /// Returns the context of type `C` like [`context`](Self::context), but reports failures as errors.
    ///
    /// The driver of the requesting worker is ready before this method returns.
    /// Other workers create their driver when they first request the context.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] in these cases:
    ///
    /// - Arty cannot create the driver of the worker. Arty then also requests runtime shutdown.
    /// - The runtime is shutting down.
    /// - This `Io` value does not belong to an active worker.
    /// - Another Arty async worker, of this or a different runtime, calls this method.
    /// - Code that creates a context requests another context before it finishes.
    pub(crate) fn try_context<C>(&self, options_provider: impl FnOnce() -> C::ContextOptions + Send + 'static) -> Result<C, Error>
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
        options_provider: impl FnOnce() -> C::ContextOptions + Send + 'static,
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

#[cold]
#[inline(never)]
#[expect(clippy::panic, reason = "context intentionally converts returned runtime errors into panics")]
fn panic_context(error: &Error) -> ! {
    panic!("failed to access Arty I/O context: {error}");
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
            _ = self.io.context::<TestContext>(|| ());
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

    /// Options type that proves providers can return values that cannot be cloned.
    struct MoveOnlyOptions;

    /// Minimal context used to exercise move-only provider results.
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
                    _ = cx.io().context::<MoveOnlyContext>(move || {
                        provider_calls.fetch_add(1, Ordering::SeqCst);
                        MoveOnlyOptions
                    });
                }
            })
            .unwrap();

        // `block_on` does not return until the task and provider complete.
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

        let error = io.try_context::<TestContext>(|| ()).err().unwrap();

        assert_eq!(error.to_string(), Error::io_outside_worker().to_string());
        runtime.stop().unwrap();
    }
}
