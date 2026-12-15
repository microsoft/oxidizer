// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::{Any, type_name};
use std::cell::{Cell, RefCell};
use std::convert::Infallible;
use std::error::Error;
use std::fmt;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::task::{Wake, Waker};
use std::time::Duration;

use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, DriverRole, IoContext};
use observed::{Sink, emit};
use thread_aware_core::Thread;

use crate::IoRuntime;
use crate::runtime::Resolution;
use crate::telemetry::{
    IoContextName, IoDriverCycleFailed, IoDriverErrorMessage, IoDriverInitializationFailed, IoDriverInitialized, IoDriverRoleLabel,
    IoDriverShutdownFailed, IoDriverStopped,
};

/// Describes why an I/O context could not be resolved.
///
/// This type is not unwind-safe because its driver error may contain arbitrary
/// user-supplied error state.
#[derive(Debug)]
pub enum ContextError<E> {
    /// The options provider returned an error while initializing the context.
    Options(E),
    /// This context type is unavailable because initialization failed.
    Unavailable,
    /// Context or worker-local driver setup failed.
    Driver(DriverError),
}

impl<E> fmt::Display for ContextError<E>
where
    E: fmt::Display,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Options(error) => fmt::Display::fmt(error, f),
            Self::Unavailable => f.write_str("I/O context is unavailable because initialization failed"),
            Self::Driver(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl<E> Error for ContextError<E>
where
    E: Error + 'static,
{
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Options(error) => Some(error),
            Self::Unavailable => None,
            Self::Driver(error) => Some(error),
        }
    }
}

trait ErasedDriver {
    fn execute_cycle(&mut self, cycle: &mut Cycle) -> Result<(), DriverError>;
    fn shutdown(self: Box<Self>) -> Result<(), DriverError>;
}

impl<D> ErasedDriver for D
where
    D: Driver,
{
    fn execute_cycle(&mut self, cycle: &mut Cycle) -> Result<(), DriverError> {
        Driver::execute_cycle(self, cycle)
    }

    fn shutdown(self: Box<Self>) -> Result<(), DriverError> {
        Driver::shutdown(*self)
    }
}

struct LocalContext {
    context: Rc<dyn Any>,
    driver: Box<dyn ErasedDriver>,
    role: DriverRole,
    context_name: &'static str,
}

#[derive(Default)]
struct DriverSet {
    primary: Option<LocalContext>,
    secondaries: Vec<LocalContext>,
}

impl LocalContext {
    fn clone_context<C>(&self) -> C
    where
        C: IoContext,
    {
        self.context
            .downcast_ref::<C>()
            .expect("worker-local I/O contexts are stored under their own TypeId")
            .clone()
    }

    fn context_handle<C>(&self) -> Option<Rc<dyn Any>>
    where
        C: IoContext,
    {
        self.context.is::<C>().then(|| Rc::clone(&self.context))
    }

    fn execute_cycle(&mut self, max_wait: Duration, sink: &Sink) -> Result<(), DriverError> {
        self.driver.execute_cycle(&mut Cycle::new(max_wait)).inspect_err(|error| {
            emit!(
                sink,
                IoDriverCycleFailed {
                    context: IoContextName(self.context_name),
                    role: IoDriverRoleLabel::from(self.role),
                    error: IoDriverErrorMessage::new(error),
                }
            );
        })
    }
}

struct InitializationGuard<'a>(&'a Cell<bool>);

impl Drop for InitializationGuard<'_> {
    fn drop(&mut self) {
        let was_active = self.0.replace(false);
        debug_assert!(was_active, "worker-local I/O initialization guard must be active");
    }
}

#[derive(Default)]
struct DriverInterrupt {
    primary: Mutex<Option<Arc<Waker>>>,
}

impl DriverInterrupt {
    fn set(&self, waker: Waker) {
        let mut primary = self
            .primary
            .lock()
            .expect("a poisoned driver interrupt indicates a runtime invariant failure");
        assert!(
            primary.replace(Arc::new(waker)).is_none(),
            "a worker has at most one primary I/O driver"
        );
    }

    fn clear(&self) {
        let waker = self
            .primary
            .lock()
            .expect("a poisoned driver interrupt indicates a runtime invariant failure")
            .take();
        drop(waker);
    }

    fn wake_primary(&self) {
        let waker = self
            .primary
            .lock()
            .expect("a poisoned driver interrupt indicates a runtime invariant failure")
            .clone();
        if let Some(waker) = waker {
            waker.wake_by_ref();
        }
    }
}

impl Wake for DriverInterrupt {
    fn wake(self: Arc<Self>) {
        self.wake_primary();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.wake_primary();
    }
}

/// Hosts I/O drivers for one Arty worker.
///
/// This type supports the unstable Arty runtime. For applications and
/// libraries, use `arty` instead of depending on this crate directly.
///
/// Dropping the host clears its interrupt target. It then tries to shut down
/// each secondary driver before the primary driver. A returned shutdown error
/// emits a diagnostic but does not stop the remaining shutdowns. A panic from a
/// driver or diagnostic stops shutdown and propagates.
pub struct DriverHost {
    runtime: IoRuntime,
    thread: Thread,
    owner_waker: Waker,
    interrupt: Arc<DriverInterrupt>,
    drivers: RefCell<DriverSet>,
    initializing: Cell<bool>,
    #[cfg(test)]
    before_unavailable_hook: Option<Box<dyn Fn()>>,
    _single_threaded: PhantomData<Rc<()>>,
}

impl fmt::Debug for DriverHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DriverHost").field("thread", &self.thread).finish_non_exhaustive()
    }
}

impl DriverHost {
    pub(crate) fn new(runtime: IoRuntime, thread: Thread, owner_waker: Waker) -> Self {
        Self {
            runtime,
            thread,
            owner_waker,
            interrupt: Arc::new(DriverInterrupt::default()),
            drivers: RefCell::new(DriverSet::default()),
            initializing: Cell::new(false),
            #[cfg(test)]
            before_unavailable_hook: None,
            _single_threaded: PhantomData,
        }
    }

    /// Creates a waker that interrupts the primary driver while it waits.
    ///
    /// The waker and its clones become inert after the host is dropped.
    #[must_use]
    pub fn waker(&self) -> Waker {
        Waker::from(Arc::clone(&self.interrupt))
    }

    /// Reports whether this worker has a primary driver.
    ///
    /// # Panics
    ///
    /// Panics if called while the host is executing a driver cycle or modifying
    /// its driver set.
    #[must_use]
    pub fn has_primary(&self) -> bool {
        self.drivers
            .try_borrow()
            .expect("primary-driver state cannot be inspected during driver execution or initialization")
            .primary
            .is_some()
    }

    /// Returns this worker's context of type `C`.
    ///
    /// The first request for this context type creates its local driver.
    ///
    /// # Errors
    ///
    /// Returns a driver error if this context type is unavailable because
    /// initialization failed, the runtime failed, or access overlaps a driver
    /// operation. It also returns an error when context setup requests another
    /// context that needs driver initialization on this worker, or when driver
    /// creation fails. This wrapper supplies options that cannot fail.
    ///
    /// # Panics
    ///
    /// Panics from the I/O library, context cloning, context relocation,
    /// diagnostics, and violated host invariants propagate.
    pub fn context<C>(&self, options: C::ContextOptions) -> Result<C, DriverError>
    where
        C: IoContext,
    {
        match self.context_with::<C, Infallible>(|| Ok(options)) {
            Ok(context) => Ok(context),
            Err(ContextError::Options(error)) => match error {},
            Err(ContextError::Unavailable) => Err(DriverError::from_message(
                "I/O context is unavailable because initialization failed",
            )),
            Err(ContextError::Driver(error)) => Err(error),
        }
    }

    /// Returns this worker's context of type `C`.
    ///
    /// The request that starts initialization supplies the options provider.
    ///
    /// While the host runs the options provider, a nested request for an
    /// available context can reuse its ready driver. `Unavailable` reports a
    /// context that already failed initialization. `Driver` reports a context
    /// that still needs initialization or a runtime failure, which takes
    /// precedence.
    ///
    /// # Errors
    ///
    /// An options provider error is non-fatal for the runtime. It makes this
    /// context type unavailable for the lifetime of the runtime, without
    /// reserving the primary driver role. Later calls fail without running
    /// their options providers. The runtime remains available for other
    /// context types and tasks.
    ///
    /// After shared context publication, a worker-local driver creation error
    /// marks the shared runtime failed. [`execute_cycle`](Self::execute_cycle)
    /// returns operation errors to its caller; Arty or another embedding caller
    /// owns the shutdown policy for those errors.
    ///
    /// # Panics
    ///
    /// Panics from `options_provider`, the I/O library, context cloning,
    /// context relocation, diagnostics, and violated host invariants propagate.
    pub fn context_with<C, E>(&self, options_provider: impl FnOnce() -> Result<C::ContextOptions, E>) -> Result<C, ContextError<E>>
    where
        C: IoContext,
    {
        self.runtime.check_failed().map_err(ContextError::Driver)?;
        let drivers = self.drivers.try_borrow().map_err(|_borrow_error| {
            ContextError::Driver(DriverError::from_message(
                "I/O context retrieval cannot overlap driver cycle execution",
            ))
        })?;
        let context = drivers
            .primary
            .as_ref()
            .and_then(LocalContext::context_handle::<C>)
            .or_else(|| drivers.secondaries.iter().find_map(LocalContext::context_handle::<C>));
        drop(drivers);
        if let Some(context) = context {
            let context = context
                .downcast_ref::<C>()
                .expect("worker-local I/O contexts are stored under their own TypeId")
                .clone();
            self.runtime.check_failed().map_err(ContextError::Driver)?;
            return Ok(context);
        }
        if self.initializing.replace(true) {
            #[cfg(test)]
            if let Some(hook) = &self.before_unavailable_hook {
                hook();
            }
            if self.runtime.is_unavailable::<C>().map_err(ContextError::Driver)? {
                return Err(ContextError::Unavailable);
            }
            return Err(ContextError::Driver(DriverError::from_message(
                "I/O context retrieval cannot be nested during initialization",
            )));
        }
        let _initialization = InitializationGuard(&self.initializing);
        let Resolution {
            mut context,
            role,
            initialization: _initialization,
        } = self.runtime.resolve_context::<C, E>(options_provider)?;
        self.runtime.check_failed().map_err(ContextError::Driver)?;
        context.relocate(None, &self.thread);
        self.runtime.check_failed().map_err(ContextError::Driver)?;
        let local = match self.create_local_driver::<C>(context, role) {
            Ok(local) => local,
            Err(error) => {
                return Err(ContextError::Driver(self.runtime.fail(error)));
            }
        };
        let context = local.clone_context::<C>();
        let mut drivers = self.drivers.try_borrow_mut().map_err(|_borrow_error| {
            ContextError::Driver(DriverError::from_message(
                "I/O driver initialization cannot overlap cycle execution",
            ))
        })?;
        match local.role {
            DriverRole::Primary => {
                assert!(
                    drivers.primary.replace(local).is_none(),
                    "a worker has at most one primary I/O driver"
                );
            }
            DriverRole::Secondary => drivers.secondaries.push(local),
        }
        drop(drivers);
        self.runtime.check_failed().map_err(ContextError::Driver)?;
        Ok(context)
    }

    #[cfg(test)]
    fn set_before_unavailable_hook(&mut self, hook: Box<dyn Fn()>) {
        self.before_unavailable_hook = Some(hook);
    }

    /// Shuts down one driver that is already detached from the host.
    fn shutdown_local(&self, local: LocalContext) {
        let context = IoContextName(local.context_name);
        let role = IoDriverRoleLabel::from(local.role);
        match local.driver.shutdown() {
            Ok(()) => emit!(self.runtime.sink(), IoDriverStopped { context, role }),
            Err(error) => {
                emit!(
                    self.runtime.sink(),
                    IoDriverShutdownFailed {
                        context,
                        role,
                        error: IoDriverErrorMessage::new(&error),
                    }
                );
            }
        }
    }

    /// Detaches all drivers before it calls driver shutdown callbacks.
    fn shutdown_drivers(&self) {
        self.interrupt.clear();
        let mut drivers = self.drivers.borrow_mut();
        let primary = drivers.primary.take();
        let secondaries = std::mem::take(&mut drivers.secondaries);
        drop(drivers);
        for local in secondaries.into_iter().chain(primary) {
            self.shutdown_local(local);
        }
    }

    fn create_local_driver<C>(&self, mut context: C, role: DriverRole) -> Result<LocalContext, DriverError>
    where
        C: IoContext,
    {
        let options = DriverOptions::new(self.thread.clone(), self.owner_waker.clone(), role);
        let driver = context.driver(options).inspect_err(|error| {
            emit!(
                self.runtime.sink(),
                IoDriverInitializationFailed {
                    context: IoContextName(type_name::<C>()),
                    role: IoDriverRoleLabel::from(role),
                    error: IoDriverErrorMessage::new(error),
                }
            );
        })?;
        if role == DriverRole::Primary {
            self.interrupt.set(driver.waker());
        }
        emit!(
            self.runtime.sink(),
            IoDriverInitialized {
                context: IoContextName(type_name::<C>()),
                role: IoDriverRoleLabel::from(role),
            }
        );
        Ok(LocalContext {
            context: Rc::new(context),
            driver: Box::new(driver),
            role,
            context_name: type_name::<C>(),
        })
    }

    /// Runs one cycle of each secondary driver, then the primary driver.
    ///
    /// # Errors
    ///
    /// Returns the first driver cycle failure after emitting its diagnostic.
    ///
    /// # Panics
    ///
    /// Panics from drivers, diagnostics, and violated host invariants
    /// propagate.
    // The runtime calls this exported wrapper on every worker cycle. It is a
    // cross-crate hot path under the first inline rule in docs/performance.md.
    #[inline]
    pub fn execute_cycle(&self, max_wait: Duration) -> Result<(), DriverError> {
        let mut drivers = self
            .drivers
            .try_borrow_mut()
            .map_err(|_borrow_error| DriverError::from_message("I/O driver cycle execution cannot be nested"))?;
        for local in &mut drivers.secondaries {
            local.execute_cycle(Duration::ZERO, self.runtime.sink())?;
        }
        if let Some(primary) = drivers.primary.as_mut() {
            primary.execute_cycle(max_wait, self.runtime.sink())?;
        }
        Ok(())
    }
}

impl Drop for DriverHost {
    fn drop(&mut self) {
        self.shutdown_drivers();
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::convert::Infallible;
    use std::error::Error as StdError;
    use std::io::Error as StdIoError;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, Weak, mpsc};
    use std::task::Waker;

    use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, IoContext};
    use observed::Sink;
    use static_assertions::{assert_impl_all, assert_not_impl_any};
    use thread_aware::{Thread, ThreadAware, ThreadBuilder};

    use crate::{ContextError, IoRuntime};

    assert_impl_all!(ContextError<StdIoError>: Send, Sync);
    assert_not_impl_any!(ContextError<Rc<()>>: Send, Sync);
    assert_not_impl_any!(
        ContextError<Infallible>:
            std::panic::UnwindSafe,
            std::panic::RefUnwindSafe
    );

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

    #[derive(Clone)]
    struct NestedTestContext;

    impl ThreadAware for NestedTestContext {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    impl IoContext for NestedTestContext {
        type ContextOptions = ();
        type Driver = TestDriver;

        fn new((): Self::ContextOptions) -> Self {
            Self
        }

        fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
            Ok(TestDriver)
        }
    }

    /// Coordinates a blocked shared-context clone and observes driver creation.
    struct BlockingDriverState {
        block_next_clone: AtomicBool,
        clone_started: mpsc::SyncSender<()>,
        release_clone: Mutex<bool>,
        clone_released: Condvar,
        driver_calls: AtomicBool,
    }

    /// Blocks one clone so a fatal failure can race with driver creation.
    struct BlockingDriverContext {
        state: Arc<BlockingDriverState>,
    }

    impl Clone for BlockingDriverContext {
        fn clone(&self) -> Self {
            if self.state.block_next_clone.swap(false, Ordering::AcqRel) {
                self.state.clone_started.send(()).unwrap();
                let released = self.state.release_clone.lock().unwrap();
                let _released = self.state.clone_released.wait_while(released, |released| !*released).unwrap();
            }
            Self {
                state: Arc::clone(&self.state),
            }
        }
    }

    impl ThreadAware for BlockingDriverContext {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    impl IoContext for BlockingDriverContext {
        type ContextOptions = Arc<BlockingDriverState>;
        type Driver = TestDriver;

        fn new(options: Self::ContextOptions) -> Self {
            Self { state: options }
        }

        fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
            assert!(
                !self.state.driver_calls.swap(true, Ordering::AcqRel),
                "the second host must not create a driver after fatal failure"
            );
            Ok(TestDriver)
        }
    }

    /// Records a fatal failure while returning a valid driver.
    #[derive(Clone)]
    struct RuntimeFailingDriverContext {
        /// The option retains the runtime only until the driver factory consumes it.
        runtime: Arc<Mutex<Option<IoRuntime>>>,
    }

    /// Records a fatal runtime failure during context relocation.
    #[derive(Clone)]
    struct RuntimeFailingRelocateContext {
        runtime: Arc<RuntimeFailingRelocateState>,
    }

    /// Shares the runtime and driver-call observation with the relocation test.
    struct RuntimeFailingRelocateState {
        runtime: Weak<IoRuntime>,
        driver_calls: AtomicBool,
    }

    impl ThreadAware for RuntimeFailingRelocateContext {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {
            let runtime = self
                .runtime
                .runtime
                .upgrade()
                .expect("the test retains the runtime through relocation");
            _ = runtime.fail(DriverError::from_message("failure during relocation"));
        }
    }

    impl IoContext for RuntimeFailingRelocateContext {
        type ContextOptions = Arc<RuntimeFailingRelocateState>;
        type Driver = TestDriver;

        fn new(options: Self::ContextOptions) -> Self {
            Self { runtime: options }
        }

        fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
            self.runtime.driver_calls.store(true, Ordering::Release);
            Ok(TestDriver)
        }
    }

    impl ThreadAware for RuntimeFailingDriverContext {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    impl IoContext for RuntimeFailingDriverContext {
        type ContextOptions = Arc<Mutex<Option<IoRuntime>>>;
        type Driver = TestDriver;

        fn new(options: Self::ContextOptions) -> Self {
            Self { runtime: options }
        }

        fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
            let runtime = self
                .runtime
                .lock()
                .unwrap()
                .take()
                .expect("the driver factory runs once for a runtime-failing context");
            _ = runtime.fail(DriverError::from_message("driver reported fatal failure"));
            Ok(TestDriver)
        }
    }

    #[test]
    fn context_error_unavailable_display_explains_initialization_failure() {
        let message = ContextError::<StdIoError>::Unavailable.to_string();

        assert!(message.contains("unavailable"));
        assert!(message.contains("initialization failed"));
    }

    #[test]
    fn context_error_options_preserves_provider_error() {
        let options = StdIoError::other("options payload");
        let options = ContextError::Options(options);
        assert_eq!(
            StdError::source(&options)
                .unwrap()
                .downcast_ref::<StdIoError>()
                .unwrap()
                .to_string(),
            "options payload"
        );
    }

    #[test]
    fn context_error_unavailable_has_no_source() {
        let unavailable = ContextError::<StdIoError>::Unavailable;

        assert!(StdError::source(&unavailable).is_none());
    }

    #[test]
    fn context_error_driver_preserves_driver_error() {
        let driver = ContextError::<StdIoError>::Driver(DriverError::from_message("driver payload"));

        assert_eq!(
            StdError::source(&driver)
                .unwrap()
                .downcast_ref::<DriverError>()
                .unwrap()
                .to_string(),
            "driver payload"
        );
    }

    #[test]
    fn nested_lookup_observes_failure_recorded_during_provider() {
        let thread = ThreadBuilder::default().build(std::thread::current().id());
        let runtime = IoRuntime::new(Sink::noop());
        let host = runtime.clone().driver_host(thread, Waker::noop().clone()).unwrap();
        let nested_errors = Arc::new(Mutex::new(Vec::new()));
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let failing = std::thread::spawn(move || {
            started_rx.recv().unwrap();
            _ = runtime.fail(DriverError::from_message("failure during options provider"));
            release_tx.send(()).unwrap();
        });

        let error = host
            .context_with::<TestContext, Infallible>(|| {
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                let error = host.context_with::<NestedTestContext, Infallible>(|| Ok(())).err().unwrap();
                nested_errors.lock().unwrap().push(error.to_string());
                assert!(matches!(error, ContextError::Driver(_)));
                Ok(())
            })
            .err()
            .unwrap();
        failing.join().unwrap();

        assert!(matches!(error, ContextError::Driver(_)));
        assert_eq!(error.to_string(), "failure during options provider");
        assert_eq!(nested_errors.lock().unwrap().as_slice(), ["failure during options provider"]);
    }

    #[test]
    fn nested_unavailability_check_returns_failure_without_panicking() {
        let thread = ThreadBuilder::default().build(std::thread::current().id());
        let runtime = IoRuntime::new(Sink::noop());
        let mut host = runtime.clone().driver_host(thread, Waker::noop().clone()).unwrap();
        let unavailable = host
            .context_with::<TestContext, StdIoError>(|| Err(StdIoError::other("options failed")))
            .err()
            .unwrap();
        assert!(matches!(unavailable, ContextError::Options(_)));
        let (failed_tx, failed_rx) = mpsc::channel();
        let (checked_tx, checked_rx) = mpsc::channel();
        host.set_before_unavailable_hook(Box::new(move || {
            let failing = std::thread::spawn({
                let runtime = runtime.clone();
                let failed_tx = failed_tx.clone();
                move || {
                    _ = runtime.fail(DriverError::from_message("failure before availability check"));
                    failed_tx.send(()).unwrap();
                }
            });
            failed_rx.recv().unwrap();
            failing.join().unwrap();
            checked_tx.send(()).unwrap();
        }));

        let error = host
            .context_with::<NestedTestContext, Infallible>(|| {
                let nested = host.context::<TestContext>(()).err().unwrap();
                assert_eq!(nested.to_string(), "failure before availability check");
                Ok(())
            })
            .err()
            .unwrap();

        assert_eq!(error.to_string(), "failure before availability check");
        checked_rx.recv().unwrap();
    }

    #[test]
    fn driver_that_fails_runtime_before_returning_is_rejected_without_panicking() {
        let thread = ThreadBuilder::default().build(std::thread::current().id());
        let runtime = IoRuntime::new(Sink::noop());
        let host = runtime.clone().driver_host(thread, Waker::noop().clone()).unwrap();

        let runtime_options = Arc::new(Mutex::new(Some(runtime)));
        let error = host.context::<RuntimeFailingDriverContext>(runtime_options).err().unwrap();

        assert_eq!(error.to_string(), "driver reported fatal failure");
    }

    #[test]
    fn fatal_failure_during_relocation_prevents_local_driver_creation() {
        let thread = ThreadBuilder::default().build(std::thread::current().id());
        let runtime = Arc::new(IoRuntime::new(Sink::noop()));
        let host = runtime.as_ref().clone().driver_host(thread, Waker::noop().clone()).unwrap();
        let state = Arc::new(RuntimeFailingRelocateState {
            runtime: Arc::downgrade(&runtime),
            driver_calls: AtomicBool::new(false),
        });

        let error = host
            .context_with::<RuntimeFailingRelocateContext, Infallible>(|| Ok(Arc::clone(&state)))
            .err()
            .unwrap();

        assert!(matches!(error, ContextError::Driver(_)));
        assert_eq!(error.to_string(), "failure during relocation");
        assert!(!state.driver_calls.load(Ordering::Acquire));
    }

    #[test]
    fn fatal_failure_during_registered_clone_prevents_local_driver_creation() {
        let runtime = IoRuntime::new(Sink::noop());
        let thread = ThreadBuilder::default().build(std::thread::current().id());
        let first_host = runtime.clone().driver_host(thread, Waker::noop().clone()).unwrap();
        let (clone_started_tx, clone_started_rx) = mpsc::sync_channel(1);
        let state = Arc::new(BlockingDriverState {
            block_next_clone: AtomicBool::new(false),
            clone_started: clone_started_tx,
            release_clone: Mutex::new(false),
            clone_released: Condvar::new(),
            driver_calls: AtomicBool::new(false),
        });
        _ = first_host.context::<BlockingDriverContext>(Arc::clone(&state)).unwrap();
        state.block_next_clone.store(true, Ordering::Release);

        let lookup = std::thread::spawn({
            let runtime = runtime.clone();
            let state = Arc::clone(&state);
            move || {
                let thread = ThreadBuilder::default().build(std::thread::current().id());
                let host = runtime.driver_host(thread, Waker::noop().clone()).unwrap();
                host.context::<BlockingDriverContext>(state).err().unwrap()
            }
        });
        clone_started_rx.recv().unwrap();
        let recorded = runtime.fail(DriverError::from_message("failure during registered clone"));
        assert_eq!(recorded.to_string(), "failure during registered clone");
        *state.release_clone.lock().unwrap() = true;
        state.clone_released.notify_all();

        let error = lookup.join().unwrap();
        assert_eq!(error.to_string(), "failure during registered clone");
        assert!(state.driver_calls.load(Ordering::Acquire));
    }

    #[test]
    fn context_returns_borrow_conflict_without_poisoning_runtime() {
        let thread = ThreadBuilder::default().build(std::thread::current().id());
        let runtime = IoRuntime::new(Sink::noop());
        let host = runtime.driver_host(thread, Waker::noop().clone()).unwrap();
        // The live driver-container borrow is not exposed by the public host.
        let executing = host.drivers.borrow_mut();
        let error = host.context::<TestContext>(()).err().unwrap();
        assert_eq!(error.to_string(), "I/O context retrieval cannot overlap driver cycle execution");
        drop(executing);
        host.context::<TestContext>(()).unwrap();
    }

    #[test]
    fn initialization_returns_mutable_borrow_conflict_and_restores_initializing_flag() {
        let thread = ThreadBuilder::default().build(std::thread::current().id());
        let runtime = IoRuntime::new(Sink::noop());
        let host = runtime.driver_host(thread, Waker::noop().clone()).unwrap();
        let executing = host.drivers.borrow();
        let error = host.context::<TestContext>(()).err().unwrap();
        assert_eq!(error.to_string(), "I/O driver initialization cannot overlap cycle execution");
        assert!(!host.initializing.get());
        drop(executing);
        assert!(host.drivers.borrow().primary.is_none());
    }

    #[test]
    fn cached_context_rechecks_failure_created_by_its_clone() {
        struct FailingClone {
            runtime: Weak<IoRuntime>,
            fail: Arc<AtomicBool>,
        }
        impl Clone for FailingClone {
            fn clone(&self) -> Self {
                if self.fail.load(Ordering::Relaxed) {
                    _ = self.runtime.upgrade().unwrap().fail(DriverError::from_message("clone failed"));
                }
                Self {
                    runtime: Weak::clone(&self.runtime),
                    fail: Arc::clone(&self.fail),
                }
            }
        }
        impl thread_aware::ThreadAware for FailingClone {
            fn relocate(&mut self, _: Option<&thread_aware::Thread>, _: &thread_aware::Thread) {}
        }
        impl IoContext for FailingClone {
            type ContextOptions = Self;
            type Driver = TestDriver;
            fn new(options: Self) -> Self {
                options
            }
            fn driver(&mut self, _: DriverOptions) -> Result<TestDriver, DriverError> {
                Ok(TestDriver)
            }
        }
        let runtime = Arc::new(IoRuntime::new(Sink::noop()));
        let thread = ThreadBuilder::default().build(std::thread::current().id());
        let host = runtime.as_ref().clone().driver_host(thread, Waker::noop().clone()).unwrap();
        let fail = Arc::new(AtomicBool::new(false));
        let options = FailingClone {
            runtime: Arc::downgrade(&runtime),
            fail: Arc::clone(&fail),
        };
        host.context::<FailingClone>(options.clone()).unwrap();
        fail.store(true, Ordering::Relaxed);
        let error = host.context::<FailingClone>(options).err().unwrap();
        assert_eq!(error.to_string(), "clone failed");
    }
}
