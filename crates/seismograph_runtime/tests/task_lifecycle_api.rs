// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public task lifecycle API contracts.

#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

use std::sync::Mutex;

use seismograph::recorder::event::{Event, EventKind, EventTimestamp};
use seismograph::recorder::{Configuration, Policy};
use seismograph::snapshot::SnapshotOptions;
use seismograph_runtime::{Runtime, TaskIdentity, TaskOutcome, TaskProperties};

static RECORDING: Mutex<()> = Mutex::new(());

fn identity() -> TaskIdentity {
    TaskIdentity::from_location(std::panic::Location::caller())
}

fn enable_recording() {
    seismograph::recorder(Configuration {
        runtime_tasks: Policy::all(false),
        ..Configuration::default()
    });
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

#[test]
fn async_task_records_direct_lifecycle_methods_on_the_current_thread() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("async-lifecycle").build();
    let identity = identity();
    let mut task = runtime.async_task(identity).unwrap();

    task.spawned(|| TaskProperties::new().body_size(64));
    task.enqueued(3);
    task.materialized();
    task.poll_started();
    task.poll_finished();
    task.ready(EventTimestamp::from_ticks(1));
    task.poll_started();
    task.poll_finished();
    task.complete(TaskOutcome::Completed);

    let events = runtime_events(runtime.id())
        .into_iter()
        .filter(|event| {
            matches!(
                event.kind,
                EventKind::TaskSpawned
                    | EventKind::TaskEnqueued
                    | EventKind::TaskMaterialized
                    | EventKind::TaskPollStarted
                    | EventKind::TaskPollFinished
                    | EventKind::TaskReady
                    | EventKind::TaskCompleted
            )
        })
        .collect::<Vec<_>>();
    seismograph::recorder(Configuration::default());

    assert_eq!(
        events.iter().map(|event| event.kind).collect::<Vec<_>>(),
        [
            EventKind::TaskSpawned,
            EventKind::TaskEnqueued,
            EventKind::TaskMaterialized,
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
        event
            .runtime()
            .is_some_and(|payload| payload.subject_id == identity.id().get() && payload.type_id == Some(identity.descriptor()))
    }));
}

#[test]
fn blocking_task_records_execution_and_terminal_outcome_on_the_current_thread() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("blocking-lifecycle").build();
    let identity = identity();
    let mut task = runtime.blocking_task(identity).unwrap();

    task.spawned(|| TaskProperties::new().body_size(32));
    task.enqueued(5);
    task.started();
    task.complete(TaskOutcome::Panicked);

    let events = runtime_events(runtime.id())
        .into_iter()
        .filter(|event| {
            matches!(
                event.kind,
                EventKind::BlockingTaskSpawned
                    | EventKind::BlockingTaskEnqueued
                    | EventKind::BlockingTaskStarted
                    | EventKind::BlockingTaskPanicked
            )
        })
        .collect::<Vec<_>>();
    seismograph::recorder(Configuration::default());

    assert_eq!(
        events.iter().map(|event| event.kind).collect::<Vec<_>>(),
        [
            EventKind::BlockingTaskSpawned,
            EventKind::BlockingTaskEnqueued,
            EventKind::BlockingTaskStarted,
            EventKind::BlockingTaskPanicked,
        ]
    );
    assert!(events.iter().all(|event| event.thread_id == events[0].thread_id));
}

#[test]
fn dropping_an_unfinished_spawned_task_records_one_cancellation() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("cancellation").build();
    let identity = identity();
    let mut task = runtime.async_task(identity).unwrap();
    task.spawned(TaskProperties::default);
    drop(task);

    let cancellations = runtime_events(runtime.id())
        .into_iter()
        .filter(|event| {
            event.kind == EventKind::TaskCanceled && event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get())
        })
        .count();
    seismograph::recorder(Configuration::default());

    assert_eq!(cancellations, 1);
}

#[test]
fn a_task_can_record_a_poll_without_a_spawn() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("late-recording").build();
    let identity = identity();
    let mut task = runtime.async_task(identity).unwrap();
    task.poll_started();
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
        [EventKind::TaskPollStarted, EventKind::TaskPollFinished, EventKind::TaskCompleted]
    );
}

#[test]
fn task_creation_returns_none_while_recording_is_off() {
    let _recording = RECORDING.lock().unwrap();
    seismograph::recorder(Configuration::default());
    let runtime = Runtime::builder("disabled-recording").build();

    assert!(runtime.async_task(identity()).is_none());
    assert!(runtime.blocking_task(identity()).is_none());
}

#[test]
fn lifecycle_observations_accept_missing_and_repeated_boundaries() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("partial-observations").build();
    let identity = identity();
    let mut task = runtime.async_task(identity).unwrap();

    task.poll_finished();
    task.poll_started();
    task.poll_started();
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

    assert_eq!(events.len(), 4);
    assert!(events.iter().all(|event| event.thread_id == events[0].thread_id));
}
