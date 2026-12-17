// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Event location capture, Location representation, and snapshot wire encoding.

use std::collections::HashSet;
use std::panic::Location as PanicLocation;
use std::sync::Mutex;

use seismograph::Location;
use seismograph::recorder::event::{EventClass, EventKind, ObjectId, Record};
use seismograph::recorder::{Configuration, EventBufferCapacity, Policy};
use seismograph::snapshot::{self, SnapshotOptions};

// Wrapping `std::alloc::System` in a custom `#[global_allocator]` triggers a known
// Windows Miri Stacked Borrows false positive in `std::sys::alloc::windows::dealloc`
// for over-aligned allocations inside libtest. Keep native global-allocator tracking
// out of Miri while still exercising the other location tests under Miri.
mod tracking_allocator {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use seismograph::recorder::event::EventClass;

    struct TrackingAllocator;

    thread_local! {
        pub(super) static TRACK_ALLOCATIONS: Cell<bool> = const { Cell::new(false) };
    }

    pub(super) static OBSERVED_ALLOCS: AtomicUsize = AtomicUsize::new(0);
    pub(super) static OBSERVED_DEALLOCS: AtomicUsize = AtomicUsize::new(0);

    #[global_allocator]
    #[cfg(not(miri))]
    static ALLOCATOR: TrackingAllocator = TrackingAllocator;

    // SAFETY: delegates directly to `std::alloc::System` and only reads a const-initialized
    // thread-local flag plus recorder atomics when tracking is enabled.
    unsafe impl GlobalAlloc for TrackingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            // SAFETY: forwards caller's valid layout directly to the system allocator.
            let ptr = unsafe { System.alloc(layout) };
            if TRACK_ALLOCATIONS.try_with(Cell::get).unwrap_or(false) && seismograph::recorder::is_enabled(EventClass::Allocation) {
                OBSERVED_ALLOCS.fetch_add(1, Ordering::Relaxed);
            }
            ptr
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            if TRACK_ALLOCATIONS.try_with(Cell::get).unwrap_or(false) && seismograph::recorder::is_enabled(EventClass::Allocation) {
                OBSERVED_DEALLOCS.fetch_add(1, Ordering::Relaxed);
            }
            // SAFETY: forwards caller's valid pointer and layout directly to the system allocator.
            unsafe { System.dealloc(ptr, layout) };
        }
    }

    pub(super) struct StopTracking;

    impl Drop for StopTracking {
        fn drop(&mut self) {
            TRACK_ALLOCATIONS.with(|flag| flag.set(false));
        }
    }
}

static SNAPSHOTS: Mutex<()> = Mutex::new(());

struct StopRecording;

impl Drop for StopRecording {
    fn drop(&mut self) {
        seismograph::recorder(Configuration::default());
    }
}

#[expect(clippy::unwrap_used, reason = "test helper expects valid snapshot capture and decoding")]
fn captured() -> snapshot::DecodedSnapshot {
    let snapshot = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    snapshot::decode(snapshot.as_bytes()).unwrap()
}

#[test]
fn location_converts_from_static_and_matches_owned_coordinates() {
    use std::hash::{DefaultHasher, Hash, Hasher};

    let caller = PanicLocation::caller();
    let other_caller = PanicLocation::caller();
    let from_static = Location::from(caller);
    let other_static = Location::from(other_caller);
    let owned = Location::new(caller.file(), caller.line(), caller.column());
    let different = Location::new(caller.file(), caller.line() + 1, caller.column());

    assert_eq!(from_static.file(), caller.file());
    assert_eq!(from_static.line(), caller.line());
    assert_eq!(from_static.column(), caller.column());
    assert_eq!(from_static, Location::from_static(caller));
    assert_ne!(from_static, other_static);
    assert_eq!(owned, owned.clone());
    assert_ne!(owned, different);
    assert_eq!(from_static, owned);
    assert_ne!(from_static, different);
    assert!(from_static < different);
    assert_eq!(
        from_static.to_string(),
        format!("{}:{}:{}", caller.file(), caller.line(), caller.column())
    );
    assert_eq!(owned.to_string(), from_static.to_string());
    assert_eq!(format!("{from_static:?}"), format!("{owned:?}"));

    let hash_of = |location: &Location| {
        let mut hasher = DefaultHasher::new();
        location.hash(&mut hasher);
        hasher.finish()
    };
    assert_eq!(hash_of(&from_static), hash_of(&owned));
    assert_ne!(hash_of(&from_static), hash_of(&different));

    let mut set = HashSet::new();
    set.insert(from_static);
    assert!(set.contains(&owned));
}

#[test]
fn event_locations_are_retained_per_record_without_backtraces() {
    let _snapshots = SNAPSHOTS.lock().unwrap();
    let _stop = StopRecording;
    let first_location = PanicLocation::caller();
    let second_location = PanicLocation::caller();
    seismograph::recorder(
        Configuration::new()
            .general_events(Policy::enabled())
            .arc_dereferences(Policy::enabled())
            .event_capacity_per_thread(EventBufferCapacity::new(64)),
    );

    for _ in 0..2 {
        seismograph::record(EventClass::General, || {
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)).location(first_location))
        });
    }
    let owned_location = Location::new("src/dynamic.rs", 99, 3);
    seismograph::record(EventClass::General, || {
        Some(Record::object(EventKind::MutexRelease, ObjectId::new(1)).location(owned_location.clone()))
    });
    seismograph::record(EventClass::General, || {
        Some(Record::object(EventKind::MutexRelease, ObjectId::new(1)))
    });
    seismograph::record(EventClass::ArcDereference, || {
        Some(Record::object(EventKind::ArcDeref, ObjectId::new(1)).location(second_location))
    });
    let enabled = captured();
    assert_eq!(enabled.events.events[0].location, Some(Location::from(first_location)));
    assert_eq!(enabled.events.events[1].location, Some(Location::from(first_location)));
    assert_eq!(enabled.events.events[2].location, Some(owned_location));
    assert_eq!(enabled.events.events[3].location, None);
    assert_eq!(enabled.events.events[4].location, Some(Location::from(second_location)));
    assert!(enabled.events.events.iter().all(|event| event.call_stack.is_empty()));

    let from_thread = PanicLocation::caller();
    std::thread::spawn(move || {
        seismograph::record(EventClass::General, || {
            Some(Record::object(EventKind::MutexContention, ObjectId::new(2)).location(from_thread))
        });
    })
    .join()
    .unwrap();
    let exited = captured();
    let event = exited
        .events
        .events
        .iter()
        .find(|event| event.kind == EventKind::MutexContention)
        .unwrap();
    assert_eq!(event.location, Some(Location::from(from_thread)));
}

#[cfg(feature = "test-util")]
#[test]
fn snapshot_codec_round_trips_mixed_static_and_owned_locations() {
    use seismograph::recorder::event::{Event, EventClock, EventSequence, EventTimestamp, Events};
    use seismograph::recorder::thread::ThreadId;

    let caller = PanicLocation::caller();
    let static_loc = Location::from(caller);
    let owned_same = Location::new(caller.file(), caller.line(), caller.column());
    let second_loc = Location::new("src/work.rs", 42, 7);
    let make_event = |sequence, location: Option<Location>| {
        let event = Event::new(
            ThreadId::new(1),
            EventSequence::new(sequence),
            EventKind::MutexAccess,
            ObjectId::new(sequence),
        )
        .timestamp(EventTimestamp::from_ticks(sequence));
        match location {
            Some(location) => event.location(location),
            None => event,
        }
    };
    let model = snapshot::DecodedSnapshot::new().events(Events::new().clock(EventClock::CURRENT).events(vec![
        make_event(1, Some(static_loc)),
        make_event(2, Some(owned_same)),
        make_event(3, None),
        make_event(4, Some(second_loc.clone())),
        make_event(5, Some(second_loc)),
    ]));

    let encoded = snapshot::test_util::encode(&model).unwrap();
    let decoded = snapshot::decode(encoded.as_bytes()).unwrap();
    assert_eq!(decoded, model);
}

#[cfg_attr(
    miri,
    ignore = "allocation counting wraps the global System allocator and triggers Windows Miri libtest teardown failures; native and cargo careful retain the measurement"
)]
#[test]
fn owned_location_creation_and_drop_are_suppressed_from_allocation_recording() {
    use std::sync::atomic::Ordering;

    use tracking_allocator::{OBSERVED_ALLOCS, OBSERVED_DEALLOCS, StopTracking, TRACK_ALLOCATIONS};

    let _snapshots = SNAPSHOTS.lock().unwrap();
    let _stop = StopRecording;
    seismograph::recorder(Configuration::new().allocations(Policy::enabled()));
    // Prime TLS before tracking so the first access inside the allocator does not initialize TLS.
    let _ = seismograph::recorder::is_enabled(EventClass::Allocation);

    OBSERVED_ALLOCS.store(0, Ordering::Relaxed);
    OBSERVED_DEALLOCS.store(0, Ordering::Relaxed);
    TRACK_ALLOCATIONS.with(|flag| flag.set(true));
    let _stop_tracking = StopTracking;

    let owned = Location::new("src/suppressed.rs", 12, 3);
    assert_eq!(OBSERVED_ALLOCS.load(Ordering::Relaxed), 0);
    drop(owned);
    assert_eq!(OBSERVED_DEALLOCS.load(Ordering::Relaxed), 0);

    let boxed = std::hint::black_box(Box::new([1_u8; 64]));
    assert!(OBSERVED_ALLOCS.load(Ordering::Relaxed) > 0);
    drop(boxed);
    assert!(OBSERVED_DEALLOCS.load(Ordering::Relaxed) > 0);
}
