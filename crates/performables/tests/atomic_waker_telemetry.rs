// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Waker slot events use the slot's address and follow stored, woken and taken wakers.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{RawWaker, RawWakerVTable, Wake, Waker};

use performables::sync::waker::AtomicWaker;
use seismograph::recorder::event::{EventKind, ObjectId};
use seismograph::recorder::{Configuration, EventBufferCapacity, Policy};

/// Serializes recorder use within this integration-test executable.
static RECORDING: Mutex<()> = Mutex::new(());

/// Restores recorder configuration before releasing exclusive test access.
///
/// `Drop` runs before `_lock` drops, so configuration and assertions complete
/// before another recorder test can begin.
struct RecordingGuard {
    _lock: MutexGuard<'static, ()>,
}

fn record() -> RecordingGuard {
    let guard = RecordingGuard {
        _lock: RECORDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
    };
    seismograph::recorder(
        Configuration::default()
            .general_events(Policy::enabled())
            .event_capacity_per_thread(EventBufferCapacity::new(if cfg!(miri) { 64 } else { 1024 })),
    );
    _ = seismograph::snapshot(
        seismograph::snapshot::SnapshotOptions::default().event_buffers(seismograph::snapshot::EventBufferDisposition::Release),
    )
    .expect("releasing recorder event buffers before a test must succeed");
    guard
}

impl Drop for RecordingGuard {
    fn drop(&mut self) {
        seismograph::recorder(Configuration::default());
    }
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

/// Creates a waker whose clones share a stable identity and the task's wake count.
fn controlled_waker(task: &Arc<Task>) -> Waker {
    let data = Arc::into_raw(Arc::clone(task)).cast::<()>();
    // SAFETY: CONTROLLED owns one strong reference for every raw waker it creates.
    unsafe { Waker::from_raw(RawWaker::new(data, &CONTROLLED)) }
}

/// Clones a controlled waker while retaining its shared task and vtable identity.
unsafe fn controlled_clone(data: *const ()) -> RawWaker {
    // SAFETY: a controlled raw waker always receives its data from `Arc::into_raw`.
    unsafe { Arc::increment_strong_count(data.cast::<Task>()) };
    RawWaker::new(data, &CONTROLLED)
}

/// Consumes a controlled waker and records its wake.
unsafe fn controlled_wake(data: *const ()) {
    // SAFETY: a consuming wake owns one strong reference created by `controlled_waker`.
    let task = unsafe { Arc::from_raw(data.cast::<Task>()) };
    task.0.fetch_add(1, Ordering::Relaxed);
}

/// Records a wake while retaining the controlled waker's strong reference.
unsafe fn controlled_wake_by_ref(data: *const ()) {
    // SAFETY: the controlled waker keeps the referenced task alive during this call.
    unsafe { &*data.cast::<Task>() }.0.fetch_add(1, Ordering::Relaxed);
}

/// Releases the strong reference owned by a controlled raw waker.
unsafe fn controlled_drop(data: *const ()) {
    // SAFETY: every controlled raw waker releases exactly the reference it owns.
    drop(unsafe { Arc::from_raw(data.cast::<Task>()) });
}

/// Defines the stable identity used by controlled test wakers.
static CONTROLLED: RawWakerVTable = RawWakerVTable::new(controlled_clone, controlled_wake, controlled_wake_by_ref, controlled_drop);

#[test]
fn stored_wakers_and_delivered_wakes_record_events() {
    let _recording = record();
    let slot = AtomicWaker::new();
    let prior_events = kinds(&slot).len();
    let (first_task, second_task) = (Arc::new(Task::default()), Arc::new(Task::default()));
    let first = controlled_waker(&first_task);
    let second = controlled_waker(&second_task);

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

    let expected = [
        EventKind::WakerRegister,
        EventKind::WakerRegister,
        EventKind::WakerWake,
        EventKind::WakerRegister,
        EventKind::WakerTake,
    ];
    assert_eq!(&kinds(&slot)[prior_events..], expected);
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
    let _recording = record();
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
