// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Waker slot events use the slot's address and follow stored, woken and taken wakers.

#![cfg(not(miri))]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Once};
use std::task::{Wake, Waker};

use performables::sync::waker::AtomicWaker;
use seismograph::recorder::event::{EventKind, ObjectId};
use seismograph::recorder::{Configuration, EventBufferCapacity, Policy};

fn record() {
    static CONFIGURE: Once = Once::new();
    // A new configuration restarts the process-wide session, so configure it once.
    CONFIGURE.call_once(|| {
        seismograph::recorder(
            Configuration::default()
                .general_events(Policy::enabled())
                .event_capacity_per_thread(EventBufferCapacity::new(1024)),
        );
    });
}

// Each test runs on its own thread, so this thread's recorder holds only its events.
#[expect(clippy::unwrap_used, reason = "a failed recorder capture is a test harness failure")]
fn kinds(slot: &AtomicWaker) -> Vec<EventKind> {
    let id = ObjectId::from_ptr(std::ptr::from_ref(slot));
    seismograph::recorder::current_thread_events()
        .unwrap()
        .into_iter()
        .filter(|event| event.object_id() == Some(id))
        .map(|event| event.kind)
        .collect()
}

// Counts its wakes. Each instance is a separate task.
#[derive(Default)]
struct Task(AtomicUsize);

impl Wake for Task {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn stored_wakers_and_delivered_wakes_record_events() {
    record();
    let slot = AtomicWaker::new();
    let (first_task, second_task) = (Arc::new(Task::default()), Arc::new(Task::default()));
    let first = Waker::from(Arc::clone(&first_task));
    let second = Waker::from(Arc::clone(&second_task));

    // No waker is stored, so the wake and the take have nothing to deliver.
    slot.wake();
    assert!(slot.take().is_none());
    slot.register(&first);
    // The stored waker already wakes this task, so the slot keeps it.
    slot.register(&first);
    slot.register(&second);
    slot.wake();
    slot.wake();
    slot.register(&first);
    drop(slot.take().unwrap());

    assert_eq!(
        kinds(&slot),
        [
            EventKind::WakerRegister,
            EventKind::WakerRegister,
            EventKind::WakerWake,
            EventKind::WakerRegister,
            EventKind::WakerTake
        ]
    );
    assert_eq!(
        (first_task.0.load(Ordering::Relaxed), second_task.0.load(Ordering::Relaxed)),
        (0, 1)
    );
}

// Registers itself again from inside its own wake.
struct RegisterOnWake(Arc<AtomicWaker>);

impl Wake for RegisterOnWake {
    fn wake(self: Arc<Self>) {
        let slot = Arc::clone(&self.0);
        slot.register(&Waker::from(self));
    }
}

#[test]
fn a_wake_is_recorded_before_the_events_of_the_woken_task() {
    record();
    let slot = Arc::new(AtomicWaker::new());
    slot.register(&Waker::from(Arc::new(RegisterOnWake(Arc::clone(&slot)))));

    slot.wake();

    assert_eq!(
        kinds(&slot),
        [EventKind::WakerRegister, EventKind::WakerWake, EventKind::WakerRegister]
    );
    // The stored waker holds the slot, so remove it to free both.
    drop(slot.take());
}
