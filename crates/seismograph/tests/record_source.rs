// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Snapshot source access to captured recording events.

use std::sync::{Mutex, MutexGuard, PoisonError};

use seismograph::recorder::event::{EventClass, EventKind, ObjectId, Record};
use seismograph::recorder::{Configuration, Policy};
use seismograph::snapshot::{self, EventBufferDisposition, SnapshotContext, SnapshotOptions, Source, SourceData, SourceId};

static RECORDING: Mutex<()> = Mutex::new(());
static SOURCE: Source = Source::new(SourceId::new(0x7265_636f_7264_696e), "recording events", 1, capture_events);

struct Recording {
    _lock: MutexGuard<'static, ()>,
}

impl Recording {
    fn start() -> Self {
        // Keep the recorder lock until capture, source registration, and teardown finish.
        let lock = RECORDING.lock().unwrap_or_else(PoisonError::into_inner);
        seismograph::recorder(Configuration::default().general_events(Policy::enabled()));
        Self { _lock: lock }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        // Reset the process-wide recorder before the mutex guard releases.
        seismograph::recorder(Configuration::default());
    }
}

fn capture_events(context: SnapshotContext<'_>) -> Result<SourceData, seismograph::Error> {
    SourceData::copy_from(&context.events().total_events.to_le_bytes())
}

#[test]
fn sources_receive_the_events_captured_before_stop() {
    let _recording = Recording::start();
    seismograph::record(EventClass::General, || {
        Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
    });
    snapshot::register_source(&SOURCE);
    let capture = |disposition| {
        let encoded = seismograph::snapshot(SnapshotOptions::default().event_buffers(disposition)).unwrap();
        let decoded = snapshot::decode(encoded.as_bytes()).unwrap();
        decoded
            .sources
            .into_iter()
            .find(|source| source.id == SourceId::new(0x7265_636f_7264_696e))
            .unwrap()
            .data
    };

    let stopped = capture(EventBufferDisposition::Stop);
    assert_eq!(u64::from_le_bytes(stopped[..8].try_into().unwrap()), 1);
    assert_eq!(u64::from_le_bytes(capture(EventBufferDisposition::Retain).try_into().unwrap()), 0);
}
