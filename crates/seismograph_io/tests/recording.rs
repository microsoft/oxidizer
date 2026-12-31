// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! I/O completion events across recording restarts.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Barrier, Mutex, MutexGuard, PoisonError};
use std::thread;

use seismograph::recorder::event::{Event, EventKind};
use seismograph::recorder::{Configuration, EventBufferCapacity, Policy};
use seismograph::snapshot::SnapshotOptions;
use seismograph_io::{BufferState, IoOutcome, IoResourceKind, Operation, Resource};

static RECORDING: Mutex<()> = Mutex::new(());

struct Recording {
    _lock: MutexGuard<'static, ()>,
}

impl Recording {
    fn acquire() -> Self {
        // Intentional recorder restarts remain inside one exclusive test scope.
        Self {
            _lock: RECORDING.lock().unwrap_or_else(PoisonError::into_inner),
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        // Restore the recorder before releasing the lock after the final worker state.
        seismograph::recorder(Configuration::default());
    }
}

#[test]
fn completion_after_restart_keeps_its_identity_without_a_retained_start() {
    let _recording = Recording::acquire();
    let configuration = {
        Configuration::default()
            .io(Policy::enabled())
            .event_capacity_per_thread(EventBufferCapacity::new(64))
    };
    seismograph::recorder(configuration);
    let resource = Resource::new(IoResourceKind::File);
    let operation = Operation::read_started(&resource, 64, BufferState::none);
    let original = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    let original = seismograph::snapshot::decode(original.as_bytes()).unwrap();
    let original = original.events.events[0].io().unwrap();
    seismograph::recorder(Configuration::default());
    seismograph::recorder(configuration);
    let metadata_calls = Cell::new(0);

    operation.finish(64, IoOutcome::Success, || {
        metadata_calls.set(metadata_calls.get() + 1);
        BufferState::none()
    });
    let current = Operation::read_started(&resource, 8, BufferState::none);
    current.finish_without_buffer(8, IoOutcome::Success);

    let captured = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    let decoded = seismograph::snapshot::decode(captured.as_bytes()).unwrap();
    let current = decoded.events.events[1].io().unwrap();
    assert_ne!(current.operation_id, original.operation_id);
    assert_eq!(
        (
            metadata_calls.get(),
            decoded
                .events
                .events
                .iter()
                .map(|event| {
                    let io = event.io().unwrap();
                    (event.kind, io.operation_id, io.resource_id, io.completed_bytes, io.outcome)
                })
                .collect::<Vec<_>>(),
        ),
        (
            1,
            vec![
                (
                    EventKind::IoReadFinished,
                    original.operation_id,
                    original.resource_id,
                    64,
                    IoOutcome::Success
                ),
                (
                    EventKind::IoReadStarted,
                    current.operation_id,
                    original.resource_id,
                    0,
                    IoOutcome::Pending
                ),
                (
                    EventKind::IoReadFinished,
                    current.operation_id,
                    original.resource_id,
                    8,
                    IoOutcome::Success
                ),
            ],
        )
    );
}

#[test]
fn concurrent_first_recording_assigns_single_resource_identity() {
    // Two workers provide simultaneous initialization attempts while minimizing
    // per-thread recorder setup and retirement work under Miri.
    const THREADS: usize = 2;

    let _recording = Recording::acquire();
    seismograph::recorder(
        Configuration::default()
            .io(Policy::enabled())
            // The minimum supported capacity holds each worker's start/finish pair
            // while minimizing per-thread recorder setup under Miri.
            .event_capacity_per_thread(EventBufferCapacity::new(64)),
    );
    let resource = Arc::new(Resource::new(IoResourceKind::File));
    let barrier = Arc::new(Barrier::new(THREADS));

    thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn({
                let resource = Arc::clone(&resource);
                let barrier = Arc::clone(&barrier);
                move || {
                    barrier.wait();
                    Operation::read_started(&resource, 16, BufferState::none).finish_without_buffer(16, IoOutcome::Success);
                }
            });
        }
    });

    let captured = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    let decoded = seismograph::snapshot::decode(captured.as_bytes()).unwrap();
    let events = decoded
        .events
        .events
        .iter()
        .filter_map(|event| Event::io(event).map(|io| (event.kind, io)))
        .collect::<Vec<_>>();
    let resource_ids = events.iter().map(|(_, event)| event.resource_id).collect::<HashSet<_>>();
    let operation_event_counts = events.iter().fold(HashMap::new(), |mut counts, (kind, event)| {
        let pair = counts.entry(event.operation_id).or_insert((0_usize, 0_usize));
        match kind {
            EventKind::IoReadStarted => pair.0 += 1,
            EventKind::IoReadFinished => pair.1 += 1,
            _ => {}
        }
        counts
    });

    // The barrier releases both workers together against the initially unrecorded resource.
    assert_eq!(events.len(), THREADS * 2);
    // All emitted events use the resource ID assigned to the shared resource.
    assert_eq!(resource_ids.len(), 1);
    assert_eq!(operation_event_counts.len(), THREADS);
    assert!(operation_event_counts.values().all(|count| *count == (1, 1)));
}
