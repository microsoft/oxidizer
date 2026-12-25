// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Disabled I/O recording avoids observable work and retained events.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use seismograph::recorder::Configuration;
use seismograph::snapshot::{EventBufferDisposition, SnapshotOptions};
use seismograph_io::{BufferState, IoOutcome, IoResourceKind, Operation, Resource};

static RECORDING: Mutex<()> = Mutex::new(());

struct Recording {
    _lock: MutexGuard<'static, ()>,
}

impl Recording {
    fn acquire() -> Self {
        // Hold the recorder lock through all snapshots and unwind paths.
        let lock = RECORDING.lock().unwrap_or_else(PoisonError::into_inner);
        Self { _lock: lock }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        // Reset the process-wide recorder before the mutex guard releases.
        seismograph::recorder(Configuration::default());
    }
}

#[test]
#[cfg_attr(coverage_nightly, coverage(off))] // The disabled-session closures are deliberately asserted not to execute.
fn disabled_recording_does_not_call_buffers_or_retain_events() {
    let _recording = Recording::acquire();
    seismograph::recorder(Configuration::default());
    let release = SnapshotOptions::default().event_buffers(EventBufferDisposition::Release);
    seismograph::snapshot(release).unwrap();
    let calls = AtomicUsize::new(0);
    let resource = Resource::new(IoResourceKind::File);

    let operation = Operation::read_started(&resource, 64, || {
        calls.fetch_add(1, Ordering::Relaxed);
        BufferState::none()
    });
    assert!(!operation.was_recorded());
    operation.finish(0, IoOutcome::EndOfStream, || {
        calls.fetch_add(1, Ordering::Relaxed);
        BufferState::none()
    });

    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let disabled = seismograph::snapshot(release).unwrap();
    let disabled = seismograph::snapshot::decode(disabled.as_bytes()).unwrap().events;
    assert_eq!(
        (
            disabled.total_events,
            disabled.lost_events,
            disabled.threads.len(),
            disabled.events.len(),
        ),
        (0, 0, 0, 0)
    );
}
