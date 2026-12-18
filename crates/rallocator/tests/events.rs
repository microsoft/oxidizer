// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Process-global event bridge regressions; each test holds the recorder lock.

#![expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "Each raw-allocation scenario keeps its checked pointer lifecycle together"
)]

use std::alloc::{GlobalAlloc, Layout};
use std::sync::{Mutex, PoisonError};

use GLOBAL as Rallocator;
use seismograph::recorder::alloc::Allocation;
use seismograph::recorder::event::EventKind;
use seismograph::recorder::{Configuration, Policy, without_recording};

rallocator::rallocator!(backend = snmalloc);

static LOCK: Mutex<()> = Mutex::new(());

/// Restores the recorder configuration when a test exits.
struct Recording;

impl Recording {
    /// Starts allocation recording with call stacks.
    fn start() -> Self {
        seismograph::recorder(Configuration::default().allocations(Policy::enabled().capture_backtraces(true)));
        Self
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        seismograph::recorder(Configuration::default());
    }
}

/// Keeps a snapshot source active until the owning scope exits.
struct SourceActivation {
    /// Coordinates whether the snapshot source allocates callback-owned storage.
    active: &'static std::sync::atomic::AtomicBool,
    /// Holds the callback allocation until the test or activation guard claims it.
    allocated: &'static std::sync::atomic::AtomicPtr<u8>,
}

impl SourceActivation {
    /// Activates a snapshot source for the current test operation.
    fn start(active: &'static std::sync::atomic::AtomicBool, allocated: &'static std::sync::atomic::AtomicPtr<u8>) -> Self {
        active.store(true, std::sync::atomic::Ordering::Release);
        Self { active, allocated }
    }
}

impl Drop for SourceActivation {
    fn drop(&mut self) {
        // A later snapshot must observe the inactive state and skip the allocating callback.
        self.active.store(false, std::sync::atomic::Ordering::Release);

        // Acquire the callback's allocation before releasing its uniquely owned Box.
        let pointer = self.allocated.swap(std::ptr::null_mut(), std::sync::atomic::Ordering::AcqRel);
        if !pointer.is_null() {
            // SAFETY: The callback created this unique Box and published its pointer.
            // The atomic swap gives this scope sole ownership of that pointer.
            unsafe {
                drop(Box::from_raw(pointer.cast::<[u8; 397]>()));
            }
        }
    }
}

#[expect(clippy::unwrap_used, clippy::panic, reason = "Test captures require readable snmalloc state")]
/// Provides allocation events while their capture and inspection storage remains alive.
fn with_events(inspect: impl FnOnce(&[(EventKind, Allocation)])) {
    with_snapshot(|decoded| {
        if let Some(source) = decoded
            .sources
            .iter()
            .find(|source| source.id == seismograph_rallocator::source::ID)
        {
            assert_eq!(source.schema_version, seismograph_rallocator::snapshot::SCHEMA_VERSION);
            let snapshot = seismograph_rallocator::snapshot::decode(&source.data).unwrap();
            let seismograph_rallocator::snapshot::BackendState::Snmalloc(state) = snapshot.backend else {
                panic!("snmalloc must publish snmalloc state")
            };
            let allocator = seismograph_rallocator::native::Snapshot::from((snapshot.header, state));
            assert!(allocator.owner_count >= allocator.owners.len() as u64);
            assert!(allocator.global.local_limit_bytes > 0);
            assert!(allocator.owners.iter().all(|owner| {
                owner
                    .observation
                    .is_none_or(|state| state.classes.iter().all(|class| class.object_bytes > 0))
            }));
        }
        let events = decoded
            .events
            .events
            .iter()
            .filter_map(|event| event.allocation().map(|allocation| (event.kind, allocation)))
            .collect::<Vec<_>>();
        inspect(&events);
    });
}

#[expect(clippy::unwrap_used, reason = "Test captures must encode and decode successfully")]
/// Runs a decoded snapshot inspection with all temporary snapshot storage suppressed.
fn with_snapshot(inspect: impl FnOnce(&seismograph::snapshot::DecodedSnapshot)) {
    // Keep capture buffers and all decoded inspection data under suppression because
    // their drops could otherwise be recorded and let snmalloc reuse an observed address.
    without_recording(|| {
        let snapshot = seismograph::snapshot(seismograph::snapshot::SnapshotOptions::default()).unwrap();
        let decoded = seismograph::snapshot::decode(snapshot.as_bytes()).unwrap();
        inspect(&decoded);
    });
}

/// Inspects allocation events that refer to `pointer`.
fn with_allocations_at(pointer: *mut u8, inspect: impl FnOnce(&[(EventKind, Allocation)])) {
    with_events(|events| {
        let matching = events
            .iter()
            .copied()
            .filter(|(_, allocation)| allocation.address.get() == pointer.addr() as u64)
            .collect::<Vec<_>>();
        inspect(&matching);
    });
}

/// Inspects allocation and reallocation events that refer to `pointer`.
fn with_operations_at(pointer: *mut u8, inspect: impl FnOnce(&[seismograph::recorder::event::Event])) {
    with_snapshot(|decoded| {
        let address = pointer.addr() as u64;
        let operations = decoded
            .events
            .events
            .iter()
            .filter(|event| {
                event.allocation().is_some_and(|allocation| allocation.address.get() == address)
                    || event
                        .reallocation()
                        .is_some_and(|resize| resize.old_address.get() == address || resize.new_address.get() == address)
            })
            .cloned()
            .collect::<Vec<_>>();
        inspect(&operations);
    });
}

#[test]
fn zeroed_allocation_and_free_match_with_backtraces() {
    let _lock = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let _recording = Recording::start();
    let layout = Layout::from_size_align(73, 64).unwrap();
    // SAFETY: The layout is nonzero and the allocation is checked and freed once.
    unsafe {
        let pointer = Rallocator.alloc_zeroed(layout);
        assert!(!pointer.is_null());
        assert_eq!(std::slice::from_raw_parts(pointer, 73), &[0; 73]);
        Rallocator.dealloc(pointer, layout);
        with_snapshot(|decoded| {
            let retained = decoded
                .events
                .events
                .iter()
                .filter(|event| {
                    event
                        .allocation()
                        .is_some_and(|allocation| allocation.address.get() == pointer.addr() as u64)
                })
                .collect::<Vec<_>>();
            assert_eq!(retained.len(), 2);
            assert_eq!(
                (retained[0].kind, retained[1].kind),
                (EventKind::Allocation, EventKind::Deallocation)
            );
            let records = retained.iter().map(|event| event.allocation().unwrap()).collect::<Vec<_>>();
            assert_eq!(records[0], records[1]);
            assert_eq!((records[0].size, records[0].alignment), (73, 64));
            let retained = decoded
                .events
                .events
                .iter()
                .filter(|event| {
                    event
                        .allocation()
                        .is_some_and(|allocation| allocation.allocation_id == records[0].allocation_id)
                })
                .collect::<Vec<_>>();
            assert_eq!(
                retained.iter().map(|event| event.kind).collect::<Vec<_>>(),
                [EventKind::Allocation, EventKind::Deallocation]
            );
            assert!(retained.iter().all(|event| !event.call_stack.is_empty()));
        });
    }
}

#[test]
fn remote_free_after_owner_exit_records_address_and_container_actor() {
    let _lock = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let _recording = Recording::start();
    let layout = Layout::from_size_align(17_123, 128).unwrap();
    let address = std::thread::spawn(move || {
        // SAFETY: Valid nonzero layout; ownership of the returned allocation is transferred.
        let pointer = unsafe { Rallocator.alloc(layout) };
        assert!(!pointer.is_null());
        pointer.expose_provenance()
    })
    .join()
    .unwrap();
    let pointer = std::ptr::with_exposed_provenance_mut::<u8>(address);
    // SAFETY: The allocating thread transferred its still-live allocation.
    unsafe { Rallocator.dealloc(pointer, layout) };
    // Retain captures consume exited-thread buffers, so inspect both actors
    // and payloads from the same capture.
    with_snapshot(|decoded| {
        let matching = decoded
            .events
            .events
            .iter()
            .filter(|event| {
                event
                    .allocation()
                    .is_some_and(|allocation| allocation.address.get() == address as u64)
            })
            .collect::<Vec<_>>();
        let records = matching
            .iter()
            .map(|event| (event.kind, event.allocation().unwrap()))
            .collect::<Vec<_>>();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].1.allocation_id, records[1].1.allocation_id);
        assert_eq!(records[0].1.allocation_id.get(), address as u64);
        assert!(
            records
                .iter()
                .all(|(_, allocation)| { allocation.heap_id.get() == 0 && allocation.event_thread_id.get() == 0 })
        );
        assert_ne!(matching[0].thread_id, matching[1].thread_id);
        let callers = seismograph_rallocator::events::callers(&decoded.events);
        let projected = callers
            .events
            .iter()
            .filter(|event| event.address == address as u64)
            .collect::<Vec<_>>();
        assert_eq!(projected.len(), 2);
        assert_eq!(projected[0].allocation_id, projected[1].allocation_id);
        assert!(projected.iter().all(|event| event.allocation_recorded));
        let allocating_thread = matching
            .iter()
            .find(|event| event.kind == EventKind::Allocation)
            .unwrap()
            .thread_id
            .get();
        assert!(projected.iter().all(|event| event.thread_log_id == allocating_thread));
        assert!(
            !records[1].1.freed_after_heap_release,
            "general owners do not masquerade as released bump heaps"
        );
    });
}

#[test]
fn recording_bridge_preserves_relaxed_free_only_pointer_handoffs() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _lock = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let _recording = Recording::start();
    let mailbox = AtomicUsize::new(0);
    let layout = Layout::from_size_align(509, 16).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for _ in 0..64 {
                let address = loop {
                    let address = mailbox.swap(0, Ordering::Relaxed);
                    if address != 0 {
                        break address;
                    }
                    std::hint::spin_loop();
                };
                // SAFETY: The producer transferred the live allocation for
                // free-only ownership; no application payload is accessed.
                unsafe { Rallocator.dealloc(std::ptr::with_exposed_provenance_mut(address), layout) };
            }
        });
        for _ in 0..64 {
            // SAFETY: The valid allocation transfers once through the mailbox.
            let pointer = unsafe { Rallocator.alloc(layout) };
            assert!(!pointer.is_null());
            while mailbox.load(Ordering::Relaxed) != 0 {
                std::hint::spin_loop();
            }
            mailbox.store(pointer.expose_provenance(), Ordering::Relaxed);
        }
    });
    with_events(|events| {
        let mut identities = std::collections::HashMap::<_, Vec<_>>::new();
        for (kind, allocation) in events
            .iter()
            .copied()
            .filter(|(_, allocation)| allocation.size == 509 && allocation.alignment == 16)
        {
            identities.entry(allocation.allocation_id).or_default().push(kind);
        }
        assert_eq!(identities.values().map(Vec::len).sum::<usize>(), 128);
        assert!(identities.values().all(|kinds| {
            kinds.iter().filter(|kind| **kind == EventKind::Allocation).count()
                == kinds.iter().filter(|kind| **kind == EventKind::Deallocation).count()
        }));
    });
}

#[test]
fn recording_restart_emits_frees_of_paused_and_suppressed_allocations() {
    let _lock = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let recording = Recording::start();
    let layout = Layout::from_size_align(109, 16).unwrap();
    // SAFETY: All pointers are checked and freed once with their original layout.
    unsafe {
        let tracked = Rallocator.alloc(layout);
        assert!(!tracked.is_null());
        let mut first_allocation_id = None;
        with_allocations_at(tracked, |first| {
            assert_eq!(first.len(), 1);
            assert_eq!(first[0].0, EventKind::Allocation);
            first_allocation_id = Some(first[0].1.allocation_id);
        });
        drop(recording);
        let paused = Rallocator.alloc(layout);
        assert!(!paused.is_null());
        let _recording = Recording::start();
        let suppressed = without_recording(|| Rallocator.alloc(layout));
        assert!(!suppressed.is_null());
        Rallocator.dealloc(tracked, layout);
        Rallocator.dealloc(paused, layout);
        Rallocator.dealloc(suppressed, layout);
        with_events(|second| {
            let freed = second
                .iter()
                .copied()
                .filter(|(_, allocation)| allocation.address.get() == tracked.addr() as u64)
                .collect::<Vec<_>>();
            assert_eq!(freed.len(), 1);
            assert_eq!(freed[0].0, EventKind::Deallocation);
            assert_eq!(first_allocation_id, Some(freed[0].1.allocation_id));
            for pointer in [paused, suppressed] {
                let records = second
                    .iter()
                    .copied()
                    .filter(|(_, allocation)| allocation.address.get() == pointer.addr() as u64)
                    .collect::<Vec<_>>();
                assert_eq!(records.len(), 1);
                assert_eq!(records[0].0, EventKind::Deallocation);
                assert_eq!(records[0].1.allocation_id.get(), pointer.addr() as u64);
                assert_eq!((records[0].1.size, records[0].1.alignment), (109, 16));
            }
        });
    }
}

#[test]
fn stopped_frees_emit_nothing_and_restart_uses_only_current_operation_data() {
    let _lock = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let recording = Recording::start();
    let layout = Layout::from_size_align(391, 16).unwrap();
    // SAFETY: Requests are nonzero and each allocation is freed exactly once.
    unsafe {
        let original = Rallocator.alloc(layout);
        assert!(!original.is_null());
        with_allocations_at(original, |first| assert_eq!(first.len(), 1));
        drop(recording);
        Rallocator.dealloc(original, layout);
        let paused = Rallocator.alloc(layout);
        assert!(!paused.is_null());
        let _recording = Recording::start();
        Rallocator.dealloc(paused, layout);
        let current = Rallocator.alloc(layout);
        assert!(!current.is_null());
        let mut record_count = 0;
        with_allocations_at(current, |records| {
            assert_eq!(records.iter().filter(|(kind, _)| *kind == EventKind::Allocation).count(), 1);
            assert_eq!(
                records.iter().filter(|(kind, _)| *kind == EventKind::Deallocation).count(),
                usize::from(paused == current)
            );
            assert!(
                records
                    .iter()
                    .all(|(_, allocation)| allocation.allocation_id.get() == current.addr() as u64)
            );
            record_count = records.len();
        });
        Rallocator.dealloc(current, layout);
        with_allocations_at(current, |records| assert_eq!(records.len(), record_count + 1));
    }
}

#[test]
#[ignore = "flaky test due to allocator address reuse across recording snapshots; tracked in https://dev.azure.com/O365Exchange/O365%20Core/_workitems/edit/8362868"]
fn realloc_preserves_native_pointer_rules_and_records_successful_layout_changes() {
    let _lock = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let _recording = Recording::start();
    let layout = Layout::from_size_align(17, 8).unwrap();
    // SAFETY: Realloc sizes fit isize and are nonzero; copies and frees use live layouts.
    unsafe {
        let original = Rallocator.alloc(layout);
        assert!(!original.is_null());
        original.write_bytes(42, 17);
        let replacement = Rallocator.realloc(original, layout, 18);
        assert!(!replacement.is_null());
        assert_eq!(replacement, original);
        assert_eq!(std::slice::from_raw_parts(replacement, 17), &[42; 17]);
        let grown_layout = Layout::from_size_align(18, 8).unwrap();
        for size in [(1_usize << 46) + 1, (1_usize << 62) + 1] {
            let failed = Rallocator.realloc(replacement, grown_layout, size);
            assert!(failed.is_null());
            assert_eq!(std::slice::from_raw_parts(replacement, 17), &[42; 17]);
        }
        let moved = Rallocator.realloc(replacement, grown_layout, 4097);
        assert!(!moved.is_null());
        assert_ne!(moved, original);
        assert_eq!(std::slice::from_raw_parts(moved, 17), &[42; 17]);
        Rallocator.dealloc(moved, Layout::from_size_align(4097, 8).unwrap());
        // Capture once after the failed and successful reallocations. The exact
        // sequences below also prove that failed reallocations emitted no events.
        // Inspection stays suppressed so these buffers cannot be recorded and
        // reuse the moved allocation's snmalloc size class.
        with_snapshot(|decoded| {
            let at_original = decoded
                .events
                .events
                .iter()
                .filter(|event| {
                    event
                        .allocation()
                        .is_some_and(|allocation| allocation.address.get() == original.addr() as u64)
                        || event.reallocation().is_some_and(|resize| {
                            resize.old_address.get() == original.addr() as u64 || resize.new_address.get() == original.addr() as u64
                        })
                })
                .collect::<Vec<_>>();
            assert_eq!(
                at_original.iter().map(|event| event.kind).collect::<Vec<_>>(),
                [EventKind::Allocation, EventKind::Reallocation, EventKind::Reallocation]
            );
            assert!(at_original.iter().all(|event| !event.call_stack.is_empty()));

            let in_place = at_original[1].reallocation().unwrap();
            assert_eq!(
                (
                    in_place.old_size,
                    in_place.new_size,
                    in_place.old_address.get(),
                    in_place.new_address.get()
                ),
                (17, 18, original.addr() as u64, original.addr() as u64)
            );
            let moved_resize = at_original[2].reallocation().unwrap();
            assert_eq!(
                (
                    moved_resize.old_size,
                    moved_resize.new_size,
                    moved_resize.old_address.get(),
                    moved_resize.new_address.get()
                ),
                (18, 4097, original.addr() as u64, moved.addr() as u64)
            );

            let at_moved = decoded
                .events
                .events
                .iter()
                .filter(|event| {
                    event
                        .allocation()
                        .is_some_and(|allocation| allocation.address.get() == moved.addr() as u64)
                        || event.reallocation().is_some_and(|resize| {
                            resize.old_address.get() == moved.addr() as u64 || resize.new_address.get() == moved.addr() as u64
                        })
                })
                .collect::<Vec<_>>();
            assert_eq!(
                at_moved.iter().map(|event| event.kind).collect::<Vec<_>>(),
                [EventKind::Reallocation, EventKind::Deallocation]
            );
            assert_eq!(at_moved[0].reallocation(), Some(moved_resize));
            assert_eq!(at_moved[1].allocation().unwrap().size, 4097);
            assert!(at_moved.iter().all(|event| !event.call_stack.is_empty()));
        });
    }
}

#[test]
fn disabled_and_failed_operations_emit_nothing_but_enabled_resizes_and_frees_do() {
    let _lock = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    seismograph::recorder(Configuration::default());
    let layout = Layout::from_size_align(17, 8).unwrap();
    // SAFETY: Nonzero valid requests; failed allocations are never freed.
    unsafe {
        let pointer = Rallocator.alloc(layout);
        assert!(!pointer.is_null());
        let _recording = Recording::start();
        assert_eq!(Rallocator.realloc(pointer, layout, 17), pointer);
        with_allocations_at(pointer, |records| assert!(records.is_empty()));
        let resized = Rallocator.realloc(pointer, layout, 18);
        assert_eq!(resized, pointer);
        Rallocator.dealloc(resized, Layout::from_size_align(18, 8).unwrap());
        let too_large = Layout::from_size_align((1_usize << 46) + 1, 8).unwrap();
        assert!(Rallocator.alloc(too_large).is_null());
        assert!(Rallocator.alloc_zeroed(too_large).is_null());
        with_allocations_at(std::ptr::null_mut(), |records| assert!(records.is_empty()));
        with_operations_at(pointer, |records| {
            assert_eq!(
                records.iter().map(|event| event.kind).collect::<Vec<_>>(),
                [EventKind::Reallocation, EventKind::Deallocation]
            );
            let resize = records[0].reallocation().unwrap();
            assert_eq!((resize.old_size, resize.new_size), (17, 18));
            assert_eq!(records[1].allocation().unwrap().size, 18);
        });
    }
}

#[test]
fn snapshot_source_allocations_do_not_recurse_and_owned_values_outlive_capture() {
    static ALLOCATED: std::sync::atomic::AtomicPtr<u8> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
    static ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static SOURCE: seismograph::snapshot::Source = seismograph::snapshot::Source::new(
        seismograph::snapshot::SourceId::new(0x1234_5678),
        "allocator-recursion-test",
        1,
        |_context| {
            if !ACTIVE.load(std::sync::atomic::Ordering::Acquire) {
                return seismograph::snapshot::SourceData::copy_from(b"inactive");
            }
            let value = Box::new([19_u8; 397]);
            let pointer = Box::into_raw(value).cast::<u8>();
            ALLOCATED.store(pointer, std::sync::atomic::Ordering::Release);
            seismograph::snapshot::SourceData::copy_from(b"source")
        },
    );
    let _lock = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let _recording = Recording::start();
    seismograph::snapshot::register_source(&SOURCE);
    let activation = SourceActivation::start(&ACTIVE, &ALLOCATED);
    // This call intentionally exercises snapshot's own source-callback suppression.
    let snapshot = seismograph::snapshot(seismograph::snapshot::SnapshotOptions::default()).unwrap();
    let pointer = ALLOCATED.swap(std::ptr::null_mut(), std::sync::atomic::Ordering::AcqRel);
    assert!(!pointer.is_null());
    // SAFETY: The callback created this unique Box and published its pointer.
    // The atomic swap gives this scope sole ownership of that pointer.
    let value = unsafe { Box::from_raw(pointer.cast::<[u8; 397]>()) };
    let address = pointer.expose_provenance();
    drop(activation);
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
