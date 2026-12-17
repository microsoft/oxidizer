// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Conditional drop recording preserves logical Arc lifetimes.

use std::sync::{Mutex, MutexGuard};

use performables::arc::{Arc, PerThread};
use seismograph::recorder::event::{EventKind, ObjectId};
use seismograph::recorder::{Configuration, Policy};
use seismograph::snapshot::{SnapshotOptions, decode};
use thread_aware::Relocator;

/// Serializes recorder use within this integration-test executable.
static RECORDING: Mutex<()> = Mutex::new(());

/// Restores recorder configuration before releasing exclusive test access.
///
/// `Drop` runs before `_lock` drops, after both snapshots and assertions finish.
struct RecordingGuard {
    _lock: MutexGuard<'static, ()>,
}

impl RecordingGuard {
    fn disabled() -> Self {
        let guard = Self {
            _lock: RECORDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
        };
        seismograph::recorder(Configuration::default());
        guard
    }

    #[expect(
        clippy::unused_self,
        reason = "requires holding the recorder guard while mutating process-wide recording"
    )]
    fn enable(&self) {
        seismograph::recorder(
            Configuration::default()
                .general_events(Policy::enabled())
                .event_capacity_per_thread(if cfg!(miri) {
                    seismograph::recorder::EventBufferCapacity::new(64)
                } else {
                    seismograph::recorder::EventBufferCapacity::default()
                }),
        );
    }
}

impl Drop for RecordingGuard {
    fn drop(&mut self) {
        seismograph::recorder(Configuration::default());
    }
}

#[test]
fn only_the_last_logical_reference_records_a_drop() {
    let recording = RecordingGuard::disabled();
    let process = Arc::new(7_u64);
    let thread = Arc::<u64, PerThread>::new_with(|| 8);
    let (source, destination) = Relocator::between_threads().relocate(&mut ());
    let source = source.unwrap();
    let shared = Arc::new(9_u64);
    let aliased = Arc::<u64, PerThread>::try_from_values(&source, [(source.clone(), shared.clone()), (destination, shared)]).unwrap();
    let ids = [
        ObjectId::from_ptr(Arc::as_ptr(&process).cast::<()>()),
        ObjectId::from_ptr(Arc::as_ptr(&thread).cast::<()>()),
        ObjectId::from_ptr(Arc::as_ptr(&aliased).cast::<()>()),
    ];
    recording.enable();
    drop(process.clone());
    drop(thread.clone());
    drop(aliased.clone());
    let before = seismograph::snapshot(SnapshotOptions::default()).unwrap();

    drop(process);
    drop(thread);
    drop(aliased);
    let after = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    let before = decode(before.as_bytes()).unwrap().events.events;
    let after = decode(after.as_bytes()).unwrap().events.events;
    assert_eq!(
        (
            before.iter().map(|event| (event.kind, event.object_id())).collect::<Vec<_>>(),
            after.iter().map(|event| (event.kind, event.object_id())).collect::<Vec<_>>(),
        ),
        (
            ids.map(|id| (EventKind::ArcClone, Some(id))).to_vec(),
            [
                (EventKind::ArcClone, Some(ids[0])),
                (EventKind::ArcClone, Some(ids[1])),
                (EventKind::ArcClone, Some(ids[2])),
                (EventKind::ArcDrop, Some(ids[0])),
                (EventKind::ArcDrop, Some(ids[1])),
                (EventKind::ArcDrop, Some(ids[2])),
            ]
            .to_vec(),
        )
    );
}
