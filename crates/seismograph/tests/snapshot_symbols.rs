// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Controlled event symbols survive the public snapshot codec without sources.

use seismograph::recorder::event::{Address, Event, EventClock, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
use seismograph::recorder::thread::{ThreadId, ThreadLog};
use seismograph::snapshot::{DecodedSnapshot, Symbol, decode, test_util};

#[test]
fn snapshots_preserve_event_symbols_without_an_allocator_or_runtime_source() {
    let events = {
        let mut updated = Events::default();
        updated.clock = EventClock::CURRENT;
        updated.total_events = 1;
        updated.threads = vec![ThreadLog::new(ThreadId::new(1)).total_events(1).name("producer")];
        updated.events = vec![{
            Event::new(
                ThreadId::new(1),
                EventSequence::new(1),
                EventKind::MutexAccess,
                EventPayload::Object(ObjectId::new(17)),
            )
            .timestamp(EventTimestamp::from_ticks(1))
            .call_stack([32, 16, 16, 0].map(Address::new).to_vec())
        }];
        updated
    };
    let mut resolved = Vec::new();
    let encoded = test_util::capture(
        {
            let mut updated = DecodedSnapshot::default();
            updated.events = events.clone();
            updated
        },
        |symbol| {
            resolved.push(symbol.address);
            if symbol.address == Address::new(16) {
                symbol.name = Some("producer::allocate".into());
                symbol.filename = Some("producer.rs".into());
                symbol.line = Some(42);
                symbol.column = Some(7);
            }
        },
    )
    .unwrap();

    let decoded = decode(encoded.as_bytes()).unwrap();

    assert_eq!(resolved, [Address::new(16), Address::new(32)]);
    assert_eq!(decoded.events, events);
    assert_eq!(decoded.sources, []);
    assert_eq!(
        decoded.symbols,
        [
            {
                let mut updated = Symbol::new(Address::new(16));
                updated.name = Some("producer::allocate".into());
                updated.filename = Some("producer.rs".into());
                updated.line = Some(42);
                updated.column = Some(7);
                updated
            },
            Symbol::new(Address::new(32)),
        ]
    );
}

#[test]
fn container_decode_rejects_truncation_without_panicking() {
    let fixture = {
        let mut updated = DecodedSnapshot::default();
        updated.events = {
            let mut updated = Events::default();
            updated.clock = EventClock::CURRENT;
            updated
        };
        updated
    };
    let encoded = test_util::encode(&fixture).unwrap();
    assert_eq!(decode(encoded.as_bytes()).unwrap(), fixture);

    for length in 0..encoded.as_bytes().len() {
        decode(&encoded.as_bytes()[..length]).unwrap_err();
    }
}

#[test]
fn empty_thread_names_need_no_padding_and_invalid_utf8_is_reported_as_an_error() {
    use std::io::{Read, Write};

    use flate2::Compression;
    use flate2::read::ZlibDecoder;
    use flate2::write::ZlibEncoder;

    let mut fixture = {
        let mut updated = DecodedSnapshot::default();
        updated.events = {
            let mut updated = Events::default();
            updated.clock = EventClock::CURRENT;
            updated.threads = (1..=5)
                .map(|thread| ThreadLog::new(ThreadId::new(thread)).name(String::new()))
                .collect();
            updated
        };
        updated
    };
    let encoded = test_util::encode(&fixture).unwrap();
    assert_eq!(decode(encoded.as_bytes()).unwrap(), fixture);

    fixture.events.threads[0].name = "unique-thread-name".into();
    let mut bytes = test_util::encode(&fixture).unwrap().as_bytes().to_vec();
    let mut body = Vec::new();
    ZlibDecoder::new(&bytes[12..])
        .read_to_end(&mut body)
        .expect("the valid fixture body must decompress");
    let name = body
        .windows(b"unique-thread-name".len())
        .position(|value| value == b"unique-thread-name")
        .unwrap();
    body[name] = 0xff;
    let mut compressor = ZlibEncoder::new(Vec::new(), Compression::new(1));
    compressor.write_all(&body).expect("the corrupted fixture body must compress");
    bytes.truncate(12);
    bytes.extend_from_slice(&compressor.finish().expect("the corrupted fixture stream must finish"));

    assert_eq!(
        decode(&bytes).unwrap_err().to_string(),
        "the seismograph snapshot is malformed or unsupported"
    );
}

#[test]
fn container_codec_propagates_symbol_validation_failures() {
    let mut fixture = {
        let mut updated = DecodedSnapshot::default();
        updated.events = {
            let mut updated = Events::default();
            updated.clock = EventClock::CURRENT;
            updated
        };
        updated.symbols = vec![Symbol::new(Address::new(0x1122_3344_5566_7788))];
        updated
    };
    let bytes = test_util::encode(&fixture).unwrap();
    assert_eq!(decode(bytes.as_bytes()).unwrap(), fixture);
    fixture.symbols[0].address = Address::new(0);
    assert_eq!(
        test_util::encode(&fixture).unwrap_err().to_string(),
        "the seismograph snapshot is malformed or unsupported"
    );
}
