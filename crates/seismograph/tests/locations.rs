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
