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
// Activation, the synchronous inline callback, publication, and slot cleanup all run on
// the test thread. The test takes exactly one snapshot while ACTIVE is true, claims the
// published Box before another capture, and disables ACTIVE before subsequent snapshots
// so an occupied slot is never overwritten.
static ALLOCATED: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());
static ACTIVE: AtomicBool = AtomicBool::new(false);
static SOURCE: Source = Source::new(SourceId::new(0x1234_5678), "allocator-recursion-test", 1, |_context| {
    if !ACTIVE.load(Ordering::Relaxed) {
        return SourceData::copy_from(b"inactive");
    }
    let value = Box::new([19_u8; 397]);
    let pointer = Box::into_raw(value).cast::<u8>();
    ALLOCATED.store(pointer, Ordering::Relaxed);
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

/// Keeps a snapshot source active until the owning scope exits.
struct SourceActivation {
    /// Coordinates whether the snapshot source allocates callback-owned storage.
    active: &'static AtomicBool,
    /// Holds the callback allocation until the test or activation guard claims it.
    allocated: &'static AtomicPtr<u8>,
}

impl SourceActivation {
    /// Activates a snapshot source for the current test operation.
    fn start(active: &'static AtomicBool, allocated: &'static AtomicPtr<u8>) -> Self {
        active.store(true, Ordering::Relaxed);
        Self { active, allocated }
    }
}

impl Drop for SourceActivation {
    fn drop(&mut self) {
        // A later snapshot must observe the inactive state and skip the allocating callback.
        self.active.store(false, Ordering::Relaxed);

        // The same-thread callback has finished; swap exclusively takes and clears its slot.
        let pointer = self.allocated.swap(std::ptr::null_mut(), Ordering::Relaxed);
        if !pointer.is_null() {
            // SAFETY: The callback created this unique Box and published its pointer.
            // The atomic swap gives this scope sole ownership of that pointer.
            unsafe {
                drop(Box::from_raw(pointer.cast::<[u8; 397]>()));
            }
        }
    }
}

#[expect(clippy::unwrap_used, reason = "test capture and decode failures must produce readable backtraces")]
fn with_allocations_at(pointer: *mut u8, inspect: impl FnOnce(&[(EventKind, seismograph::recorder::alloc::Allocation)])) {
    without_recording(|| {
        let snapshot = seismograph::snapshot(SnapshotOptions::default()).unwrap();
        let decoded = seismograph::snapshot::decode(snapshot.as_bytes()).unwrap();
        let matching = decoded
            .events
            .events
            .iter()
            .filter_map(|event| event.allocation().map(|allocation| (event.kind, allocation)))
            .filter(|(_, allocation)| allocation.address.get() == pointer.addr() as u64)
            .collect::<Vec<_>>();
        inspect(&matching);
    });
}

#[test]
fn snapshot_source_allocations_do_not_recurse_and_owned_values_outlive_capture() {
    let _recording = Recording::acquire();
    seismograph::recorder(Configuration::default().allocations(Policy::enabled().capture_backtraces(true)));
    seismograph::snapshot::register_source(&SOURCE);
    let activation = SourceActivation::start(&ACTIVE, &ALLOCATED);
    // This call intentionally exercises snapshot's own source-callback suppression.
    let snapshot = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    let pointer = ALLOCATED.swap(std::ptr::null_mut(), Ordering::Relaxed);
    assert!(!pointer.is_null());
    // SAFETY: The callback created this unique Box and published its pointer.
    // The atomic swap gives this scope sole ownership of that pointer.
    let value = unsafe { Box::from_raw(pointer.cast::<[u8; 397]>()) };
    let address = pointer.expose_provenance();
    drop(activation);
    // The reconstructed Box is the sole owner; moving it transfers that ownership to the worker.
    std::thread::spawn(move || {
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
        with_allocations_at(pointer, |freed| {
            assert_eq!(freed.len(), 1);
            assert_eq!(freed[0].0, EventKind::Deallocation);
        });
        drop(snapshot);
    });
}
