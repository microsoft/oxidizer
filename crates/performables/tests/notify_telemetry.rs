// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Notification events use the outer object identity and live recording policy.

use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Wake, Waker};

use performables::sync::Async;
use performables::sync::notify::Notify;
use seismograph::recorder::event::{EventKind, ObjectId};
use seismograph::recorder::{Configuration, Policy};
use seismograph::snapshot::{SnapshotOptions, decode};

/// Serializes recorder use within this integration-test executable.
static RECORDING: Mutex<()> = Mutex::new(());

/// Restores recorder configuration before releasing exclusive test access.
///
/// The guard exists before recorder mutation and stays held through both
/// scenarios in the test.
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
fn notifications_have_distinct_stable_events_and_live_recording() {
    let recording = RecordingGuard::disabled();
    let notify = Box::new(Notify::<Async>::new());
    let id = ObjectId::from_ptr(std::ptr::from_ref(&*notify).cast::<()>());
    let mut wait = pin!(notify.wait_async());
    let mut cx = Context::from_waker(Waker::noop());
    assert!(wait.as_mut().poll(&mut cx).is_pending());
    recording.enable();
    notify.notify_one();
    assert_eq!(wait.as_mut().poll(&mut cx), Poll::Ready(()));
    let mut pending = notify.wait_async();
    assert!(!pending.enable());
    drop(pending);
    let encoded = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    let kinds = decode(encoded.as_bytes())
        .unwrap()
        .events
        .events
        .into_iter()
        .filter(|event| event.object_id() == Some(id))
        .map(|event| event.kind)
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [EventKind::NotifySignal, EventKind::NotifyAccess, EventKind::NotifyContention]
    );
    reentrant_delivery_records_signal_before_access();
}

struct ReentrantWait(Mutex<Pin<Box<dyn Future<Output = ()> + Send>>>);

impl Wake for ReentrantWait {
    #[expect(clippy::unwrap_used, reason = "a poisoned test-future lock is a test harness failure")]
    fn wake(self: Arc<Self>) {
        let mut wait = self.0.lock().unwrap();
        assert!(wait.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_ready());
    }
}

#[expect(
    clippy::unwrap_used,
    reason = "test helper follows the surrounding test's assertion and snapshot checks"
)]
fn reentrant_delivery_records_signal_before_access() {
    let notify = Arc::new(Notify::<Async>::new());
    let id = ObjectId::from_ptr(Arc::as_ptr(&notify).cast::<()>());
    let wait = Arc::new(ReentrantWait(Mutex::new(Box::pin({
        let notify = Arc::clone(&notify);
        async move { notify.wait_async().await }
    }))));
    let waker = Waker::from(Arc::clone(&wait));
    assert!(wait.0.lock().unwrap().as_mut().poll(&mut Context::from_waker(&waker)).is_pending());

    notify.notify_one();

    let encoded = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    let kinds = decode(encoded.as_bytes())
        .unwrap()
        .events
        .events
        .into_iter()
        .filter(|event| event.object_id() == Some(id))
        .map(|event| event.kind)
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [EventKind::NotifyContention, EventKind::NotifySignal, EventKind::NotifyAccess]
    );
}
