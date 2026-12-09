// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public allocation, primitive, and thread relationship contracts.

use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind, Reallocation};
use seismograph::recorder::event::{
    Address, Event, EventClass, EventClock, EventKind, EventPayload, EventSequence, EventTimestamp, Events, NumericEvent, ObjectId,
};
use seismograph::recorder::io::{IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId};
use seismograph::recorder::thread::{ThreadId, ThreadLog};
use seismograph::snapshot::{DecodedSnapshot, Symbol};
use seismograph_model::filter::{Filter, RuntimeStackMode};
use seismograph_model::hotspot::{Analyzer, Category, FindingKind, Severity};
use seismograph_model::operations::{Family as FamilyKind, Operation};
use seismograph_model::runtime::{DiagnosticKind, TaskKind, TaskState, WorkerKind};
use seismograph_model::{Label, Model, ObjectIdentity};
use seismograph_runtime::snapshot::RuntimeState;

#[test]
fn blocking_task_events_have_labels_but_are_not_primitive_operations() {
    let kinds = [
        EventKind::BlockingTaskSpawned,
        EventKind::BlockingTaskStarted,
        EventKind::BlockingTaskCompleted,
        EventKind::BlockingTaskCanceled,
        EventKind::BlockingTaskPanicked,
        EventKind::WorkerCycleStarted,
        EventKind::WorkerCycleFinished,
    ];
    assert_eq!(
        kinds.map(|kind| kind.label().unwrap()),
        [
            "blocking task spawned",
            "blocking task started",
            "blocking task completed",
            "blocking task canceled",
            "blocking task panicked",
            "worker cycle started",
            "worker cycle finished",
        ]
    );
    assert!(kinds.into_iter().all(|kind| Operation::from_event_kind(kind).is_none()));
    assert!(
        Operation::try_from(EventKind::BlockingTaskStarted)
            .unwrap_err()
            .to_string()
            .contains("BlockingTaskStarted")
    );
    for operation in Operation::ALL {
        assert_eq!(Operation::try_from(EventKind::from(operation)).unwrap(), operation);
        assert!(operation.family().operations().contains(&operation));
        assert!(!operation.label().is_empty());
    }
    assert_eq!(ObjectIdentity::Address(ObjectId::new(1)).label(), "Address");
}

fn labels<T: Label>(values: &[T]) -> Vec<&'static str> {
    values
        .iter()
        .map(|value| value.label().expect("every supported catalog value has a label"))
        .collect()
}

#[test]
fn producer_labels_cover_the_complete_supported_catalog() {
    assert_eq!(
        labels(&[EventClock::Unspecified, EventClock::ProcessMonotonic]),
        ["Unspecified", "Process monotonic"]
    );
    assert_eq!(
        labels(&[
            EventClass::Allocation,
            EventClass::General,
            EventClass::ArcDereference,
            EventClass::RuntimeTask,
            EventClass::Io,
            EventClass::Cache,
        ]),
        ["Allocation", "General", "Arc dereference", "Runtime task", "I/O", "Cache"]
    );
    assert_eq!(
        labels(&[HeapKind::General, HeapKind::Bump, HeapKind::Thread]),
        ["General", "Bump", "Thread"]
    );
    assert_eq!(
        labels(&[
            IoResourceKind::File,
            IoResourceKind::TcpStream,
            IoResourceKind::TcpListener,
            IoResourceKind::NamedPipe,
            IoResourceKind::WinHttpRequest,
            IoResourceKind::Other,
        ]),
        ["File", "TCP stream", "TCP listener", "Named pipe", "WinHTTP", "Other"]
    );
    assert_eq!(
        labels(&[
            IoOutcome::Pending,
            IoOutcome::Success,
            IoOutcome::EndOfStream,
            IoOutcome::Canceled,
            IoOutcome::Error
        ]),
        ["pending", "success", "end of stream", "canceled", "error"]
    );
    assert_eq!(
        labels(&[RuntimeState::Running, RuntimeState::Stopping, RuntimeState::Stopped]),
        ["Running", "Stopping", "Stopped"]
    );
}

#[test]
fn runtime_and_operation_labels_cover_the_complete_supported_catalog() {
    let task_states = [
        TaskState::Unknown,
        TaskState::Queued,
        TaskState::Running,
        TaskState::Waiting,
        TaskState::Completed,
        TaskState::Cancelled,
        TaskState::Panicked,
    ];
    assert_eq!(
        task_states.map(|value| value.label()),
        ["Unknown", "Queued", "Running", "Waiting", "Completed", "Canceled", "Panicked"]
    );
    assert_eq!(
        [WorkerKind::Asynchronous, WorkerKind::Blocking, WorkerKind::Unknown].map(|value| value.label()),
        ["Async", "Blocking", "Unknown"]
    );
    assert_eq!(
        [TaskKind::Asynchronous, TaskKind::Blocking, TaskKind::Unknown].map(|value| value.label()),
        ["Async", "Blocking", "Unknown"]
    );
    assert_eq!(
        [
            FamilyKind::Allocation,
            FamilyKind::Arc,
            FamilyKind::Mutex,
            FamilyKind::RwLock,
            FamilyKind::Barrier,
            FamilyKind::Condvar,
            FamilyKind::Notify,
            FamilyKind::Semaphore,
            FamilyKind::AtomicWaker,
            FamilyKind::Once,
            FamilyKind::Channel,
            FamilyKind::UnknownLock,
        ]
        .map(FamilyKind::label),
        [
            "Allocation",
            "Arc",
            "Mutex",
            "RwLock",
            "Barrier",
            "Condvar",
            "Notify",
            "Semaphore",
            "AtomicWaker",
            "OnceLock / LazyLock",
            "Channel",
            "Mutex or RwLock"
        ]
    );
    assert_eq!(
        [RuntimeStackMode::Event, RuntimeStackMode::Spawn].map(|value| value.label()),
        ["event stack", "spawn provenance"]
    );
    assert_eq!(
        [
            seismograph_model::filter::Match::Included,
            seismograph_model::filter::Match::Excluded,
            seismograph_model::filter::Match::Unknown
        ]
        .map(seismograph_model::filter::Match::label),
        ["Included", "Excluded", "Unknown"]
    );
}

#[test]
fn diagnostic_labels_cover_every_rejection_reason() {
    assert_eq!(
        [
            DiagnosticKind::MissingPollStart,
            DiagnosticKind::MissingPollFinish,
            DiagnosticKind::NestedPoll,
            DiagnosticKind::ConflictingPoll,
            DiagnosticKind::DiscontinuousPoll,
            DiagnosticKind::ReversedPollTimestamp,
            DiagnosticKind::RuntimeEventsDisabled,
            DiagnosticKind::RuntimeEventsSampled,
            DiagnosticKind::ConcurrentPoll,
            DiagnosticKind::MissingExecutionStart,
            DiagnosticKind::MissingExecutionFinish,
            DiagnosticKind::ConflictingExecution,
            DiagnosticKind::ExecutionEventsDisabled,
            DiagnosticKind::ExecutionEventsSampled,
            DiagnosticKind::DiscontinuousExecution,
            DiagnosticKind::ReversedExecutionTimestamp,
            DiagnosticKind::ExecutionDurationMismatch,
        ]
        .map(|value| value.label()),
        [
            "Missing poll start",
            "Missing poll finish",
            "Nested poll",
            "Conflicting poll",
            "Discontinuous poll",
            "Reversed poll timestamp",
            "Runtime events disabled",
            "Runtime events sampled",
            "Concurrent poll",
            "Missing execution start",
            "Missing execution finish",
            "Conflicting execution",
            "Execution events disabled",
            "Execution events sampled",
            "Discontinuous execution",
            "Reversed execution timestamp",
            "Execution duration mismatch",
        ]
    );
}

#[test]
fn hotspot_labels_cover_the_complete_supported_catalog() {
    assert_eq!([Severity::Medium, Severity::High].map(|value| value.label()), ["Medium", "High"]);
    assert_eq!(
        [
            Category::Allocation,
            Category::Contention,
            Category::AsyncRuntime,
            Category::BlockingRuntime,
            Category::Cache,
            Category::Io
        ]
        .map(|value| value.label()),
        ["Allocation", "Contention", "Async runtime", "Blocking runtime", "Cache", "I/O"]
    );
    assert_eq!(
        [
            FindingKind::Allocation,
            FindingKind::Contention,
            FindingKind::SlowTaskPoll,
            FindingKind::LongAsyncPoll,
            FindingKind::LongPollDelay,
            FindingKind::BlockingQueue,
            FindingKind::CacheErrors,
            FindingKind::CacheMisses,
            FindingKind::IoFailures,
        ]
        .map(|value| value.label()),
        [
            "Allocation",
            "Contention",
            "Frequent slow polls",
            "Long async polls",
            "Long poll delays",
            "Blocking queue time",
            "Cache errors",
            "Cache misses",
            "I/O failures",
        ]
    );
}

fn event(thread: u64, sequence: u64, timestamp: u64, kind: EventKind, payload: EventPayload, stack: &[u64]) -> Event {
    Event::new(ThreadId::new(thread), EventSequence::new(sequence), kind, payload)
        .timestamp(EventTimestamp::from_ticks(timestamp))
        .call_stack(stack.iter().copied().map(Address::new).collect())
}

fn allocation(id: u64, actor: u64, address: u64, size: u64) -> EventPayload {
    EventPayload::Allocation(
        Allocation::new(
            AllocationId::new(id),
            EventThreadId::new(actor),
            HeapId::new(u64::MAX),
            HeapKind::General,
            Address::new(address),
        )
        .size(size)
        .alignment(64),
    )
}

fn resize(id: u64, old_address: u64, new_address: u64, old_size: u64, new_size: u64) -> EventPayload {
    EventPayload::Reallocation(
        Reallocation::new(
            AllocationId::new(id),
            HeapId::new(u64::MAX),
            HeapKind::General,
            Address::new(old_address),
            Address::new(new_address),
        )
        .old_size(old_size)
        .new_size(new_size)
        .alignment(64),
    )
}

fn allocation_lifetime_snapshot() -> DecodedSnapshot {
    {
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.threads = vec![
                ThreadLog::new(ThreadId::new(7)).total_events(10).lost_events(1).name("owner"),
                ThreadLog::new(ThreadId::new(8)).total_events(2).name("resizer"),
            ];
            value.events = vec![
                event(
                    7,
                    1,
                    10,
                    EventKind::Allocation,
                    allocation(u64::MAX, u64::MAX - 1, u64::MAX, u64::MAX),
                    &[10, 20, 10],
                ),
                // Source order differs from chronological lifetime order.
                event(9, 1, 40, EventKind::Deallocation, allocation(0x300, 0, 0x300, u64::MAX), &[]),
                event(
                    8,
                    1,
                    20,
                    EventKind::Reallocation,
                    resize(u64::MAX, u64::MAX, 0x200, u64::MAX, 4096),
                    &[30],
                ),
                event(
                    8,
                    2,
                    30,
                    EventKind::Reallocation,
                    resize(0x200, 0x200, 0x300, 4096, 8192),
                    &[30, 30],
                ),
                event(7, 2, 50, EventKind::Allocation, allocation(5, 0, 5, 16), &[11]),
                event(10, 1, 60, EventKind::Reallocation, resize(99, 99, 100, 4, 32), &[]),
                event(11, 1, 70, EventKind::Deallocation, allocation(100, 0, 100, 32), &[]),
                event(12, 1, 80, EventKind::Allocation, allocation(200, 0, 200, 1), &[]),
            ];
            value
        };
        value.symbols = vec![
            {
                let mut value = Symbol::new(Address::new(10));
                value.name = Some("std::alloc::alloc".into());
                value
            },
            {
                let mut value = Symbol::new(Address::new(11));
                value.name = Some("app::allocate".into());
                value.filename = Some("app.rs".into());
                value.line = Some(12);
                value
            },
            {
                let mut value = Symbol::new(Address::new(20));
                value.name = Some("app::allocate".into());
                value.filename = Some("app.rs".into());
                value.line = Some(12);
                value
            },
        ];
        value
    }
}

#[test]
fn allocations_preserve_full_lifetimes_source_order_aliases_and_saturation() {
    let model = Model::from_snapshot(allocation_lifetime_snapshot()).unwrap();
    let allocations = model.allocations();
    assert_eq!(
        (
            allocations.summary().records(),
            allocations.summary().allocations(),
            allocations.summary().reallocations(),
            allocations.summary().deallocations(),
            allocations.summary().allocated_bytes(),
        ),
        (8, 3, 3, 2, u64::MAX)
    );
    assert_eq!(allocations.summary().live_bytes(), 17);
    let records = allocations.records().collect::<Vec<_>>();
    assert_eq!(
        records.iter().map(|record| record.event_id().get()).collect::<Vec<_>>(),
        [0, 1, 2, 3, 4, 5, 6, 7]
    );
    assert_eq!(
        records[..4].iter().map(|record| record.lifetime_id().get()).collect::<Vec<_>>(),
        [1, 1, 1, 1]
    );
    assert_eq!(records[0].actor_thread_id(), ThreadId::new(u64::MAX - 1));
    assert_eq!(records[0].actor_name(), Some("owner"));
    assert_eq!(records[0].recorder_thread_id(), ThreadId::new(7));
    assert_eq!(records[0].sequence(), EventSequence::new(1));
    assert_eq!(records[0].operation(), Operation::Allocation);
    assert!(records[0].allocation_recorded());
    assert_eq!(records[0].address(), Address::new(u64::MAX));
    assert_eq!(records[0].size(), u64::MAX);
    assert_eq!(records[0].alignment(), 64);
    assert_eq!(records[0].previous_size(), None);
    assert_eq!(records[0].heap_id(), HeapId::new(u64::MAX));
    assert_eq!(records[0].heap_kind(), HeapKind::General);
    assert!(!records[0].freed_after_heap_release());
    assert!(records[0].call_site().stack_id().is_some());
    assert_eq!(records[0].final_size(), 8192);
    assert!(records[0].deallocated());
    assert_eq!(records[2].previous_address(), Some(Address::new(u64::MAX)));
    assert_eq!(records[2].previous_size(), Some(u64::MAX));
    assert_eq!(records[2].actor_thread_id(), ThreadId::new(8));
    assert!(!records[2].freed_after_heap_release());
    assert_eq!(records[3].previous_address(), Some(Address::new(0x200)));
    assert_eq!(records[4].final_size(), 16);
    assert!(!records[4].deallocated());
    assert!(!records[5].allocation_recorded());
    assert!(records[5].deallocated());
    assert_eq!(records[5].lifetime_id(), records[6].lifetime_id());
    let identity = ObjectIdentity::Allocation(records[0].lifetime_id());
    assert_eq!(identity.label(), "Allocation");
    let history = model
        .task_history()
        .histories()
        .iter()
        .find(|history| history.identity() == &identity)
        .unwrap();
    assert!(history.events().iter().any(|event| event.event_id() == &records[0].event_id()));
    assert_eq!(
        allocations
            .lifetime(&records[0].lifetime_id())
            .unwrap()
            .records()
            .map(|record| record.event_id().get())
            .collect::<Vec<_>>(),
        [0, 1, 2, 3]
    );
    assert!(
        allocations
            .hotspots()
            .iter()
            .any(|hotspot| hotspot.call_site().stack_id().is_none())
    );
    assert!(std::ptr::eq(allocations.record(&records[0].event_id()).unwrap(), records[0]));
    assert_eq!(
        allocations
            .hotspots()
            .iter()
            .filter_map(|hotspot| hotspot.call_site().stack_id())
            .count(),
        2
    );
    let owner = allocations
        .owners()
        .iter()
        .find(|owner| owner.thread_id() == ThreadId::new(7))
        .unwrap();
    assert_eq!(owner.allocated_histogram().iter().sum::<u64>(), 2);
    assert_eq!(owner.live_histogram().iter().sum::<u64>(), 1);
    assert_eq!(owner.allocated_histogram()[64], 1);
    assert_eq!(owner.live_histogram()[5], 1);
    assert_eq!(
        allocations
            .hotspots()
            .iter()
            .map(seismograph_model::allocations::Hotspot::live_allocations)
            .sum::<u64>(),
        2
    );
}

#[test]
fn zero_sized_released_allocations_keep_flags_and_owner_buckets() {
    let mut payload = allocation(1, 0, 1, 0);
    let EventPayload::Allocation(allocation) = &mut payload else {
        unreachable!("the fixture creates an allocation payload")
    };
    allocation.freed_after_heap_release = true;
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![event(4, 1, 1, EventKind::Allocation, payload, &[1])];
            value
        };
        value
    })
    .unwrap();

    let record = model.allocations().records().next().unwrap();
    assert!(record.freed_after_heap_release());
    assert_eq!(record.size(), 0);
    assert_eq!(record.final_size(), 0);
    let owner = model
        .allocations()
        .owners()
        .iter()
        .find(|owner| owner.thread_id() == ThreadId::new(4))
        .unwrap();
    assert_eq!(owner.allocated_histogram()[0], 1);
    assert_eq!(owner.live_histogram()[0], 1);
    assert_eq!(owner.allocated_histogram().iter().sum::<u64>(), 1);
    assert_eq!(owner.live_histogram().iter().sum::<u64>(), 1);
}

#[test]
fn malformed_allocation_payloads_do_not_hide_later_valid_records() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![
                event(1, 1, 1, EventKind::Allocation, EventPayload::Object(ObjectId::new(1)), &[]),
                event(1, 2, 2, EventKind::Allocation, allocation(2, 1, 2, 8), &[]),
            ];
            value
        };
        value
    })
    .unwrap();
    assert_eq!(model.capture().events().len(), 2);
    assert_eq!(model.allocations().summary().records(), 1);
    assert_eq!(model.allocations().records().next().unwrap().event_id().get(), 1);
    let malformed = model.capture().events().iter().next().unwrap().id();
    assert!(model.allocations().record(&malformed).is_none());
}

#[test]
fn allocation_origins_do_not_gain_resize_address_aliases() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![
                event(1, 1, 1, EventKind::Allocation, allocation(10, 1, 100, 8), &[]),
                event(1, 2, 2, EventKind::Deallocation, allocation(100, 1, 100, 8), &[]),
            ];
            value
        };
        value
    })
    .unwrap();
    assert_eq!(model.allocations().summary().lifetimes(), 2);
    assert!(!model.allocations().lifetimes()[0].deallocated());
    assert!(!model.allocations().lifetimes()[1].allocation_recorded());
}

#[test]
fn repeated_allocation_origins_remain_distinct_lifetimes() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![
                event(1, 1, 1, EventKind::Allocation, allocation(1, 1, 100, 8), &[]),
                event(1, 2, 2, EventKind::Allocation, allocation(1, 1, 100, 16), &[]),
            ];
            value
        };
        value
    })
    .unwrap();
    assert_eq!(model.allocations().summary().lifetimes(), 2);
    assert_eq!(
        model
            .allocations()
            .lifetimes()
            .iter()
            .map(seismograph_model::allocations::Lifetime::final_size)
            .collect::<Vec<_>>(),
        [8, 16]
    );
}

#[test]
fn stale_lifetime_cleanup_does_not_remove_a_reused_alias() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![
                event(1, 1, 1, EventKind::Allocation, allocation(1, 1, 100, 8), &[]),
                event(1, 2, 2, EventKind::Reallocation, resize(1, 100, 200, 8, 16), &[]),
                event(2, 1, 3, EventKind::Allocation, allocation(200, 2, 200, 32), &[]),
                event(1, 3, 4, EventKind::Deallocation, allocation(1, 1, 200, 16), &[]),
                event(2, 2, 5, EventKind::Deallocation, allocation(200, 2, 200, 32), &[]),
            ];
            value
        };
        value
    })
    .unwrap();
    assert_eq!(model.allocations().summary().lifetimes(), 2);
    assert!(
        model
            .allocations()
            .lifetimes()
            .iter()
            .all(seismograph_model::allocations::Lifetime::deallocated)
    );
}

#[test]
fn actor_names_follow_the_latest_distinct_recorder_name() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.threads = vec![
                ThreadLog::new(ThreadId::new(1)).total_events(1).name("first"),
                ThreadLog::new(ThreadId::new(2)).total_events(1).name("second"),
            ];
            value.events = vec![
                event(1, 1, 1, EventKind::Allocation, allocation(1, 99, 1, 8), &[]),
                event(2, 1, 2, EventKind::Allocation, allocation(2, 99, 2, 8), &[]),
            ];
            value
        };
        value
    })
    .unwrap();
    assert!(model.allocations().records().all(|record| record.actor_name() == Some("second")));
}

#[test]
fn a_stale_free_at_a_reused_address_does_not_close_the_replacement() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![
                event(1, 1, 1, EventKind::Allocation, allocation(10, 0, 100, 8), &[]),
                event(1, 2, 2, EventKind::Reallocation, resize(10, 100, 200, 8, 64), &[]),
                event(2, 1, 3, EventKind::Allocation, allocation(11, 0, 100, 32), &[42]),
                event(1, 3, 4, EventKind::Deallocation, allocation(10, 0, 100, 8), &[]),
                event(1, 4, 5, EventKind::Deallocation, allocation(200, 0, 200, 64), &[]),
                event(2, 2, 6, EventKind::Deallocation, EventPayload::Object(ObjectId::new(100)), &[42]),
            ];
            value
        };
        value.symbols = vec![{
            let mut value = Symbol::new(Address::new(42));
            value.name = Some("app::replacement".into());
            value
        }];
        value
    })
    .unwrap();
    let allocations = model.allocations();
    assert_eq!((allocations.summary().lifetimes(), allocations.summary().records()), (3, 5));
    let [moved, replacement, stale] = allocations.lifetimes() else {
        panic!("expected the moved allocation, its replacement, and an unmatched free")
    };
    assert_eq!(moved.records().map(|record| record.event_id().get()).collect::<Vec<_>>(), [0, 1, 4]);
    assert!(moved.allocation_recorded() && moved.deallocated());
    assert!(!stale.allocation_recorded() && stale.deallocated());
    assert_eq!(stale.origin_event_id().get(), 3);
    assert!(!replacement.deallocated());
    assert_eq!(allocations.summary().live_bytes(), 32);
    assert!(allocations.lifetimes().windows(2).all(|pair| pair[0].id() < pair[1].id()));

    let selected = model
        .filter(&Filter::parse("crate:app", "", false, RuntimeStackMode::Event).unwrap())
        .unwrap();
    assert_eq!(selected.capture().events().len(), 2);
    let records = selected.allocations().records().collect::<Vec<_>>();
    let [record] = records.as_slice() else {
        panic!("the malformed free must remain in the capture but not in an allocation lifetime")
    };
    assert_eq!(record.lifetime_id(), replacement.id());
    assert_eq!(record.event_id(), replacement.origin_event_id());
    assert!(selected.allocations().lifetimes()[0].allocation_recorded());
    assert!(!selected.allocations().lifetimes()[0].deallocated());
}

#[test]
fn allocation_summaries_and_owner_scans_keep_simple_exact_counts() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.threads = vec![ThreadLog::new(ThreadId::new(1)).total_events(3).name("owner")];
            value.events = vec![
                event(1, 1, 1, EventKind::Deallocation, allocation(9, 1, 9, 4), &[]),
                event(1, 2, 2, EventKind::Allocation, allocation(1, 1, 1, 8), &[1]),
                event(1, 3, 3, EventKind::Allocation, allocation(2, 1, 2, 16), &[1]),
            ];
            value
        };
        value
    })
    .unwrap();
    let summary = model.allocations().summary();
    assert_eq!(
        (
            summary.records(),
            summary.lifetimes(),
            summary.allocations(),
            summary.reallocations(),
            summary.deallocations(),
            summary.allocated_bytes(),
            summary.live_bytes(),
        ),
        (3, 3, 2, 0, 1, 24, 24)
    );
    let hotspot = &model.allocations().hotspots()[0];
    assert_eq!(
        (
            hotspot.allocations(),
            hotspot.allocated_bytes(),
            hotspot.maximum_bytes(),
            hotspot.live_allocations(),
            hotspot.live_bytes(),
        ),
        (2, 24, 16, 2, 24)
    );
    let owner = model
        .allocations()
        .owners()
        .iter()
        .find(|owner| owner.thread_id() == ThreadId::new(1))
        .unwrap();
    assert_eq!(owner.allocated_histogram()[4], 1);
    assert_eq!(owner.allocated_histogram()[5], 1);
    assert_eq!(owner.live_histogram()[4], 1);
    assert_eq!(owner.live_histogram()[5], 1);

    let selected = model
        .filter(&Filter::parse("crate:unknown", "", true, RuntimeStackMode::Event).unwrap())
        .unwrap();
    assert_eq!(selected.allocations().summary(), summary);
}

#[test]
fn lifetimes_are_sorted_by_source_identity_not_chronology() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![
                event(1, 1, 20, EventKind::Allocation, allocation(1, 1, 1, 8), &[]),
                event(1, 2, 10, EventKind::Allocation, allocation(2, 1, 2, 8), &[]),
            ];
            value
        };
        value
    })
    .unwrap();
    assert_eq!(
        model
            .allocations()
            .lifetimes()
            .iter()
            .map(|lifetime| lifetime.id().get())
            .collect::<Vec<_>>(),
        [1, 2]
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario verifies poison classification across every primitive family and stack group"
)]
fn primitives_classify_poison_by_selected_object_and_keep_raw_stack_groups() {
    let mut events = Operation::ALL
        .into_iter()
        .filter(|operation| !operation.is_allocation() && !operation.is_lock_poison())
        .enumerate()
        .map(|(index, operation)| {
            event(
                1 + (index % 2) as u64,
                index as u64,
                index as u64,
                operation.event_kind(),
                EventPayload::Object(ObjectId::new(10 + index as u64)),
                if index % 2 == 0 { &[1][..] } else { &[2][..] },
            )
        })
        .collect::<Vec<_>>();
    events.extend([
        event(1, 100, 100, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(500)), &[3]),
        event(
            2,
            101,
            101,
            EventKind::RwLockReadAccess,
            EventPayload::Object(ObjectId::new(500)),
            &[4],
        ),
        event(3, 102, 102, EventKind::LockPoisoned, EventPayload::Object(ObjectId::new(500)), &[]),
        event(
            4,
            103,
            103,
            EventKind::LockPoisonObserved,
            EventPayload::Object(ObjectId::new(999)),
            &[],
        ),
    ]);
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = events;
            value
        };
        value
    })
    .unwrap();

    let primitives = model.primitives();
    let kinds = primitives
        .families()
        .iter()
        .map(seismograph_model::primitives::Family::kind)
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            FamilyKind::Arc,
            FamilyKind::Mutex,
            FamilyKind::RwLock,
            FamilyKind::Barrier,
            FamilyKind::Condvar,
            FamilyKind::Notify,
            FamilyKind::Semaphore,
            FamilyKind::AtomicWaker,
            FamilyKind::Once,
            FamilyKind::Channel,
            FamilyKind::UnknownLock,
        ]
    );
    assert!(
        primitives
            .family(FamilyKind::Arc)
            .unwrap()
            .operations()
            .iter()
            .any(|group| group.operation() == Operation::ArcDeref)
    );
    for family in [FamilyKind::Mutex, FamilyKind::RwLock] {
        let poison = primitives
            .family(family)
            .unwrap()
            .operations()
            .iter()
            .find(|group| group.operation() == Operation::LockPoisoned)
            .unwrap();
        assert_eq!(poison.summary().events(), 1);
        assert_eq!(poison.summary().objects(), 1);
        assert_eq!(poison.hotspots()[0].call_site().stack_id(), None);
    }
    let standalone = primitives
        .family(FamilyKind::UnknownLock)
        .unwrap()
        .operations()
        .iter()
        .find(|group| group.operation() == Operation::LockPoisonObserved)
        .unwrap();
    assert_eq!((standalone.summary().events(), standalone.summary().threads()), (1, 1));
    let unknown = primitives.family(FamilyKind::UnknownLock).unwrap();
    assert_eq!(unknown.operations().len(), 1);
    assert_eq!(unknown.operations()[0].operation(), Operation::LockPoisonObserved);
    assert!(
        primitives
            .families()
            .iter()
            .flat_map(seismograph_model::primitives::Family::operations)
            .all(|operation| operation.summary().events() != 0)
    );
}

#[test]
fn empty_captures_have_no_primitive_families() {
    let model = Model::from_snapshot(DecodedSnapshot::default()).unwrap();
    assert!(model.primitives().families().is_empty());
    assert_eq!(model.primitives().summary(), &seismograph_model::primitives::Summary::default());
}

#[test]
fn allocation_and_unrelated_events_do_not_enter_primitive_summaries() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![
                event(1, 1, 1, EventKind::Allocation, allocation(1, 1, 1, 8), &[1]),
                event(1, 2, 2, EventKind::CacheHit, EventPayload::Object(ObjectId::new(1)), &[1]),
            ];
            value
        };
        value
    })
    .unwrap();
    assert_eq!(model.primitives().summary(), &seismograph_model::primitives::Summary::default());
    assert!(model.primitives().families().is_empty());
}

#[test]
fn semaphore_waits_count_as_contention_but_atomic_waker_events_do_not() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![
                event(
                    1,
                    1,
                    1,
                    EventKind::SemaphoreContention,
                    EventPayload::Object(ObjectId::new(7)),
                    &[1],
                ),
                event(1, 2, 2, EventKind::SemaphoreAccess, EventPayload::Object(ObjectId::new(7)), &[1]),
                event(
                    2,
                    1,
                    3,
                    EventKind::SemaphoreRelease,
                    EventPayload::Numeric(NumericEvent::new(ObjectId::new(7)).value(2)),
                    &[2],
                ),
                event(2, 2, 4, EventKind::WakerRegister, EventPayload::Object(ObjectId::new(8)), &[2]),
                event(2, 3, 5, EventKind::WakerWake, EventPayload::Object(ObjectId::new(8)), &[2]),
                event(2, 4, 6, EventKind::WakerTake, EventPayload::Object(ObjectId::new(8)), &[2]),
            ];
            value
        };
        value
    })
    .unwrap();
    let families = model
        .primitives()
        .families()
        .iter()
        .map(|family| {
            let summary = family.summary();
            (family.kind(), summary.events(), summary.objects(), summary.contentions())
        })
        .collect::<Vec<_>>();
    assert_eq!(families, [(FamilyKind::Semaphore, 3, 1, 1), (FamilyKind::AtomicWaker, 3, 1, 0)]);
}

#[test]
fn numeric_primitive_samples_join_by_object_not_by_the_measured_value() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![
                event(
                    1,
                    1,
                    1,
                    EventKind::MutexContention,
                    EventPayload::Numeric(NumericEvent::new(ObjectId::new(77)).value(99)),
                    &[1],
                ),
                event(2, 1, 2, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(77)), &[2]),
                event(3, 1, 3, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(99)), &[]),
                event(4, 1, 4, EventKind::MutexContention, allocation(77, 0, 77, 16), &[]),
            ];
            value
        };
        value
    })
    .unwrap();
    let summary = model.primitives().summary();
    assert_eq!(
        (summary.objects(), summary.events(), summary.threads(), summary.contentions()),
        (2, 3, 3, 1)
    );
    let owner = model.threads().get(ThreadId::new(1)).unwrap();
    let participants = owner.operations()[0].participants();
    assert_eq!(
        participants
            .iter()
            .map(|participant| participant.thread_id().get())
            .collect::<Vec<_>>(),
        [1, 2]
    );
    assert_eq!(participants[1].objects()[0].identity(), &ObjectIdentity::Address(ObjectId::new(77)));
    let contention = model
        .primitives()
        .family(FamilyKind::Mutex)
        .unwrap()
        .operations()
        .iter()
        .find(|group| group.operation() == Operation::MutexContention)
        .unwrap();
    assert_eq!(contention.hotspots()[0].call_site().stack_id().unwrap().get(), 0);
    let malformed = model.threads().get(ThreadId::new(4)).unwrap();
    assert_eq!(malformed.events().len(), 1);
    assert!(malformed.operations().is_empty());
}

fn participant_events() -> Option<Vec<Event>> {
    Some(vec![
        event(1, 1, 1, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(77)), &[1]),
        event(1, 2, 2, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(77)), &[1]),
        event(2, 1, 3, EventKind::MutexContention, EventPayload::Object(ObjectId::new(77)), &[2]),
        event(2, 2, 4, EventKind::MutexContention, EventPayload::Object(ObjectId::new(77)), &[2]),
        event(1, 3, 5, EventKind::Allocation, allocation(10, 0, 10, 64), &[3]),
        event(2, 3, 6, EventKind::Reallocation, resize(10, 10, 20, 64, 128), &[4]),
        event(3, 1, 7, EventKind::Deallocation, allocation(20, 0, 20, 128), &[5]),
        event(
            1,
            4,
            8,
            EventKind::TaskReady,
            EventPayload::Runtime(RuntimeEvent::new(RuntimeId::from_raw(1)?).subject_id(1)),
            &[],
        ),
        event(
            1,
            5,
            9,
            EventKind::IoReadFinished,
            EventPayload::Io(
                IoEvent::new(
                    IoOperationId::from_raw(1)?,
                    IoResourceId::from_raw(1)?,
                    IoResourceKind::File,
                    IoOutcome::Success,
                )
                .requested_bytes(1)
                .completed_bytes(1)
                .buffer_len(1)
                .buffer_span_count(1),
            ),
            &[],
        ),
        event(88, 1, 8, EventKind::CacheHit, EventPayload::Object(ObjectId::new(1)), &[]),
    ])
}

#[test]
fn threads_own_pre_resolved_operation_participants_objects_and_stacks() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.threads = vec![
                ThreadLog::new(ThreadId::new(1)).total_events(5).name("seismograph-monitor-worker"),
                ThreadLog::new(ThreadId::new(99)).name("metadata only"),
            ];
            value.events = participant_events().unwrap();
            value
        };
        value
    })
    .unwrap();

    let threads = model.threads();
    assert_eq!(
        (
            threads.summary().threads,
            threads.summary().metadata_threads,
            threads.summary().event_threads
        ),
        (5, 2, 4)
    );
    assert!(threads.get(ThreadId::new(99)).unwrap().operations().is_empty());
    assert_eq!(threads.get(ThreadId::new(88)).unwrap().events().len(), 1);
    assert_eq!(threads.get(ThreadId::new(88)).unwrap().events().summary().reported, None);
    assert_eq!(threads.get(ThreadId::new(88)).unwrap().events().summary().lost, None);
    let owner = threads.get(ThreadId::new(1)).unwrap();
    assert_eq!(owner.name(), Some("seismograph-monitor-worker"));
    assert_eq!(owner.events().summary().retained, 5);
    let mutex = owner
        .operations()
        .iter()
        .find(|operation| operation.operation() == Operation::MutexAccess)
        .unwrap();
    assert_eq!(
        (mutex.summary().events(), mutex.summary().objects(), mutex.participants().len(),),
        (2, 1, 2)
    );
    let peer = mutex
        .participants()
        .iter()
        .find(|participant| participant.thread_id() == ThreadId::new(2))
        .unwrap();
    assert_eq!((peer.summary().objects(), peer.summary().events()), (1, 2));
    let object = &peer.objects()[0];
    assert_eq!((object.own_events(), object.related_events()), (2, 2));
    assert_eq!((object.own_stacks()[0].events(), object.related_stacks()[0].events()), (2, 2));
    assert!(matches!(object.identity(), ObjectIdentity::Address(id) if *id == ObjectId::new(77)));

    let allocation = owner
        .operations()
        .iter()
        .find(|operation| operation.operation() == Operation::Allocation)
        .unwrap();
    assert_eq!(allocation.participants().len(), 2);
    assert!(
        allocation
            .participants()
            .iter()
            .all(|participant| { matches!(participant.objects()[0].identity(), ObjectIdentity::Allocation(_)) })
    );
}

#[test]
fn thread_relationship_objects_are_returned_in_identity_order() {
    let mut events = Vec::new();
    for (index, object_id) in (1..=32).rev().enumerate() {
        let sequence = u64::try_from(index).unwrap() + 1;
        events.push(event(
            1,
            sequence,
            sequence * 2,
            EventKind::MutexAccess,
            EventPayload::Object(ObjectId::new(object_id)),
            &[],
        ));
        events.push(event(
            2,
            sequence,
            sequence * 2 + 1,
            EventKind::MutexRelease,
            EventPayload::Object(ObjectId::new(object_id)),
            &[],
        ));
    }
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = events;
            value
        };
        value
    })
    .unwrap();
    let operation = model
        .threads()
        .get(ThreadId::new(1))
        .unwrap()
        .operations()
        .iter()
        .find(|operation| operation.operation() == Operation::MutexAccess)
        .unwrap();
    let participant = operation
        .participants()
        .iter()
        .find(|participant| participant.thread_id() == ThreadId::new(2))
        .unwrap();
    assert_eq!(
        participant
            .objects()
            .iter()
            .map(|object| match object.identity() {
                ObjectIdentity::Address(id) => id.get(),
                ObjectIdentity::Allocation(_) => unreachable!(),
            })
            .collect::<Vec<_>>(),
        (1..=32).collect::<Vec<_>>()
    );
}

#[test]
fn thread_names_use_the_first_nonempty_metadata_record_in_full_and_selected_models() {
    let snapshot = {
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.threads = vec![
                ThreadLog::new(ThreadId::new(1)).total_events(1).lost_events(1),
                ThreadLog::new(ThreadId::new(1)).total_events(5).lost_events(3).name("first"),
                ThreadLog::new(ThreadId::new(1)).total_events(3).lost_events(2).name("second"),
                ThreadLog::new(ThreadId::new(2)).name("metadata only"),
            ];
            value.events = vec![event(1, 1, 1, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(1)), &[1])];
            value
        };
        value.symbols = vec![{
            let mut value = Symbol::new(Address::new(1));
            value.name = Some("app::lock".into());
            value
        }];
        value
    };
    let model = Model::from_snapshot(snapshot).unwrap();
    let full = model.threads().get(ThreadId::new(1)).unwrap();
    assert_eq!(full.name(), Some("first"));
    assert_eq!(full.events().summary().reported, Some(5));
    assert_eq!(full.events().summary().lost, Some(3));
    assert!(model.threads().get(ThreadId::new(2)).is_some());

    let selected = model
        .filter(&Filter::parse("function:app::lock", "", false, RuntimeStackMode::Event).unwrap())
        .unwrap();
    assert_eq!(selected.threads().get(ThreadId::new(1)).unwrap().name(), Some("first"));
    assert!(selected.threads().get(ThreadId::new(2)).is_none());
    assert_eq!(selected.threads().summary().metadata_threads, 0);
    assert_eq!(selected.threads().summary().event_threads, 1);
}

#[test]
fn domain_diagnostics_summarize_collections_without_printing_their_children() {
    fn omits_child(parent: &impl std::fmt::Debug, child: &impl std::fmt::Debug) {
        assert!(!format!("{parent:?}").contains(&format!("{child:?}")), "expanded child: {child:?}");
    }

    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = participant_events().unwrap();
            value
        };
        value
    })
    .unwrap();
    let allocations = model.allocations();
    let lifetime = &allocations.lifetimes()[0];
    omits_child(allocations, lifetime);
    omits_child(lifetime, lifetime.records().next().unwrap());
    omits_child(allocations, &allocations.hotspots()[0]);
    let owner = &allocations.owners()[0];
    omits_child(owner, &owner.allocated_histogram());

    let primitives = model.primitives();
    let mutex = primitives.family(FamilyKind::Mutex).unwrap();
    omits_child(primitives, mutex);
    let operation = &mutex.operations()[0];
    omits_child(mutex, operation);
    omits_child(operation, &operation.hotspots()[0]);

    let threads = model.threads();
    let thread = threads.get(ThreadId::new(1)).unwrap();
    omits_child(threads, thread);
    omits_child(thread, &thread.operations()[0]);
}

fn lock_relationship_snapshot() -> DecodedSnapshot {
    {
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.threads = vec![
                ThreadLog::new(ThreadId::new(5)).total_events(1).name("seismograph-monitor-worker"),
                ThreadLog::new(ThreadId::new(99)).name("metadata only"),
            ];
            value.events = vec![
                event(2, 1, 1, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(10)), &[5]),
                event(1, 1, 2, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(10)), &[5]),
                event(1, 2, 3, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(10)), &[5]),
                event(3, 1, 4, EventKind::MutexContention, EventPayload::Object(ObjectId::new(10)), &[]),
                event(4, 1, 5, EventKind::RwLockReadAccess, EventPayload::Object(ObjectId::new(10)), &[6]),
                event(
                    5,
                    1,
                    6,
                    EventKind::LockPoisonObserved,
                    EventPayload::Object(ObjectId::new(10)),
                    &[7],
                ),
                event(6, 1, 7, EventKind::LockPoisonObserved, EventPayload::Object(ObjectId::new(99)), &[]),
                event(1, 3, 8, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(11)), &[8]),
                event(7, 1, 9, EventKind::MutexRelease, EventPayload::Object(ObjectId::new(11)), &[9]),
            ];
            value
        };
        value
    }
}

#[test]
fn thread_relationships_preserve_family_order_stack_multiplicity_and_standalone_poison() {
    let model = Model::from_snapshot(lock_relationship_snapshot()).unwrap();
    let mutex = model
        .threads()
        .get(ThreadId::new(1))
        .unwrap()
        .operations()
        .iter()
        .find(|operation| operation.operation() == Operation::MutexAccess)
        .unwrap();
    assert_eq!(
        (mutex.summary().events(), mutex.summary().objects(), mutex.participants().len(),),
        (3, 2, 5)
    );
    assert_eq!(
        mutex
            .participants()
            .iter()
            .map(|participant| participant.thread_id().get())
            .collect::<Vec<_>>(),
        [1, 2, 3, 5, 7]
    );
    let owner = &mutex.participants()[0];
    assert!(owner.is_self());
    assert_eq!(
        owner
            .objects()
            .iter()
            .map(|object| match object.identity() {
                ObjectIdentity::Address(id) => id.get(),
                ObjectIdentity::Allocation(_) => unreachable!(),
            })
            .collect::<Vec<_>>(),
        [10, 11]
    );
    let same_stack = &mutex.participants()[1].objects()[0];
    assert_eq!(same_stack.own_stacks()[0].events(), 2);
    assert_eq!(same_stack.related_stacks()[0].events(), 1);
    assert_eq!(
        same_stack.own_stacks()[0].call_site().stack_id(),
        same_stack.related_stacks()[0].call_site().stack_id()
    );
    let no_stack = &mutex.participants()[2].objects()[0];
    assert_eq!(no_stack.related_stacks()[0].call_site().stack_id(), None);
    assert_eq!(mutex.participants()[3].name(), Some("seismograph-monitor-worker"));

    let poison = model
        .threads()
        .get(ThreadId::new(5))
        .unwrap()
        .operations()
        .iter()
        .find(|operation| operation.operation() == Operation::LockPoisonObserved)
        .unwrap();
    assert_eq!(
        poison
            .participants()
            .iter()
            .map(|participant| participant.thread_id().get())
            .collect::<Vec<_>>(),
        [1, 2, 3, 4, 5]
    );

    let standalone = model
        .threads()
        .get(ThreadId::new(6))
        .unwrap()
        .operations()
        .iter()
        .find(|operation| operation.operation() == Operation::LockPoisonObserved)
        .unwrap();
    assert_eq!(standalone.participants().len(), 1);
    assert!(standalone.participants()[0].is_self());
    assert_eq!(
        standalone.participants()[0].objects()[0].related_stacks()[0].call_site().stack_id(),
        None
    );
    assert!(model.threads().get(ThreadId::new(99)).unwrap().operations().is_empty());
}

#[test]
fn standard_hotspots_use_model_allocation_groups_and_allocation_frame_policy() {
    let events = (0..1_000)
        .map(|index| {
            event(
                1,
                index,
                index,
                EventKind::Allocation,
                allocation(index + 1, 0, index + 1, 9 * 1024),
                &[9, 10, 11],
            )
        })
        .collect();
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = events;
            value
        };
        value.symbols = vec![
            {
                let mut value = Symbol::new(Address::new(10));
                value.name = Some("seismograph_rallocator::record".into());
                value
            },
            {
                let mut value = Symbol::new(Address::new(11));
                value.name = Some("app::allocate".into());
                value.filename = Some("worker.rs".into());
                value.line = Some(44);
                value
            },
        ];
        value
    })
    .unwrap();

    let report = Analyzer::default().analyze(&model);
    let finding = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::Allocation)
        .unwrap();
    assert_eq!(finding.kind.category(), Category::Allocation);
    assert_eq!(finding.title, "High allocation churn");
    assert_eq!(finding.location, "app::allocate (worker.rs:44)");
    assert_eq!(
        finding.evidence,
        "Allocations: 1,000; total allocated: 8.78 MiB; largest: 9.00 KiB. With no recorded free: 1,000 (8.78 MiB at last observed size)."
    );
}

#[test]
fn allocation_hotspots_with_equal_text_keep_distinct_source_stacks() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![
                event(1, 1, 1, EventKind::Allocation, allocation(1, 1, 1, 1 << 20), &[10, 11]),
                event(1, 2, 2, EventKind::Allocation, allocation(2, 1, 2, 1 << 20), &[10, 12]),
            ];
            value
        };
        value.symbols = vec![{
            let mut value = Symbol::new(Address::new(10));
            value.name = Some("app::allocate".into());
            value
        }];
        value
    })
    .unwrap();

    let report = Analyzer::default().analyze(&model);
    let findings = report
        .findings
        .iter()
        .filter(|finding| finding.kind == FindingKind::Allocation)
        .collect::<Vec<_>>();
    let [first, second] = findings.as_slice() else {
        panic!("expected both allocation stacks")
    };
    assert_eq!(first.location, second.location);
    assert_eq!(first.evidence, second.evidence);
    assert_ne!(first.source, second.source);
}

#[test]
fn large_allocations_without_a_usable_stack_request_attribution_not_a_code_change() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![
                event(1, 1, 1, EventKind::Allocation, allocation(1, 1, 1, 1 << 30), &[]),
                event(1, 2, 2, EventKind::Allocation, allocation(2, 1, 2, 1 << 20), &[20]),
            ];
            value
        };
        value
    })
    .unwrap();
    let report = Analyzer::default().analyze(&model);
    let [no_stack, unresolved] = report.findings.as_slice() else {
        panic!("expected both allocation origins")
    };
    assert_eq!(no_stack.location, "Allocations without a captured stack");
    assert_eq!(no_stack.source, None);
    assert!(no_stack.evidence.contains("largest: 1.00 GiB"));
    assert_eq!(unresolved.location, "Allocation stack without an application symbol");
    assert!(matches!(
        unresolved.source,
        Some(seismograph_model::hotspot::FindingSource::Stack(_))
    ));
    for finding in &report.findings {
        assert!(finding.next_step.contains("Capture allocation stacks with application symbols"));
    }
}
