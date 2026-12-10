// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public task lifecycle API contracts.

#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

use std::sync::Mutex;

use seismograph::recorder::event::{Event, EventKind, EventTimestamp};
use seismograph::recorder::{Configuration, Policy};
use seismograph::snapshot::{EventBufferDisposition, SnapshotOptions};
use seismograph_runtime::{CycleProperties, Runtime, TaskIdentity, TaskOutcome, TaskProperties};

static RECORDING: Mutex<()> = Mutex::new(());

#[track_caller]
fn identity() -> TaskIdentity {
    TaskIdentity::from_location(std::panic::Location::caller())
}

fn enable_recording() {
    seismograph::recorder(Configuration::new().runtime_tasks(Policy::enabled()));
}

fn enable_recording_with_backtraces() {
    seismograph::recorder(Configuration::new().runtime_tasks(Policy::enabled().capture_backtraces(true)));
}

fn runtime_events(runtime: seismograph::recorder::runtime::RuntimeId) -> Vec<Event> {
    let bytes = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    seismograph::snapshot::decode(bytes.as_bytes())
        .unwrap()
        .events
        .events
        .into_iter()
        .filter(|event| event.runtime().is_some_and(|payload| payload.runtime_id == runtime))
        .collect()
}

fn assert_task_event(event: &Event, identity: TaskIdentity, related_id: u64, value_0: u64, value_1: u64) {
    let payload = event.runtime().unwrap();
    assert_eq!(event.location, Some(seismograph::Location::from(identity.location())));
    assert_eq!(
        (payload.subject_id, payload.related_id, payload.value_0, payload.value_1),
        (identity.id().get(), related_id, value_0, value_1)
    );
}

#[test]
fn async_task_records_direct_lifecycle_methods_on_the_current_thread() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("async-lifecycle").build();
    let parent = identity();
    let identity = identity();
    let mut task = runtime.async_task(identity).unwrap();

    task.spawned(|| TaskProperties::new().body_size(64).parent(parent.id()));
    task.poll_started(true);
    task.poll_finished();
    task.ready(EventTimestamp::from_ticks(1));
    task.poll_started(false);
    task.poll_finished();
    task.complete(TaskOutcome::Completed);
    drop(task);

    let events = runtime_events(runtime.id())
        .into_iter()
        .filter(|event| {
            matches!(
                event.kind,
                EventKind::TaskSpawned
                    | EventKind::TaskPollStarted
                    | EventKind::TaskPollFinished
                    | EventKind::TaskReady
                    | EventKind::TaskCompleted
                    | EventKind::TaskCanceled
            )
        })
        .collect::<Vec<_>>();
    seismograph::recorder(Configuration::default());

    assert_eq!(
        events.iter().map(|event| event.kind).collect::<Vec<_>>(),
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
    assert!(events.iter().all(|event| event.thread_id == events[0].thread_id));
    assert!(events.iter().all(|event| {
        event.location == Some(seismograph::Location::from(identity.location()))
            && event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get())
    }));
    assert_task_event(&events[0], identity, parent.id().get(), 64, 0);
    assert_task_event(&events[1], identity, 0, 0, 1);
    assert_task_event(&events[2], identity, 0, 64, 0);
    assert_task_event(&events[3], identity, 0, 0, 0);
    assert_task_event(
        &events[4],
        identity,
        0,
        events[4]
            .timestamp
            .ticks()
            .saturating_sub(events[3].timestamp.max(events[2].timestamp).ticks()),
        0,
    );
    assert_task_event(&events[5], identity, 0, 64, 0);
    assert_task_event(&events[6], identity, 0, 0, 0);
    assert_eq!(events[5].timestamp, events[6].timestamp);
}

#[test]
fn blocking_task_records_execution_and_terminal_outcome_on_the_current_thread() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording_with_backtraces();
    let runtime = Runtime::builder("blocking-lifecycle").build();
    let parent = identity();
    let blocking_identity = identity();
    let mut task = runtime.blocking_task(blocking_identity).unwrap();
    assert_eq!(task.identity(), blocking_identity);

    task.spawned(|| TaskProperties::new().body_size(32).parent(parent.id()));
    task.started();
    task.complete(TaskOutcome::Panicked);
    drop(task);
    let completed_identity = identity();
    let mut completed = runtime.blocking_task(completed_identity).unwrap();
    completed.started();
    completed.complete(TaskOutcome::Completed);

    let all_events = runtime_events(runtime.id());
    let events = all_events
        .iter()
        .filter(|event| {
            event
                .runtime()
                .is_some_and(|payload| payload.subject_id == blocking_identity.id().get())
        })
        .collect::<Vec<_>>();
    seismograph::recorder(Configuration::default());

    assert_eq!(
        events.iter().map(|event| event.kind).collect::<Vec<_>>(),
        [
            EventKind::BlockingTaskSpawned,
            EventKind::BlockingTaskStarted,
            EventKind::BlockingTaskPanicked,
        ]
    );
    assert!(events.iter().all(|event| event.thread_id == events[0].thread_id));
    assert_task_event(events[0], blocking_identity, parent.id().get(), 32, 0);
    assert_task_event(events[1], blocking_identity, 0, 0, 32);
    assert_task_event(
        events[2],
        blocking_identity,
        0,
        events[2].timestamp.ticks().saturating_sub(events[1].timestamp.ticks()),
        0,
    );
    assert!(!events[2].call_stack.is_empty());
    assert!(!all_events.iter().any(|event| {
        event.kind == EventKind::BlockingTaskCanceled
            && event
                .runtime()
                .is_some_and(|payload| payload.subject_id == blocking_identity.id().get())
    }));
    let completed = all_events
        .iter()
        .find(|event| {
            event.kind == EventKind::BlockingTaskCompleted
                && event
                    .runtime()
                    .is_some_and(|payload| payload.subject_id == completed_identity.id().get())
        })
        .unwrap();
    assert!(completed.call_stack.is_empty());
}

#[test]
fn recording_policy_changes_preserve_partial_blocking_lifecycles() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("blocking-policy-changes").build();
    let take_event_kinds = |identity: TaskIdentity| {
        let bytes = seismograph::snapshot(SnapshotOptions::new().event_buffers(EventBufferDisposition::Stop)).unwrap();
        seismograph::snapshot::decode(bytes.as_bytes())
            .unwrap()
            .events
            .events
            .into_iter()
            .filter(|event| event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
            .map(|event| event.kind)
            .collect::<Vec<_>>()
    };

    let queued_identity = identity();
    let mut queued = runtime.blocking_task(queued_identity).unwrap();
    queued.spawned(|| TaskProperties::new().body_size(1));
    let queued_kinds = take_event_kinds(queued_identity);
    queued.started();
    queued.complete(TaskOutcome::Completed);

    enable_recording();
    let started_identity = identity();
    let mut started = runtime.blocking_task(started_identity).unwrap();
    started.spawned(|| TaskProperties::new().body_size(1));
    started.started();
    let started_kinds = take_event_kinds(started_identity);
    started.complete(TaskOutcome::Completed);

    enable_recording();
    let canceled_identity = identity();
    let mut canceled = runtime.blocking_task(canceled_identity).unwrap();
    canceled.spawned(|| TaskProperties::new().body_size(1));
    canceled.started();
    drop(canceled);
    let canceled_kinds = take_event_kinds(canceled_identity);

    enable_recording();
    let completed_identity = identity();
    let mut completed = runtime.blocking_task(completed_identity).unwrap();
    completed.spawned(|| TaskProperties::new().body_size(1));
    completed.started();
    completed.complete(TaskOutcome::Completed);
    let completed_kinds = take_event_kinds(completed_identity);

    assert!(runtime.blocking_task(identity()).is_none());
    assert_eq!(queued_kinds, [EventKind::BlockingTaskSpawned]);
    assert_eq!(started_kinds, [EventKind::BlockingTaskSpawned, EventKind::BlockingTaskStarted]);
    assert_eq!(
        canceled_kinds,
        [
            EventKind::BlockingTaskSpawned,
            EventKind::BlockingTaskStarted,
            EventKind::BlockingTaskCanceled,
        ]
    );
    assert_eq!(
        completed_kinds,
        [
            EventKind::BlockingTaskSpawned,
            EventKind::BlockingTaskStarted,
            EventKind::BlockingTaskCompleted,
        ]
    );
}

#[test]
fn dropping_an_unfinished_spawned_task_records_one_cancellation() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("cancellation").build();
    let async_identity = identity();
    let mut task = runtime.async_task(async_identity).unwrap();
    task.spawned(TaskProperties::default);
    drop(task);
    let blocking_identity = identity();
    let mut task = runtime.blocking_task(blocking_identity).unwrap();
    task.spawned(|| TaskProperties::new().body_size(7));
    drop(task);

    let events = runtime_events(runtime.id());
    let cancellations = events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TaskCanceled | EventKind::BlockingTaskCanceled))
        .collect::<Vec<_>>();
    seismograph::recorder(Configuration::default());

    assert_eq!(cancellations.len(), 2);
    assert_task_event(cancellations[0], async_identity, 0, 0, 0);
    assert_task_event(cancellations[1], blocking_identity, 0, 0, 0);
    let blocking = events
        .iter()
        .filter(|event| {
            event
                .runtime()
                .is_some_and(|payload| payload.subject_id == blocking_identity.id().get())
        })
        .collect::<Vec<_>>();
    assert_eq!(
        blocking.iter().map(|event| event.kind).collect::<Vec<_>>(),
        [EventKind::BlockingTaskSpawned, EventKind::BlockingTaskCanceled]
    );
    assert_task_event(blocking[0], blocking_identity, 0, 7, 0);
}

#[test]
fn a_task_can_record_a_poll_without_a_spawn() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("late-recording").build();
    let identity = identity();
    let mut task = runtime.async_task(identity).unwrap();
    task.set_body_size(48);
    task.poll_started(false);
    task.poll_finished();
    task.complete(TaskOutcome::Completed);

    let events = runtime_events(runtime.id())
        .into_iter()
        .filter(|event| event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
        .collect::<Vec<_>>();
    let kinds = events.iter().map(|event| event.kind).collect::<Vec<_>>();
    seismograph::recorder(Configuration::default());

    assert_eq!(
        kinds,
        [EventKind::TaskPollStarted, EventKind::TaskPollFinished, EventKind::TaskCompleted]
    );
    assert_task_event(&events[1], identity, 0, 48, 0);
}

#[test]
fn task_creation_returns_none_while_recording_is_off() {
    let _recording = RECORDING.lock().unwrap();
    seismograph::recorder(Configuration::default());
    let runtime = Runtime::builder("disabled-recording").build();

    assert!(runtime.async_task(identity()).is_none());
    assert!(runtime.blocking_task(identity()).is_none());

    enable_recording();
    let disabled = Runtime::disabled("disabled-runtime");
    assert!(!disabled.is_recording());
    assert!(disabled.async_task(identity()).is_none());
    assert!(disabled.blocking_task(identity()).is_none());
    assert!(runtime_events(disabled.id()).is_empty());
    seismograph::recorder(Configuration::default());
}

#[test]
fn task_creation_keeps_identity_and_disabled_spawn_properties_stay_lazy() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("task-locations").build();
    let async_identity = identity();
    let blocking_identity = identity();
    let mut task = runtime.async_task(async_identity).unwrap();
    drop(runtime.blocking_task(blocking_identity).unwrap());
    assert!(!seismograph::recorder::current_thread_events().unwrap().into_iter().any(|event| {
        event.kind == EventKind::BlockingTaskCanceled
            && event
                .runtime()
                .is_some_and(|payload| payload.subject_id == blocking_identity.id().get())
    }));
    assert_eq!(task.identity(), async_identity);

    seismograph::recorder(Configuration::default());
    let property_calls = std::cell::Cell::new(0);
    task.spawned(|| {
        property_calls.set(property_calls.get() + 1);
        TaskProperties::new().body_size(9)
    });
    assert_eq!(property_calls.get(), 0);
    let disabled_blocking_identity = identity();
    let mut blocking = runtime.blocking_task(disabled_blocking_identity).unwrap_or_else(|| {
        enable_recording();
        runtime.blocking_task(disabled_blocking_identity).unwrap()
    });
    seismograph::recorder(Configuration::default());
    blocking.spawned(|| {
        property_calls.set(property_calls.get() + 1);
        TaskProperties::new().body_size(10)
    });
    assert_eq!(property_calls.get(), 0);

    enable_recording();
    drop(task);
    drop(blocking);
    let events = runtime_events(runtime.id());
    assert!(!events.iter().any(|event| {
        event.kind == EventKind::BlockingTaskCanceled
            && event
                .runtime()
                .is_some_and(|payload| payload.subject_id == blocking_identity.id().get())
    }));
    let cancellation = events
        .iter()
        .find(|event| {
            event.kind == EventKind::TaskCanceled
                && event
                    .runtime()
                    .is_some_and(|payload| payload.subject_id == async_identity.id().get())
        })
        .unwrap();
    let blocking_cancellation = events
        .iter()
        .find(|event| {
            event.kind == EventKind::BlockingTaskCanceled
                && event
                    .runtime()
                    .is_some_and(|payload| payload.subject_id == disabled_blocking_identity.id().get())
        })
        .unwrap();
    seismograph::recorder(Configuration::default());
    assert_task_event(cancellation, async_identity, 0, 0, 0);
    assert_task_event(blocking_cancellation, disabled_blocking_identity, 0, 0, 0);
}

#[test]
fn lifecycle_observations_accept_missing_and_repeated_boundaries() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("partial-observations").build();
    let identity = identity();
    let mut task = runtime.async_task(identity).unwrap();

    task.poll_finished();
    task.poll_started(false);
    task.poll_started(false);
    task.poll_finished();
    task.complete(TaskOutcome::Completed);

    let kinds = runtime_events(runtime.id())
        .into_iter()
        .filter(|event| event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
        .map(|event| event.kind)
        .collect::<Vec<_>>();
    seismograph::recorder(Configuration::default());

    assert_eq!(
        kinds,
        [
            EventKind::TaskPollFinished,
            EventKind::TaskPollStarted,
            EventKind::TaskPollStarted,
            EventKind::TaskPollFinished,
            EventKind::TaskCompleted,
        ]
    );
}

#[test]
fn default_queue_and_ready_boundaries_preserve_zero_measurements() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("default-boundaries").build();
    let async_identity = identity();
    let mut task = runtime.async_task(async_identity).unwrap();
    task.spawned(TaskProperties::default);
    task.ready(EventTimestamp::from_ticks(u64::MAX));
    task.poll_finished();
    task.poll_started(false);
    task.complete(TaskOutcome::Cancelled);

    let blocking_identity = identity();
    let mut task = runtime.blocking_task(blocking_identity).unwrap();
    task.started();
    task.complete(TaskOutcome::Completed);

    let events = runtime_events(runtime.id());
    seismograph::recorder(Configuration::default());
    let for_task = |identity: TaskIdentity| {
        events
            .iter()
            .filter(|event| event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
            .collect::<Vec<_>>()
    };
    let async_events = for_task(async_identity);
    assert_eq!(
        async_events.iter().map(|event| event.kind).collect::<Vec<_>>(),
        [
            EventKind::TaskSpawned,
            EventKind::TaskReady,
            EventKind::TaskPollFinished,
            EventKind::TaskPollStarted,
            EventKind::TaskCanceled,
        ]
    );
    assert_task_event(async_events[0], async_identity, 0, 0, 0);
    assert_task_event(async_events[3], async_identity, 0, 0, 0);

    let blocking_events = for_task(blocking_identity);
    assert_task_event(blocking_events[0], blocking_identity, 0, 0, 0);
    assert_task_event(
        blocking_events[1],
        blocking_identity,
        0,
        blocking_events[1]
            .timestamp
            .ticks()
            .saturating_sub(blocking_events[0].timestamp.ticks()),
        0,
    );
}

#[test]
fn runtime_events_follow_the_recorder_backtrace_policy() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording_with_backtraces();
    let runtime = Runtime::builder("async-panic").build();
    let panicked_identity = identity();
    let completed_identity = identity();

    runtime.async_task(panicked_identity).unwrap().complete(TaskOutcome::Panicked);
    runtime.async_task(completed_identity).unwrap().complete(TaskOutcome::Completed);

    let events = runtime_events(runtime.id());
    let event = events
        .iter()
        .into_iter()
        .find(|event| {
            event.kind == EventKind::TaskPanicked
                && event
                    .runtime()
                    .is_some_and(|payload| payload.subject_id == panicked_identity.id().get())
        })
        .unwrap();
    let completed = events
        .iter()
        .find(|event| {
            event.kind == EventKind::TaskCompleted
                && event
                    .runtime()
                    .is_some_and(|payload| payload.subject_id == completed_identity.id().get())
        })
        .unwrap();
    seismograph::recorder(Configuration::default());
    assert_task_event(event, panicked_identity, 0, 0, 0);
    assert!(!event.call_stack.is_empty());
    assert!(completed.call_stack.is_empty());
}

#[test]
fn runtime_thread_events_use_the_current_recorder_thread() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("thread-events").build();

    runtime.thread_started();
    runtime.thread_parked();
    runtime.thread_unparked();
    runtime.thread_stopped();

    let events = runtime_events(runtime.id())
        .into_iter()
        .filter(|event| {
            matches!(
                event.kind,
                EventKind::WorkerStarted | EventKind::WorkerParked | EventKind::WorkerUnparked | EventKind::WorkerStopped
            )
        })
        .collect::<Vec<_>>();
    seismograph::recorder(Configuration::default());

    assert_eq!(
        events.iter().map(|event| event.kind).collect::<Vec<_>>(),
        [
            EventKind::WorkerStarted,
            EventKind::WorkerParked,
            EventKind::WorkerUnparked,
            EventKind::WorkerStopped,
        ]
    );
    assert!(events.iter().all(|event| event.thread_id == events[0].thread_id));
    assert!(events.iter().all(|event| {
        event
            .runtime()
            .is_some_and(|payload| payload.subject_id == 0 && payload.related_id == 0 && payload.value_0 == 0 && payload.value_1 == 0)
    }));
}

#[test]
fn runtime_cycle_events_record_start_and_task_counts_on_finish() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("cycle-events").build();
    let disabled = Runtime::disabled("disabled-cycle-events");

    runtime.cycle_started(CycleProperties::new().new_tasks(7).woken_tasks(11));
    runtime.cycle_finished(CycleProperties::new().new_tasks(3).woken_tasks(5));
    disabled.cycle_started(CycleProperties::new().new_tasks(1).woken_tasks(2));
    disabled.cycle_finished(CycleProperties::new().new_tasks(1).woken_tasks(2));

    let events = runtime_events(runtime.id())
        .into_iter()
        .filter(|event| matches!(event.kind, EventKind::WorkerCycleStarted | EventKind::WorkerCycleFinished))
        .collect::<Vec<_>>();
    let disabled_events = runtime_events(disabled.id());
    seismograph::recorder(Configuration::default());

    assert!(disabled_events.is_empty());
    assert_eq!(
        events.iter().map(|event| event.kind).collect::<Vec<_>>(),
        [EventKind::WorkerCycleStarted, EventKind::WorkerCycleFinished]
    );
    assert_eq!(events[0].thread_id, events[1].thread_id);
    assert!(events[1].timestamp >= events[0].timestamp);
    let started = events[0].runtime().unwrap();
    let finished = events[1].runtime().unwrap();
    assert_eq!(
        (started.subject_id, started.related_id, started.value_0, started.value_1),
        (0, 0, 0, 0)
    );
    assert_eq!(
        (finished.subject_id, finished.related_id, finished.value_0, finished.value_1),
        (0, 0, 3, 5)
    );
}

#[test]
fn runtime_stopping_and_stop_are_idempotent_and_record_exact_events() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("runtime-lifecycle").build();

    runtime.stopping();
    runtime.stopping();
    let stopping = runtime.capture();
    assert_eq!(stopping.state, seismograph_runtime::snapshot::RuntimeState::Stopping);
    assert_eq!(stopping.retired_at, None);
    runtime.stop();
    runtime.stop();
    let stopped = runtime.capture();
    assert_eq!(stopped.state, seismograph_runtime::snapshot::RuntimeState::Stopped);
    assert!(stopped.retired_at.is_some());

    let events = runtime_events(runtime.id())
        .into_iter()
        .filter(|event| {
            matches!(
                event.kind,
                EventKind::RuntimeCreated | EventKind::RuntimeStopping | EventKind::RuntimeStopped
            )
        })
        .collect::<Vec<_>>();
    seismograph::recorder(Configuration::default());

    assert_eq!(
        events.iter().map(|event| event.kind).collect::<Vec<_>>(),
        [EventKind::RuntimeCreated, EventKind::RuntimeStopping, EventKind::RuntimeStopped]
    );
    assert!(events.iter().all(|event| {
        event
            .runtime()
            .is_some_and(|payload| payload.subject_id == 0 && payload.related_id == 0 && payload.value_0 == 0 && payload.value_1 == 0)
    }));
}

#[test]
fn task_handles_skip_events_after_recording_turns_off() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("disabled-mid-task").build();
    let async_id = identity();
    let blocking_id = identity();
    let mut async_task = runtime.async_task(async_id).unwrap();
    let mut blocking_task = runtime.blocking_task(blocking_id).unwrap();

    seismograph::recorder(Configuration::default());
    seismograph::recorder::clear_buffers().unwrap();

    async_task.poll_started(true);
    async_task.poll_finished();
    async_task.complete(TaskOutcome::Completed);

    blocking_task.started();
    blocking_task.complete(TaskOutcome::Completed);

    assert!(runtime_events(runtime.id()).is_empty());
}

#[test]
fn disabled_transitions_do_not_retain_timestamps_after_recording_resumes() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("disabled-timestamp-guards").build();
    let blocking_id = identity();
    let async_id = identity();
    let mut blocking_task = runtime.blocking_task(blocking_id).unwrap();
    let mut async_task = runtime.async_task(async_id).unwrap();

    seismograph::recorder(Configuration::default());
    seismograph::recorder::clear_buffers().unwrap();

    blocking_task.started();
    async_task.poll_finished();
    let disabled_at = EventTimestamp::now();
    while EventTimestamp::now() <= disabled_at {
        std::thread::yield_now();
    }

    enable_recording();
    let resumed_at = EventTimestamp::now();
    blocking_task.complete(TaskOutcome::Completed);
    async_task.complete(TaskOutcome::Completed);

    let events = runtime_events(runtime.id());
    seismograph::recorder(Configuration::default());

    let blocking_completed = events
        .iter()
        .find(|event| {
            event.kind == EventKind::BlockingTaskCompleted
                && event.runtime().is_some_and(|payload| payload.subject_id == blocking_id.id().get())
        })
        .unwrap();
    assert_task_event(blocking_completed, blocking_id, 0, 0, 0);

    let async_completed = events
        .iter()
        .find(|event| {
            event.kind == EventKind::TaskCompleted && event.runtime().is_some_and(|payload| payload.subject_id == async_id.id().get())
        })
        .unwrap();
    assert!(async_completed.timestamp >= resumed_at);
}

#[test]
fn unrecorded_poll_finish_clears_previous_poll_finish_timestamp() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("stale-poll-finish").build();
    let async_id = identity();
    let mut task = runtime.async_task(async_id).unwrap();

    task.poll_started(true);
    task.poll_finished();
    let first_poll_finished_at = EventTimestamp::now();

    seismograph::recorder(Configuration::default());
    task.poll_finished();
    while EventTimestamp::now() <= first_poll_finished_at {
        std::thread::yield_now();
    }

    enable_recording();
    let resumed_at = EventTimestamp::now();
    task.complete(TaskOutcome::Completed);

    let events = runtime_events(runtime.id());
    seismograph::recorder(Configuration::default());

    let completed = events
        .iter()
        .find(|event| {
            event.kind == EventKind::TaskCompleted && event.runtime().is_some_and(|payload| payload.subject_id == async_id.id().get())
        })
        .unwrap();
    assert!(completed.timestamp >= resumed_at);
}

#[test]
fn runtime_snapshot_constructors_configure_all_fields() {
    let runtime_id = seismograph::recorder::runtime::RuntimeId::from_raw(5).unwrap();
    let runtime = seismograph_runtime::snapshot::Runtime::new(runtime_id, "api")
        .lifecycle_backtraces(seismograph::recorder::event::BacktraceCapture::Never)
        .state(seismograph_runtime::snapshot::RuntimeState::Stopped)
        .created_at(EventTimestamp::from_ticks(10))
        .retired_at(EventTimestamp::from_ticks(20));
    let snapshot = seismograph_runtime::snapshot::Snapshot::new().runtimes(vec![runtime]);

    assert_eq!(snapshot.runtimes.len(), 1);
    assert_eq!(snapshot.runtimes[0].id, runtime_id);
    assert_eq!(snapshot.runtimes[0].name, "api");
    assert_eq!(
        snapshot.runtimes[0].lifecycle_backtraces,
        seismograph::recorder::event::BacktraceCapture::Never
    );
    assert_eq!(snapshot.runtimes[0].state, seismograph_runtime::snapshot::RuntimeState::Stopped);
    assert_eq!(snapshot.runtimes[0].created_at, EventTimestamp::from_ticks(10));
    assert_eq!(snapshot.runtimes[0].retired_at, Some(EventTimestamp::from_ticks(20)));
}

#[test]
fn runtime_lifecycle_events_attach_caller_locations() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let build_line = line!() + 1;
    let runtime = Runtime::builder("locations-on").build();
    let start_line = line!() + 1;
    runtime.thread_started();
    let cycle_start_line = line!() + 1;
    runtime.cycle_started(CycleProperties::new());
    let cycle_finish_line = line!() + 1;
    runtime.cycle_finished(CycleProperties::new());
    let stopping_line = line!() + 1;
    runtime.stopping();
    let stop_line = line!() + 1;
    runtime.stop();
    let events = runtime_events(runtime.id());
    seismograph::recorder(Configuration::default());

    let line_for = |kind| {
        events
            .iter()
            .find(|event| event.kind == kind)
            .and_then(|event| event.location.as_ref())
            .map(|location| (location.file(), location.line()))
    };
    assert_eq!(line_for(EventKind::RuntimeCreated), Some((file!(), build_line)));
    assert_eq!(line_for(EventKind::WorkerStarted), Some((file!(), start_line)));
    assert_eq!(line_for(EventKind::WorkerCycleStarted), Some((file!(), cycle_start_line)));
    assert_eq!(line_for(EventKind::WorkerCycleFinished), Some((file!(), cycle_finish_line)));
    assert_eq!(line_for(EventKind::RuntimeStopping), Some((file!(), stopping_line)));
    assert_eq!(line_for(EventKind::RuntimeStopped), Some((file!(), stop_line)));

    enable_recording();
    let dropped = Runtime::builder("dropped-without-stop").build();
    let dropped_id = dropped.id();
    drop(dropped);
    let dropped_events = runtime_events(dropped_id);
    seismograph::recorder(Configuration::default());
    let stopped = dropped_events.iter().find(|event| event.kind == EventKind::RuntimeStopped).unwrap();
    assert_eq!(stopped.location, None);
}
