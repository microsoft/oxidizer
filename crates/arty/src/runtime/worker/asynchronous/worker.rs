// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Asynchronous worker execution loop.

use std::cell::Cell;
use std::fmt::Debug;
use std::marker::PhantomData;
use std::ops::ControlFlow;
use std::rc::Rc;
use std::task::Waker;
use std::time::{Duration, Instant};

use arty_executor::{CycleOutcome, Executor, TaskSet};
use performables::arc::Arc;
use thread_aware::Thread;
use tick::SimpleClock;
use tick::runtime::{ClockDriver, InactiveClock};

use crate::io::{Io, RuntimeDriverHost};
use crate::runtime::dispatch::DispatcherClient;
use crate::runtime::hook::HookRegistration;
use crate::runtime::shutdown::{Shutdown, ShutdownState};
use crate::runtime::thread::{RemoteRequest, SharedPool};
use crate::runtime::worker::asynchronous::{CommandReceiver, LocalWorker, Signal, SpawnCommand, SystemCommand};
#[cfg(test)]
use crate::runtime::worker::asynchronous::{CommandSender, command_channel};
#[cfg(test)]
use crate::runtime::worker::blocking;
use crate::task::Context;

#[cfg(test)]
thread_local! {
    static AFTER_CLOCK_ADVANCE: std::cell::RefCell<Option<Shutdown>> = const { std::cell::RefCell::new(None) };
}

// Keep command batches small under Miri so batch-boundary tests exercise full
// and overflow cycles without interpreting hundreds of queued commands per test.
const COMMANDS_PER_CYCLE: usize = if cfg!(miri) { 8 } else { 256 };

/// The most tasks that a worker takes from its thread pool in one request phase.
const JOBS_PER_CYCLE: usize = 256;

fn resolve_task_panic(panic: arty_executor::TaskPanicPayload) -> (arty_executor::PanicAction, arty_executor::TaskPanicPayload) {
    LocalWorker::on_panic(panic)
}

fn suspend_wait(deadline: Instant, now: Instant) -> Duration {
    deadline.saturating_duration_since(now)
}

fn can_suspend(cycle_outcome: &CycleOutcome, batch_exhausted: bool) -> bool {
    // #[gamma::skip(logical.and_remove_left, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
    matches!(cycle_outcome, CycleOutcome::Suspend { .. }) && !batch_exhausted
}

#[cfg(test)]
#[test]
fn suspend_requires_suspend_outcome_and_unexhausted_batch() {
    let suspend = CycleOutcome::Suspend {
        new_tasks: 0,
        woken_tasks: 0,
    };
    let cont = CycleOutcome::Continue {
        new_tasks: 0,
        woken_tasks: 0,
    };
    let shutdown = CycleOutcome::Shutdown {
        cause: arty_executor::ShutdownCause::default(),
        new_tasks: 0,
        woken_tasks: 0,
    };
    assert!(can_suspend(&suspend, false));
    assert!(!can_suspend(&suspend, true));
    assert!(!can_suspend(&cont, false));
    assert!(!can_suspend(&cont, true));
    assert!(!can_suspend(&shutdown, false));
}

#[derive(Default)]
struct ActiveCycle {
    started: bool,
    new_tasks: usize,
    woken_tasks: usize,
}

impl ActiveCycle {
    fn begin(&mut self) {
        if !self.started {
            self.started = true;
            LocalWorker::with_monitoring(|runtime| {
                runtime.map(|runtime| runtime.cycle_started(seismograph_runtime::CycleProperties::new()))
            });
        }
    }

    fn record_tasks(&mut self, new_tasks: usize, woken_tasks: usize) {
        self.new_tasks = self.new_tasks.saturating_add(new_tasks);
        self.woken_tasks = self.woken_tasks.saturating_add(woken_tasks);
    }

    fn finish(&mut self) {
        if self.started {
            self.started = false;
            let properties = seismograph_runtime::CycleProperties::new()
                .new_tasks(self.new_tasks)
                .woken_tasks(self.woken_tasks);
            self.new_tasks = 0;
            self.woken_tasks = 0;
            LocalWorker::with_monitoring(|runtime| runtime.map(|runtime| runtime.cycle_finished(properties)));
        }
    }
}

/// The async worker of one runtime thread.
///
/// The worker runs the async tasks that local or remote futures, commands, and timers wake.
/// Runtime components send work and signals to it through channels. It exists only on its thread,
/// and the public [`Worker`](crate::runtime::thread::Worker) owns it.
///
/// # Lifecycle
///
/// 1. Attach: a thread creates the worker through `Registry::attach_worker`.
/// 2. Running: in each cycle, the worker processes a bounded batch of system commands, then a
///    bounded batch of task submissions and of tasks from its pool. Then it polls tasks, advances
///    timers, and waits.
/// 3. Shutting down: the worker rejects queued and new submissions, stops blocking work, cancels
///    its async tasks and the tasks that its pool keeps for it, and runs final timer callbacks.
/// 4. Detach: the worker leaves the runtime. Its thread keeps running and can attach again.
///
/// [`RuntimeControl::shutdown`](crate::runtime::RuntimeControl::shutdown), `Runtime::stop`, and
/// `Runtime` destruction stop a running worker. A public `Worker` that drops without `run`
/// detaches it.
#[derive(Debug)]
pub(crate) struct Worker {
    state: Option<ReadyWorkerState>,

    shutdown: Shutdown,

    // Connected to the `executor`. Submissions after shutdown resolve to an executor-shutdown
    // JoinError rather than registering a task.
    tasks: TaskSet,

    // This drives moves the timers registered with the clock forward.
    clock_driver: ClockDriver,

    // Cycle-local timestamps and wait budgets use precise system time.
    cycle_clock: SimpleClock,
    signal: Arc<Signal>,
    // Wakes this worker. The thread pool receives it with each request for work.
    waker: Waker,
    // Gives this worker the tasks that the runtime places.
    pool: std::sync::Arc<SharedPool>,
    // `true` after a `WorkerRun` hook arrived, so the worker leaves its run to enter the new hook.
    run_hooks_changed: Rc<Cell<bool>>,
    _single_threaded: PhantomData<*const ()>,
}

pub(crate) struct WorkerSignal(pub(crate) Arc<Signal>);

#[derive(Debug)]
struct ReadyWorkerState {
    commands: CommandReceiver,
    context: Context,
    executor: Executor,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BatchProgress {
    Drained,
    LimitReached,
}

impl Worker {
    #[expect(
        clippy::too_many_arguments,
        reason = "worker construction wires its independently owned runtime subsystems"
    )]
    pub(crate) fn new(
        commands: CommandReceiver,
        dispatcher: DispatcherClient,
        thread: Thread,
        io: Io,
        clock: InactiveClock,
        signal: WorkerSignal,
        monitoring: seismograph_runtime::Runtime,
        driver_host: RuntimeDriverHost,
        hook_registrations: Vec<HookRegistration>,
    ) -> Self {
        let WorkerSignal(signal) = signal;
        let worker_waker = Signal::waker(&signal);
        let waker = worker_waker.clone();
        let pool = std::sync::Arc::clone(dispatcher.core().pool());
        let shutdown = dispatcher.shutdown().clone();
        let (clock, clock_driver) = clock.activate(worker_waker.clone());
        let cycle_clock = SimpleClock::new_system();

        let executor = Executor::builder()
            .owner_waker(worker_waker)
            .thread(thread.clone())
            .panic_policy(arty_executor::PanicPolicy::dynamic(resolve_task_panic))
            .monitoring(monitoring.clone());
        let executor = executor.build();
        let tasks = executor.tasks();
        let executor_shutdown = executor.shutdown();

        let context = Context::new(dispatcher, clock, io, thread);
        let run_hooks_changed = Rc::new(Cell::new(false));
        LocalWorker::install_scheduler(
            monitoring,
            context.clone(),
            tasks.clone(),
            executor_shutdown,
            driver_host,
            hook_registrations,
            Rc::clone(&run_hooks_changed),
        );

        Self {
            state: Some(ReadyWorkerState {
                commands,
                context,
                executor,
            }),
            shutdown,
            tasks,
            clock_driver,
            cycle_clock,
            signal,
            waker,
            pool,
            run_hooks_changed,
            _single_threaded: PhantomData,
        }
    }

    /// Drives this worker until shutdown reaches it, for tests without a public `Worker`.
    #[cfg(test)]
    pub(crate) fn run(&mut self) {
        self.execute_phase();
    }

    #[cfg(test)]
    fn execute_phase(&mut self) {
        while matches!(self.execute_step(), ControlFlow::Continue(())) {}
    }

    /// Returns the base context of this worker.
    ///
    /// # Panics
    ///
    /// Panics if the worker stopped. Callers read the context right after construction.
    pub(crate) fn context(&self) -> &Context {
        &self
            .state
            .as_ref()
            .expect("a new worker retains its context until it stops")
            .context
    }

    /// Stops this worker after a failure inside the worker loop.
    ///
    /// The failure can come from the thread pool, so the worker does not ask the pool again. The
    /// runtime cancels the tasks that the pool keeps when it drops the pool.
    pub(crate) fn shutdown_after_failure(&mut self) {
        self.release_state();
    }

    /// Drives this worker until shutdown reaches it, or until a new `WorkerRun` hook arrives.
    ///
    /// A new [`WorkerRun`](crate::runtime::hook::WorkerRun) hook returns
    /// [`RunOutcome::Rewrap`], so that the caller can enter the run again inside it.
    pub(crate) fn drive(&mut self) -> RunOutcome {
        let mut active_cycle = ActiveCycle::default();
        loop {
            match self.cycle(&mut active_cycle) {
                Cycle::Stopped => return RunOutcome::Stopped,
                Cycle::Rewrap => return RunOutcome::Rewrap,
                Cycle::Continue => {}
            }
        }
    }

    #[cfg(test)]
    fn execute_step(&mut self) -> ControlFlow<()> {
        let mut active_cycle = ActiveCycle::default();
        match self.cycle(&mut active_cycle) {
            Cycle::Stopped => ControlFlow::Break(()),
            Cycle::Continue | Cycle::Rewrap => ControlFlow::Continue(()),
        }
    }

    /// Runs one worker cycle: commands, tasks, timers, I/O drivers, and sleep.
    // Callgrind showed that, as a separate function, the cycle costs about 70 more
    // instructions on every cycle than the same code inlined into the worker loop.
    #[inline]
    fn cycle(&mut self, active_cycle: &mut ActiveCycle) -> Cycle {
        active_cycle.begin();
        let action = self.prepare_cycle(active_cycle);
        // A new `WorkerRun` hook must wrap the next cycles, so the worker leaves its run.
        // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, tag = "timeout", reason = "A worker that never leaves gets the same request in every later cycle, and a worker that leaves in every cycle never reaches its tasks. Either way it runs no task, so the test run hangs.")]
        match action {
            CycleAction::Rewrap => {
                active_cycle.finish();
                return Cycle::Rewrap;
            }
            CycleAction::Shutdown => {
                active_cycle.finish();
                _ = self.finish_shutdown();
                return Cycle::Stopped;
            }
            CycleAction::Poll | CycleAction::WaitForIo(_) | CycleAction::WaitForSignal(_) => {}
        }

        let max_wait = match action {
            CycleAction::WaitForIo(deadline) => self.io_wait(deadline),
            CycleAction::Poll | CycleAction::WaitForSignal(_) | CycleAction::Shutdown | CycleAction::Rewrap => Duration::ZERO,
        };
        let park_in_io = !max_wait.is_zero();
        if park_in_io {
            active_cycle.finish();
            LocalWorker::with_monitoring(|runtime| runtime.map(seismograph_runtime::Runtime::thread_parked));
        }

        if RuntimeDriverHost::execute_cycle_current(max_wait).is_err() {
            active_cycle.finish();
            _ = self.finish_shutdown();
            return Cycle::Stopped;
        }

        if park_in_io {
            LocalWorker::with_monitoring(|runtime| runtime.map(seismograph_runtime::Runtime::thread_unparked));
        } else if let CycleAction::WaitForSignal(deadline) = action {
            self.wait_for_signal(active_cycle, deadline);
        }

        Cycle::Continue
    }

    fn wait_for_signal(&self, active_cycle: &mut ActiveCycle, deadline: Option<Instant>) {
        if self.signal.take_notification() {
            return;
        }
        let wait = deadline.map(|deadline| self.wait_until(deadline));
        if wait == Some(Duration::ZERO) {
            return;
        }
        active_cycle.finish();
        LocalWorker::with_monitoring(|runtime| runtime.map(seismograph_runtime::Runtime::thread_parked));
        match wait {
            Some(timeout) => self.signal.wait(timeout),
            None => self.signal.wait_for_notification(),
        }
        LocalWorker::with_monitoring(|runtime| runtime.map(seismograph_runtime::Runtime::thread_unparked));
    }

    fn prepare_cycle(&mut self, active_cycle: &mut ActiveCycle) -> CycleAction {
        let Some(system_batch_exhausted) = self.process_system_commands() else {
            return CycleAction::Shutdown;
        };
        // A new `WorkerRun` hook must wrap the tasks that run from now on.
        if self.run_hooks_changed.get() {
            return CycleAction::Rewrap;
        }

        let spawn_batch_exhausted = matches!(self.process_spawn_commands(), BatchProgress::LimitReached);
        let jobs_exhausted = self.take_jobs() == JOBS_PER_CYCLE;
        // #[gamma::skip(logical.or_remove_right, tag = "equivalent", reason = "A worker that took a full batch of jobs takes the next batch before it sleeps, so it does not sleep while jobs wait.")]
        let batch_exhausted = system_batch_exhausted || spawn_batch_exhausted || jobs_exhausted;

        if matches!(self.shutdown.state(), ShutdownState::Started) {
            return CycleAction::Shutdown;
        }

        let executor = &mut self
            .state
            .as_mut()
            .expect("system command processing only succeeds while the worker is ready")
            .executor;

        let cycle_outcome = executor.execute_cycle();
        active_cycle.record_tasks(cycle_outcome.new_tasks(), cycle_outcome.woken_tasks());

        if let CycleOutcome::Shutdown { cause, .. } = cycle_outcome {
            self.shutdown.begin(cause);
            return CycleAction::Shutdown;
        }

        let cycle_finished = self.cycle_clock.instant();
        let next_timer = self.clock_driver.advance_timers(cycle_finished).ok().flatten();
        #[cfg(test)]
        AFTER_CLOCK_ADVANCE.with_borrow_mut(|shutdown| {
            if let Some(shutdown) = shutdown.take() {
                shutdown.begin(arty_executor::ShutdownCause::panic(&"clock advance shutdown"));
            }
        });
        if matches!(self.shutdown.state(), ShutdownState::Started) {
            return CycleAction::Shutdown;
        }

        if
        // #[gamma::skip(cond.always_false, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        !can_suspend(&cycle_outcome, batch_exhausted) {
            CycleAction::Poll
        } else if
        // #[gamma::skip(cond.always_false, relational.gt_to_lt, literal.int_increment, tag = "timeout", reason = "A worker that ignores the jobs it took sleeps while their tasks wait, so the test run hangs.")]
        self.take_jobs() > 0 {
            // Before the worker sleeps, the thread pool can give it more work.
            CycleAction::Poll
        } else if RuntimeDriverHost::has_primary_current() {
            CycleAction::WaitForIo(next_timer)
        } else {
            CycleAction::WaitForSignal(next_timer)
        }
    }

    fn io_wait(&self, deadline: Option<Instant>) -> Duration {
        if self.signal.take_notification() {
            return Duration::ZERO;
        }

        deadline.map_or(Duration::MAX, |deadline| self.wait_until(deadline))
    }

    fn wait_until(&self, deadline: Instant) -> Duration {
        suspend_wait(deadline, self.cycle_clock.instant())
    }

    fn finish_shutdown(&mut self) -> ControlFlow<()> {
        self.begin_shutdown();
        // Final task cancellation can register a timer after the cycle sample.
        let now = self.cycle_clock.instant();
        _ = self.clock_driver.advance_timers(now);
        ControlFlow::Break(())
    }

    fn process_system_commands(&mut self) -> Option<bool> {
        let Some(state) = &mut self.state else {
            return None;
        };

        let mut processed = 0_usize;
        for command in std::iter::from_fn(|| state.commands.system_receiver().try_recv().ok()).take(COMMANDS_PER_CYCLE) {
            if matches!(self.shutdown.state(), ShutdownState::Started) {
                return None;
            }
            match command {
                SystemCommand::AccessIo { access } => {
                    access.into_inner()(&state.context);
                }
                SystemCommand::RegisterHook { hook, source } => {
                    LocalWorker::install_hook(hook, source.as_ref());
                }
                SystemCommand::Shutdown => {
                    // #[gamma::skip(option.none_to_some, tag = "timeout", reason = "The focused shutdown-command test asserts None, but this mutant stalls an earlier worker wait test before the assertion can run.")]
                    return None;
                }
            }
            processed = processed.saturating_add(1);
        }
        Some(processed == COMMANDS_PER_CYCLE)
    }

    /// Starts the tasks that the thread pool gives this worker, and returns their number.
    ///
    /// The worker asks until the pool has no task for it, or until it took
    /// `JOBS_PER_CYCLE` tasks.
    fn take_jobs(&self) -> usize {
        let ReadyWorkerState { context, .. } = self
            .state
            .as_ref()
            .expect("the worker takes jobs only after system command processing found it ready");
        let request = RemoteRequest::new(context.thread(), &self.waker);
        let mut taken = 0_usize;
        while taken < JOBS_PER_CYCLE {
            let Some(job) = self.pool.request_remote(&request) else {
                // #[gamma::skip(loop.break_to_continue, tag = "timeout", reason = "Without the break, the worker asks an empty pool forever, so the test run hangs.")]
                break;
            };
            job.start(context, &self.tasks);
            // #[gamma::skip(stmt.delete_assign, literal.int_decrement, tag = "timeout", reason = "Without the count, a pool that keeps receiving tasks keeps the worker in this loop, so the test run hangs.")]
            taken = taken.saturating_add(1);
        }
        taken
    }

    /// Cancels the tasks that wait for this worker in the thread pool, because the worker stops.
    fn cancel_jobs(&self) {
        let Some(ReadyWorkerState { context, .. }) = &self.state else {
            return;
        };
        let request = RemoteRequest::new(context.thread(), &self.waker);
        // Dropping a job cancels its task.
        // #[gamma::skip(cond.negate, option.is_some_to_is_none, tag = "timeout", reason = "The negated loop asks an empty pool forever, so the test run hangs.")]
        while self.pool.request_remote(&request).is_some() {}
    }

    fn process_spawn_commands(&self) -> BatchProgress {
        let Some(ReadyWorkerState { commands, context, .. }) = &self.state else {
            return BatchProgress::Drained;
        };

        // Registration does not invoke user factories. If shutdown starts during
        // this batch, prepare_cycle stops before polling the registered tasks.
        let mut processed = 0_usize;
        for SpawnCommand { future_factory } in std::iter::from_fn(|| commands.spawn_receiver().try_recv().ok()).take(COMMANDS_PER_CYCLE) {
            future_factory.into_inner().register(context.clone(), &self.tasks);
            processed = processed.saturating_add(1);
            if !commands.system_receiver().is_empty() {
                return BatchProgress::LimitReached;
            }
        }
        if processed == COMMANDS_PER_CYCLE {
            BatchProgress::LimitReached
        } else {
            BatchProgress::Drained
        }
    }

    fn begin_shutdown(&mut self) {
        self.cancel_jobs();
        self.release_state();
    }

    /// Stops the executor of this worker and releases its state.
    fn release_state(&mut self) {
        let Some(ReadyWorkerState {
            commands,
            context,
            executor,
        }) = self.state.take()
        else {
            return;
        };

        let cause = context.dispatcher().stop(self.shutdown.cause().unwrap_or_default());

        LocalWorker::clear_scheduler();
        // Both command channels are now closed. No more commands can arrive.
        drop(commands);
        // Drop worker-local services before the executor. Their futures and
        // waiters can hold resources that block executor shutdown.
        drop(context);

        // Safe executor shutdown synchronously cancels and releases all remaining task storage.
        executor.shutdown().trigger(cause);
        drop(executor);
        let driver_host = RuntimeDriverHost::uninstall();
        drop(driver_host);
    }

    /// Ends this worker while the runtime keeps running.
    ///
    /// The worker cancels its tasks and queued submissions on this thread. Their
    /// join handles report cancellation instead of runtime shutdown.
    pub(crate) fn detach(&mut self) {
        // After shutdown started, the tasks that wait for this worker in the pool end with it.
        if matches!(self.shutdown.state(), ShutdownState::Started) {
            self.cancel_jobs();
        }
        let Some(ReadyWorkerState {
            commands,
            context,
            executor,
        }) = self.state.take()
        else {
            return;
        };

        LocalWorker::clear_scheduler();
        // Queued submissions drop with their result senders. Their join handles
        // observe a disconnection while the runtime runs, which is a cancellation.
        drop(commands);
        drop(context);
        // After shutdown started, tasks report shutdown like the tasks of other workers.
        let cause = match self.shutdown.state() {
            ShutdownState::Started => self.shutdown.cause().unwrap_or_default(),
            ShutdownState::Running => crate::task::handle::worker_detached(),
        };
        executor.shutdown().trigger(cause);
        drop(executor);
        let driver_host = RuntimeDriverHost::uninstall();
        drop(driver_host);
        // Task cancellation can register a final timer.
        let now = self.cycle_clock.instant();
        // #[gamma::skip(stmt.delete_assign, reason = "The tasks of a detaching worker are already gone, so no task observes the timers that their cancellation registered.")]
        _ = self.clock_driver.advance_timers(now);
    }
}

/// The result of [`Worker::cycle`].
enum Cycle {
    /// The worker continues with its next cycle.
    Continue,
    /// A new `WorkerRun` hook arrived, so the worker leaves its run.
    Rewrap,
    /// Shutdown reached the worker, which then stopped.
    Stopped,
}

/// The result of [`Worker::drive`].
pub(crate) enum RunOutcome {
    /// Shutdown reached the worker, which then stopped.
    Stopped,
    /// A new `WorkerRun` hook arrived. The caller runs the worker again inside the hooks.
    Rewrap,
}

impl Drop for Worker {
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Windows CI mutant 75cbed290f57: removing worker shutdown exceeded the test timeout")]
    fn drop(&mut self) {
        // #[gamma::skip(cond.always_true, reason = "begin_shutdown immediately returns when state is None.")]
        if self.state.is_some() {
            self.begin_shutdown();
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum CycleAction {
    Poll,
    WaitForIo(Option<Instant>),
    WaitForSignal(Option<Instant>),
    Rewrap,
    Shutdown,
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// These checks directly drive worker cycles, inject commands, and inspect private task state.
mod tests {
    #[test]
    fn task_context_relocation_preserves_the_original_clock_storage_for_the_return_trip() {
        use std::sync::Arc as StdArc;

        #[derive(Default)]
        struct DriverWake(AtomicUsize);

        impl std::task::Wake for DriverWake {
            fn wake(self: StdArc<Self>) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }

            fn wake_by_ref(self: &StdArc<Self>) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let builder = ThreadBuilder::default();
        let source = builder.build(thread::current().id());
        let destination = thread::spawn(move || builder.build(thread::current().id())).join().unwrap();
        let shutdown = Shutdown::default();
        let blocking = blocking::Worker::new(
            blocking::Pool::new(
                crate::runtime::config::RuntimeName::default(),
                None,
                None,
                crate::runtime::monitoring::LateWorkers::closed(),
            ),
            shutdown.clone(),
            seismograph_runtime::Runtime::disabled(""),
        );
        let endpoint = |thread| worker_endpoint(command_channel().0, Waker::noop().clone(), thread, Arc::clone(&blocking));
        let dispatcher = DispatcherClient::new(DispatcherCore::new(
            NonEmpty {
                head: endpoint(source.clone()),
                tail: vec![endpoint(destination.clone())],
            },
            shutdown,
            Vec::new(),
            None,
        ));
        let wakes = StdArc::new(DriverWake::default());
        let (clock, driver) = InactiveClock::new_isolated().activate(Waker::from(StdArc::clone(&wakes)));
        let io = Io::new(
            arty_io_host::IoRuntime::new(observed::Sink::noop()),
            dispatcher.clone(),
            source.clone(),
        );
        let mut context = Context::new(dispatcher, clock, io, source.clone());
        context.relocate(None, &destination);
        assert_eq!(wakes.0.load(Ordering::Relaxed), 1);
        context.relocate(None, &source);
        drop(context);
        assert_eq!(wakes.0.load(Ordering::Relaxed), 2);
        drop(driver);
    }

    #[test]
    fn executor_shutdown_forwarding_rejects_another_runtime_owner() {
        let (commands, receiver) = command_channel();
        let blocking = test_blocking_worker();
        let foreign = DispatcherClient::new(DispatcherCore::new(
            NonEmpty::new(worker_endpoint(
                command_channel().0,
                Waker::noop().clone(),
                ThreadBuilder::default().build(thread::current().id()),
                Arc::clone(&blocking.0),
            )),
            Shutdown::default(),
            Vec::new(),
            None,
        ));
        let worker = test_worker(
            (commands, receiver),
            blocking,
            ClockControl::new().into(),
            Arc::new(Signal::default()),
        );
        let shutdown = worker_executor(&worker).shutdown();
        LocalWorker::begin_executor_shutdown(&foreign, ShutdownCause::panic(&"foreign runtime shutdown"));
        assert!(!shutdown.is_triggered());
        LocalWorker::begin_executor_shutdown(
            worker_context(&worker).dispatcher(),
            ShutdownCause::panic(&"runtime owner shutdown"),
        );
        assert!(shutdown.is_triggered());
        assert_eq!(
            shutdown.cause().as_error().unwrap().to_string(),
            "runtime shutdown was caused by a task panic: runtime owner shutdown"
        );
    }

    #[test]
    fn driver_creation_failure_immediately_reaches_the_current_executor() {
        #[derive(Clone)]
        struct FailedContext;

        impl ThreadAware for FailedContext {
            fn relocate(&mut self, _: Option<&Thread>, _: &Thread) {}
        }

        impl IoContext for FailedContext {
            type ContextOptions = ();
            type Driver = WaitRecordingDriver;

            fn new((): ()) -> Self {
                Self
            }

            fn driver(&mut self, _: DriverOptions) -> Result<Self::Driver, DriverError> {
                Err(DriverError::from_message("round2 driver construction failure"))
            }
        }

        let (commands, receiver) = command_channel();
        let worker = test_worker(
            (commands, receiver),
            test_blocking_worker(),
            ClockControl::new().into(),
            Arc::new(Signal::default()),
        );
        let error = worker_context(&worker).io().try_context::<FailedContext>(&()).err().unwrap();
        assert!(error.to_string().contains("round2 driver construction failure"));
        let shutdown = worker_executor(&worker).shutdown();
        assert!(shutdown.is_triggered());
        assert!(
            shutdown
                .cause()
                .as_error()
                .unwrap()
                .to_string()
                .contains("round2 driver construction failure")
        );
    }

    #[test]
    fn same_destination_scheduler_relocation_does_not_clone_a_replacement_blocking_binding() {
        use seismograph::recorder::EventBufferCapacity;
        use seismograph::recorder::event::{EventKind, ObjectId};
        use thread_aware::ThreadAware as _;

        let _monitoring = crate::runtime::monitoring::TEST_LOCK.lock().unwrap();
        seismograph::recorder(
            seismograph::recorder::Configuration::default()
                .general_events(seismograph::recorder::Policy::enabled())
                .event_capacity_per_thread(if cfg!(miri) {
                    EventBufferCapacity::new(64)
                } else {
                    EventBufferCapacity::default()
                }),
        );
        let (commands, receiver) = command_channel();
        let worker = test_worker(
            (commands, receiver),
            test_blocking_worker(),
            ClockControl::new().into(),
            Arc::new(Signal::default()),
        );
        let context = worker_context(&worker);
        let mut scheduler = context.scheduler().clone();
        let object = ObjectId::from_ptr(Arc::as_ptr(scheduler.blocking_worker()).cast::<()>());
        let count = || {
            let owner = seismograph::recorder::thread_id();
            seismograph::snapshot::decode(
                seismograph::snapshot(seismograph::snapshot::SnapshotOptions::default())
                    .unwrap()
                    .as_bytes(),
            )
            .unwrap()
            .events
            .events
            .iter()
            .filter(|event| event.thread_id == owner && event.kind == EventKind::ArcClone && event.object_id() == Some(object))
            .count()
        };
        let before = count();
        scheduler.relocate(None, context.thread());
        assert_eq!(count(), before);
    }

    #[test]
    fn same_worker_spawn_registers_directly_without_a_remote_command() {
        let (commands, receiver) = command_channel();
        let mut worker = test_worker(
            (commands, receiver),
            test_blocking_worker(),
            ClockControl::new().into(),
            Arc::new(Signal::default()),
        );
        let mut handle = worker_context(&worker).scheduler().spawn(|_| async { 37_u32 });
        assert!(matches!(
            worker.state.as_ref().unwrap().commands.spawn_receiver().try_recv(),
            Err(error) if error.is_empty()
        ));
        let _ = worker_executor_mut(&mut worker).execute_cycle();
        assert!(matches!(
            std::pin::Pin::new(&mut handle).poll(&mut std::task::Context::from_waker(Waker::noop())),
            std::task::Poll::Ready(Ok(37))
        ));
    }

    #[test]
    fn shutdown_from_timer_dispatch_prevents_the_worker_from_parking() {
        use std::sync::Arc as Shared;

        struct TriggerShutdown(Shutdown);

        impl std::task::Wake for TriggerShutdown {
            fn wake(self: Shared<Self>) {
                self.0.begin(ShutdownCause::panic(&"timer dispatch shutdown"));
            }
        }

        let (commands, receiver) = command_channel();
        let control = ClockControl::new().auto_advance_timers(false);
        let mut worker = test_worker(
            (commands, receiver),
            test_blocking_worker(),
            control.clone().into(),
            Arc::new(Signal::default()),
        );
        worker.cycle_clock = control.to_simple_clock();
        let clock = worker_context(&worker).clock().clone();
        let waker = Waker::from(Shared::new(TriggerShutdown(worker.shutdown.clone())));
        let mut timer = std::pin::pin!(clock.delay(Duration::from_millis(1)));
        assert!(timer.as_mut().poll(&mut std::task::Context::from_waker(&waker)).is_pending());
        control.advance(Duration::from_millis(1));
        let action = worker.prepare_cycle(&mut ActiveCycle::default());
        assert!(matches!(action, CycleAction::Shutdown));
    }

    #[test]
    fn shutdown_published_only_after_clock_driver_advance_hits_the_second_shutdown_check() {
        let (commands, receiver) = command_channel();
        let control = ClockControl::new();
        let mut worker = test_worker(
            (commands, receiver),
            test_blocking_worker(),
            control.clone().into(),
            Arc::new(Signal::default()),
        );
        worker.cycle_clock = control.to_simple_clock();
        assert!(matches!(worker.shutdown.state(), ShutdownState::Running));
        AFTER_CLOCK_ADVANCE.set(Some(worker.shutdown.clone()));
        let action = worker.prepare_cycle(&mut ActiveCycle::default());
        assert!(AFTER_CLOCK_ADVANCE.take().is_none());
        assert!(matches!(action, CycleAction::Shutdown));
        assert!(matches!(worker.shutdown.state(), ShutdownState::Started));
    }

    #[test]
    fn worker_io_budget_preserves_the_frozen_deadline_and_consumes_signals() {
        let (commands, receiver) = command_channel();
        let control = ClockControl::new();
        let signal = Arc::new(Signal::default());
        let mut worker = test_worker(
            (commands, receiver),
            test_blocking_worker(),
            control.clone().into(),
            Arc::clone(&signal),
        );
        worker.cycle_clock = control.to_simple_clock();
        while signal.take_notification() {}
        let deadline = worker.cycle_clock.instant() + Duration::from_millis(7);
        assert_eq!(worker.io_wait(Some(deadline)), Duration::from_millis(7));
        assert_eq!(worker.io_wait(None), Duration::MAX);
        Signal::waker(&signal).wake_by_ref();
        assert_eq!(worker.io_wait(Some(deadline)), Duration::ZERO);
        assert!(!signal.take_notification());
    }

    #[test]
    fn command_shutdown_retires_services_and_never_reports_an_exhausted_batch() {
        let (commands, receiver) = command_channel();
        let mut worker = test_worker(
            (commands.clone(), receiver),
            test_blocking_worker(),
            ClockControl::new().into(),
            Arc::new(Signal::default()),
        );
        assert_eq!(worker.process_system_commands(), Some(false));
        commands.system_sender().send(SystemCommand::Shutdown).unwrap();
        assert!(matches!(worker.prepare_cycle(&mut ActiveCycle::default()), CycleAction::Shutdown));
        assert!(worker.finish_shutdown().is_break());
        assert!(worker_is_shutdown(&worker));
        assert_eq!(worker.process_system_commands(), None);
    }

    #[test]
    fn already_published_shutdown_retires_services_before_reading_any_command() {
        let (commands, receiver) = command_channel();
        let mut worker = test_worker(
            (commands.clone(), receiver),
            test_blocking_worker(),
            ClockControl::new().into(),
            Arc::new(Signal::default()),
        );
        let executor_shutdown = worker_executor(&worker).shutdown();
        worker.shutdown.begin(ShutdownCause::panic(&"already published shutdown"));
        assert!(matches!(worker.prepare_cycle(&mut ActiveCycle::default()), CycleAction::Shutdown));
        assert!(worker.finish_shutdown().is_break());
        assert!(worker_is_shutdown(&worker));
        assert!(executor_shutdown.is_triggered());
        assert_eq!(
            executor_shutdown.cause().as_error().unwrap().to_string(),
            "runtime shutdown was caused by a task panic: already published shutdown"
        );
        assert!(commands.system_sender().send(SystemCommand::Shutdown).is_err());
    }

    #[test]
    fn worker_shutdown_preserves_the_runtime_cause_in_the_executor() {
        let (commands, receiver) = command_channel();
        let mut worker = test_worker(
            (commands, receiver),
            test_blocking_worker(),
            ClockControl::new().into(),
            Arc::new(Signal::default()),
        );
        let executor_shutdown = worker_executor(&worker).shutdown();
        worker.shutdown.begin(ShutdownCause::panic(&"worker shutdown cause"));
        worker.begin_shutdown();
        let started = executor_shutdown.is_triggered();
        // Release the executor before asserting so broken shutdown cannot strand test cleanup.
        LocalWorker::clear_scheduler();
        executor_shutdown.trigger(ShutdownCause::default());
        drop(worker);
        if !started {
            drop(RuntimeDriverHost::uninstall());
        }
        assert!(started);
        assert_eq!(
            executor_shutdown.cause().as_error().unwrap().to_string(),
            "runtime shutdown was caused by a task panic: worker shutdown cause"
        );
    }

    #[test]
    fn executor_shutdown_publishes_the_same_cause_to_the_runtime() {
        let (commands, receiver) = command_channel();
        let mut worker = test_worker(
            (commands, receiver),
            test_blocking_worker(),
            ClockControl::new().into(),
            Arc::new(Signal::default()),
        );
        worker_executor(&worker)
            .shutdown()
            .trigger(ShutdownCause::panic(&"executor shutdown cause"));
        assert!(matches!(worker.prepare_cycle(&mut ActiveCycle::default()), CycleAction::Shutdown));
        assert!(matches!(worker.shutdown.state(), ShutdownState::Started));
        assert_eq!(
            worker.shutdown.cause().unwrap().as_error().unwrap().to_string(),
            "runtime shutdown was caused by a task panic: executor shutdown cause"
        );
    }

    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::task::Wake;
    use std::thread;

    use arty_executor::{ShutdownCause, TaskCompletion, TaskPanicPayload, discard_task_panic_payload};
    use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, IoContext};
    #[cfg(not(miri))]
    use events_once::BoxedSender;
    use events_once::{Event, IntoValueError};
    use nonempty::NonEmpty;
    use testing_aids::{TEST_TIMEOUT, async_test};
    use thread_aware::{ThreadAware, ThreadBuilder};
    use tick::ClockControl;

    use super::*;
    use crate::runtime::dispatch::DispatcherCore;
    use crate::runtime::testing::{JobQueue, QueuePool, blocking_worker, worker_endpoint};
    use crate::runtime::worker::asynchronous::{QueuedFactory, QueuedIoAccess};
    use crate::task::preparation::RemoteFutureFactory;

    fn test_blocking_worker() -> (Arc<blocking::Worker>, Shutdown) {
        let shutdown = Shutdown::default();
        (blocking_worker(shutdown.clone()), shutdown)
    }

    /// Creates a worker whose thread pool keeps the tasks that its dispatcher places in `jobs`.
    fn worker_with_jobs(jobs: &std::sync::Arc<JobQueue>) -> Worker {
        let pool = std::sync::Arc::new(SharedPool::new(Box::new(QueuePool(std::sync::Arc::clone(jobs)))));
        test_worker_with_pool(
            command_channel(),
            test_blocking_worker(),
            ClockControl::new().into(),
            Arc::new(Signal::default()),
            &seismograph_runtime::Runtime::disabled(""),
            pool,
        )
    }

    /// Places `count` tasks through the dispatcher of `worker`.
    fn place_tasks(worker: &Worker, count: usize) -> Vec<crate::task::JoinHandle<()>> {
        let core = worker_context(worker).dispatcher().core();
        (0..count)
            .map(|_| {
                core.place_relocating(
                    |_| async {},
                    seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()),
                )
            })
            .collect()
    }

    #[test]
    fn a_worker_takes_at_most_one_batch_of_jobs_in_each_cycle() {
        let jobs = std::sync::Arc::new(JobQueue::default());
        let worker = worker_with_jobs(&jobs);
        let _tasks = place_tasks(&worker, JOBS_PER_CYCLE + 1);

        assert_eq!(worker.take_jobs(), JOBS_PER_CYCLE);
        assert!(jobs.next().is_some());
        assert!(jobs.next().is_none());
    }

    #[test]
    fn a_detaching_worker_cancels_the_jobs_that_wait_for_it_only_after_shutdown_started() {
        for started in [false, true] {
            let jobs = std::sync::Arc::new(JobQueue::default());
            let mut worker = worker_with_jobs(&jobs);
            let _task = place_tasks(&worker, 1);
            if started {
                worker_context(&worker).dispatcher().shutdown().begin(ShutdownCause::default());
            }

            worker.detach();
            LocalWorker::detach();

            // While the runtime runs, another worker can still take the job.
            assert_eq!(jobs.next().is_some(), !started);
        }
    }

    trait TestTaskSetExt {
        fn add_test<F>(&self, future: F)
        where
            F: IntoFuture + 'static,
            F::Output: 'static;
    }

    impl TestTaskSetExt for TaskSet {
        fn add_test<F>(&self, future: F)
        where
            F: IntoFuture + 'static,
            F::Output: 'static,
        {
            self.task(
                seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()),
                future,
            )
            .register(DiscardCompletion);
        }
    }

    fn worker_context(worker: &Worker) -> &Context {
        &worker.state.as_ref().unwrap().context
    }

    fn worker_executor(worker: &Worker) -> &Executor {
        &worker.state.as_ref().unwrap().executor
    }

    fn worker_executor_mut(worker: &mut Worker) -> &mut Executor {
        &mut worker.state.as_mut().unwrap().executor
    }

    fn worker_is_shutdown(worker: &Worker) -> bool {
        worker.state.is_none()
    }

    #[test]
    fn a_constructed_worker_uses_the_provided_signal() {
        let signal = Arc::new(Signal::default());
        let worker = test_worker(
            command_channel(),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::clone(&signal),
        );

        assert!(Arc::ptr_eq(&worker.signal, &signal));
    }

    #[derive(Debug)]
    struct DiscardCompletion;

    impl<R: 'static> TaskCompletion<R> for DiscardCompletion {
        fn completed(self, result: R) {
            if let Err(panic) = catch_unwind(AssertUnwindSafe(|| drop(result))) {
                discard_task_panic_payload(panic);
            }
        }

        fn panicked(self, panic: TaskPanicPayload, _cause: Option<ShutdownCause>) {
            discard_task_panic_payload(panic);
        }

        fn cancelled(self, _cause: ShutdownCause) {}
    }

    fn enqueue(factory: RemoteFutureFactory) -> SpawnCommand {
        SpawnCommand {
            future_factory: QueuedFactory::new(factory),
        }
    }

    fn test_factory(factory: impl FnOnce(Context, &TaskSet) + Send + 'static) -> RemoteFutureFactory {
        RemoteFutureFactory::new(factory)
    }

    #[derive(Clone)]
    struct WaitRecordingContext(Arc<std::sync::Mutex<Vec<Duration>>>);

    impl ThreadAware for WaitRecordingContext {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    impl IoContext for WaitRecordingContext {
        type ContextOptions = Arc<std::sync::Mutex<Vec<Duration>>>;
        type Driver = WaitRecordingDriver;

        fn new(options: Self::ContextOptions) -> Self {
            Self(options)
        }

        fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
            Ok(WaitRecordingDriver(Arc::clone(&self.0)))
        }
    }

    struct WaitRecordingDriver(Arc<std::sync::Mutex<Vec<Duration>>>);

    impl Driver for WaitRecordingDriver {
        fn waker(&self) -> Waker {
            Waker::noop().clone()
        }

        fn execute_cycle(&mut self, cycle: &mut Cycle) -> Result<(), DriverError> {
            self.0.lock().unwrap().push(cycle.max_wait());
            Ok(())
        }

        fn shutdown(self) -> Result<(), DriverError> {
            Ok(())
        }
    }

    fn test_worker(
        commands: (CommandSender, CommandReceiver),
        blocking: (Arc<blocking::Worker>, Shutdown),
        clock: InactiveClock,
        signal: Arc<Signal>,
    ) -> Worker {
        let monitoring = seismograph_runtime::Runtime::builder("").build();
        test_worker_with_monitoring(commands, blocking, clock, signal, &monitoring)
    }

    fn test_worker_with_monitoring(
        commands: (CommandSender, CommandReceiver),
        blocking: (Arc<blocking::Worker>, Shutdown),
        clock: InactiveClock,
        signal: Arc<Signal>,
        monitoring: &seismograph_runtime::Runtime,
    ) -> Worker {
        test_worker_with_pool(
            commands,
            blocking,
            clock,
            signal,
            monitoring,
            std::sync::Arc::new(SharedPool::released()),
        )
    }

    fn test_worker_with_pool(
        commands: (CommandSender, CommandReceiver),
        blocking: (Arc<blocking::Worker>, Shutdown),
        clock: InactiveClock,
        signal: Arc<Signal>,
        monitoring: &seismograph_runtime::Runtime,
        pool: std::sync::Arc<SharedPool>,
    ) -> Worker {
        let (blocking_worker, shutdown) = blocking;
        let (command_tx, command_rx) = commands;
        let thread = ThreadBuilder::default().build(thread::current().id());
        let endpoint =
            crate::runtime::testing::worker_endpoint(command_tx, Signal::waker(&signal), thread.clone(), Arc::clone(&blocking_worker));
        let dispatcher = DispatcherClient::new(DispatcherCore::with_pool(
            NonEmpty::new(endpoint),
            shutdown,
            Vec::new(),
            Some(crate::runtime::monitoring::Monitoring::from_runtime(monitoring.clone())),
            pool,
        ));
        let io_runtime = arty_io_host::IoRuntime::new(observed::Sink::noop());
        let io = crate::io::Io::new(io_runtime.clone(), dispatcher.clone(), thread.clone());
        let monitoring_worker = monitoring.clone();
        let (driver_host, driver_waker) =
            crate::io::RuntimeDriverHost::new(&io_runtime, dispatcher.clone(), &thread, Signal::waker(&signal));
        signal.set_driver_waker(driver_waker);

        LocalWorker::attach_for_test();
        Worker::new(
            command_rx,
            dispatcher,
            thread,
            io,
            clock,
            WorkerSignal(signal),
            monitoring_worker,
            driver_host,
            Vec::new(),
        )
    }

    fn replenishing_command(sender: CommandSender, processed: Arc<AtomicUsize>) -> SpawnCommand {
        enqueue(test_factory(move |_, _| {
            processed.fetch_add(1, Ordering::Relaxed);
            sender
                .spawn_sender()
                .send(replenishing_command(sender.clone(), Arc::clone(&processed)))
                .unwrap();
        }))
    }

    #[cfg(not(miri))]
    struct GeneratedWorkerScenario {
        commands: CommandSender,
        ready_task: Option<BoxedSender<()>>,
        control: ClockControl,
        task_done: Arc<AtomicBool>,
        timer_done: Arc<AtomicBool>,
        factory_invocations: Arc<AtomicUsize>,
        forbidden_factory_invocations: Arc<AtomicUsize>,
        signal: Arc<Signal>,
        worker: Worker,
        timer_ready: bool,
        timer_advanced_by_step: bool,
        queued_shutdown: bool,
        queued_factories: usize,
        sent_factories: usize,
        progress_failure: Option<&'static str>,
    }

    #[cfg(not(miri))]
    impl GeneratedWorkerScenario {
        const MAX_OPERATIONS: usize = 12;
        const MAX_CLEANUP_STEPS: usize = Self::MAX_OPERATIONS + 8;

        fn new() -> Self {
            let (commands, command_rx) = command_channel();
            let (ready_task, task_ready) = Event::boxed();
            let control = ClockControl::new();
            let task_done = Arc::new(AtomicBool::new(false));
            let timer_done = Arc::new(AtomicBool::new(false));
            let factory_invocations = Arc::new(AtomicUsize::new(0));
            let forbidden_factory_invocations = Arc::new(AtomicUsize::new(0));
            let signal = Arc::new(Signal::default());
            let task_observer = Arc::clone(&task_done);
            let timer_observer = Arc::clone(&timer_done);

            let worker = test_worker(
                (commands.clone(), command_rx),
                test_blocking_worker(),
                control.clone().into(),
                Arc::clone(&signal),
            );
            worker.tasks.add_test(async move {
                task_ready.await.unwrap();
                task_observer.store(true, Ordering::Relaxed);
            });
            let clock = worker_context(&worker).clock().clone();
            worker.tasks.add_test(async move {
                clock.delay(Duration::from_secs(1)).await;
                timer_observer.store(true, Ordering::Relaxed);
            });
            let mut scenario = Self {
                commands,
                ready_task: Some(ready_task),
                control,
                task_done,
                timer_done,
                factory_invocations,
                forbidden_factory_invocations,
                signal,
                worker,
                timer_ready: false,
                timer_advanced_by_step: false,
                queued_shutdown: false,
                queued_factories: 0,
                sent_factories: 0,
                progress_failure: None,
            };
            scenario.setup_step("worker stopped while polling controlled work");
            scenario
        }

        fn setup_step(&mut self, failure: &'static str) {
            Signal::waker(&self.signal).wake_by_ref();
            if self.worker.execute_step().is_break() {
                self.progress_failure = Some(failure);
            }
        }

        fn apply(&mut self, operation: u8) {
            match operation % 5 {
                0 => self.queue_factory_batch(operation),
                1 => {
                    if let Some(ready_task) = self.ready_task.take() {
                        ready_task.send(());
                    }
                }
                2 => self.ready_timer(),
                3 => self.step(),
                _ => self.queue_shutdown(),
            }
        }

        fn queue_factory_batch(&mut self, operation: u8) {
            let batch_size = match (operation / 6) % 4 {
                0 => 1,
                1 => COMMANDS_PER_CYCLE - 1,
                2 => COMMANDS_PER_CYCLE,
                _ => COMMANDS_PER_CYCLE + 1,
            };
            for _ in 0..batch_size {
                let invocations = Arc::clone(&self.factory_invocations);
                let forbidden = Arc::clone(&self.forbidden_factory_invocations);
                let forbidden_after_queued_shutdown = self.queued_shutdown;
                if self
                    .commands
                    .spawn_sender()
                    .send(enqueue(test_factory(move |_, _| {
                        invocations.fetch_add(1, Ordering::Relaxed);
                        if forbidden_after_queued_shutdown {
                            forbidden.fetch_add(1, Ordering::Relaxed);
                        }
                    })))
                    .is_err()
                {
                    break;
                }
                self.queued_factories += 1;
                self.sent_factories += 1;
            }
        }

        fn ready_timer(&mut self) {
            if !self.timer_ready {
                self.control.advance(Duration::from_secs(1));
                self.timer_ready = true;
            }
        }

        fn step(&mut self) {
            if worker_is_shutdown(&self.worker) {
                return;
            }
            Signal::waker(&self.signal).wake_by_ref();
            let full_batch = self.queued_factories >= COMMANDS_PER_CYCLE && !self.queued_shutdown;
            let task_should_progress =
                full_batch && self.ready_task.is_none() && !self.task_done.load(Ordering::Relaxed) && self.progress_failure.is_none();
            let timer_should_progress =
                full_batch && self.timer_advanced_by_step && !self.timer_done.load(Ordering::Relaxed) && self.progress_failure.is_none();
            let running = self.worker.execute_step().is_continue();
            if running && task_should_progress && !self.task_done.load(Ordering::Relaxed) {
                self.progress_failure = Some("ready task must progress between full command batches");
            }
            if running && timer_should_progress && !self.timer_done.load(Ordering::Relaxed) {
                self.progress_failure = Some("ready timer must progress between full command batches");
            }
            if full_batch {
                self.queued_factories -= COMMANDS_PER_CYCLE;
            } else if !self.queued_shutdown {
                self.queued_factories = 0;
            }
            self.timer_advanced_by_step |= self.timer_ready;
        }

        fn queue_shutdown(&mut self) {
            if !self.queued_shutdown {
                self.worker.shutdown.begin(ShutdownCause::default());
            }
            if !self.queued_shutdown && self.commands.system_sender().send(SystemCommand::Shutdown).is_ok() {
                self.queued_shutdown = true;
            }
        }

        fn finish(mut self) {
            if let Some(ready_task) = self.ready_task.take() {
                ready_task.send(());
            }
            self.ready_timer();
            self.queue_shutdown();

            let mut stopped = worker_is_shutdown(&self.worker);
            for _ in 0..Self::MAX_CLEANUP_STEPS {
                if stopped {
                    break;
                }
                Signal::waker(&self.signal).wake_by_ref();
                stopped = self.worker.execute_step().is_break();
            }
            if !stopped {
                std::mem::forget(self.worker);
                panic!("bounded cleanup must complete worker shutdown");
            }
            assert!(self.progress_failure.is_none(), "{}", self.progress_failure.unwrap_or_default());
            assert_eq!(
                self.forbidden_factory_invocations.load(Ordering::Relaxed),
                0,
                "factories queued after shutdown or pending at shutdown publication must not be invoked"
            );
            assert!(self.factory_invocations.load(Ordering::Relaxed) <= self.sent_factories);
        }
    }

    #[test]
    fn suspend_budget_requires_suspend_outcome_and_non_exhausted_batch() {
        let suspend = CycleOutcome::Suspend {
            new_tasks: 0,
            woken_tasks: 0,
        };
        let cont = CycleOutcome::Continue {
            new_tasks: 0,
            woken_tasks: 0,
        };
        let shutdown = CycleOutcome::Shutdown {
            cause: ShutdownCause::default(),
            new_tasks: 0,
            woken_tasks: 0,
        };
        assert!(can_suspend(&suspend, false));
        assert!(!can_suspend(&suspend, true));
        assert!(!can_suspend(&cont, false));
        assert!(!can_suspend(&cont, true));
        assert!(!can_suspend(&shutdown, false));
        assert!(!can_suspend(&shutdown, true));
    }

    #[test]
    fn system_commands_precede_earlier_spawn_submissions() {
        let (commands, command_rx) = command_channel();
        let mut worker = test_worker(
            (commands.clone(), command_rx),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::new(Signal::default()),
        );
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        for index in 2..4 {
            let order = Arc::clone(&order);
            commands
                .spawn_sender()
                .send(enqueue(test_factory(move |_, _| {
                    order.lock().unwrap().push(index);
                })))
                .unwrap();
        }
        for index in 0..2 {
            let order = Arc::clone(&order);
            commands
                .system_sender()
                .send(SystemCommand::AccessIo {
                    access: QueuedIoAccess::new(Box::new(move |_| {
                        order.lock().unwrap().push(index);
                    })),
                })
                .unwrap();
        }

        _ = worker.prepare_cycle(&mut ActiveCycle::default());

        assert_eq!(*order.lock().unwrap(), vec![0, 1, 2, 3]);
    }

    #[test]
    fn system_batch_precedes_spawning_and_allows_task_progress() {
        let (commands, command_rx) = command_channel();
        let mut worker = test_worker(
            (commands.clone(), command_rx),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::new(Signal::default()),
        );
        let processed = Arc::new(AtomicUsize::new(0));
        let spawned_after = Arc::new(AtomicUsize::new(0));
        let task_polled = Arc::new(AtomicBool::new(false));
        for _ in 0..=COMMANDS_PER_CYCLE {
            let processed = Arc::clone(&processed);
            commands
                .system_sender()
                .send(SystemCommand::AccessIo {
                    access: QueuedIoAccess::new(Box::new(move |_| {
                        processed.fetch_add(1, Ordering::Relaxed);
                    })),
                })
                .unwrap();
        }
        commands
            .spawn_sender()
            .send(enqueue(test_factory({
                let processed = Arc::clone(&processed);
                let spawned_after = Arc::clone(&spawned_after);
                move |_, _| {
                    spawned_after.store(processed.load(Ordering::Relaxed), Ordering::Relaxed);
                }
            })))
            .unwrap();
        worker.tasks.add_test({
            let task_polled = Arc::clone(&task_polled);
            async move {
                task_polled.store(true, Ordering::Relaxed);
            }
        });

        _ = worker.prepare_cycle(&mut ActiveCycle::default());

        assert_eq!(processed.load(Ordering::Relaxed), COMMANDS_PER_CYCLE);
        assert_eq!(spawned_after.load(Ordering::Relaxed), COMMANDS_PER_CYCLE);
        assert!(task_polled.load(Ordering::Relaxed));

        _ = worker.prepare_cycle(&mut ActiveCycle::default());

        assert_eq!(processed.load(Ordering::Relaxed), COMMANDS_PER_CYCLE + 1);
    }

    #[test]
    fn pending_system_command_interrupts_spawn_registration() {
        let (commands, command_rx) = command_channel();
        let worker = test_worker(
            (commands.clone(), command_rx),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::new(Signal::default()),
        );
        let registered = Arc::new(AtomicUsize::new(0));
        for _ in 0..2 {
            let registered = Arc::clone(&registered);
            commands
                .spawn_sender()
                .send(enqueue(test_factory(move |_, _| {
                    registered.fetch_add(1, Ordering::Relaxed);
                })))
                .unwrap();
        }
        commands
            .system_sender()
            .send(SystemCommand::AccessIo {
                access: QueuedIoAccess::new(Box::new(|_| {})),
            })
            .unwrap();

        assert_eq!(worker.process_spawn_commands(), BatchProgress::LimitReached);
        assert_eq!(registered.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn system_commands_arriving_during_processing_run_in_the_same_cycle() {
        let (commands, command_rx) = command_channel();
        let mut worker = test_worker(
            (commands.clone(), command_rx),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::new(Signal::default()),
        );
        let processed = Arc::new(AtomicUsize::new(0));
        let first_processed = Arc::clone(&processed);
        let follow_up_commands = commands.clone();
        commands
            .system_sender()
            .send(SystemCommand::AccessIo {
                access: QueuedIoAccess::new(Box::new(move |_| {
                    first_processed.fetch_add(1, Ordering::Relaxed);
                    let second_processed = Arc::clone(&first_processed);
                    follow_up_commands
                        .system_sender()
                        .send(SystemCommand::AccessIo {
                            access: QueuedIoAccess::new(Box::new(move |_| {
                                second_processed.fetch_add(1, Ordering::Relaxed);
                            })),
                        })
                        .unwrap();
                })),
            })
            .unwrap();
        let task_polled = Arc::new(AtomicBool::new(false));
        worker.tasks.add_test({
            let task_polled = Arc::clone(&task_polled);
            async move {
                task_polled.store(true, Ordering::Relaxed);
            }
        });

        _ = worker.prepare_cycle(&mut ActiveCycle::default());

        assert_eq!(processed.load(Ordering::Relaxed), 2);
        assert!(task_polled.load(Ordering::Relaxed));
    }

    #[test]
    fn a_full_system_command_batch_forces_another_poll_cycle() {
        let (commands, command_rx) = command_channel();
        let mut worker = test_worker(
            (commands.clone(), command_rx),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::new(Signal::default()),
        );
        for _ in 0..COMMANDS_PER_CYCLE {
            commands
                .system_sender()
                .send(SystemCommand::AccessIo {
                    access: QueuedIoAccess::new(Box::new(|_| {})),
                })
                .unwrap();
        }

        assert!(matches!(worker.prepare_cycle(&mut ActiveCycle::default()), CycleAction::Poll));
    }

    #[test]
    fn a_shutdown_command_ends_system_command_processing() {
        let (commands, command_rx) = command_channel();
        let mut worker = test_worker(
            (commands.clone(), command_rx),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::new(Signal::default()),
        );
        commands.system_sender().send(SystemCommand::Shutdown).unwrap();

        assert_eq!(worker.process_system_commands(), None);
    }

    #[test]
    fn shutdown_command_discards_an_earlier_spawn_backlog() {
        let (commands, command_rx) = command_channel();
        let mut worker = test_worker(
            (commands.clone(), command_rx),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::new(Signal::default()),
        );
        let invocations = Arc::new(AtomicUsize::new(0));
        for _ in 0..=COMMANDS_PER_CYCLE {
            let invocations = Arc::clone(&invocations);
            commands
                .spawn_sender()
                .send(enqueue(test_factory(move |_, _| {
                    invocations.fetch_add(1, Ordering::Relaxed);
                })))
                .unwrap();
        }
        let dispatcher = worker_context(&worker).dispatcher();
        let endpoint = dispatcher.worker(worker_context(&worker).thread().id()).unwrap();
        let join = dispatcher.spawn_on_worker(
            &endpoint,
            |_| std::future::ready(()),
            seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()),
        );
        commands.system_sender().send(SystemCommand::Shutdown).unwrap();

        assert!(worker.execute_step().is_break());

        assert_eq!(invocations.load(Ordering::Relaxed), 0);
        let mut join = std::pin::pin!(join);
        let std::task::Poll::Ready(Err(error)) = join.as_mut().poll(&mut std::task::Context::from_waker(Waker::noop())) else {
            panic!("discarded submission must report shutdown");
        };
        assert!(error.is_shutdown());
        assert!(commands.system_sender().send(SystemCommand::Shutdown).is_err());
        assert!(commands.spawn_sender().send(enqueue(test_factory(|_, _| {}))).is_err());
    }

    #[test]
    fn private_suspend_wait_uses_current_time() {
        // The exact wait calculation is private worker-loop policy; public timer wake and
        // completion behavior is covered by integration tests in `tests/time.rs`.
        let now = Instant::now();

        assert_eq!(
            suspend_wait(now + Duration::from_secs(2), now + Duration::from_secs(1)),
            Duration::from_secs(1)
        );
        assert_eq!(suspend_wait(now + Duration::from_millis(20), now), Duration::from_millis(20));
        assert_eq!(
            suspend_wait(
                now.checked_sub(Duration::from_millis(1))
                    .expect("the current instant supports a 1 ms subtraction"),
                now
            ),
            Duration::ZERO
        );
    }

    #[cfg(not(miri))]
    #[test]
    fn monitoring_cycle_counts_reset_between_active_bursts() {
        use seismograph::recorder::event::EventKind;
        use seismograph::recorder::{Configuration, Policy};

        let _monitoring = crate::runtime::monitoring::TEST_LOCK.lock().unwrap();
        seismograph::recorder(Configuration::default().runtime_tasks(Policy::enabled()));
        let runtime = seismograph_runtime::Runtime::builder("cycle-counts").build();
        let worker = test_worker_with_monitoring(
            command_channel(),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::new(Signal::default()),
            &runtime,
        );
        let mut cycle = ActiveCycle::default();
        cycle.finish();
        cycle.begin();
        cycle.record_tasks(2, 3);
        cycle.begin();
        cycle.record_tasks(5, 7);
        cycle.finish();
        cycle.finish();
        cycle.begin();
        cycle.record_tasks(11, 13);
        cycle.finish();

        let events = cycle_observations(runtime.id());
        drop(worker);
        seismograph::recorder(Configuration::default());
        assert_eq!(
            events,
            [
                (EventKind::WorkerCycleStarted, 0, 0),
                (EventKind::WorkerCycleFinished, 7, 10),
                (EventKind::WorkerCycleStarted, 0, 0),
                (EventKind::WorkerCycleFinished, 11, 13),
            ]
        );
    }

    #[cfg(not(miri))]
    fn cycle_observations(
        runtime_id: seismograph::recorder::runtime::RuntimeId,
    ) -> Vec<(seismograph::recorder::event::EventKind, u64, u64)> {
        use seismograph::recorder::event::EventKind;

        seismograph::recorder::current_thread_events()
            .unwrap()
            .into_iter()
            .filter_map(|event| {
                let payload = event.runtime()?;
                (payload.runtime_id == runtime_id
                    && matches!(
                        event.kind,
                        EventKind::WorkerCycleStarted
                            | EventKind::WorkerCycleFinished
                            | EventKind::WorkerParked
                            | EventKind::WorkerUnparked
                    ))
                .then_some((event.kind, payload.value_0, payload.value_1))
            })
            .collect()
    }

    #[cfg(not(miri))]
    #[test]
    fn monitoring_signal_shortcuts_keep_the_cycle_open_until_a_wait() {
        use seismograph::recorder::event::EventKind;
        use seismograph::recorder::{Configuration, Policy};

        let _monitoring = crate::runtime::monitoring::TEST_LOCK.lock().unwrap();
        seismograph::recorder(Configuration::default().runtime_tasks(Policy::enabled()));
        let runtime = seismograph_runtime::Runtime::builder("cycle-waits").build();
        let (wait_started, wait_entered) = mpsc::channel();
        let signal = Arc::new(Signal::with_wait_observer(wait_started));
        let worker = test_worker_with_monitoring(
            command_channel(),
            test_blocking_worker(),
            ClockControl::new().into(),
            Arc::clone(&signal),
            &runtime,
        );
        let mut cycle = ActiveCycle::default();
        cycle.begin();
        Signal::waker(&signal).wake_by_ref();
        worker.wait_for_signal(&mut cycle, None);
        worker.wait_for_signal(&mut cycle, Some(worker.cycle_clock.instant()));
        assert_eq!(cycle_observations(runtime.id()), [(EventKind::WorkerCycleStarted, 0, 0)]);

        let wake = Signal::waker(&signal);
        let notifier = thread::spawn(move || {
            if testing_aids::is_mutation_testing() {
                wait_entered.recv().unwrap();
            } else {
                wait_entered.recv_timeout(TEST_TIMEOUT).unwrap();
            }
            wake.wake();
        });
        worker.wait_for_signal(&mut cycle, None);
        notifier.join().unwrap();
        let events = cycle_observations(runtime.id());
        drop(worker);
        seismograph::recorder(Configuration::default());
        assert_eq!(
            events,
            [
                (EventKind::WorkerCycleStarted, 0, 0),
                (EventKind::WorkerCycleFinished, 0, 0),
                (EventKind::WorkerParked, 0, 0),
                (EventKind::WorkerUnparked, 0, 0),
            ]
        );
    }

    #[cfg(not(miri))]
    #[test]
    fn monitoring_cycles_finish_before_rewrap_and_shutdown() {
        use seismograph::recorder::event::EventKind;
        use seismograph::recorder::{Configuration, Policy};

        let _monitoring = crate::runtime::monitoring::TEST_LOCK.lock().unwrap();
        seismograph::recorder(Configuration::default().runtime_tasks(Policy::enabled()));
        let runtime = seismograph_runtime::Runtime::builder("cycle-exits").build();
        let (commands, receiver) = command_channel();
        let mut worker = test_worker_with_monitoring(
            (commands.clone(), receiver),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::new(Signal::default()),
            &runtime,
        );
        let mut cycle = ActiveCycle::default();
        worker.run_hooks_changed.set(true);
        assert!(matches!(worker.cycle(&mut cycle), super::Cycle::Rewrap));
        worker.run_hooks_changed.set(false);
        commands.system_sender().send(SystemCommand::Shutdown).unwrap();
        assert!(matches!(worker.cycle(&mut cycle), super::Cycle::Stopped));
        let events = cycle_observations(runtime.id());
        drop(worker);
        seismograph::recorder(Configuration::default());
        assert_eq!(
            events,
            [
                (EventKind::WorkerCycleStarted, 0, 0),
                (EventKind::WorkerCycleFinished, 0, 0),
                (EventKind::WorkerCycleStarted, 0, 0),
                (EventKind::WorkerCycleFinished, 0, 0),
            ]
        );
    }

    #[cfg(not(miri))]
    #[test]
    fn monitoring_driver_failure_finishes_the_cycle() {
        use seismograph::recorder::event::EventKind;
        use seismograph::recorder::{Configuration, Policy};

        #[derive(Clone)]
        struct FailedCycle;

        impl ThreadAware for FailedCycle {
            fn relocate(&mut self, _: Option<&Thread>, _: &Thread) {}
        }

        impl IoContext for FailedCycle {
            type ContextOptions = ();
            type Driver = Self;

            fn new((): ()) -> Self {
                Self
            }

            fn driver(&mut self, _: DriverOptions) -> Result<Self, DriverError> {
                Ok(self.clone())
            }
        }

        impl Driver for FailedCycle {
            fn waker(&self) -> Waker {
                Waker::noop().clone()
            }

            fn execute_cycle(&mut self, _: &mut Cycle) -> Result<(), DriverError> {
                Err(DriverError::from_message("cycle failure"))
            }

            fn shutdown(self) -> Result<(), DriverError> {
                Ok(())
            }
        }

        let _monitoring = crate::runtime::monitoring::TEST_LOCK.lock().unwrap();
        seismograph::recorder(Configuration::default().runtime_tasks(Policy::enabled()));
        let runtime = seismograph_runtime::Runtime::builder("cycle-driver-failure").build();
        let signal = Arc::new(Signal::default());
        let mut worker = test_worker_with_monitoring(
            command_channel(),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::clone(&signal),
            &runtime,
        );
        let _io = worker_context(&worker).io().context::<FailedCycle>(&());
        Signal::waker(&signal).wake_by_ref();
        assert!(matches!(worker.cycle(&mut ActiveCycle::default()), super::Cycle::Stopped));
        let events = cycle_observations(runtime.id());
        drop(worker);
        seismograph::recorder(Configuration::default());
        assert_eq!(
            events,
            [(EventKind::WorkerCycleStarted, 0, 0), (EventKind::WorkerCycleFinished, 0, 0)]
        );
    }

    #[cfg(not(miri))]
    #[test]
    fn monitoring_cycles_only_park_when_waiting() {
        use seismograph::recorder::event::EventKind;
        use seismograph::recorder::{Configuration, Policy};
        use seismograph_runtime::Runtime;

        #[derive(Clone)]
        struct ProbeContext {
            runtime_id: seismograph::recorder::runtime::RuntimeId,
            observed: Arc<std::sync::Mutex<Vec<Vec<EventKind>>>>,
        }

        impl ThreadAware for ProbeContext {
            fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
        }

        impl IoContext for ProbeContext {
            type ContextOptions = Self;
            type Driver = Self;

            fn new(options: Self) -> Self {
                options
            }

            fn driver(&mut self, _options: DriverOptions) -> Result<Self, DriverError> {
                Ok(self.clone())
            }
        }

        impl Driver for ProbeContext {
            fn waker(&self) -> Waker {
                Waker::noop().clone()
            }

            fn execute_cycle(&mut self, _cycle: &mut Cycle) -> Result<(), DriverError> {
                let bytes = seismograph::snapshot(seismograph::snapshot::SnapshotOptions::new()).unwrap();
                let events = seismograph::snapshot::decode(bytes.as_bytes())
                    .unwrap()
                    .events
                    .events
                    .into_iter()
                    .filter(|event| {
                        matches!(
                            event.kind,
                            EventKind::WorkerCycleStarted
                                | EventKind::WorkerCycleFinished
                                | EventKind::WorkerParked
                                | EventKind::WorkerUnparked
                        ) && event.runtime().is_some_and(|payload| payload.runtime_id == self.runtime_id)
                    })
                    .map(|event| event.kind)
                    .collect();
                self.observed.lock().unwrap().push(events);
                Ok(())
            }

            fn shutdown(self) -> Result<(), DriverError> {
                Ok(())
            }
        }

        let _monitoring = crate::runtime::monitoring::TEST_LOCK.lock().unwrap();
        seismograph::recorder(Configuration::default().runtime_tasks(Policy::enabled()));
        let runtime = Runtime::builder("cycle-observation").build();
        let (commands, command_rx) = command_channel();
        let mut worker = test_worker_with_monitoring(
            (commands.clone(), command_rx),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::new(Signal::default()),
            &runtime,
        );
        let polled = std::rc::Rc::new(std::cell::Cell::new(false));
        let completed = std::rc::Rc::clone(&polled);
        let identity = seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller());
        let tasks = worker.tasks.clone();
        crate::task::preparation::SpawnOptions::new(worker_context(&worker).dispatcher().monitoring(), identity, || {
            crate::task::preparation::SpawnOptions::context(0, None)
        })
        .register(
            worker_context(&worker).thread(),
            &worker.tasks,
            async move {
                assert_eq!(tasks.current(), Some(identity));
                completed.set(true);
            },
            DiscardCompletion,
        );
        seismograph::recorder::without_recording(|| {
            worker.prepare_cycle(&mut ActiveCycle::default());
        });
        assert!(polled.get());

        let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
        let _io = worker_context(&worker).io().context::<ProbeContext>(&ProbeContext {
            runtime_id: runtime.id(),
            observed: Arc::clone(&observed),
        });
        assert!(worker.execute_step().is_continue());
        for _ in 0..COMMANDS_PER_CYCLE {
            commands.spawn_sender().send(enqueue(test_factory(|_, _| {}))).unwrap();
        }
        assert!(worker.execute_step().is_continue());

        assert_eq!(
            *observed.lock().unwrap(),
            [
                vec![
                    EventKind::WorkerCycleStarted,
                    EventKind::WorkerCycleFinished,
                    EventKind::WorkerParked,
                ],
                vec![
                    EventKind::WorkerCycleStarted,
                    EventKind::WorkerCycleFinished,
                    EventKind::WorkerParked,
                    EventKind::WorkerUnparked,
                    EventKind::WorkerCycleStarted,
                ],
            ]
        );
        commands.system_sender().send(SystemCommand::Shutdown).unwrap();
        worker.run();
        seismograph::recorder(Configuration::default());
    }

    #[cfg(not(miri))]
    #[test]
    fn worker_without_primary_waits_for_timer_or_notification() {
        let (worker_ready, worker_setup) = mpsc::channel();
        let (step_done, step_completion) = mpsc::channel();
        let worker_thread = thread::spawn(move || {
            let (commands, command_rx) = command_channel();
            let signal = Arc::new(Signal::default());
            let mut worker = test_worker(
                (commands.clone(), command_rx),
                test_blocking_worker(),
                InactiveClock::new_isolated(),
                Arc::clone(&signal),
            );
            let clock = worker_context(&worker).clock().clone();
            let mut delay = Box::pin(clock.delay(Duration::from_mins(1)));
            assert!(delay.as_mut().poll(&mut std::task::Context::from_waker(Waker::noop())).is_pending());
            signal.wait(Duration::ZERO);
            worker_ready.send(Signal::waker(&signal)).unwrap();

            assert!(worker.execute_step().is_continue());
            step_done.send(()).unwrap();

            drop(delay);
            drop(clock);
            commands.system_sender().send(SystemCommand::Shutdown).unwrap();
            worker.run();
        });
        let worker_waker = worker_setup.recv_timeout(TEST_TIMEOUT).unwrap();

        assert_eq!(
            step_completion.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        worker_waker.wake_by_ref();
        step_completion.recv_timeout(TEST_TIMEOUT).unwrap();
        worker_thread.join().unwrap();
    }

    #[cfg(not(miri))]
    #[test]
    fn first_cross_thread_timer_interrupts_established_idle_wait() {
        struct TimerWake(mpsc::Sender<()>);

        impl Wake for TimerWake {
            fn wake(self: std::sync::Arc<Self>) {
                _ = self.0.send(());
            }
        }

        let (wait_entered, wait_entry) = mpsc::channel();
        let (worker_ready, worker_setup) = mpsc::channel();
        let worker_thread = thread::spawn(move || {
            let (commands, command_rx) = command_channel();
            let signal = Arc::new(Signal::with_wait_observer(wait_entered));
            let worker_waker = Signal::waker(&signal);
            let mut worker = test_worker(
                (commands.clone(), command_rx),
                test_blocking_worker(),
                InactiveClock::new_isolated(),
                signal,
            );
            let clock = worker_context(&worker).clock().clone();
            worker_ready.send((commands, worker_waker, clock)).unwrap();
            worker.run();
        });
        let (commands, worker_waker, clock) = worker_setup.recv_timeout(TEST_TIMEOUT).unwrap();
        wait_entry.recv_timeout(TEST_TIMEOUT).unwrap();
        let (timer_fired, timer_completion) = mpsc::channel();
        let timer_waker = Waker::from(std::sync::Arc::new(TimerWake(timer_fired)));
        let mut delay = Box::pin(clock.delay(Duration::from_millis(1)));

        assert!(delay.as_mut().poll(&mut std::task::Context::from_waker(&timer_waker)).is_pending());
        timer_completion.recv_timeout(TEST_TIMEOUT).unwrap();

        drop(delay);
        drop(clock);
        commands.system_sender().send(SystemCommand::Shutdown).unwrap();
        worker_waker.wake_by_ref();
        worker_thread.join().unwrap();
    }

    #[cfg(not(miri))]
    #[test]
    fn timer_callback_direct_submission_notifies_worker() {
        struct SpawnOnWake {
            scheduler: crate::task::Scheduler,
            invoked: Arc<AtomicBool>,
        }

        impl Wake for SpawnOnWake {
            fn wake(self: std::sync::Arc<Self>) {
                let invoked = Arc::clone(&self.invoked);
                drop(self.scheduler.spawn(move |_| async move {
                    invoked.store(true, Ordering::Release);
                }));
            }
        }

        let control = ClockControl::new();
        let (commands, command_rx) = command_channel();
        let signal = Arc::new(Signal::default());
        let mut worker = test_worker(
            (commands, command_rx),
            test_blocking_worker(),
            control.clone().into(),
            Arc::clone(&signal),
        );
        let clock = worker_context(&worker).clock().clone();
        let invoked = Arc::new(AtomicBool::new(false));
        let callback_waker = Waker::from(std::sync::Arc::new(SpawnOnWake {
            scheduler: worker_context(&worker).scheduler().clone(),
            invoked: Arc::clone(&invoked),
        }));
        let mut delay = Box::pin(clock.delay(Duration::from_secs(1)));
        assert!(
            delay
                .as_mut()
                .poll(&mut std::task::Context::from_waker(&callback_waker))
                .is_pending()
        );
        while signal.take_notification() {}

        control.advance(Duration::from_secs(1));

        assert!(signal.is_notified());
        assert!(worker.execute_step().is_continue());
        assert!(invoked.load(Ordering::Acquire));
    }

    #[cfg(not(miri))]
    #[test]
    fn generated_command_sequences_preserve_progress_and_close_admission() {
        bolero::check!().for_each(|input: &[u8]| {
            let mut scenario = GeneratedWorkerScenario::new();
            for operation in input.iter().copied().take(GeneratedWorkerScenario::MAX_OPERATIONS) {
                scenario.apply(operation);
            }
            scenario.finish();
        });
    }

    #[test]
    fn a_never_empty_command_queue_allows_registered_tasks_and_timers_to_progress() {
        let (commands, command_rx) = command_channel();
        let (proceed, progress) = Event::boxed();
        let control = ClockControl::new();
        let task_done = Arc::new(AtomicBool::new(false));
        let timer_done = Arc::new(AtomicBool::new(false));
        let processed = Arc::new(AtomicUsize::new(0));
        let task_observer = Arc::clone(&task_done);
        let timer_observer = Arc::clone(&timer_done);
        let shutdown = commands.clone();

        let mut worker = test_worker(
            (commands.clone(), command_rx),
            test_blocking_worker(),
            control.clone().into(),
            Arc::new(Signal::default()),
        );
        worker.tasks.add_test(async move {
            progress.await.unwrap();
            task_observer.store(true, Ordering::Relaxed);
        });
        let clock = worker_context(&worker).clock().clone();
        worker.tasks.add_test(async move {
            clock.delay(Duration::from_secs(1)).await;
            timer_observer.store(true, Ordering::Relaxed);
            shutdown.system_sender().send(SystemCommand::Shutdown).unwrap();
        });
        _ = worker_executor_mut(&mut worker).execute_cycle();
        assert!(!task_done.load(Ordering::Relaxed));
        assert!(!timer_done.load(Ordering::Relaxed));

        commands
            .spawn_sender()
            .send(replenishing_command(commands.clone(), Arc::clone(&processed)))
            .unwrap();
        proceed.send(());
        control.advance(Duration::from_secs(1));
        worker.run();

        assert!(task_done.load(Ordering::Relaxed));
        assert!(timer_done.load(Ordering::Relaxed));
        assert!((COMMANDS_PER_CYCLE..=2 * COMMANDS_PER_CYCLE + 1).contains(&processed.load(Ordering::Relaxed)));
    }

    #[test]
    fn same_worker_child_progresses_without_a_redundant_worker_notification() {
        let (commands, command_rx) = command_channel();
        let signal = Arc::new(Signal::default());
        let mut worker = test_worker(
            (commands, command_rx),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::clone(&signal),
        );
        let child_ran = Arc::new(AtomicBool::new(false));
        let child_observer = Arc::clone(&child_ran);
        let scheduler = worker_context(&worker).scheduler().clone();
        worker.tasks.add_test(async move {
            drop(scheduler.spawn(move |_| async move {
                child_observer.store(true, Ordering::Relaxed);
            }));
        });

        assert!(worker.execute_step().is_continue());
        assert!(!signal.is_notified());
        assert!(!child_ran.load(Ordering::Relaxed));

        Signal::waker(&signal).wake_by_ref();
        assert!(worker.execute_step().is_continue());
        assert!(child_ran.load(Ordering::Relaxed));
    }

    #[test]
    fn a_full_command_batch_skips_waiting_for_the_worker_signal() {
        let (commands, command_rx) = command_channel();
        let signal = Arc::new(Signal::default());

        let mut worker = test_worker(
            (commands.clone(), command_rx),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::clone(&signal),
        );
        Signal::waker(&signal).wake_by_ref();
        assert!(worker.execute_step().is_continue());

        Signal::waker(&signal).wake_by_ref();
        assert!(signal.is_notified());
        assert!(worker.execute_step().is_continue());
        assert!(!signal.is_notified());

        for _ in 0..COMMANDS_PER_CYCLE {
            commands.spawn_sender().send(enqueue(test_factory(|_, _| {}))).unwrap();
        }
        Signal::waker(&signal).wake_by_ref();
        assert!(signal.is_notified());
        assert!(worker.execute_step().is_continue());
        assert!(signal.is_notified());

        commands.system_sender().send(SystemCommand::Shutdown).unwrap();
        worker.run();
    }

    #[test]
    fn a_full_command_batch_gives_the_primary_driver_no_wait_budget_and_skips_signal_wait() {
        let (commands, command_rx) = command_channel();
        let signal = Arc::new(Signal::default());
        let mut worker = test_worker(
            (commands.clone(), command_rx),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::clone(&signal),
        );
        let waits = Arc::new(std::sync::Mutex::new(Vec::new()));
        let _context = worker_context(&worker).io().context::<WaitRecordingContext>(&Arc::clone(&waits));
        assert!(matches!(
            worker.prepare_cycle(&mut ActiveCycle::default()),
            CycleAction::WaitForIo(None)
        ));

        for _ in 0..=COMMANDS_PER_CYCLE {
            commands.spawn_sender().send(enqueue(test_factory(|_, _| {}))).unwrap();
        }
        Signal::waker(&signal).wake_by_ref();
        assert!(signal.is_notified());

        assert!(worker.execute_step().is_continue());
        assert_eq!(*waits.lock().unwrap(), vec![Duration::ZERO]);
        assert!(signal.is_notified());
        assert!(!worker.state.as_ref().unwrap().commands.spawn_receiver().is_empty());

        _ = worker.prepare_cycle(&mut ActiveCycle::default());
        assert!(worker.state.as_ref().unwrap().commands.spawn_receiver().is_empty());

        commands.system_sender().send(SystemCommand::Shutdown).unwrap();
        worker.run();
    }

    #[cfg(not(miri))]
    #[test]
    fn final_timer_panic_occurs_after_executor_drop() {
        struct PanicWake;

        impl Wake for PanicWake {
            fn wake(self: std::sync::Arc<Self>) {
                panic!("final timer callback");
            }
        }

        let (commands, command_rx) = command_channel();
        let mut worker = test_worker(
            (commands.clone(), command_rx),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::new(Signal::default()),
        );
        let clock = worker_context(&worker).clock().clone();
        let mut timer = clock.delay(Duration::from_millis(1));
        let waker = Waker::from(Arc::into_std_arc(Arc::new(PanicWake)));
        assert!(Pin::new(&mut timer).poll(&mut std::task::Context::from_waker(&waker)).is_pending());
        // Forgetting a timer is legal and avoids a second panic from the poisoned timer lock.
        std::mem::forget(timer);
        thread::sleep(Duration::from_millis(2));
        commands.system_sender().send(SystemCommand::Shutdown).unwrap();

        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker.run()));
        assert_eq!(*outcome.unwrap_err().downcast::<&str>().unwrap(), "final timer callback");
    }

    #[test]
    fn remote_factory_nested_tasks_complete_before_worker_shutdown() {
        let (commands, command_rx) = command_channel();
        let signal = Arc::new(Signal::default());
        let blocking_worker = test_blocking_worker();
        let mut worker = test_worker(
            (commands.clone(), command_rx),
            (Arc::clone(&blocking_worker.0), blocking_worker.1.clone()),
            ClockControl::new().into(),
            Arc::clone(&signal),
        );
        let completed = Arc::new(AtomicBool::new(false));
        let completion = Arc::clone(&completed);
        let (inner_completed_tx, inner_completed_rx) = Event::boxed();
        commands
            .spawn_sender()
            .send(enqueue(test_factory(move |_: Context, tasks: &TaskSet| {
                tasks.add_test(async move {
                    inner_completed_tx.send(());
                });
                tasks.add_test(async move {
                    inner_completed_rx.await.unwrap();
                    completion.store(true, Ordering::Relaxed);
                });
            })))
            .unwrap();

        for _ in 0..3 {
            Signal::waker(&signal).wake_by_ref();
            assert!(worker.execute_step().is_continue());
            if completed.load(Ordering::Relaxed) {
                break;
            }
        }
        assert!(completed.load(Ordering::Relaxed));
        commands.system_sender().send(SystemCommand::Shutdown).unwrap();
        assert!(worker.execute_step().is_break());
        assert!(blocking_worker.0.is_shutting_down());
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests cover threaded orchestration; controlled nested-task shutdown retains Miri coverage"
    )]
    fn smoke_test() {
        async_test(async || {
            // Run worker, execute one remote task which awaits a nested task, then shut down.
            let (commands, command_rx) = command_channel();
            let worker_commands = commands.clone();
            let signal = Arc::new(Signal::default());
            let worker_signal = Arc::clone(&signal);

            let async_worker_thread = thread::spawn(move || {
                let blocking_worker = test_blocking_worker();

                let mut worker = test_worker(
                    (worker_commands, command_rx),
                    (Arc::clone(&blocking_worker.0), blocking_worker.1.clone()),
                    ClockControl::new().into(),
                    worker_signal,
                );
                worker.run();

                assert!(blocking_worker.0.is_shutting_down());
            });

            // Signals that the task waiting on the nested task has completed.
            let (outer_completed_tx, outer_completed_rx) = Event::boxed();

            // Signals that the nested task has completed.
            let (inner_completed_tx, inner_completed_rx) = Event::boxed();

            commands
                .spawn_sender()
                .send(enqueue(test_factory({
                    move |_: Context, tasks: &TaskSet| {
                        tasks.add_test(async move {
                            inner_completed_tx.send(());
                        });
                        tasks.add_test(async move {
                            inner_completed_rx.await.unwrap();
                            outer_completed_tx.send(());
                        });
                    }
                })))
                .unwrap();
            Signal::waker(&signal).wake_by_ref();

            // Wait for the command to complete.
            outer_completed_rx.await.unwrap();

            // Shut down after the test body completes.
            commands.system_sender().send(SystemCommand::Shutdown).unwrap();
            Signal::waker(&signal).wake_by_ref();

            // Join the worker so this test reports shutdown errors.
            async_worker_thread.join().unwrap();
        });
    }

    #[test]
    fn worker_setup_can_register_new_tasks() {
        let (initial_completed_tx, initial_completed_rx) = Event::boxed();
        let (spawned_completed_tx, spawned_completed_rx) = Event::boxed();
        let (commands, command_rx) = command_channel();
        let signal = Arc::new(Signal::default());
        let mut worker = test_worker(
            (commands.clone(), command_rx),
            test_blocking_worker(),
            ClockControl::new().into(),
            Arc::clone(&signal),
        );
        worker.tasks.add_test(async move { initial_completed_tx.send(()) });
        commands
            .spawn_sender()
            .send(enqueue(test_factory(move |_: Context, tasks: &TaskSet| {
                tasks.add_test(async move {
                    spawned_completed_tx.send(());
                });
            })))
            .unwrap();
        for _ in 0..3 {
            Signal::waker(&signal).wake_by_ref();
            assert!(worker.execute_step().is_continue());
        }
        spawned_completed_rx.into_value().unwrap();
        initial_completed_rx.into_value().unwrap();

        commands.system_sender().send(SystemCommand::Shutdown).unwrap();
        assert!(worker.execute_step().is_break());
    }

    #[test]
    fn task_after_shutdown_is_ignored() {
        // The asynchronous submission path can enqueue a new-task command after
        // shutdown starts.
        //
        // The worker drops these tasks so their remote join handles report
        // shutdown and release all task resources.

        let (commands, command_rx) = command_channel();
        let worker_commands = commands.clone();
        let signal = Arc::new(Signal::default());
        let worker_signal = Arc::clone(&signal);

        let async_worker_thread = thread::spawn(move || {
            let mut worker = test_worker(
                (worker_commands, command_rx),
                test_blocking_worker(),
                InactiveClock::new_isolated(),
                worker_signal,
            );
            worker.run();
        });

        commands.system_sender().send(SystemCommand::Shutdown).unwrap();
        Signal::waker(&signal).wake_by_ref();

        let (completed_tx, completed_rx) = Event::boxed();

        // The channel can already be closed because the worker is shutting down.
        let _ = commands
            .spawn_sender()
            .send(enqueue(test_factory(move |_: Context, tasks: &TaskSet| {
                tasks.add_test(async move {
                    completed_tx.send(14);
                });
            })));

        // This waits for the worker to shut down.
        async_worker_thread.join().unwrap();

        let completed_result = completed_rx.into_value();
        assert!(matches!(completed_result, Err(IntoValueError::Disconnected)));
    }

    #[test]
    fn shutdown_command_cancels_registered_tasks_before_polling() {
        let (commands, command_rx) = command_channel();
        let invoked = Arc::new(AtomicBool::new(false));
        let invoked_by_task = Arc::clone(&invoked);

        let mut worker = test_worker(
            (commands.clone(), command_rx),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::new(Signal::default()),
        );

        worker.tasks.add_test(async move {
            invoked_by_task.store(true, Ordering::Relaxed);
        });
        commands.system_sender().send(SystemCommand::Shutdown).unwrap();

        worker.run();

        assert!(!invoked.load(Ordering::Relaxed));
    }

    #[test]
    fn same_worker_stop_skips_a_later_initialized_task() {
        let (commands, command_rx) = command_channel();
        let mut worker = test_worker(
            (commands, command_rx),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::new(Signal::default()),
        );
        let control = worker_context(&worker).control().clone();
        let invoked = Arc::new(AtomicBool::new(false));
        let invoked_by_task = Arc::clone(&invoked);
        worker.tasks.add_test(async move {
            control.shutdown();
        });
        worker.tasks.add_test(async move {
            invoked_by_task.store(true, Ordering::Release);
        });
        let executor = worker_executor_mut(&mut worker);

        assert!(matches!(executor.execute_cycle(), CycleOutcome::Shutdown { .. }));
        assert!(!invoked.load(Ordering::Acquire));
    }

    #[test]
    fn repeated_shutdown_cleanup_is_idempotent() {
        let (commands, command_rx) = command_channel();
        let mut worker = test_worker(
            (commands, command_rx),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::new(Signal::default()),
        );

        worker.begin_shutdown();
        worker.begin_shutdown();
    }

    #[test]
    fn published_shutdown_discards_queued_io_access_without_invoking_it() {
        struct DropSignal(mpsc::Sender<()>);

        impl Drop for DropSignal {
            fn drop(&mut self) {
                _ = self.0.send(());
            }
        }

        let (commands, command_rx) = command_channel();
        let mut worker = test_worker(
            (commands.clone(), command_rx),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::new(Signal::default()),
        );
        let invoked = Arc::new(AtomicBool::new(false));
        let (dropped_tx, dropped_rx) = mpsc::channel();
        let drop_signal = DropSignal(dropped_tx);
        commands
            .system_sender()
            .send(SystemCommand::AccessIo {
                access: QueuedIoAccess::new(Box::new({
                    let invoked = Arc::clone(&invoked);
                    move |_| {
                        let _ = &drop_signal;
                        invoked.store(true, Ordering::Release);
                    }
                })),
            })
            .unwrap();
        worker.shutdown.begin(ShutdownCause::default());

        worker.run();

        dropped_rx.recv_timeout(TEST_TIMEOUT).unwrap();
        assert!(!invoked.load(Ordering::Acquire));
    }

    #[test]
    fn shutdown_published_during_final_batch_registration_cancels_before_polling() {
        let (commands, command_rx) = command_channel();
        let invoked = Arc::new(AtomicUsize::new(0));
        let mut worker = test_worker(
            (commands.clone(), command_rx),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::new(Signal::default()),
        );
        let shutdown = worker.shutdown.clone();

        for index in 0..COMMANDS_PER_CYCLE {
            let invoked = Arc::clone(&invoked);
            let shutdown = shutdown.clone();
            commands
                .spawn_sender()
                .send(enqueue(test_factory(move |_, tasks| {
                    if index + 1 == COMMANDS_PER_CYCLE {
                        shutdown.begin(ShutdownCause::default());
                    }
                    tasks.add_test(async move {
                        invoked.fetch_add(1, Ordering::Relaxed);
                    });
                })))
                .unwrap();
        }

        worker.run();

        assert_eq!(invoked.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn shutdown_published_during_registration_skips_later_user_factories() {
        let (commands, command_rx) = command_channel();
        let mut worker = test_worker(
            (commands.clone(), command_rx),
            test_blocking_worker(),
            InactiveClock::new_isolated(),
            Arc::new(Signal::default()),
        );
        let shutdown = worker.shutdown.clone();
        commands
            .spawn_sender()
            .send(enqueue(test_factory(move |_, _| {
                shutdown.begin(ShutdownCause::default());
            })))
            .unwrap();
        let invoked = Arc::new(AtomicBool::new(false));
        let dispatcher = worker_context(&worker).dispatcher();
        let endpoint = dispatcher.worker(worker_context(&worker).thread().id()).unwrap();
        let join = dispatcher.spawn_on_worker(
            &endpoint,
            {
                let invoked = Arc::clone(&invoked);
                move |_| {
                    invoked.store(true, Ordering::Relaxed);
                    std::future::ready(())
                }
            },
            seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()),
        );

        assert!(worker.execute_step().is_break());

        assert!(!invoked.load(Ordering::Relaxed));
        let mut join = std::pin::pin!(join);
        let std::task::Poll::Ready(Err(error)) = join.as_mut().poll(&mut std::task::Context::from_waker(Waker::noop())) else {
            panic!("task registered during shutdown must be cancelled");
        };
        assert!(error.is_shutdown());
    }

    #[test]
    fn dropping_worker_without_run_cleans_up_safely() {
        let commands = command_channel();
        let blocking_worker = test_blocking_worker();
        let worker = test_worker(
            commands,
            (Arc::clone(&blocking_worker.0), blocking_worker.1.clone()),
            InactiveClock::new_isolated(),
            Arc::new(Signal::default()),
        );
        let executor_shutdown = worker_executor(&worker).shutdown();
        assert!(LocalWorker::try_with_driver_host(|_| ()).is_some());

        drop(worker);

        let scheduler_cleared = LocalWorker::with_scheduler(|scheduler| scheduler.is_none());
        let driver_host_cleared = LocalWorker::try_with_driver_host(|_| ()).is_none();
        if !scheduler_cleared {
            LocalWorker::clear_scheduler();
        }
        if !driver_host_cleared {
            drop(RuntimeDriverHost::uninstall());
        }
        assert!(scheduler_cleared);
        assert!(driver_host_cleared);
        assert!(executor_shutdown.is_triggered());
        assert!(blocking_worker.0.is_shutting_down());
    }

    #[test]
    fn explicit_executor_shutdown_completes_worker_shutdown() {
        let (commands, command_rx) = command_channel();
        let blocking_worker = test_blocking_worker();
        let signal = Arc::new(Signal::default());
        let mut worker = test_worker(
            (commands.clone(), command_rx),
            (Arc::clone(&blocking_worker.0), blocking_worker.1.clone()),
            InactiveClock::new_isolated(),
            Arc::clone(&signal),
        );
        Signal::waker(&signal).wake_by_ref();
        assert!(worker.execute_step().is_continue());
        worker_executor(&worker).shutdown().trigger(ShutdownCause::default());

        let outcome = worker.execute_step();

        assert!(outcome.is_break());
        assert!(worker_is_shutdown(&worker));
        assert!(blocking_worker.0.is_shutting_down());
        assert!(worker.process_system_commands().is_none());
        assert_eq!(worker.process_spawn_commands(), BatchProgress::Drained);
        drop(commands);
    }
}
