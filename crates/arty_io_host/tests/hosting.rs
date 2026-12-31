// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests the public behavior of the unstable Arty driver host.

#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

use std::any::type_name;
use std::cell::{Cell, RefCell};
use std::convert::Infallible;
use std::io::Error as StdIoError;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{RawWaker, RawWakerVTable, Wake, Waker};
use std::time::Duration;
use std::{error, fmt};

use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, DriverRole, IoContext};
use arty_io_host::{ContextError, DriverHost, IoRuntime};
use observed::{Severity, Value};
use observed_testing::{CapturedEvent, MockProcessor, TEST_ID, test_emitter};
use thread_aware::{Thread, ThreadAware, ThreadBuilder};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    First,
    Second,
}

#[derive(Default)]
struct State {
    roles: Mutex<Vec<(Kind, DriverRole)>>,
    relocations: Mutex<Vec<(Kind, Thread)>>,
    driver_threads: Mutex<Vec<(Kind, Thread)>>,
    cycles: Mutex<Vec<(Kind, Duration)>>,
    shutdown_order: Mutex<Vec<Kind>>,
    nested_context_errors: Mutex<Vec<ContextError<Infallible>>>,
    nested_cycle_errors: Mutex<Vec<String>>,
    driver_waker: Mutex<Option<Waker>>,
    panic_shutdown: Mutex<Option<Kind>>,
    // These test-only values use SeqCst for clear observations. Channels and
    // joins control the order of work across threads.
    context_calls: AtomicUsize,
    format_calls: AtomicUsize,
    shutdowns: AtomicUsize,
    panic_context: AtomicBool,
    panic_initialization: AtomicBool,
    fail_initialization: AtomicBool,
    fail_cycle: AtomicBool,
    reenter_cycle: AtomicBool,
    fail_shutdown: AtomicBool,
    interrupts: AtomicUsize,
}

#[derive(Clone)]
struct Context<const SECOND: bool> {
    state: Arc<State>,
}

impl<const SECOND: bool> ThreadAware for Context<SECOND> {
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        assert!(source.is_none());
        let kind = if SECOND { Kind::Second } else { Kind::First };
        self.state.relocations.lock().unwrap().push((kind, destination.clone()));
    }
}

#[derive(Clone)]
struct ReentrantContext {
    state: Arc<State>,
}

impl ThreadAware for ReentrantContext {
    fn relocate(&mut self, source: Option<&Thread>, _destination: &Thread) {
        assert!(source.is_none());
    }
}

impl IoContext for ReentrantContext {
    type ContextOptions = (IoRuntime, Arc<State>);
    type Driver = TestDriver;

    fn new((runtime, state): Self::ContextOptions) -> Self {
        let thread = ThreadBuilder::default().build(std::thread::current().id());
        let host = runtime.driver_host(thread, Waker::noop().clone()).unwrap();
        let _ = host.context::<Context<true>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
        Self { state }
    }

    fn driver(&mut self, options: DriverOptions) -> Result<Self::Driver, DriverError> {
        self.state.roles.lock().unwrap().push((Kind::First, options.role()));
        Ok(TestDriver {
            kind: Kind::First,
            state: Arc::clone(&self.state),
        })
    }
}

/// Requests its own type from a second host during driver creation.
///
/// The shared context is available before this request.
#[derive(Clone)]
struct SameTypeReentrantContext {
    state: Arc<State>,
}

impl ThreadAware for SameTypeReentrantContext {
    fn relocate(&mut self, source: Option<&Thread>, _destination: &Thread) {
        assert!(source.is_none());
    }
}

impl IoContext for SameTypeReentrantContext {
    type ContextOptions = Arc<State>;
    type Driver = TestDriver;

    fn new(options: Self::ContextOptions) -> Self {
        Self { state: options }
    }

    fn driver(&mut self, options: DriverOptions) -> Result<Self::Driver, DriverError> {
        self.state.roles.lock().unwrap().push((Kind::First, options.role()));
        let error = SAME_TYPE_RUNTIME.with_borrow(|runtime| {
            host(runtime.as_ref().unwrap())
                .context::<Self, Infallible>(|| Ok(Arc::clone(&self.state)))
                .err()
                .unwrap()
        });
        self.state.nested_context_errors.lock().unwrap().push(error);
        Ok(TestDriver {
            kind: Kind::First,
            state: Arc::clone(&self.state),
        })
    }
}

/// Requests its own type from a second host during context creation.
///
/// The shared context is not available before this request.
#[derive(Clone)]
struct SameTypeContextReentrantContext {
    state: Arc<State>,
}

impl ThreadAware for SameTypeContextReentrantContext {
    fn relocate(&mut self, source: Option<&Thread>, _destination: &Thread) {
        assert!(source.is_none());
    }
}

impl IoContext for SameTypeContextReentrantContext {
    type ContextOptions = (IoRuntime, Arc<State>);
    type Driver = TestDriver;

    fn new((runtime, state): Self::ContextOptions) -> Self {
        let error = host(&runtime)
            .context::<Self, Infallible>(|| Ok((runtime.clone(), Arc::clone(&state))))
            .err()
            .unwrap();
        state.nested_context_errors.lock().unwrap().push(error);
        Self { state }
    }

    fn driver(&mut self, options: DriverOptions) -> Result<Self::Driver, DriverError> {
        self.state.roles.lock().unwrap().push((Kind::First, options.role()));
        Ok(TestDriver {
            kind: Kind::First,
            state: Arc::clone(&self.state),
        })
    }
}

#[derive(Clone)]
struct HandledFailureContext {
    state: Arc<State>,
}

impl ThreadAware for HandledFailureContext {
    fn relocate(&mut self, source: Option<&Thread>, _destination: &Thread) {
        assert!(source.is_none());
    }
}

impl IoContext for HandledFailureContext {
    type ContextOptions = (IoRuntime, Arc<State>);
    type Driver = TestDriver;

    fn new((runtime, state): Self::ContextOptions) -> Self {
        state.fail_initialization.store(true, Ordering::SeqCst);
        let host = host(&runtime);
        let _ = host.context::<Context<true>, Infallible>(|| Ok(Arc::clone(&state)));
        state.fail_initialization.store(false, Ordering::SeqCst);
        Self { state }
    }

    fn driver(&mut self, options: DriverOptions) -> Result<Self::Driver, DriverError> {
        self.state.roles.lock().unwrap().push((Kind::First, options.role()));
        Ok(TestDriver {
            kind: Kind::First,
            state: Arc::clone(&self.state),
        })
    }
}

#[derive(Clone)]
struct FormattingFailureContext {
    state: Arc<State>,
}

impl ThreadAware for FormattingFailureContext {
    fn relocate(&mut self, source: Option<&Thread>, _destination: &Thread) {
        assert!(source.is_none());
    }
}

impl IoContext for FormattingFailureContext {
    type ContextOptions = Arc<State>;
    type Driver = FormattingFailureDriver;

    fn new(options: Self::ContextOptions) -> Self {
        Self { state: options }
    }

    fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
        Err(DriverError::from_source(ReentrantFormatError {
            state: Arc::clone(&self.state),
        }))
    }
}

struct FormattingFailureDriver;

impl Driver for FormattingFailureDriver {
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

#[derive(derive_more::Debug)]
struct ReentrantFormatError {
    #[debug(skip)]
    state: Arc<State>,
}

impl fmt::Display for ReentrantFormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.state.format_calls.fetch_add(1, Ordering::SeqCst);
        FORMAT_RUNTIME.with_borrow(|runtime| {
            let host = host(runtime.as_ref().expect("the formatter test installs its runtime"));
            let _ = host.context::<Context<true>, Infallible>(|| Ok(Arc::clone(&self.state))).unwrap();
        });
        f.write_str("formatting failed")
    }
}

impl error::Error for ReentrantFormatError {}

thread_local! {
    static FORMAT_RUNTIME: RefCell<Option<IoRuntime>> = const { RefCell::new(None) };
    static SAME_TYPE_RUNTIME: RefCell<Option<IoRuntime>> = const { RefCell::new(None) };
}

impl<const SECOND: bool> IoContext for Context<SECOND> {
    type ContextOptions = Arc<State>;
    type Driver = TestDriver;

    fn new(options: Self::ContextOptions) -> Self {
        options.context_calls.fetch_add(1, Ordering::SeqCst);
        assert!(!options.panic_context.load(Ordering::SeqCst), "context construction failed");
        Self { state: options }
    }

    fn driver(&mut self, options: DriverOptions) -> Result<Self::Driver, DriverError> {
        let kind = if SECOND { Kind::Second } else { Kind::First };
        self.state.roles.lock().unwrap().push((kind, options.role()));
        self.state.driver_threads.lock().unwrap().push((kind, options.thread().clone()));
        assert!(
            !self.state.panic_initialization.load(Ordering::SeqCst),
            "driver initialization panicked"
        );
        if self.state.fail_initialization.load(Ordering::SeqCst) {
            return Err(DriverError::from_message("initialization failed"));
        }
        Ok(TestDriver {
            kind,
            state: Arc::clone(&self.state),
        })
    }
}

/// Does not implement `Clone`, which proves that context options are moved.
struct MoveOnlyOptions(Arc<State>);

#[derive(Clone)]
struct MoveOnlyContext {
    state: Arc<State>,
}

impl ThreadAware for MoveOnlyContext {
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        assert!(source.is_none());
        self.state.relocations.lock().unwrap().push((Kind::First, destination.clone()));
    }
}

impl IoContext for MoveOnlyContext {
    type ContextOptions = MoveOnlyOptions;
    type Driver = TestDriver;

    fn new(options: Self::ContextOptions) -> Self {
        Self { state: options.0 }
    }

    fn driver(&mut self, options: DriverOptions) -> Result<Self::Driver, DriverError> {
        self.state.roles.lock().unwrap().push((Kind::First, options.role()));
        Ok(TestDriver {
            kind: Kind::First,
            state: Arc::clone(&self.state),
        })
    }
}

struct TestDriver {
    kind: Kind,
    state: Arc<State>,
}

impl Driver for TestDriver {
    fn waker(&self) -> Waker {
        self.state
            .driver_waker
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| Waker::from(Arc::new(InterruptWake(Arc::clone(&self.state)))))
    }

    fn execute_cycle(&mut self, cycle: &mut Cycle) -> Result<(), DriverError> {
        if self.state.reenter_cycle.load(Ordering::SeqCst) {
            NESTED_CYCLE_HOST.with_borrow(|host| {
                let host = host
                    .as_ref()
                    .and_then(Weak::upgrade)
                    .expect("the nested cycle test retains its host");
                let error = host.execute_cycle(Duration::ZERO).unwrap_err();
                self.state.nested_cycle_errors.lock().unwrap().push(error.to_string());
            });
        }
        self.state.cycles.lock().unwrap().push((self.kind, cycle.max_wait()));
        if self.state.fail_cycle.load(Ordering::SeqCst) {
            Err(DriverError::from_message("cycle failed"))
        } else {
            Ok(())
        }
    }

    fn shutdown(self) -> Result<(), DriverError> {
        self.state.shutdown_order.lock().unwrap().push(self.kind);
        self.state.shutdowns.fetch_add(1, Ordering::SeqCst);
        assert_ne!(
            *self.state.panic_shutdown.lock().unwrap(),
            Some(self.kind),
            "driver shutdown panicked"
        );
        if self.state.fail_shutdown.load(Ordering::SeqCst) {
            Err(DriverError::from_message("shutdown failed"))
        } else {
            Ok(())
        }
    }
}

thread_local! {
    static NESTED_CYCLE_HOST: RefCell<Option<Weak<DriverHost>>> = const { RefCell::new(None) };
}

struct InterruptWake(Arc<State>);

impl Wake for InterruptWake {
    fn wake(self: Arc<Self>) {
        self.0.interrupts.fetch_add(1, Ordering::SeqCst);
    }
}

struct WakeHostOnDrop {
    host_interrupt: Waker,
    dropped: Arc<AtomicBool>,
}

impl Wake for WakeHostOnDrop {
    fn wake(self: Arc<Self>) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

impl Drop for WakeHostOnDrop {
    fn drop(&mut self) {
        self.host_interrupt.wake_by_ref();
        self.dropped.store(true, Ordering::SeqCst);
    }
}

struct CloneHostWake {
    host_interrupt: Waker,
    cloned: Arc<AtomicBool>,
}

fn clone_host_waker(host_interrupt: Waker, cloned: Arc<AtomicBool>) -> Waker {
    let state = Arc::new(CloneHostWake { host_interrupt, cloned });
    let raw = RawWaker::new(Arc::into_raw(state).cast(), &CLONE_HOST_VTABLE);
    // SAFETY: CLONE_HOST_VTABLE keeps one strong Arc reference for each RawWaker.
    unsafe { Waker::from_raw(raw) }
}

unsafe fn clone_host_waker_raw(data: *const ()) -> RawWaker {
    // SAFETY: data came from Arc::into_raw in clone_host_waker. Each source or
    // cloned RawWaker owns one strong reference, so the pointer remains valid.
    let state = unsafe { &*data.cast::<CloneHostWake>() };
    state.cloned.store(true, Ordering::SeqCst);
    state.host_interrupt.wake_by_ref();
    // SAFETY: The source RawWaker owns a strong reference. The new RawWaker
    // owns the added reference.
    unsafe { Arc::increment_strong_count(data.cast::<CloneHostWake>()) };
    RawWaker::new(data, &CLONE_HOST_VTABLE)
}

unsafe fn wake_host_waker(data: *const ()) {
    // SAFETY: A consuming wake owns one strong Arc reference.
    drop(unsafe { Arc::<CloneHostWake>::from_raw(data.cast()) });
}

unsafe fn wake_host_waker_by_ref(_data: *const ()) {}

unsafe fn drop_host_waker(data: *const ()) {
    // SAFETY: Dropping the RawWaker releases its strong Arc reference.
    drop(unsafe { Arc::<CloneHostWake>::from_raw(data.cast()) });
}

static CLONE_HOST_VTABLE: RawWakerVTable =
    RawWakerVTable::new(clone_host_waker_raw, wake_host_waker, wake_host_waker_by_ref, drop_host_waker);

fn host(runtime: &IoRuntime) -> DriverHost {
    let thread = ThreadBuilder::default().build(std::thread::current().id());
    runtime.clone().driver_host(thread, Waker::noop().clone()).unwrap()
}

fn test_runtime() -> IoRuntime {
    IoRuntime::new(observed::Sink::noop())
}

fn assert_error_chain_contains<T>(error: &(dyn error::Error + 'static))
where
    T: error::Error + 'static,
{
    // Intentional implementation-detail check: verify a cached driver failure retains its original cause.
    let mut source = error.source();
    let mut found = false;
    while let Some(error) = source {
        if error.is::<T>() {
            found = true;
            break;
        }
        source = error.source();
    }
    assert!(found, "error chain did not retain the expected error type");
}

#[test]
fn secondary_cycle_failure_prevents_primary_but_allows_next_successful_cycle() {
    let runtime = test_runtime();
    let host = host(&runtime);
    let primary = Arc::new(State::default());
    let secondary = Arc::new(State::default());
    let _ = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&primary))).unwrap();
    let _ = host.context::<Context<true>, Infallible>(|| Ok(Arc::clone(&secondary))).unwrap();
    secondary.fail_cycle.store(true, Ordering::SeqCst);
    assert_eq!(host.execute_cycle(Duration::ZERO).unwrap_err().to_string(), "cycle failed");
    assert!(primary.cycles.lock().unwrap().is_empty());
    assert_eq!(*secondary.cycles.lock().unwrap(), [(Kind::Second, Duration::ZERO)]);
    secondary.fail_cycle.store(false, Ordering::SeqCst);
    host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&primary))).unwrap();
    host.execute_cycle(Duration::ZERO).unwrap();
    assert_eq!(*primary.cycles.lock().unwrap(), [(Kind::First, Duration::ZERO)]);
    assert_eq!(secondary.cycles.lock().unwrap().len(), 2);
    drop(host);
    assert_eq!(primary.shutdowns.load(Ordering::SeqCst), 1);
    assert_eq!(secondary.shutdowns.load(Ordering::SeqCst), 1);
}

#[test]
fn same_type_context_construction_reentry_returns_an_error() {
    let runtime = test_runtime();
    let host = host(&runtime);
    let state = Arc::new(State::default());
    host.context::<SameTypeContextReentrantContext, Infallible>(|| Ok((runtime, Arc::clone(&state))))
        .unwrap();
    let errors = state.nested_context_errors.lock().unwrap();
    assert_eq!(errors.len(), 1);
    assert!(matches!(errors[0], ContextError::Driver(_)));
}

fn telemetry_runtime() -> (IoRuntime, MockProcessor) {
    let (sink, processor) = test_emitter(TEST_ID);
    (IoRuntime::new(sink), processor)
}

fn dimension(event: &CapturedEvent, key: &str) -> Option<Value> {
    event.dimensions().into_iter().find(|(name, _)| name == key).map(|(_, value)| value)
}

#[test]
fn first_context_is_primary_and_later_contexts_are_secondary() {
    let runtime = test_runtime();
    let host = host(&runtime);
    let state = Arc::new(State::default());

    let _ = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    let _ = host.context::<Context<true>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();

    assert_eq!(
        state.roles.lock().unwrap().as_slice(),
        [(Kind::First, DriverRole::Primary), (Kind::Second, DriverRole::Secondary)]
    );
}

#[test]
fn runtime_identity_is_shared_only_by_clones() {
    let runtime = test_runtime();
    let other = test_runtime();

    assert_eq!(runtime, runtime.clone());
    assert_ne!(runtime, other);
    let debug = format!("{runtime:?}");
    assert!(!debug.is_empty());
    assert!(!format!("{other:?}").is_empty());
}

#[test]
#[cfg_attr(miri, ignore = "Debug snapshots run natively and under cargo careful")]
fn driver_host_debug_snapshot() {
    let host = host(&test_runtime());
    let state = Arc::new(State::default());
    let _ = host.context::<Context<false>, Infallible>(|| Ok(state)).unwrap();
    insta::with_settings!({filters => [
        (r"alloc::rcs::rc::Rc", "alloc::rc::Rc"),
        (r"0x[0-9a-fA-F]+", "[address]"),
        (r"ThreadId\(\s*\d+,?\s*\)", "ThreadId([id])"),
        (r"Owner \{\s*id: \d+,\s*\}", "Owner { id: [id] }"),
    ]}, {
        insta::assert_debug_snapshot!(host);
    });
}

#[test]
#[cfg_attr(miri, ignore = "Debug snapshots run natively and under cargo careful")]
fn reentrant_error_debug_snapshot() {
    let error = ReentrantFormatError {
        state: Arc::new(State::default()),
    };
    insta::assert_debug_snapshot!(error);
}

#[test]
fn worker_local_drivers_are_created_lazily() {
    let runtime = test_runtime();
    let first = host(&runtime);
    let second = host(&runtime);
    let state = Arc::new(State::default());

    let _ = first.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    assert_eq!(state.roles.lock().unwrap().len(), 1);

    let _ = first.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    assert_eq!(state.roles.lock().unwrap().len(), 1);

    let _ = second.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    assert_eq!(state.roles.lock().unwrap().len(), 2);
    assert_eq!(state.context_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn primary_presence_tracks_worker_local_initialization() {
    let runtime = test_runtime();
    let first = host(&runtime);
    let second = host(&runtime);
    let state = Arc::new(State::default());

    assert!(!first.has_primary());
    assert!(!second.has_primary());

    let _ = first.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    assert!(first.has_primary());
    assert!(!second.has_primary());

    let _ = second.context::<Context<true>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    assert!(!second.has_primary());

    let _ = second.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    assert!(second.has_primary());
}

#[test]
fn context_accepts_move_only_options() {
    let host = host(&test_runtime());
    let state = Arc::new(State::default());

    let _ = host
        .context::<MoveOnlyContext, Infallible>(|| Ok(MoveOnlyOptions(Arc::clone(&state))))
        .unwrap();

    assert_eq!(state.roles.lock().unwrap().as_slice(), [(Kind::First, DriverRole::Primary)]);
}

#[test]
fn worker_thread_identity_is_used_for_relocation_and_driver_creation() {
    let runtime = test_runtime();
    let state = Arc::new(State::default());
    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let worker = std::thread::spawn({
        let state = Arc::clone(&state);
        move || {
            let thread = ThreadBuilder::default().build(std::thread::current().id());
            let host = runtime.driver_host(thread.clone(), Waker::noop().clone()).unwrap();
            let _ = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
            ready_tx.send((host.waker(), thread)).unwrap();
            release_rx.recv().unwrap();
            drop(host);
        }
    });
    let (interrupt, thread) = ready_rx.recv().unwrap();

    interrupt.wake_by_ref();
    assert_eq!(state.interrupts.load(Ordering::SeqCst), 1);
    assert_eq!(state.driver_threads.lock().unwrap().as_slice(), [(Kind::First, thread)]);

    release_tx.send(()).unwrap();
    worker.join().unwrap();
}

#[test]
fn cycles_run_secondaries_before_primary_with_zero_secondary_wait() {
    let host = host(&test_runtime());
    let state = Arc::new(State::default());
    let wait = Duration::from_millis(7);
    let _ = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    let _ = host.context::<Context<true>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();

    host.execute_cycle(wait).unwrap();

    let cycles = state.cycles.lock().unwrap();
    assert!(matches!(cycles[0].0, Kind::Second));
    assert_eq!(cycles[0].1, Duration::ZERO);
    assert!(matches!(cycles[1].0, Kind::First));
    assert_eq!(cycles[1].1, wait);
}

#[test]
fn cycle_failures_are_returned_to_the_runtime() {
    let host = host(&test_runtime());
    let state = Arc::new(State::default());
    let _ = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    state.fail_cycle.store(true, Ordering::SeqCst);

    let error = host.execute_cycle(Duration::ZERO).unwrap_err();

    assert_eq!(error.to_string(), "cycle failed");
}

#[test]
fn telemetry_reports_successful_driver_lifecycle_in_order() {
    let (runtime, processor) = telemetry_runtime();
    let host = host(&runtime);
    let state = Arc::new(State::default());
    let _ = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    let _ = host.context::<Context<true>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();

    drop(host);

    let events = processor.events();
    assert_eq!(
        events.iter().map(CapturedEvent::name).collect::<Vec<_>>(),
        [
            "arty.rt.io.driver.initialized",
            "arty.rt.io.driver.initialized",
            "arty.rt.io.driver.stopped",
            "arty.rt.io.driver.stopped",
        ]
    );
    assert_eq!(
        events.iter().map(CapturedEvent::severity).collect::<Vec<_>>(),
        [Some(Severity::Debug); 4]
    );
    assert_eq!(dimension(&events[0], "io.context"), Some(type_name::<Context<false>>().into()));
    assert_eq!(dimension(&events[0], "io.driver.role"), Some("primary".into()));
    assert_eq!(dimension(&events[1], "io.context"), Some(type_name::<Context<true>>().into()));
    assert_eq!(dimension(&events[1], "io.driver.role"), Some("secondary".into()));
    assert_eq!(dimension(&events[2], "io.context"), Some(type_name::<Context<true>>().into()));
    assert_eq!(dimension(&events[2], "io.driver.role"), Some("secondary".into()));
    assert_eq!(dimension(&events[3], "io.context"), Some(type_name::<Context<false>>().into()));
    assert_eq!(dimension(&events[3], "io.driver.role"), Some("primary".into()));
}

#[test]
fn telemetry_reports_failures_with_error_dimensions() {
    let (runtime, processor) = telemetry_runtime();
    let host = host(&runtime);
    let state = Arc::new(State::default());
    let _ = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    state.fail_cycle.store(true, Ordering::SeqCst);

    let _ = host.execute_cycle(Duration::ZERO).unwrap_err();
    drop(host);

    let events = processor.events();
    assert_eq!(
        events.iter().map(CapturedEvent::name).collect::<Vec<_>>(),
        [
            "arty.rt.io.driver.initialized",
            "arty.rt.io.driver.cycle_failed",
            "arty.rt.io.driver.stopped",
        ]
    );
    let failed = &events[1];
    assert_eq!(failed.severity(), Some(Severity::Error));
    assert_eq!(dimension(failed, "io.context"), Some(type_name::<Context<false>>().into()));
    assert_eq!(dimension(failed, "io.driver.role"), Some("primary".into()));
    assert_eq!(dimension(failed, "error.message"), Some("cycle failed".into()));
    assert_eq!(dimension(failed, "exception.message"), None);
}

#[test]
fn telemetry_reports_initialization_and_shutdown_failures() {
    let (runtime, initialization_processor) = telemetry_runtime();
    let initialization_host = host(&runtime);
    let state = Arc::new(State::default());
    state.fail_initialization.store(true, Ordering::SeqCst);

    let Err(_error) = initialization_host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))) else {
        panic!("driver initialization should fail");
    };

    let initialization_events = initialization_processor.events();
    assert_eq!(
        initialization_events.iter().map(CapturedEvent::name).collect::<Vec<_>>(),
        ["arty.rt.io.driver.initialization_failed"]
    );
    assert_eq!(initialization_events[0].severity(), Some(Severity::Error));
    assert_eq!(
        dimension(&initialization_events[0], "error.message"),
        Some("initialization failed".into())
    );

    let (runtime, shutdown_processor) = telemetry_runtime();
    let host = host(&runtime);
    let state = Arc::new(State::default());
    let _ = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    state.fail_shutdown.store(true, Ordering::SeqCst);

    drop(host);

    let shutdown_events = shutdown_processor.events();
    assert_eq!(
        shutdown_events.iter().map(CapturedEvent::name).collect::<Vec<_>>(),
        ["arty.rt.io.driver.initialized", "arty.rt.io.driver.shutdown_failed"]
    );
    assert_eq!(shutdown_events[1].severity(), Some(Severity::Error));
    assert_eq!(dimension(&shutdown_events[1], "error.message"), Some("shutdown failed".into()));
}

#[test]
fn nested_cycle_execution_returns_an_error() {
    let host = Rc::new(host(&test_runtime()));
    let state = Arc::new(State::default());
    NESTED_CYCLE_HOST.with_borrow_mut(|installed| *installed = Some(Rc::downgrade(&host)));
    let _ = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    state.reenter_cycle.store(true, Ordering::SeqCst);

    host.execute_cycle(Duration::ZERO).unwrap();

    assert_eq!(
        *state.nested_cycle_errors.lock().unwrap(),
        ["I/O driver cycle execution cannot be nested"]
    );
    NESTED_CYCLE_HOST.with_borrow_mut(Option::take);
}

#[test]
fn driver_initialization_failures_are_returned_to_the_runtime() {
    let host = host(&test_runtime());
    let state = Arc::new(State::default());
    state.fail_initialization.store(true, Ordering::SeqCst);

    let Err(error) = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))) else {
        panic!("driver initialization should fail");
    };

    assert_eq!(error.to_string(), "initialization failed");

    state.fail_initialization.store(false, Ordering::SeqCst);
    let Err(retry_error) = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))) else {
        panic!("runtime failure should reject later retrievals");
    };
    assert_eq!(retry_error.to_string(), "initialization failed");
}

#[test]
fn driver_initialization_failure_keeps_existing_drivers_until_host_drop() {
    let host = host(&test_runtime());
    let state = Arc::new(State::default());
    let _ = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    state.fail_initialization.store(true, Ordering::SeqCst);

    let Err(error) = host.context::<Context<true>, Infallible>(|| Ok(Arc::clone(&state))) else {
        panic!("driver initialization should fail");
    };

    assert_eq!(error.to_string(), "initialization failed");
    assert!(state.shutdown_order.lock().unwrap().is_empty());
    assert_eq!(state.shutdowns.load(Ordering::SeqCst), 0);
    drop(host);
    assert_eq!(state.shutdowns.load(Ordering::SeqCst), 1);
}

#[test]
fn panicking_driver_initialization_preserves_existing_drivers_for_shutdown() {
    let host = host(&test_runtime());
    let state = Arc::new(State::default());
    let _ = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    state.panic_initialization.store(true, Ordering::SeqCst);

    // Providers do not need to support initialization retries. Catch the panic
    // only to inspect shutdown.
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = host.context::<Context<true>, Infallible>(|| Ok(Arc::clone(&state)));
    }));
    assert_eq!(*panicked.unwrap_err().downcast::<&str>().unwrap(), "driver initialization panicked");

    assert_eq!(state.context_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        state.roles.lock().unwrap().as_slice(),
        [(Kind::First, DriverRole::Primary), (Kind::Second, DriverRole::Secondary)]
    );
    assert!(state.shutdown_order.lock().unwrap().is_empty());

    drop(host);

    assert_eq!(state.shutdown_order.lock().unwrap().as_slice(), [Kind::First]);
}

#[test]
fn runtime_failure_rejects_cached_context_retrievals() {
    let host = host(&test_runtime());
    let state = Arc::new(State::default());
    let _ = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    state.fail_initialization.store(true, Ordering::SeqCst);
    let Err(error) = host.context::<Context<true>, Infallible>(|| Ok(Arc::clone(&state))) else {
        panic!("driver initialization should fail");
    };
    assert_eq!(error.to_string(), "initialization failed");

    state.fail_initialization.store(false, Ordering::SeqCst);
    let Err(cached_error) = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))) else {
        panic!("runtime failure should reject cached retrievals");
    };
    assert_eq!(cached_error.to_string(), "initialization failed");
}

#[test]
fn failure_formatting_stays_lazy_without_locking_the_runtime() {
    let runtime = test_runtime();
    let host = host(&runtime);
    let state = Arc::new(State::default());
    let Err(error) = host.context::<FormattingFailureContext, Infallible>(|| Ok(Arc::clone(&state))) else {
        panic!("driver initialization should fail");
    };
    assert!(matches!(error, ContextError::Driver(_)));

    assert_eq!(state.format_calls.load(Ordering::SeqCst), 0);
    assert!(state.roles.lock().unwrap().is_empty());
    let Err(stored_error) = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))) else {
        panic!("runtime failure should reject later retrievals");
    };
    assert!(matches!(stored_error, ContextError::Driver(_)));
    assert_error_chain_contains::<ReentrantFormatError>(&stored_error);
    assert_eq!(state.format_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn context_construction_panics_preserve_existing_drivers_for_shutdown() {
    let host = host(&test_runtime());
    let state = Arc::new(State::default());
    let _ = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    state.panic_context.store(true, Ordering::SeqCst);

    // Providers do not need to support initialization retries. Catch the panic
    // only to inspect shutdown.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = host.context::<Context<true>, Infallible>(|| Ok(Arc::clone(&state)));
    }));
    assert_eq!(*result.unwrap_err().downcast::<&str>().unwrap(), "context construction failed");

    assert_eq!(state.context_calls.load(Ordering::SeqCst), 2);
    assert_eq!(state.roles.lock().unwrap().as_slice(), [(Kind::First, DriverRole::Primary)]);
    assert!(state.shutdown_order.lock().unwrap().is_empty());

    drop(host);

    assert_eq!(state.shutdown_order.lock().unwrap().as_slice(), [Kind::First]);
}

#[test]
fn context_construction_can_reenter_the_runtime_registry() {
    let runtime = test_runtime();
    let host = host(&runtime);
    let state = Arc::new(State::default());

    let _ = host
        .context::<ReentrantContext, Infallible>(|| Ok((runtime, Arc::clone(&state))))
        .unwrap();

    // Publication, not the start of initialization, assigns the primary role.
    assert_eq!(
        state.roles.lock().unwrap().as_slice(),
        [(Kind::Second, DriverRole::Primary), (Kind::First, DriverRole::Secondary)]
    );
}

#[test]
fn options_failure_does_not_poison_runtime_or_claim_primary() {
    let runtime = test_runtime();
    let host = host(&runtime);
    let failed = Arc::new(State::default());
    let next = Arc::new(State::default());
    let provider_calls = Cell::new(false);

    let Err(error) = host.context::<Context<false>, StdIoError>(|| Err(StdIoError::other("options failed"))) else {
        panic!("the options provider must fail");
    };
    assert!(matches!(error, ContextError::Options(_)));
    host.context::<Context<true>, Infallible>(|| Ok(Arc::clone(&next))).unwrap();
    let retry = host
        .context::<Context<false>, Infallible>({
            let provider_calls = &provider_calls;
            let failed = Arc::clone(&failed);
            move || {
                provider_calls.set(true);
                Ok(failed)
            }
        })
        .err()
        .unwrap();
    assert!(matches!(retry, ContextError::Unavailable));

    assert_eq!(next.roles.lock().unwrap().as_slice(), [(Kind::Second, DriverRole::Primary)]);
    assert!(failed.roles.lock().unwrap().is_empty());
    assert!(!provider_calls.get());
}

#[test]
fn nested_lookup_returns_unavailable_without_running_options_provider() {
    let runtime = test_runtime();
    let host = host(&runtime);
    let failed = Arc::new(State::default());
    let primary = Arc::new(State::default());
    let provider_calls = Cell::new(false);

    let error = host
        .context::<Context<false>, StdIoError>(|| Err(StdIoError::other("options failed")))
        .err()
        .unwrap();
    assert!(matches!(error, ContextError::Options(_)));

    let resolved = host
        // An unavailable registered type is rejected before its nested provider can run.
        .context::<Context<true>, Infallible>(|| {
            let nested = host
                .context::<Context<false>, Infallible>({
                    let provider_calls = &provider_calls;
                    let failed = Arc::clone(&failed);
                    move || {
                        provider_calls.set(true);
                        Ok(failed)
                    }
                })
                .err()
                .unwrap();
            assert!(matches!(nested, ContextError::Unavailable));
            Ok(Arc::clone(&primary))
        })
        .unwrap();
    drop(resolved);

    assert!(!provider_calls.get());
    assert_eq!(primary.roles.lock().unwrap().as_slice(), [(Kind::Second, DriverRole::Primary)]);
}

#[test]
fn nested_lookup_of_unregistered_type_reports_initialization_conflict() {
    let host = host(&test_runtime());
    let outer = Arc::new(State::default());
    let nested = Arc::new(State::default());
    let provider_calls = Cell::new(false);

    let resolved = host
        // An unregistered nested type still needs initialization, which the host rejects.
        .context::<Context<false>, Infallible>(|| {
            let error = host
                .context::<Context<true>, Infallible>(|| {
                    provider_calls.set(true);
                    Ok(Arc::clone(&nested))
                })
                .err()
                .unwrap();
            assert!(matches!(error, ContextError::Driver(_)));
            // The outer provider handles the error, so outer initialization can succeed.
            Ok(Arc::clone(&outer))
        })
        .unwrap();
    drop(resolved);

    assert!(!provider_calls.get());
}

#[test]
fn same_type_retrieval_through_another_host_rejects_reentrant_initialization() {
    let runtime = test_runtime();
    let host = host(&runtime);
    let state = Arc::new(State::default());
    SAME_TYPE_RUNTIME.with_borrow_mut(|installed| *installed = Some(runtime));

    let _ = host
        .context::<SameTypeReentrantContext, Infallible>(|| Ok(Arc::clone(&state)))
        .unwrap();
    SAME_TYPE_RUNTIME.with_borrow_mut(Option::take);

    let errors = state.nested_context_errors.lock().unwrap();
    assert_eq!(errors.len(), 1);
    assert!(matches!(errors[0], ContextError::Driver(_)));
}

#[test]
fn same_type_retrieval_during_context_construction_rejects_reentrant_initialization() {
    let runtime = test_runtime();
    let host = host(&runtime);
    let state = Arc::new(State::default());

    let _ = host
        .context::<SameTypeContextReentrantContext, Infallible>(|| Ok((runtime, Arc::clone(&state))))
        .unwrap();

    let errors = state.nested_context_errors.lock().unwrap();
    assert_eq!(errors.len(), 1);
    assert!(matches!(errors[0], ContextError::Driver(_)));
}

#[test]
fn handled_inner_failure_rejects_outer_retrieval_without_creating_driver() {
    let runtime = test_runtime();
    let host = host(&runtime);
    let state = Arc::new(State::default());

    let Err(error) = host.context::<HandledFailureContext, Infallible>(|| Ok((runtime, Arc::clone(&state)))) else {
        panic!("the outer retrieval should observe the runtime failure");
    };
    assert_eq!(error.to_string(), "initialization failed");
    assert_eq!(state.shutdowns.load(Ordering::SeqCst), 0);
    assert_eq!(state.roles.lock().unwrap().as_slice(), [(Kind::Second, DriverRole::Primary)]);

    // No outer driver should be cached after the absorbed inner failure.
    drop(host);

    assert_eq!(state.shutdowns.load(Ordering::SeqCst), 0);
}

#[test]
fn empty_host_cycle_is_a_noop() {
    let host = host(&test_runtime());

    host.execute_cycle(Duration::from_millis(1)).unwrap();
}

#[test]
fn interrupt_waker_tracks_primary_and_is_safe_after_drop() {
    let host = host(&test_runtime());
    let state = Arc::new(State::default());
    let interrupt = host.waker();
    let _ = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    interrupt.wake_by_ref();
    assert_eq!(state.interrupts.load(Ordering::SeqCst), 1);

    let owned_interrupt = interrupt.clone();
    owned_interrupt.wake();
    assert_eq!(state.interrupts.load(Ordering::SeqCst), 2);

    drop(host);
    interrupt.wake();
    assert_eq!(state.interrupts.load(Ordering::SeqCst), 2);
}

#[test]
fn dropping_the_primary_waker_can_reenter_the_host_interrupt() {
    let host = host(&test_runtime());
    let state = Arc::new(State::default());
    let dropped = Arc::new(AtomicBool::new(false));
    let driver_waker = Waker::from(Arc::new(WakeHostOnDrop {
        host_interrupt: host.waker(),
        dropped: Arc::clone(&dropped),
    }));
    *state.driver_waker.lock().unwrap() = Some(driver_waker);
    let _ = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();

    drop(host);

    assert!(dropped.load(Ordering::SeqCst));
    assert_eq!(state.shutdowns.load(Ordering::SeqCst), 1);
}

#[test]
fn waking_the_primary_does_not_clone_the_provider_waker() {
    let host = host(&test_runtime());
    let state = Arc::new(State::default());
    let cloned = Arc::new(AtomicBool::new(false));
    let driver_waker = clone_host_waker(host.waker(), Arc::clone(&cloned));
    *state.driver_waker.lock().unwrap() = Some(driver_waker);
    let _ = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();

    host.waker().wake_by_ref();

    assert!(!cloned.load(Ordering::SeqCst));
}

#[test]
fn drop_attempts_every_driver_after_shutdown_errors() {
    let host = host(&test_runtime());
    let state = Arc::new(State::default());
    state.fail_shutdown.store(true, Ordering::SeqCst);
    let _ = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    let _ = host.context::<Context<true>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();

    drop(host);

    assert_eq!(state.shutdowns.load(Ordering::SeqCst), 2);
    assert_eq!(state.shutdown_order.lock().unwrap().as_slice(), [Kind::Second, Kind::First]);
}

#[test]
fn shutdown_panics_propagate_without_skipping_the_panicking_driver() {
    let host = host(&test_runtime());
    let state = Arc::new(State::default());
    let _ = host.context::<Context<false>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    let _ = host.context::<Context<true>, Infallible>(|| Ok(Arc::clone(&state))).unwrap();
    *state.panic_shutdown.lock().unwrap() = Some(Kind::Second);

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(host)));

    assert!(panicked.is_err());
    assert_eq!(state.shutdown_order.lock().unwrap().as_slice(), [Kind::Second]);
}
