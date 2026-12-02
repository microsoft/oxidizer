// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public runtime hierarchy and strict lifecycle contracts.

#![expect(clippy::too_many_arguments, reason = "test events expose the fixed runtime payload")]
#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

use std::time::Duration;

use seismograph::recorder::event::{
    BacktraceCapture, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, NumericEvent, ObjectId,
};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId, TypeDescriptorId, WorkerId};
use seismograph::recorder::thread::ThreadId;
use seismograph::recorder::{Policies, Policy};
use seismograph::snapshot::{DecodedSnapshot, SourceSnapshot};
use seismograph_model::Model;
use seismograph_model::runtime::{DiagnosticKind, TaskKind, TaskState, WorkerKind};
use seismograph_runtime::WorkerRole;
use seismograph_runtime::snapshot::{Runtime, RuntimeState, Snapshot, TaskLocation, Worker, WorkerState, source};

fn runtime_event(
    thread: u64,
    sequence: u64,
    timestamp: u64,
    runtime: u64,
    kind: EventKind,
    worker: Option<u64>,
    task: u64,
    related: u64,
    value_0: u64,
    value_1: u64,
) -> Event {
    let type_id = match kind {
        EventKind::TaskSpawned | EventKind::TaskEnqueued => TypeDescriptorId::from_raw(value_0),
        EventKind::TaskMaterialized
        | EventKind::TaskReady
        | EventKind::TaskPollStarted
        | EventKind::TaskPollFinished
        | EventKind::TaskCompleted
        | EventKind::TaskCanceled
        | EventKind::TaskPanicked
        | EventKind::BlockingTaskSpawned
        | EventKind::BlockingTaskEnqueued
        | EventKind::BlockingTaskStarted
        | EventKind::BlockingTaskCompleted
        | EventKind::BlockingTaskCanceled
        | EventKind::BlockingTaskPanicked => TypeDescriptorId::from_raw(related),
        _ => None,
    };
    let (related_id, value_0, value_1) = match kind {
        EventKind::TaskSpawned | EventKind::BlockingTaskSpawned => (related, value_1.saturating_sub(1), 0),
        EventKind::TaskEnqueued | EventKind::BlockingTaskEnqueued => (0, 0, 0),
        EventKind::TaskMaterialized | EventKind::BlockingTaskStarted => (0, value_0, value_1.saturating_sub(1)),
        EventKind::TaskReady
        | EventKind::TaskPollStarted
        | EventKind::TaskPollFinished
        | EventKind::TaskCompleted
        | EventKind::TaskCanceled
        | EventKind::TaskPanicked
        | EventKind::BlockingTaskCompleted
        | EventKind::BlockingTaskCanceled
        | EventKind::BlockingTaskPanicked => (0, value_0, value_1),
        _ => (related, value_0, value_1),
    };
    Event {
        thread_id: ThreadId::new(thread),
        sequence: EventSequence::new(sequence),
        timestamp: EventTimestamp::from_ticks(timestamp),
        kind,
        payload: EventPayload::Runtime(RuntimeEvent {
            runtime_id: RuntimeId::from_raw(runtime).unwrap(),
            worker_id: worker.and_then(WorkerId::from_raw),
            type_id,
            subject_id: task,
            related_id,
            value_0,
            value_1,
        }),
        call_stack: vec![],
    }
}

fn ordinary_event(thread: u64, sequence: u64, timestamp: u64, object: u64) -> Event {
    Event {
        thread_id: ThreadId::new(thread),
        sequence: EventSequence::new(sequence),
        timestamp: EventTimestamp::from_ticks(timestamp),
        kind: EventKind::CacheHit,
        payload: EventPayload::Numeric(NumericEvent {
            object_id: ObjectId::new(object),
            value: object,
        }),
        call_stack: vec![],
    }
}

fn operation_event(thread: u64, sequence: u64, timestamp: u64, kind: EventKind, object: u64) -> Event {
    Event {
        thread_id: ThreadId::new(thread),
        sequence: EventSequence::new(sequence),
        timestamp: EventTimestamp::from_ticks(timestamp),
        kind,
        payload: EventPayload::Object(ObjectId::new(object)),
        call_stack: vec![],
    }
}

fn snapshot(events: Vec<Event>) -> DecodedSnapshot {
    DecodedSnapshot {
        events: Events {
            total_events: u64::try_from(events.len()).unwrap(),
            recording: Policies {
                runtime_tasks: Policy::all(false),
                ..Policies::default()
            },
            events,
            ..Events::default()
        },
        ..DecodedSnapshot::default()
    }
}

#[test]
fn typed_lifecycle_events_retain_task_kind_without_a_poll_or_execution() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 1, 1, EventKind::TaskSpawned, None, 7, 0, 17, 0),
        runtime_event(1, 2, 2, 1, EventKind::TaskCanceled, None, 7, 17, 0, 0),
        runtime_event(1, 3, 3, 1, EventKind::BlockingTaskSpawned, None, 8, 18, 0, 0),
        runtime_event(1, 4, 4, 1, EventKind::BlockingTaskCanceled, None, 8, 18, 0, 0),
        runtime_event(1, 5, 5, 1, EventKind::TaskCanceled, None, 9, 19, 0, 0),
        runtime_event(1, 6, 6, 1, EventKind::TaskCanceled, None, 10, 0, 0, 0),
        runtime_event(1, 7, 7, 1, EventKind::TaskSpawned, None, 11, 0, 20, 0),
    ]))
    .unwrap();
    let runtime = RuntimeId::from_raw(1).unwrap();
    for (id, kind, state) in [
        (7, TaskKind::Asynchronous, TaskState::Cancelled),
        (8, TaskKind::Blocking, TaskState::Cancelled),
        (9, TaskKind::Asynchronous, TaskState::Cancelled),
        (10, TaskKind::Unknown, TaskState::Cancelled),
        (11, TaskKind::Asynchronous, TaskState::Queued),
    ] {
        let task = model
            .runtime()
            .task(&seismograph_model::runtime::TaskKey::new(runtime, TaskId::from_raw(id).unwrap()))
            .unwrap();
        assert_eq!(task.kind(), &kind, "task {id}");
        assert_eq!(task.state(), &state);
        assert!(task.polls().is_empty());
        assert!(task.execution().is_none());
    }
}

#[test]
fn complete_polls_are_shared_with_full_tasks_and_exact_actor_events() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 0, 1, EventKind::WorkerStarted, Some(1), 1, 0, 1, u64::from(u32::MAX)),
        runtime_event(1, 2, 1, 1, EventKind::TaskSpawned, None, 7, 0, 17, 1),
        runtime_event(1, 3, 10, 1, EventKind::TaskReady, None, 7, 17, 0, 0),
        runtime_event(1, 4, 20, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        ordinary_event(1, 5, 25, 100),
        runtime_event(1, 6, 30, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 10, 0),
        runtime_event(2, 1, 35, 1, EventKind::WorkerStarted, Some(2), 2, 0, 1, u64::from(u32::MAX)),
        runtime_event(2, 2, 40, 1, EventKind::TaskPollStarted, Some(2), 7, 17, 0, 0),
        ordinary_event(2, 3, 45, 200),
        runtime_event(2, 4, 50, 1, EventKind::TaskPollFinished, Some(2), 7, 17, 10, 1),
    ]))
    .unwrap();

    let runtime = &model.runtime().runtimes()[0];
    let workers = runtime.async_workers().collect::<Vec<_>>();
    assert_eq!(workers.len(), 2);
    assert_eq!(workers[0].summary().polls, 1);
    assert_eq!(workers[1].summary().polls, 1);
    assert_eq!(workers[0].summary().poll_time.median, Some(Duration::from_nanos(10)));
    let first = workers[0].task_groups()[0].tasks().next().unwrap();
    let second = workers[1].task_groups()[0].tasks().next().unwrap();
    assert!(std::ptr::eq(first, second));
    assert_eq!(first.polls().len(), 2);
    assert_eq!(first.state(), &TaskState::Completed);
    assert_eq!(first.summary().poll_time.total, Duration::from_nanos(20));
    assert_eq!(first.summary().scheduling_time.total, Duration::from_nanos(10));
    assert_eq!(first.polls()[0].duration(), Duration::from_nanos(10));
    assert_eq!(first.polls()[0].scheduling_delay(), Some(Duration::from_nanos(10)));
    assert_eq!(first.polls()[1].duration(), Duration::from_nanos(10));
    assert_eq!(first.polls()[1].scheduling_delay(), None);
    assert_eq!(
        first.polls()[0].events().iter().map(|event| event.id().get()).collect::<Vec<_>>(),
        [3, 4, 5]
    );
    assert_eq!(
        first.polls()[1].events().iter().map(|event| event.id().get()).collect::<Vec<_>>(),
        [7, 8, 9]
    );
    assert_eq!(
        first.events().iter().map(|event| event.id().get()).collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 7, 8, 9]
    );
    assert_eq!(runtime.tasks().count(), 1);
    assert_eq!(model.clone().runtime().summary(), model.runtime().summary());
}

#[test]
fn task_history_keeps_actor_occurrences_and_related_object_history_separate() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 0, 1, EventKind::WorkerStarted, Some(1), 1, 0, 1, u64::from(u32::MAX)),
        runtime_event(1, 2, 1, 1, EventKind::TaskSpawned, None, 7, 0, 17, 1),
        runtime_event(1, 3, 10, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        operation_event(1, 4, 15, EventKind::MutexAccess, 42),
        runtime_event(1, 5, 20, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 10, 0),
        runtime_event(1, 6, 21, 1, EventKind::TaskSpawned, None, 8, 0, 18, 1),
        runtime_event(1, 7, 30, 1, EventKind::TaskPollStarted, Some(1), 8, 18, 0, 0),
        operation_event(1, 8, 35, EventKind::MutexRelease, 42),
        runtime_event(1, 9, 40, 1, EventKind::TaskPollFinished, Some(1), 8, 18, 10, 0),
    ]))
    .unwrap();

    let first_key = seismograph_model::runtime::TaskKey::new(RuntimeId::from_raw(1).unwrap(), TaskId::from_raw(7).unwrap());
    let second_key = seismograph_model::runtime::TaskKey::new(RuntimeId::from_raw(1).unwrap(), TaskId::from_raw(8).unwrap());
    let first = model.task_history().task(&first_key).unwrap();
    let second = model.task_history().task(&second_key).unwrap();
    let first_occurrence = &first.operations()[0].occurrences()[0];
    let second_occurrence = &second.operations()[0].occurrences()[0];

    assert_eq!(model.task_history().summary().attributed(), 2);
    assert_eq!(first.events(), 1);
    assert_eq!(second.events(), 1);
    assert_eq!(first_occurrence.history_id(), second_occurrence.history_id());
    let related = model.task_history().history(first_occurrence.history_id()).unwrap();
    let identity = seismograph_model::ObjectIdentity::Address(ObjectId::new(42));
    assert_eq!(related.identity(), &identity);
    assert_eq!(first_occurrence.identity(), &identity);
    let events = model.capture().events();
    let (Some(start), Some(finish)) = related.events()[0].boundaries() else {
        panic!("expected both boundaries of the first poll");
    };
    assert_eq!(events.get(start).unwrap().kind(), EventKind::TaskPollStarted);
    assert_eq!(events.get(finish).unwrap().kind(), EventKind::TaskPollFinished);
    assert_eq!(
        related.events().iter().map(|event| event.actor()).collect::<Vec<_>>(),
        [Some(&first_key), Some(&second_key)],
    );
    assert!(related.events().iter().all(|event| event.poll_id().is_some()));
}

#[test]
fn task_history_leaves_operations_unassigned_when_poll_policy_is_incomplete() {
    let mut input = snapshot(vec![
        runtime_event(1, 1, 10, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        operation_event(1, 2, 15, EventKind::MutexAccess, 42),
        runtime_event(1, 3, 20, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 10, 0),
    ]);
    input.events.recording.runtime_tasks.event_sampling = seismograph::recorder::EventSampling::one_in(2).unwrap();

    let model = Model::from_snapshot(input).unwrap();
    let key = seismograph_model::runtime::TaskKey::new(RuntimeId::from_raw(1).unwrap(), TaskId::from_raw(7).unwrap());

    assert!(model.task_history().task(&key).is_none());
    assert_eq!(model.task_history().summary().attributed(), 0);
    assert_eq!(model.task_history().summary().unassigned(), 1);
    assert_eq!(model.runtime().diagnostics().skipped_polls(), 1);
}

#[test]
fn incomplete_nested_conflicting_and_sampled_polls_are_skipped_without_losing_raw_events() {
    let mut input = snapshot(vec![
        runtime_event(1, 1, 10, 1, EventKind::TaskPollFinished, Some(1), 1, 7, 2, 0),
        runtime_event(2, 1, 20, 1, EventKind::TaskPollStarted, Some(1), 2, 7, 0, 0),
        runtime_event(3, 1, 30, 1, EventKind::TaskPollStarted, Some(1), 3, 7, 0, 0),
        runtime_event(3, 2, 31, 1, EventKind::TaskPollStarted, Some(1), 4, 7, 0, 0),
        runtime_event(3, 3, 32, 1, EventKind::TaskPollFinished, Some(1), 4, 7, 1, 0),
        runtime_event(3, 4, 33, 1, EventKind::TaskPollFinished, Some(1), 3, 7, 3, 0),
        runtime_event(4, 1, 50, 1, EventKind::TaskPollStarted, Some(1), 5, 7, 0, 0),
        runtime_event(4, 2, 40, 1, EventKind::TaskPollFinished, Some(1), 5, 7, 10, 0),
        runtime_event(5, 1, 60, 1, EventKind::TaskPollStarted, Some(1), 6, 7, 0, 0),
        runtime_event(5, 2, 70, 1, EventKind::TaskPollFinished, Some(1), 6, 7, 9, 0),
        runtime_event(6, 1, 80, 1, EventKind::TaskPollStarted, Some(1), 7, 7, 0, 0),
        runtime_event(6, 2, 90, 1, EventKind::TaskPollFinished, Some(1), 7, 7, 10, 0),
    ]);
    input.events.recording.runtime_tasks.event_sampling = seismograph::recorder::EventSampling::one_in(2).unwrap();

    let model = Model::from_snapshot(input).unwrap();

    assert_eq!(model.capture().events().len(), 12);
    assert_eq!(
        model.threads().threads().iter().map(|thread| thread.events().len()).sum::<usize>(),
        12
    );
    for runtime in model.runtime().runtimes() {
        for task in runtime.tasks() {
            assert!(task.polls().is_empty());
        }
    }
    let kinds = model
        .runtime()
        .diagnostics()
        .entries()
        .iter()
        .map(seismograph_model::runtime::Diagnostic::kind)
        .collect::<Vec<_>>();
    assert!(kinds.contains(&&DiagnosticKind::MissingPollStart));
    assert!(kinds.contains(&&DiagnosticKind::MissingPollFinish));
    assert!(kinds.contains(&&DiagnosticKind::NestedPoll));
    assert!(kinds.contains(&&DiagnosticKind::ReversedPollTimestamp));
    assert!(kinds.contains(&&DiagnosticKind::PollDurationMismatch));
    assert!(kinds.contains(&&DiagnosticKind::RuntimeEventsSampled));
    let task = model.runtime().runtimes()[0]
        .tasks()
        .find(|task| task.key().task_id() == TaskId::from_raw(1).unwrap())
        .unwrap();
    assert_eq!(task.state(), &TaskState::Waiting);
}

#[test]
fn source_metadata_is_authoritative_and_known_zero_and_unassigned_work_are_preserved() {
    let runtime_id = RuntimeId::from_raw(1).unwrap();
    let worker_id = WorkerId::from_raw(1).unwrap();
    let source_snapshot = Snapshot {
        runtimes: vec![Runtime {
            id: runtime_id,
            name: "source runtime".into(),
            configured_workers: 0,
            lifecycle_backtraces: BacktraceCapture::Always,
            state: RuntimeState::Stopping,
            created_at: EventTimestamp::from_ticks(2),
            retired_at: None,
            workers: vec![Worker {
                id: worker_id,
                role: WorkerRole::Core,
                state: WorkerState::Parked,
                processor_index: Some(0),
                thread_id: Some(ThreadId::new(10)),
            }],
            task_locations: vec![TaskLocation {
                type_descriptor: TypeDescriptorId::from_raw(17).unwrap(),
                file: "src/task.rs".into(),
                line: 4,
                column: 5,
            }],
        }],
        task_locations: vec![],
    };
    let mut input = snapshot(vec![
        runtime_event(10, 1, 3, 1, EventKind::RuntimeStopped, None, 0, 0, 0, 0),
        runtime_event(10, 2, 4, 1, EventKind::WorkerUnparked, Some(1), 1, 0, 0, 0),
        runtime_event(11, 1, 5, 1, EventKind::TaskSpawned, None, 9, 0, 17, 1),
        runtime_event(11, 2, 6, 1, EventKind::TaskPollStarted, None, 9, 17, 0, 0),
        runtime_event(11, 3, 6, 1, EventKind::TaskPollFinished, None, 9, 17, 0, 0),
        runtime_event(12, 1, 7, 2, EventKind::RuntimeCreated, None, 0, 0, 3, 0),
    ]);
    input.sources.push(encode_source(&source_snapshot).unwrap());

    let model = Model::from_snapshot(input).unwrap();

    assert_eq!(model.runtime().runtimes().len(), 2);
    let runtime = model.runtime().get(runtime_id).unwrap();
    assert_eq!(runtime.name(), "source runtime");
    assert_eq!(runtime.configured_workers(), Some(0));
    assert_eq!(runtime.state(), RuntimeState::Stopping);
    let source_worker = runtime
        .workers()
        .iter()
        .find(|worker| worker.key().worker_id() == Some(worker_id))
        .unwrap();
    assert_eq!(source_worker.state(), Some(WorkerState::Parked));
    assert_eq!(source_worker.processor_index(), Some(0));
    let unassigned = runtime.unknown_workers().next().unwrap();
    assert_eq!(unassigned.key().worker_id(), None);
    let task = unassigned.task_groups()[0].tasks().next().unwrap();
    assert_eq!(task.body_size(), None);
    assert_eq!(task.location().unwrap().file(), "src/task.rs");
    assert_eq!(task.polls().len(), 1);
}

#[test]
fn blocking_execution_requires_both_consistent_boundaries() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 1, 1, EventKind::WorkerStarted, Some(3), 3, 0, 2, u64::from(u32::MAX)),
        runtime_event(1, 2, 2, 1, EventKind::BlockingTaskEnqueued, None, 8, 17, 0, 0),
        runtime_event(1, 3, 10, 1, EventKind::BlockingTaskStarted, Some(3), 8, 17, 4, 1),
        ordinary_event(1, 4, 15, 300),
        runtime_event(1, 5, 20, 1, EventKind::BlockingTaskCompleted, Some(3), 8, 17, 10, 0),
        runtime_event(2, 1, 30, 1, EventKind::BlockingTaskStarted, Some(3), 9, 18, 5, 2),
        runtime_event(3, 1, 40, 1, EventKind::BlockingTaskStarted, Some(3), 10, 19, 6, 2),
        runtime_event(3, 2, 50, 1, EventKind::BlockingTaskCompleted, Some(3), 10, 19, 9, 0),
    ]))
    .unwrap();

    let runtime = &model.runtime().runtimes()[0];
    let worker = runtime.blocking_workers().next().unwrap();
    assert_eq!(worker.kind(), &WorkerKind::Blocking);
    assert_eq!(worker.summary().executions, 1);
    let complete = worker
        .task_groups()
        .iter()
        .flat_map(|group| group.tasks())
        .find(|task| task.key().task_id() == TaskId::from_raw(8).unwrap())
        .unwrap();
    assert_eq!(complete.kind(), &TaskKind::Blocking);
    assert_eq!(complete.body_size(), None);
    let execution = complete.execution().unwrap();
    assert_eq!(execution.queue_delay(), Duration::from_nanos(4));
    assert_eq!(execution.duration(), Duration::from_nanos(10));
    assert_eq!(
        execution.events().iter().map(|event| event.id().get()).collect::<Vec<_>>(),
        [2, 3, 4]
    );
    assert_eq!(model.runtime().diagnostics().skipped_executions(), 2);
    assert!(
        model
            .runtime()
            .diagnostics()
            .entries()
            .iter()
            .any(|entry| entry.kind() == &DiagnosticKind::MissingExecutionFinish)
    );
    assert!(
        model
            .runtime()
            .diagnostics()
            .entries()
            .iter()
            .any(|entry| entry.kind() == &DiagnosticKind::ExecutionDurationMismatch)
    );
}

fn encode_source(snapshot: &Snapshot) -> Result<SourceSnapshot, &'static str> {
    let mut data = b"SEISRUNT".to_vec();
    data.extend(1_u16.to_le_bytes());
    data.extend(source::SCHEMA_VERSION.to_le_bytes());
    data.extend(u32::try_from(snapshot.runtimes.len()).unwrap().to_le_bytes());
    data.extend(u32::try_from(snapshot.task_locations.len()).unwrap().to_le_bytes());
    for runtime in &snapshot.runtimes {
        data.extend(runtime.id.get().to_le_bytes());
        data.extend(u32::try_from(runtime.name.len()).unwrap().to_le_bytes());
        data.extend(runtime.configured_workers.to_le_bytes());
        data.push(match runtime.lifecycle_backtraces {
            BacktraceCapture::Configured => 1,
            BacktraceCapture::Never => 2,
            BacktraceCapture::Always => 3,
        });
        data.push(match runtime.state {
            RuntimeState::Running => 1,
            RuntimeState::Stopping => 2,
            RuntimeState::Stopped => 3,
            _ => return Err("unsupported runtime state in fixture"),
        });
        data.extend(runtime.created_at.ticks().to_le_bytes());
        data.extend(runtime.retired_at.map_or(u64::MAX, EventTimestamp::ticks).to_le_bytes());
        data.extend(u32::try_from(runtime.workers.len()).unwrap().to_le_bytes());
        data.extend(u32::try_from(runtime.task_locations.len()).unwrap().to_le_bytes());
        data.extend(runtime.name.as_bytes());
        for worker in &runtime.workers {
            data.extend(worker.id.get().to_le_bytes());
            data.push(match worker.role {
                WorkerRole::Core => 1,
                WorkerRole::Blocking => 2,
                WorkerRole::Io => 3,
                _ => return Err("unsupported worker role in fixture"),
            });
            data.push(match worker.state {
                WorkerState::Running => 1,
                WorkerState::Parked => 2,
                WorkerState::Stopped => 3,
                _ => return Err("unsupported worker state in fixture"),
            });
            data.extend(worker.processor_index.unwrap_or(u32::MAX).to_le_bytes());
            data.extend(worker.thread_id.map_or(u64::MAX, ThreadId::get).to_le_bytes());
        }
        encode_locations(&mut data, &runtime.task_locations);
    }
    encode_locations(&mut data, &snapshot.task_locations);
    Ok(SourceSnapshot {
        id: source::ID,
        name: "runtime".into(),
        schema_version: source::SCHEMA_VERSION,
        data,
    })
}

fn encode_locations(data: &mut Vec<u8>, locations: &[TaskLocation]) {
    for location in locations {
        data.extend(location.type_descriptor.get().to_le_bytes());
        data.extend(u32::try_from(location.file.len()).unwrap().to_le_bytes());
        data.extend(location.line.to_le_bytes());
        data.extend(location.column.to_le_bytes());
        data.extend(location.file.as_bytes());
    }
}
