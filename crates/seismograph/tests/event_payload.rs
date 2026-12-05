// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg(feature = "test-util")]

//! Typed event payloads retain their meaning through snapshot encoding.

use std::time::Duration;

use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind, Reallocation};
use seismograph::recorder::event::{
    Address, Event, EventClock, EventKind, EventPayload, EventSequence, EventTimestamp, Events, NumericEvent, ObjectId,
};
use seismograph::recorder::io::{BufferId, IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TypeDescriptorId};
use seismograph::recorder::thread::{ThreadId, ThreadLog};
use seismograph::recorder::{Policies, Policy};
use seismograph::snapshot::{
    DecodedSnapshot, EventBufferDisposition, SnapshotOptions, SourceId, SourceSnapshot, Symbol, decode, test_util,
};

#[test]
fn default_snapshot_uses_an_unspecified_clock() {
    let snapshot = DecodedSnapshot::new();
    assert_eq!(snapshot.events.clock, EventClock::Unspecified);
    test_util::encode(&snapshot).expect_err("an unspecified clock must not be encoded");
    assert_eq!(SnapshotOptions::new(), SnapshotOptions::default());
    assert_eq!(
        SnapshotOptions::new().event_buffers(EventBufferDisposition::Stop).event_buffers,
        EventBufferDisposition::Stop
    );
}

#[test]
fn typed_payloads_round_trip_without_explicit_variant_wrappers() {
    let allocation = Allocation::new(
        AllocationId::new(17),
        EventThreadId::new(19),
        HeapId::new(23),
        HeapKind::Thread,
        Address::new(0x1000),
    )
    .size(64)
    .alignment(8)
    .freed_after_heap_release(true);
    let resize = Reallocation::new(
        allocation.allocation_id,
        HeapId::new(29),
        HeapKind::Bump,
        allocation.address,
        Address::new(0x2000),
    )
    .old_size(allocation.size)
    .new_size(128)
    .alignment(allocation.alignment);
    let runtime = RuntimeEvent::new(RuntimeId::from_raw(1).unwrap())
        .type_id(TypeDescriptorId::from_raw(3).unwrap())
        .subject_id(31)
        .related_id(37)
        .value_0(41)
        .value_1(43);
    let io = IoEvent::new(
        IoOperationId::from_raw(1).unwrap(),
        IoResourceId::from_raw(2).unwrap(),
        IoResourceKind::File,
        IoOutcome::Pending,
    )
    .buffer_id(BufferId::from_raw(3).unwrap())
    .requested_bytes(47)
    .completed_bytes(0)
    .buffer_len(53)
    .buffer_span_count(2);
    let events = Events::new()
        .clock(EventClock::CURRENT)
        .total_events(8)
        .lost_events(2)
        .recording(Policies::new().general_events(Policy::enabled()))
        .threads(vec![ThreadLog::new(ThreadId::new(1)).total_events(8).lost_events(2).name("worker")])
        .events(vec![
            event(1, EventKind::MutexAccess, ObjectId::new(19)),
            event(2, EventKind::ChannelHighWatermark, NumericEvent::new(ObjectId::new(23)).value(37)),
            event(3, EventKind::Allocation, allocation),
            event(4, EventKind::Reallocation, resize),
            event(5, EventKind::RuntimeCreated, runtime),
            event(6, EventKind::IoReadStarted, io),
        ]);
    let snapshot = DecodedSnapshot::new()
        .capture_duration(Duration::from_nanos(123))
        .events(events)
        .sources(vec![SourceSnapshot::new(SourceId::new(1), "custom", 1).data([1, 2])])
        .symbols(vec![
            Symbol::new(Address::new(0x1000))
                .name("app::run")
                .filename("src/main.rs")
                .line(12)
                .column(4),
        ]);
    let encoded = test_util::encode(&snapshot).unwrap();
    let decoded = decode(encoded.as_bytes()).unwrap();

    assert_eq!(decoded, snapshot);
    assert_eq!(decoded.capture_duration, Duration::from_nanos(123));
    assert_eq!(decoded.sources.len(), 1);
    assert_eq!(decoded.sources[0].id, SourceId::new(1));
    assert_eq!(decoded.sources[0].name, "custom");
    assert_eq!(decoded.sources[0].data, [1, 2]);
    assert_eq!(decoded.symbols.len(), 1);
    assert_eq!(decoded.symbols[0].address, Address::new(0x1000));
    assert_eq!(decoded.symbols[0].name.as_deref(), Some("app::run"));
    assert_eq!(decoded.symbols[0].filename.as_deref(), Some("src/main.rs"));
    assert_eq!(decoded.symbols[0].line, Some(12));
    assert_eq!(decoded.symbols[0].column, Some(4));
    assert_eq!(
        (
            decoded.events.threads[0].thread_id,
            decoded.events.threads[0].total_events,
            decoded.events.threads[0].lost_events,
            decoded.events.threads[0].name.as_str(),
        ),
        (ThreadId::new(1), 8, 2, "worker")
    );
    let events = &decoded.events.events;
    assert_eq!(events[0].timestamp, EventTimestamp::from_ticks(1));
    assert!(matches!(events[0].payload, EventPayload::Object(id) if id == ObjectId::new(19)));
    assert!(matches!(events[1].payload, EventPayload::Numeric(value) if value.object_id == ObjectId::new(23) && value.value == 37));
    assert_eq!(events[2].allocation(), Some(allocation));
    assert_eq!(events[3].reallocation(), Some(resize));
    assert_eq!(events[4].runtime(), Some(runtime));
    assert_eq!(events[5].io(), Some(io));
}

fn event(sequence: u64, kind: EventKind, payload: impl Into<EventPayload>) -> Event {
    Event::new(ThreadId::new(1), EventSequence::new(sequence), kind, payload).timestamp(EventTimestamp::from_ticks(sequence))
}
