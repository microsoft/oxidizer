// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Recorder configuration and executor instrumentation regression tests.

#![allow(clippy::panic, clippy::unwrap_used, reason = "test code")]

use std::cell::{Cell, RefCell};
use std::future::poll_fn;
use std::panic::{AssertUnwindSafe, RefUnwindSafe, UnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::Poll;

use arty_executor::{
    ExecutorBuilder, PanicPolicy, ShutdownCause, TaskBuilder, TaskCompletion, TaskObserver, TaskPanicPayload, TaskSet,
    discard_task_panic_payload,
};
use seismograph::recorder::event::EventKind;
use seismograph_runtime::TaskIdentity;
use static_assertions::assert_not_impl_any;

assert_not_impl_any!(TaskSet: Send, Sync);
// Captured enrichment can contain user-defined interior state.
assert_not_impl_any!(TaskBuilder<'static, std::future::Ready<()>>: UnwindSafe, RefUnwindSafe);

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
        seismograph::recorder(seismograph::recorder::Configuration::default());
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
fn default_builder() {
    _ = ExecutorBuilder::default();
}

#[test]
fn current_identity_follows_each_poll_and_child_submission_without_monitoring() {
    let mut executor = ExecutorBuilder::new().build();
    let tasks = executor.tasks();
    let current = tasks.clone();
    let sibling_tasks = tasks.clone();
    let parent = TaskIdentity::from_location(std::panic::Location::caller());
    let child = TaskIdentity::from_location(std::panic::Location::caller());
    let sibling = TaskIdentity::from_location(std::panic::Location::caller());
    let polls = Rc::new(Cell::new(0));
    let polled = Rc::clone(&polls);
    let child_polled = Rc::new(Cell::new(false));
    let completed = Rc::clone(&child_polled);
    let sibling_polled = Rc::new(Cell::new(false));
    let sibling_completed = Rc::clone(&sibling_polled);
    let mut first = true;

    assert_eq!(tasks.current(), None);
    executor
        .tasks()
        .task(
            parent,
            poll_fn(move |cx| {
                assert_eq!(current.current(), Some(parent));
                polled.set(polled.get() + 1);
                if first {
                    first = false;
                    let completed = Rc::clone(&completed);
                    let child_tasks = tasks.clone();
                    tasks
                        .task(child, async move {
                            assert_eq!(child_tasks.current(), Some(child));
                            completed.set(true);
                        })
                        .register(DiscardCompletion);
                    assert_eq!(current.current(), Some(parent));
                    cx.waker().wake_by_ref();
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            }),
        )
        .observe(())
        .register(DiscardCompletion);
    executor
        .tasks()
        .task(sibling, async move {
            assert_eq!(sibling_tasks.current(), Some(sibling));
            sibling_completed.set(true);
        })
        .register(DiscardCompletion);
    assert_eq!(executor.tasks().current(), None);

    let _ = executor.execute_cycle();
    assert_eq!(executor.tasks().current(), None);
    let _ = executor.execute_cycle();

    assert_eq!(executor.tasks().current(), None);
    assert_eq!(polls.get(), 2);
    assert!(child_polled.get());
    assert!(sibling_polled.get());
    assert!(!executor.has_tasks());
}

#[test]
fn task_created_without_monitoring_emits_poll_events_after_recording_starts() {
    let _recording = RecorderGuard::new();
    seismograph::recorder(seismograph::recorder::Configuration::default());
    let runtime = seismograph_runtime::Runtime::builder("late-recording").build();
    let identity = TaskIdentity::from_location(std::panic::Location::caller());
    let mut executor = ExecutorBuilder::new().monitoring(runtime).build();
    let first = Rc::new(Cell::new(true));
    let first_poll = Rc::clone(&first);
    let future = poll_fn(move |cx| {
        if first_poll.replace(false) {
            cx.waker().wake_by_ref();
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    });
    let expected_future_size = std::mem::size_of_val(&future) as u64;
    executor.tasks().task(identity, future).register(DiscardCompletion);
    seismograph::recorder(seismograph::recorder::Configuration::default().runtime_tasks(seismograph::recorder::Policy::enabled()));

    let _ = executor.execute_cycle();
    let _ = executor.execute_cycle();

    let events = seismograph::recorder::current_thread_events()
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
            seismograph::recorder::event::EventKind::TaskPollStarted,
            seismograph::recorder::event::EventKind::TaskPollFinished,
            seismograph::recorder::event::EventKind::TaskReady,
            seismograph::recorder::event::EventKind::TaskPollStarted,
            seismograph::recorder::event::EventKind::TaskPollFinished,
            seismograph::recorder::event::EventKind::TaskCompleted,
        ]
    );
    assert_eq!(poll_finish_sizes, [expected_future_size, expected_future_size]);
}

#[test]
fn executor_records_non_empty_cycles_with_task_counts_and_skips_empty_cycles() {
    let _recording = RecorderGuard::new();
    seismograph::recorder(seismograph::recorder::Configuration::default().runtime_tasks(seismograph::recorder::Policy::enabled()));
    let runtime = seismograph_runtime::Runtime::builder("executor-cycles").build();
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
                TaskIdentity::from_location(std::panic::Location::caller()),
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
        .task(TaskIdentity::from_location(std::panic::Location::caller()), std::future::ready(()))
        .register(DiscardCompletion);
    let _ = executor.execute_cycle();

    // Cycle 4: empty cycle (0 new, 0 woken) emits no cycle events.
    let _ = executor.execute_cycle();

    let cycle_events = seismograph::recorder::current_thread_events()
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
    seismograph::recorder(seismograph::recorder::Configuration::default());
    let runtime = seismograph_runtime::Runtime::builder("disabled-executor-monitoring").build();
    let runtime_id = runtime.id();
    let identity = TaskIdentity::from_location(std::panic::Location::caller());
    let mut executor = ExecutorBuilder::new().monitoring(runtime).build();
    executor.tasks().task(identity, std::future::ready(())).register(DiscardCompletion);

    let _ = executor.execute_cycle();

    let events = seismograph::recorder::current_thread_events()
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
    seismograph::recorder({
        let mut updated = seismograph::recorder::Configuration::default();
        updated.policies.runtime_tasks = seismograph::recorder::Policy::enabled();
        updated
    });
    let runtime = seismograph_runtime::Runtime::builder("rejected-monitoring").build();
    let identity = TaskIdentity::from_location(std::panic::Location::caller());
    let mut monitoring = runtime.async_task(identity).unwrap();
    monitoring.spawned(seismograph_runtime::TaskProperties::default);
    let unspawned_identity = TaskIdentity::from_location(std::panic::Location::caller());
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

    let canceled = seismograph::recorder::current_thread_events()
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
    seismograph::recorder({
        let mut updated = seismograph::recorder::Configuration::default();
        updated.policies.runtime_tasks = seismograph::recorder::Policy::enabled();
        updated
    });
    let runtime = seismograph_runtime::Runtime::builder("explicit-monitoring").build();
    let identity = TaskIdentity::from_location(std::panic::Location::caller());
    let mut monitoring = runtime.async_task(identity).unwrap();
    monitoring.spawned(|| seismograph_runtime::TaskProperties::new().body_size(17));
    let mut executor = ExecutorBuilder::new().monitoring(runtime).build();
    let first = Rc::new(Cell::new(true));
    let first_poll = Rc::clone(&first);
    executor
        .tasks()
        .task(
            identity,
            poll_fn(move |cx| {
                if first_poll.replace(false) {
                    cx.waker().wake_by_ref();
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            }),
        )
        .monitor(monitoring)
        .register(DiscardCompletion);

    let before_poll = seismograph::recorder::current_thread_events()
        .unwrap()
        .into_iter()
        .filter(|event| event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
        .map(|event| event.kind)
        .collect::<Vec<_>>();
    assert_eq!(before_poll, [EventKind::TaskSpawned]);

    let _ = executor.execute_cycle();
    let _ = executor.execute_cycle();

    let kinds = seismograph::recorder::current_thread_events()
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
    seismograph::recorder({
        let mut updated = seismograph::recorder::Configuration::default();
        updated.policies.runtime_tasks = seismograph::recorder::Policy::enabled();
        updated
    });
    let runtime = seismograph_runtime::Runtime::builder("unspawned-monitoring").build();
    let identity = TaskIdentity::from_location(std::panic::Location::caller());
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
        seismograph::recorder::current_thread_events()
            .unwrap()
            .into_iter()
            .any(|event| event.kind == EventKind::TaskCanceled
                && event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
    );
}

#[test]
fn task_created_without_monitoring_records_cancellation_after_a_recorded_pending_poll() {
    let _recording = RecorderGuard::new();
    seismograph::recorder(seismograph::recorder::Configuration::default());
    let runtime = seismograph_runtime::Runtime::builder("late-recorded-cancellation").build();
    let identity = TaskIdentity::from_location(std::panic::Location::caller());
    let mut executor = ExecutorBuilder::new().monitoring(runtime).build();
    executor
        .tasks()
        .task(identity, std::future::pending::<()>())
        .register(DiscardCompletion);
    seismograph::recorder(seismograph::recorder::Configuration::default().runtime_tasks(seismograph::recorder::Policy::enabled()));

    let _ = executor.execute_cycle();
    executor.shutdown().trigger(ShutdownCause::default());
    let _ = executor.execute_cycle();

    let kinds = seismograph::recorder::current_thread_events()
        .unwrap()
        .into_iter()
        .filter(|event| event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
        .map(|event| event.kind)
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            seismograph::recorder::event::EventKind::TaskPollStarted,
            seismograph::recorder::event::EventKind::TaskPollFinished,
            seismograph::recorder::event::EventKind::TaskCanceled,
        ]
    );
}

#[test]
fn silent_poll_discards_ready_timestamp_before_recording_resumes() {
    let _recording = RecorderGuard::new();
    seismograph::recorder(seismograph::recorder::Configuration::default().runtime_tasks(seismograph::recorder::Policy::enabled()));
    let runtime = seismograph_runtime::Runtime::builder("silent-ready-discard").build();
    let identity = TaskIdentity::from_location(std::panic::Location::caller());
    let mut executor = ExecutorBuilder::new().monitoring(runtime).build();
    let polls = Rc::new(Cell::new(0));
    let observed_polls = Rc::clone(&polls);
    let captured = Rc::new(RefCell::new(None));
    let saved = Rc::clone(&captured);
    executor
        .tasks()
        .task(
            identity,
            poll_fn(move |cx| {
                let poll = observed_polls.get() + 1;
                observed_polls.set(poll);
                match poll {
                    1 => {
                        saved.borrow_mut().replace(cx.waker().clone());
                        Poll::Pending
                    }
                    2 => {
                        cx.waker().wake_by_ref();
                        Poll::Pending
                    }
                    _ => Poll::Ready(()),
                }
            }),
        )
        .register(DiscardCompletion);

    let _ = executor.execute_cycle();
    captured.borrow().as_ref().unwrap().wake_by_ref();
    seismograph::recorder(seismograph::recorder::Configuration::default());
    let _ = executor.execute_cycle();
    seismograph::recorder(seismograph::recorder::Configuration::default().runtime_tasks(seismograph::recorder::Policy::enabled()));
    let _ = executor.execute_cycle();

    let ready_events = seismograph::recorder::current_thread_events()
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
    seismograph::recorder(seismograph::recorder::Configuration::default().runtime_tasks(seismograph::recorder::Policy::enabled()));
    let runtime = seismograph_runtime::Runtime::builder("recording-toggle-cancellation").build();
    let identity = TaskIdentity::from_location(std::panic::Location::caller());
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
        !seismograph::recorder::current_thread_events()
            .unwrap()
            .into_iter()
            .any(|event| event.kind == EventKind::TaskCanceled
                && event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
    );

    seismograph::recorder(seismograph::recorder::Configuration::default());
    let _ = executor.execute_cycle();
    seismograph::recorder(seismograph::recorder::Configuration::default().runtime_tasks(seismograph::recorder::Policy::enabled()));
    let _ = executor.execute_cycle();
    executor.shutdown().trigger(ShutdownCause::default());
    let _ = executor.execute_cycle();

    let canceled = seismograph::recorder::current_thread_events()
        .unwrap()
        .into_iter()
        .filter(|event| event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
        .any(|event| event.kind == EventKind::TaskCanceled);
    assert!(canceled);
}

#[test]
fn silent_terminal_poll_enabling_recording_records_real_outcome() {
    let _recording = RecorderGuard::new();
    seismograph::recorder(seismograph::recorder::Configuration::default().runtime_tasks(seismograph::recorder::Policy::enabled()));
    let runtime = seismograph_runtime::Runtime::builder("silent-terminal-outcome").build();
    let completed_id = TaskIdentity::from_location(std::panic::Location::caller());
    let panicked_id = TaskIdentity::from_location(std::panic::Location::caller());
    let mut completed_monitoring = runtime.async_task(completed_id).unwrap();
    completed_monitoring.spawned(seismograph_runtime::TaskProperties::default);
    let mut panicked_monitoring = runtime.async_task(panicked_id).unwrap();
    panicked_monitoring.spawned(seismograph_runtime::TaskProperties::default);

    let mut executor = ExecutorBuilder::new().monitoring(runtime).panic_policy(PanicPolicy::IGNORE).build();
    executor
        .tasks()
        .task(
            completed_id,
            poll_fn(|_| {
                seismograph::recorder(
                    seismograph::recorder::Configuration::default().runtime_tasks(seismograph::recorder::Policy::enabled()),
                );
                Poll::Ready(())
            }),
        )
        .monitor(completed_monitoring)
        .register(DiscardCompletion);
    executor
        .tasks()
        .task(
            panicked_id,
            poll_fn(|_| -> Poll<()> {
                seismograph::recorder(
                    seismograph::recorder::Configuration::default().runtime_tasks(seismograph::recorder::Policy::enabled()),
                );
                panic!("silent terminal panic");
            }),
        )
        .monitor(panicked_monitoring)
        .register(DiscardCompletion);

    seismograph::recorder(seismograph::recorder::Configuration::default());
    seismograph::recorder::clear_buffers().unwrap();
    let _ = executor.execute_cycle();

    let events = seismograph::recorder::current_thread_events().unwrap();

    let kinds_for = |id: TaskIdentity| {
        events
            .iter()
            .filter(|event| event.runtime().is_some_and(|payload| payload.subject_id == id.id().get()))
            .map(|event| event.kind)
            .collect::<Vec<_>>()
    };
    assert_eq!(kinds_for(completed_id), [EventKind::TaskCompleted]);
    assert_eq!(kinds_for(panicked_id), [EventKind::TaskPanicked]);
}

#[test]
fn silent_first_poll_marks_later_recorded_poll_as_subsequent() {
    let _recording = RecorderGuard::new();
    seismograph::recorder(seismograph::recorder::Configuration::default().runtime_tasks(seismograph::recorder::Policy::enabled()));
    let runtime = seismograph_runtime::Runtime::builder("silent-first-poll").build();
    let task_id = TaskIdentity::from_location(std::panic::Location::caller());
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

    seismograph::recorder(seismograph::recorder::Configuration::default());
    seismograph::recorder::clear_buffers().unwrap();
    let _ = executor.execute_cycle();
    saved_waker.borrow_mut().take().unwrap().wake();

    // Resume recording before the second poll and verify it does not claim to be the first poll.
    seismograph::recorder(seismograph::recorder::Configuration::default().runtime_tasks(seismograph::recorder::Policy::enabled()));
    let _ = executor.execute_cycle();

    let events = seismograph::recorder::current_thread_events().unwrap();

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
    seismograph::recorder(seismograph::recorder::Configuration::default().runtime_tasks(seismograph::recorder::Policy::enabled()));
    let runtime = seismograph_runtime::Runtime::builder("recorded-initial-poll-markers").build();
    let monitored_id = TaskIdentity::from_location(std::panic::Location::caller());
    let unmonitored_id = TaskIdentity::from_location(std::panic::Location::caller());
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

    seismograph::recorder::clear_buffers().unwrap();
    let _ = executor.execute_cycle();
    saved_waker.borrow_mut().take().unwrap().wake();
    let _ = executor.execute_cycle();

    let events = seismograph::recorder::current_thread_events().unwrap();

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
    for (policy, expected_stack) in [
        (seismograph::recorder::Policy::enabled().capture_backtraces(true), true),
        (seismograph::recorder::Policy::enabled(), false),
    ] {
        seismograph::recorder(seismograph::recorder::Configuration::default());
        let runtime = seismograph_runtime::Runtime::builder("late-recorded-panic").build();
        let identity = TaskIdentity::from_location(std::panic::Location::caller());
        let mut executor = ExecutorBuilder::new().monitoring(runtime).panic_policy(PanicPolicy::IGNORE).build();
        executor
            .tasks()
            .task(identity, async { panic!("late recorded panic") })
            .register(DiscardCompletion);
        seismograph::recorder(seismograph::recorder::Configuration::default().runtime_tasks(policy));

        let _ = executor.execute_cycle();

        let event = seismograph::recorder::current_thread_events()
            .unwrap()
            .into_iter()
            .find(|event| {
                event.kind == EventKind::TaskPanicked && event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get())
            })
            .unwrap();
        assert_eq!(!event.call_stack.is_empty(), expected_stack);
    }
}

#[test]
fn current_identity_clears_after_task_panic_and_cancellation() {
    let mut executor = ExecutorBuilder::new().panic_policy(PanicPolicy::IGNORE).build();
    let identity = TaskIdentity::from_location(std::panic::Location::caller());
    let failed = Rc::new(Cell::new(false));
    let panicked = Rc::clone(&failed);
    let tasks = executor.tasks();
    executor
        .tasks()
        .task(
            identity,
            poll_fn(move |_| -> Poll<()> {
                assert_eq!(tasks.current(), Some(identity));
                panicked.set(true);
                panic!("task identity is cleared after a panic");
            }),
        )
        .register(DiscardCompletion);

    let _ = executor.execute_cycle();

    assert!(failed.get());
    assert_eq!(executor.tasks().current(), None);
    executor
        .tasks()
        .task(
            TaskIdentity::from_location(std::panic::Location::caller()),
            std::future::pending::<()>(),
        )
        .register(DiscardCompletion);
    let _ = executor.execute_cycle();
    executor.shutdown().trigger(ShutdownCause::default());
    let _ = executor.execute_cycle();
    assert_eq!(executor.tasks().current(), None);
    assert!(!executor.has_tasks());
}

#[test]
fn current_identity_clears_when_poll_instrumentation_unwinds() {
    struct PanickingInstrumentation(TaskIdentity, TaskSet);

    impl TaskObserver for PanickingInstrumentation {
        fn poll_start(&mut self) {
            assert_eq!(self.1.current(), Some(self.0));
            panic!("poll instrumentation unwinds");
        }
    }

    let mut executor = ExecutorBuilder::new().build();
    let identity = TaskIdentity::from_location(std::panic::Location::caller());
    executor
        .tasks()
        .task(identity, std::future::pending::<()>())
        .observe(PanickingInstrumentation(identity, executor.tasks()))
        .register(DiscardCompletion);

    let result = catch_unwind(std::panic::AssertUnwindSafe(|| executor.execute_cycle()));

    assert_eq!(*result.unwrap_err().downcast::<&str>().unwrap(), "poll instrumentation unwinds");
    assert_eq!(executor.tasks().current(), None);
}

#[test]
fn current_identity_belongs_to_the_task_set_instance() {
    let executor = ExecutorBuilder::new().build();
    let retired_tasks = executor.tasks();
    drop(executor);
    let mut executor = ExecutorBuilder::new().build();
    let tasks = executor.tasks();
    let identity = TaskIdentity::from_location(std::panic::Location::caller());
    let observed = Rc::new(Cell::new(false));
    let polled = Rc::clone(&observed);
    executor
        .tasks()
        .task(identity, async move {
            assert_eq!(retired_tasks.current(), None);
            assert_eq!(tasks.current(), Some(identity));
            polled.set(true);
        })
        .register(DiscardCompletion);

    let _ = executor.execute_cycle();

    assert!(observed.get());
    assert_eq!(executor.tasks().current(), None);
}

#[test]
fn panic_policy_is_configurable() {
    for (builder, shuts_down) in [
        (ExecutorBuilder::new(), true),
        (ExecutorBuilder::new().panic_policy(PanicPolicy::IGNORE), false),
    ] {
        let mut executor = builder.build();
        executor
            .tasks()
            .task(
                TaskIdentity::from_location(std::panic::Location::caller()),
                poll_fn(|_| -> Poll<()> { panic!("configured panic policy") }),
            )
            .register(DiscardCompletion);

        _ = executor.execute_cycle();

        assert_eq!(executor.shutdown().is_triggered(), shuts_down);
    }
}

struct PollOutcomes {
    starts: Rc<Cell<usize>>,
    outcomes: Rc<RefCell<Vec<Poll<()>>>>,
}

impl TaskObserver for PollOutcomes {
    fn poll_start(&mut self) {
        self.starts.set(self.starts.get() + 1);
    }

    fn poll_end(&mut self, outcome: Poll<()>) {
        self.outcomes.borrow_mut().push(outcome);
    }
}

#[test]
fn task_observer_receives_each_poll_outcome() {
    let mut executor = ExecutorBuilder::new().build();
    let starts = Rc::new(Cell::new(0));
    let outcomes = Rc::new(RefCell::new(Vec::new()));
    let mut first = true;
    executor
        .tasks()
        .task(
            TaskIdentity::from_location(std::panic::Location::caller()),
            poll_fn(move |cx| {
                if first {
                    first = false;
                    cx.waker().wake_by_ref();
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            }),
        )
        .observe(PollOutcomes {
            starts: Rc::clone(&starts),
            outcomes: Rc::clone(&outcomes),
        })
        .register(DiscardCompletion);

    _ = executor.execute_cycle();
    _ = executor.execute_cycle();

    assert_eq!(starts.get(), 2);
    assert_eq!(*outcomes.borrow(), [Poll::Pending, Poll::Ready(())]);
}

#[test]
fn configured_thread_must_identify_the_current_thread() {
    let foreign_id = std::thread::spawn(|| std::thread::current().id()).join().unwrap();
    let thread = thread_aware_core::__private::v1::new_thread(
        thread_aware_core::__private::v1::new_owner(),
        foreign_id,
        thread_aware_core::__private::v1::new_numa_node(0),
    );

    catch_unwind(|| ExecutorBuilder::new().thread(thread).build()).unwrap_err();
}

#[test]
fn configured_current_thread_builds_the_executor() {
    let thread = thread_aware_core::__private::v1::new_thread(
        thread_aware_core::__private::v1::new_owner(),
        std::thread::current().id(),
        thread_aware_core::__private::v1::new_numa_node(0),
    );

    drop(ExecutorBuilder::new().thread(thread).build());
}

struct PanicOnce(Arc<AtomicUsize>);

#[cfg(test)]
impl Drop for PanicOnce {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
        panic!("panic payload destructor");
    }
}

#[test]
fn captured_panic_with_panicking_destructor_is_discarded() {
    let drops = Arc::new(AtomicUsize::new(0));
    let result = catch_unwind(std::panic::AssertUnwindSafe({
        let drops = Arc::clone(&drops);
        move || discard_task_panic_payload(Box::new(PanicOnce(drops)))
    }));

    result.unwrap();
    assert_eq!(drops.load(Ordering::Relaxed), 1);
}
