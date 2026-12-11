// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public allocation, primitive, and thread relationship contracts.

#![cfg(not(miri))] // pure safe offline domain analysis is covered natively and under cargo careful; other seismograph_model tests cover Miri.

mod common;

use common::{model_from_events, model_with_symbols, model_with_threads, snapshot_from_events, symbol, symbol_with_location};
use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind, Reallocation};
use seismograph::recorder::event::{
    Address, Event, EventClass, EventClock, EventKind, EventPayload, EventSequence, EventTimestamp, NumericEvent, ObjectId,
};
use seismograph::recorder::io::{IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId};
use seismograph::recorder::thread::{ThreadId, ThreadLog};
use seismograph::snapshot::DecodedSnapshot;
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
    let mut snapshot = snapshot_from_events(vec![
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
    ]);
    snapshot.events.threads = vec![
        ThreadLog::new(ThreadId::new(7)).total_events(10).lost_events(1).name("owner"),
        ThreadLog::new(ThreadId::new(8)).total_events(2).name("resizer"),
    ];
    snapshot.symbols = vec![
        symbol(10, "std::alloc::alloc"),
        symbol_with_location(11, "app::allocate", "app.rs", 12, None),
        symbol_with_location(20, "app::allocate", "app.rs", 12, None),
    ];
    snapshot
}

#[test]
fn allocations_preserve_reassigned_resize_keys_for_newer_lifetimes() {
    // Lifetime 1 allocates (id=1, addr=0x10) and resizes to (id=1, addr=0x20),
    // registering both (id=1, addr=0x20) and alias (id=0x20, addr=0x20).
    // Lifetime 2 then allocates at alias (id=0x20, addr=0x20) before lifetime 1 frees via (id=1, addr=0x20).
    // Freeing lifetime 1 must not clobber lifetime 2's pending entry.
    let model = Model::from_snapshot(snapshot_from_events(vec![
        event(1, 1, 10, EventKind::Allocation, allocation(1, 0, 0x10, 16), &[]),
        event(1, 2, 20, EventKind::Reallocation, resize(1, 0x10, 0x20, 16, 32), &[]),
        event(1, 3, 30, EventKind::Allocation, allocation(0x20, 0, 0x20, 64), &[]),
        event(1, 4, 40, EventKind::Deallocation, allocation(1, 0, 0x20, 32), &[]),
        event(1, 5, 50, EventKind::Deallocation, allocation(0x20, 0, 0x20, 64), &[]),
    ]))
    .unwrap();

    let allocations = model.allocations();
    assert_eq!(allocations.lifetimes().len(), 2);
    assert!(allocations.lifetimes()[0].deallocated());
    assert_eq!(allocations.lifetimes()[0].records().len(), 3);
    assert!(allocations.lifetimes()[1].deallocated());
    assert_eq!(allocations.lifetimes()[1].records().len(), 2);
    assert_eq!(allocations.summary().live_bytes(), 0);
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
    let model = model_from_events(vec![event(4, 1, 1, EventKind::Allocation, payload, &[1])]);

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
    let model = model_from_events(vec![
        event(1, 1, 1, EventKind::Allocation, EventPayload::Object(ObjectId::new(1)), &[]),
        event(1, 2, 2, EventKind::Allocation, allocation(2, 1, 2, 8), &[]),
    ]);
    assert_eq!(model.capture().events().len(), 2);
    assert_eq!(model.allocations().summary().records(), 1);
    assert_eq!(model.allocations().records().next().unwrap().event_id().get(), 1);
    let malformed = model.capture().events().iter().next().unwrap().id();
    assert!(model.allocations().record(&malformed).is_none());
}

#[test]
fn allocation_origins_do_not_gain_resize_address_aliases() {
    let model = model_from_events(vec![
        event(1, 1, 1, EventKind::Allocation, allocation(10, 1, 100, 8), &[]),
        event(1, 2, 2, EventKind::Deallocation, allocation(100, 1, 100, 8), &[]),
    ]);
    assert_eq!(model.allocations().summary().lifetimes(), 2);
    assert!(!model.allocations().lifetimes()[0].deallocated());
    assert!(!model.allocations().lifetimes()[1].allocation_recorded());
}

#[test]
fn repeated_allocation_origins_remain_distinct_lifetimes() {
    let model = model_from_events(vec![
        event(1, 1, 1, EventKind::Allocation, allocation(1, 1, 100, 8), &[]),
        event(1, 2, 2, EventKind::Allocation, allocation(1, 1, 100, 16), &[]),
    ]);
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
    let model = model_from_events(vec![
        event(1, 1, 1, EventKind::Allocation, allocation(1, 1, 100, 8), &[]),
        event(1, 2, 2, EventKind::Reallocation, resize(1, 100, 200, 8, 16), &[]),
        event(2, 1, 3, EventKind::Allocation, allocation(200, 2, 200, 32), &[]),
        event(1, 3, 4, EventKind::Deallocation, allocation(1, 1, 200, 16), &[]),
        event(2, 2, 5, EventKind::Deallocation, allocation(200, 2, 200, 32), &[]),
    ]);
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
    let model = model_with_threads(
        vec![
            ThreadLog::new(ThreadId::new(1)).total_events(1).name("first"),
            ThreadLog::new(ThreadId::new(2)).total_events(1).name("second"),
        ],
        vec![
            event(1, 1, 1, EventKind::Allocation, allocation(1, 99, 1, 8), &[]),
            event(2, 1, 2, EventKind::Allocation, allocation(2, 99, 2, 8), &[]),
        ],
    );
    assert!(model.allocations().records().all(|record| record.actor_name() == Some("second")));
}

#[test]
fn a_stale_free_at_a_reused_address_does_not_close_the_replacement() {
    let model = model_with_symbols(
        vec![
            event(1, 1, 1, EventKind::Allocation, allocation(10, 0, 100, 8), &[]),
            event(1, 2, 2, EventKind::Reallocation, resize(10, 100, 200, 8, 64), &[]),
            event(2, 1, 3, EventKind::Allocation, allocation(11, 0, 100, 32), &[42]),
            event(1, 3, 4, EventKind::Deallocation, allocation(10, 0, 100, 8), &[]),
            event(1, 4, 5, EventKind::Deallocation, allocation(200, 0, 200, 64), &[]),
            event(2, 2, 6, EventKind::Deallocation, EventPayload::Object(ObjectId::new(100)), &[42]),
        ],
        vec![symbol(42, "app::replacement")],
    );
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
    let model = model_with_threads(
        vec![ThreadLog::new(ThreadId::new(1)).total_events(3).name("owner")],
        vec![
            event(1, 1, 1, EventKind::Deallocation, allocation(9, 1, 9, 4), &[]),
            event(1, 2, 2, EventKind::Allocation, allocation(1, 1, 1, 8), &[1]),
            event(1, 3, 3, EventKind::Allocation, allocation(2, 1, 2, 16), &[1]),
        ],
    );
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
    let model = model_from_events(vec![
        event(1, 1, 20, EventKind::Allocation, allocation(1, 1, 1, 8), &[]),
        event(1, 2, 10, EventKind::Allocation, allocation(2, 1, 2, 8), &[]),
    ]);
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
    let model = model_from_events(events);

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
    let model = model_from_events(vec![
        event(1, 1, 1, EventKind::Allocation, allocation(1, 1, 1, 8), &[1]),
        event(1, 2, 2, EventKind::CacheHit, EventPayload::Object(ObjectId::new(1)), &[1]),
    ]);
    assert_eq!(model.primitives().summary(), &seismograph_model::primitives::Summary::default());
    assert!(model.primitives().families().is_empty());
}

#[test]
fn semaphore_waits_count_as_contention_but_atomic_waker_events_do_not() {
    let model = model_from_events(vec![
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
    ]);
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
    let operations = [
        Operation::SemaphoreAccess,
        Operation::SemaphoreContention,
        Operation::SemaphoreRelease,
        Operation::WakerRegister,
        Operation::WakerWake,
        Operation::WakerTake,
    ];
    assert_eq!(
        operations.map(Operation::label),
        ["Acquisition", "Contention", "Release", "Registration", "Wake", "Take"]
    );
    assert_eq!(
        operations.map(|operation| operation.event_kind().label().unwrap()),
        [
            "Semaphore acquisition",
            "Semaphore contention",
            "Semaphore release",
            "AtomicWaker registration",
            "AtomicWaker wake",
            "AtomicWaker take",
        ]
    );
}

#[test]
fn numeric_primitive_samples_join_by_object_not_by_the_measured_value() {
    let model = model_from_events(vec![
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
    ]);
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
    let model = model_with_threads(
        vec![
            ThreadLog::new(ThreadId::new(1)).total_events(5).name("seismograph-monitor-worker"),
            ThreadLog::new(ThreadId::new(99)).name("metadata only"),
        ],
        participant_events().unwrap(),
    );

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
    let model = model_from_events(events);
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
    let mut snapshot = snapshot_from_events(vec![event(
        1,
        1,
        1,
        EventKind::MutexAccess,
        EventPayload::Object(ObjectId::new(1)),
        &[1],
    )]);
    snapshot.events.threads = vec![
        ThreadLog::new(ThreadId::new(1)).total_events(1).lost_events(1),
        ThreadLog::new(ThreadId::new(1)).total_events(5).lost_events(3).name("first"),
        ThreadLog::new(ThreadId::new(1)).total_events(3).lost_events(2).name("second"),
        ThreadLog::new(ThreadId::new(2)).name("metadata only"),
    ];
    snapshot.symbols = vec![symbol(1, "app::lock")];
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

    let model = model_from_events(participant_events().unwrap());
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
    let mut snapshot = snapshot_from_events(vec![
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
    ]);
    snapshot.events.threads = vec![
        ThreadLog::new(ThreadId::new(5)).total_events(1).name("seismograph-monitor-worker"),
        ThreadLog::new(ThreadId::new(99)).name("metadata only"),
    ];
    snapshot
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
#[cfg_attr(
    miri,
    ignore = "pure safe 1,000-event allocation churn formatting test is covered natively; other Miri tests exercise allocation hotspot analysis"
)]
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
    let model = model_with_symbols(
        events,
        vec![
            symbol(10, "seismograph_rallocator::record"),
            symbol_with_location(11, "app::allocate", "worker.rs", 44, None),
        ],
    );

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
    let model = model_with_symbols(
        vec![
            event(1, 1, 1, EventKind::Allocation, allocation(1, 1, 1, 1 << 20), &[10, 11]),
            event(1, 2, 2, EventKind::Allocation, allocation(2, 1, 2, 1 << 20), &[10, 12]),
        ],
        vec![symbol(10, "app::allocate")],
    );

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
    let model = model_from_events(vec![
        event(1, 1, 1, EventKind::Allocation, allocation(1, 1, 1, 1 << 30), &[]),
        event(1, 2, 2, EventKind::Allocation, allocation(2, 1, 2, 1 << 20), &[20]),
    ]);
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

#[test]
fn operation_family_identification_and_related_rules_cover_all_variants() {
    for family in FamilyKind::PRIMITIVES {
        for operation in Operation::ALL {
            let expected = !operation.is_lock_poison() && operation.family() == family;
            assert_eq!(family.identifies(operation.event_kind()), expected, "{family:?} and {operation:?}");
        }
        assert!(!family.identifies(EventKind::CacheHit));
    }
    assert!(!FamilyKind::UnknownLock.identifies(EventKind::LockPoisoned));

    for left in Operation::ALL {
        for right in Operation::ALL {
            let expected = match left {
                Operation::Allocation => matches!(right, Operation::Reallocation | Operation::Deallocation),
                Operation::Deallocation => matches!(right, Operation::Allocation | Operation::Reallocation),
                _ => {
                    left.family() == right.family()
                        || (left.is_lock_poison() && matches!(right.family(), FamilyKind::Mutex | FamilyKind::RwLock))
                        || (right.is_lock_poison() && matches!(left.family(), FamilyKind::Mutex | FamilyKind::RwLock))
                }
            };
            assert_eq!(left.is_related(right.event_kind()), expected, "{left:?} and {right:?}");
        }
        assert!(!left.is_related(EventKind::CacheHit));
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one monotonic snapshot exercises out-of-order allocation correlation, resize key cleanup, owners, hotspots, and task histories together"
)]
fn allocations_correlate_out_of_order_monotonic_clock_and_clear_both_resize_keys() {
    use seismograph::Location;

    let mut snap = snapshot_from_events(vec![
        // 2-record out-of-order lifetime (dealloc at tick 30 precedes alloc at tick 10 in source order).
        event(1, 2, 30, EventKind::Deallocation, allocation(10, 0, 0x100, 64), &[]),
        event(1, 1, 10, EventKind::Allocation, allocation(10, 0, 0x100, 64), &[]).location(Location::new("z.rs", 2, 1)),
        // 3-record in-order lifetime (alloc -> resize -> dealloc).
        event(5, 1, 40, EventKind::Allocation, allocation(20, 0, 0x200, 0), &[]).location(Location::new("a.rs", 1, 1)),
        event(5, 2, 45, EventKind::Reallocation, resize(20, 0x200, 0x220, 0, 128), &[]),
        event(5, 3, 50, EventKind::Deallocation, allocation(20, 0, 0x220, 128), &[]),
        // 3-record out-of-order lifetime (dealloc tick 90, alloc tick 60, resize tick 75).
        event(2, 3, 90, EventKind::Deallocation, allocation(30, 0, 0x330, 256), &[]),
        event(2, 1, 60, EventKind::Allocation, allocation(30, 0, 0x300, 16), &[]),
        event(2, 2, 75, EventKind::Reallocation, resize(30, 0x300, 0x330, 16, 256), &[]),
        // Resize with distinct keys[0]=(40, 0x440) and keys[1]=(0x440, 0x440); free via keys[0], then orphan free at keys[1].
        event(2, 4, 100, EventKind::Allocation, allocation(40, 2, 0x400, 8), &[]),
        event(2, 5, 105, EventKind::Reallocation, resize(40, 0x400, 0x440, 8, 16), &[]),
        event(2, 6, 110, EventKind::Deallocation, allocation(40, 2, 0x440, 16), &[]),
        event(2, 7, 115, EventKind::Deallocation, allocation(0x440, 2, 0x440, 16), &[]),
        // Reverse: free via keys[1]=(0x550, 0x550), then orphan free at keys[0]=(50, 0x550).
        event(2, 8, 120, EventKind::Allocation, allocation(50, 0, 0x500, 8), &[]),
        event(2, 9, 125, EventKind::Reallocation, resize(50, 0x500, 0x550, 8, 16), &[]),
        event(2, 10, 130, EventKind::Deallocation, allocation(0x550, 0, 0x550, 16), &[]),
        event(2, 11, 135, EventKind::Deallocation, allocation(50, 0, 0x550, 16), &[]),
        // Tied timestamp across threads, same-thread different sequences, and same-thread identical sequence.
        event(2, 12, 200, EventKind::Deallocation, allocation(60, 0, 0x600, 8), &[]),
        event(1, 10, 200, EventKind::Allocation, allocation(60, 0, 0x600, 8), &[]),
        event(1, 12, 205, EventKind::Deallocation, allocation(61, 0, 0x610, 8), &[]),
        event(1, 11, 205, EventKind::Allocation, allocation(61, 0, 0x610, 8), &[]),
        event(1, 13, 206, EventKind::Allocation, allocation(62, 0, 0x620, 8), &[]),
        event(1, 13, 206, EventKind::Deallocation, allocation(62, 0, 0x620, 8), &[]),
        // Orphan deallocation on thread 9 (must not enter owner histograms).
        event(9, 1, 210, EventKind::Deallocation, allocation(70, 0, 0x700, 16), &[]),
        // Five location-only primitive hotspots in reverse location order to verify deterministic hotspot sorting and counts.
        event(1, 14, 220, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(99)), &[]).location(Location::new("e_prim.rs", 5, 1)),
        event(1, 15, 219, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(99)), &[]).location(Location::new("d_prim.rs", 4, 1)),
        event(1, 16, 218, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(99)), &[]).location(Location::new("c_prim.rs", 3, 1)),
        event(1, 17, 217, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(99)), &[]).location(Location::new("b_prim.rs", 2, 1)),
        event(1, 18, 215, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(99)), &[]).location(Location::new("a_prim.rs", 1, 1)),
        // Out-of-order 2-event primitive history (exercises `group.len() > 1` sorting on 2-element groups).
        event(1, 19, 250, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(98)), &[]),
        event(1, 20, 240, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(98)), &[]),
    ]);
    snap.events.clock = EventClock::ProcessMonotonic;
    snap.events.threads = vec![
        ThreadLog::new(ThreadId::new(5)).name("five"),
        ThreadLog::new(ThreadId::new(2)).name("two"),
        ThreadLog::new(ThreadId::new(1)).name("one"),
    ];
    let model = Model::from_snapshot(snap).unwrap();
    let allocations = model.allocations();

    assert_eq!(allocations.records().size_hint(), (23, Some(23)));
    let records_vec = allocations.records().collect::<Vec<_>>();
    assert_eq!(records_vec[1].actor_name(), Some("one"));
    assert_eq!(records_vec[2].actor_name(), Some("five"));
    assert_eq!(records_vec[5].actor_name(), Some("two"));
    assert_eq!(records_vec[8].actor_name(), Some("two"));
    assert_eq!(model.selection().allocations.reported, 8);
    assert_eq!(model.selection().tasks.unknown, 0);

    // Distinct orphan lifetimes prove freeing via either resize key removed the other key from pending.
    let lifetimes = allocations.lifetimes();
    assert_eq!(lifetimes.len(), 11);
    assert!(format!("{:?}", lifetimes[0]).contains("records: 2"));
    assert_eq!(lifetimes.iter().filter(|lt| !lt.allocation_recorded()).count(), 3);
    assert!(
        lifetimes
            .iter()
            .filter(|lt| lt.allocation_recorded())
            .all(seismograph_model::allocations::Lifetime::deallocated)
    );

    // Owners are sorted by ThreadId and exclude thread 9's orphan deallocation.
    let owner_ids = allocations.owners().iter().map(|owner| owner.thread_id().get()).collect::<Vec<_>>();
    assert_eq!(owner_ids, [1, 2, 5]);
    assert!(
        allocations
            .owners()
            .iter()
            .all(|owner| owner.live_histogram().iter().all(|&c| c == 0))
    );

    // Location-only allocation hotspots are sorted by CallSite order (Unknown, then a.rs with 0-byte max, then z.rs).
    let alloc_locations = allocations
        .hotspots()
        .iter()
        .map(|hotspot| (hotspot.call_site().location().map(Location::file), hotspot.maximum_bytes()))
        .collect::<Vec<_>>();
    assert_eq!(alloc_locations, [(None, 16), (Some("a.rs"), 0), (Some("z.rs"), 64)]);

    // Location-only primitive hotspots are sorted by CallSite order with exact event counts.
    let prim_locations = model.primitives().families()[0].operations()[0]
        .hotspots()
        .iter()
        .map(|hotspot| (hotspot.call_site().location().map(Location::file), hotspot.events()))
        .collect::<Vec<_>>();
    assert_eq!(
        prim_locations,
        [
            (None, 2),
            (Some("a_prim.rs"), 1),
            (Some("b_prim.rs"), 1),
            (Some("c_prim.rs"), 1),
            (Some("d_prim.rs"), 1),
            (Some("e_prim.rs"), 1),
        ]
    );

    // Task history orders out-of-order 2-record, 3-record, and primitive histories chronologically and resolves each HistoryId.
    for h in model.task_history().histories() {
        assert!(std::ptr::eq(model.task_history().history(h.id()).unwrap(), h));
    }
    let alloc_histories = model
        .task_history()
        .histories()
        .iter()
        .filter(|h| h.family() == FamilyKind::Allocation)
        .map(|h| {
            h.events()
                .iter()
                .map(seismograph_model::task_history::HistoryEvent::operation)
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert_eq!(alloc_histories[0], [Operation::Allocation, Operation::Deallocation]);
    assert_eq!(
        alloc_histories[1],
        [Operation::Allocation, Operation::Reallocation, Operation::Deallocation]
    );
    assert_eq!(
        alloc_histories[2],
        [Operation::Allocation, Operation::Reallocation, Operation::Deallocation]
    );
    let mutex_history = model
        .task_history()
        .histories()
        .iter()
        .find(|h| h.identity() == &ObjectIdentity::Address(ObjectId::new(99)))
        .unwrap();
    assert_eq!(
        mutex_history.events().iter().map(|e| e.event_id().get()).collect::<Vec<_>>(),
        [27, 26, 25, 24, 23]
    );

    let pair_history = model
        .task_history()
        .histories()
        .iter()
        .find(|h| h.identity() == &ObjectIdentity::Address(ObjectId::new(98)))
        .unwrap();
    assert_eq!(
        pair_history.events().iter().map(|e| e.event_id().get()).collect::<Vec<_>>(),
        [29, 28]
    );

    // Monotonic clock range covers timestamps through the maximum recorded timestamp (250).
    let all_times = model.capture().events().iter().filter_map(|ev| ev.instant()).collect::<Vec<_>>();
    let min_t = *all_times.iter().min().unwrap();
    let max_t = *all_times.iter().max().unwrap();
    assert!(max_t > min_t);
}

#[test]
fn thread_allocation_relationships_cover_single_paired_and_mixed_lifetimes() {
    let model = model_from_events(vec![
        // 1-record Allocation on thread 1.
        event(1, 1, 10, EventKind::Allocation, allocation(1, 0, 0x10, 8), &[101]),
        // 1-record Deallocation on thread 1.
        event(1, 2, 20, EventKind::Deallocation, allocation(2, 0, 0x20, 8), &[102]),
        // 1-record orphan Reallocation on thread 1 (self participant).
        event(1, 3, 30, EventKind::Reallocation, resize(3, 0x30, 0x38, 8, 16), &[103]),
        // 2-record paired Allocation (thread 1) + Deallocation (thread 2).
        event(1, 4, 40, EventKind::Allocation, allocation(4, 0, 0x40, 16), &[104]),
        event(2, 1, 50, EventKind::Deallocation, allocation(4, 0, 0x40, 16), &[105]),
        // 2-record non-paired Allocation (thread 1) + Reallocation (thread 2) BEFORE 3-record so scratch_facts is non-empty on 3-record entry.
        event(1, 5, 55, EventKind::Allocation, allocation(7, 0, 0x70, 16), &[106]),
        event(2, 2, 58, EventKind::Reallocation, resize(7, 0x70, 0x78, 16, 32), &[107]),
        // 3-record Allocation (thread 1) + Reallocation (thread 2) + Deallocation (thread 3) BEFORE second 2-record non-paired.
        event(1, 6, 60, EventKind::Allocation, allocation(6, 0, 0x60, 16), &[108]),
        event(2, 3, 70, EventKind::Reallocation, resize(6, 0x60, 0x68, 16, 32), &[109]),
        event(3, 1, 80, EventKind::Deallocation, allocation(6, 0, 0x68, 32), &[110]),
        // Second 2-record non-paired Allocation (thread 1) + Reallocation (thread 2).
        event(1, 7, 90, EventKind::Allocation, allocation(5, 0, 0x50, 16), &[106]),
        event(2, 4, 100, EventKind::Reallocation, resize(5, 0x50, 0x58, 16, 32), &[107]),
    ]);

    let t1 = model.threads().get(ThreadId::new(1)).unwrap();
    let t1_alloc = t1.operations().iter().find(|op| op.operation() == Operation::Allocation).unwrap();
    assert_eq!((t1_alloc.summary().events(), t1_alloc.summary().objects()), (5, 5));
    assert_eq!(t1_alloc.participants().len(), 2);
    let t1_to_t2 = t1_alloc.participants().iter().find(|p| p.thread_id().get() == 2).unwrap();
    assert_eq!((t1_to_t2.summary().objects(), t1_to_t2.summary().events()), (4, 4));
    assert_eq!(t1_to_t2.objects()[0].own_events(), 1);
    assert_eq!(t1_to_t2.objects()[0].related_events(), 1);
    assert_eq!(t1_to_t2.objects()[0].own_stacks()[0].events(), 1);
    assert_eq!(t1_to_t2.objects()[0].related_stacks()[0].events(), 1);

    let t1_dealloc = t1.operations().iter().find(|op| op.operation() == Operation::Deallocation).unwrap();
    assert_eq!((t1_dealloc.summary().events(), t1_dealloc.summary().objects()), (1, 1));
    assert!(t1_dealloc.participants().is_empty());

    let t1_resize = t1.operations().iter().find(|op| op.operation() == Operation::Reallocation).unwrap();
    assert_eq!((t1_resize.summary().events(), t1_resize.summary().objects()), (1, 1));
    assert_eq!(t1_resize.participants().len(), 1);
    let self_p = &t1_resize.participants()[0];
    assert!(self_p.is_self());
    assert_eq!((self_p.summary().objects(), self_p.summary().events()), (1, 1));
    assert_eq!((self_p.objects()[0].own_events(), self_p.objects()[0].related_events()), (1, 1));
    assert_eq!(self_p.objects()[0].own_stacks()[0].events(), 1);
    assert_eq!(self_p.objects()[0].related_stacks()[0].events(), 1);

    let t2 = model.threads().get(ThreadId::new(2)).unwrap();
    let t2_dealloc = t2.operations().iter().find(|op| op.operation() == Operation::Deallocation).unwrap();
    assert_eq!((t2_dealloc.summary().events(), t2_dealloc.summary().objects()), (1, 1));
    assert_eq!(t2_dealloc.participants().len(), 1);
    let t2_to_t1 = &t2_dealloc.participants()[0];
    assert_eq!(t2_to_t1.thread_id().get(), 1);
    assert_eq!((t2_to_t1.summary().objects(), t2_to_t1.summary().events()), (1, 1));
    assert_eq!((t2_to_t1.objects()[0].own_events(), t2_to_t1.objects()[0].related_events()), (1, 1));
    let t2_resize = t2.operations().iter().find(|op| op.operation() == Operation::Reallocation).unwrap();
    assert_eq!(t2_resize.participants().len(), 3);
    assert!(t2_resize.participants().iter().any(|p| p.is_self() && p.summary().objects() == 3));
    assert_eq!(t2_resize.summary().events(), 3);
}

#[test]
fn primitive_histories_threads_and_participants_are_sorted_deterministically() {
    let mut events = Vec::new();
    for object_id in (1_u64..=12).rev() {
        events.push(event(
            1,
            20 - object_id,
            object_id,
            EventKind::MutexAccess,
            EventPayload::Object(ObjectId::new(object_id)),
            &[],
        ));
        events.push(event(
            2,
            20 - object_id,
            object_id + 20,
            EventKind::MutexAccess,
            EventPayload::Object(ObjectId::new(object_id)),
            &[],
        ));
    }
    for thread_id in (1_u64..=12).rev() {
        events.push(event(
            thread_id,
            100,
            100 + thread_id,
            EventKind::MutexAccess,
            EventPayload::Object(ObjectId::new(100)),
            &[],
        ));
    }

    let model = model_from_events(events);

    let history_identities = model
        .task_history()
        .histories()
        .iter()
        .map(|h| h.identity().clone())
        .collect::<Vec<_>>();
    let mut expected_identities = (1_u64..=12)
        .map(|id| ObjectIdentity::Address(ObjectId::new(id)))
        .collect::<Vec<_>>();
    expected_identities.push(ObjectIdentity::Address(ObjectId::new(100)));
    assert_eq!(history_identities, expected_identities);

    let thread_ids = model.threads().threads().iter().map(|t| t.id().get()).collect::<Vec<_>>();
    assert_eq!(thread_ids, (1..=12).collect::<Vec<_>>());

    let t1_mutex = model
        .threads()
        .get(ThreadId::new(1))
        .unwrap()
        .operations()
        .iter()
        .find(|op| op.operation() == Operation::MutexAccess)
        .unwrap();
    let participant_ids = t1_mutex.participants().iter().map(|p| p.thread_id().get()).collect::<Vec<_>>();
    assert_eq!(participant_ids, (1..=12).collect::<Vec<_>>());

    let shared_objects = t1_mutex.participants()[1]
        .objects()
        .iter()
        .map(|obj| obj.identity().clone())
        .collect::<Vec<_>>();
    assert_eq!(shared_objects, expected_identities);
}
