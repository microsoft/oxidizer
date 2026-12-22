// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Recorder configuration regression tests.

#![allow(clippy::panic, clippy::unwrap_used, reason = "test code")]

use std::cell::{Cell, RefCell};
use std::future::poll_fn;
use std::panic::{AssertUnwindSafe, Location, catch_unwind};
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::task::Poll;

use arty_executor::{ExecutorBuilder, PanicPolicy, ShutdownCause, TaskCompletion, TaskPanicPayload, discard_task_panic_payload};
use seismograph::recorder;
use seismograph::recorder::event::EventKind;
use seismograph::recorder::{Configuration, Policy};
use seismograph_runtime::{Runtime, TaskIdentity};

static RECORDING: Mutex<()> = Mutex::new(());

/// Serializes recorder access and restores disabled recording before unlocking.
struct RecorderGuard {
    _guard: MutexGuard<'static, ()>,
}

impl RecorderGuard {
    fn new() -> Self {
        // A failed test can poison the lock, but the recorder is restored by
        // the existing guard before that guard releases the mutex.
        let guard = RECORDING.lock().unwrap_or_else(PoisonError::into_inner);
        Self { _guard: guard }
    }
}
impl Drop for RecorderGuard {
    fn drop(&mut self) {
        // Restoration runs while the mutex remains held by `_guard`.
        recorder(Configuration::default());
    }
}

#[derive(Debug)]
/// Discards task outcomes while containing panic payload cleanup failures.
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

#[test]
fn task_created_without_monitoring_emits_poll_events_after_recording_starts() {
    let _recording = RecorderGuard::new();
    recorder(Configuration::default());
    let runtime = Runtime::builder("late-recording").build();
    let identity = TaskIdentity::from_location(Location::caller());
    let mut executor = ExecutorBuilder::new().monitoring(runtime).build();
    let first = Rc::new(Cell::new(true));
    let future = poll_fn(move |cx| {
        if first.replace(false) {
            cx.waker().wake_by_ref();
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    });
    let expected_future_size = std::mem::size_of_val(&future) as u64;
    executor.tasks().task(identity, future).register(DiscardCompletion);
    recorder(Configuration::default().runtime_tasks(Policy::enabled()));

    let _ = executor.execute_cycle();
    let _ = executor.execute_cycle();

    let events = recorder::current_thread_events()
        .unwrap()
        .into_iter()
        .filter(|event| event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
        .collect::<Vec<_>>();
    let kinds = events.iter().map(|event| event.kind).collect::<Vec<_>>();
    let poll_finish_sizes = events
        .iter()
        .filter(|event| event.kind == EventKind::TaskPollFinished)
        .map(|event| event.runtime().unwrap().value_0)
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            EventKind::TaskPollStarted,
            EventKind::TaskPollFinished,
            EventKind::TaskReady,
            EventKind::TaskPollStarted,
            EventKind::TaskPollFinished,
            EventKind::TaskCompleted,
        ]
    );
    assert_eq!(poll_finish_sizes, [expected_future_size, expected_future_size]);
}

#[test]
fn executor_records_non_empty_cycles_with_task_counts_and_skips_empty_cycles() {
    let _recording = RecorderGuard::new();
    recorder(Configuration::default().runtime_tasks(Policy::enabled()));
    let runtime = Runtime::builder("executor-cycles").build();
    let runtime_id = runtime.id();
    let mut executor = ExecutorBuilder::new().monitoring(runtime).build();

    let wakers = Rc::new(RefCell::new(Vec::<std::task::Waker>::new()));
    let finish = Rc::new(Cell::new(false));
    let spawn_waiting = |executor: &mut arty_executor::Executor| {
        let wakers = Rc::clone(&wakers);
        let finish = Rc::clone(&finish);
        executor
            .tasks()
            .task(
                TaskIdentity::from_location(Location::caller()),
                poll_fn(move |cx| {
                    if finish.get() {
                        Poll::Ready(())
                    } else {
                        wakers.borrow_mut().push(cx.waker().clone());
                        Poll::Pending
                    }
                }),
            )
            .register(DiscardCompletion);
    };

    // Cycle 1: 1 new task, 0 woken tasks.
    spawn_waiting(&mut executor);
    let _ = executor.execute_cycle();

    // Cycle 2: 0 new tasks, 1 woken task.
    wakers.borrow_mut().pop().unwrap().wake();
    let _ = executor.execute_cycle();

    // Cycle 3: 1 new task + 1 woken task.
    finish.set(true);
    wakers.borrow_mut().pop().unwrap().wake();
    executor
        .tasks()
        .task(TaskIdentity::from_location(Location::caller()), std::future::ready(()))
        .register(DiscardCompletion);
    let _ = executor.execute_cycle();

    // Cycle 4: empty cycle (0 new, 0 woken) emits no cycle events.
    let _ = executor.execute_cycle();

    let cycle_events = recorder::current_thread_events()
        .unwrap()
        .into_iter()
        .filter_map(|event| {
            let payload = event.runtime()?;
            (payload.runtime_id == runtime_id && matches!(event.kind, EventKind::WorkerCycleStarted | EventKind::WorkerCycleFinished))
                .then_some((event.kind, payload.value_0, payload.value_1))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        cycle_events,
        [
            (EventKind::WorkerCycleStarted, 0, 0),
            (EventKind::WorkerCycleFinished, 1, 0),
            (EventKind::WorkerCycleStarted, 0, 0),
            (EventKind::WorkerCycleFinished, 0, 1),
            (EventKind::WorkerCycleStarted, 0, 0),
            (EventKind::WorkerCycleFinished, 1, 1),
        ]
    );
}

#[test]
fn executor_monitoring_stays_inert_while_recording_is_off() {
    let _recording = RecorderGuard::new();
    recorder(Configuration::default());
    let runtime = Runtime::builder("disabled-executor-monitoring").build();
    let runtime_id = runtime.id();
    let identity = TaskIdentity::from_location(Location::caller());
    let mut executor = ExecutorBuilder::new().monitoring(runtime).build();
    executor.tasks().task(identity, std::future::ready(())).register(DiscardCompletion);

    let _ = executor.execute_cycle();

    let events = recorder::current_thread_events()
        .unwrap()
        .into_iter()
        .filter(|event| event.runtime().is_some_and(|payload| payload.runtime_id == runtime_id))
        .count();
    assert!(!executor.has_tasks());
    assert_eq!(events, 0);
}

#[test]
fn rejected_monitored_task_records_cancellation() {
    let _recording = RecorderGuard::new();
    recorder({
        let mut updated = Configuration::default();
        updated.policies.runtime_tasks = Policy::enabled();
        updated
    });
    let runtime = Runtime::builder("rejected-monitoring").build();
    let identity = TaskIdentity::from_location(Location::caller());
    let mut monitoring = runtime.async_task(identity).unwrap();
    monitoring.spawned(seismograph_runtime::TaskProperties::default);
    let unspawned_identity = TaskIdentity::from_location(Location::caller());
    let unspawned = runtime.async_task(unspawned_identity).unwrap();
    let executor = ExecutorBuilder::new().monitoring(runtime).build();
    executor.shutdown().trigger(ShutdownCause::default());

    executor
        .tasks()
        .task(identity, std::future::pending::<()>())
        .monitor(monitoring)
        .register(DiscardCompletion);
    executor
        .tasks()
        .task(unspawned_identity, std::future::pending::<()>())
        .monitor(unspawned)
        .register(DiscardCompletion);

    let canceled = recorder::current_thread_events()
        .unwrap()
        .into_iter()
        .filter(|event| event.kind == EventKind::TaskCanceled)
        .filter_map(|event| event.runtime().map(|payload| payload.subject_id))
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(canceled, [identity.id().get(), unspawned_identity.id().get()].into());
}

#[test]
fn explicitly_monitored_task_materializes_at_registration_and_records_each_poll_transition() {
    let _recording = RecorderGuard::new();
    recorder({
        let mut updated = Configuration::default();
        updated.policies.runtime_tasks = Policy::enabled();
        updated
    });
    let runtime = Runtime::builder("explicit-monitoring").build();
    let identity = TaskIdentity::from_location(Location::caller());
    let mut monitoring = runtime.async_task(identity).unwrap();
    monitoring.spawned(|| seismograph_runtime::TaskProperties::new().body_size(17));
    let mut executor = ExecutorBuilder::new().monitoring(runtime).build();
    let first = Rc::new(Cell::new(true));
    executor
        .tasks()
        .task(
            identity,
            poll_fn(move |cx| {
                if first.replace(false) {
                    cx.waker().wake_by_ref();
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            }),
        )
        .monitor(monitoring)
        .register(DiscardCompletion);

    let before_poll = recorder::current_thread_events()
        .unwrap()
        .into_iter()
        .filter(|event| event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
        .map(|event| event.kind)
        .collect::<Vec<_>>();
    assert_eq!(before_poll, [EventKind::TaskSpawned]);

    let _ = executor.execute_cycle();
    let _ = executor.execute_cycle();

    let kinds = recorder::current_thread_events()
        .unwrap()
        .into_iter()
        .filter(|event| event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
        .map(|event| event.kind)
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            EventKind::TaskSpawned,
            EventKind::TaskPollStarted,
            EventKind::TaskPollFinished,
            EventKind::TaskReady,
            EventKind::TaskPollStarted,
            EventKind::TaskPollFinished,
            EventKind::TaskCompleted,
        ]
    );
}

#[test]
fn unspawned_monitored_task_records_shutdown_cancellation() {
    let _recording = RecorderGuard::new();
    recorder({
        let mut updated = Configuration::default();
        updated.policies.runtime_tasks = Policy::enabled();
        updated
    });
    let runtime = Runtime::builder("unspawned-monitoring").build();
    let identity = TaskIdentity::from_location(Location::caller());
    let monitoring = runtime.async_task(identity).unwrap();
    let mut executor = ExecutorBuilder::new().monitoring(runtime).build();
    executor
        .tasks()
        .task(identity, std::future::pending::<()>())
        .monitor(monitoring)
        .register(DiscardCompletion);
    let _ = executor.execute_cycle();

    executor.shutdown().trigger(ShutdownCause::default());
    let _ = executor.execute_cycle();

    assert!(
        recorder::current_thread_events()
            .unwrap()
            .into_iter()
            .any(|event| event.kind == EventKind::TaskCanceled
                && event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
    );
}

#[test]
fn task_created_without_monitoring_records_cancellation_after_a_recorded_pending_poll() {
    let _recording = RecorderGuard::new();
    recorder(Configuration::default());
    let runtime = Runtime::builder("late-recorded-cancellation").build();
    let identity = TaskIdentity::from_location(Location::caller());
    let mut executor = ExecutorBuilder::new().monitoring(runtime).build();
    executor
        .tasks()
        .task(identity, std::future::pending::<()>())
        .register(DiscardCompletion);
    recorder(Configuration::default().runtime_tasks(Policy::enabled()));

    let _ = executor.execute_cycle();
    executor.shutdown().trigger(ShutdownCause::default());
    let _ = executor.execute_cycle();

    let kinds = recorder::current_thread_events()
        .unwrap()
        .into_iter()
        .filter(|event| event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
        .map(|event| event.kind)
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [EventKind::TaskPollStarted, EventKind::TaskPollFinished, EventKind::TaskCanceled,]
    );
}

#[test]
fn silent_poll_discards_ready_timestamp_before_recording_resumes() {
    let _recording = RecorderGuard::new();
    recorder(Configuration::default().runtime_tasks(Policy::enabled()));
    let runtime = Runtime::builder("silent-ready-discard").build();
    let identity = TaskIdentity::from_location(Location::caller());
    let mut executor = ExecutorBuilder::new().monitoring(runtime).build();
    let polls = Rc::new(Cell::new(0));
    let captured = Rc::new(RefCell::new(None));
    executor
        .tasks()
        .task(identity, {
            let polls = Rc::clone(&polls);
            let captured = Rc::clone(&captured);
            poll_fn(move |cx| {
                let poll = polls.get() + 1;
                polls.set(poll);
                match poll {
                    1 => {
                        captured.borrow_mut().replace(cx.waker().clone());
                        Poll::Pending
                    }
                    2 => {
                        cx.waker().wake_by_ref();
                        Poll::Pending
                    }
                    _ => Poll::Ready(()),
                }
            })
        })
        .register(DiscardCompletion);

    let _ = executor.execute_cycle();
    captured.borrow().as_ref().unwrap().wake_by_ref();
    recorder(Configuration::default());
    let _ = executor.execute_cycle();
    recorder(Configuration::default().runtime_tasks(Policy::enabled()));
    let _ = executor.execute_cycle();

    let ready_events = recorder::current_thread_events()
        .unwrap()
        .into_iter()
        .filter(|event| {
            event.kind == EventKind::TaskReady && event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get())
        })
        .count();
    assert_eq!(polls.get(), 3);
    assert_eq!(ready_events, 0);
}

#[test]
fn monitored_task_emits_cancellation_after_recording_stops_and_resumes() {
    let _recording = RecorderGuard::new();
    recorder(Configuration::default().runtime_tasks(Policy::enabled()));
    let runtime = Runtime::builder("recording-toggle-cancellation").build();
    let identity = TaskIdentity::from_location(Location::caller());
    let mut task = runtime.async_task(identity).unwrap();
    task.spawned(seismograph_runtime::TaskProperties::default);
    let mut executor = ExecutorBuilder::new().monitoring(runtime).build();
    executor
        .tasks()
        .task(
            identity,
            poll_fn(|cx| {
                cx.waker().wake_by_ref();
                Poll::<()>::Pending
            }),
        )
        .monitor(task)
        .register(DiscardCompletion);
    assert_eq!(executor.tasks().len(), 1);
    assert_eq!(executor.tasks().queue_len(), 1);
    assert!(
        !recorder::current_thread_events()
            .unwrap()
            .into_iter()
            .any(|event| event.kind == EventKind::TaskCanceled
                && event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
    );

    recorder(Configuration::default());
    let _ = executor.execute_cycle();
    recorder(Configuration::default().runtime_tasks(Policy::enabled()));
    let _ = executor.execute_cycle();
    executor.shutdown().trigger(ShutdownCause::default());
    let _ = executor.execute_cycle();

    let canceled = recorder::current_thread_events()
        .unwrap()
        .into_iter()
        .filter(|event| event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
        .any(|event| event.kind == EventKind::TaskCanceled);
    assert!(canceled);
}

#[test]
fn silent_terminal_completion_enabling_recording_records_completion() {
    let _recording = RecorderGuard::new();
    recorder(Configuration::default().runtime_tasks(Policy::enabled()));
    let runtime = Runtime::builder("silent-terminal-completion").build();
    let identity = TaskIdentity::from_location(Location::caller());
    let mut monitoring = runtime.async_task(identity).unwrap();
    monitoring.spawned(seismograph_runtime::TaskProperties::default);

    let mut executor = ExecutorBuilder::new().monitoring(runtime).build();
    executor
        .tasks()
        .task(
            identity,
            poll_fn(|_| {
                recorder(Configuration::default().runtime_tasks(Policy::enabled()));
                Poll::Ready(())
            }),
        )
        .monitor(monitoring)
        .register(DiscardCompletion);

    recorder(Configuration::default());
    recorder::clear_buffers().unwrap();
    let _ = executor.execute_cycle();

    let kinds = recorder::current_thread_events()
        .unwrap()
        .into_iter()
        .filter(|event| event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
        .map(|event| event.kind)
        .collect::<Vec<_>>();
    assert_eq!(kinds, [EventKind::TaskCompleted]);
}

#[test]
fn silent_terminal_panic_enabling_recording_records_panic() {
    let _recording = RecorderGuard::new();
    recorder(Configuration::default().runtime_tasks(Policy::enabled()));
    let runtime = Runtime::builder("silent-terminal-panic").build();
    let identity = TaskIdentity::from_location(Location::caller());
    let mut monitoring = runtime.async_task(identity).unwrap();
    monitoring.spawned(seismograph_runtime::TaskProperties::default);

    let mut executor = ExecutorBuilder::new().monitoring(runtime).panic_policy(PanicPolicy::IGNORE).build();
    executor
        .tasks()
        .task(
            identity,
            poll_fn(|_| -> Poll<()> {
                recorder(Configuration::default().runtime_tasks(Policy::enabled()));
                panic!("silent terminal panic");
            }),
        )
        .monitor(monitoring)
        .register(DiscardCompletion);

    recorder(Configuration::default());
    recorder::clear_buffers().unwrap();
    let _ = executor.execute_cycle();

    let kinds = recorder::current_thread_events()
        .unwrap()
        .into_iter()
        .filter(|event| event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
        .map(|event| event.kind)
        .collect::<Vec<_>>();
    assert_eq!(kinds, [EventKind::TaskPanicked]);
}

#[test]
fn silent_first_poll_marks_later_recorded_poll_as_subsequent() {
    let _recording = RecorderGuard::new();
    recorder(Configuration::default().runtime_tasks(Policy::enabled()));
    let runtime = Runtime::builder("silent-first-poll").build();
    let task_id = TaskIdentity::from_location(Location::caller());
    let mut monitoring = runtime.async_task(task_id).unwrap();
    monitoring.spawned(seismograph_runtime::TaskProperties::default);

    let mut executor = ExecutorBuilder::new().monitoring(runtime).build();
    let saved_waker = std::rc::Rc::new(std::cell::RefCell::new(None::<std::task::Waker>));
    let mut polls = 0usize;
    executor
        .tasks()
        .task(task_id, {
            let saved_waker = std::rc::Rc::clone(&saved_waker);
            poll_fn(move |cx| {
                polls += 1;
                if polls == 1 {
                    *saved_waker.borrow_mut() = Some(cx.waker().clone());
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            })
        })
        .monitor(monitoring)
        .register(DiscardCompletion);

    // Run the first poll and wake while recording is off so neither poll start nor TaskReady is recorded.

    recorder(Configuration::default());
    recorder::clear_buffers().unwrap();
    let _ = executor.execute_cycle();
    saved_waker.borrow_mut().take().unwrap().wake();

    // Resume recording before the second poll and verify it does not claim to be the first poll.
    recorder(Configuration::default().runtime_tasks(Policy::enabled()));
    let _ = executor.execute_cycle();

    let events = recorder::current_thread_events().unwrap();

    let start = events
        .iter()
        .find(|event| {
            event.kind == EventKind::TaskPollStarted && event.runtime().is_some_and(|payload| payload.subject_id == task_id.id().get())
        })
        .unwrap();
    assert_eq!(start.runtime().unwrap().value_1, 0);
}

#[test]
fn recorded_polls_distinguish_initial_subsequent_and_unmonitored_poll_starts() {
    let _recording = RecorderGuard::new();
    recorder(Configuration::default().runtime_tasks(Policy::enabled()));
    let runtime = Runtime::builder("recorded-initial-poll-markers").build();
    let monitored_id = TaskIdentity::from_location(Location::caller());
    let unmonitored_id = TaskIdentity::from_location(Location::caller());
    let mut monitoring = runtime.async_task(monitored_id).unwrap();
    monitoring.spawned(seismograph_runtime::TaskProperties::default);

    let mut executor = ExecutorBuilder::new().monitoring(runtime).build();
    let saved_waker = std::rc::Rc::new(std::cell::RefCell::new(None::<std::task::Waker>));
    let mut polls = 0usize;
    executor
        .tasks()
        .task(monitored_id, {
            let saved_waker = std::rc::Rc::clone(&saved_waker);
            poll_fn(move |cx| {
                polls += 1;
                if polls == 1 {
                    *saved_waker.borrow_mut() = Some(cx.waker().clone());
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            })
        })
        .monitor(monitoring)
        .register(DiscardCompletion);
    executor
        .tasks()
        .task(unmonitored_id, poll_fn(|_| Poll::Ready(())))
        .register(DiscardCompletion);

    recorder::clear_buffers().unwrap();
    let _ = executor.execute_cycle();
    saved_waker.borrow_mut().take().unwrap().wake();
    let _ = executor.execute_cycle();

    let events = recorder::current_thread_events().unwrap();

    let markers_for = |id: TaskIdentity| {
        events
            .iter()
            .filter(|event| {
                event.kind == EventKind::TaskPollStarted && event.runtime().is_some_and(|payload| payload.subject_id == id.id().get())
            })
            .map(|event| event.runtime().unwrap().value_1)
            .collect::<Vec<_>>()
    };
    assert_eq!(markers_for(monitored_id), [1, 0]);
    assert_eq!(markers_for(unmonitored_id), [0]);
}

#[test]
#[cfg_attr(miri, ignore = "native tests cover backtrace capture, which Miri does not provide")]
fn late_recorded_task_panics_follow_the_recorder_backtrace_policy() {
    let _recording = RecorderGuard::new();
    for (policy, expected_stack) in [(Policy::enabled().capture_backtraces(true), true), (Policy::enabled(), false)] {
        recorder(Configuration::default());
        let runtime = Runtime::builder("late-recorded-panic").build();
        let identity = TaskIdentity::from_location(Location::caller());
        let mut executor = ExecutorBuilder::new().monitoring(runtime).panic_policy(PanicPolicy::IGNORE).build();
        executor
            .tasks()
            .task(identity, async { panic!("late recorded panic") })
            .register(DiscardCompletion);
        recorder(Configuration::default().runtime_tasks(policy));

        let _ = executor.execute_cycle();

        let event = recorder::current_thread_events()
            .unwrap()
            .into_iter()
            .find(|event| {
                event.kind == EventKind::TaskPanicked && event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get())
            })
            .unwrap();
        assert_eq!(!event.call_stack.is_empty(), expected_stack);
    }
}
