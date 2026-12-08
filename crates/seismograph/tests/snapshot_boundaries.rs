// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Deterministic snapshot decoding and metadata regressions.

use seismograph::recorder::event::{Address, Event, EventClock, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
use seismograph::recorder::thread::{ThreadId, ThreadLog};
use seismograph::snapshot::{DecodedSnapshot, SourceData, SourceId, SourceSnapshot, decode};
use serde::Serialize;

const FORMAT_VERSION: u16 = 14;

#[derive(Serialize)]
struct WireSnapshot {
    capture_duration_nanos: u64,
    clock: u16,
    recording: [WirePolicy; 6],
    threads: Vec<WireThread>,
    stacks: Vec<Vec<u64>>,
    locations: Vec<WireLocation>,
    events: Vec<WireEvent>,
    sources: Vec<WireSource>,
    symbols: Vec<WireSymbol>,
}

#[derive(Serialize)]
struct WireLocation {
    file: String,
    line: u32,
    column: u32,
}

#[derive(Clone, Copy, Serialize)]
struct WirePolicy {
    enabled: bool,
    capture_backtraces: bool,
    sampling: u32,
}

#[derive(Serialize)]
struct WireThread {
    id: u64,
    total_events: u64,
    lost_events: u64,
    name: String,
}

#[derive(Serialize)]
struct WireEvent {
    thread_id: u64,
    sequence: u64,
    timestamp: u64,
    kind: u8,
    stack_id: u32,
    location_id: u32,
    payload: WirePayload,
}

#[derive(Serialize)]
enum WirePayload {
    Object(u64),
}

#[derive(Serialize)]
struct WireSource {
    id: u64,
    name: String,
    schema_version: u16,
    data: Vec<u8>,
}

#[derive(Serialize)]
struct WireSymbol {
    address: u64,
    name: Option<String>,
    filename: Option<String>,
    line: Option<u32>,
    column: Option<u32>,
}

fn encoded(wire: &WireSnapshot) -> Vec<u8> {
    let body = postcard::to_allocvec(wire).expect("the independent test DTO must serialize");
    let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&body, 1);
    let mut bytes = b"SEISMOG\0".to_vec();
    bytes.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    bytes.extend_from_slice(&0_u16.to_le_bytes());
    bytes.extend_from_slice(&compressed);
    bytes
}

fn empty_wire() -> WireSnapshot {
    WireSnapshot {
        capture_duration_nanos: 0,
        clock: 1,
        recording: [WirePolicy {
            enabled: false,
            capture_backtraces: false,
            sampling: 1,
        }; 6],
        threads: Vec::new(),
        stacks: Vec::new(),
        locations: Vec::new(),
        events: Vec::new(),
        sources: Vec::new(),
        symbols: Vec::new(),
    }
}

fn empty_snapshot() -> DecodedSnapshot {
    DecodedSnapshot::new().events(Events::new().clock(EventClock::CURRENT))
}

#[test]
fn malformed_envelopes_truncation_and_trailing_bytes_are_rejected() {
    let valid = encoded(&empty_wire());
    assert_eq!(decode(&valid).unwrap(), empty_snapshot());

    for length in 0..valid.len() {
        decode(&valid[..length]).unwrap_err();
    }
    for (offset, value) in [(0, 0), (8, 0), (10, 1)] {
        let mut invalid = valid.clone();
        invalid[offset] = value;
        decode(&invalid).unwrap_err();
    }
    let mut invalid_body = valid.clone();
    invalid_body[12] = 0xff;
    decode(&invalid_body).unwrap_err();

    #[cfg(not(miri))]
    {
        let mut trailing = valid;
        trailing.push(0);
        decode(&trailing).unwrap_err();
    }
}

#[test]
fn unsupported_versions_are_errors_not_panics() {
    let valid = encoded(&empty_wire());
    for version in (0..FORMAT_VERSION).chain([FORMAT_VERSION + 1, u16::MAX]) {
        let mut invalid = valid.clone();
        invalid[8..10].copy_from_slice(&version.to_le_bytes());
        assert_eq!(
            decode(&invalid).unwrap_err().to_string(),
            "the seismograph snapshot is malformed or unsupported"
        );
    }
}

#[test]
fn independent_postcard_fixture_preserves_threads_sources_and_stacks() {
    let wire = WireSnapshot {
        capture_duration_nanos: 13,
        clock: 1,
        recording: [WirePolicy {
            enabled: false,
            capture_backtraces: false,
            sampling: 1,
        }; 6],
        threads: vec![WireThread {
            id: 7,
            total_events: 1,
            lost_events: 0,
            name: "worker".into(),
        }],
        stacks: vec![vec![11, 12]],
        locations: vec![WireLocation {
            file: "src/worker.rs".into(),
            line: 21,
            column: 5,
        }],
        events: vec![WireEvent {
            thread_id: 7,
            sequence: 9,
            timestamp: 10,
            kind: 3,
            stack_id: 1,
            location_id: 1,
            payload: WirePayload::Object(17),
        }],
        sources: vec![WireSource {
            id: 14,
            name: "source".into(),
            schema_version: 1,
            data: vec![15, 16],
        }],
        symbols: Vec::new(),
    };
    let expected = DecodedSnapshot::new()
        .capture_duration(std::time::Duration::from_nanos(13))
        .events(
            Events::new()
                .clock(EventClock::CURRENT)
                .total_events(1)
                .threads(vec![ThreadLog::new(ThreadId::new(7)).total_events(1).name("worker")])
                .events(vec![
                    Event::new(
                        ThreadId::new(7),
                        EventSequence::new(9),
                        EventKind::MutexAccess,
                        EventPayload::Object(ObjectId::new(17)),
                    )
                    .timestamp(EventTimestamp::from_ticks(10))
                    .call_stack(vec![Address::new(11), Address::new(12)])
                    .location(seismograph::Location::new("src/worker.rs", 21, 5)),
                ]),
        )
        .sources(vec![SourceSnapshot::new(SourceId::new(14), "source", 1).data([15, 16])]);

    assert_eq!(decode(&encoded(&wire)).unwrap(), expected);
}

#[test]
fn decoder_rejects_payloads_that_do_not_match_the_event_kind() {
    let mut wire = empty_wire();
    wire.events.push(WireEvent {
        thread_id: 1,
        sequence: 1,
        timestamp: 1,
        kind: 3,
        stack_id: 0,
        location_id: 0,
        payload: WirePayload::Object(17),
    });
    decode(&encoded(&wire)).unwrap();

    wire.events[0].kind = 14;
    decode(&encoded(&wire)).unwrap_err();
}

#[test]
fn source_debug_has_exact_type_label() {
    assert_eq!(
        format!("{:?}", SourceData::copy_from(&[1, 2, 3]).unwrap()),
        "SourceData { bytes: 3, .. }"
    );
    assert_eq!(SourceId::from_raw(0), None);
    assert_eq!(SourceId::from_raw(u64::MAX).unwrap().get(), u64::MAX);
}

#[test]
fn io_identifiers_advance_by_one() {
    use seismograph::recorder::io::IoOperationId;

    let first = IoOperationId::allocate().get();
    assert_eq!(IoOperationId::allocate().get(), first + 1);
}

#[test]
fn object_payload_round_trips_zero_and_maximum_values() {
    for value in [0, u64::MAX] {
        let mut wire = empty_wire();
        wire.events.push(WireEvent {
            thread_id: 1,
            sequence: 1,
            timestamp: 1,
            kind: 3,
            stack_id: 0,
            location_id: 0,
            payload: WirePayload::Object(value),
        });
        let mut expected = empty_snapshot();
        expected.events.events.push(
            Event::new(
                ThreadId::new(1),
                EventSequence::new(1),
                EventKind::MutexAccess,
                EventPayload::Object(ObjectId::new(value)),
            )
            .timestamp(EventTimestamp::from_ticks(1)),
        );
        assert_eq!(decode(&encoded(&wire)).unwrap(), expected);
    }
}
