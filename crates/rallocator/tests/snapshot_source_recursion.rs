// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Snapshot source allocation recursion and ownership regression.

use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use seismograph::recorder::event::EventKind;
use seismograph::recorder::{Configuration, Policy, without_recording};
use seismograph::snapshot::{SnapshotOptions, Source, SourceData, SourceId};

rallocator::rallocator!(backend = snmalloc);

static RECORDING: Mutex<()> = Mutex::new(());
static POINTER: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());
static ACTIVE: AtomicBool = AtomicBool::new(false);
static SOURCE: Source = Source::new(SourceId::new(0x1234_5678), "allocator-recursion-test", 1, |_context| {
    if !ACTIVE.load(Ordering::Acquire) {
        return SourceData::copy_from(b"inactive");
    }
    let value = Box::new([19_u8; 397]);
    let pointer = Box::into_raw(value).cast::<u8>();
    POINTER.store(pointer, Ordering::Release);
    SourceData::copy_from(b"source")
});

struct Recording {
    _lock: MutexGuard<'static, ()>,
}

impl Recording {
    fn acquire() -> Self {
        // Keep recorder exclusion through source capture and the ownership worker join.
        Self {
            _lock: RECORDING.lock().unwrap_or_else(PoisonError::into_inner),
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        // Restore recorder state before the mutex guard releases.
        seismograph::recorder(Configuration::default());
    }
}

struct Active;

impl Active {
    fn enter() -> Self {
        ACTIVE.store(true, Ordering::Release);
        Self
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        // Deactivate before panic or normal unwind can trigger another source capture.
        ACTIVE.store(false, Ordering::Release);
    }
}

#[expect(clippy::unwrap_used, reason = "test capture and decode failures must produce readable backtraces")]
fn events() -> Vec<(EventKind, seismograph::recorder::alloc::Allocation)> {
    let snapshot = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    without_recording(|| {
        seismograph::snapshot::decode(snapshot.as_bytes())
            .unwrap()
            .events
            .events
            .iter()
            .filter_map(|event| event.allocation().map(|allocation| (event.kind, allocation)))
            .collect()
    })
}

#[test]
fn snapshot_source_allocations_do_not_recurse_and_owned_values_outlive_capture() {
    let _recording = Recording::acquire();
    seismograph::recorder(Configuration::default().allocations(Policy::enabled().capture_backtraces(true)));
    seismograph::snapshot::register_source(&SOURCE);
    let active = Active::enter();
    let snapshot = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    drop(active);
    let pointer = POINTER.swap(std::ptr::null_mut(), Ordering::AcqRel);
    assert!(!pointer.is_null());
    let address = pointer.expose_provenance();
    std::thread::spawn(move || {
        // SAFETY: The source transferred its uniquely owned Box; storage outlives capture.
        let value = unsafe { Box::from_raw(std::ptr::with_exposed_provenance_mut::<[u8; 397]>(address)) };
        assert_eq!(*value, [19; 397]);
        drop(value);
    })
    .join()
    .unwrap();
    without_recording(|| {
        let decoded = seismograph::snapshot::decode(snapshot.as_bytes()).unwrap();
        assert!(decoded.events.events.iter().all(|event| {
            event
                .allocation()
                .is_none_or(|allocation| allocation.address.get() != address as u64)
        }));
        let freed = without_recording(|| {
            events()
                .into_iter()
                .filter(|(_, allocation)| allocation.address.get() == pointer.addr() as u64)
                .collect::<Vec<_>>()
        });
        assert_eq!(freed.len(), 1);
        assert_eq!(freed[0].0, EventKind::Deallocation);
    });
}
