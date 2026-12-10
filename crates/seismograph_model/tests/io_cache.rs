// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public I/O and cache domain contracts.

#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

use std::time::Duration;

mod common;
mod snapshots;

use common::{model_from_events, snapshot_from_events};
use seismograph::recorder::event::{
    Address, Event, EventClock, EventKind, EventPayload, EventSequence, EventTimestamp, NumericEvent, ObjectId,
};
use seismograph::recorder::io::{BufferId, IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
use seismograph::recorder::thread::ThreadId;
use seismograph_model::cache::{ExactRatio, Outcome, TierKey, TierRole};
use seismograph_model::io::OperationKind;
use seismograph_model::{Label, Model};

fn io_event(kind: EventKind, operation: u64, resource: u64, timestamp: u64, bytes: u64) -> Event {
    Event::new(
        ThreadId::new(u64::MAX),
        EventSequence::new(operation),
        kind,
        EventPayload::Io(
            IoEvent::new(
                IoOperationId::from_raw(operation).unwrap(),
                IoResourceId::from_raw(resource).unwrap(),
                IoResourceKind::File,
                IoOutcome::Pending,
            )
            .buffer_id(BufferId::from_raw(u64::MAX).unwrap())
            .requested_bytes(bytes)
            .completed_bytes(bytes)
            .buffer_len(u64::MAX)
            .buffer_span_count(u32::MAX),
        ),
    )
    .timestamp(EventTimestamp::from_ticks(timestamp))
    .call_stack(vec![Address::new(operation)])
}

fn io_payload(event: &mut Event) -> Option<&mut IoEvent> {
    match &mut event.payload {
        EventPayload::Io(payload) => Some(payload),
        _ => None,
    }
}

fn cache_event(tier: u64, fallback: Option<u64>, kind: EventKind) -> Event {
    Event::new(
        ThreadId::new(7),
        EventSequence::new(tier),
        kind,
        fallback.map_or_else(
            || EventPayload::Object(ObjectId::new(tier)),
            |value| EventPayload::Numeric(NumericEvent::new(ObjectId::new(tier)).value(value)),
        ),
    )
    .timestamp(EventTimestamp::from_ticks(tier))
    .call_stack(vec![Address::new(tier)])
}

#[test]
fn cache_and_io_labels_cover_every_supported_result() {
    assert_eq!([TierRole::Primary.label(), TierRole::Fallback.label()], ["primary", "fallback"]);
    assert_eq!([OperationKind::Read.label(), OperationKind::Write.label()], ["Read", "Write"]);
    let outcomes = [
        Outcome::Hit,
        Outcome::Miss,
        Outcome::Expired,
        Outcome::GetError,
        Outcome::Inserted,
        Outcome::InsertRejected,
        Outcome::InsertError,
        Outcome::Invalidated,
        Outcome::InvalidateError,
        Outcome::Cleared,
        Outcome::ClearError,
        Outcome::RefreshHit,
        Outcome::RefreshMiss,
        Outcome::RefreshError,
        Outcome::Evicted,
        Outcome::ComputeSucceeded,
        Outcome::ComputeFailed,
        Outcome::ComputeReturnedNone,
        Outcome::PromotionAccepted,
        Outcome::PromotionRejected,
        Outcome::PromotionFailed,
        Outcome::RefreshSuppressed,
    ];
    for outcome in outcomes {
        assert_eq!(outcome.label(), outcome.event_kind().label().unwrap());
    }
}

fn io_with_repeated_and_reassigned_operations() -> Model {
    use EventKind::{IoReadFinished as RF, IoReadStarted as RS, IoWriteFinished as WF, IoWriteStarted as WS};

    let mut events = vec![
        io_event(RS, u64::MAX, 1, u64::MAX, u64::MAX - 3),
        io_event(RF, u64::MAX, 2, 0, u64::MAX - 3),
        io_event(WS, u64::MAX, u64::MAX, 10, 2),
        io_event(WF, u64::MAX, u64::MAX, 5, 2),
        io_event(RF, 2, 1, u64::MAX, 1),
        io_event(RS, 3, 1, 0, 1),
        io_event(RS, 4, 1, 3, 1),
        io_event(RS, 4, 1, 7, 1),
        io_event(RF, 4, 1, 11, 1),
        io_event(RF, 4, 1, 13, 1),
        io_event(WF, 5, 1, u64::MAX, 1),
        io_event(WS, 5, 1, 0, 1),
    ];
    let final_payload = io_payload(&mut events[3]).unwrap();
    final_payload.buffer_id = None;
    final_payload.resource_kind = IoResourceKind::NamedPipe;
    final_payload.outcome = IoOutcome::Canceled;
    events[3].thread_id = ThreadId::new(8);
    events[3].call_stack.clear();
    io_payload(&mut events[1]).unwrap().outcome = IoOutcome::Error;
    io_payload(&mut events[4]).unwrap().outcome = IoOutcome::Error;
    let total = u64::try_from(events.len()).unwrap();
    let mut snapshot = snapshot_from_events(events);
    snapshot.events.clock = EventClock::ProcessMonotonic;
    snapshot.events.total_events = total;
    Model::from_snapshot(snapshot).unwrap()
}

#[test]
fn io_pairs_source_order_boundaries_and_owns_operations_under_final_resources() {
    let model = io_with_repeated_and_reassigned_operations();
    snapshots::assert_debug_snapshot!(
        "io_domain",
        (
            model.io().summary(),
            model
                .io()
                .resources()
                .iter()
                .map(|resource| (
                    resource.id().get(),
                    resource.kind(),
                    resource.summary(),
                    resource
                        .operations()
                        .iter()
                        .map(|operation| (
                            operation.id().get(),
                            operation.kind(),
                            operation.resource_id().get(),
                            operation.outcome(),
                            operation.buffer_id().map(BufferId::get),
                            operation.started_at().map(EventTimestamp::ticks),
                            operation.finished_at().map(EventTimestamp::ticks),
                            operation.events().len(),
                            operation.duration(),
                        ))
                        .collect::<Vec<_>>(),
                ))
                .collect::<Vec<_>>(),
        )
    );
    assert_eq!(model.capture().events().len(), 12);
    assert_eq!(
        (
            model.io().resources().len(),
            model.io().summary().operations(),
            model.io().summary().events(),
            model.io().summary().reads(),
            model.io().summary().writes(),
            model.io().summary().requested_bytes(),
            model.io().summary().completed_bytes(),
            model.io().summary().errors(),
            model.io().summary().failures(),
        ),
        (3, 5, 12, 4, 2, u64::MAX, u64::MAX, 3, 2)
    );
    let operation = model.io().operation(IoOperationId::from_raw(u64::MAX).unwrap()).unwrap();
    assert_eq!(operation.kind(), &OperationKind::Write);
    assert_eq!(operation.resource_id(), IoResourceId::from_raw(u64::MAX).unwrap());
    assert_eq!(operation.resource_kind(), IoResourceKind::NamedPipe);
    assert_eq!(operation.buffer_id(), None);
    assert_eq!(operation.requested_bytes(), 2);
    assert_eq!(operation.completed_bytes(), 2);
    assert_eq!(operation.buffer_len(), u64::MAX);
    assert_eq!(operation.buffer_span_count(), u32::MAX);
    assert_eq!(operation.started_at(), Some(EventTimestamp::from_ticks(10)));
    assert_eq!(operation.finished_at(), Some(EventTimestamp::from_ticks(5)));
    assert_eq!(operation.duration(), Some(Duration::ZERO));
    let owner = model.io().get(IoResourceId::from_raw(u64::MAX).unwrap()).unwrap();
    assert!(std::ptr::eq(operation, &raw const owner.operations()[0]));
    assert_eq!(
        model.io().operations().map(|operation| operation.id().get()).collect::<Vec<_>>(),
        [2, 3, 4, 5, u64::MAX]
    );

    let finish_only = model.io().operation(IoOperationId::from_raw(2).unwrap()).unwrap();
    let start_only = model.io().operation(IoOperationId::from_raw(3).unwrap()).unwrap();
    let repeated = model.io().operation(IoOperationId::from_raw(4).unwrap()).unwrap();
    assert_eq!(repeated.started_at(), Some(EventTimestamp::from_ticks(7)));
    assert_eq!(repeated.finished_at(), Some(EventTimestamp::from_ticks(13)));
    assert_eq!(finish_only.duration(), None);
    assert_eq!(start_only.duration(), None);
    assert_eq!(finish_only.timestamp(), EventTimestamp::from_ticks(u64::MAX));
    assert_eq!(start_only.timestamp(), EventTimestamp::from_ticks(0));
    assert!(start_only.call_site().stack_id().is_some());
    assert!(start_only.last_failure_event_id().is_none());
    assert_eq!(repeated.duration(), Some(Duration::from_nanos(6)));
    assert_eq!(repeated.events().summary().retained, 4);
    assert_eq!(repeated.events().summary().selected, 4);
    assert!(model.io().operation(IoOperationId::from_raw(99).unwrap()).is_none());
    assert!(model.io().get(IoResourceId::from_raw(99).unwrap()).is_none());
}

#[test]
fn io_reassignment_keeps_the_failed_finish_on_its_original_resource() {
    let model = io_with_repeated_and_reassigned_operations();
    let operation = model.io().operation(IoOperationId::from_raw(u64::MAX).unwrap()).unwrap();
    let owner = model.io().get(operation.resource_id()).unwrap();
    let last = owner.events().get(&operation.last_event_id()).unwrap();
    assert_eq!(
        (last.kind(), operation.thread_id(), operation.call_site().stack_id()),
        (EventKind::IoWriteFinished, ThreadId::new(8), None)
    );
    let failed = operation.last_failure_event_id().unwrap();
    assert_eq!(operation.events().get(&failed).unwrap().kind(), EventKind::IoReadFinished);
    assert_eq!(
        model.io().get(IoResourceId::from_raw(2).unwrap()).unwrap().last_failure_event_id(),
        Some(failed)
    );
    assert!(owner.last_failure_event_id().is_none());
}

#[test]
fn io_last_failure_uses_chronology_instead_of_source_order() {
    let location = seismograph::Location::new("src/io.rs", 25, 4);
    let mut newer = io_event(EventKind::IoReadFinished, 1, 1, 100, 1);
    io_payload(&mut newer).unwrap().outcome = IoOutcome::Error;
    let mut older = io_event(EventKind::IoWriteFinished, 1, 1, 50, 1).location(location.clone());
    older.sequence = EventSequence::new(2);
    io_payload(&mut older).unwrap().outcome = IoOutcome::Error;
    let model = model_from_events(vec![newer, older]);
    assert_eq!(
        model
            .io()
            .operation(IoOperationId::from_raw(1).unwrap())
            .unwrap()
            .call_site()
            .location(),
        Some(&location)
    );
    let resource = model.io().get(IoResourceId::from_raw(1).unwrap()).unwrap();

    let failure = resource.last_failure_event_id().unwrap();

    assert_eq!(failure.get(), 0);
    assert_eq!(
        resource.events().get(&failure).unwrap().timestamp(),
        EventTimestamp::from_ticks(100)
    );
    assert_eq!(
        model
            .io()
            .operation(IoOperationId::from_raw(1).unwrap())
            .unwrap()
            .last_failure_event_id(),
        Some(failure)
    );
}

#[test]
fn io_duration_requires_a_known_clock() {
    let model = model_from_events(vec![
        io_event(EventKind::IoReadStarted, 1, 1, 10, 1),
        io_event(EventKind::IoReadFinished, 1, 1, 20, 1),
    ]);
    let operation = model.io().operation(IoOperationId::from_raw(1).unwrap()).unwrap();
    assert_eq!(operation.duration(), None);
}

fn cache_with_all_outcomes() -> Model {
    let mut events = [
        EventKind::CacheHit,
        EventKind::CacheMiss,
        EventKind::CacheExpired,
        EventKind::CacheGetError,
        EventKind::CacheInserted,
        EventKind::CacheInsertRejected,
        EventKind::CacheInsertError,
        EventKind::CacheInvalidated,
        EventKind::CacheInvalidateError,
        EventKind::CacheCleared,
        EventKind::CacheClearError,
        EventKind::CacheRefreshHit,
        EventKind::CacheRefreshMiss,
        EventKind::CacheRefreshError,
        EventKind::CacheEvicted,
        EventKind::CacheComputeSucceeded,
        EventKind::CacheComputeFailed,
        EventKind::CacheComputeReturnedNone,
        EventKind::CachePromotionAccepted,
        EventKind::CachePromotionRejected,
        EventKind::CachePromotionFailed,
        EventKind::CacheRefreshSuppressed,
    ]
    .map(|kind| cache_event(u64::MAX, None, kind))
    .to_vec();
    let mut fallback = cache_event(u64::MAX, Some(2), EventKind::CacheRefreshHit);
    fallback.thread_id = ThreadId::new(9);
    fallback.call_stack.clear();
    events.extend([
        cache_event(u64::MAX, Some(0), EventKind::CacheHit),
        fallback,
        cache_event(1, None, EventKind::CacheInserted),
        cache_event(u64::MAX - 1, Some(u64::MAX), EventKind::CacheMiss),
    ]);
    model_from_events(events)
}

#[test]
fn cache_keeps_composite_tiers_exact_counts_nonlookups_and_direct_children() {
    let model = cache_with_all_outcomes();
    snapshots::assert_debug_snapshot!(
        "cache_domain",
        (
            model.cache().summary(),
            model
                .cache()
                .tiers()
                .iter()
                .map(|tier| (
                    tier.key(),
                    tier.summary(),
                    tier.outcomes()
                        .iter()
                        .map(|outcome| (outcome.outcome(), outcome.events()))
                        .collect::<Vec<_>>(),
                ))
                .collect::<Vec<_>>(),
        )
    );
    assert_eq!(model.cache().tiers().len(), 4);
    let hit_ratio = model.cache().summary().hit_ratio().unwrap();
    assert_eq!((hit_ratio.numerator(), hit_ratio.denominator()), (4, 16));
    assert_eq!(model.cache().summary().miss_ratio(), ExactRatio::new(5, 16));
    assert_eq!(model.cache().summary().error_ratio(), ExactRatio::new(7, 16));
    let primary = model
        .cache()
        .get(&TierKey::new(ObjectId::new(u64::MAX), TierRole::Primary))
        .unwrap();
    assert_eq!(
        (
            primary.summary().events(),
            primary.summary().hits(),
            primary.summary().misses(),
            primary.summary().errors(),
            primary.summary().lookups(),
            primary.summary().non_lookup_events(),
        ),
        (23, 3, 4, 7, 14, 9)
    );
    assert_eq!(primary.summary().hit_ratio().unwrap(), ExactRatio::new(3, 14).unwrap());
    assert_eq!(primary.summary().miss_ratio(), ExactRatio::new(4, 14));
    assert_eq!(primary.summary().error_ratio(), ExactRatio::new(7, 14));
    assert_eq!(primary.operations().len(), 23);
    assert_eq!(primary.outcomes().len(), 22);
    assert_eq!(
        primary
            .outcomes()
            .iter()
            .find(|outcome| outcome.outcome() == &Outcome::Hit)
            .unwrap()
            .events(),
        2
    );
    assert_eq!(Outcome::Hit.event_kind(), EventKind::CacheHit);

    let fallback = model
        .cache()
        .get(&TierKey::new(ObjectId::new(u64::MAX), TierRole::Fallback))
        .unwrap();
    assert_eq!((fallback.summary().events(), fallback.summary().hits()), (1, 1));
    let non_lookup = model.cache().get(&TierKey::new(ObjectId::new(1), TierRole::Primary)).unwrap();
    assert_eq!((non_lookup.summary().lookups(), non_lookup.summary().non_lookup_events()), (0, 1));
    assert_eq!(non_lookup.summary().hit_ratio(), None);

    let wide = ExactRatio::new(u64::MAX - 1, u64::MAX).unwrap();
    assert!(wide.is_at_least_percent(99));
    assert_eq!(wide.percent(), 99);
    let half = ExactRatio::new(1, 2).unwrap();
    assert!(half.is_at_least_percent(50));
    assert!(!half.is_at_least_percent(51));
    assert_eq!(half.percent(), 50);
    assert!(!ExactRatio::new(1, 101).unwrap().is_at_least_percent(1));
    assert_eq!(ExactRatio::new(u64::MAX, 1).unwrap().percent(), u64::MAX);
    assert_eq!(ExactRatio::new(0, 0), None);
}

#[test]
fn cache_outcomes_point_back_to_the_recorded_kind_thread_and_stack() {
    let model = cache_with_all_outcomes();
    for tier in model.cache().tiers() {
        for operation in tier.operations() {
            let event = model.capture().events().get(&operation.event_id()).unwrap();
            assert_eq!(operation.outcome().event_kind(), event.kind());
            assert_eq!(operation.thread_id(), event.thread_id());
            assert_eq!(operation.call_site().stack_id(), event.call_site().stack_id());
        }
    }
}

#[test]
fn io_and_cache_reject_retained_events_without_the_required_payload() {
    for (event, expected) in [
        (
            cache_event(1, None, EventKind::IoReadFinished),
            "retained I/O event does not contain an I/O payload",
        ),
        (
            io_event(EventKind::CacheHit, 1, 1, 1, 1),
            "retained cache event does not contain an object or numeric payload",
        ),
    ] {
        let error = Model::from_snapshot(snapshot_from_events(vec![event])).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
}

#[test]
fn cache_global_ratios_require_lookup_outcomes() {
    let model = model_from_events(vec![cache_event(1, None, EventKind::CacheInserted)]);

    assert_eq!(model.cache().summary().hit_ratio(), None);
    assert_eq!(model.cache().summary().miss_ratio(), None);
    assert_eq!(model.cache().summary().error_ratio(), None);
}

#[test]
fn io_resources_operations_and_cache_tiers_are_sorted_deterministically() {
    let mut events = (1_u64..=12)
        .rev()
        .map(|resource| io_event(EventKind::IoReadFinished, resource, resource, resource, resource))
        .collect::<Vec<_>>();
    events.extend(
        (101_u64..=112)
            .rev()
            .map(|operation| io_event(EventKind::IoReadFinished, operation, 1, operation, operation)),
    );
    events.extend((1_u64..=12).rev().map(|id| cache_event(id, None, EventKind::CacheHit)));

    let model = model_from_events(events);

    let resource_ids = model.io().resources().iter().map(|r| r.id().get()).collect::<Vec<_>>();
    assert_eq!(resource_ids, (1..=12).collect::<Vec<_>>());

    let operation_ids = model.io().resources()[0]
        .operations()
        .iter()
        .map(|op| op.id().get())
        .collect::<Vec<_>>();
    let mut expected_ops = vec![1];
    expected_ops.extend(101..=112);
    assert_eq!(operation_ids, expected_ops);

    let tier_keys = model.cache().tiers().iter().map(|t| t.key().clone()).collect::<Vec<_>>();
    let expected_tiers = (1_u64..=12)
        .map(|id| TierKey::new(ObjectId::new(id), TierRole::Primary))
        .collect::<Vec<_>>();
    assert_eq!(tier_keys, expected_tiers);
}
