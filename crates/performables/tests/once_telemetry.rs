// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Once-cell events, including unused-initializer destruction before access.

#![cfg(not(miri))]

use std::cell::Cell;
use std::future::{Ready, poll_fn, ready};
use std::pin::pin;
use std::sync::{Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

use performables::sync::Async;
use performables::sync::once::OnceLock;
use seismograph::recorder::event::{EventClass, EventKind, ObjectId, Record};
use seismograph::recorder::{Configuration, EventBufferCapacity, Policy};
use seismograph::snapshot::{SnapshotOptions, decode};

/// Serializes recorder use within this integration-test executable.
static RECORDING: Mutex<()> = Mutex::new(());

/// Restores recorder configuration before releasing exclusive test access.
///
/// The mutex stays held through snapshot decoding and event assertions.
struct RecordingGuard {
    _lock: MutexGuard<'static, ()>,
}

impl RecordingGuard {
    fn start() -> Self {
        let guard = Self {
            _lock: RECORDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
        };
        seismograph::recorder(
            Configuration::default()
                .general_events(Policy::enabled())
                .event_capacity_per_thread(EventBufferCapacity::new(64)),
        );
        guard
    }
}

impl Drop for RecordingGuard {
    fn drop(&mut self) {
        seismograph::recorder(Configuration::default());
    }
}

struct RecordOnDrop(ObjectId);

impl Drop for RecordOnDrop {
    fn drop(&mut self) {
        seismograph::record(EventClass::General, || Some(Record::object(EventKind::ArcDrop, self.0)));
    }
}

#[test]
fn initialized_access_drops_the_unused_initializer_before_recording_access() {
    let _recording = RecordingGuard::start();
    let once = Box::new(OnceLock::<_>::from(7_u64));
    let id = ObjectId::from_ptr(std::ptr::from_ref(&*once).cast::<()>());
    let captured = RecordOnDrop(id);
    let value = *once.get_or_init(move || {
        drop(captured);
        panic!("an initialized cell must not invoke its initializer");
    });
    let encoded = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    let events = decode(encoded.as_bytes())
        .unwrap()
        .events
        .events
        .into_iter()
        .filter(|event| event.object_id() == Some(id))
        .map(|event| event.kind)
        .collect::<Vec<_>>();
    assert_eq!((value, events), (7, vec![EventKind::ArcDrop, EventKind::OnceAccess]));
}

#[test]
fn async_once_lock_records_one_contention_per_waiting_call_and_each_access() {
    let _recording = RecordingGuard::start();
    let cell = Box::new(OnceLock::<_, Async>::new());
    let stored = Box::new(OnceLock::<_, Async>::new());
    let cell_id = ObjectId::from_ptr(std::ptr::from_ref(&*cell).cast::<()>());
    let stored_id = ObjectId::from_ptr(std::ptr::from_ref(&*stored).cast::<()>());
    let gate = Cell::new(false);
    let mut context = Context::from_waker(Waker::noop());
    let mut first = pin!(cell.get_or_init_async(|| poll_fn(|_| if gate.get() { Poll::Ready(7_u64) } else { Poll::Pending })));
    let mut second = pin!(cell.get_or_init_async(|| ready(9)));
    assert_eq!(cell.get(), None);
    assert!(first.as_mut().poll(&mut context).is_pending());
    for _ in 0..3 {
        assert!(second.as_mut().poll(&mut context).is_pending());
    }
    gate.set(true);
    assert_eq!(first.as_mut().poll(&mut context), Poll::Ready(&7));
    assert_eq!(second.as_mut().poll(&mut context), Poll::Ready(&7));
    // As with OnceLock, the unused initializer drops before the access event.
    let captured = RecordOnDrop(cell_id);
    let mut unused = pin!(cell.get_or_init_async(move || -> Ready<u64> {
        drop(captured);
        unreachable!("a stored value makes the initializer unnecessary");
    }));
    assert_eq!(unused.as_mut().poll(&mut context), Poll::Ready(&7));
    assert_eq!(cell.set(11), Err(11));
    assert_eq!(cell.get(), Some(&7));
    stored.set(13_u64).unwrap();
    assert_eq!(stored.set(17), Err(17));
    let encoded = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    let events = decode(encoded.as_bytes()).unwrap().events.events;
    let kinds = |id: ObjectId| {
        events
            .iter()
            .filter(|event| event.object_id() == Some(id))
            .map(|event| event.kind)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        kinds(cell_id),
        [
            EventKind::OnceContention,
            EventKind::OnceInitialize,
            EventKind::OnceAccess,
            EventKind::OnceAccess,
            EventKind::ArcDrop,
            EventKind::OnceAccess,
            EventKind::OnceAccess
        ]
    );
    assert_eq!(kinds(stored_id), [EventKind::OnceInitialize]);
}

#[test]
fn async_once_lock_records_one_initialization_when_set_wins_over_a_running_initializer() {
    let _recording = RecordingGuard::start();
    let cell = Box::new(OnceLock::<_, Async>::new());
    let id = ObjectId::from_ptr(std::ptr::from_ref(&*cell).cast::<()>());
    let gate = Cell::new(false);
    let mut context = Context::from_waker(Waker::noop());
    let mut running = pin!(cell.get_or_init_async(|| poll_fn(|_| if gate.get() { Poll::Ready(7_u64) } else { Poll::Pending })));
    assert!(running.as_mut().poll(&mut context).is_pending());
    cell.set(9).unwrap();
    gate.set(true);
    // The cell drops the initializer's value, so only `set` records an initialization.
    assert_eq!(running.as_mut().poll(&mut context), Poll::Ready(&9));
    let encoded = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    let events = decode(encoded.as_bytes())
        .unwrap()
        .events
        .events
        .into_iter()
        .filter(|event| event.object_id() == Some(id))
        .map(|event| event.kind)
        .collect::<Vec<_>>();
    assert_eq!(events, [EventKind::OnceInitialize, EventKind::OnceAccess]);
}
