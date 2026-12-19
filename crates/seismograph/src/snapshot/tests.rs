// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::slice;

use super::*;
use crate::Location;
use crate::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind, Reallocation};
use crate::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, NumericEvent, ObjectId};
use crate::recorder::io::{BufferId, IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
use crate::recorder::runtime::{RuntimeEvent, RuntimeId};
use crate::recorder::thread::{ThreadId, ThreadLog};
use crate::recorder::{MAX_STACK_FRAMES, Policies, Policy};

fn object_event(sequence: u64, object_id: u64, stack: &[u64]) -> Event {
    Event {
        thread_id: ThreadId::new(1),
        sequence: EventSequence::new(sequence),
        timestamp: EventTimestamp::from_ticks(sequence),
        kind: EventKind::MutexAccess,
        payload: EventPayload::Object(ObjectId::new(object_id)),
        call_stack: stack.iter().copied().map(Address::new).collect(),
        location: None,
    }
}

#[test]
fn postcard_round_trip_preserves_all_sections_and_payload_shapes() {
    let allocation = Allocation {
        allocation_id: AllocationId::new(3),
        event_thread_id: EventThreadId::new(4),
        heap_id: HeapId::new(5),
        heap_kind: HeapKind::Bump,
        freed_after_heap_release: true,
        address: Address::new(6),
        size: 7,
        alignment: 8,
    };
    let events = vec![
        object_event(1, 11, &[101, 102]),
        Event {
            sequence: EventSequence::new(2),
            timestamp: EventTimestamp::from_ticks(2),
            kind: EventKind::ChannelHighWatermark,
            payload: EventPayload::Numeric(NumericEvent {
                object_id: ObjectId::new(12),
                value: 13,
            }),
            call_stack: vec![Address::new(101), Address::new(102)],
            ..object_event(2, 12, &[])
        },
        Event {
            sequence: EventSequence::new(3),
            timestamp: EventTimestamp::from_ticks(3),
            kind: EventKind::Allocation,
            payload: EventPayload::Allocation(allocation),
            call_stack: vec![Address::new(103)],
            ..object_event(3, 13, &[])
        },
        Event {
            sequence: EventSequence::new(4),
            timestamp: EventTimestamp::from_ticks(4),
            kind: EventKind::Reallocation,
            payload: EventPayload::Reallocation(Reallocation::from_allocation(allocation, Address::new(9)).new_size(10)),
            call_stack: Vec::new(),
            ..object_event(4, 14, &[])
        },
        Event {
            sequence: EventSequence::new(5),
            timestamp: EventTimestamp::from_ticks(5),
            kind: EventKind::TaskSpawned,
            payload: EventPayload::Runtime(RuntimeEvent {
                runtime_id: RuntimeId::from_raw(15).unwrap(),
                subject_id: 17,
                related_id: 18,
                value_0: 19,
                value_1: 20,
            }),
            call_stack: Vec::new(),
            location: Some(Location::new("src\\task.rs", 42, 7)),
            ..object_event(5, 15, &[])
        },
        Event {
            sequence: EventSequence::new(6),
            timestamp: EventTimestamp::from_ticks(6),
            kind: EventKind::IoReadFinished,
            payload: EventPayload::Io(IoEvent {
                operation_id: IoOperationId::from_raw(21).unwrap(),
                resource_id: IoResourceId::from_raw(22).unwrap(),
                buffer_id: Some(BufferId::from_raw(23).unwrap()),
                requested_bytes: 24,
                completed_bytes: 25,
                buffer_len: 26,
                buffer_span_count: 27,
                resource_kind: IoResourceKind::File,
                outcome: IoOutcome::Success,
            }),
            call_stack: Vec::new(),
            ..object_event(6, 16, &[])
        },
    ];
    let decoded = DecodedSnapshot {
        capture_duration: Duration::from_nanos(29),
        events: Events {
            clock: EventClock::CURRENT,
            total_events: 31,
            lost_events: 2,
            recording: Policies::new()
                .allocations(Policy::enabled().capture_backtraces(true))
                .general_events(Policy::enabled()),
            threads: vec![ThreadLog::new(ThreadId::new(1)).total_events(31).lost_events(2).name("worker")],
            events,
        },
        sources: vec![SourceSnapshot::new(SourceId::new(32), "source", 1).data([33, 34, 35])],
        symbols: vec![
            Symbol::new(Address::new(101))
                .name("application::first")
                .filename("src\\main.rs")
                .line(36)
                .column(37),
            Symbol::new(Address::new(102)),
            Symbol::new(Address::new(103)).name(String::new()).filename(String::new()),
        ],
    };

    let encoded = encode_snapshot(&decoded).unwrap();

    assert_eq!(decode(encoded.as_bytes()).unwrap(), decoded);
    assert_eq!(&encoded.as_bytes()[..8], &MAGIC);
    assert_eq!(&encoded.as_bytes()[8..10], &FORMAT_VERSION.to_le_bytes());
}

#[test]
fn snapshot_debug_reports_encoded_size() {
    let encoded = encode_snapshot(&DecodedSnapshot {
        events: Events {
            clock: EventClock::CURRENT,
            ..Events::default()
        },
        ..DecodedSnapshot::default()
    })
    .unwrap();

    assert_eq!(
        format!("{encoded:?}"),
        format!("Snapshot {{ bytes: {}, .. }}", encoded.as_bytes().len())
    );
}

#[test]
fn locations_remain_deduplicated_in_the_postcard_dto() {
    let caller = std::panic::Location::caller();
    let static_loc = Location::from(caller);
    let owned_same = Location::new(caller.file(), caller.line(), caller.column());
    let other = Location::new("src/work.rs", 42, 7);
    let snapshot = DecodedSnapshot {
        events: Events {
            clock: EventClock::CURRENT,
            events: vec![
                object_event(1, 1, &[]).location(static_loc.clone()),
                object_event(2, 2, &[]).location(static_loc),
                object_event(3, 3, &[]).location(owned_same),
                object_event(4, 4, &[]),
                object_event(5, 5, &[]).location(other),
            ],
            ..Events::default()
        },
        ..DecodedSnapshot::default()
    };

    let wire = wire::from_snapshot(&snapshot).unwrap();

    assert_eq!(wire.location_count(), 2);
    assert_eq!(wire.event_location_ids(), [1, 1, 1, 0, 2]);

    let decoded = decode(encode_snapshot(&snapshot).unwrap().as_bytes()).unwrap();
    let reencoded = wire::from_snapshot(&decoded).unwrap();
    assert_eq!(reencoded.location_count(), 2);
    assert_eq!(reencoded.event_location_ids(), [1, 1, 1, 0, 2]);
}

#[test]
fn stack_frames_remain_deduplicated_in_the_postcard_dto() {
    let stack = [17, 23, 31];
    let snapshot = DecodedSnapshot {
        events: Events {
            clock: EventClock::CURRENT,
            events: vec![object_event(1, 1, &stack), object_event(2, 2, &stack), object_event(3, 3, &[])],
            ..Events::default()
        },
        ..DecodedSnapshot::default()
    };

    let wire = wire::from_snapshot(&snapshot).unwrap();

    assert_eq!(wire.stack_count(), 1);
    assert_eq!(wire.event_stack_ids(), [1, 1, 0]);
    assert_eq!(decode(encode_snapshot(&snapshot).unwrap().as_bytes()).unwrap(), snapshot);
}

#[test]
fn encoder_rejects_invalid_semantic_models() {
    let mut invalid = DecodedSnapshot::default();
    invalid.events.clock = EventClock::Unspecified;
    encode_snapshot(&invalid).unwrap_err();

    invalid.events.clock = EventClock::CURRENT;
    invalid.events.events.push(Event {
        kind: EventKind::MutexAccess,
        payload: EventPayload::Numeric(NumericEvent {
            object_id: ObjectId::new(1),
            value: 2,
        }),
        ..object_event(1, 1, &[])
    });
    encode_snapshot(&invalid).unwrap_err();

    invalid.events.events[0] = object_event(1, 1, &[2; MAX_STACK_FRAMES + 1]);
    encode_snapshot(&invalid).unwrap_err();

    invalid.events.events.clear();
    invalid.sources = vec![
        SourceSnapshot::new(SourceId::new(1), "first", 1),
        SourceSnapshot::new(SourceId::new(1), "second", 1),
    ];
    encode_snapshot(&invalid).unwrap_err();

    invalid.sources.clear();
    for symbols in [
        vec![Symbol::new(Address::new(0))],
        vec![Symbol::new(Address::new(1)), Symbol::new(Address::new(1))],
        vec![Symbol::new(Address::new(2)), Symbol::new(Address::new(1))],
    ] {
        invalid.symbols = symbols;
        encode_snapshot(&invalid).unwrap_err();
    }
}

#[test]
fn decoder_rejects_bad_envelopes_truncation_and_trailing_bytes() {
    let valid = encode_snapshot(&DecodedSnapshot {
        events: Events {
            clock: EventClock::CURRENT,
            ..Events::default()
        },
        ..DecodedSnapshot::default()
    })
    .unwrap()
    .into_bytes();

    if cfg!(miri) {
        for length in [0, 1, 4, 8, HEADER_LEN.saturating_sub(1), valid.len() / 2, valid.len() - 1] {
            if length < valid.len() {
                decode(&valid[..length]).unwrap_err();
            }
        }
    } else {
        for length in 0..valid.len() {
            decode(&valid[..length]).unwrap_err();
        }
    }

    for (offset, value) in [(0, 0), (8, 0), (9, 1), (10, 1), (11, 1)] {
        let mut invalid = valid.clone();
        invalid[offset] = value;
        decode(&invalid).unwrap_err();
    }
    let mut trailing = valid.clone();
    trailing.push(0);
    decode(&trailing).unwrap_err();

    let mut invalid_body = valid;
    invalid_body[HEADER_LEN] = 0xff;
    decode(&invalid_body).unwrap_err();
}

#[test]
fn decoder_rejects_postcard_trailing_bytes() {
    let decoded = DecodedSnapshot {
        events: Events {
            clock: EventClock::CURRENT,
            ..Events::default()
        },
        ..DecodedSnapshot::default()
    };
    let wire = wire::from_snapshot(&decoded).unwrap();
    let mut body = postcard::to_extend(&wire, Vec::new()).unwrap();
    body.push(0);

    let compressed = compress_body(&body).unwrap();
    let mut bytes = Vec::from(MAGIC);
    bytes.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    bytes.extend_from_slice(&0_u16.to_le_bytes());
    bytes.extend_from_slice(&compressed);

    decode(&bytes).unwrap_err();
}

#[test]
fn decompression_rejects_output_above_the_budget() {
    let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&[0; 17], 1);

    decompress_body(&compressed, 16).unwrap_err();
    assert_eq!(decompress_body(&compressed, 17).unwrap(), [0; 17]);
}

#[test]
fn encoding_rejects_bodies_above_the_decode_budget() {
    assert!(matches!(
        validate_expansion(17, 1, 16).unwrap_err().kind,
        crate::ErrorKind::SnapshotEncodingFailed
    ));
    validate_expansion(16, 1, 16).unwrap();
}

#[test]
fn decompression_enforces_stream_and_output_boundaries() {
    #[cfg(not(miri))]
    let bodies = [Vec::new(), vec![0; 17], vec![0; 4096], vec![0; 8193]];
    #[cfg(miri)]
    let bodies = [Vec::new(), vec![0; 17]];
    for body in bodies {
        let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&body, 1);
        assert_eq!(decompress_body(&compressed, body.len()).unwrap(), body);
        if !body.is_empty() {
            assert!(matches!(
                decompress_body(&compressed, body.len() - 1).unwrap_err().kind,
                crate::ErrorKind::InvalidFormat
            ));
        }
        #[cfg(not(miri))]
        let truncation_lengths: Vec<usize> = (0..compressed.len()).collect();
        #[cfg(miri)]
        let truncation_lengths: Vec<usize> = [0, 1, compressed.len() / 2, compressed.len().saturating_sub(1)]
            .into_iter()
            .filter(|&len| len < compressed.len())
            .collect();
        for length in truncation_lengths {
            assert!(matches!(
                decompress_body(&compressed[..length], body.len()).unwrap_err().kind,
                crate::ErrorKind::InvalidFormat
            ));
        }
        let mut trailing = compressed.clone();
        trailing.push(0);
        assert!(matches!(
            decompress_body(&trailing, body.len()).unwrap_err().kind,
            crate::ErrorKind::InvalidFormat
        ));

        let mut concatenated = compressed.clone();
        concatenated.extend_from_slice(&compressed);
        assert!(matches!(
            decompress_body(&concatenated, body.len()).unwrap_err().kind,
            crate::ErrorKind::InvalidFormat
        ));

        let mut corrupt = compressed;
        *corrupt.last_mut().unwrap() ^= 1;
        assert!(matches!(
            decompress_body(&corrupt, body.len()).unwrap_err().kind,
            crate::ErrorKind::InvalidFormat
        ));
    }
}

#[test]
#[cfg(target_pointer_width = "64")]
fn expansion_budget_allows_multi_gigabyte_snapshots() {
    let four_gib = 4_usize * 1024 * 1024 * 1024;
    validate_expansion(four_gib, 4 * 1024 * 1024, MAX_DECOMPRESSION_RATIO).unwrap();
}

#[test]
fn unsupported_versions_are_rejected() {
    let encoded = encode_snapshot(&DecodedSnapshot {
        events: Events {
            clock: EventClock::CURRENT,
            ..Events::default()
        },
        ..DecodedSnapshot::default()
    })
    .unwrap();
    for version in (0..FORMAT_VERSION).chain([FORMAT_VERSION + 1, u16::MAX]) {
        let mut bytes = encoded.as_bytes().to_vec();
        bytes[8..10].copy_from_slice(&version.to_le_bytes());
        decode(&bytes).unwrap_err();
    }
}

#[test]
fn snapshot_preparation_preserves_duration_sources_and_failures() {
    for duration in [Duration::ZERO, Duration::from_nanos(37), Duration::MAX] {
        let decoded = prepare_snapshot_with(
            SnapshotOptions::new().event_buffers(EventBufferDisposition::Clear),
            |disposition| {
                assert_eq!(disposition, EventBufferDisposition::Clear);
                Ok(None)
            },
            || duration,
            |context| {
                assert!(context.events.events.is_empty());
                Ok(vec![SourceSnapshot::new(SourceId::new(1), "source", 1)])
            },
        )
        .unwrap();
        assert_eq!(decoded.capture_duration, duration);
        assert_eq!(decoded.events.clock, EventClock::CURRENT);
        assert_eq!(decoded.sources.len(), 1);
    }

    let error = prepare_snapshot_with(
        SnapshotOptions::default(),
        |_| Err(Error::new("recording refused")),
        || panic!("failed preparation must not observe duration"),
        |_| panic!("failed recording must not capture sources"),
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "recording refused");
}

#[test]
fn capture_preserves_recorded_events_clock_and_source_data() {
    let recorded = object_event(1, 17, &[]);
    let source = SourceSnapshot::new(SourceId::new(23), "source", 1).data([29, 31]);
    let decoded = capture_with(
        SnapshotOptions::new().event_buffers(EventBufferDisposition::Clear),
        |disposition| {
            assert_eq!(disposition, EventBufferDisposition::Clear);
            Ok(Some(Events {
                events: vec![recorded.clone()],
                ..Events::default()
            }))
        },
        |context| {
            assert_eq!(context.events().clock, EventClock::CURRENT);
            assert_eq!(context.events().events.as_slice(), slice::from_ref(&recorded));
            Ok(vec![source.clone()])
        },
    )
    .unwrap();
    assert_eq!(decoded.events.clock, EventClock::CURRENT);
    assert_eq!(decoded.events.events, [recorded]);
    assert_eq!(decoded.sources, [source]);
}

#[test]
fn capture_propagates_recorder_errors() {
    let error = capture_with(
        SnapshotOptions::default(),
        |_| Err(Error::new("recording refused")),
        |_| panic!("failed recorder capture must not invoke sources"),
    )
    .unwrap_err();
    assert!(error.to_string().contains("recording refused"));
}

#[test]
fn capture_propagates_source_errors() {
    let error = capture_with(SnapshotOptions::default(), |_| Ok(None), |_| Err(Error::new("source refused"))).unwrap_err();
    assert!(error.to_string().contains("source refused"));
}

#[test]
fn capture_duration_saturates_at_the_wire_limit() {
    for (elapsed, expected) in [(Duration::from_nanos(42), 42), (Duration::MAX, u64::MAX)] {
        let decoded = prepare_snapshot_with(SnapshotOptions::default(), |_| Ok(None), || elapsed, |_| Ok(Vec::new())).unwrap();
        let snapshot = encode_snapshot(&decoded).unwrap();

        assert_eq!(
            decode(snapshot.as_bytes()).unwrap().capture_duration,
            Duration::from_nanos(expected)
        );
    }
}

#[test]
fn source_storage_and_debug_work() {
    fn capture(_context: SnapshotContext<'_>) -> Result<SourceData, Error> {
        SourceData::copy_from(b"source")
    }

    let source = Source::new(SourceId::new(99), "local", 1, capture);
    assert!(format!("{source:?}").contains("Source"));
    assert_eq!(
        (source.capture)(SnapshotContext {
            events: &Events::default(),
        })
        .unwrap()
        .as_bytes(),
        b"source"
    );

    let mut data = SourceData::zeroed(3).unwrap();
    data.as_mut_bytes().copy_from_slice(b"abc");
    assert!(format!("{data:?}").contains("bytes: 3"));
}

#[test]
fn copying_source_bytes_returns_no_storage_after_allocation_failure() {
    assert!(SystemBytes::copy_from_with(b"payload", |_| None).is_none());
}

#[test]
fn local_source_chains_detect_duplicates_and_capture_failures() {
    fn capture(_context: SnapshotContext<'_>) -> Result<SourceData, Error> {
        SourceData::copy_from(b"ok")
    }
    fn fail(_context: SnapshotContext<'_>) -> Result<SourceData, Error> {
        Err(Error::new("injected source failure"))
    }
    fn panic_during_capture(_context: SnapshotContext<'_>) -> Result<SourceData, Error> {
        panic!("injected source panic")
    }

    let first = Source::new(SourceId::new(101), "first", 1, capture);
    let duplicate = Source::new(SourceId::new(101), "duplicate", 1, capture);
    first.next.store(ptr::from_ref(&duplicate).cast_mut(), Ordering::Relaxed);
    capture_sources_from(
        ptr::from_ref(&first).cast_mut(),
        SnapshotContext {
            events: &Events::default(),
        },
    )
    .unwrap_err();

    for (source, message) in [
        (
            Source::new(SourceId::new(102), "failed", 1, fail),
            "seismograph source 102 failed: injected source failure",
        ),
        (
            Source::new(SourceId::new(103), "panicked", 1, panic_during_capture),
            "seismograph source 103 failed: seismograph source panicked during snapshot capture",
        ),
    ] {
        let error = capture_sources_from(
            ptr::from_ref(&source).cast_mut(),
            SnapshotContext {
                events: &Events::default(),
            },
        )
        .unwrap_err();
        assert_eq!(error.to_string(), message);
    }
}
