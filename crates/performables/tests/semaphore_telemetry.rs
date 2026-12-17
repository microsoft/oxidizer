// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Semaphore events use the semaphore's address and count the permits that go back.

use std::pin::{Pin, pin};
use std::sync::{Arc as StdArc, Mutex, MutexGuard};
use std::task::{Context, Poll, Wake, Waker};

use performables::arc::Arc;
use performables::sync::semaphore::{Semaphore, SemaphoreAcquireOwned};
use performables::sync::{Async, Mode};
use seismograph::recorder::event::{EventKind, ObjectId};
use seismograph::recorder::{Configuration, EventBufferCapacity, Policy};

const ACCESS: (EventKind, Option<u64>) = (EventKind::SemaphoreAccess, None);
const CONTENTION: (EventKind, Option<u64>) = (EventKind::SemaphoreContention, None);

const fn release(permits: u64) -> (EventKind, Option<u64>) {
    (EventKind::SemaphoreRelease, Some(permits))
}

/// Serializes recorder use within this integration-test executable.
static RECORDING: Mutex<()> = Mutex::new(());

/// Restores recorder configuration before releasing exclusive test access.
///
/// `Drop` runs before `_lock` drops, after all event assertions complete.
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
    guard
}

impl Drop for RecordingGuard {
    fn drop(&mut self) {
        seismograph::recorder(Configuration::default());
    }
}

// Each test runs on its own thread, so this thread's recorder holds only its
// events. An `Arc` around the semaphore records its own events with the same
// address, so only semaphore events count.
#[expect(clippy::unwrap_used, reason = "a failed recorder capture is a test harness failure")]
fn events<M: Mode>(semaphore: &Semaphore<M>) -> Vec<(EventKind, Option<u64>)> {
    let id = ObjectId::from_ptr(std::ptr::from_ref(semaphore));
    seismograph::recorder::current_thread_events()
        .unwrap()
        .into_iter()
        .filter(|event| {
            event.object_id() == Some(id)
                && matches!(
                    event.kind,
                    EventKind::SemaphoreAccess | EventKind::SemaphoreContention | EventKind::SemaphoreRelease
                )
        })
        .map(|event| (event.kind, event.measurement()))
        .collect()
}

// Both modes record the same events while no acquisition waits.
#[expect(clippy::unwrap_used, reason = "the test arranges a free permit before it takes one")]
fn acquisitions_record_access_or_contention_and_releases_count_permits<M: Mode>() {
    let _recording = record();
    let semaphore = Semaphore::<M>::new(1);

    let permit = semaphore.try_acquire().unwrap();
    assert!(semaphore.try_acquire().is_none());
    drop(permit);
    semaphore.add_permits(2);
    // A forgotten permit does not go back, so it records no release.
    semaphore.acquire().forget();
    drop(semaphore.acquire());

    assert_eq!(
        events(&semaphore),
        [ACCESS, CONTENTION, release(1), release(2), ACCESS, ACCESS, release(1)]
    );
}

#[test]
fn blocking_acquisitions_record_access_or_contention_and_releases_count_permits() {
    acquisitions_record_access_or_contention_and_releases_count_permits::<performables::sync::Sync>();
}

#[test]
fn async_acquisitions_record_access_or_contention_and_releases_count_permits() {
    acquisitions_record_access_or_contention_and_releases_count_permits::<Async>();
}

#[test]
fn a_waiting_acquisition_records_contention_once_and_access_when_it_completes() {
    let _recording = record();
    let semaphore = Arc::new(Semaphore::<Async>::new(1));
    let mut context = Context::from_waker(Waker::noop());

    let held = Semaphore::try_acquire_owned(&semaphore).unwrap();
    let mut waiting = pin!(Semaphore::acquire_owned_async(&semaphore));
    for _ in 0..3 {
        assert!(waiting.as_mut().poll(&mut context).is_pending());
    }
    drop(held);
    let Poll::Ready(permit) = waiting.as_mut().poll(&mut context) else {
        panic!("the released permit must go to the waiting acquisition");
    };
    permit.forget();
    assert!(Semaphore::try_acquire_owned(&semaphore).is_none());

    assert_eq!(events(&semaphore), [ACCESS, CONTENTION, release(1), ACCESS, CONTENTION]);
}

#[test]
fn a_dropped_future_passes_its_granted_permit_on_without_events() {
    let _recording = record();
    let semaphore = Semaphore::<Async>::new(1);
    let mut context = Context::from_waker(Waker::noop());

    let held = semaphore.try_acquire().unwrap();
    let mut first = Box::pin(semaphore.acquire_async());
    let mut second = Box::pin(semaphore.acquire_async());
    assert!(first.as_mut().poll(&mut context).is_pending());
    assert!(second.as_mut().poll(&mut context).is_pending());
    // The release grants the permit to `first`, which passes it to `second`.
    drop(held);
    drop(first);
    let Poll::Ready(permit) = second.as_mut().poll(&mut context) else {
        panic!("the dropped future must pass its permit to the next acquisition");
    };
    drop(permit);

    assert_eq!(events(&semaphore), [ACCESS, CONTENTION, CONTENTION, release(1), ACCESS, release(1)]);
}

// Completes the stored acquisition from inside its own wake.
struct CompleteOnWake(Mutex<Option<Pin<Box<SemaphoreAcquireOwned>>>>);

impl Wake for CompleteOnWake {
    #[expect(clippy::unwrap_used, reason = "the test stores the acquisition before it adds the permit")]
    fn wake(self: StdArc<Self>) {
        let mut acquisition = self.0.lock().unwrap().take().unwrap();
        // A pending acquisition records no access, so the test detects it.
        if let Poll::Ready(permit) = acquisition.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            permit.forget();
        }
    }
}

#[test]
fn a_release_is_recorded_before_the_acquisition_that_it_wakes() {
    let _recording = record();
    let semaphore = Arc::new(Semaphore::<Async>::new(0));
    let completion = StdArc::new(CompleteOnWake(Mutex::new(None)));
    let waker = Waker::from(StdArc::clone(&completion));
    let mut acquisition = Box::pin(Semaphore::acquire_owned_async(&semaphore));
    assert!(acquisition.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
    *completion.0.lock().unwrap() = Some(acquisition);

    semaphore.add_permits(1);

    assert!(completion.0.lock().unwrap().is_none());
    assert_eq!(events(&semaphore), [CONTENTION, release(1), ACCESS]);
}
