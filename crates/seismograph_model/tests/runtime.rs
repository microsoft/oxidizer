// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public runtime hierarchy and strict lifecycle contracts.

#![cfg(not(miri))] // pure safe offline runtime-hierarchy analysis is covered natively and under cargo careful; other seismograph_model tests cover Miri.
#![expect(clippy::too_many_arguments, reason = "test events expose the fixed runtime payload")]
#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

use std::time::Duration;

use seismograph::Location;
use seismograph::recorder::event::{
    Address, BacktraceCapture, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, NumericEvent, ObjectId,
};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId};
use seismograph::recorder::thread::ThreadId;
use seismograph::recorder::{Configuration, Policies, Policy};
use seismograph::snapshot::{DecodedSnapshot, SourceSnapshot, Symbol};
use seismograph_model::filter::{Filter, RuntimeStackMode};
use seismograph_model::hotspot::{Analyzer, FindingKind};
use seismograph_model::operations::Operation;
use seismograph_model::runtime::{
    BusyPeriodSummary, CycleSummary, DiagnosticKind, Poll, PollId, Task, TaskKey, TaskKind, TaskState, WorkerKind, WorkerState,
};
use seismograph_model::task_history::Occurrence;
use seismograph_model::{Model, ObjectIdentity};
use seismograph_runtime::snapshot::{Runtime, RuntimeState, Snapshot, source};
use seismograph_runtime::{Runtime as InstrumentedRuntime, TaskIdentity, TaskOutcome, TaskProperties};

fn descriptor_location(descriptor: u64) -> Location {
    Location::new(format!("src/task_{descriptor}.rs"), u32::try_from(descriptor).unwrap(), 1)
}

fn runtime_event(
    thread: u64,
    sequence: u64,
    timestamp: u64,
    runtime: u64,
    kind: EventKind,
    _worker: Option<u64>,
    task: u64,
    related: u64,
    value_0: u64,
    value_1: u64,
) -> Event {
    let location_id = match kind {
        EventKind::TaskSpawned => value_0,
        EventKind::TaskReady
        | EventKind::TaskPollStarted
        | EventKind::TaskPollFinished
        | EventKind::TaskCompleted
        | EventKind::TaskCanceled
        | EventKind::TaskPanicked
        | EventKind::BlockingTaskSpawned
        | EventKind::BlockingTaskStarted
        | EventKind::BlockingTaskCompleted
        | EventKind::BlockingTaskCanceled
        | EventKind::BlockingTaskPanicked => related,
        _ => 0,
    };
    let (related_id, value_0, value_1) = match kind {
        EventKind::TaskSpawned | EventKind::BlockingTaskSpawned => (related, value_1.saturating_sub(1), 0),
        EventKind::BlockingTaskStarted => (0, value_0, value_1.saturating_sub(1)),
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
    let event = Event::new(
        ThreadId::new(thread),
        EventSequence::new(sequence),
        kind,
        RuntimeEvent::new(RuntimeId::from_raw(runtime).unwrap())
            .subject_id(task)
            .related_id(related_id)
            .value_0(value_0)
            .value_1(value_1),
    )
    .timestamp(EventTimestamp::from_ticks(timestamp));
    if location_id != 0 {
        event.location(descriptor_location(location_id))
    } else {
        event
    }
}

fn ordinary_event(thread: u64, sequence: u64, timestamp: u64, object: u64) -> Event {
    Event::new(
        ThreadId::new(thread),
        EventSequence::new(sequence),
        EventKind::CacheHit,
        EventPayload::Numeric(NumericEvent::new(ObjectId::new(object)).value(object)),
    )
    .timestamp(EventTimestamp::from_ticks(timestamp))
}

fn operation_event(thread: u64, sequence: u64, timestamp: u64, kind: EventKind, object: u64) -> Event {
    Event::new(
        ThreadId::new(thread),
        EventSequence::new(sequence),
        kind,
        EventPayload::Object(ObjectId::new(object)),
    )
    .timestamp(EventTimestamp::from_ticks(timestamp))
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
    {
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.total_events = u64::try_from(events.len()).unwrap();
            value.recording = Policies::new().runtime_tasks(Policy::enabled());
            value.events = events;
            value
        };
        value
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
        None => runtime_event(1, id, id, 1, EventKind::TaskSpawned, None, id, 0, descriptor, 0),
    });
    let model = Model::from_snapshot(snapshot(Vec::from(records))).unwrap();
    let worker = model.runtime().runtimes()[0].unknown_workers().next().unwrap();
    let size = |descriptor| {
        let expected_file = format!("src/task_{descriptor}.rs");
        worker
            .task_groups()
            .iter()
            .find(|group| group.location().is_some_and(|location| location.file() == expected_file))
            .unwrap()
            .body_size()
    };
    assert_eq!(size(17), Some(200));
    assert_eq!(size(18), None);
}

#[test]
fn spawned_task_keeps_parent_location_and_body_size() {
    let model = Model::from_snapshot(snapshot(vec![runtime_event(
        9,
        1,
        10,
        1,
        EventKind::TaskSpawned,
        Some(4),
        7,
        5,
        17,
        201,
    )]))
    .unwrap();
    let task = task(&model, 7);

    assert_eq!(task.parent(), TaskId::from_raw(5));
    assert_eq!(task.call_site().location().unwrap().file(), "src/task_17.rs");
    assert_eq!(task.body_size(), Some(200));
    assert!(task.workers().is_empty());
    assert_eq!(task.state(), &TaskState::Queued);
    assert_eq!(task.kind(), &TaskKind::Asynchronous);
    assert_eq!(model.runtime().runtimes()[0].workers().len(), 1);
    assert_eq!(model.runtime().runtimes()[0].workers()[0].key().thread_id(), None);
}

#[test]
fn unfinished_poll_keeps_the_worker_current_task() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(9, 1, 10, 1, EventKind::TaskPollStarted, Some(4), 7, 17, 0, 0),
        runtime_event(9, 2, 11, 1, EventKind::TaskCompleted, Some(4), 8, 18, 0, 0),
    ]))
    .unwrap();
    let runtime = &model.runtime().runtimes()[0];
    assert_eq!(runtime.created_at(), None);
    let worker = runtime.workers().iter().find(|worker| worker.current_task().is_some()).unwrap();

    assert_eq!(worker.current_task(), TaskId::from_raw(7));
    assert_eq!(worker.thread_id(), Some(ThreadId::new(9)));
    assert_eq!(task(&model, 7).state(), &TaskState::Running);
    assert_eq!(runtime.diagnostics().skipped_polls(), 1);
    assert_eq!(runtime.diagnostics().entries()[0].kind(), &DiagnosticKind::MissingPollFinish);
    assert_eq!(runtime.diagnostics().entries()[0].task_id(), TaskId::from_raw(7));
    assert_eq!(runtime.diagnostics().entries()[0].event_id().unwrap().get(), 0);
}

#[test]
fn worker_lifecycle_events_are_grouped_by_recorder_thread() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 1, 1, EventKind::WorkerStarted, Some(1), 1, 0, 1, 3),
        runtime_event(2, 1, 2, 1, EventKind::WorkerParked, Some(1), 1, 0, 0, 0),
    ]))
    .unwrap();
    let workers = model.runtime().runtimes()[0].workers();
    assert_eq!(workers.len(), 2);
    assert_eq!(workers[0].thread_id(), Some(ThreadId::new(1)));
    assert_eq!(workers[0].state(), Some(WorkerState::Running));
    assert_eq!(workers[1].thread_id(), Some(ThreadId::new(2)));
    assert_eq!(workers[1].state(), Some(WorkerState::Parked));
    assert_eq!((workers[1].summary().parks, workers[1].summary().unparks), (1, 0));
}

#[test]
fn first_location_wins_and_blocking_terminal_events_set_kind_and_state() {
    let transfer = runtime_event(1, 8, 8, 1, EventKind::TransferStarted, Some(1), 99, 12, 0, 0).location(descriptor_location(22));
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 1, 1, EventKind::TaskSpawned, None, 7, 0, 17, 1),
        runtime_event(1, 2, 2, 1, EventKind::TaskPollStarted, Some(1), 7, 18, 0, 0),
        runtime_event(1, 3, 3, 1, EventKind::TaskPollFinished, Some(1), 7, 18, 1, 0),
        runtime_event(1, 4, 4, 1, EventKind::BlockingTaskCompleted, None, 8, 19, 0, 0),
        runtime_event(1, 5, 5, 1, EventKind::BlockingTaskPanicked, None, 9, 20, 0, 0),
        runtime_event(1, 6, 6, 1, EventKind::BlockingTaskCanceled, None, 10, 21, 0, 0),
        runtime_event(1, 7, 7, 1, EventKind::BlockingTaskSpawned, None, 11, 5, 0, 201),
        transfer,
    ]))
    .unwrap();

    assert_eq!(task(&model, 7).call_site().location().unwrap().file(), "src/task_17.rs");
    for (id, state) in [(8, TaskState::Completed), (9, TaskState::Panicked), (10, TaskState::Cancelled)] {
        assert_eq!(task(&model, id).kind(), &TaskKind::Blocking);
        assert_eq!(task(&model, id).state(), &state);
    }
    assert_eq!(task(&model, 11).parent(), TaskId::from_raw(5));
    assert_eq!(task(&model, 11).body_size(), Some(200));
    assert_eq!(task(&model, 11).kind(), &TaskKind::Blocking);
    assert_eq!(task(&model, 12).kind(), &TaskKind::Unknown);
    let outcomes = model.runtime().runtimes()[0]
        .workers()
        .iter()
        .flat_map(seismograph_model::runtime::Worker::task_groups)
        .fold(
            seismograph_model::runtime::TaskOutcomeSummary::default(),
            |mut total: seismograph_model::runtime::TaskOutcomeSummary, group| {
                total.active += group.summary().outcomes.active;
                total.completed += group.summary().outcomes.completed;
                total.cancelled += group.summary().outcomes.cancelled;
                total.panicked += group.summary().outcomes.panicked;
                total
            },
        );
    assert_eq!((outcomes.completed, outcomes.cancelled, outcomes.panicked), (1, 1, 1));
}

#[test]
fn a_retained_poll_finish_identifies_an_async_task_without_earlier_events() {
    let model = Model::from_snapshot(snapshot(vec![runtime_event(
        1,
        2,
        20,
        1,
        EventKind::TaskPollFinished,
        Some(1),
        7,
        17,
        10,
        0,
    )]))
    .unwrap();

    assert_eq!(task(&model, 7).kind(), &TaskKind::Asynchronous);
}

#[test]
fn spawn_and_poll_on_one_thread_share_one_worker_group() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 1, 1, EventKind::TaskSpawned, None, 7, 0, 17, 0),
        runtime_event(1, 2, 2, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        runtime_event(1, 3, 3, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 1, 0),
    ]))
    .unwrap();
    let runtime = &model.runtime().runtimes()[0];

    assert_eq!(runtime.workers().len(), 1);
    assert_eq!(runtime.workers()[0].key().thread_id(), Some(ThreadId::new(1)));
    assert!(runtime.workers().iter().all(|worker| worker.summary().tasks == 1));
}

#[test]
fn disabled_runtime_policy_rejects_otherwise_complete_polls() {
    let mut input = snapshot(vec![
        runtime_event(1, 1, 1, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        runtime_event(1, 2, 2, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 1, 0),
    ]);
    input.events.recording.runtime_tasks = Policy::default();
    let model = Model::from_snapshot(input).unwrap();

    assert!(task(&model, 7).polls().is_empty());
    assert_eq!(model.runtime().diagnostics().skipped_polls(), 1);
    assert_eq!(
        model.runtime().diagnostics().entries()[0].kind(),
        &DiagnosticKind::RuntimeEventsDisabled
    );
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
        task.polls().iter().map(Poll::poll_delay).collect::<Vec<_>>(),
        [None, Some(20), Some(5), Some(30)].map(|delay| delay.map(Duration::from_nanos))
    );
    assert_eq!(task.summary().poll_delay.total, Duration::from_nanos(55));
}

#[test]
fn typed_poll_delay_accepts_the_smallest_positive_recorded_interval() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 10, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 1, 0),
        runtime_event(1, 2, 11, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 1, 0),
    ]))
    .unwrap();

    assert_eq!(task(&model, 7).polls()[0].poll_delay(), Some(Duration::from_nanos(1)));
}

#[test]
fn queue_time_counts_once_on_the_first_poll_worker_and_is_optional_when_events_are_missing() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(3, 1, 20_000_000, 1, EventKind::TaskSpawned, None, 7, 0, 17, 0),
        runtime_event(2, 1, 80_000_000, 1, EventKind::TaskPollStarted, Some(2), 7, 17, 0, 1),
        runtime_event(2, 2, 83_000_000, 1, EventKind::TaskPollFinished, Some(2), 7, 17, 0, 0),
        // Same-tick spawn on a higher thread id still computes a zero queue time.
        runtime_event(3, 2, 86_000_000, 1, EventKind::TaskSpawned, None, 8, 0, 17, 201),
        runtime_event(2, 3, 86_000_000, 1, EventKind::TaskPollStarted, Some(2), 8, 17, 0, 1),
        runtime_event(2, 4, 87_000_000, 1, EventKind::TaskPollFinished, Some(2), 8, 17, 1_000_000, 0),
        runtime_event(2, 5, 87_000_000, 1, EventKind::TaskCompleted, Some(2), 8, 17, 0, 0),
        runtime_event(1, 1, 90_000_000, 1, EventKind::TaskReady, None, 7, 17, 0, 0),
        runtime_event(1, 2, 94_000_000, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 4_000_000, 0),
        runtime_event(1, 3, 95_000_000, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 0, 0),
        // Missing spawn event leaves queue time absent, but poll finish can still supply body size.
        runtime_event(2, 6, 96_000_000, 1, EventKind::TaskPollStarted, Some(2), 9, 18, 0, 1),
        runtime_event(2, 7, 97_000_000, 1, EventKind::TaskPollFinished, Some(2), 9, 18, 128, 0),
        // Missing first poll (wake observed before retained poll) leaves queue time absent.
        runtime_event(3, 3, 10_000_000, 1, EventKind::TaskSpawned, None, 10, 0, 19, 0),
        runtime_event(2, 8, 98_000_000, 1, EventKind::TaskReady, None, 10, 19, 0, 0),
        runtime_event(2, 9, 99_000_000, 1, EventKind::TaskPollStarted, Some(2), 10, 19, 1_000_000, 0),
        runtime_event(2, 10, 100_000_000, 1, EventKind::TaskPollFinished, Some(2), 10, 19, 0, 0),
    ]))
    .unwrap();

    let migrating = task(&model, 7);
    assert_eq!(migrating.body_size(), None);
    let queue_time = migrating.queue_time().unwrap();
    assert_eq!(queue_time.worker, ThreadId::new(2));
    assert_eq!(queue_time.started_at, EventTimestamp::from_ticks(80_000_000));
    assert_eq!(queue_time.duration, Duration::from_millis(60));
    assert_eq!(migrating.polls()[0].poll_delay(), None);
    assert_eq!(migrating.polls()[1].poll_delay(), Some(Duration::from_millis(4)));
    assert_eq!(migrating.summary().poll_delay.samples, 2);
    assert_eq!(migrating.summary().poll_delay.total, Duration::from_millis(64));
    assert_eq!(task(&model, 8).summary().poll_delay.mean, Some(Duration::ZERO));
    assert_eq!(task(&model, 8).body_size(), Some(200));
    assert_eq!(task(&model, 8).call_site().location().unwrap().file(), "src/task_17.rs");
    assert_eq!(task(&model, 9).queue_time(), None);
    assert_eq!(task(&model, 9).body_size(), Some(128));
    assert_eq!(task(&model, 10).queue_time(), None);
    assert_eq!(task(&model, 10).polls()[0].poll_delay(), Some(Duration::from_millis(1)));

    let workers = model.runtime().runtimes()[0].workers();
    assert_eq!(workers[0].task_groups()[0].poll_delays(), [Duration::from_millis(4)]);
    assert_eq!(workers[0].summary().poll_delay.samples, 1);
    assert_eq!(
        workers[1].task_groups()[0].poll_delays(),
        [Duration::from_millis(60), Duration::ZERO]
    );
    assert_eq!(workers[1].summary().poll_delay.samples, 3);
}

#[test]
fn scheduling_report_preserves_the_initial_wait_and_wake_to_poll_populations() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 11_000_000, 1, EventKind::TaskSpawned, None, 7, 0, 17, 0),
        runtime_event(1, 2, 31_000_000, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 1),
        runtime_event(1, 3, 32_000_000, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 1_000_000, 0),
        runtime_event(2, 1, 35_000_000, 1, EventKind::TaskReady, None, 7, 17, 0, 0),
        runtime_event(2, 2, 40_000_000, 1, EventKind::TaskPollStarted, Some(2), 7, 17, 5_000_000, 0),
        runtime_event(2, 3, 41_000_000, 1, EventKind::TaskPollFinished, Some(2), 7, 17, 1_000_000, 0),
        runtime_event(2, 4, 53_000_000, 1, EventKind::TaskPollStarted, Some(2), 7, 17, 11_000_000, 0),
        runtime_event(2, 5, 54_000_000, 1, EventKind::TaskPollFinished, Some(2), 7, 17, 1_000_000, 0),
        runtime_event(2, 6, 20_000_000, 1, EventKind::TaskSpawned, None, 8, 0, 18, 0),
        runtime_event(2, 7, 80_000_000, 1, EventKind::TaskPollStarted, Some(2), 8, 18, 0, 1),
    ]))
    .unwrap();

    let report = Analyzer::default().analyze(&model);
    let findings = report
        .findings
        .iter()
        .filter(|f| f.kind == FindingKind::LongPollDelay)
        .collect::<Vec<_>>();
    assert_eq!(findings.len(), 2);
    assert_eq!(findings[0].location, "src/task_18.rs:18:1");
    assert_eq!(findings[0].evidence, "Recorded queue times: 1; mean 60ms; longest 60ms.");
    assert_eq!(findings[1].location, "src/task_17.rs:17:1");
    assert_eq!(
        findings[1].evidence,
        "Recorded queue times: 1; mean 20ms; longest 20ms. Recorded ready-to-poll delays: 2; mean 8ms; longest 11ms."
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
fn ready_before_poll_finish_keeps_the_task_queued() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 100, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        runtime_event(1, 2, 150, 1, EventKind::TaskReady, None, 7, 17, 0, 0),
        runtime_event(1, 3, 200, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 100, 0),
    ]))
    .unwrap();

    assert_eq!(task(&model, 7).state(), &TaskState::Queued);
}

#[test]
fn lifecycle_order_uses_recorder_sequence_ready_clamping_and_global_time() {
    let sequence_order = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 2, 20, 1, EventKind::TaskSpawned, None, 7, 0, 18, 1),
        runtime_event(1, 1, 10, 1, EventKind::TaskSpawned, None, 7, 0, 17, 1),
    ]))
    .unwrap();
    assert_eq!(task(&sequence_order, 7).call_site().location().unwrap().file(), "src/task_17.rs");

    let clamped_ready = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 100, 1, EventKind::TaskPollStarted, Some(1), 8, 18, 0, 0),
        runtime_event(1, 2, 50, 1, EventKind::TaskReady, None, 8, 18, 0, 0),
    ]))
    .unwrap();
    assert_eq!(task(&clamped_ready, 8).state(), &TaskState::Queued);

    let reversed_capture_order = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 2, 50, 1, EventKind::TaskReady, None, 11, 21, 0, 0),
        runtime_event(1, 1, 100, 1, EventKind::TaskPollStarted, Some(1), 11, 21, 0, 0),
    ]))
    .unwrap();
    assert_eq!(task(&reversed_capture_order, 11).state(), &TaskState::Queued);

    let global_time = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 200, 1, EventKind::TaskReady, None, 9, 19, 0, 0),
        runtime_event(2, 1, 100, 1, EventKind::TaskPollStarted, Some(2), 9, 19, 0, 0),
    ]))
    .unwrap();
    assert_eq!(task(&global_time, 9).state(), &TaskState::Queued);

    let same_recorder_backdating = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 200, 1, EventKind::TaskReady, None, 12, 22, 0, 0),
        runtime_event(1, 2, 100, 1, EventKind::TaskPollStarted, Some(1), 12, 22, 0, 0),
    ]))
    .unwrap();
    assert_eq!(task(&same_recorder_backdating, 12).state(), &TaskState::Queued);

    let zero_time = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 0, 1, EventKind::TaskReady, None, 10, 20, 0, 0),
        runtime_event(2, 1, 0, 1, EventKind::TaskPollStarted, Some(2), 10, 20, 0, 0),
    ]))
    .unwrap();
    assert_eq!(task(&zero_time, 10).state(), &TaskState::Running);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "pure safe poll-outcome adjacency table is covered natively; other Miri tests in this target exercise runtime model decoding"
)]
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
#[cfg_attr(
    miri,
    ignore = "pure safe runtime producer terminal-outcome ordering test is covered natively; other Miri tests in this target exercise runtime model decoding"
)]
fn runtime_producer_keeps_a_terminal_outcome_adjacent_to_its_final_poll() {
    struct ResetRecording;

    impl Drop for ResetRecording {
        fn drop(&mut self) {
            seismograph::recorder(Configuration::default());
            seismograph::recorder::clear_buffers().unwrap();
        }
    }

    let _reset = ResetRecording;
    seismograph::recorder(Configuration::default().runtime_tasks(Policy::enabled()));
    seismograph::recorder::clear_buffers().unwrap();
    let runtime = InstrumentedRuntime::builder("terminal-poll-producer").build();
    let identity = TaskIdentity::from_location(std::panic::Location::caller());
    let mut lifecycle = runtime.async_task(identity).unwrap();
    lifecycle.spawned(TaskProperties::default);
    lifecycle.poll_started(true);
    lifecycle.poll_finished();

    let before = seismograph::snapshot::decode(
        seismograph::snapshot(seismograph::snapshot::SnapshotOptions::default())
            .unwrap()
            .as_bytes(),
    )
    .unwrap();
    let finished_at = before
        .events
        .events
        .iter()
        .find(|event| {
            event.kind == EventKind::TaskPollFinished && event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get())
        })
        .unwrap()
        .timestamp;
    while EventTimestamp::now() == finished_at {
        std::hint::spin_loop();
    }

    lifecycle.complete(TaskOutcome::Completed);

    let decoded = seismograph::snapshot::decode(
        seismograph::snapshot(seismograph::snapshot::SnapshotOptions::default())
            .unwrap()
            .as_bytes(),
    )
    .unwrap();
    let model = Model::from_snapshot(decoded).unwrap();
    let task = model
        .runtime()
        .runtimes()
        .iter()
        .find(|candidate| candidate.id() == runtime.id())
        .unwrap()
        .tasks()
        .find(|candidate| candidate.key().task_id().get() == identity.id().get())
        .unwrap();
    assert_eq!(task.polls().len(), 1);
    assert_eq!(task.polls()[0].outcome(), Some(&TaskOutcome::Completed));
}

#[test]
fn adjacent_terminal_events_do_not_make_concurrent_polls_eligible() {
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
    assert!(task(&model, 7).polls().is_empty());
    assert_eq!(task(&model, 8).polls().len(), 1);
    assert_eq!(task(&model, 8).polls()[0].outcome(), Some(&TaskOutcome::Panicked));
    assert_eq!(runtime.diagnostics().skipped_polls(), 2);
    let diagnostics = runtime.diagnostics().entries().iter().map(|entry| {
        assert_eq!(entry.runtime_id(), runtime.id());
        let boundary = model.capture().events().get(&entry.event_id().unwrap()).unwrap();
        assert_eq!(boundary.kind(), EventKind::TaskPollFinished);
        (entry.task_id().unwrap().get(), entry.kind().clone())
    });
    assert_eq!(
        diagnostics.collect::<Vec<_>>(),
        [(7, DiagnosticKind::ConcurrentPoll), (7, DiagnosticKind::ConcurrentPoll),]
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
        runtime_event(1, 6, 6, 1, EventKind::TransferStarted, None, 99, 10, 0, 0),
        runtime_event(1, 7, 7, 1, EventKind::TaskSpawned, None, 11, 0, 20, 0),
    ]))
    .unwrap();
    let runtime = RuntimeId::from_raw(1).unwrap();
    for (id, kind, state) in [
        (7, TaskKind::Asynchronous, TaskState::Cancelled),
        (8, TaskKind::Blocking, TaskState::Cancelled),
        (9, TaskKind::Asynchronous, TaskState::Cancelled),
        (10, TaskKind::Unknown, TaskState::Unknown),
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
    assert_eq!(task(&model, 9).call_site().location().unwrap().file(), "src/task_19.rs");
    let runtime = &model.runtime().runtimes()[0];
    assert_eq!(runtime.summary().unknown_tasks, 1);
    let outcomes = runtime
        .workers()
        .iter()
        .flat_map(seismograph_model::runtime::Worker::task_groups)
        .fold(
            seismograph_model::runtime::TaskOutcomeSummary::default(),
            |mut total: seismograph_model::runtime::TaskOutcomeSummary, group| {
                total.active += group.summary().outcomes.active;
                total.completed += group.summary().outcomes.completed;
                total.cancelled += group.summary().outcomes.cancelled;
                total.panicked += group.summary().outcomes.panicked;
                total
            },
        );
    assert_eq!(
        (outcomes.active, outcomes.completed, outcomes.cancelled, outcomes.panicked,),
        (1, 0, 3, 0)
    );
}

#[test]
#[expect(clippy::too_many_lines, reason = "one scenario checks the complete public poll hierarchy")]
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
    let mut worker_iter = runtime.async_workers();
    assert_eq!(worker_iter.size_hint(), (2, Some(2)));
    let first_worker = worker_iter.next().unwrap();
    assert_eq!(worker_iter.size_hint(), (1, Some(1)));
    let last_worker = worker_iter.next_back().unwrap();
    assert_eq!(worker_iter.size_hint(), (0, Some(0)));
    assert!(worker_iter.next().is_none());
    assert!(worker_iter.next_back().is_none());
    let workers = [first_worker, last_worker];
    assert_eq!(workers.len(), 2);
    assert_eq!(workers[0].summary().polls, 1);
    assert_eq!(workers[1].summary().polls, 1);
    assert_eq!(
        (
            model.runtime().summary().runtimes,
            model.runtime().summary().workers,
            model.runtime().summary().task_groups,
            model.runtime().summary().tasks,
            model.runtime().summary().polls,
            model.runtime().summary().executions,
        ),
        (1, 2, 2, 1, 2, 0)
    );
    assert_eq!(
        (
            runtime.summary().workers,
            runtime.summary().task_groups,
            runtime.summary().tasks,
            runtime.summary().polls,
            runtime.summary().executions,
            runtime.summary().unknown_tasks,
        ),
        (2, 2, 1, 2, 0, 0)
    );
    assert!(runtime.workers().iter().all(|worker| worker.current_task().is_none()));
    assert_eq!(
        (
            workers[0].summary().task_groups,
            workers[0].summary().tasks,
            workers[0].summary().polls,
            workers[0].summary().executions,
            workers[0].summary().parks,
            workers[0].summary().unparks,
        ),
        (1, 1, 1, 0, 0, 0)
    );
    assert_eq!(
        (
            workers[0].task_groups()[0].summary().tasks,
            workers[0].task_groups()[0].summary().polls,
            workers[0].task_groups()[0].summary().executions,
            workers[0].task_groups()[0].summary().outcomes.active,
        ),
        (1, 1, 0, 0)
    );
    assert_eq!(workers[0].summary().poll_time.median, Some(Duration::from_nanos(10)));
    let mut tasks = workers[0].task_groups()[0].tasks();
    assert_eq!(tasks.size_hint(), (1, Some(1)));
    let first = tasks.next().unwrap();
    assert_eq!(tasks.size_hint(), (0, Some(0)));
    assert!(tasks.next_back().is_none());
    let second = workers[1].task_groups()[0].tasks().next().unwrap();
    assert!(std::ptr::eq(first, second));
    assert_eq!(first.polls().len(), 2);
    assert_eq!(first.parent(), None);
    assert_eq!(first.call_site().location().unwrap().file(), "src/task_17.rs");
    assert_eq!(first.workers(), [ThreadId::new(1), ThreadId::new(2)]);
    assert_eq!(first.state(), &TaskState::Completed);
    assert_eq!(first.summary().poll_time.total, Duration::from_nanos(20));
    assert_eq!(first.summary().poll_delay.total, Duration::from_nanos(10));
    assert_eq!(
        (first.summary().events, first.summary().polls, first.summary().execution,),
        (8, 2, false)
    );
    assert_eq!(first.polls()[0].duration(), Duration::from_nanos(10));
    assert_eq!(first.polls()[0].worker(), ThreadId::new(1));
    assert_eq!(first.polls()[0].started_at(), EventTimestamp::from_ticks(20));
    assert_eq!(first.polls()[0].finished_at(), EventTimestamp::from_ticks(30));
    assert_eq!(first.polls()[0].poll_delay(), Some(Duration::from_nanos(10)));
    assert_eq!(first.polls()[1].duration(), Duration::from_nanos(10));
    assert_eq!(first.polls()[1].poll_delay(), None);
    assert_eq!(
        first.polls()[0].events().iter().map(|event| event.id().get()).collect::<Vec<_>>(),
        [3, 4, 5]
    );
    assert_eq!(
        (
            first.polls()[0].events().summary().retained,
            first.polls()[0].events().summary().selected,
        ),
        (3, 3)
    );
    assert_eq!(
        first.polls()[1].events().iter().map(|event| event.id().get()).collect::<Vec<_>>(),
        [7, 8, 9]
    );
    assert_eq!(workers[0].task_groups()[0].poll_durations(), [Duration::from_nanos(10)]);
    assert_eq!(workers[1].task_groups()[0].poll_durations(), [Duration::from_nanos(10)]);
    assert_eq!(
        first.events().iter().map(|event| event.id().get()).collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 7, 8, 9]
    );
    assert_eq!(runtime.tasks().count(), 1);
    assert_eq!(model.clone().runtime().summary(), model.runtime().summary());
}

#[test]
fn poll_event_collections_keep_capture_order_when_recorder_order_differs() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 3, 20, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 10, 0),
        runtime_event(1, 2, 10, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        runtime_event(1, 1, 0, 1, EventKind::RuntimeCreated, None, 0, 0, 1, 0),
        ordinary_event(1, 0, 0, 0),
    ]))
    .unwrap();
    let poll = &task(&model, 7).polls()[0];

    assert_eq!(poll.started_at(), EventTimestamp::from_ticks(10));
    assert_eq!(poll.finished_at(), EventTimestamp::from_ticks(20));
    assert_eq!(poll.events().iter().map(|event| event.id().get()).collect::<Vec<_>>(), [0, 1]);
}

#[test]
fn zero_duration_blocking_execution_is_complete() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 10, 1, EventKind::BlockingTaskStarted, Some(1), 7, 17, 0, 0),
        runtime_event(1, 2, 10, 1, EventKind::BlockingTaskCompleted, Some(1), 7, 17, 0, 0),
    ]))
    .unwrap();
    let execution = task(&model, 7).execution().unwrap();

    assert_eq!(execution.duration(), Duration::ZERO);
    assert_eq!(execution.started_at(), execution.finished_at());
    assert_eq!(model.runtime().diagnostics().skipped_executions(), 0);
}

#[test]
fn blocking_execution_validation_uses_recorder_sequence_not_capture_order() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 3, 20, 1, EventKind::BlockingTaskCompleted, Some(1), 7, 17, 10, 0),
        ordinary_event(1, 2, 15, 1),
        runtime_event(1, 1, 10, 1, EventKind::BlockingTaskStarted, Some(1), 7, 17, 0, 0),
    ]))
    .unwrap();
    let execution = task(&model, 7).execution().unwrap();

    assert_eq!(execution.duration(), Duration::from_nanos(10));
    assert_eq!(
        execution.events().iter().map(|event| event.id().get()).collect::<Vec<_>>(),
        [0, 1, 2]
    );
}

#[test]
fn duration_summaries_use_the_floor_midpoint_for_even_samples() {
    let mut events = vec![runtime_event(1, 1, 1, 1, EventKind::TaskSpawned, None, 1, 0, 17, 0)];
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
    assert_eq!(task(&model, 2).summary().poll_time.mean, Some(Duration::from_nanos(5)));
    assert_eq!(task(&model, 2).summary().poll_time.maximum, Some(Duration::from_nanos(9)));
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
    assert_eq!(
        model
            .task_history()
            .histories()
            .iter()
            .map(seismograph_model::task_history::ObjectHistory::identity)
            .collect::<Vec<_>>(),
        [
            &ObjectIdentity::Address(ObjectId::new(1)),
            &ObjectIdentity::Address(ObjectId::new(9))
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
fn unassigned_and_malformed_operations_do_not_hide_later_attributed_history() {
    let mut malformed_allocation = operation_event(3, 1, 1, EventKind::Allocation, 99);
    malformed_allocation.payload = EventPayload::Object(ObjectId::new(99));
    let model = Model::from_snapshot(snapshot(vec![
        ordinary_event(3, 0, 0, 0),
        malformed_allocation,
        operation_event(3, 2, 2, EventKind::MutexAccess, 1),
        runtime_event(1, 1, 10, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        operation_event(1, 2, 15, EventKind::MutexAccess, 9),
        runtime_event(1, 3, 20, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 10, 0),
    ]))
    .unwrap();
    let key = TaskKey::new(RuntimeId::from_raw(1).unwrap(), TaskId::from_raw(7).unwrap());

    assert_eq!(model.task_history().summary().unassigned(), 2);
    assert_eq!(model.task_history().summary().attributed(), 1);
    let history = model.task_history().task(&key).unwrap();
    assert_eq!(history.events(), 1);
    assert_eq!(history.operations()[0].operation(), Operation::MutexAccess);
    assert_eq!(
        history.operations()[0].occurrences()[0].identity(),
        &ObjectIdentity::Address(ObjectId::new(9))
    );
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
    assert!(kinds.contains(&&DiagnosticKind::RuntimeEventsSampled));
    assert_eq!(model.runtime().runtimes()[0].diagnostics().skipped_executions(), 0);
    let task = model.runtime().runtimes()[0]
        .tasks()
        .find(|task| task.key().task_id() == TaskId::from_raw(1).unwrap())
        .unwrap();
    assert_eq!(task.state(), &TaskState::Waiting);
}

#[test]
fn incomplete_and_crossed_poll_diagnostics_keep_exact_boundaries() {
    let missing_start = Model::from_snapshot(snapshot(vec![
        ordinary_event(1, 0, 0, 0),
        runtime_event(1, 1, 10, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 1, 0),
    ]))
    .unwrap();
    let [missing] = missing_start.runtime().diagnostics().entries() else {
        panic!("expected one missing-start diagnostic");
    };
    assert_eq!(missing_start.runtime().diagnostics().skipped_polls(), 1);
    assert_eq!(missing.kind(), &DiagnosticKind::MissingPollStart);
    assert_eq!(missing.task_id(), TaskId::from_raw(7));
    assert_eq!(missing.event_id().unwrap().get(), 1);

    let missing_then_complete = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 1, 1, EventKind::TaskPollFinished, Some(1), 6, 16, 0, 0),
        runtime_event(1, 2, 2, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        runtime_event(1, 3, 3, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 1, 0),
    ]))
    .unwrap();
    assert_eq!(task(&missing_then_complete, 7).polls().len(), 1);

    let crossed = Model::from_snapshot(snapshot(vec![
        ordinary_event(1, 0, 0, 0),
        runtime_event(1, 1, 10, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        runtime_event(1, 2, 11, 1, EventKind::TaskPollStarted, Some(1), 8, 18, 0, 0),
        runtime_event(1, 3, 12, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 2, 0),
    ]))
    .unwrap();
    assert_eq!(crossed.runtime().diagnostics().skipped_polls(), 2);
    assert_eq!(
        crossed
            .runtime()
            .diagnostics()
            .entries()
            .iter()
            .map(|entry| (
                entry.task_id().unwrap().get(),
                entry.event_id().unwrap().get(),
                entry.kind().clone(),
            ))
            .collect::<Vec<_>>(),
        [(7, 1, DiagnosticKind::ConflictingPoll), (8, 2, DiagnosticKind::ConflictingPoll),]
    );

    let nested = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 10, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        runtime_event(1, 2, 11, 1, EventKind::TaskPollStarted, Some(1), 8, 18, 0, 0),
        runtime_event(1, 3, 12, 1, EventKind::TaskPollFinished, Some(1), 8, 18, 1, 0),
        runtime_event(1, 4, 13, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 3, 0),
    ]))
    .unwrap();
    assert_eq!(nested.runtime().diagnostics().skipped_polls(), 2);
    assert!(
        nested
            .runtime()
            .diagnostics()
            .entries()
            .iter()
            .all(|entry| entry.kind() == &DiagnosticKind::NestedPoll)
    );
}

#[test]
fn source_metadata_is_authoritative_and_known_zero_and_unassigned_work_are_preserved() {
    let runtime_id = RuntimeId::from_raw(1).unwrap();
    let source_snapshot = Snapshot::new().runtimes(vec![
        Runtime::new(runtime_id, "source runtime")
            .lifecycle_backtraces(BacktraceCapture::Always)
            .state(RuntimeState::Stopping)
            .created_at(EventTimestamp::from_ticks(2)),
    ]);
    let mut input = snapshot(vec![
        runtime_event(10, 1, 3, 1, EventKind::RuntimeStopped, None, 0, 0, 0, 0),
        runtime_event(10, 2, 4, 1, EventKind::WorkerUnparked, Some(1), 1, 0, 0, 0),
        runtime_event(11, 1, 5, 1, EventKind::TaskSpawned, None, 9, 0, 17, 1).location(Location::new("src/task.rs", 4, 5)),
        runtime_event(11, 2, 6, 1, EventKind::TaskPollStarted, None, 9, 17, 0, 0).location(Location::new("src/task.rs", 4, 5)),
        runtime_event(11, 3, 6, 1, EventKind::TaskPollFinished, None, 9, 17, 0, 0).location(Location::new("src/task.rs", 4, 5)),
        runtime_event(10, 3, 6, 1, EventKind::TaskPollStarted, Some(1), 13, 0, 0, 0),
        runtime_event(10, 4, 7, 1, EventKind::BlockingTaskStarted, Some(1), 14, 17, 0, 201),
        runtime_event(10, 5, 8, 1, EventKind::WorkerStopped, Some(1), 1, 0, 0, 0),
        runtime_event(10, 6, 9, 1, EventKind::BlockingTaskSpawned, None, 15, 17, 0, 0),
        runtime_event(10, 7, 10, 1, EventKind::BlockingTaskStarted, Some(1), 15, 17, 0, 1),
        runtime_event(12, 1, 7, 2, EventKind::RuntimeCreated, None, 0, 0, 3, 0),
        operation_event(12, 2, 8, EventKind::ArcClone, 4),
    ]);
    input.sources.push(encode_source(&source_snapshot));
    input.events.events.last_mut().unwrap().call_stack.push(Address::new(1));
    input.symbols.push({
        let mut value = Symbol::new(Address::new(1));
        value.name = Some("example::clone".into());
        value
    });

    let model = Model::from_snapshot(input).unwrap();

    assert_eq!(model.runtime().runtimes().len(), 2);
    let runtime = model.runtime().get(runtime_id).unwrap();
    assert_eq!(runtime.name(), "source runtime");
    assert_eq!(runtime.lifecycle_backtraces(), Some(BacktraceCapture::Always));
    assert_eq!(runtime.created_at(), Some(EventTimestamp::from_ticks(2)));
    assert_eq!(runtime.retired_at(), None);
    assert_eq!(runtime.state(), RuntimeState::Stopping);
    let source_worker = runtime
        .workers()
        .iter()
        .find(|worker| worker.key().thread_id() == Some(ThreadId::new(10)))
        .unwrap();
    assert_eq!(source_worker.state(), Some(WorkerState::Stopped));
    assert_eq!(source_worker.thread_id(), Some(ThreadId::new(10)));
    assert_eq!(source_worker.current_task(), TaskId::from_raw(15));
    assert_eq!((source_worker.summary().parks, source_worker.summary().unparks), (0, 1));
    assert_eq!(source_worker.key().runtime_id(), runtime_id);
    assert_eq!(source_worker.kind(), &WorkerKind::Unknown);
    let task_worker = runtime
        .async_workers()
        .find(|worker| worker.key().thread_id() == Some(ThreadId::new(11)))
        .unwrap();
    let selected_task = task_worker.task_groups()[0].tasks().next().unwrap();
    assert_eq!(task_worker.task_groups()[0].tasks().next_back().unwrap().key(), selected_task.key());
    assert_eq!(selected_task.body_size(), None);
    assert!(selected_task.spawn_event().is_some());
    assert_eq!(selected_task.spawn_event().unwrap().get(), 2);
    assert_eq!(selected_task.call_site().location().unwrap().file(), "src/task.rs");
    assert_eq!(selected_task.call_site().location().unwrap().line(), 4);
    assert_eq!(selected_task.call_site().location().unwrap().column(), 5);
    assert_eq!(
        task_worker.task_groups()[0].location().unwrap(),
        selected_task.call_site().location().unwrap()
    );
    assert_eq!(selected_task.polls().len(), 1);
    assert_eq!(task(&model, 13).kind(), &TaskKind::Asynchronous);
    assert_eq!(task(&model, 13).body_size(), None);
    assert_eq!(task(&model, 13).call_site().location(), None);
    assert_eq!(task(&model, 14).kind(), &TaskKind::Blocking);
    assert_eq!(task(&model, 14).body_size(), Some(200));
    assert_eq!(task(&model, 15).kind(), &TaskKind::Blocking);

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
    assert!(retained.runtime().get(runtime_id).is_some());
}

#[test]
fn runtime_specific_locations_do_not_leak_between_runtimes() {
    let runtime = |id| {
        Runtime::new(RuntimeId::from_raw(id).unwrap(), format!("runtime {id}"))
            .lifecycle_backtraces(BacktraceCapture::Never)
            .state(RuntimeState::Running)
            .created_at(EventTimestamp::from_ticks(0))
    };
    let source_snapshot = Snapshot::new().runtimes(vec![runtime(1), runtime(2)]);
    let mut input = snapshot(vec![
        runtime_event(1, 1, 1, 1, EventKind::TaskSpawned, None, 7, 0, 17, 1).location(Location::new("one.rs", 1, 1)),
        runtime_event(2, 1, 1, 2, EventKind::TaskSpawned, None, 8, 0, 17, 1).location(Location::new("two.rs", 2, 1)),
    ]);
    input.sources.push(encode_source(&source_snapshot));
    let model = Model::from_snapshot(input).unwrap();

    assert_eq!(task(&model, 7).call_site().location().unwrap().file(), "one.rs");
    let second = model
        .runtime()
        .task(&TaskKey::new(RuntimeId::from_raw(2).unwrap(), TaskId::from_raw(8).unwrap()))
        .unwrap();
    assert_eq!(second.call_site().location().unwrap().file(), "two.rs");
}

#[test]
fn blocking_execution_requires_both_consistent_boundaries() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 1, 1, EventKind::WorkerStarted, Some(3), 3, 0, 2, u64::from(u32::MAX)),
        runtime_event(1, 2, 6, 1, EventKind::BlockingTaskSpawned, None, 8, 17, 0, 0),
        runtime_event(1, 3, 10, 1, EventKind::BlockingTaskStarted, Some(3), 8, 17, 0, 201),
        ordinary_event(1, 4, 15, 300),
        runtime_event(1, 5, 20, 1, EventKind::BlockingTaskCompleted, Some(3), 8, 17, 10, 0),
        runtime_event(2, 1, 30, 1, EventKind::BlockingTaskStarted, Some(3), 9, 18, 0, 2),
        runtime_event(3, 1, 40, 1, EventKind::BlockingTaskStarted, Some(3), 10, 19, 0, 2),
        runtime_event(3, 2, 50, 1, EventKind::BlockingTaskCompleted, Some(3), 10, 19, 9, 0),
        // Complete execution without a retained spawn event has no queue delay.
        runtime_event(4, 1, 60, 1, EventKind::BlockingTaskStarted, Some(3), 11, 20, 0, 2),
        runtime_event(4, 2, 70, 1, EventKind::BlockingTaskCompleted, Some(3), 11, 20, 10, 0),
        // Reversed spawn timestamp also leaves queue delay absent.
        runtime_event(5, 1, 90, 1, EventKind::BlockingTaskSpawned, None, 12, 21, 0, 0),
        runtime_event(5, 2, 80, 1, EventKind::BlockingTaskStarted, Some(3), 12, 21, 0, 2),
        runtime_event(5, 3, 85, 1, EventKind::BlockingTaskCompleted, Some(3), 12, 21, 5, 0),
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
    assert_eq!(complete.body_size(), Some(200));
    let execution = complete.execution().unwrap();
    assert_eq!(execution.queue_time(), Some(Duration::from_nanos(4)));
    assert_eq!(execution.duration(), Duration::from_nanos(10));
    assert_eq!(execution.worker(), ThreadId::new(1));
    assert_eq!(execution.outcome(), &TaskOutcome::Completed);
    assert_eq!(execution.started_at().ticks(), 10);
    assert_eq!(execution.finished_at().ticks(), 20);
    assert_eq!(worker.task_groups()[0].queue_times(), [Duration::from_nanos(4)]);
    assert_eq!(worker.task_groups()[0].execution_durations(), [Duration::from_nanos(10)]);
    let missing_spawn = task(&model, 11).execution().unwrap();
    assert_eq!(missing_spawn.queue_time(), None);
    let reversed_spawn = task(&model, 12).execution().unwrap();
    assert_eq!(reversed_spawn.queue_time(), None);
    assert_eq!(
        execution.events().iter().map(|event| event.id().get()).collect::<Vec<_>>(),
        [2, 3, 4]
    );
    assert_eq!(
        complete.events().iter().map(|event| event.id().get()).collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    assert_eq!(model.runtime().diagnostics().skipped_executions(), 2);
    assert_eq!(runtime.diagnostics().skipped_polls(), 0);
    let missing_finish = model
        .runtime()
        .diagnostics()
        .entries()
        .iter()
        .find(|entry| entry.kind() == &DiagnosticKind::MissingExecutionFinish)
        .unwrap();
    assert_eq!(missing_finish.task_id(), TaskId::from_raw(9));
    assert_eq!(missing_finish.event_id().unwrap().get(), 5);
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
    assert_eq!(runtime.name(), "runtime #1");
    assert_eq!(runtime.created_at(), Some(EventTimestamp::from_ticks(1)));
    assert_eq!(runtime.retired_at(), Some(EventTimestamp::from_ticks(7)));
    assert_eq!(runtime.state(), RuntimeState::Stopped);
    let worker = runtime
        .workers()
        .iter()
        .find(|worker| worker.key().thread_id() == Some(ThreadId::new(1)))
        .unwrap();
    assert_eq!(worker.state(), Some(WorkerState::Stopped));
    assert_eq!(worker.thread_id(), Some(ThreadId::new(1)));
    assert_eq!((worker.summary().parks, worker.summary().unparks), (1, 1));
    assert_eq!(task(&model, 7).state(), &TaskState::Unknown);
    assert_eq!(task(&model, 8).state(), &TaskState::Unknown);
    assert!(task(&model, 12).execution().is_none());
}

#[test]
fn runtime_and_worker_intermediate_states_are_retained_without_later_events() {
    let stopping = Model::from_snapshot(snapshot(vec![
        runtime_event(9, 1, 1, 1, EventKind::TaskSpawned, Some(1), 7, 0, 17, 1),
        runtime_event(1, 1, 2, 1, EventKind::WorkerStarted, Some(1), 1, 0, 1, 3),
        runtime_event(1, 2, 3, 1, EventKind::RuntimeStopping, None, 0, 0, 0, 0),
    ]))
    .unwrap();
    let runtime = &stopping.runtime().runtimes()[0];
    let worker = runtime
        .workers()
        .iter()
        .find(|worker| worker.key().thread_id() == Some(ThreadId::new(1)))
        .unwrap();
    assert_eq!(runtime.state(), RuntimeState::Stopping);
    assert_eq!(worker.state(), Some(WorkerState::Running));
    assert_eq!(worker.thread_id(), Some(ThreadId::new(1)));

    let recreated = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 1, 1, EventKind::RuntimeStopping, None, 0, 0, 0, 0),
        runtime_event(1, 2, 2, 1, EventKind::RuntimeCreated, None, 0, 0, 2, 0),
    ]))
    .unwrap();
    assert_eq!(recreated.runtime().runtimes()[0].state(), RuntimeState::Running);

    let unparked = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 1, 1, EventKind::WorkerParked, Some(1), 1, 0, 0, 0),
        runtime_event(1, 2, 2, 1, EventKind::WorkerUnparked, Some(1), 1, 0, 0, 0),
    ]))
    .unwrap();
    assert_eq!(unparked.runtime().runtimes()[0].workers()[0].state(), Some(WorkerState::Running));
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
    let finish = |thread| runtime_event(thread, 3, 20, 1, EventKind::BlockingTaskCompleted, Some(thread), 8, 17, 10, 0);
    let mut sampled = Policy::enabled();
    sampled.event_sampling = seismograph::recorder::EventSampling::one_in(2).unwrap();
    for (records, policy, reason) in [
        (vec![finish(1)], Policy::enabled(), DiagnosticKind::MissingExecutionStart),
        (vec![start(), finish(1)], Policy::enabled(), DiagnosticKind::DiscontinuousExecution),
        (vec![start(), finish(2)], Policy::enabled(), DiagnosticKind::ConflictingExecution),
        (
            vec![
                start(),
                runtime_event(2, 2, 20, 1, EventKind::BlockingTaskCompleted, Some(1), 8, 17, 10, 0),
            ],
            Policy::enabled(),
            DiagnosticKind::ConflictingExecution,
        ),
        (vec![start(), finish(1)], Policy::default(), DiagnosticKind::ExecutionEventsDisabled),
        (vec![start(), finish(1)], sampled, DiagnosticKind::ExecutionEventsSampled),
        (
            vec![start(), operation_event(1, 2, 25, EventKind::ArcClone, 1), finish(1)],
            Policy::enabled(),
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
        assert_eq!(model.runtime().diagnostics().skipped_executions(), 1);
        assert_eq!(diagnostics.skipped_polls(), 0);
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

fn encode_source(snapshot: &Snapshot) -> SourceSnapshot {
    let data = seismograph_runtime::snapshot::encode(snapshot).unwrap();
    SourceSnapshot::new(source::ID, "runtime", source::SCHEMA_VERSION).data(data)
}

#[test]
fn async_terminal_events_clear_matching_worker_current_task_without_creating_a_worker() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 10, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        runtime_event(2, 1, 20, 1, EventKind::TaskCanceled, None, 7, 17, 0, 0),
        runtime_event(3, 1, 10, 1, EventKind::TaskPollStarted, Some(3), 8, 17, 0, 0),
        runtime_event(2, 2, 20, 1, EventKind::TaskReady, None, 8, 17, 0, 0),
    ]))
    .unwrap();
    let runtime = &model.runtime().runtimes()[0];
    assert_eq!(runtime.workers().len(), 2);
    assert_eq!(runtime.workers()[0].thread_id(), Some(ThreadId::new(1)));
    assert_eq!(runtime.workers()[0].current_task(), None);
    assert_eq!(runtime.workers()[1].thread_id(), Some(ThreadId::new(3)));
    assert_eq!(runtime.workers()[1].current_task(), TaskId::from_raw(8));
    assert_eq!(task(&model, 7).state(), &TaskState::Cancelled);
}

#[test]
fn mixed_async_and_blocking_worker_stays_unknown_after_later_blocking_events() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 10, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 0),
        runtime_event(1, 2, 15, 1, EventKind::TaskPollFinished, Some(1), 7, 17, 5, 0),
        runtime_event(1, 3, 20, 1, EventKind::BlockingTaskStarted, Some(1), 8, 18, 0, 0),
        runtime_event(1, 4, 25, 1, EventKind::BlockingTaskCompleted, Some(1), 8, 18, 5, 0),
    ]))
    .unwrap();
    let runtime = &model.runtime().runtimes()[0];
    let worker = runtime
        .workers()
        .iter()
        .find(|worker| worker.thread_id() == Some(ThreadId::new(1)))
        .unwrap();
    assert_eq!(worker.kind(), &WorkerKind::Unknown);
    assert_eq!(runtime.unknown_workers().count(), 1);
}

#[test]
fn same_tick_spawn_after_poll_start_preserves_running_state() {
    let model = Model::from_snapshot(snapshot(vec![
        runtime_event(1, 1, 10, 1, EventKind::TaskPollStarted, Some(1), 7, 17, 0, 1),
        runtime_event(2, 1, 10, 1, EventKind::TaskSpawned, None, 7, 0, 17, 0),
    ]))
    .unwrap();
    let active = task(&model, 7);
    assert_eq!(active.state(), &TaskState::Running);
    assert_eq!(active.queue_time().unwrap().duration, Duration::ZERO);
}

#[test]
fn poll_delay_ignores_first_poll_flag_and_blocking_kind_and_non_runtime_adjacent_events() {
    let model = Model::from_snapshot(snapshot(vec![
        // First poll (value_1 == 1) with nonzero value_0 must not treat value_0 as poll delay.
        runtime_event(1, 1, 10, 1, EventKind::TaskPollStarted, Some(1), 7, 0, 99, 1),
        runtime_event(1, 2, 20, 1, EventKind::TaskPollFinished, Some(1), 7, 0, 10, 0),
        // Same-tick non-runtime event immediately following TaskPollFinished does not attach an outcome.
        operation_event(1, 3, 20, EventKind::MutexAccess, 5),
        // Explicit cancelled outcome (value_1 == 2) on TaskPollFinished.
        runtime_event(1, 4, 25, 1, EventKind::TaskPollStarted, Some(1), 7, 0, 0, 0),
        runtime_event(1, 5, 30, 1, EventKind::TaskPollFinished, Some(1), 7, 0, 5, 2),
        // A blocking task that later receives a TaskCanceled event keeps TaskKind::Blocking.
        runtime_event(2, 1, 30, 1, EventKind::BlockingTaskSpawned, None, 8, 0, 16, 0),
        runtime_event(2, 2, 40, 1, EventKind::TaskCanceled, None, 8, 0, 0, 0),
    ]))
    .unwrap();
    let async_task = task(&model, 7);
    assert_eq!(async_task.polls().len(), 2);
    assert_eq!(async_task.polls()[0].poll_delay(), None);
    assert_eq!(async_task.polls()[0].outcome(), None);
    assert_eq!(async_task.polls()[1].outcome(), Some(&TaskOutcome::Cancelled));
    assert_eq!(task(&model, 8).kind(), &TaskKind::Blocking);
}

#[test]
fn first_poll_and_blocking_start_edge_cases_preserve_queue_time_body_size_and_state() {
    let model = Model::from_snapshot(snapshot(vec![
        // Subsequent poll with non-zero delay (`value_0 > 0, value_1 == 0`) must not produce queue_time.
        runtime_event(2, 1, 10, 1, EventKind::TaskSpawned, None, 10, 0, 17, 0),
        runtime_event(2, 2, 20, 1, EventKind::TaskPollStarted, Some(2), 10, 17, 5, 0),
        // Blocking start with `value_1 == 0` keeps spawned body_size and sets Running state.
        runtime_event(3, 1, 10, 1, EventKind::BlockingTaskSpawned, None, 13, 18, 0, 65),
        runtime_event(3, 2, 20, 1, EventKind::BlockingTaskStarted, Some(3), 13, 18, 0, 0),
        // Blocking start with `value_1 == 1` records body_size of 1 byte.
        runtime_event(4, 1, 20, 1, EventKind::BlockingTaskStarted, Some(4), 14, 18, 0, 2),
        // Poll finish before any seen poll start marks first poll unavailable for later polls.
        runtime_event(5, 1, 10, 1, EventKind::TaskSpawned, None, 15, 0, 17, 0),
        runtime_event(5, 2, 20, 1, EventKind::TaskPollFinished, Some(5), 15, 17, 5, 0),
        runtime_event(5, 3, 30, 1, EventKind::TaskPollStarted, Some(5), 15, 17, 0, 1),
        runtime_event(5, 4, 35, 1, EventKind::TaskPollFinished, Some(5), 15, 17, 5, 0),
        // Silent first poll followed by a subsequent poll without retained TaskReady leaves queue_time unavailable.
        runtime_event(6, 1, 10, 1, EventKind::TaskSpawned, None, 16, 0, 17, 0),
        runtime_event(6, 2, 100, 1, EventKind::TaskPollStarted, Some(6), 16, 17, 0, 0),
        runtime_event(6, 3, 110, 1, EventKind::TaskPollFinished, Some(6), 16, 17, 10, 0),
        // Subsequent poll with non-zero scheduling delay preserves poll_delay without queue_time.
        runtime_event(6, 4, 10, 1, EventKind::TaskSpawned, None, 17, 0, 17, 0),
        runtime_event(6, 5, 100, 1, EventKind::TaskPollStarted, Some(6), 17, 17, 7, 0),
        runtime_event(6, 6, 110, 1, EventKind::TaskPollFinished, Some(6), 17, 17, 10, 0),
        // Silent first poll followed by retained wake + subsequent poll computes poll_delay without queue_time.
        runtime_event(6, 7, 10, 1, EventKind::TaskSpawned, None, 18, 0, 17, 0),
        runtime_event(6, 8, 95, 1, EventKind::TaskReady, None, 18, 17, 0, 0),
        runtime_event(6, 9, 100, 1, EventKind::TaskPollStarted, Some(6), 18, 17, 0, 1),
        runtime_event(6, 10, 110, 1, EventKind::TaskPollFinished, Some(6), 18, 17, 10, 0),
        // Non-initial typed marker (`value_1 == 2`) must not produce queue_time or poll_delay.
        runtime_event(6, 11, 10, 1, EventKind::TaskSpawned, None, 19, 0, 17, 0),
        runtime_event(6, 12, 100, 1, EventKind::TaskPollStarted, Some(6), 19, 17, 0, 2),
        runtime_event(6, 13, 110, 1, EventKind::TaskPollFinished, Some(6), 19, 17, 10, 0),
    ]))
    .unwrap();

    assert_eq!(task(&model, 10).queue_time(), None);
    assert_eq!(task(&model, 13).body_size(), Some(64));
    assert_eq!(task(&model, 13).state(), &TaskState::Running);
    assert_eq!(task(&model, 14).body_size(), Some(1));
    assert_eq!(task(&model, 15).queue_time(), None);
    assert_eq!(task(&model, 16).queue_time(), None);
    assert_eq!(task(&model, 16).polls()[0].poll_delay(), None);
    assert_eq!(task(&model, 17).queue_time(), None);
    assert_eq!(task(&model, 17).polls()[0].poll_delay(), Some(Duration::from_nanos(7)));
    assert_eq!(task(&model, 18).queue_time(), None);
    assert_eq!(task(&model, 18).polls()[0].poll_delay(), Some(Duration::from_nanos(5)));
    assert_eq!(task(&model, 19).queue_time(), None);
    assert_eq!(task(&model, 19).polls()[0].poll_delay(), None);
}

#[test]
fn async_workers_aggregate_cycle_duration_and_task_count_statistics() {
    let model = Model::from_snapshot(snapshot(vec![
        // Worker 1: orphan finish (ignored), then 3 complete cycles, then an open start (ignored).
        runtime_event(1, 1, 5, 1, EventKind::WorkerCycleFinished, None, 0, 0, 99, 99),
        runtime_event(1, 2, 10, 1, EventKind::WorkerCycleStarted, None, 0, 0, 0, 0),
        runtime_event(1, 3, 30, 1, EventKind::WorkerCycleFinished, None, 0, 0, 2, 1),
        runtime_event(1, 4, 40, 1, EventKind::WorkerCycleStarted, None, 0, 0, 0, 0),
        runtime_event(1, 5, 100, 1, EventKind::WorkerCycleFinished, None, 0, 0, 0, 5),
        runtime_event(1, 6, 110, 1, EventKind::WorkerCycleStarted, None, 0, 0, 0, 0),
        runtime_event(1, 7, 150, 1, EventKind::WorkerCycleFinished, None, 0, 0, 4, 3),
        runtime_event(1, 8, 160, 1, EventKind::WorkerCycleStarted, None, 0, 0, 0, 0),
        runtime_event(1, 9, 170, 1, EventKind::WorkerStopped, None, 0, 0, 0, 0),
        runtime_event(1, 10, 180, 1, EventKind::WorkerCycleFinished, None, 0, 0, 99, 99),
        // Worker 2: reversed timestamp (ignored), then 1 complete cycle.
        runtime_event(2, 1, 50, 1, EventKind::WorkerCycleStarted, None, 0, 0, 0, 0),
        runtime_event(2, 2, 40, 1, EventKind::WorkerCycleFinished, None, 0, 0, 7, 8),
        runtime_event(2, 3, 60, 1, EventKind::WorkerCycleStarted, None, 0, 0, 0, 0),
        runtime_event(2, 4, 85, 1, EventKind::WorkerCycleFinished, None, 0, 0, 3, 0),
        // Worker 3: no complete cycles.
        runtime_event(3, 1, 10, 1, EventKind::WorkerCycleStarted, None, 0, 0, 0, 0),
        runtime_event(3, 2, 20, 1, EventKind::WorkerStopped, None, 0, 0, 0, 0),
    ]))
    .unwrap();

    let runtime = &model.runtime().runtimes()[0];
    let workers = runtime.async_workers().collect::<Vec<_>>();
    assert_eq!(workers.len(), 3);

    let first = &workers[0].summary().cycles;
    assert_eq!(first.cycles, 3);
    assert_eq!(first.duration.samples, 3);
    assert_eq!(first.duration.total, Duration::from_nanos(120));
    assert_eq!(first.duration.minimum, Some(Duration::from_nanos(20)));
    assert_eq!(first.duration.mean, Some(Duration::from_nanos(40)));
    assert_eq!(first.duration.median, Some(Duration::from_nanos(40)));
    assert_eq!(first.duration.maximum, Some(Duration::from_nanos(60)));
    assert_eq!(first.new_tasks.samples, 3);
    assert_eq!(first.new_tasks.total, 6);
    assert_eq!(first.new_tasks.minimum, Some(0));
    assert_eq!(first.new_tasks.mean, Some(2));
    assert_eq!(first.new_tasks.maximum, Some(4));
    assert_eq!(first.woken_tasks.samples, 3);
    assert_eq!(first.woken_tasks.total, 9);
    assert_eq!(first.woken_tasks.minimum, Some(1));
    assert_eq!(first.woken_tasks.mean, Some(3));
    assert_eq!(first.woken_tasks.maximum, Some(5));

    let second = &workers[1].summary().cycles;
    assert_eq!(second.cycles, 1);
    assert_eq!(second.duration.minimum, Some(Duration::from_nanos(25)));
    assert_eq!(second.duration.mean, Some(Duration::from_nanos(25)));
    assert_eq!(second.duration.maximum, Some(Duration::from_nanos(25)));
    assert_eq!(second.new_tasks.minimum, Some(3));
    assert_eq!(second.new_tasks.mean, Some(3));
    assert_eq!(second.new_tasks.maximum, Some(3));
    assert_eq!(second.woken_tasks.minimum, Some(0));
    assert_eq!(second.woken_tasks.mean, Some(0));
    assert_eq!(second.woken_tasks.maximum, Some(0));
    assert_eq!(workers[2].summary().cycles, CycleSummary::default());
    assert_eq!(workers[2].summary().busy_periods, BusyPeriodSummary::default());
    assert!(workers[2].busy_periods().is_empty());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture covers empty, single-cycle, and multi-cycle worker busy period grouping"
)]
fn async_workers_group_executor_cycles_into_busy_periods() {
    let model = Model::from_snapshot(snapshot(vec![
        // Worker 1: start -> 2 cycles -> park, unpark -> 0 cycles -> park, unpark -> 1 cycle (open).
        runtime_event(1, 1, 10, 1, EventKind::WorkerStarted, None, 0, 0, 0, 0),
        runtime_event(1, 2, 15, 1, EventKind::WorkerCycleStarted, None, 0, 0, 0, 0),
        runtime_event(1, 3, 25, 1, EventKind::WorkerCycleFinished, None, 0, 0, 2, 1),
        runtime_event(1, 4, 30, 1, EventKind::WorkerCycleStarted, None, 0, 0, 0, 0),
        runtime_event(1, 5, 50, 1, EventKind::WorkerCycleFinished, None, 0, 0, 0, 3),
        runtime_event(1, 6, 60, 1, EventKind::WorkerParked, None, 0, 0, 0, 0),
        runtime_event(1, 7, 100, 1, EventKind::WorkerUnparked, None, 0, 0, 0, 0),
        runtime_event(1, 8, 120, 1, EventKind::WorkerParked, None, 0, 0, 0, 0),
        runtime_event(1, 9, 200, 1, EventKind::WorkerUnparked, None, 0, 0, 0, 0),
        runtime_event(1, 10, 210, 1, EventKind::WorkerCycleStarted, None, 0, 0, 0, 0),
        runtime_event(1, 11, 240, 1, EventKind::WorkerCycleFinished, None, 0, 0, 1, 0),
        // Worker 2: truncated start (cycle before park), open cycle discarded at park, unpark -> unpark (missing park),
        // open cycle discarded at unpark, and stop closes the active busy period with its timestamp.
        runtime_event(2, 1, 50, 1, EventKind::WorkerCycleStarted, None, 0, 0, 0, 0),
        runtime_event(2, 2, 65, 1, EventKind::WorkerCycleFinished, None, 0, 0, 4, 2),
        runtime_event(2, 3, 68, 1, EventKind::WorkerCycleStarted, None, 0, 0, 0, 0),
        runtime_event(2, 4, 70, 1, EventKind::WorkerParked, None, 0, 0, 0, 0),
        runtime_event(2, 5, 75, 1, EventKind::WorkerCycleFinished, None, 0, 0, 9, 9),
        runtime_event(2, 6, 80, 1, EventKind::WorkerUnparked, None, 0, 0, 0, 0),
        runtime_event(2, 7, 85, 1, EventKind::WorkerCycleStarted, None, 0, 0, 0, 0),
        runtime_event(2, 8, 90, 1, EventKind::WorkerUnparked, None, 0, 0, 0, 0),
        runtime_event(2, 9, 95, 1, EventKind::WorkerCycleFinished, None, 0, 0, 8, 8),
        runtime_event(2, 10, 110, 1, EventKind::WorkerStopped, None, 0, 0, 0, 0),
        // Worker 3: blocking worker unpark/park does not create async busy periods.
        runtime_event(3, 1, 10, 1, EventKind::WorkerUnparked, None, 0, 0, 0, 0),
        runtime_event(3, 2, 15, 1, EventKind::BlockingTaskStarted, None, 10, 0, 0, 0),
        runtime_event(3, 3, 25, 1, EventKind::BlockingTaskCompleted, None, 10, 0, 10, 0),
        runtime_event(3, 4, 30, 1, EventKind::WorkerParked, None, 0, 0, 0, 0),
    ]))
    .unwrap();

    let runtime = &model.runtime().runtimes()[0];
    let async_workers = runtime.async_workers().collect::<Vec<_>>();
    assert_eq!(async_workers.len(), 2);

    let w1 = async_workers[0];
    assert_eq!(w1.busy_periods().len(), 3);
    assert_eq!(w1.summary().busy_periods.periods, 3);
    assert_eq!(w1.summary().busy_periods.duration.samples, 2);
    assert_eq!(w1.summary().busy_periods.duration.total, Duration::from_nanos(70));
    assert_eq!(w1.summary().busy_periods.duration.minimum, Some(Duration::from_nanos(20)));
    assert_eq!(w1.summary().busy_periods.duration.maximum, Some(Duration::from_nanos(50)));
    assert_eq!(w1.summary().busy_periods.cycles.samples, 3);
    assert_eq!(w1.summary().busy_periods.cycles.total, 3);
    assert_eq!(w1.summary().busy_periods.cycles.minimum, Some(0));
    assert_eq!(w1.summary().busy_periods.cycles.mean, Some(1));
    assert_eq!(w1.summary().busy_periods.cycles.maximum, Some(2));

    let p0 = &w1.busy_periods()[0];
    assert_eq!(p0.started_at(), Some(EventTimestamp::from_ticks(10)));
    assert_eq!(p0.finished_at(), Some(EventTimestamp::from_ticks(60)));
    assert_eq!(p0.duration(), Some(Duration::from_nanos(50)));
    assert_eq!(p0.summary().cycles, 2);
    assert_eq!(p0.summary().duration.mean, Some(Duration::from_nanos(15)));
    assert_eq!(p0.summary().new_tasks.total, 2);
    assert_eq!(p0.summary().woken_tasks.total, 4);
    assert_eq!(p0.cycles().len(), 2);
    assert_eq!(p0.cycles()[0].started_at(), EventTimestamp::from_ticks(15));
    assert_eq!(p0.cycles()[0].finished_at(), EventTimestamp::from_ticks(25));
    assert_eq!(p0.cycles()[0].duration(), Duration::from_nanos(10));
    assert_eq!((p0.cycles()[0].new_tasks(), p0.cycles()[0].woken_tasks()), (2, 1));
    assert_eq!((p0.cycles()[1].new_tasks(), p0.cycles()[1].woken_tasks()), (0, 3));

    let p1 = &w1.busy_periods()[1];
    assert_eq!(p1.duration(), Some(Duration::from_nanos(20)));
    assert!(p1.cycles().is_empty());
    assert_eq!(p1.summary(), &CycleSummary::default());

    let p2 = &w1.busy_periods()[2];
    assert_eq!(p2.started_at(), Some(EventTimestamp::from_ticks(200)));
    assert_eq!(p2.finished_at(), None);
    assert_eq!(p2.duration(), None);
    assert_eq!(p2.cycles().len(), 1);
    assert_eq!(p2.cycles()[0].duration(), Duration::from_nanos(30));
    assert_eq!(p2.summary().duration.samples, 1);
    assert_eq!(p2.summary().duration.total, Duration::from_nanos(30));
    assert_eq!(p2.summary().duration.minimum, Some(Duration::from_nanos(30)));
    assert_eq!(p2.summary().duration.mean, Some(Duration::from_nanos(30)));
    assert_eq!(p2.summary().duration.median, Some(Duration::from_nanos(30)));
    assert_eq!(p2.summary().duration.maximum, Some(Duration::from_nanos(30)));

    let w2 = async_workers[1];
    assert_eq!(w2.busy_periods().len(), 3);
    assert_eq!(w2.busy_periods()[0].started_at(), None);
    assert_eq!(w2.busy_periods()[0].finished_at(), Some(EventTimestamp::from_ticks(70)));
    assert_eq!(w2.busy_periods()[0].duration(), None);
    assert_eq!(w2.busy_periods()[0].cycles().len(), 1);
    assert_eq!(w2.busy_periods()[1].started_at(), Some(EventTimestamp::from_ticks(80)));
    assert_eq!(w2.busy_periods()[1].finished_at(), None);
    assert!(w2.busy_periods()[1].cycles().is_empty());
    assert_eq!(w2.busy_periods()[2].started_at(), Some(EventTimestamp::from_ticks(90)));
    assert_eq!(w2.busy_periods()[2].finished_at(), Some(EventTimestamp::from_ticks(110)));
    assert_eq!(w2.busy_periods()[2].duration(), Some(Duration::from_nanos(20)));
    assert!(w2.busy_periods()[2].cycles().is_empty());
    assert_eq!(w2.summary().busy_periods.duration.samples, 1);
    assert_eq!(w2.summary().cycles.cycles, 1);

    let blocking = runtime.blocking_workers().collect::<Vec<_>>();
    assert_eq!(blocking.len(), 1);
    assert!(blocking[0].busy_periods().is_empty());
    assert_eq!(blocking[0].summary().busy_periods, BusyPeriodSummary::default());
    assert_eq!(blocking[0].summary().execution_time.samples, 1);
    assert_eq!(blocking[0].summary().execution_time.total, Duration::from_nanos(10));
    assert_eq!(blocking[0].summary().execution_time.minimum, Some(Duration::from_nanos(10)));
    assert_eq!(blocking[0].summary().execution_time.mean, Some(Duration::from_nanos(10)));
    assert_eq!(blocking[0].summary().execution_time.median, Some(Duration::from_nanos(10)));
    assert_eq!(blocking[0].summary().execution_time.maximum, Some(Duration::from_nanos(10)));
    assert_eq!(blocking[0].task_groups()[0].summary().execution_time.samples, 1);
    assert_eq!(
        blocking[0].task_groups()[0].summary().execution_time.minimum,
        Some(Duration::from_nanos(10))
    );
    assert_eq!(
        blocking[0].task_groups()[0].summary().execution_time.mean,
        Some(Duration::from_nanos(10))
    );
    assert_eq!(
        blocking[0].task_groups()[0].summary().execution_time.median,
        Some(Duration::from_nanos(10))
    );
    assert_eq!(
        blocking[0].task_groups()[0].summary().execution_time.maximum,
        Some(Duration::from_nanos(10))
    );
}

#[test]
fn blocking_execution_requires_matching_inferred_start_and_finish_threads() {
    let build = |finish_thread| {
        let mut value = snapshot(vec![
            runtime_event(1, 1, 10, 1, EventKind::BlockingTaskStarted, Some(1), 1, 0, 0, 0),
            runtime_event(
                finish_thread,
                2,
                20,
                1,
                EventKind::BlockingTaskCompleted,
                Some(finish_thread),
                1,
                0,
                10,
                0,
            ),
        ]);
        value.events.clock = seismograph::recorder::event::EventClock::ProcessMonotonic;
        Model::from_snapshot(value).unwrap()
    };

    let conflicting = build(2);
    assert_eq!(
        conflicting.runtime().diagnostics().entries()[0].kind(),
        &DiagnosticKind::ConflictingExecution
    );
    let valid = build(1);
    assert!(valid.runtime().diagnostics().entries().is_empty());
    assert_eq!(
        valid.runtime().runtimes()[0]
            .blocking_workers()
            .next()
            .unwrap()
            .summary()
            .executions,
        1
    );
}

#[test]
fn unrelated_blocking_terminal_does_not_clear_the_current_task() {
    let mut value = snapshot(vec![
        runtime_event(1, 1, 10, 1, EventKind::BlockingTaskStarted, Some(1), 1, 0, 10, 0),
        runtime_event(1, 2, 20, 1, EventKind::BlockingTaskCompleted, Some(1), 2, 0, 10, 0),
    ]);
    value.events.clock = seismograph::recorder::event::EventClock::ProcessMonotonic;

    let model = Model::from_snapshot(value).unwrap();
    let worker = &model.runtime().runtimes()[0].workers()[0];

    assert_eq!(worker.current_task(), TaskId::from_raw(1));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one monotonic snapshot exercises blocking workers, task migration, orphan poll finishes, and interleaved task histories"
)]
fn monotonic_task_history_sorts_multi_op_occurrences_and_migrated_task_workers() {
    use seismograph::recorder::event::ObjectId;

    let mut snap = snapshot(vec![
        // Blocking task with spawn so queue_time is populated on the blocking worker summary.
        runtime_event(3, 1, 10, 1, EventKind::BlockingTaskSpawned, None, 20, 0, 0, 0),
        runtime_event(3, 2, 25, 1, EventKind::BlockingTaskStarted, Some(3), 20, 0, 0, 0),
        runtime_event(3, 3, 40, 1, EventKind::BlockingTaskCompleted, Some(3), 20, 0, 15, 0),
        // Async task 7 polled first on worker 2 (tick 50..80), then migrated to worker 1 (tick 85..120).
        runtime_event(2, 1, 50, 1, EventKind::TaskPollStarted, Some(2), 7, 0, 0, 1),
        Event::new(
            ThreadId::new(2),
            EventSequence::new(2),
            EventKind::MutexAccess,
            EventPayload::Object(ObjectId::new(200)),
        )
        .timestamp(EventTimestamp::from_ticks(70)),
        Event::new(
            ThreadId::new(2),
            EventSequence::new(3),
            EventKind::ArcClone,
            EventPayload::Object(ObjectId::new(100)),
        )
        .timestamp(EventTimestamp::from_ticks(70)),
        runtime_event(2, 4, 80, 1, EventKind::TaskPollFinished, Some(2), 7, 0, 0, 0),
        runtime_event(1, 1, 85, 1, EventKind::TaskPollStarted, Some(1), 7, 0, 0, 0),
        Event::new(
            ThreadId::new(1),
            EventSequence::new(2),
            EventKind::MutexAccess,
            EventPayload::Object(ObjectId::new(199)),
        )
        .timestamp(EventTimestamp::from_ticks(90)),
        Event::new(
            ThreadId::new(1),
            EventSequence::new(3),
            EventKind::MutexAccess,
            EventPayload::Object(ObjectId::new(198)),
        )
        .timestamp(EventTimestamp::from_ticks(90)),
        Event::new(
            ThreadId::new(1),
            EventSequence::new(4),
            EventKind::ArcClone,
            EventPayload::Object(ObjectId::new(99)),
        )
        .timestamp(EventTimestamp::from_ticks(95)),
        runtime_event(1, 5, 120, 1, EventKind::TaskPollFinished, Some(1), 7, 0, 0, 0),
        // Second async task (8) with already-sorted occurrences in monotonic clock mode, including a MutexAccess(350)
        // between Task 7's MutexAccess(200) and MutexAccess(400) so `task_histories` visits task 8 -> task 7 -> task 8 -> task 7.
        runtime_event(1, 6, 130, 1, EventKind::TaskPollStarted, Some(1), 8, 0, 0, 1),
        Event::new(
            ThreadId::new(1),
            EventSequence::new(7),
            EventKind::ArcClone,
            EventPayload::Object(ObjectId::new(1)),
        )
        .timestamp(EventTimestamp::from_ticks(135)),
        Event::new(
            ThreadId::new(1),
            EventSequence::new(8),
            EventKind::ArcClone,
            EventPayload::Object(ObjectId::new(2)),
        )
        .timestamp(EventTimestamp::from_ticks(140)),
        Event::new(
            ThreadId::new(1),
            EventSequence::new(9),
            EventKind::MutexAccess,
            EventPayload::Object(ObjectId::new(350)),
        )
        .timestamp(EventTimestamp::from_ticks(145)),
        runtime_event(1, 10, 150, 1, EventKind::TaskPollFinished, Some(1), 8, 0, 0, 0),
        // Third async task (9) with a reversed timestamp tie on the same thread/sequence (triggers event_id tie-breaker).
        runtime_event(1, 11, 160, 1, EventKind::TaskPollStarted, Some(1), 9, 0, 0, 1),
        Event::new(
            ThreadId::new(1),
            EventSequence::new(12),
            EventKind::MutexAccess,
            EventPayload::Object(ObjectId::new(301)),
        )
        .timestamp(EventTimestamp::from_ticks(165)),
        Event::new(
            ThreadId::new(1),
            EventSequence::new(12),
            EventKind::MutexAccess,
            EventPayload::Object(ObjectId::new(300)),
        )
        .timestamp(EventTimestamp::from_ticks(165)),
        runtime_event(1, 13, 170, 1, EventKind::TaskPollFinished, Some(1), 9, 0, 0, 0),
        // Interleave back to task 7 on MutexAccess(400) > ObjectId(350) (task 8).
        runtime_event(1, 14, 180, 1, EventKind::TaskPollStarted, Some(1), 7, 0, 0, 0),
        Event::new(
            ThreadId::new(1),
            EventSequence::new(15),
            EventKind::MutexAccess,
            EventPayload::Object(ObjectId::new(400)),
        )
        .timestamp(EventTimestamp::from_ticks(185)),
        runtime_event(1, 16, 190, 1, EventKind::TaskPollFinished, Some(1), 7, 0, 0, 0),
        // Orphan TaskPollFinished establishes TaskKind::Asynchronous without a prior spawn or poll start.
        runtime_event(1, 17, 200, 1, EventKind::TaskPollFinished, Some(1), 40, 0, 0, 0),
    ]);
    snap.events.clock = seismograph::recorder::event::EventClock::ProcessMonotonic;
    let model = Model::from_snapshot(snap).unwrap();
    assert_eq!(model.selection().tasks.reported, 5);
    assert_eq!(task(&model, 40).kind(), &TaskKind::Asynchronous);

    let runtime = &model.runtime().runtimes()[0];
    let blocking = runtime.blocking_workers().next().unwrap();
    assert_eq!(blocking.summary().queue_time.samples, 1);
    assert_eq!(blocking.summary().queue_time.total, Duration::from_nanos(15));

    let migrated = task(&model, 7);
    assert_eq!(migrated.workers(), [ThreadId::new(1), ThreadId::new(2)]);

    let history = model.task_history().task(migrated.key()).unwrap();
    assert_eq!(history.events(), 6);
    assert_eq!(
        history
            .operations()
            .iter()
            .map(seismograph_model::task_history::TaskOperation::operation)
            .collect::<Vec<_>>(),
        [Operation::ArcClone, Operation::MutexAccess]
    );
    assert_eq!(
        history.operations()[0]
            .occurrences()
            .iter()
            .map(|occ| occ.event_id().get())
            .collect::<Vec<_>>(),
        [5, 10]
    );
    assert_eq!(history.operations()[1].occurrences().len(), 4);
    assert_eq!(
        history.operations()[1]
            .occurrences()
            .iter()
            .map(|occ| occ.event_id().get())
            .collect::<Vec<_>>(),
        [4, 8, 9, 22]
    );
}
