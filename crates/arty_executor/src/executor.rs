// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::OnceCell;
use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::task;
use std::thread::ThreadId;

use nm::{Event, Magnitude, MetricsPusher, Push};
use tick::{SimpleClock, Stopwatch};

#[cfg(test)]
use crate::TaskIdentity;
use crate::{CycleOutcome, ExecutorBuilder, ExecutorShared, Shutdown, ShutdownCause, TaskHandle, TaskList, TaskSet, executor_context};

/// An async task executor that runs on one thread.
///
/// The executor polls tasks and processes wake notifications so that ready tasks
/// can make progress.
///
/// The executor does not create or manage threads. The caller selects the owner
/// thread and decides what other work runs on that thread. The Arty Runtime uses
/// this executor with I/O and other per-thread services.
///
/// Only one executor can be alive on a thread. Dropping it releases the thread
/// registration, so the caller can create a replacement.
///
/// # Reentrancy and mutability
///
/// Owner operations need exclusive access to the executor. A future can submit
/// tasks through a [`TaskSet`]. The task set does not hold an internal exclusive
/// borrow while it calls external code.
///
/// Some methods do not support reentrant calls. Each method documents its
/// reentrancy requirements.
///
/// # Integration
///
/// The runtime owns and operates the executor. It can give a [`TaskSet`] from
/// [`tasks()`][Self::tasks] to user code. User code can then register tasks,
/// including from a future that runs on the same executor.
///
/// The runtime calls [`execute_cycle()`][Self::execute_cycle] from its main event
/// loop. The returned [`CycleOutcome`] indicates when another cycle is useful.
///
/// The owner can start shutdown at any time. Shutdown cancels active tasks and
/// drops their futures. A later submission through a remaining [`TaskSet`]
/// reports cancellation to its completion target.
///
/// # Shutdown process
///
/// Use this sequence for graceful shutdown:
///
/// 1. Call [`shutdown()`][Self::shutdown] and trigger the returned handle.
/// 2. Keep calling [`execute_cycle()`][Self::execute_cycle] until it returns [`CycleOutcome::Shutdown`].
/// 3. Drop the executor when convenient.
///
/// You can also drop the executor without this sequence. The drop operation
/// cancels remaining tasks before it returns. Retained task wakers keep empty
/// task allocations alive, but the wakers do nothing.
///
/// # Process termination
///
/// The executor contains task panics. [`ExecutorBuilder::panic_policy`] selects
/// whether a task panic starts shutdown.
#[derive(Debug)]
pub struct Executor {
    shared: ExecutorShared,
    active: VecDeque<TaskHandle>,
    pending: TaskList,
    stopwatch: Stopwatch,
}

trait PollMode: Copy {
    fn poll(self, task: std::pin::Pin<&dyn crate::TypeErasedTask>, shared: &ExecutorShared) -> task::Poll<()>;

    fn cycle_started(self, shared: &ExecutorShared);

    fn cycle_finished(self, shared: &ExecutorShared, new_tasks: usize, woken_tasks: usize);
}

#[derive(Clone, Copy)]
struct SilentPoll;

impl PollMode for SilentPoll {
    fn poll(self, task: std::pin::Pin<&dyn crate::TypeErasedTask>, shared: &ExecutorShared) -> task::Poll<()> {
        task.poll(shared)
    }

    fn cycle_started(self, _: &ExecutorShared) {}

    fn cycle_finished(self, _: &ExecutorShared, _: usize, _: usize) {}
}

#[derive(Clone, Copy)]
struct RecordedPoll;

impl PollMode for RecordedPoll {
    fn poll(self, task: std::pin::Pin<&dyn crate::TypeErasedTask>, shared: &ExecutorShared) -> task::Poll<()> {
        task.poll_recorded(shared)
    }

    fn cycle_started(self, shared: &ExecutorShared) {
        shared
            .monitoring()
            .expect("execute_cycle selects RecordedPoll only when monitoring is present")
            .cycle_started(seismograph_runtime::CycleProperties::new());
    }

    fn cycle_finished(self, shared: &ExecutorShared, new_tasks: usize, woken_tasks: usize) {
        shared
            .monitoring()
            .expect("execute_cycle selects RecordedPoll only when monitoring is present")
            .cycle_finished(
                seismograph_runtime::CycleProperties::new()
                    .new_tasks(new_tasks)
                    .woken_tasks(woken_tasks),
            );
    }
}

impl Executor {
    /// Starts building a new instance of [`Executor`].
    // #[gamma::skip(fn_value.default, reason = "ExecutorBuilder::default calls ExecutorBuilder::new")]
    pub fn builder() -> ExecutorBuilder {
        ExecutorBuilder::new()
    }

    #[must_use]
    pub(crate) fn new(
        owner_waker: task::Waker,
        thread_id: ThreadId,
        panic_policy: crate::PanicPolicy,
        monitoring: Option<seismograph_runtime::Runtime>,
    ) -> Self {
        let shared = ExecutorShared::new_with_monitoring(owner_waker, thread_id, panic_policy, monitoring);
        let stopwatch = Stopwatch::new_coarse(SimpleClock::new_system());
        // Register before creating an executor because its Drop unregisters this thread.
        executor_context::register(thread_id);
        Self {
            shared,
            active: VecDeque::new(),
            pending: TaskList::default(),
            stopwatch,
        }
    }

    /// Returns a handle that can register tasks with this executor.
    #[must_use]
    pub fn tasks(&self) -> TaskSet {
        TaskSet::new(&self.shared)
    }

    /// Returns a handle that can request executor shutdown.
    #[must_use]
    pub fn shutdown(&self) -> Shutdown {
        self.shared.shutdown().clone()
    }

    /// Returns whether the executor still owns any registered tasks.
    ///
    /// Completed tasks stop counting during the cycle that observes their completion. Retained
    /// wakers do not count as tasks and can remain alive after this returns `false`.
    #[must_use]
    pub fn has_tasks(&self) -> bool {
        self.shared.has_tasks()
    }

    /// Executes one processing cycle to progress registered tasks.
    ///
    /// More work can remain after the cycle. The return value indicates whether
    /// the executor can do more work now.
    ///
    /// Only the owner can call this method with exclusive access. Do not call it
    /// reentrantly.
    ///
    /// # Panics
    ///
    /// Panics if called reentrantly, such as from external code that
    /// `execute_cycle()` calls.
    ///
    /// A panic from a cleanup or notification hook can also propagate. Do not
    /// continue to use the executor after such a panic.
    #[must_use]
    pub fn execute_cycle(&mut self) -> CycleOutcome {
        if self.shared.monitoring().is_some_and(seismograph_runtime::Runtime::is_recording) {
            self.execute_cycle_with(RecordedPoll)
        } else {
            self.execute_cycle_with(SilentPoll)
        }
    }

    fn execute_cycle_with(&mut self, mode: impl PollMode) -> CycleOutcome {
        let _cycle = executor_context::enter_cycle(self.shared.wake().thread_id());
        self.start_cycle();
        let record_cycle = self.has_work_to_do();
        if record_cycle {
            mode.cycle_started(&self.shared);
        }
        let new_tasks = self.accept_new_tasks();
        let woken_tasks = self.activate_awakened_tasks();
        self.poll_active_tasks(mode);
        self.cancel_if_shutting_down();
        let outcome = self.cycle_outcome();
        self.finish_cycle();
        if record_cycle {
            mode.cycle_finished(&self.shared, new_tasks, woken_tasks);
        }
        outcome
    }

    fn start_cycle(&mut self) {
        if self.stopwatch.is_running() {
            EXECUTOR_METRICS.with(|metrics| {
                metrics.event(&CYCLE_GAP_MILLIS).observe_millis(self.stopwatch.elapsed());
            });
        }
        self.stopwatch.restart();
    }

    fn finish_cycle(&mut self) {
        EXECUTOR_METRICS.with(|metrics| {
            metrics.event(&CYCLE_DURATION_MILLIS).observe_millis(self.stopwatch.elapsed());
        });
        self.stopwatch.restart();
        EXECUTOR_METRICS.with(ExecutorMetrics::push);
    }

    fn accept_new_tasks(&mut self) -> usize {
        let accepted = self.shared.accept_new_tasks(&mut self.active);
        if let Some(accepted) = NonZeroUsize::new(accepted) {
            EXECUTOR_METRICS.with(|metrics| metrics.event(&TASKS_ACCEPTED).observe(accepted.get()));
        }
        accepted
    }

    fn cancel_if_shutting_down(&mut self) {
        if self.shared.shutdown().is_triggered() {
            let cause = self.shared.shutdown().cause();
            let aborted_count = self.prepare_task_abort();
            self.abort_prepared_tasks(aborted_count, true, &cause);
        }
    }

    fn cycle_outcome(&self) -> CycleOutcome {
        if self.evaluate_shutdown_completion() {
            CycleOutcome::Shutdown(self.shared.shutdown().cause())
        } else if self.has_work_to_do() {
            EXECUTOR_METRICS.with(|metrics| metrics.event(&CYCLE_OUTCOME_CONTINUE).observe_once());
            CycleOutcome::Continue
        } else {
            EXECUTOR_METRICS.with(|metrics| metrics.event(&CYCLE_OUTCOME_SUSPEND).observe_once());
            CycleOutcome::Suspend
        }
    }

    fn activate_awakened_tasks(&mut self) -> usize {
        self.shared.drain_remote_wakes();

        let first_awakened = self.active.len();
        executor_context::append_wakes(self.shared.wake().thread_id(), &mut self.active);
        for task_handle in self.active.range(first_awakened..) {
            // SAFETY: Retirement removes queued notifications before releasing their live tasks.
            unsafe { task_handle.as_task() }.clear_queued_notification();
            EXECUTOR_METRICS.with(|metrics| metrics.event(&TASKS_ACTIVATED_VIA_AWAKENED_SET).observe_once());
        }
        self.active.len().saturating_sub(first_awakened)
    }

    fn poll_active_tasks(&mut self, mode: impl PollMode) {
        let mut completed_count: usize = 0;
        let mut pending_count: usize = 0;

        // Keep the scheduling owner queued until polling and context restoration both return.
        // Otherwise an unwind can leave a remote waker that owns a live non-Send payload.
        while let Some(task_handle) = self.active.front() {
            // SAFETY: The runnable owner keeps the pinned task alive. Only this executor polls
            // and retires its payload on the task's owner thread.
            let task = unsafe { task_handle.as_task() };
            let pointer = task_handle.as_ptr();
            let linked = task.links().linked.get();

            if self.shared.shutdown().is_triggered() {
                task.abort(self.shared.shutdown().cause(), &self.shared);
                self.shared.decrement_task_count(1);
                // SAFETY: The active owner keeps `pointer` live. A linked active task belongs to
                // this executor's pending list, and this code runs on the task owner thread.
                drop(unsafe { self.pending.remove(pointer) });
                completed_count = completed_count.saturating_add(1);
                self.active.pop_front();
                continue;
            }

            let outcome = mode.poll(task, &self.shared);
            let task_handle = self.active.pop_front().expect("the task remains active until its poll returns");
            match outcome {
                task::Poll::Ready(()) => {
                    // #[gamma::skip(cond.always_true, reason = "TaskList::remove returns None without modifying the list when the task is not linked.")]
                    if linked {
                        // SAFETY: `linked` was read from the live active task, whose list ownership
                        // belongs to this executor and is accessed on the task owner thread.
                        drop(unsafe { self.pending.remove(pointer) });
                    }
                    self.shared.decrement_task_count(1);
                    completed_count = completed_count.saturating_add(1);
                }
                task::Poll::Pending => {
                    pending_count = pending_count.saturating_add(1);
                    if linked {
                        drop(task_handle);
                    } else {
                        self.pending.insert(task_handle);
                    }
                }
            }
        }

        // #[gamma::skip(call_result.default, reason = "The metrics function returns unit and default_after still executes it.")]
        record_poll_metrics(pending_count, completed_count);
    }

    /// Returns whether an immediate cycle can do useful work.
    #[must_use]
    fn has_work_to_do(&self) -> bool {
        debug_assert!(self.active.is_empty(), "active tasks are drained before deciding the next cycle");
        self.shared.has_new_tasks() || executor_context::has_wakes(self.shared.wake().thread_id()) || self.shared.wake().has_remote_wakes()
    }

    fn prepare_task_abort(&mut self) -> usize {
        self.shared.close_remote_wakes();
        executor_context::clear_wakes(self.shared.wake().thread_id());
        for task_handle in &self.active {
            // SAFETY: Each active owner keeps its task live. Any linked task belongs to this
            // executor's pending list, and shutdown preparation runs on the owner thread.
            drop(unsafe { self.pending.remove(task_handle.as_ptr()) });
        }
        self.shared.drain_new_tasks(&mut self.active);
        while let Some(task_handle) = self.pending.pop_front() {
            self.active.push_back(task_handle);
        }
        let aborted_count = self.active.len();
        self.shared.decrement_task_count(aborted_count);
        match EXECUTOR_METRICS.try_with(|metrics| {
            metrics.event(&TASKS_ABORTED_ON_SHUTDOWN).batch(aborted_count).observe_once();
        }) {
            Ok(()) => {}
            Err(_access_error) => {
                // Metrics TLS can already be destroyed when an executor itself lives in TLS.
            }
        }

        aborted_count
    }

    fn abort_prepared_tasks(&mut self, aborted_count: usize, record_drop_metric: bool, cause: &ShutdownCause) {
        while let Some(task_handle) = self.active.pop_front() {
            // SAFETY: The cancellation batch owns each pinned task on its owner thread.
            unsafe { task_handle.as_task() }.abort(cause.clone(), &self.shared);
        }
        if record_drop_metric && let Some(aborted_count) = NonZeroUsize::new(aborted_count) {
            EXECUTOR_METRICS.with(|metrics| metrics.event(&TASKS_DROPPED).observe(aborted_count.get()));
        }
    }

    #[must_use]
    fn evaluate_shutdown_completion(&self) -> bool {
        debug_assert!(!self.shared.shutdown().is_triggered() || (self.active.is_empty() && self.pending.is_empty()));
        self.shared.shutdown_complete()
    }

    fn finish_drop(&mut self, panicking: bool) {
        if panicking {
            // Retire remaining payloads on their owner if cancellation unwinds.
            let cause = self.shared.shutdown().cause();
            let aborted_count = self.prepare_task_abort();
            self.abort_prepared_tasks(aborted_count, false, &cause);
        }
        executor_context::unregister(self.shared.wake().thread_id());
    }
}

impl Drop for Executor {
    fn drop(&mut self) {
        struct FinishDrop<'a>(&'a mut Executor);

        impl Drop for FinishDrop<'_> {
            #[cfg_attr(coverage_nightly, coverage(off))] // A second panic during unwinding aborts before a test can observe this safety fallback.
            fn drop(&mut self) {
                self.0.finish_drop(std::thread::panicking());
            }
        }

        _ = self.shared.shutdown().publish(ShutdownCause::default());
        let cause = self.shared.shutdown().cause();
        let guard = FinishDrop(self);
        let aborted_count = guard.0.prepare_task_abort();
        guard.0.abort_prepared_tasks(aborted_count, false, &cause);
        // #[gamma::skip(cond.negate, result.is_err_to_is_ok, reason = "The branch body is empty; either predicate still executes the same try_with call.")]
        if EXECUTOR_METRICS.try_with(ExecutorMetrics::push).is_err() {
            // Executor cleanup must remain safe after destruction of metrics TLS.
        }
        debug_assert!(guard.0.shared.shutdown_complete());
    }
}

fn record_poll_metrics(pending_count: usize, completed_count: usize) {
    if pending_count != 0 {
        EXECUTOR_METRICS.with(|metrics| metrics.event(&TASKS_INACTIVATED).observe(pending_count));
    }
    if completed_count != 0 {
        EXECUTOR_METRICS.with(|metrics| {
            metrics.event(&TASKS_COMPLETED).observe(completed_count);
            metrics.event(&TASKS_DROPPED).observe(completed_count);
        });
    }
}

const MILLIS_BUCKETS: &[Magnitude] = &[0, 1, 20, 50, 100, 1_000, 10_000];
const TASKS_TOUCHED_PER_CYCLE_BUCKETS: &[Magnitude] = &[0, 1, 10, 100, 1_000];
const TASKS_MANAGED_PER_CYCLE_BUCKETS: &[Magnitude] = &[0, 1, 10, 100, 1_000];

#[cfg(test)]
mod shutdown_tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::task::Poll;
    use std::time::{Duration, SystemTime};

    use super::*;

    #[test]
    fn shutdown_is_incomplete_until_waiting_tasks_are_cancelled() {
        let mut executor = Executor::builder().build();
        executor
            .tasks()
            .task(
                TaskIdentity::from_location(std::panic::Location::caller()),
                std::future::pending::<()>(),
            )
            .register(Completion);
        assert!(matches!(executor.execute_cycle(), CycleOutcome::Suspend));

        executor.shutdown().trigger(ShutdownCause::default());
        assert!(!executor.shared.shutdown_complete());

        assert!(matches!(executor.execute_cycle(), CycleOutcome::Shutdown(_)));
        assert!(executor.shared.shutdown_complete());
    }

    #[test]
    fn finish_drop_cancels_only_during_unwinding_without_recording_drop_metrics() {
        #[derive(Debug)]
        struct CountCancellation(Rc<std::cell::Cell<usize>>);
        impl crate::TaskCompletion<()> for CountCancellation {
            fn completed(self, (): ()) {
                panic!("pending task cannot complete");
            }
            fn panicked(self, _: crate::TaskPanicPayload, _: Option<ShutdownCause>) {
                panic!("pending task cannot panic");
            }
            fn cancelled(self, _: ShutdownCause) {
                self.0.set(self.0.get() + 1);
            }
        }

        for panicking in [false, true] {
            let cancelled = Rc::new(std::cell::Cell::new(0));
            let mut executor = Executor::builder().build();
            executor
                .tasks()
                .task(TaskIdentity::from_location(std::panic::Location::caller()), std::future::pending())
                .register(CountCancellation(Rc::clone(&cancelled)));
            let dropped_before = metric(&TASKS_DROPPED);
            executor.finish_drop(panicking);
            executor_context::register(executor.shared.wake().thread_id());
            let observed_cancellations = cancelled.get();
            let observed_drop_metric = metric(&TASKS_DROPPED);
            if !executor.active.is_empty() {
                let cause = executor.shared.shutdown().cause();
                executor.abort_prepared_tasks(0, false, &cause);
            }
            drop(executor);
            assert_eq!(observed_cancellations, usize::from(panicking));
            assert_eq!(observed_drop_metric, dropped_before);
            assert_eq!(cancelled.get(), 1);
        }
    }

    #[test]
    fn new_executor_uses_a_coarse_stopwatch() {
        let executor = Executor::builder().build();
        assert!(format!("{:?}", executor.stopwatch).contains("Coarse"));
    }

    #[test]
    fn empty_accept_preserves_the_active_queue_allocation() {
        let executor = Executor::builder().build();
        let mut active = VecDeque::with_capacity(23);
        assert_eq!(executor.shared.accept_new_tasks(&mut active), 0);
        assert_eq!(active.capacity(), 23);
    }

    // Inspect owner-thread observations, not process-wide reports that parallel tests also update.
    fn metric(metric: &ExecutorMetric) -> (u64, i64) {
        EXECUTOR_METRICS.with(|metrics| {
            let event = metrics.event(metric);
            let debug = format!("{event:?}");
            let count = debug
                .split_once("count: Cell { value: ")
                .unwrap()
                .1
                .split_once('}')
                .unwrap()
                .0
                .trim()
                .parse()
                .unwrap();
            let sum = debug
                .split_once("sum: Cell { value: ")
                .unwrap()
                .1
                .split_once('}')
                .unwrap()
                .0
                .trim()
                .parse()
                .unwrap();
            (count, sum)
        })
    }

    fn assert_delta(event: &ExecutorMetric, before: (u64, i64), count: u64, sum: i64) {
        assert_eq!(metric(event), (before.0 + count, before.1 + sum));
    }

    fn assert_all_observations_pushed() {
        EXECUTOR_METRICS.with(|metrics| {
            let debug = format!("{:?}", metrics.pusher);
            let mut pairs = 0;
            for pair in debug.split("LocalGlobalPair {").skip(1) {
                let count = pair
                    .split_once("count: Cell { value: ")
                    .unwrap()
                    .1
                    .split_once('}')
                    .unwrap()
                    .0
                    .trim()
                    .parse::<u64>()
                    .unwrap();
                let pushed = pair
                    .split_once("last_pushed_count: Cell { value: ")
                    .unwrap()
                    .1
                    .split_once('}')
                    .unwrap()
                    .0
                    .trim()
                    .parse::<u64>()
                    .unwrap();
                assert_eq!(pushed, count, "{pair}");
                pairs += 1;
            }
            assert!(pairs > 0);
        });
    }

    #[derive(Debug)]
    struct Completion;

    impl crate::TaskCompletion<()> for Completion {
        fn completed(self, (): ()) {}

        fn panicked(self, _: crate::TaskPanicPayload, _: Option<ShutdownCause>) {
            panic!("the controlled pending task must not panic");
        }

        fn cancelled(self, _: ShutdownCause) {}
    }

    #[test]
    fn poll_metric_counts_and_magnitudes_are_exact_including_zero() {
        for (pending, completed) in [(0, 0), (1, 0), (0, 1), (3, 2)] {
            let inactive_before = metric(&TASKS_INACTIVATED);
            let completed_before = metric(&TASKS_COMPLETED);
            let dropped_before = metric(&TASKS_DROPPED);
            record_poll_metrics(pending, completed);
            assert_delta(
                &TASKS_INACTIVATED,
                inactive_before,
                u64::from(pending != 0),
                i64::try_from(pending).unwrap(),
            );
            assert_delta(
                &TASKS_COMPLETED,
                completed_before,
                u64::from(completed != 0),
                i64::try_from(completed).unwrap(),
            );
            assert_delta(
                &TASKS_DROPPED,
                dropped_before,
                u64::from(completed != 0),
                i64::try_from(completed).unwrap(),
            );
        }
    }

    #[test]
    fn accept_poll_reactivate_and_abort_each_report_exact_task_totals() {
        let mut executor = Executor::builder().build();
        executor.stopwatch = Stopwatch::new(SimpleClock::new_frozen_at(SystemTime::UNIX_EPOCH));
        let captured = Rc::new(RefCell::new(None));
        let observed = Rc::clone(&captured);
        executor
            .tasks()
            .task(
                TaskIdentity::from_location(std::panic::Location::caller()),
                std::future::poll_fn(move |cx| {
                    *observed.borrow_mut() = Some(cx.waker().clone());
                    Poll::Pending
                }),
            )
            .register(Completion);
        executor
            .tasks()
            .task(TaskIdentity::from_location(std::panic::Location::caller()), std::future::pending())
            .register(Completion);
        executor
            .tasks()
            .task(TaskIdentity::from_location(std::panic::Location::caller()), std::future::ready(()))
            .register(Completion);
        let accepted = metric(&TASKS_ACCEPTED);
        let inactive = metric(&TASKS_INACTIVATED);
        let completed = metric(&TASKS_COMPLETED);
        let dropped = metric(&TASKS_DROPPED);
        let suspended = metric(&CYCLE_OUTCOME_SUSPEND);
        assert!(matches!(executor.execute_cycle(), CycleOutcome::Suspend));
        assert_delta(&TASKS_ACCEPTED, accepted, 1, 3);
        assert_delta(&TASKS_INACTIVATED, inactive, 1, 2);
        assert_delta(&TASKS_COMPLETED, completed, 1, 1);
        assert_delta(&TASKS_DROPPED, dropped, 1, 1);
        assert_delta(&CYCLE_OUTCOME_SUSPEND, suspended, 1, 1);
        let activated = metric(&TASKS_ACTIVATED_VIA_AWAKENED_SET);
        captured.borrow().as_ref().unwrap().wake_by_ref();
        assert!(matches!(executor.execute_cycle(), CycleOutcome::Suspend));
        assert_delta(&TASKS_ACTIVATED_VIA_AWAKENED_SET, activated, 1, 1);
        let continued = metric(&CYCLE_OUTCOME_CONTINUE);
        executor
            .tasks()
            .task(TaskIdentity::from_location(std::panic::Location::caller()), std::future::pending())
            .register(Completion);
        assert!(matches!(executor.cycle_outcome(), CycleOutcome::Continue));
        assert_delta(&CYCLE_OUTCOME_CONTINUE, continued, 1, 1);
        let aborted = metric(&TASKS_ABORTED_ON_SHUTDOWN);
        let prepared = executor.prepare_task_abort();
        let dropped = metric(&TASKS_DROPPED);
        executor.abort_prepared_tasks(prepared, true, &ShutdownCause::default());
        assert_eq!(prepared, 3);
        assert_delta(&TASKS_ABORTED_ON_SHUTDOWN, aborted, 3, 3);
        assert_delta(&TASKS_DROPPED, dropped, 1, 3);
        assert!(executor.active.is_empty());
        assert!(executor.pending.is_empty());
    }

    #[test]
    fn shutdown_during_poll_counts_and_cancels_every_remaining_task() {
        let mut executor = Executor::builder().build();
        executor.stopwatch = Stopwatch::new(SimpleClock::new_frozen_at(SystemTime::UNIX_EPOCH));
        let shutdown = executor.shutdown();
        executor
            .tasks()
            .task(TaskIdentity::from_location(std::panic::Location::caller()), async move {
                shutdown.trigger(ShutdownCause::default());
            })
            .register(Completion);
        let polled = Rc::new(std::cell::Cell::new(0));
        for _ in 0..2 {
            let polled = Rc::clone(&polled);
            executor
                .tasks()
                .task(TaskIdentity::from_location(std::panic::Location::caller()), async move {
                    polled.set(polled.get() + 1);
                })
                .register(Completion);
        }
        executor.accept_new_tasks();
        let completed = metric(&TASKS_COMPLETED);
        let dropped = metric(&TASKS_DROPPED);
        executor.poll_active_tasks(SilentPoll);
        assert_eq!(polled.get(), 0);
        assert!(executor.active.is_empty());
        assert!(executor.pending.is_empty());
        assert_delta(&TASKS_COMPLETED, completed, 1, 3);
        assert_delta(&TASKS_DROPPED, dropped, 1, 3);
    }

    #[test]
    fn executor_drop_flushes_abort_metrics_without_counting_them_as_normal_drops() {
        let mut executor = Executor::builder().build();
        executor.stopwatch = Stopwatch::new(SimpleClock::new_frozen_at(SystemTime::UNIX_EPOCH));
        executor
            .tasks()
            .task(TaskIdentity::from_location(std::panic::Location::caller()), std::future::pending())
            .register(Completion);
        executor
            .tasks()
            .task(TaskIdentity::from_location(std::panic::Location::caller()), std::future::pending())
            .register(Completion);
        assert!(matches!(executor.execute_cycle(), CycleOutcome::Suspend));
        let aborted = metric(&TASKS_ABORTED_ON_SHUTDOWN);
        let dropped = metric(&TASKS_DROPPED);
        drop(executor);
        assert_delta(&TASKS_ABORTED_ON_SHUTDOWN, aborted, 2, 2);
        assert_delta(&TASKS_DROPPED, dropped, 0, 0);
        assert_all_observations_pushed();
    }

    #[test]
    fn finish_cycle_records_time_advanced_by_a_polled_task() {
        let control = tick::ClockControl::new_at(SystemTime::UNIX_EPOCH);
        let mut executor = Executor::builder().build();
        executor.stopwatch = Stopwatch::new(control.to_simple_clock());
        let task_control = control.clone();
        executor
            .tasks()
            .task(TaskIdentity::from_location(std::panic::Location::caller()), async move {
                task_control.advance(Duration::from_millis(5));
            })
            .register(Completion);
        let duration = metric(&CYCLE_DURATION_MILLIS);
        let gap = metric(&CYCLE_GAP_MILLIS);
        assert!(matches!(executor.execute_cycle(), CycleOutcome::Suspend));
        assert!(executor.stopwatch.is_running());
        assert_delta(&CYCLE_DURATION_MILLIS, duration, 1, 5);
        assert_delta(&CYCLE_GAP_MILLIS, gap, 0, 0);
        assert_all_observations_pushed();
        control.advance(Duration::from_millis(7));
        assert!(matches!(executor.execute_cycle(), CycleOutcome::Suspend));
        assert_delta(&CYCLE_DURATION_MILLIS, duration, 2, 5);
        assert_delta(&CYCLE_GAP_MILLIS, gap, 1, 7);
        assert_all_observations_pushed();
    }

    #[test]
    fn abort_preparation_clears_queued_wakes_before_task_retirement() {
        let mut executor = Executor::builder().build();
        executor.stopwatch = Stopwatch::new(SimpleClock::new_frozen_at(SystemTime::UNIX_EPOCH));
        let captured = Rc::new(RefCell::new(None));
        let observed = Rc::clone(&captured);
        executor
            .tasks()
            .task(
                TaskIdentity::from_location(std::panic::Location::caller()),
                std::future::poll_fn(move |cx| {
                    *observed.borrow_mut() = Some(cx.waker().clone());
                    Poll::Pending
                }),
            )
            .register(Completion);
        assert!(matches!(executor.execute_cycle(), CycleOutcome::Suspend));
        captured.borrow().as_ref().unwrap().wake_by_ref();
        assert!(executor_context::has_wakes(std::thread::current().id()));
        let aborted = executor.prepare_task_abort();
        assert_eq!(aborted, 1);
        assert!(!executor_context::has_wakes(std::thread::current().id()));
        assert_eq!(executor.active.len(), 1);
        assert!(executor.pending.is_empty());
        let owner = std::thread::current().id();
        executor_context::unregister(owner);
        captured.borrow().as_ref().unwrap().wake_by_ref();
        let remote_wake_pending = executor.shared.wake().has_remote_wakes();
        executor_context::register(owner);
        assert!(!remote_wake_pending);
        executor.abort_prepared_tasks(aborted, false, &ShutdownCause::default());
        assert!(executor.active.is_empty());
        captured.borrow().as_ref().unwrap().wake_by_ref();
        assert!(!executor_context::has_wakes(std::thread::current().id()));
    }

    #[test]
    fn shutdown_cancellation_reports_its_normal_drop_metric() {
        let mut executor = Executor::builder().build();
        executor
            .tasks()
            .task(TaskIdentity::from_location(std::panic::Location::caller()), std::future::pending())
            .register(Completion);
        executor
            .tasks()
            .task(TaskIdentity::from_location(std::panic::Location::caller()), std::future::pending())
            .register(Completion);
        executor.shutdown().trigger(ShutdownCause::default());
        let dropped = metric(&TASKS_DROPPED);
        executor.cancel_if_shutting_down();
        let still_queued = executor.shared.has_new_tasks();
        drop(executor);
        assert!(!still_queued);
        assert_delta(&TASKS_DROPPED, dropped, 1, 2);
    }

    #[test]
    fn remote_only_wakes_keep_the_executor_runnable() {
        let mut executor = Executor::builder().build();
        executor.stopwatch = Stopwatch::new(SimpleClock::new_frozen_at(SystemTime::UNIX_EPOCH));
        let captured = Rc::new(RefCell::new(None));
        let observed = Rc::clone(&captured);
        executor
            .tasks()
            .task(
                TaskIdentity::from_location(std::panic::Location::caller()),
                std::future::poll_fn(move |cx| {
                    *observed.borrow_mut() = Some(cx.waker().clone());
                    Poll::Pending
                }),
            )
            .register(Completion);
        assert!(matches!(executor.execute_cycle(), CycleOutcome::Suspend));
        let owner = std::thread::current().id();
        executor_context::unregister(owner);
        captured.borrow().as_ref().unwrap().wake_by_ref();
        executor_context::register(owner);
        let remote_only = executor.shared.wake().has_remote_wakes() && !executor_context::has_wakes(owner);
        let runnable = executor.has_work_to_do();
        drop(executor);
        assert!(remote_only);
        assert!(runnable);
    }
}

/// The immutable metric identity and histogram configuration of one executor metric.
#[derive(Clone, Copy)]
struct ExecutorMetricDescription {
    /// Stable report name used by every executor on every owner thread.
    name: &'static str,
    /// Inclusive histogram boundaries, or no boundaries for a scalar metric.
    buckets: &'static [Magnitude],
}

/// Identifies one metric in the owner thread's executor metric set.
enum ExecutorMetric {
    TasksAbortedOnShutdown,
    TasksAccepted,
    TasksCompleted,
    TasksInactivated,
    TasksDropped,
    TasksActivatedViaAwakenedSet,
    CycleDurationMillis,
    CycleGapMillis,
    CycleOutcomeContinue,
    CycleOutcomeSuspend,
}

const TASKS_ABORTED_ON_SHUTDOWN: ExecutorMetric = ExecutorMetric::TasksAbortedOnShutdown;
const TASKS_ACCEPTED: ExecutorMetric = ExecutorMetric::TasksAccepted;
const TASKS_COMPLETED: ExecutorMetric = ExecutorMetric::TasksCompleted;
const TASKS_INACTIVATED: ExecutorMetric = ExecutorMetric::TasksInactivated;
const TASKS_DROPPED: ExecutorMetric = ExecutorMetric::TasksDropped;
const TASKS_ACTIVATED_VIA_AWAKENED_SET: ExecutorMetric = ExecutorMetric::TasksActivatedViaAwakenedSet;
const CYCLE_DURATION_MILLIS: ExecutorMetric = ExecutorMetric::CycleDurationMillis;
const CYCLE_GAP_MILLIS: ExecutorMetric = ExecutorMetric::CycleGapMillis;
const CYCLE_OUTCOME_CONTINUE: ExecutorMetric = ExecutorMetric::CycleOutcomeContinue;
const CYCLE_OUTCOME_SUSPEND: ExecutorMetric = ExecutorMetric::CycleOutcomeSuspend;

/// Keeps executor observations and their shared pusher in one thread-local owner.
///
/// One thread-local owner holds the shared [`MetricsPusher`] and lazily initialized
/// [`Event`] slots so callers reach both through one thread-local lookup. [`Drop`]
/// uses `try_with` to skip reporting if thread-local storage has already been
/// destroyed.
struct ExecutorMetrics {
    /// Publishes observations after each complete executor cycle.
    pusher: MetricsPusher,
    /// Lazily initialized shutdown-abort observations.
    tasks_aborted_on_shutdown: OnceCell<Event<Push>>,
    /// Lazily initialized task-acceptance observations.
    tasks_accepted: OnceCell<Event<Push>>,
    /// Lazily initialized task-completion observations.
    tasks_completed: OnceCell<Event<Push>>,
    /// Lazily initialized task-inactivation observations.
    tasks_inactivated: OnceCell<Event<Push>>,
    /// Lazily initialized task-drop observations.
    tasks_dropped: OnceCell<Event<Push>>,
    /// Lazily initialized awakened-set activation observations.
    tasks_activated_via_awakened_set: OnceCell<Event<Push>>,
    /// Lazily initialized cycle-duration observations.
    cycle_duration_millis: OnceCell<Event<Push>>,
    /// Lazily initialized cycle-gap observations.
    cycle_gap_millis: OnceCell<Event<Push>>,
    /// Lazily initialized continue-outcome observations.
    cycle_outcome_continue: OnceCell<Event<Push>>,
    /// Lazily initialized suspend-outcome observations.
    cycle_outcome_suspend: OnceCell<Event<Push>>,
}

impl ExecutorMetrics {
    fn new() -> Self {
        Self {
            pusher: MetricsPusher::new(),
            tasks_aborted_on_shutdown: OnceCell::new(),
            tasks_accepted: OnceCell::new(),
            tasks_completed: OnceCell::new(),
            tasks_inactivated: OnceCell::new(),
            tasks_dropped: OnceCell::new(),
            tasks_activated_via_awakened_set: OnceCell::new(),
            cycle_duration_millis: OnceCell::new(),
            cycle_gap_millis: OnceCell::new(),
            cycle_outcome_continue: OnceCell::new(),
            cycle_outcome_suspend: OnceCell::new(),
        }
    }

    fn event(&self, metric: &ExecutorMetric) -> &Event<Push> {
        let (event, description) = match metric {
            ExecutorMetric::TasksAbortedOnShutdown => (
                &self.tasks_aborted_on_shutdown,
                ExecutorMetricDescription {
                    // #[gamma::skip(literal.str_to_xyzzy, tag = "non-contractual", reason = "Internal nm diagnostic metric names are not part of the public API contract.")]
                    name: "ae_tasks_aborted_on_shutdown",
                    buckets: &[],
                },
            ),
            ExecutorMetric::TasksAccepted => (
                &self.tasks_accepted,
                ExecutorMetricDescription {
                    // #[gamma::skip(literal.str_to_xyzzy, tag = "non-contractual", reason = "Internal nm diagnostic metric names are not part of the public API contract.")]
                    name: "ae_tasks_accepted_per_cycle",
                    buckets: TASKS_MANAGED_PER_CYCLE_BUCKETS,
                },
            ),
            ExecutorMetric::TasksCompleted => (
                &self.tasks_completed,
                ExecutorMetricDescription {
                    // #[gamma::skip(literal.str_to_xyzzy, tag = "non-contractual", reason = "Internal nm diagnostic metric names are not part of the public API contract.")]
                    name: "ae_tasks_completed_per_cycle",
                    buckets: TASKS_TOUCHED_PER_CYCLE_BUCKETS,
                },
            ),
            ExecutorMetric::TasksInactivated => (
                &self.tasks_inactivated,
                ExecutorMetricDescription {
                    // #[gamma::skip(literal.str_to_xyzzy, tag = "non-contractual", reason = "Internal nm diagnostic metric names are not part of the public API contract.")]
                    name: "ae_tasks_inactivated_per_cycle",
                    buckets: TASKS_TOUCHED_PER_CYCLE_BUCKETS,
                },
            ),
            ExecutorMetric::TasksDropped => (
                &self.tasks_dropped,
                ExecutorMetricDescription {
                    // #[gamma::skip(literal.str_to_xyzzy, tag = "non-contractual", reason = "Internal nm diagnostic metric names are not part of the public API contract.")]
                    name: "ae_tasks_dropped_per_cycle",
                    buckets: TASKS_MANAGED_PER_CYCLE_BUCKETS,
                },
            ),
            ExecutorMetric::TasksActivatedViaAwakenedSet => (
                &self.tasks_activated_via_awakened_set,
                ExecutorMetricDescription {
                    // #[gamma::skip(literal.str_to_xyzzy, tag = "non-contractual", reason = "Internal nm diagnostic metric names are not part of the public API contract.")]
                    name: "ae_tasks_activated_via_awakened_set",
                    buckets: &[],
                },
            ),
            ExecutorMetric::CycleDurationMillis => (
                &self.cycle_duration_millis,
                ExecutorMetricDescription {
                    // #[gamma::skip(literal.str_to_xyzzy, tag = "non-contractual", reason = "Internal nm diagnostic metric names are not part of the public API contract.")]
                    name: "ae_cycle_duration_millis",
                    buckets: MILLIS_BUCKETS,
                },
            ),
            ExecutorMetric::CycleGapMillis => (
                &self.cycle_gap_millis,
                ExecutorMetricDescription {
                    // #[gamma::skip(literal.str_to_xyzzy, tag = "non-contractual", reason = "Internal nm diagnostic metric names are not part of the public API contract.")]
                    name: "ae_cycle_gap_millis",
                    buckets: MILLIS_BUCKETS,
                },
            ),
            ExecutorMetric::CycleOutcomeContinue => (
                &self.cycle_outcome_continue,
                ExecutorMetricDescription {
                    // #[gamma::skip(literal.str_to_xyzzy, tag = "non-contractual", reason = "Internal nm diagnostic metric names are not part of the public API contract.")]
                    name: "ae_cycle_outcome_continue",
                    buckets: &[],
                },
            ),
            ExecutorMetric::CycleOutcomeSuspend => (
                &self.cycle_outcome_suspend,
                ExecutorMetricDescription {
                    // #[gamma::skip(literal.str_to_xyzzy, tag = "non-contractual", reason = "Internal nm diagnostic metric names are not part of the public API contract.")]
                    name: "ae_cycle_outcome_suspend",
                    buckets: &[],
                },
            ),
        };

        event.get_or_init(|| {
            Event::builder()
                .name(description.name)
                .histogram(description.buckets)
                .pusher(&self.pusher)
                .build()
        })
    }

    fn push(&self) {
        self.pusher.push();
    }
}

thread_local! {
    static EXECUTOR_METRICS: ExecutorMetrics = ExecutorMetrics::new();
}
