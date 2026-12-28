// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! This executable owns its process-wide recorder configuration.

use seismograph::recorder::event::{EventClass, EventKind, EventPayload, ObjectId, Record};
use seismograph::recorder::{Configuration, EventBufferCapacity, Policy};
use seismograph::snapshot::{EventBufferDisposition, SnapshotOptions};

#[test]
fn numeric_records_keep_the_requested_measurement_and_object() {
    seismograph::recorder(
        Configuration::new()
            .general_events(Policy::enabled())
            .event_capacity_per_thread(EventBufferCapacity::new(64)),
    );
    for (kind, object, measurement) in [
        (EventKind::ChannelHighWatermark, 31, 0),
        (EventKind::ChannelHighWatermark, 37, 0x0102_0304_0506_0708),
        (EventKind::ChannelHighWatermark, 41, u64::MAX),
        (EventKind::SemaphoreRelease, 43, 3),
    ] {
        seismograph::record(EventClass::General, || {
            Some(Record::object_measurement(kind, ObjectId::new(object), measurement))
        });
    }
    let bytes = seismograph::snapshot(SnapshotOptions::new().event_buffers(EventBufferDisposition::Stop)).unwrap();
    let decoded = seismograph::snapshot::decode(bytes.as_bytes()).unwrap();
    let values = decoded
        .events
        .events
        .iter()
        .map(|event| {
            let EventPayload::Numeric(value) = event.payload else {
                panic!("measurement must retain its numeric payload");
            };
            (event.kind, value.object_id.get(), value.value)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        values,
        [
            (EventKind::ChannelHighWatermark, 31, 0),
            (EventKind::ChannelHighWatermark, 37, 0x0102_0304_0506_0708),
            (EventKind::ChannelHighWatermark, 41, u64::MAX),
            (EventKind::SemaphoreRelease, 43, 3),
        ]
    );
}
