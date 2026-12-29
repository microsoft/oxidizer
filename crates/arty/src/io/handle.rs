// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::type_name;
use std::error::Error as StdError;
use std::fmt;
use std::ops::Deref;

use arty_io_core::{DriverError, IoContext};
use arty_io_host::IoRuntime;
use performables::arc::Arc;
use performables::sync::channel;
use thread_aware::{Thread, ThreadAware};

use crate::io::driver_host::{ContextLookup, RuntimeDriverHost};
use crate::runtime::Error;
use crate::runtime::dispatch::{DispatcherClient, WorkerRef};
use crate::runtime::worker::asynchronous::LocalWorker;

/// Provides access to an Arty runtime's I/O contexts.
///
/// Obtain this value from [`Context`](crate::task::Context) and pass it to an
/// I/O library's endpoint builder. The library keeps the concrete context and
/// options types private. A clone inherits the source handle's current worker
/// assignment when it is created. [Relocation](crate::core::ThreadAware)
/// updates that assignment when the clone moves to another worker in the same
/// runtime. Access fails when the assigned worker is no longer available. A
/// non-worker thread can call [`context`](Self::context), which blocks while
/// the assigned worker handles the request. A saved clone can regain access
/// when the same thread reattaches at the same thread coordinate. Access fails
/// if that coordinate changes, including a change to its recorded NUMA node.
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
    /// A successful call creates and installs the driver on the worker assigned
    /// to this `Io` value. Drivers on other workers are initialized when those
    /// workers first request the context.
    ///
    /// Each context type has at most one initialization attempt. The request
    /// that starts that attempt runs its `options_provider`.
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
        options_provider: impl FnOnce() -> Result<C::ContextOptions, Box<dyn StdError + Send + Sync>> + Send + 'static,
    ) -> Result<ContextHandle<C>, Error>
    where
        C: IoContext,
    {
        if let Some(error) = runtime_error(&self.dispatcher) {
            return Err(error);
        }

        let options_provider = match RuntimeDriverHost::try_context_current(&self.runtime, &self.thread, options_provider) {
            ContextLookup::Resolved(result) => return result.map(|inner| ContextHandle { io: self.clone(), inner }),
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
        let inner = self.dispatch_context_to_worker::<C>(&worker, options_provider)?;
        Ok(ContextHandle { io: self.clone(), inner })
    }

    /// Dispatches context resolution to an already selected worker.
    ///
    /// The caller already matched the assigned worker. This method submits the
    /// request to that worker and waits on the caller's thread for its result.
    fn dispatch_context_to_worker<C>(
        &self,
        worker: &WorkerRef,
        options_provider: impl FnOnce() -> Result<C::ContextOptions, Box<dyn StdError + Send + Sync>> + Send + 'static,
    ) -> Result<C, Error>
    where
        C: IoContext,
    {
        let (result_tx, result_rx) = channel::unbounded();
        let io = self.clone();
        let access = Box::new(move || {
            // Record the worker panic before closing `result_tx` so a waiting
            // external caller observes the worker panic rather than a closed
            // channel, without treating discarded queued commands as panics.
            let result_tx = scopeguard::guard(result_tx, |result_tx| {
                _ = io.dispatcher.core().fail(Error::worker_panicked());
                drop(result_tx);
            });
            let result = RuntimeDriverHost::context_current_assigned(&io.runtime, &io.thread, options_provider);
            let result_tx = scopeguard::ScopeGuard::into_inner(result_tx);
            _ = result_tx.send(result);
        });
        self.dispatcher.core().access_io(worker, access)?;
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

/// A runtime-bound handle to an I/O context of type `C`.
///
/// Returned by [`Io::context`]. Dereferences to `C` for normal I/O operations
/// and keeps the owning runtime's [`Io`] association so that
/// [`ThreadAware::relocate`] automatically initializes `C`'s worker-local
/// driver on the destination worker when this handle moves to another worker in
/// the same runtime.
///
/// I/O libraries should store `ContextHandle<C>` inside their `ThreadAware`
/// endpoints and clients instead of a bare `C` so that relocating an endpoint
/// onto a worker that has not previously requested `C` installs that worker's
/// driver automatically.
#[derive(Clone)]
pub struct ContextHandle<C> {
    /// Retains the runtime and current worker assignment for relocation.
    io: Io,
    /// Holds the worker-local I/O context value.
    inner: C,
}

impl<C> ContextHandle<C> {
    /// Consumes this handle and returns the underlying context `C`.
    ///
    /// Relocating the returned bare `C` to another worker in the runtime does
    /// not initialize that worker's I/O driver automatically.
    #[must_use]
    pub fn into_inner(self) -> C {
        self.inner
    }
}

impl<C> Deref for ContextHandle<C> {
    type Target = C;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl<C> fmt::Debug for ContextHandle<C>
where
    C: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("io", &self.io)
            .field("context", &self.inner)
            .finish()
    }
}

impl<C> ThreadAware for ContextHandle<C>
where
    C: IoContext,
{
    // #[gamma::skip(parameter.default_shadow, reason = "The source coordinate is unused because Io::relocate resolves ownership from destination alone.")]
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        assert_eq!(
            destination.id(),
            std::thread::current().id(),
            "ThreadAware::relocate must be called on the destination thread"
        );

        // Relocation to a thread outside this runtime cannot initialize a driver in this runtime.
        // #[gamma::skip(cond.always_false, reason = "Io::relocate and RuntimeDriverHost::try_context_current already enforce runtime and thread ownership, so skipping this early return is behaviorally equivalent.")]
        if !self.io.dispatcher.owns(destination) {
            return;
        }

        self.io.relocate(source, destination);
        if runtime_error(&self.io.dispatcher).is_none()
            && let ContextLookup::Resolved(Ok(context)) =
                RuntimeDriverHost::try_context_current(&self.io.runtime, &self.io.thread, already_initialized_options::<C>)
        {
            self.inner = context;
        }
    }
}

/// Options provider used when relocating an existing [`ContextHandle`].
///
/// A [`ContextHandle`] is only constructed after `C` has been published as ready
/// in the runtime, so `IoRuntime` reuses the registered prototype and never calls
/// this provider.
#[cfg_attr(coverage_nightly, coverage(off))]
fn already_initialized_options<C>() -> Result<C::ContextOptions, Box<dyn StdError + Send + Sync>>
where
    C: IoContext,
{
    unreachable!("a ContextHandle only exists for a context type that is already initialized in its runtime")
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
    use std::sync::mpsc;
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

            // Intentional implementation-detail check: verify abandoned access retains the actual
            // shutdown or channel failure instead of replacing it with only a category.
            let mut source = Some(&error as &dyn StdError);
            let mut preserved_shutdown = false;
            let mut preserved_channel_close = false;
            while let Some(current) = source {
                if let Some(shutdown) = current.downcast_ref::<arty_executor::ShutdownError>() {
                    preserved_shutdown = std::ptr::eq(
                        shutdown.inner().downcast_ref::<std::io::Error>().unwrap(),
                        cause.inner().downcast_ref::<std::io::Error>().unwrap(),
                    );
                }
                if current
                    .downcast_ref::<performables::Error>()
                    .is_some_and(performables::Error::is_closed)
                {
                    preserved_channel_close = true;
                }
                source = current.source();
            }
            assert_eq!(preserved_shutdown, stopped);
            assert_eq!(preserved_channel_close, !stopped);
        }
    }

    #[test]
    fn blocking_marker_io_lookup_survives_scheduler_slot_teardown() {
        let runtime = crate::runtime::Runtime::builder().build().unwrap();
        let context = runtime.scheduler().block_on(async |cx| cx).unwrap();
        let scheduler = context.scheduler().clone();
        let io = context.io().clone();
        let (completed, observed) = mpsc::channel();

        let worker = std::thread::spawn(move || {
            IO_ON_DROP.with(|owner| {
                assert!(owner.replace(Some(IoOnDrop { io, completed })).is_none());
            });
            WorkerMarker::attach();
            scheduler.spawn(async |_| {}).join().unwrap();
        });

        testing::execute_or_terminate_process(move || {
            worker.join().unwrap();
            testing::recv_with_watchdog(&observed).unwrap();
            runtime.stop().unwrap();
        });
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
