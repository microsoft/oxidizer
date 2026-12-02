// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public runtime hierarchy and strict lifecycle contracts.

#![expect(clippy::too_many_arguments, reason = "test events expose the fixed runtime payload")]
#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

use std::time::Duration;

use seismograph::recorder::event::{
    Address, BacktraceCapture, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, NumericEvent, ObjectId,
};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId, TypeDescriptorId, WorkerId};
use seismograph::recorder::thread::ThreadId;
use seismograph::recorder::{Policies, Policy};
use seismograph::snapshot::{DecodedSnapshot, SourceSnapshot, Symbol};
use seismograph_model::filter::{Filter, RuntimeStackMode};
use seismograph_model::hotspot::{Analyzer, FindingKind};
use seismograph_model::operations::Operation;
use seismograph_model::runtime::{DiagnosticKind, Poll, PollId, Task, TaskKey, TaskKind, TaskState, WorkerKind};
use seismograph_model::task_history::Occurrence;
use seismograph_model::{Model, ObjectIdentity};
use seismograph_runtime::snapshot::{Runtime, RuntimeState, Snapshot, TaskLocation, Worker, WorkerState, source};
use seismograph_runtime::{TaskOutcome, WorkerRole};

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

fn poll_events(thread: u64, task: u64, durations: &[u64]) -> Vec<Event> {
    let mut events = Vec::with_capacity(durations.len() * 2);
    let mut timestamp = 0;
    for (index, &duration) in durations.iter().enumerate() {
        let sequence = u64::try_from(index).unwrap() * 2 + 1;
        events.push(runtime_event(
            thread,
            sequence,
            timestamp,
            1,
            EventKind::TaskPollStarted,
            Some(1),
            task,
            17,
            0,
            0,
        ));
        timestamp = timestamp.saturating_add(duration);
        events.push(runtime_event(
            thread,
            sequence + 1,
            timestamp,
            1,
            EventKind::TaskPollFinished,
            Some(1),
            task,
            17,
            duration,
            0,
        ));
    }
    events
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

fn task(model: &Model, id: u64) -> &Task {
    model
        .runtime()
        .task(&TaskKey::new(RuntimeId::from_raw(1).unwrap(), TaskId::from_raw(id).unwrap()))
        .unwrap()
}

#[test]
fn task_groups_use_the_first_known_body_size() {
    let records = [(1, 17, None), (2, 17, Some(200)), (3, 17, Some(176)), (4, 18, None)].map(|(id, descriptor, size)| match size {
        Some(bytes) => runtime_event(1, id, id, 1, EventKind::TaskSpawned, None, id, 0, descriptor, bytes + 1),
        None => runtime_event(1, id, id, 1, EventKind::TaskEnqueued, None, id, 0, descriptor, 0),
    });
    let model = Model::from_snapshot(snapshot(Vec::from(records))).unwrap();
    let worker = model.runtime().runtimes()[0].unknown_workers().next().unwrap();
    let size = |descriptor| {
        worker
            .task_groups()
            .iter()
            .find(|group| group.type_descriptor() == TypeDescriptorId::from_raw(descriptor))
            .unwrap()
            .body_size()
    };
    assert_eq!(size(17), Some(200));
    assert_eq!(size(18), None);
}

#[test]
fn scheduling_delay_excludes_previous_execution_and_recovers_missing_ready_records() {
    let model = Model::from_snapshot(snapshot(vec![
        // The snapshot contains one recorder's buffer at a time, not one global timeline.
        runtime_event(2, 1, 120, 1, EventKind::TaskReady, None, 7, 17, 0, 0),
        runtime_event(2, 2, 220, 1, EventKind::TaskPollStarted, Some(2), 7, 17, 20, 0),
        runtime_event(2, 3, 230, 1, EventKind::TaskPollFinished, Some(2), 7, 17, 10, 0),
        runtime_event(2, 4, 240, 1, EventKind::TaskReady, None, 7, 17, 0, 0),
        runtime_event(2, 5, 245, 1, EventKind::TaskPollStarted, Some(2), 7, 17, 5, 0),
        runtime_event(2, 6, 250, 1, EventKind::TaskPollFinished, Some(2), 7, 17, 5, 0),
        runtime_event(2, 7, 290, 1, EventKind::TaskPollStarted, Some(2), 7, 17, 30, 0),
        runtime_event(2, 8, 291, 1, EventKind::TaskPollFinished, Some(2), 7, 17, 1, 0),
        runtime_event(1, 1, 100, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        runtime_event(1, 2, 200, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 100, 0),
    ]))
    .unwrap();

    let task = task(&model, 7);
    assert_eq!(
        task.polls().iter().map(Poll::scheduling_delay).collect::<Vec<_>>(),
        [None, Some(20), Some(5), Some(30)].map(|delay| delay.map(Duration::from_nanos))
    );
    assert_eq!(task.summary().scheduling_time.total, Duration::from_nanos(55));
}

#[test]
fn legacy_poll_markers_keep_wake_latency_separate_from_scheduling() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 100, 1, EventKind::TaskPollStarted, None, 7, 0, 7, 1),
        runtime_event(1, 2, 110, 1, EventKind::TaskPollFinished, None, 7, 0, 10, 0),
        runtime_event(1, 3, 120, 1, EventKind::TaskPollStarted, None, 7, 0, 0, 2),
        runtime_event(1, 4, 125, 1, EventKind::TaskPollFinished, None, 7, 0, 5, 0),
        runtime_event(1, 5, 150, 1, EventKind::TaskPollStarted, None, 7, 0, 15, 2),
        runtime_event(1, 6, 151, 1, EventKind::TaskPollFinished, None, 7, 0, 1, 2),
    ]))
    .unwrap();

    let task = task(&model, 7);
    assert_eq!(task.wake_durations(), [Duration::from_nanos(7)]);
    assert_eq!(task.summary().scheduling_time.samples, 2);
    assert_eq!(task.polls()[0].scheduling_delay(), None);
    assert_eq!(task.polls()[1].scheduling_delay(), Some(Duration::ZERO));
    assert_eq!(task.polls()[2].scheduling_delay(), Some(Duration::from_nanos(15)));
    assert_eq!(task.polls()[2].outcome(), Some(&TaskOutcome::Cancelled));
}

#[test]
fn initial_queue_wait_counts_once_on_the_activation_worker_and_not_as_a_poll_delay() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(2, 1, 80_000_000, 1, EventKind::TaskMaterialized, Some(2), 7, 17, 60_000_000, 0),
        runtime_event(2, 2, 82_000_000, 1, EventKind::TaskPollStarted, Some(2), 7, 17, 0, 0),
        runtime_event(2, 3, 83_000_000, 1, EventKind::TaskPollFinished, Some(2), 7, 17, 1_000_000, 0),
        runtime_event(2, 4, 85_000_000, 1, EventKind::TaskMaterialized, Some(2), 8, 17, 0, 0),
        runtime_event(2, 5, 86_000_000, 1, EventKind::TaskPollStarted, Some(2), 8, 17, 0, 0),
        runtime_event(2, 6, 87_000_000, 1, EventKind::TaskPollFinished, Some(2), 8, 17, 1_000_000, 0),
        runtime_event(2, 7, 87_000_000, 1, EventKind::TaskCompleted, Some(2), 8, 17, 0, 0),
        runtime_event(1, 1, 90_000_000, 1, EventKind::TaskReady, None, 7, 17, 0, 0),
        runtime_event(1, 2, 94_000_000, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 4_000_000, 0),
        runtime_event(1, 3, 95_000_000, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 1_000_000, 0),
    ]))
    .unwrap();

    let migrating = task(&model, 7);
    let wait = migrating.initial_queue_wait().unwrap();
    assert_eq!(wait.worker, WorkerId::from_raw(2));
    assert_eq!(wait.activated_at, EventTimestamp::from_ticks(80_000_000));
    assert_eq!(wait.duration, Duration::from_millis(60));
    assert_eq!(migrating.polls()[0].scheduling_delay(), None);
    assert_eq!(migrating.polls()[1].scheduling_delay(), Some(Duration::from_millis(4)));
    assert_eq!(migrating.summary().scheduling_time.samples, 2);
    assert_eq!(migrating.summary().scheduling_time.total, Duration::from_millis(64));
    assert_eq!(task(&model, 8).summary().scheduling_time.mean, Some(Duration::ZERO));

    let workers = model.runtime().runtimes()[0].workers();
    assert_eq!(workers[0].task_groups()[0].scheduling_delays(), [Duration::from_millis(4)]);
    assert_eq!(workers[0].summary().scheduling_time.samples, 1);
    assert_eq!(
        workers[1].task_groups()[0].scheduling_delays(),
        [Duration::from_millis(60), Duration::ZERO]
    );
    assert_eq!(workers[1].summary().scheduling_time.samples, 2);
}

#[test]
fn scheduling_report_preserves_the_initial_wait_and_wake_to_poll_populations() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 30_000_000, 1, EventKind::TaskMaterialized, Some(1), 7, 17, 20_000_000, 0),
        runtime_event(1, 2, 31_000_000, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        runtime_event(1, 3, 32_000_000, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 1_000_000, 0),
        runtime_event(2, 1, 35_000_000, 1, EventKind::TaskReady, None, 7, 17, 0, 0),
        runtime_event(2, 2, 40_000_000, 1, EventKind::TaskPollStarted, Some(2), 7, 17, 5_000_000, 0),
        runtime_event(2, 3, 41_000_000, 1, EventKind::TaskPollFinished, Some(2), 7, 17, 1_000_000, 0),
        runtime_event(2, 4, 53_000_000, 1, EventKind::TaskPollStarted, Some(2), 7, 17, 11_000_000, 0),
        runtime_event(2, 5, 54_000_000, 1, EventKind::TaskPollFinished, Some(2), 7, 17, 1_000_000, 0),
        runtime_event(2, 6, 80_000_000, 1, EventKind::TaskMaterialized, Some(2), 8, 18, 60_000_000, 0),
    ]))
    .unwrap();

    let report = Analyzer::default().analyze(&model);
    let findings = report
        .findings
        .iter()
        .filter(|f| f.kind == FindingKind::LongSchedulingDelay)
        .collect::<Vec<_>>();
    assert_eq!(findings.len(), 2);
    assert_eq!(findings[0].location, "runtime #1 task #8");
    assert_eq!(findings[0].evidence, "Recorded initial queue waits: 1; mean 60ms; longest 60ms.");
    assert_eq!(findings[1].location, "runtime #1 task #7");
    assert_eq!(
        findings[1].evidence,
        "Recorded initial queue waits: 1; mean 20ms; longest 20ms. Recorded ready-to-poll delays: 2; mean 8ms; longest 11ms."
    );
}

#[test]
fn backdated_ready_queues_the_task_until_another_poll_or_a_terminal_event() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 100, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        runtime_event(1, 2, 200, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 100, 0),
        runtime_event(1, 3, 150, 1, EventKind::TaskReady, None, 7, 17, 0, 0),
        runtime_event(1, 4, 205, 1, EventKind::TaskReady, None, 8, 18, 0, 0),
        runtime_event(1, 5, 210, 1, EventKind::TaskReady, None, 9, 19, 0, 0),
        runtime_event(1, 6, 220, 1, EventKind::TaskPollStarted, Some(1), 9, 19, 0, 0),
        runtime_event(1, 7, 230, 1, EventKind::TaskPollFinished, Some(1), 9, 19, 10, 0),
        runtime_event(1, 8, 240, 1, EventKind::TaskCanceled, None, 10, 20, 0, 0),
        runtime_event(1, 9, 245, 1, EventKind::TaskReady, None, 10, 20, 0, 0),
        runtime_event(1, 10, 400, 1, EventKind::TaskCanceled, None, 11, 21, 0, 0),
        runtime_event(2, 1, 300, 1, EventKind::TaskPollStarted, Some(2), 11, 21, 0, 0),
        runtime_event(2, 2, 400, 1, EventKind::TaskPollFinished, Some(2), 11, 21, 100, 0),
        runtime_event(2, 3, 350, 1, EventKind::TaskReady, None, 11, 21, 0, 0),
    ]))
    .unwrap();

    assert_eq!(task(&model, 7).state(), &TaskState::Queued);
    assert_eq!(task(&model, 8).state(), &TaskState::Queued);
    assert_eq!(task(&model, 9).state(), &TaskState::Waiting);
    assert_eq!(task(&model, 10).state(), &TaskState::Cancelled);
    assert_eq!(task(&model, 11).state(), &TaskState::Cancelled);
}

#[test]
fn poll_outcome_requires_an_adjacent_completion_or_panic_on_the_same_recorder() {
    for (kind, thread, sequence, at, runtime, id, expected) in [
        (EventKind::TaskCompleted, 1, 3, 20, 1, 7, Some(TaskOutcome::Completed)),
        (EventKind::TaskPanicked, 1, 3, 20, 1, 7, Some(TaskOutcome::Panicked)),
        (EventKind::TaskCanceled, 1, 3, 20, 1, 7, None),
        (EventKind::TaskCompleted, 2, 3, 20, 1, 7, None),
        (EventKind::TaskPanicked, 1, 4, 20, 1, 7, None),
        (EventKind::TaskCompleted, 1, 3, 21, 1, 7, None),
        (EventKind::TaskCompleted, 1, 3, 20, 1, 8, None),
        (EventKind::TaskCompleted, 1, 3, 20, 2, 7, None),
    ] {
        let model = Model::from_snapshot(snapshot(vec![
            runtime_event(1, 1, 10, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
            runtime_event(1, 2, 20, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 10, 0),
            runtime_event(thread, sequence, at, runtime, kind, Some(1), id, 17, 0, 0),
        ]))
        .unwrap();
        let id = PollId::new(ThreadId::new(1), EventSequence::new(1), EventSequence::new(2));
        let poll = task(&model, 7).poll(&id).unwrap();
        assert_eq!(
            poll.outcome(),
            expected.as_ref(),
            "{kind:?} on recorder {thread} at {sequence}/{at}"
        );
        assert_eq!(poll.events().len(), 2);
    }
}

#[test]
fn adjacent_terminal_events_do_not_make_conflicting_polls_eligible() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 10, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        runtime_event(1, 2, 20, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 10, 0),
        runtime_event(1, 3, 20, 1, EventKind::TaskCompleted, Some(1), 7, 17, 0, 0),
        runtime_event(2, 1, 11, 1, EventKind::TaskPollStarted, Some(2), 7, 17, 0, 0),
        runtime_event(2, 2, 19, 1, EventKind::TaskPollFinished, Some(2), 7, 17, 8, 0),
        runtime_event(2, 3, 19, 1, EventKind::TaskPanicked, Some(2), 7, 17, 0, 0),
        runtime_event(2, 4, 30, 1, EventKind::TaskPollStarted, Some(2), 8, 18, 0, 0),
        runtime_event(2, 5, 40, 1, EventKind::TaskPollFinished, Some(3), 8, 18, 10, 0),
        runtime_event(2, 6, 40, 1, EventKind::TaskPanicked, Some(3), 8, 18, 0, 0),
    ]))
    .unwrap();

    let runtime = &model.runtime().runtimes()[0];
    assert!(runtime.tasks().all(|task| task.polls().is_empty()));
    assert_eq!(runtime.diagnostics().skipped_polls(), 3);
    let diagnostics = runtime.diagnostics().entries().iter().map(|entry| {
        assert_eq!(entry.runtime_id(), runtime.id());
        let boundary = model.capture().events().get(&entry.event_id().unwrap()).unwrap();
        assert_eq!(boundary.kind(), EventKind::TaskPollFinished);
        (entry.task_id().unwrap().get(), entry.kind().clone())
    });
    assert_eq!(
        diagnostics.collect::<Vec<_>>(),
        [
            (7, DiagnosticKind::ConcurrentPoll),
            (7, DiagnosticKind::ConcurrentPoll),
            (8, DiagnosticKind::ConflictingPoll)
        ]
    );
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
fn duration_summaries_use_the_floor_midpoint_for_even_samples() {
    let mut events = vec![runtime_event(1, 1, 1, 1, EventKind::TaskEnqueued, None, 1, 17, 0, 0)];
    events.extend(poll_events(2, 2, &[1, 9, 5]));
    events.extend(poll_events(3, 3, &[200, 400]));
    events.extend(poll_events(4, 4, &[0, 0]));
    events.extend(poll_events(5, 5, &[0, u64::MAX]));
    let model = Model::from_snapshot(snapshot(events)).unwrap();

    let empty = &task(&model, 1).summary().poll_time;
    assert_eq!(empty.samples, 0);
    assert_eq!(empty.total, Duration::ZERO);
    assert_eq!(empty.mean, None);
    assert_eq!(empty.median, None);
    assert_eq!(empty.maximum, None);
    assert_eq!(task(&model, 2).summary().poll_time.median, Some(Duration::from_nanos(5)));
    assert_eq!(task(&model, 3).summary().poll_time.median, Some(Duration::from_nanos(300)));
    assert_eq!(task(&model, 4).summary().poll_time.median, Some(Duration::ZERO));
    assert_eq!(task(&model, 5).summary().poll_time.median, Some(Duration::from_nanos(u64::MAX / 2)));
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
        runtime_event(3, 1, 50, 1, EventKind::MutexAccess, None, 42, 0, 0, 0),
    ]))
    .unwrap();

    let first_key = seismograph_model::runtime::TaskKey::new(RuntimeId::from_raw(1).unwrap(), TaskId::from_raw(7).unwrap());
    let second_key = seismograph_model::runtime::TaskKey::new(RuntimeId::from_raw(1).unwrap(), TaskId::from_raw(8).unwrap());
    let first = model.task_history().task(&first_key).unwrap();
    let second = model.task_history().task(&second_key).unwrap();
    let first_occurrence = &first.operations()[0].occurrences()[0];
    let second_occurrence = &second.operations()[0].occurrences()[0];

    assert_eq!(model.task_history().summary().attributed(), 2);
    assert_eq!(model.task_history().summary().unassigned(), 1);
    assert_eq!(first.events(), 1);
    assert_eq!(second.events(), 1);
    assert_eq!(first.key(), &first_key);
    assert_eq!(second.key(), &second_key);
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
fn task_operation_occurrences_follow_captured_time_before_object_identity() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 10, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        operation_event(1, 2, 15, EventKind::MutexAccess, 9),
        operation_event(1, 3, 20, EventKind::MutexAccess, 1),
        runtime_event(1, 4, 25, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 15, 0),
    ]))
    .unwrap();
    let key = TaskKey::new(RuntimeId::from_raw(1).unwrap(), TaskId::from_raw(7).unwrap());
    let operation = model
        .task_history()
        .task(&key)
        .unwrap()
        .operations()
        .iter()
        .find(|operation| operation.operation() == Operation::MutexAccess)
        .unwrap();

    assert_eq!(
        operation
            .occurrences()
            .iter()
            .map(|occurrence| occurrence.event_id().get())
            .collect::<Vec<_>>(),
        [1, 2]
    );
    assert_eq!(
        operation.occurrences().iter().map(Occurrence::identity).collect::<Vec<_>>(),
        [
            &ObjectIdentity::Address(ObjectId::new(9)),
            &ObjectIdentity::Address(ObjectId::new(1))
        ]
    );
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
        operation_event(12, 2, 8, EventKind::ArcClone, 4),
    ]);
    input.sources.push(encode_source(&source_snapshot).unwrap());
    input.events.events.last_mut().unwrap().call_stack.push(Address::new(1));
    input.symbols.push(Symbol {
        address: Address::new(1),
        name: Some("example::clone".into()),
        filename: None,
        line: None,
        column: None,
    });

    let model = Model::from_snapshot(input).unwrap();

    assert_eq!(model.runtime().runtimes().len(), 2);
    let runtime = model.runtime().get(runtime_id).unwrap();
    assert_eq!(runtime.name(), "source runtime");
    assert_eq!(runtime.configured_workers(), Some(0));
    assert_eq!(runtime.lifecycle_backtraces(), Some(BacktraceCapture::Always));
    assert_eq!(runtime.created_at(), Some(EventTimestamp::from_ticks(2)));
    assert_eq!(runtime.retired_at(), None);
    assert_eq!(runtime.state(), RuntimeState::Stopping);
    let source_worker = runtime
        .workers()
        .iter()
        .find(|worker| worker.key().worker_id() == Some(worker_id))
        .unwrap();
    assert_eq!(source_worker.state(), Some(WorkerState::Parked));
    assert_eq!(source_worker.processor_index(), Some(0));
    assert_eq!(source_worker.key().runtime_id(), runtime_id);
    assert_eq!(runtime.async_workers().next_back().unwrap().key(), source_worker.key());
    let unassigned = runtime.unknown_workers().next().unwrap();
    assert_eq!(unassigned.key().worker_id(), None);
    let task = unassigned.task_groups()[0].tasks().next().unwrap();
    assert_eq!(unassigned.task_groups()[0].tasks().next_back().unwrap().key(), task.key());
    assert_eq!(task.body_size(), None);
    assert!(task.spawn_event().is_some());
    assert_eq!(task.location().unwrap().file(), "src/task.rs");
    assert_eq!(task.polls().len(), 1);

    let filtered = model
        .filter(&Filter::parse("crate:example", "", false, RuntimeStackMode::Event).unwrap())
        .unwrap();
    assert_eq!(filtered.capture().events().len(), 1);
    let runtime = filtered.runtime().get(runtime_id).unwrap();
    assert_eq!(runtime.name(), "source runtime");
    assert!(runtime.workers().is_empty());

    let retained = model
        .filter(&Filter::parse("crate:other", "", true, RuntimeStackMode::Event).unwrap())
        .unwrap();
    assert!(
        retained
            .runtime()
            .get(runtime_id)
            .unwrap()
            .workers()
            .iter()
            .any(|worker| worker.key().worker_id() == Some(worker_id))
    );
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
    assert_eq!(execution.worker(), WorkerId::from_raw(3).unwrap());
    assert_eq!(execution.outcome(), &TaskOutcome::Completed);
    assert_eq!(execution.started_at().ticks(), 10);
    assert_eq!(execution.finished_at().ticks(), 20);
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

#[test]
fn event_only_runtime_and_worker_lifecycle_reconstructs_final_state() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 1, 1, EventKind::RuntimeCreated, None, 0, 0, 4, 0),
        runtime_event(1, 2, 2, 1, EventKind::WorkerStarted, Some(1), 1, 0, 1, 3),
        runtime_event(1, 3, 3, 1, EventKind::WorkerParked, Some(1), 1, 0, 0, 0),
        runtime_event(1, 4, 4, 1, EventKind::WorkerUnparked, Some(1), 1, 0, 0, 0),
        runtime_event(1, 5, 5, 1, EventKind::WorkerStopped, Some(1), 1, 0, 0, 0),
        runtime_event(1, 6, 6, 1, EventKind::RuntimeStopping, None, 0, 0, 0, 0),
        runtime_event(1, 7, 7, 1, EventKind::RuntimeStopped, None, 0, 0, 0, 0),
        runtime_event(1, 8, 8, 1, EventKind::InstanceRelocated, Some(1), 7, 0, 0, 0),
        runtime_event(1, 9, 9, 1, EventKind::TransferStarted, Some(1), 99, 8, 0, 0),
        runtime_event(1, 10, 10, 1, EventKind::TransferFinished, Some(1), 99, 8, 0, 0),
        runtime_event(1, 11, 11, 1, EventKind::BlockingTaskStarted, None, 12, 22, 0, 0),
    ]))
    .unwrap();
    let runtime = &model.runtime().runtimes()[0];
    assert_eq!(runtime.configured_workers(), Some(4));
    assert_eq!(runtime.created_at(), Some(EventTimestamp::from_ticks(1)));
    assert_eq!(runtime.retired_at(), Some(EventTimestamp::from_ticks(7)));
    assert_eq!(runtime.state(), RuntimeState::Stopped);
    let worker = runtime
        .workers()
        .iter()
        .find(|worker| worker.key().worker_id() == WorkerId::from_raw(1))
        .unwrap();
    assert_eq!(worker.state(), Some(WorkerState::Stopped));
    assert_eq!((worker.summary().parks, worker.summary().unparks), (1, 1));
    assert_eq!(task(&model, 7).state(), &TaskState::Unknown);
    assert_eq!(task(&model, 8).state(), &TaskState::Unknown);
    assert!(task(&model, 12).execution().is_none());
}

#[test]
fn crossed_and_sequential_polls_keep_specific_diagnostics() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 10, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        runtime_event(1, 2, 11, 1, EventKind::TaskPollStarted, Some(1), 8, 18, 0, 0),
        runtime_event(1, 3, 12, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 2, 0),
        runtime_event(2, 1, 20, 1, EventKind::TaskPollStarted, Some(2), 9, 19, 0, 0),
        runtime_event(2, 3, 22, 1, EventKind::TaskPollFinished, Some(2), 9, 19, 2, 0),
        runtime_event(3, 1, 30, 1, EventKind::TaskPollStarted, Some(3), 9, 19, 0, 0),
        runtime_event(3, 2, 31, 1, EventKind::TaskPollFinished, Some(3), 9, 19, 1, 3),
        ordinary_event(3, 3, 31, 1),
        runtime_event(2, 4, 40, 1, EventKind::TaskPollStarted, Some(2), 10, 20, 0, 0),
        runtime_event(2, 5, 41, 1, EventKind::TaskPollFinished, Some(2), 10, 20, 1, 0),
        runtime_event(3, 4, 50, 1, EventKind::TaskPollStarted, Some(3), 10, 20, 0, 0),
        runtime_event(3, 5, 51, 1, EventKind::TaskPollFinished, Some(3), 10, 20, 1, 0),
        runtime_event(4, 1, 60, 1, EventKind::TaskPollStarted, Some(4), 11, 21, 0, 0),
        runtime_event(4, 2, 61, 1, EventKind::TaskPollFinished, Some(4), 11, 21, 1, 0),
        ordinary_event(4, 3, 61, 1),
    ]))
    .unwrap();
    let kinds = model
        .runtime()
        .diagnostics()
        .entries()
        .iter()
        .map(seismograph_model::runtime::Diagnostic::kind)
        .collect::<Vec<_>>();
    assert!(kinds.contains(&&DiagnosticKind::ConflictingPoll));
    assert!(kinds.contains(&&DiagnosticKind::DiscontinuousPoll));
    let poll = task(&model, 9)
        .poll(&PollId::new(ThreadId::new(3), EventSequence::new(1), EventSequence::new(2)))
        .unwrap();
    assert_eq!(poll.outcome(), Some(&TaskOutcome::Panicked));
    assert_eq!(poll.id().start_sequence(), EventSequence::new(1));
    assert_eq!(poll.id().finish_sequence(), EventSequence::new(2));
    assert_eq!(poll.id().thread_id(), ThreadId::new(3));
    assert_eq!(task(&model, 10).polls().len(), 2);
    assert_eq!(task(&model, 11).polls()[0].outcome(), None);
}

#[test]
fn rejected_blocking_executions_link_to_the_retained_finish_without_attributing_work() {
    let start = || runtime_event(1, 1, 10, 1, EventKind::BlockingTaskStarted, Some(1), 8, 17, 0, 0);
    let finish = |worker| runtime_event(1, 3, 20, 1, EventKind::BlockingTaskCompleted, Some(worker), 8, 17, 10, 0);
    let mut sampled = Policy::all(false);
    sampled.event_sampling = seismograph::recorder::EventSampling::one_in(2).unwrap();
    for (records, policy, reason) in [
        (vec![finish(1)], Policy::all(false), DiagnosticKind::MissingExecutionStart),
        (vec![start(), finish(1)], Policy::all(false), DiagnosticKind::DiscontinuousExecution),
        (vec![start(), finish(2)], Policy::all(false), DiagnosticKind::ConflictingExecution),
        (vec![start(), finish(1)], Policy::default(), DiagnosticKind::ExecutionEventsDisabled),
        (vec![start(), finish(1)], sampled, DiagnosticKind::ExecutionEventsSampled),
        (
            vec![start(), operation_event(1, 2, 25, EventKind::ArcClone, 1), finish(1)],
            Policy::all(false),
            DiagnosticKind::ReversedExecutionTimestamp,
        ),
    ] {
        let mut input = snapshot(records);
        input.events.recording.runtime_tasks = policy;
        let model = Model::from_snapshot(input).unwrap();
        let runtime = &model.runtime().runtimes()[0];
        let diagnostics = runtime.diagnostics();
        let [issue] = diagnostics.entries() else {
            panic!("expected one rejection for {reason:?}")
        };
        assert_eq!(issue.kind(), &reason);
        assert_eq!(diagnostics.skipped_executions(), 1);
        assert_eq!(issue.runtime_id(), runtime.id());
        assert_eq!(issue.task_id(), TaskId::from_raw(8));
        assert_eq!(
            model.capture().events().get(&issue.event_id().unwrap()).unwrap().kind(),
            EventKind::BlockingTaskCompleted
        );
        assert!(task(&model, 8).execution().is_none());
        assert_eq!(model.task_history().summary().attributed(), 0);
    }
}

#[test]
fn runtime_debug_summaries_do_not_expand_descendants_or_raw_events() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 1, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        runtime_event(1, 2, 8, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 7, 0),
        runtime_event(2, 1, 1, 1, EventKind::BlockingTaskStarted, Some(2), 8, 18, 0, 0),
        runtime_event(2, 2, 8, 1, EventKind::BlockingTaskCompleted, Some(2), 8, 18, 7, 0),
    ]))
    .unwrap();
    let runtime = &model.runtime().runtimes()[0];
    let worker = &runtime.workers()[0];
    let group = &worker.task_groups()[0];
    let task_debug = format!("{:?}", task(&model, 7));
    let poll = format!("{:?}", task(&model, 7).polls()[0]);
    let execution = format!("{:?}", task(&model, 8).execution().unwrap());
    for (parent, child) in [
        (format!("{:?}", model.runtime()), format!("{runtime:?}")),
        (format!("{runtime:?}"), format!("{worker:?}")),
        (format!("{worker:?}"), format!("{group:?}")),
        (format!("{group:?}"), task_debug.clone()),
        (task_debug, poll.clone()),
    ] {
        assert!(!parent.contains(&child), "{parent}");
    }
    for measurement in [poll, execution] {
        assert!(
            measurement.contains("events: 2") && !measurement.contains("RuntimeEvent"),
            "{measurement}"
        );
    }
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
