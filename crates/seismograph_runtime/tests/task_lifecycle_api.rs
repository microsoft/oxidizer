// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public task lifecycle API contracts.

use std::cell::Cell;
use std::sync::Mutex;

use seismograph::recorder::event::{EventKind, EventTimestamp};
use seismograph::recorder::{Configuration, Policy};
use seismograph::snapshot::SnapshotOptions;
use seismograph_runtime::{Runtime, TaskIdentity, TaskOutcome, TaskProperties, WorkerMetadata, WorkerRole};

static RECORDING: Mutex<()> = Mutex::new(());

#[expect(
    clippy::unwrap_used,
    reason = "integration-test helper follows the same unwrap policy as its test callers"
)]
fn runtime_events(runtime: seismograph::recorder::runtime::RuntimeId) -> Vec<seismograph::recorder::event::Event> {
    let bytes = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    seismograph::snapshot::decode(bytes.as_bytes())
        .unwrap()
        .events
        .events
        .into_iter()
        .filter(|event| event.runtime().is_some_and(|payload| payload.runtime_id == runtime))
        .collect()
}

fn async_task_identity() -> TaskIdentity {
    TaskIdentity::from_location(std::panic::Location::caller())
}

fn blocking_task_identity() -> TaskIdentity {
    TaskIdentity::from_location(std::panic::Location::caller())
}

#[expect(
    clippy::unwrap_used,
    reason = "integration-test helper requires the runtime payload from a task event"
)]
fn assert_task_event(
    event: &seismograph::recorder::event::Event,
    worker_id: Option<seismograph::recorder::runtime::WorkerId>,
    identity: TaskIdentity,
    related_id: u64,
    value_0: u64,
    value_1: u64,
) {
    let payload = event.runtime().unwrap();
    assert_eq!(
        (
            payload.worker_id,
            payload.type_id,
            payload.subject_id,
            payload.related_id,
            payload.value_0,
            payload.value_1,
        ),
        (
            worker_id,
            Some(identity.descriptor()),
            identity.id().get(),
            related_id,
            value_0,
            value_1,
        )
    );
}

fn enable_recording() {
    seismograph::recorder(Configuration {
        runtime_tasks: Policy::all(false),
        ..Configuration::default()
    });
}

#[test]
fn runtime_capture_includes_registered_task_spawn_locations() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("task-locations").build();
    let async_identity = async_task_identity();
    let blocking_identity = blocking_task_identity();

    drop(runtime.async_task(async_identity, TaskProperties::default));
    drop(runtime.async_task(async_task_identity(), TaskProperties::default));
    drop(runtime.blocking_task(blocking_identity, TaskProperties::default));

    let snapshot = runtime.capture();
    seismograph::recorder(Configuration::default());

    assert_eq!(snapshot.task_locations.len(), 2);
    for identity in [async_identity, blocking_identity] {
        let location = snapshot
            .task_locations
            .iter()
            .find(|location| location.type_descriptor == identity.descriptor())
            .unwrap();
        assert_eq!(
            (location.file.as_str(), location.line, location.column),
            (identity.location().file(), identity.location().line(), identity.location().column(),)
        );
    }
}

#[test]
fn recording_an_older_task_registers_its_spawn_location() {
    let _recording = RECORDING.lock().unwrap();
    let runtime = Runtime::builder("late-recorded-location").configured_workers(1).build();
    let worker = runtime.async_worker(WorkerMetadata::new(WorkerRole::Core));
    let disabled_identity = TaskIdentity::from_location(std::panic::Location::caller());
    let identity = TaskIdentity::from_location(std::panic::Location::caller());

    let _disabled = seismograph_runtime::asynchronous::Task::unrecorded(disabled_identity, &worker, false);
    assert!(
        runtime
            .capture()
            .task_locations
            .iter()
            .all(|location| location.type_descriptor != disabled_identity.descriptor())
    );

    enable_recording();
    let _task = seismograph_runtime::asynchronous::Task::unrecorded(identity, &worker, false);
    assert!(
        runtime
            .capture()
            .task_locations
            .iter()
            .any(|location| location.type_descriptor == identity.descriptor())
    );
    seismograph::recorder(Configuration::default());
}

#[test]
fn async_queue_activation_poll_and_outcome_preserve_the_supplied_context() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("async-lifecycle").configured_workers(2).build();
    let origin = runtime.async_worker(WorkerMetadata::new(WorkerRole::Core));
    let executor = runtime.async_worker(WorkerMetadata::new(WorkerRole::Core));
    let parent = TaskIdentity::from_location(std::panic::Location::caller());
    let identity = TaskIdentity::from_location(std::panic::Location::caller());

    let queued = runtime
        .async_task(identity, || {
            TaskProperties::new().body_size(64).origin(origin.origin()).parent(parent.id())
        })
        .unwrap()
        .enqueued(3);
    let task = queued.activated(&executor);
    let poll = task.poll_started(&executor);
    assert!(poll.finished(Some(TaskOutcome::Completed)).is_none());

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
            EventKind::TaskEnqueued,
            EventKind::TaskMaterialized,
            EventKind::TaskPollStarted,
            EventKind::TaskPollFinished,
            EventKind::TaskCompleted,
        ]
    );
    assert_task_event(&events[0], Some(origin.id()), identity, parent.id().get(), 64, 0);
    assert_task_event(&events[1], Some(origin.id()), identity, 0, 3, 0);
    let activated = events[2].runtime().unwrap();
    assert_eq!(
        (
            activated.worker_id,
            activated.type_id,
            activated.subject_id,
            activated.related_id,
            activated.value_1,
        ),
        (Some(executor.id()), Some(identity.descriptor()), identity.id().get(), 0, 64)
    );
    assert_eq!(events[3].runtime().unwrap().type_id, Some(identity.descriptor()));
    let finished = events[4].runtime().unwrap();
    assert_eq!(
        (
            finished.worker_id,
            finished.type_id,
            finished.subject_id,
            finished.related_id,
            finished.value_1,
        ),
        (Some(executor.id()), Some(identity.descriptor()), identity.id().get(), 0, 0)
    );
    assert_task_event(&events[5], Some(executor.id()), identity, 0, 0, 0);
}

#[test]
fn dropping_queued_tasks_records_implicit_cancellation() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("implicit-cancellation").build();
    let async_identity = TaskIdentity::from_location(std::panic::Location::caller());
    let blocking_identity = TaskIdentity::from_location(std::panic::Location::caller());

    drop(runtime.async_task(async_identity, TaskProperties::default).unwrap().enqueued(7));
    drop(
        runtime
            .blocking_task(blocking_identity, TaskProperties::default)
            .unwrap()
            .enqueued(11),
    );

    let events = runtime_events(runtime.id());
    seismograph::recorder(Configuration::default());

    assert!(events.iter().any(|event| {
        event.kind == EventKind::TaskCanceled
            && event
                .runtime()
                .is_some_and(|payload| payload.subject_id == async_identity.id().get())
    }));
    assert!(events.iter().any(|event| {
        event.kind == EventKind::BlockingTaskCanceled
            && event
                .runtime()
                .is_some_and(|payload| payload.subject_id == blocking_identity.id().get() && payload.worker_id.is_none())
    }));
}

#[test]
fn blocking_start_and_finish_record_queue_and_execution_context() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("blocking-lifecycle").configured_workers(2).build();
    let origin = runtime.async_worker(WorkerMetadata::new(WorkerRole::Core));
    let executor = runtime.blocking_worker(WorkerMetadata::new(WorkerRole::Blocking));
    let identity = TaskIdentity::from_location(std::panic::Location::caller());

    let queued = runtime
        .blocking_task(identity, || TaskProperties::new().body_size(32).origin(origin.origin()))
        .unwrap()
        .enqueued(5);
    let execution = queued.started(&executor);
    execution.finished(TaskOutcome::Panicked);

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
    let spawned = events[0].runtime().unwrap();
    assert_eq!(
        (
            spawned.worker_id,
            spawned.type_id,
            spawned.subject_id,
            spawned.related_id,
            spawned.value_0,
            spawned.value_1,
        ),
        (Some(origin.id()), Some(identity.descriptor()), identity.id().get(), 0, 32, 0,)
    );
    let queued = events[1].runtime().unwrap();
    assert_eq!(
        (
            queued.worker_id,
            queued.type_id,
            queued.subject_id,
            queued.related_id,
            queued.value_0,
            queued.value_1,
        ),
        (Some(origin.id()), Some(identity.descriptor()), identity.id().get(), 0, 5, 0)
    );
    let started = events[2].runtime().unwrap();
    assert_eq!(
        (
            started.worker_id,
            started.type_id,
            started.subject_id,
            started.related_id,
            started.value_1,
        ),
        (Some(executor.id()), Some(identity.descriptor()), identity.id().get(), 0, 32)
    );
    assert_eq!(events[3].runtime().unwrap().type_id, Some(identity.descriptor()));
    let finished = events[3].runtime().unwrap();
    assert_eq!(
        (finished.worker_id, finished.subject_id, finished.value_1),
        (Some(executor.id()), identity.id().get(), 0)
    );
}

#[test]
fn recording_policy_changes_preserve_partial_async_lifecycles() {
    let _recording = RECORDING.lock().unwrap();
    let runtime = Runtime::builder("async-policy-changes").build();
    let worker = runtime.async_worker(WorkerMetadata::new(WorkerRole::Core));
    let identity = async_task_identity();

    seismograph::recorder(Configuration::default());
    assert!(runtime.async_task(identity, || TaskProperties::new().body_size(1)).is_none());
    let task = seismograph_runtime::asynchronous::Task::unrecorded(identity, &worker, false);
    assert!(!worker.is_recording());

    enable_recording();
    assert!(worker.is_recording());
    let poll = task.ready(EventTimestamp::from_ticks(1)).poll_started(&worker);
    assert!(poll.finished(None).is_none());

    let retained_identity = async_task_identity();
    let retained = runtime
        .async_task(retained_identity, || TaskProperties::new().body_size(2))
        .unwrap()
        .enqueued(0);
    assert_eq!(retained.identity(), retained_identity);
    let retained = retained.activated(&worker);
    assert_eq!(retained.identity(), retained_identity);
    let retained = retained.poll_started(&worker).finished(None).unwrap();
    let poll = retained.ready(EventTimestamp::from_ticks(2)).poll_started(&worker);
    assert!(poll.finished(Some(TaskOutcome::Panicked)).is_none());
    let poll = seismograph_runtime::asynchronous::Task::unrecorded(async_task_identity(), &worker, false).poll_started(&worker);
    assert!(poll.finished(Some(TaskOutcome::Cancelled)).is_none());

    seismograph::recorder(Configuration::default());
}

#[test]
fn recording_policy_changes_preserve_partial_blocking_lifecycles() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("blocking-policy-changes").build();
    let worker = runtime.blocking_worker(WorkerMetadata::new(WorkerRole::Blocking));

    let identity = blocking_task_identity();
    let execution = runtime
        .blocking_task(identity, || TaskProperties::new().body_size(1))
        .unwrap()
        .enqueued(0);
    seismograph::recorder(Configuration::default());
    let execution = execution.started(&worker);
    assert_eq!(execution.identity(), identity);
    execution.finished(TaskOutcome::Completed);

    enable_recording();
    let queued_identity = blocking_task_identity();
    let execution = runtime
        .blocking_task(queued_identity, || TaskProperties::new().body_size(1))
        .unwrap()
        .enqueued(0);
    assert_eq!(execution.identity(), queued_identity);
    let execution = execution.started(&worker);
    seismograph::recorder(Configuration::default());
    execution.finished(TaskOutcome::Completed);

    enable_recording();
    let execution = runtime
        .blocking_task(blocking_task_identity(), || TaskProperties::new().body_size(1))
        .unwrap()
        .enqueued(0)
        .started(&worker);
    drop(execution);

    let execution = runtime
        .blocking_task(blocking_task_identity(), || TaskProperties::new().body_size(1))
        .unwrap()
        .enqueued(0)
        .started(&worker);
    execution.finished(TaskOutcome::Completed);

    seismograph::recorder(Configuration::default());
    assert!(
        runtime
            .blocking_task(blocking_task_identity(), || TaskProperties::new().body_size(1))
            .is_none()
    );
}

#[test]
fn disabled_runtime_and_worker_context_are_inert() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::disabled("disabled-runtime");
    let worker = runtime.async_worker(WorkerMetadata::new(WorkerRole::Io).processor_index(7));
    let identity = async_task_identity();
    let context_calls = Cell::new(0);

    assert!(!worker.is_recording());
    assert!(
        runtime
            .async_task(identity, || {
                context_calls.set(context_calls.get() + 1);
                TaskProperties::new().body_size(1)
            })
            .is_none()
    );
    assert!(
        runtime
            .blocking_task(blocking_task_identity(), || {
                context_calls.set(context_calls.get() + 1);
                TaskProperties::new().body_size(1)
            })
            .is_none()
    );
    assert_eq!(context_calls.get(), 0);
    assert_eq!(worker.origin().id(), worker.id());
    worker.parked();
    worker.unparked();
    let task = seismograph_runtime::asynchronous::Task::unrecorded(identity, &worker, false);
    assert!(task.poll_started(&worker).finished(Some(TaskOutcome::Completed)).is_none());
    assert!(runtime.capture().workers.iter().any(|captured| {
        captured.id == worker.id() && captured.role == WorkerRole::Io && captured.processor_index == Some(7) && captured.thread_id.is_some()
    }));

    seismograph::recorder(Configuration::default());
}

#[test]
fn runtime_lifecycle_methods_and_worker_state_are_observable() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("explicit-lifecycle")
        .lifecycle_backtraces(seismograph::recorder::event::BacktraceCapture::Always)
        .build();
    let async_worker = runtime.async_worker(WorkerMetadata::new(WorkerRole::Core));
    let blocking_worker = runtime.blocking_worker(WorkerMetadata::new(WorkerRole::Blocking));

    assert_eq!(blocking_worker.runtime().id(), runtime.id());
    assert_eq!(blocking_worker.origin().id(), blocking_worker.id());
    async_worker.parked();
    async_worker.unparked();
    blocking_worker.parked();
    blocking_worker.unparked();
    runtime.stopping();
    assert_eq!(runtime.capture().state, seismograph_runtime::snapshot::RuntimeState::Stopping);
    runtime.stop();
    assert_eq!(runtime.capture().state, seismograph_runtime::snapshot::RuntimeState::Stopped);
    assert!(
        std::panic::catch_unwind(|| {
            let _ = runtime.async_worker(WorkerMetadata::new(WorkerRole::Core));
        })
        .is_err()
    );

    seismograph::recorder(Configuration::default());
}

#[test]
fn unrecorded_tasks_require_an_active_runtime_and_prior_poll_for_cancellation() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let disabled = Runtime::disabled("disabled-unrecorded");
    let disabled_worker = disabled.async_worker(WorkerMetadata::new(WorkerRole::Core));
    let disabled_identity = async_task_identity();
    let disabled_task = seismograph_runtime::asynchronous::Task::unrecorded(disabled_identity, &disabled_worker, true);
    drop(disabled_task.ready(EventTimestamp::from_ticks(1)).poll_started(&disabled_worker));

    let runtime = Runtime::builder("unrecorded-cancellation").build();
    let worker = runtime.async_worker(WorkerMetadata::new(WorkerRole::Core));
    let fresh_identity = async_task_identity();
    drop(seismograph_runtime::asynchronous::Task::unrecorded(fresh_identity, &worker, false));
    let recorded_identity = async_task_identity();
    drop(seismograph_runtime::asynchronous::Task::unrecorded(
        recorded_identity,
        &worker,
        true,
    ));

    let events = runtime_events(runtime.id());
    seismograph::recorder(Configuration::default());
    assert!(!events.iter().any(|event| {
        event.kind == EventKind::TaskCanceled
            && event
                .runtime()
                .is_some_and(|payload| payload.subject_id == fresh_identity.id().get())
    }));
    assert!(events.iter().any(|event| {
        event.kind == EventKind::TaskCanceled
            && event
                .runtime()
                .is_some_and(|payload| payload.subject_id == recorded_identity.id().get())
    }));
    assert!(runtime_events(disabled.id()).is_empty());
}

#[test]
fn created_handle_cancellation_retains_async_and_blocking_kind() {
    let _recording = RECORDING.lock().unwrap();
    enable_recording();
    let runtime = Runtime::builder("created-handle-kind").build();
    let async_identity = async_task_identity();
    let blocking_identity = blocking_task_identity();

    drop(runtime.async_task(async_identity, TaskProperties::default).unwrap());
    drop(runtime.blocking_task(blocking_identity, TaskProperties::default).unwrap());

    let events = seismograph::recorder::event::Events {
        events: runtime_events(runtime.id()),
        ..seismograph::recorder::event::Events::default()
    };
    let model = seismograph_runtime::model::RuntimeModel::from_events(&events, None);
    seismograph::recorder(Configuration::default());
    let tasks = &model.runtimes[0].tasks;
    assert!(matches!(
        tasks.iter().find(|task| task.id == async_identity.id()).unwrap().kind,
        seismograph_runtime::model::TaskKind::Asynchronous(_)
    ));
    let blocking = tasks.iter().find(|task| task.id == blocking_identity.id()).unwrap();
    let seismograph_runtime::model::TaskKind::Blocking(blocking) = &blocking.kind else {
        panic!("blocking handle cancellation retains its task kind");
    };
    assert_eq!(
        (
            blocking.queue_duration_nanos,
            blocking.started_at,
            blocking.finished_at,
            blocking.duration_nanos,
            blocking.outcome.as_ref(),
        ),
        (None, None, None, None, Some(&TaskOutcome::Cancelled))
    );
}
