// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg(test)]

use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind, Reallocation};
use seismograph::recorder::event::{
    Address, Event, EventClock, EventKind, EventPayload, EventSequence, EventTimestamp, Events, NumericEvent, ObjectId,
};
use seismograph::recorder::io::{BufferId, IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, WorkerId};
use seismograph::recorder::thread::{ThreadId, ThreadLog};
use seismograph::recorder::{EventSampling, Policies, Policy};
use seismograph::snapshot::{DecodedSnapshot, SourceId, SourceSnapshot, Symbol};

fn payloads() -> [(EventKind, EventPayload); 8] {
    [
        (EventKind::MutexAccess, EventPayload::Object(ObjectId::new(u64::MAX))),
        (
            EventKind::CacheHit,
            EventPayload::Numeric(NumericEvent {
                object_id: ObjectId::new(0),
                value: u64::MAX,
            }),
        ),
        (
            EventKind::Deallocation,
            EventPayload::Allocation(Allocation {
                allocation_id: AllocationId::new(11),
                event_thread_id: EventThreadId::new(12),
                heap_id: HeapId::new(13),
                heap_kind: HeapKind::Bump,
                freed_after_heap_release: true,
                address: Address::new(u64::MAX),
                size: u64::MAX - 1,
                alignment: 16,
            }),
        ),
        (
            EventKind::Reallocation,
            EventPayload::Reallocation(Reallocation {
                allocation_id: AllocationId::new(21),
                heap_id: HeapId::new(22),
                heap_kind: HeapKind::Thread,
                old_address: Address::new(23),
                new_address: Address::new(24),
                old_size: 25,
                new_size: 26,
                alignment: 32,
            }),
        ),
        (
            EventKind::TaskSpawned,
            EventPayload::Runtime(RuntimeEvent {
                runtime_id: RuntimeId::from_raw(31).unwrap(),
                worker_id: WorkerId::from_raw(32),
                type_id: None,
                subject_id: 33,
                related_id: 34,
                value_0: 35,
                value_1: u64::MAX,
            }),
        ),
        (
            EventKind::TaskReady,
            EventPayload::Runtime(RuntimeEvent {
                runtime_id: RuntimeId::from_raw(31).unwrap(),
                worker_id: None,
                type_id: None,
                subject_id: 33,
                related_id: 0,
                value_0: 0,
                value_1: 0,
            }),
        ),
        (
            EventKind::IoReadFinished,
            EventPayload::Io(IoEvent {
                operation_id: IoOperationId::from_raw(41).unwrap(),
                resource_id: IoResourceId::from_raw(42).unwrap(),
                buffer_id: BufferId::from_raw(43),
                requested_bytes: 44,
                completed_bytes: 45,
                buffer_len: 46,
                buffer_span_count: u32::MAX,
                resource_kind: IoResourceKind::TcpStream,
                outcome: IoOutcome::EndOfStream,
            }),
        ),
        (
            EventKind::IoWriteStarted,
            EventPayload::Io(IoEvent {
                operation_id: IoOperationId::from_raw(51).unwrap(),
                resource_id: IoResourceId::from_raw(52).unwrap(),
                buffer_id: None,
                requested_bytes: 0,
                completed_bytes: 0,
                buffer_len: 0,
                buffer_span_count: 0,
                resource_kind: IoResourceKind::File,
                outcome: IoOutcome::Pending,
            }),
        ),
    ]
}

pub(super) fn snapshot() -> DecodedSnapshot {
    let events = payloads()
        .into_iter()
        .enumerate()
        .map(|(index, (kind, payload))| Event {
            thread_id: ThreadId::new(7),
            sequence: EventSequence::new(u64::try_from(index).unwrap() + 1),
            timestamp: EventTimestamp::from_ticks(u64::MAX - u64::try_from(index).unwrap()),
            kind,
            payload,
            call_stack: if index == 0 {
                vec![Address::new(u64::MAX), Address::new(101), Address::new(u64::MAX)]
            } else {
                Vec::new()
            },
        })
        .collect();
    DecodedSnapshot {
        capture_duration_nanos: u64::MAX,
        events: Events {
            clock: EventClock::ProcessMonotonic,
            total_events: 13,
            lost_events: 5,
            recording: Policies {
                allocations: Policy {
                    enabled: true,
                    capture_backtraces: true,
                    event_sampling: EventSampling::one_in(7).unwrap(),
                },
                general_events: Policy {
                    enabled: true,
                    capture_backtraces: false,
                    event_sampling: EventSampling::one_in(3).unwrap(),
                },
                ..Policies::default()
            },
            threads: vec![ThreadLog {
                thread_id: ThreadId::new(7),
                total_events: 13,
                lost_events: 5,
                name: "worker".into(),
            }],
            events,
        },
        symbols: vec![
            Symbol {
                address: Address::new(101),
                name: None,
                filename: Some(String::new()),
                line: None,
                column: None,
            },
            Symbol {
                address: Address::new(u64::MAX),
                name: Some("example::read".into()),
                filename: None,
                line: Some(0),
                column: Some(u32::MAX),
            },
        ],
        sources: vec![SourceSnapshot {
            id: SourceId::new(u64::MAX),
            name: "unknown_source".into(),
            schema_version: u16::MAX,
            data: vec![0, 255, 1],
        }],
    }
}

pub(super) fn model() -> seismograph_model::Model {
    seismograph_model::Model::from_snapshot(snapshot()).unwrap()
}
