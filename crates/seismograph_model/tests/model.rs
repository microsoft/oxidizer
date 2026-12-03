// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public construction, storage, and indexed lookup contracts.

#![expect(clippy::too_many_lines, reason = "one end-to-end fixture snapshots the complete public model")]
#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

mod snapshots;

use std::fmt;
use std::time::Duration;

use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind};
use seismograph::recorder::event::{
    Address, Event, EventClock, EventKind, EventPayload, EventSequence, EventTimestamp, Events, NumericEvent, ObjectId,
};
use seismograph::recorder::io::{IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, WorkerId};
use seismograph::recorder::thread::{ThreadId, ThreadLog};
use seismograph::recorder::{Policies, Policy};
use seismograph::snapshot::{DecodedSnapshot, SourceId, SourceSnapshot, Symbol};
use seismograph_model::Model;
use seismograph_model::operations::{Family, Operation};
use seismograph_model::task_history::HistoryEvent;

struct FinalModel<'a> {
    events_summary: &'a seismograph_model::EventSummary,
    capture_duration_nanos: u64,
    clock: EventClock,
    instant_anchor_available: bool,
    recording: Policies,
    thread_logs: &'a [ThreadLog],
    sources: &'a [SourceSnapshot],
    symbols: &'a [Symbol],
    events: Vec<FinalEvent>,
    threads_summary: &'a seismograph_model::threads::Summary,
    threads: Vec<FinalThread<'a>>,
}

struct FinalEvent {
    id: u64,
    thread_id: u64,
    sequence: u64,
    elapsed_nanos: Option<u128>,
    kind: EventKind,
    payload: EventPayload,
    stack_id: Option<u64>,
    stack: Option<Vec<u64>>,
}

struct FinalThread<'a> {
    id: u64,
    name: Option<&'a str>,
    events_summary: &'a seismograph_model::EventSummary,
    operation_groups: usize,
    event_ids: Vec<u64>,
}

impl fmt::Debug for FinalModel<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Model")
            .field("events_summary", &self.events_summary)
            .field("capture_duration_nanos", &self.capture_duration_nanos)
            .field("clock", &self.clock)
            .field("instant_anchor_available", &self.instant_anchor_available)
            .field("recording", &self.recording)
            .field("thread_logs", &self.thread_logs)
            .field("sources", &self.sources)
            .field("symbols", &self.symbols)
            .field("events", &self.events)
            .field("threads_summary", &self.threads_summary)
            .field("threads", &self.threads)
            .finish()
    }
}

impl fmt::Debug for FinalEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Event")
            .field("id", &self.id)
            .field("thread_id", &self.thread_id)
            .field("sequence", &self.sequence)
            .field("elapsed_nanos", &self.elapsed_nanos)
            .field("kind", &self.kind)
            .field("payload", &self.payload)
            .field("stack_id", &self.stack_id)
            .field("stack", &self.stack)
            .finish()
    }
}

impl fmt::Debug for FinalThread<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Thread")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("events_summary", &self.events_summary)
            .field("operation_groups", &self.operation_groups)
            .field("event_ids", &self.event_ids)
            .finish()
    }
}

fn final_model(model: &Model) -> FinalModel<'_> {
    let capture = model.capture();
    let anchor = capture.instant_anchor();
    let event = |event: seismograph_model::EventRef<'_>| FinalEvent {
        id: event.id().get(),
        thread_id: event.thread_id().get(),
        sequence: event.sequence().get(),
        elapsed_nanos: anchor
            .zip(event.instant())
            .map(|(anchor, instant)| instant.duration_since(anchor).as_nanos()),
        kind: event.kind(),
        payload: event.payload(),
        stack_id: event.stack_id().map(|id| id.get()),
        stack: event.stack().map(|stack| stack.iter().map(|address| address.get()).collect()),
    };
    FinalModel {
        events_summary: capture.events().summary(),
        capture_duration_nanos: capture.capture_duration_nanos(),
        clock: capture.clock(),
        instant_anchor_available: anchor.is_some(),
        recording: capture.recording(),
        thread_logs: capture.thread_logs(),
        sources: capture.sources(),
        symbols: capture.symbols(),
        events: capture.events().iter().map(event).collect(),
        threads_summary: model.threads().summary(),
        threads: model
            .threads()
            .threads()
            .iter()
            .map(|thread| FinalThread {
                id: thread.id().get(),
                name: thread.name(),
                events_summary: thread.events().summary(),
                operation_groups: thread.operations().len(),
                event_ids: thread.events().iter().map(|event| event.id().get()).collect(),
            })
            .collect(),
    }
}

fn event(thread_id: u64, sequence: u64, timestamp: u64, kind: EventKind, payload: EventPayload, stack: &[u64]) -> Event {
    Event {
        thread_id: ThreadId::new(thread_id),
        sequence: EventSequence::new(sequence),
        timestamp: EventTimestamp::from_ticks(timestamp),
        kind,
        payload,
        call_stack: stack.iter().copied().map(Address::new).collect(),
    }
}

fn allocation() -> EventPayload {
    EventPayload::Allocation(Allocation {
        allocation_id: AllocationId::new(u64::MAX),
        event_thread_id: EventThreadId::new(u64::MAX - 1),
        heap_id: HeapId::new(u64::MAX - 2),
        heap_kind: HeapKind::Thread,
        freed_after_heap_release: true,
        address: Address::new(u64::MAX),
        size: u64::MAX,
        alignment: 64,
    })
}

fn runtime() -> EventPayload {
    EventPayload::Runtime(RuntimeEvent {
        runtime_id: RuntimeId::from_raw(u64::MAX).unwrap(),
        worker_id: None,
        type_id: None,
        subject_id: u64::MAX,
        related_id: u64::MAX - 1,
        value_0: u64::MAX - 2,
        value_1: u64::MAX - 3,
    })
}

fn io() -> EventPayload {
    EventPayload::Io(IoEvent {
        operation_id: IoOperationId::from_raw(u64::MAX).unwrap(),
        resource_id: IoResourceId::from_raw(u64::MAX - 1).unwrap(),
        buffer_id: None,
        requested_bytes: u64::MAX,
        completed_bytes: u64::MAX - 1,
        buffer_len: u64::MAX - 2,
        buffer_span_count: u32::MAX,
        resource_kind: IoResourceKind::TcpStream,
        outcome: IoOutcome::Success,
    })
}

#[test]
fn capture_retains_raw_data_once_and_threads_own_shared_event_memberships() {
    let recording = Policies {
        allocations: Policy::all(true),
        general_events: Policy::all(false),
        runtime_tasks: Policy::all(true),
        ..Policies::default()
    };
    let thread_logs = vec![
        ThreadLog {
            thread_id: ThreadId::new(7),
            total_events: 9,
            lost_events: 2,
            name: "worker".into(),
        },
        ThreadLog {
            thread_id: ThreadId::new(7),
            total_events: 8,
            lost_events: 1,
            name: "duplicate metadata".into(),
        },
        ThreadLog {
            thread_id: ThreadId::new(8),
            total_events: 0,
            lost_events: 0,
            name: "metadata only".into(),
        },
    ];
    let sources = vec![
        SourceSnapshot {
            id: SourceId::new(99),
            name: "opaque".into(),
            schema_version: 41,
            data: vec![0, 255, 7],
        },
        SourceSnapshot {
            id: SourceId::new(99),
            name: "opaque duplicate".into(),
            schema_version: 42,
            data: vec![8, 9],
        },
    ];
    let symbols = vec![
        Symbol {
            address: Address::new(11),
            name: Some("example::work".into()),
            filename: None,
            line: Some(1),
            column: Some(2),
        },
        Symbol {
            address: Address::new(11),
            name: None,
            filename: Some("duplicate.rs".into()),
            line: None,
            column: None,
        },
    ];
    let source_events = vec![
        event(7, 5, 50, EventKind::Allocation, allocation(), &[11, 22, 11]),
        event(7, 6, 51, EventKind::TaskReady, runtime(), &[11, 22, 11]),
        event(7, 7, 52, EventKind::IoReadFinished, io(), &[11, 11, 22]),
        event(
            7,
            8,
            53,
            EventKind::CacheHit,
            EventPayload::Numeric(NumericEvent {
                object_id: ObjectId::new(u64::MAX),
                value: u64::MAX,
            }),
            &[],
        ),
        event(
            u64::MAX,
            u64::MAX,
            u64::MAX,
            EventKind::MutexAccess,
            EventPayload::Object(ObjectId::new(u64::MAX)),
            &[],
        ),
    ];
    let snapshot = DecodedSnapshot {
        capture_duration_nanos: u64::MAX,
        events: Events {
            clock: EventClock::ProcessMonotonic,
            total_events: 9,
            lost_events: 2,
            recording,
            threads: thread_logs.clone(),
            events: source_events,
        },
        sources: sources.clone(),
        symbols: symbols.clone(),
    };

    let model = Model::from_snapshot(snapshot).unwrap();
    snapshots::assert_debug_snapshot!("final_model", final_model(&model));
    let capture = model.capture();
    let summary = capture.events().summary();
    assert_eq!(
        (summary.reported, summary.retained, summary.lost, summary.selected),
        (Some(9), 5, Some(2), 5)
    );
    assert_eq!(capture.capture_duration_nanos(), u64::MAX);
    assert_eq!(capture.clock(), EventClock::ProcessMonotonic);
    let instant_anchor = capture.instant_anchor().unwrap();
    assert_eq!(capture.recording(), recording);
    assert_eq!(capture.thread_logs(), thread_logs);
    assert_eq!(capture.sources(), sources);
    assert_eq!(capture.symbols(), symbols);
    let captured = capture.events().iter().collect::<Vec<_>>();
    assert_eq!(captured.iter().map(|event| event.id().get()).collect::<Vec<_>>(), [0, 1, 2, 3, 4]);
    assert_eq!(captured[0].stack_id(), captured[1].stack_id());
    assert_ne!(captured[0].stack_id(), captured[2].stack_id());
    assert_eq!(
        captured[0].stack().unwrap().iter().map(|address| address.get()).collect::<Vec<_>>(),
        [11, 22, 11]
    );
    assert_eq!(
        captured[2].stack().unwrap().iter().map(|address| address.get()).collect::<Vec<_>>(),
        [11, 11, 22]
    );
    assert!(captured[3].stack().is_none());
    assert_eq!(captured[4].thread_id().get(), u64::MAX);
    assert_eq!(captured[4].sequence().get(), u64::MAX);
    assert_eq!(captured[0].instant(), Some(instant_anchor));
    assert_eq!(
        captured[4].instant().unwrap().duration_since(instant_anchor),
        Duration::from_nanos(u64::MAX - 50)
    );

    let threads = model.threads();
    assert_eq!(
        (
            threads.summary().threads,
            threads.summary().metadata_threads,
            threads.summary().event_threads,
        ),
        (3, 2, 2)
    );
    let worker = threads.get(ThreadId::new(7)).unwrap();
    assert_eq!(worker.name(), Some("worker"));
    assert_eq!(
        (
            worker.events().summary().reported,
            worker.events().summary().retained,
            worker.events().summary().lost,
            worker.events().summary().selected,
        ),
        (Some(9), 4, Some(2), 4)
    );
    assert_eq!(
        worker.events().iter().map(|event| event.id().get()).collect::<Vec<_>>(),
        [0, 1, 2, 3]
    );
    assert_eq!(
        worker.events().iter().next().unwrap().stack_id(),
        capture.events().iter().next().unwrap().stack_id()
    );
    let metadata_only = threads.get(ThreadId::new(8)).unwrap();
    assert_eq!(metadata_only.name(), Some("metadata only"));
    assert!(metadata_only.events().is_empty());
    assert_eq!(metadata_only.events().summary().reported, Some(0));
    let event_only = threads.get(ThreadId::new(u64::MAX)).unwrap();
    assert_eq!(event_only.name(), None);
    assert_eq!(event_only.events().summary().reported, None);
    assert_eq!(event_only.events().len(), 1);

    let stored = model.clone();
    assert!(std::ptr::eq(model.capture().symbols(), stored.capture().symbols()));
    drop(model);
    assert_eq!(stored.capture().events().len(), 5);
    assert_eq!(stored.threads().get(ThreadId::new(7)).unwrap().events().len(), 4);
}

#[test]
fn interval_queries_are_half_open_chronological_and_deduplicate_by_event_identity() {
    let duplicate = EventPayload::Object(ObjectId::new(5));
    let snapshot = DecodedSnapshot {
        events: Events {
            clock: EventClock::ProcessMonotonic,
            total_events: 6,
            events: vec![
                event(2, 2, 2, EventKind::MutexAccess, duplicate, &[]),
                event(1, 2, 1, EventKind::MutexAccess, duplicate, &[]),
                event(1, 1, 1, EventKind::MutexAccess, duplicate, &[]),
                event(1, 3, 3, EventKind::MutexAccess, duplicate, &[]),
                event(1, 0, 0, EventKind::MutexAccess, duplicate, &[]),
                event(1, 4, 4, EventKind::MutexAccess, duplicate, &[]),
            ],
            ..Events::default()
        },
        ..DecodedSnapshot::default()
    };
    let model = Model::from_snapshot(snapshot).unwrap();
    let events = model.capture().events();
    let anchor = model.capture().instant_anchor().unwrap();
    let at = |ticks| anchor + Duration::from_nanos(ticks);

    let in_range = events.in_range(at(1)..at(3)).unwrap();
    assert_eq!(in_range.iter().map(|event| event.id().get()).collect::<Vec<_>>(), [2, 1, 0]);
    assert!(events.in_range(at(2)..at(2)).unwrap().is_empty());
    let union = events.in_ranges(&[at(0)..at(2), at(1)..at(4), at(3)..at(5)]).unwrap();
    assert_eq!(union.iter().map(|event| event.id().get()).collect::<Vec<_>>(), [4, 2, 1, 0, 3, 5]);
    let disjoint = events.in_ranges(&[at(4)..at(5), at(1)..at(3), at(2)..at(3), at(0)..at(0)]).unwrap();
    assert_eq!(disjoint.iter().map(|event| event.id().get()).collect::<Vec<_>>(), [2, 1, 0, 5]);
    assert!(events.in_ranges(&[at(1)..at(3), at(4)..at(3)]).unwrap_err().is_invalid_range());
    let reversed = events.in_range(at(3)..at(2)).unwrap_err();
    assert!(reversed.is_invalid_range());
    assert_eq!(reversed.to_string().lines().next(), Some("event interval start exceeds its end"));
}

#[test]
fn time_queries_reject_an_unavailable_clock_but_known_zero_ticks_are_valid() {
    let unknown = Model::from_snapshot(DecodedSnapshot {
        events: Events {
            events: vec![event(1, 1, 0, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(1)), &[])],
            ..Events::default()
        },
        ..DecodedSnapshot::default()
    })
    .unwrap();
    let error = unknown
        .capture()
        .events()
        .in_range(std::time::Instant::now()..std::time::Instant::now())
        .unwrap_err();
    assert!(error.is_clock_unavailable());
    assert_eq!(error.to_string().lines().next(), Some("capture timestamp clock is unavailable"));
    assert_eq!(unknown.capture().instant_anchor(), None);
    assert_eq!(unknown.capture().events().iter().next().unwrap().instant(), None);

    let known = Model::from_snapshot(DecodedSnapshot {
        events: Events {
            clock: EventClock::ProcessMonotonic,
            events: vec![event(1, 1, 0, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(1)), &[])],
            ..Events::default()
        },
        ..DecodedSnapshot::default()
    })
    .unwrap();
    let anchor = known.capture().instant_anchor().unwrap();
    assert_eq!(
        known
            .capture()
            .events()
            .in_range(anchor..anchor + Duration::from_nanos(1))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(known.capture().events().iter().next().unwrap().instant(), Some(anchor));
}

#[test]
fn malformed_and_repeated_known_sources_return_explicit_errors() {
    let runtime_source = || SourceSnapshot {
        id: seismograph_runtime::snapshot::source::ID,
        name: "runtime".into(),
        schema_version: seismograph_runtime::snapshot::source::SCHEMA_VERSION,
        data: Vec::new(),
    };
    let malformed = Model::from_snapshot(DecodedSnapshot {
        sources: vec![runtime_source()],
        ..DecodedSnapshot::default()
    })
    .unwrap_err();
    assert!(malformed.to_string().contains("invalid runtime source payload"));
    assert!(std::error::Error::source(&malformed).is_some());

    let repeated = Model::from_snapshot(DecodedSnapshot {
        sources: vec![runtime_source(), runtime_source()],
        ..DecodedSnapshot::default()
    })
    .unwrap_err();
    assert!(repeated.to_string().contains("multiple runtime sources make the capture ambiguous"));
    assert!(repeated.is_invalid_source());
    assert!(std::error::Error::source(&repeated).is_none());
    assert!(format!("{malformed:?}").contains("InvalidSource"));
}

#[test]
fn address_reuse_does_not_join_unrelated_arc_histories() {
    let object = EventPayload::Object(ObjectId::new(4));
    let model = Model::from_snapshot(DecodedSnapshot {
        events: Events {
            events: vec![
                event(1, 0, 0, EventKind::ArcClone, object, &[]),
                event(1, 1, 1, EventKind::ArcCreate, object, &[]),
                event(1, 2, 2, EventKind::ArcDrop, object, &[]),
                event(1, 3, 5, EventKind::ArcCreate, object, &[]),
                event(2, 0, 5, EventKind::ArcDrop, object, &[]),
                event(2, 1, 6, EventKind::ArcDeref, object, &[]),
            ],
            ..Events::default()
        },
        ..DecodedSnapshot::default()
    })
    .unwrap();
    let histories = model.task_history().histories();
    let operations = histories
        .iter()
        .map(|history| {
            assert_eq!(history.family(), Family::Arc);
            assert!(std::ptr::eq(model.task_history().history(history.id()).unwrap(), history));
            history.events().iter().map(HistoryEvent::operation).collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    // Cross-thread create/drop at one timestamp cannot establish which lifetime came first.
    assert_eq!(
        operations,
        [
            vec![Operation::ArcClone],
            vec![Operation::ArcCreate, Operation::ArcDrop],
            vec![Operation::ArcCreate],
            vec![Operation::ArcDrop],
            vec![Operation::ArcDeref],
        ]
    );
}

#[test]
fn overlapping_poll_and_blocking_execution_preserve_the_event_without_assigning_an_actor() {
    let lifecycle = |ticks, kind, worker, task, duration| {
        event(
            1,
            ticks,
            ticks,
            kind,
            EventPayload::Runtime(RuntimeEvent {
                runtime_id: RuntimeId::from_raw(1).unwrap(),
                worker_id: WorkerId::from_raw(worker),
                type_id: None,
                subject_id: task,
                related_id: 0,
                value_0: duration,
                value_1: 0,
            }),
            &[],
        )
    };
    let model = Model::from_snapshot(DecodedSnapshot {
        events: Events {
            recording: Policies {
                runtime_tasks: Policy::all(false),
                ..Policies::default()
            },
            events: vec![
                lifecycle(1, EventKind::BlockingTaskStarted, 2, 20, 0),
                lifecycle(2, EventKind::TaskPollStarted, 1, 10, 0),
                event(1, 3, 3, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(4)), &[]),
                lifecycle(4, EventKind::TaskPollFinished, 1, 10, 2),
                lifecycle(5, EventKind::BlockingTaskCompleted, 2, 20, 4),
            ],
            ..Events::default()
        },
        ..DecodedSnapshot::default()
    })
    .unwrap();
    assert_eq!((model.runtime().summary().polls, model.runtime().summary().executions), (1, 1));
    let history = model.task_history();
    assert_eq!(
        (
            history.summary().attributed(),
            history.summary().ambiguous(),
            history.summary().unassigned()
        ),
        (0, 1, 0)
    );
    let item = &history.histories()[0].events()[0];
    assert!(item.ambiguous());
    assert!(item.actor().is_none() && item.poll_id().is_none());
    assert_eq!(
        model.capture().events().get(item.event_id()).unwrap().kind(),
        EventKind::MutexAccess
    );
}

#[test]
fn overlapping_actors_for_one_task_keep_numeric_lock_history_ambiguous() {
    let lifecycle = |sequence, kind, worker, duration| {
        event(
            1,
            sequence,
            sequence,
            kind,
            EventPayload::Runtime(RuntimeEvent {
                runtime_id: RuntimeId::from_raw(1).unwrap(),
                worker_id: WorkerId::from_raw(worker),
                type_id: None,
                subject_id: 7,
                related_id: 0,
                value_0: duration,
                value_1: 0,
            }),
            &[],
        )
    };
    let numeric = |sequence, kind| {
        event(
            1,
            sequence,
            sequence,
            kind,
            EventPayload::Numeric(NumericEvent {
                object_id: ObjectId::new(42),
                value: 0,
            }),
            &[],
        )
    };
    let model = Model::from_snapshot(DecodedSnapshot {
        events: Events {
            recording: Policies {
                runtime_tasks: Policy::all(false),
                ..Policies::default()
            },
            events: vec![
                lifecycle(1, EventKind::BlockingTaskStarted, 1, 0),
                lifecycle(2, EventKind::TaskPollStarted, 1, 0),
                numeric(3, EventKind::MutexAccess),
                numeric(4, EventKind::LockPoisonObserved),
                lifecycle(5, EventKind::TaskPollFinished, 1, 3),
                lifecycle(6, EventKind::BlockingTaskCompleted, 1, 5),
            ],
            ..Events::default()
        },
        ..DecodedSnapshot::default()
    })
    .unwrap();

    assert_eq!((model.runtime().summary().polls, model.runtime().summary().executions), (1, 1));
    assert_eq!(model.task_history().summary().ambiguous(), 2);
    let [history] = model.task_history().histories() else {
        panic!("expected one concrete lock history");
    };
    assert_eq!(history.family(), Family::Mutex);
    assert_eq!(
        history.events().iter().map(HistoryEvent::operation).collect::<Vec<_>>(),
        [Operation::MutexAccess, Operation::LockPoisonObserved]
    );
    assert!(
        history.events().iter().all(|event| {
            event.ambiguous() && event.actor().is_none() && event.poll_id().is_none() && event.boundaries() == (None, None)
        })
    );
}

#[test]
fn diagnostic_output_summarizes_the_capture_but_keeps_individual_event_evidence() {
    let model = Model::from_snapshot(DecodedSnapshot {
        events: Events {
            clock: EventClock::ProcessMonotonic,
            events: vec![event(
                4,
                7,
                0,
                EventKind::MutexAccess,
                EventPayload::Object(ObjectId::new(5)),
                &[166],
            )],
            ..Events::default()
        },
        ..DecodedSnapshot::default()
    })
    .unwrap();
    let capture = model.capture();
    let events = capture.events();
    let start = capture.instant_anchor().unwrap();
    let range = events.in_range(start..start + Duration::from_nanos(1)).unwrap();
    assert_eq!(format!("{range:?}"), "EventRange { len: 1 }");
    let sample = format!("{:?}", range.iter().next().unwrap());
    assert!(sample.contains("MutexAccess") && sample.contains("StackId(0)"));
    for overview in [
        format!("{model:?}"),
        format!("{capture:?}"),
        format!("{events:?}"),
        format!("{:?}", model.task_history()),
    ] {
        assert!(!overview.contains("MutexAccess") && !overview.contains("StackId(0)"), "{overview}");
    }
}
