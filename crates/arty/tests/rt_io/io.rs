// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Behavioral coverage for Arty's runtime-integrated I/O driver hosting.

#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

use std::collections::HashSet;
use std::error::Error as StdError;
use std::io::Error as StdIoError;
use std::marker::PhantomData;
use std::ops::Deref;
use std::panic::{AssertUnwindSafe, RefUnwindSafe, UnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Condvar, Mutex, mpsc};
use std::task::{Wake, Waker};
use std::time::Duration;
use std::{fmt, thread};

use arty::core::{Thread, ThreadAware};
use arty::io::Io;
use arty::runtime::{Runtime, RuntimeBuilder, ThreadPool};
use arty::task::{JoinError, JoinHandle, Scheduler};
use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, DriverRole, IoContext};
use static_assertions::{assert_impl_all, assert_not_impl_any};
use testing::{TEST_TIMEOUT, is_mutation_testing};
use tick::SimpleClock;

const WORKERS: usize = 2;

trait IoJoinHandleExt {
    type Output;

    fn join(self) -> Result<Self::Output, JoinError>;
}

impl<R> IoJoinHandleExt for JoinHandle<R>
where
    R: Send + 'static,
{
    type Output = R;

    fn join(self) -> Result<Self::Output, JoinError> {
        #[cfg(miri)]
        {
            // Miri reports deadlocks directly, so creating a separate watchdog
            // thread adds another interpreted OS thread without more coverage.
            futures::executor::block_on(self)
        }
        #[cfg(not(miri))]
        {
            testing::execute_or_terminate_process(|| futures::executor::block_on(self))
        }
    }
}
static INVARIANT_TEST_LOCK: Mutex<()> = Mutex::new(());

assert_impl_all!(Io: Clone, Send, ThreadAware);
assert_not_impl_any!(Io: UnwindSafe, RefUnwindSafe);
assert_impl_all!(RuntimeBuilder: Send, Sync);

trait Marker: Send + 'static {
    const NAME: &'static str;
}

macro_rules! markers {
    ($($name:ident),+ $(,)?) => {
        $(
            struct $name;

            impl Marker for $name {
                const NAME: &'static str = stringify!($name);
            }
        )+
    };
}

markers!(
    CacheContext,
    ConstructionFailure,
    LateConstructionFailure,
    InconsistentPrimary,
    RacePrimaryA,
    RacePrimaryB,
    PrimaryCycleFailure,
    SecondaryCycleFailure,
    OrderedPrimary,
    OrderedSecondary,
    ShutdownPrimary,
    ShutdownSecondary,
    BlockingPrimary,
    IsolatedContext,
    ForeignRelocationContext,
    AdditionalSecondaryA,
    AdditionalSecondaryB,
    ConcurrentLateFailure,
    CycleAndShutdownFailure,
    ExternalConstructionFailure,
    ExternalShutdownDuringInitialization,
    QueuedExternalShutdown,
    NestedExecutorAccess,
    TokioExternalAccess,
    SameRuntimeCrossWorker,
    ConcurrentSameContext,
    RecursiveContext,
    ConcurrentExternal,
    ConcurrentFirstFailure,
    ShutdownDuringFirstRegistration,
    ShutdownDuringLateInitialization,
    ConcurrentFailureA,
    ConcurrentFailureB,
    ReservedSecondary,
    ShutdownWhileWaiting,
    ShutdownTaskCleanup,
    SystemBeforeSpawn,
    OptionsFailure,
    NestedOptionsFailureRecovery,
    SpawnAtOptionsFailure,
);

#[derive(Clone, Copy)]
enum RolePlan {
    PreferPrimary,
    Secondary,
    Inconsistent,
}

/// Shared controls and observations for one context type across runtime workers.
///
/// Some fields are progress gates that tests observe before joins. Other fields
/// are counters that tests read after completion. The atomics use sequential
/// consistency for both groups. This single ordering model avoids field-specific
/// synchronization when a scenario combines the roles.
struct Scenario {
    role_plan: RolePlan,
    context_constructions: AtomicUsize,
    relocations: AtomicUsize,
    option_relocations: AtomicUsize,
    option_workers: Mutex<Vec<thread::ThreadId>>,
    driver_attempts: AtomicUsize,
    initialized: AtomicUsize,
    normal_cycles: AtomicUsize,
    primary_wait_entries: AtomicUsize,
    primary_wait_timeouts: AtomicUsize,
    shutdowns: AtomicUsize,
    fail_driver_at: AtomicUsize,
    driver_failure_message: Mutex<&'static str>,
    fail_normal_cycle: AtomicBool,
    fail_shutdown: AtomicBool,
    block_primary: AtomicBool,
    block_primary_until_woken: AtomicBool,
    record_cycles: Arc<AtomicBool>,
    roles: Mutex<Vec<(thread::ThreadId, DriverRole)>>,
    owner_wakers: Mutex<Vec<Waker>>,
    cycle_log: Arc<Mutex<Vec<&'static str>>>,
    driver_wakes: AtomicUsize,
    driver_interrupts: Mutex<Vec<Arc<DriverWake>>>,
    primary_wait_events: Mutex<Option<mpsc::Sender<()>>>,
    driver_interrupt_events: Mutex<Option<mpsc::Sender<()>>>,
    forbidden_wait_events: Mutex<Option<mpsc::Sender<()>>>,
    block_driver_at: AtomicUsize,
    block_waker_at: AtomicUsize,
    driver_gate: Mutex<DriverGate>,
    driver_gate_changed: Condvar,
    context_action: Mutex<Option<ContextAction>>,
}

impl Scenario {
    fn options(role_plan: RolePlan) -> ScenarioOptions {
        Self::with_log_and_recording(role_plan, Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicBool::new(false)))
    }

    fn with_log_and_recording(
        role_plan: RolePlan,
        cycle_log: Arc<Mutex<Vec<&'static str>>>,
        record_cycles: Arc<AtomicBool>,
    ) -> ScenarioOptions {
        ScenarioOptions(Arc::new(Self {
            role_plan,
            context_constructions: AtomicUsize::new(0),
            relocations: AtomicUsize::new(0),
            option_relocations: AtomicUsize::new(0),
            option_workers: Mutex::new(Vec::new()),
            driver_attempts: AtomicUsize::new(0),
            initialized: AtomicUsize::new(0),
            normal_cycles: AtomicUsize::new(0),
            primary_wait_entries: AtomicUsize::new(0),
            primary_wait_timeouts: AtomicUsize::new(0),
            shutdowns: AtomicUsize::new(0),
            fail_driver_at: AtomicUsize::new(0),
            driver_failure_message: Mutex::new("driver construction failed"),
            fail_normal_cycle: AtomicBool::new(false),
            fail_shutdown: AtomicBool::new(false),
            block_primary: AtomicBool::new(false),
            block_primary_until_woken: AtomicBool::new(false),
            record_cycles,
            roles: Mutex::new(Vec::new()),
            owner_wakers: Mutex::new(Vec::new()),
            cycle_log,
            driver_wakes: AtomicUsize::new(0),
            driver_interrupts: Mutex::new(Vec::new()),
            primary_wait_events: Mutex::new(None),
            driver_interrupt_events: Mutex::new(None),
            forbidden_wait_events: Mutex::new(None),
            block_driver_at: AtomicUsize::new(0),
            block_waker_at: AtomicUsize::new(0),
            driver_gate: Mutex::new(DriverGate::default()),
            driver_gate_changed: Condvar::new(),
            context_action: Mutex::new(None),
        }))
    }

    fn supports_role(&self, attempt: usize, role: DriverRole) -> bool {
        match self.role_plan {
            RolePlan::PreferPrimary => true,
            RolePlan::Inconsistent if attempt == 1 => role == DriverRole::Primary,
            RolePlan::Secondary | RolePlan::Inconsistent => role == DriverRole::Secondary,
        }
    }

    fn wake_owners(&self) {
        for waker in self.owner_wakers.lock().unwrap().iter() {
            waker.wake_by_ref();
        }
    }

    fn release_driver_interrupts(&self) {
        for wake in self.driver_interrupts.lock().unwrap().iter() {
            wake.release();
        }
    }

    fn primary_wait_events(&self) -> mpsc::Receiver<()> {
        let (sender, receiver) = mpsc::channel();
        *self.primary_wait_events.lock().unwrap() = Some(sender);
        receiver
    }

    fn driver_interrupt_events(&self) -> mpsc::Receiver<()> {
        let (sender, receiver) = mpsc::channel();
        *self.driver_interrupt_events.lock().unwrap() = Some(sender);
        receiver
    }

    fn forbid_primary_wait(&self) -> mpsc::Receiver<()> {
        let (sender, receiver) = mpsc::channel();
        *self.forbidden_wait_events.lock().unwrap() = Some(sender);
        receiver
    }

    fn allow_primary_wait(&self) {
        *self.forbidden_wait_events.lock().unwrap() = None;
    }

    fn roles(&self) -> Vec<DriverRole> {
        self.roles.lock().unwrap().iter().map(|(_, role)| *role).collect()
    }

    fn driver_workers(&self) -> HashSet<thread::ThreadId> {
        self.roles.lock().unwrap().iter().map(|(worker, _)| *worker).collect()
    }

    fn option_workers(&self) -> Vec<thread::ThreadId> {
        self.option_workers.lock().unwrap().clone()
    }

    fn wait_until_driver_blocked(&self) {
        let mut gate = self.driver_gate.lock().unwrap();
        if is_mutation_testing() {
            gate = self
                .driver_gate_changed
                .wait_while(gate, |gate| gate.progress == GateProgress::Waiting)
                .unwrap();
            let progress = gate.progress;
            drop(gate);
            assert_ne!(
                progress,
                GateProgress::ExitedBeforeEntry,
                "registration task ended before entering the driver gate"
            );
            return;
        }
        let (gate, timeout) = self
            .driver_gate_changed
            .wait_timeout_while(gate, TEST_TIMEOUT, |gate| gate.progress == GateProgress::Waiting)
            .unwrap();
        let progress = gate.progress;
        drop(gate);
        assert_ne!(
            progress,
            GateProgress::ExitedBeforeEntry,
            "registration task ended before entering the driver gate"
        );
        assert!(!timeout.timed_out(), "driver initialization did not reach its gate");
        assert_eq!(progress, GateProgress::Entered);
    }

    fn release_driver(&self) {
        self.driver_gate.lock().unwrap().released = true;
        self.driver_gate_changed.notify_all();
    }

    fn block_driver_if_configured(&self, attempt: usize) {
        if self.block_driver_at.load(Ordering::SeqCst) != attempt {
            return;
        }
        self.block_at_gate();
    }

    fn block_at_gate(&self) {
        let mut gate = self.driver_gate.lock().unwrap();
        gate.progress = GateProgress::Entered;
        self.driver_gate_changed.notify_all();
        if is_mutation_testing() {
            gate = self.driver_gate_changed.wait_while(gate, |gate| !gate.released).unwrap();
            assert!(gate.released);
            return;
        }
        let (gate, timeout) = self
            .driver_gate_changed
            .wait_timeout_while(gate, TEST_TIMEOUT, |gate| !gate.released)
            .unwrap();
        let released = gate.released;
        drop(gate);
        assert!(!timeout.timed_out(), "driver initialization gate was not released");
        assert!(released);
    }

    fn block_waker_if_configured(&self, attempt: usize) {
        if self.block_waker_at.load(Ordering::SeqCst) == attempt {
            self.block_at_gate();
        }
    }

    fn register_self_from_context(&self, io: Io) {
        *self.context_action.lock().unwrap() = Some(ContextAction::RegisterSelf { io });
    }

    fn set_driver_failure_message(&self, message: &'static str) {
        *self.driver_failure_message.lock().unwrap() = message;
    }
}

/// Cloneable context options that record cloning and worker relocation.
struct ScenarioOptions(Arc<Scenario>);

impl Clone for ScenarioOptions {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl Deref for ScenarioOptions {
    type Target = Scenario;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref()
    }
}

impl ScenarioOptions {
    /// Tracks task exit while callers hold the guard across driver registration.
    fn observe_registration_exit(&self) -> RegistrationExit {
        RegistrationExit {
            scenario: Arc::clone(&self.0),
        }
    }
}

impl ThreadAware for ScenarioOptions {
    fn relocate(&mut self, _source: Option<&Thread>, destination: &Thread) {
        self.option_relocations.fetch_add(1, Ordering::SeqCst);
        self.option_workers.lock().unwrap().push(thread::current().id());
        assert_eq!(thread::current().id(), destination.id());
    }
}

/// Records the mutually exclusive progress of a driver gate.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
enum GateProgress {
    /// The driver has not entered the gate and its registration remains active.
    #[default]
    Waiting,
    /// The driver entered the gate.
    Entered,
    /// The registration task exited before the driver entered the gate.
    ExitedBeforeEntry,
}

/// A synchronization gate that pauses one driver construction attempt deterministically.
#[derive(Default)]
struct DriverGate {
    progress: GateProgress,
    released: bool,
}

/// Wakes driver-gate waits when a registering task exits before gate entry.
struct RegistrationExit {
    scenario: Arc<Scenario>,
}

impl Drop for RegistrationExit {
    fn drop(&mut self) {
        let mut gate = self.scenario.driver_gate.lock().unwrap();
        if gate.progress == GateProgress::Waiting {
            gate.progress = GateProgress::ExitedBeforeEntry;
        }
        drop(gate);
        self.scenario.driver_gate_changed.notify_all();
    }
}

/// An action that context construction uses for nested-registration scenarios.
enum ContextAction {
    RegisterSelf { io: Io },
}

/// A context fixture whose marker selects a distinct runtime-wide registration.
struct TestContext<M: Marker> {
    scenario: Arc<Scenario>,
    thread: Option<Thread>,
    _marker: PhantomData<M>,
}

impl<M: Marker> Clone for TestContext<M> {
    fn clone(&self) -> Self {
        Self {
            scenario: Arc::clone(&self.scenario),
            thread: self.thread.clone(),
            _marker: PhantomData,
        }
    }
}

impl<M: Marker> fmt::Debug for TestContext<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(M::NAME).field("thread", &self.thread).finish_non_exhaustive()
    }
}

impl<M: Marker> ThreadAware for TestContext<M> {
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        assert!(source.is_none(), "registered context clones relocate from a thread-neutral source");
        self.scenario.relocations.fetch_add(1, Ordering::SeqCst);
        self.thread = Some(destination.clone());
    }
}

impl<M: Marker> IoContext for TestContext<M> {
    type ContextOptions = ScenarioOptions;
    type Driver = TestDriver<M>;

    fn new(options: Self::ContextOptions) -> Self {
        options.context_constructions.fetch_add(1, Ordering::SeqCst);
        let action = options.context_action.lock().unwrap().take();
        match action {
            Some(ContextAction::RegisterSelf { io }) => {
                let error = io
                    .context::<Self>({
                        let options = options.clone();
                        move || Ok(options)
                    })
                    .unwrap_err();
                assert_eq!(error.to_string(), "I/O context retrieval cannot be nested during initialization");
            }
            None => {}
        }
        Self {
            scenario: options.0,
            thread: None,
            _marker: PhantomData,
        }
    }

    fn driver(&mut self, options: DriverOptions) -> Result<Self::Driver, DriverError> {
        self.thread = Some(options.thread().clone());
        let attempt = self.scenario.driver_attempts.fetch_add(1, Ordering::SeqCst) + 1;
        self.scenario.block_driver_if_configured(attempt);
        if self.scenario.fail_driver_at.load(Ordering::SeqCst) == attempt {
            let blocked_attempt = self.scenario.block_driver_at.load(Ordering::SeqCst);
            if blocked_attempt != 0 && blocked_attempt != attempt {
                self.scenario.wait_until_driver_blocked();
            }
            return Err(DriverError::from_message(*self.scenario.driver_failure_message.lock().unwrap()));
        }

        let role = options.role();
        if !self.scenario.supports_role(attempt, role) {
            return Err(DriverError::from_message(format!("driver does not support assigned role {role:?}")));
        }
        self.scenario.roles.lock().unwrap().push((thread::current().id(), role));
        self.scenario.owner_wakers.lock().unwrap().push(options.owner_waker().clone());
        let wake = Arc::new(DriverWake::new(Arc::clone(&self.scenario)));
        self.scenario.initialized.fetch_add(1, Ordering::SeqCst);
        Ok(TestDriver {
            scenario: Arc::clone(&self.scenario),
            role,
            wake,
            attempt,
            _marker: PhantomData,
        })
    }
}

/// A latched interrupt waker that observes and releases primary-driver waits.
struct DriverWake {
    scenario: Arc<Scenario>,
    notified: Mutex<bool>,
    notification: Condvar,
}

impl DriverWake {
    fn new(scenario: Arc<Scenario>) -> Self {
        Self {
            scenario,
            notified: Mutex::new(false),
            notification: Condvar::new(),
        }
    }

    fn wait(&self, duration: Duration) -> bool {
        let notified = self.notified.lock().unwrap();
        let (mut notified, _) = self
            .notification
            .wait_timeout_while(notified, duration, |notified| !*notified)
            .unwrap();
        let was_notified = *notified;
        *notified = false;
        was_notified
    }

    fn wait_for_notification(&self) {
        let mut notified = self.notified.lock().unwrap();
        while !*notified {
            notified = self.notification.wait(notified).unwrap();
        }
        *notified = false;
    }

    fn release(&self) {
        *self.notified.lock().unwrap() = true;
        self.notification.notify_one();
    }
}

impl Wake for DriverWake {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.scenario.driver_wakes.fetch_add(1, Ordering::SeqCst);
        if let Some(sender) = self.scenario.driver_interrupt_events.lock().unwrap().as_ref() {
            _ = sender.send(());
        }
        self.release();
    }
}

/// A worker-local driver fixture that applies the scenario's failures and gates.
struct TestDriver<M: Marker> {
    scenario: Arc<Scenario>,
    role: DriverRole,
    wake: Arc<DriverWake>,
    attempt: usize,
    _marker: PhantomData<M>,
}

impl<M: Marker> Driver for TestDriver<M> {
    fn waker(&self) -> Waker {
        self.scenario.block_waker_if_configured(self.attempt);
        self.scenario.driver_interrupts.lock().unwrap().push(Arc::clone(&self.wake));
        Waker::from(Arc::clone(&self.wake))
    }

    fn execute_cycle(&mut self, cycle: &mut Cycle) -> Result<(), DriverError> {
        if self.role == DriverRole::Secondary {
            assert_eq!(cycle.max_wait(), Duration::ZERO);
        }
        self.scenario.normal_cycles.fetch_add(1, Ordering::SeqCst);
        if self.scenario.record_cycles.load(Ordering::SeqCst) {
            self.scenario.cycle_log.lock().unwrap().push(M::NAME);
        }
        if self.scenario.fail_normal_cycle.load(Ordering::SeqCst) {
            return Err(DriverError::from_message("normal driver cycle failed"));
        }
        if self.role == DriverRole::Primary && self.scenario.block_primary.load(Ordering::SeqCst) && !cycle.max_wait().is_zero() {
            self.scenario.primary_wait_entries.fetch_add(1, Ordering::SeqCst);
            if let Some(sender) = self.scenario.primary_wait_events.lock().unwrap().as_ref() {
                _ = sender.send(());
            }
            if let Some(sender) = self.scenario.forbidden_wait_events.lock().unwrap().as_ref() {
                _ = sender.send(());
                // Record the forbidden wait without blocking so queued work can disarm the probe
                // and let the test thread observe the channel.
                return Ok(());
            }
            let block_until_woken = self.scenario.block_primary_until_woken.load(Ordering::SeqCst);
            let was_notified = if block_until_woken && is_mutation_testing() {
                self.wake.wait_for_notification();
                true
            } else {
                let wait = if block_until_woken { TEST_TIMEOUT } else { cycle.max_wait() };
                self.wake.wait(wait)
            };
            if !was_notified {
                self.scenario.primary_wait_timeouts.fetch_add(1, Ordering::SeqCst);
            }
        }
        Ok(())
    }

    fn shutdown(self) -> Result<(), DriverError> {
        self.scenario.driver_interrupts.lock().unwrap().clear();
        self.scenario.shutdowns.fetch_add(1, Ordering::SeqCst);
        if self.scenario.fail_shutdown.load(Ordering::SeqCst) {
            Err(DriverError::from_message("driver shutdown failed"))
        } else {
            Ok(())
        }
    }
}

fn runtime(workers: usize) -> Runtime {
    Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(workers))
        .build()
        .unwrap()
}

#[test]
#[cfg_attr(miri, ignore = "Debug snapshots run natively and under cargo careful")]
fn io_debug_snapshot() {
    let runtime = runtime(2);
    let io = runtime
        .scheduler()
        .spawn_anywhere((), |cx, ()| async move { cx.io().clone() })
        .join()
        .unwrap();
    insta::with_settings!({filters => [
        (r"0x[0-9a-fA-F]+", "[address]"),
        (r"ThreadId\(\s*\d+,?\s*\)", "ThreadId([id])"),
        (r"Owner \{\s*id: \d+,\s*\}", "Owner { id: [id] }"),
        (r"NumaNode\(\s*\d+,?\s*\)", "NumaNode([node])"),
    ]}, {
        insta::assert_debug_snapshot!("io_debug_snapshot", io);
    });
    runtime.stop().unwrap();
}

fn worker_schedulers(runtime: &Runtime, workers: usize) -> Vec<Scheduler> {
    let schedulers: Vec<_> = (0..workers)
        .map(|_| {
            runtime
                .scheduler()
                .spawn_anywhere((), |cx, ()| async move { cx.scheduler().clone() })
                .join()
                .unwrap()
        })
        .collect();
    assert_eq!(schedulers.len(), workers);
    schedulers
}

fn wait_until(mut condition: impl FnMut() -> bool) {
    if is_mutation_testing() {
        while !condition() {
            thread::yield_now();
        }
        return;
    }
    let clock = SimpleClock::new_system();
    let deadline = clock.instant() + TEST_TIMEOUT;
    while !condition() {
        assert!(clock.instant() < deadline, "condition did not become true before the test timeout");
        thread::yield_now();
    }
}

fn serialize_invariant_test() -> std::sync::MutexGuard<'static, ()> {
    INVARIANT_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

mod cycles;
#[cfg(not(miri))] // pure safe external-access matrix is covered natively and under cargo careful; cycles keeps arty::io under Miri.
mod external;
#[cfg(not(miri))] // pure safe driver-failure matrix is covered natively and under cargo careful; cycles keeps arty::io under Miri.
mod failures;
#[cfg(not(miri))] // pure safe driver-registration matrix is covered natively and under cargo careful; cycles keeps arty::io under Miri.
mod registration;
#[cfg(not(miri))]
// pure safe ContextHandle relocation matrix is covered natively and under cargo careful; cycles keeps arty::io under Miri.
mod relocation;
