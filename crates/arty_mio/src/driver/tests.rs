// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc as StdArc, mpsc};
use std::task::{Wake, Waker};
use std::time::Duration;

use mio::net::UdpSocket;
use mio::{Events, Poll, Token};
use observed::Sink;
use performables::arc::Arc;

use super::poll_wake::PollWake;
use super::primary::{PrimaryDriver, poll_timeout, poll_with};
use super::secondary::{
    SecondaryDriver, SecondaryShared, drain_secondary_events, receive_started, record_runtime_result, start_secondary, wait_for_finished,
};
use super::{COMPLETION_BUDGET, DriverMode, EVENT_CAPACITY, PollWakeDeactivation, ShutdownCleanup};
use crate::worker::WorkerState;

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_background_failure_becomes_driver_error() {
    let (mut driver, poll_waker, registry) = SecondaryDriver::new().unwrap();
    let worker = Arc::new(WorkerState::new(
        std::thread::current().id(),
        registry,
        Waker::noop().clone(),
        Sink::noop(),
    ));
    driver.attach(Arc::clone(&worker));
    driver.shared.fail(std::io::Error::other("scripted first poll failure"));
    driver.shared.fail(std::io::Error::other("scripted later poll failure"));

    let error = driver.execute_cycle(&worker).unwrap_err();
    assert!(error.to_string().starts_with("scripted first poll failure"));

    worker.close_registrations();
    driver.shutdown(&poll_waker, &worker).unwrap();
    poll_waker.deactivate();
}

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_shutdown_returns_the_worker_first_cause() {
    let (driver, poll_waker, registry) = SecondaryDriver::new().unwrap();
    let worker = Arc::new(WorkerState::new(
        std::thread::current().id(),
        registry,
        Waker::noop().clone(),
        Sink::noop(),
    ));
    driver.attach(Arc::clone(&worker));
    driver.shared.fail(std::io::Error::other("scripted first shutdown failure"));
    driver.shared.fail(std::io::Error::other("scripted later shutdown failure"));

    worker.close_registrations();
    let error = driver.shutdown(&poll_waker, &worker).unwrap_err();
    assert!(error.to_string().starts_with("scripted first shutdown failure"));
    poll_waker.deactivate();
}

#[test]
fn secondary_startup_returns_the_original_error() {
    let shared = SecondaryShared::default();
    let (started_tx, started_rx) = mpsc::channel();
    started_tx
        .send(Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "scripted poll creation failure",
        )
        .into()))
        .unwrap();

    let error = receive_started(&shared, &started_rx).err().unwrap();
    assert!(error.to_string().starts_with("scripted poll creation failure"));
}

#[test]
fn secondary_startup_uses_the_shared_first_cause_when_the_channel_closes() {
    let shared = SecondaryShared::default();
    shared.record_creation_failure(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "scripted shared creation failure").into());
    let (started_tx, started_rx) = mpsc::channel();
    drop(started_tx);

    let error = receive_started(&shared, &started_rx).err().unwrap();
    assert!(error.to_string().starts_with("scripted shared creation failure"));
}

#[test]
fn secondary_startup_reports_an_unobserved_channel_close() {
    let shared = SecondaryShared::default();
    let (started_tx, started_rx) = mpsc::channel();
    drop(started_tx);

    let error = receive_started(&shared, &started_rx).err().unwrap();
    assert!(error.to_string().starts_with("the secondary Arty Mio poll thread stopped"));
}

#[test]
fn secondary_startup_preserves_the_first_shared_cause() {
    let shared = SecondaryShared::default();
    shared.record_creation_failure(std::io::Error::other("scripted first creation failure").into());
    shared.record_creation_failure(std::io::Error::other("scripted later creation failure").into());
    let (started_tx, started_rx) = mpsc::channel();
    drop(started_tx);

    let error = receive_started(&shared, &started_rx).err().unwrap();
    assert!(error.to_string().starts_with("scripted first creation failure"));
}

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_startup_reports_creation_and_send_failures() {
    let shared = SecondaryShared::default();
    let (started_tx, started_rx) = mpsc::sync_channel(1);
    let (finished_tx, finished_rx) = mpsc::channel();
    assert!(
        start_secondary(
            Err(std::io::Error::other("scripted creation failure")),
            &shared,
            &started_tx,
            &finished_tx
        )
        .is_none()
    );
    assert!(started_rx.recv().unwrap().is_err());
    finished_rx.recv().unwrap();

    let poll = Poll::new().unwrap();
    let (poll_wake, shutdown_waker) = PollWake::new_shared(poll.registry()).unwrap();
    let (started_tx, started_rx) = mpsc::sync_channel(1);
    let (finished_tx, finished_rx) = mpsc::channel();
    drop(started_rx);
    let registry = poll.registry().try_clone().unwrap();
    assert!(
        start_secondary(
            Ok((poll, StdArc::new(poll_wake), shutdown_waker, registry)),
            &shared,
            &started_tx,
            &finished_tx,
        )
        .is_none()
    );
    finished_rx.recv().unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_runtime_failure_is_retained_before_and_after_attachment() {
    let shared = SecondaryShared::default();
    record_runtime_result(Err(std::io::Error::other("scripted creation-time runtime failure").into()), &shared);
    let (started_tx, started_rx) = mpsc::channel();
    drop(started_tx);
    let error = receive_started(&shared, &started_rx).err().unwrap();
    assert!(error.to_string().starts_with("the secondary Arty Mio poll thread stopped"));

    let poll = Poll::new().unwrap();
    let owner = StdArc::new(WakeCounter::default());
    let worker = Arc::new(WorkerState::new(
        std::thread::current().id(),
        poll.registry().try_clone().unwrap(),
        Waker::from(StdArc::clone(&owner)),
        Sink::noop(),
    ));
    shared.set_worker_for_test(Arc::clone(&worker));
    record_runtime_result(Err(std::io::Error::other("scripted first runtime failure").into()), &shared);
    assert_eq!(owner.count(), 1);
    record_runtime_result(Err(std::io::Error::other("scripted later runtime failure").into()), &shared);
    assert_eq!(owner.count(), 1);
    assert!(
        worker
            .take_failure()
            .unwrap()
            .to_string()
            .starts_with("scripted first runtime failure")
    );
}

#[test]
fn secondary_shutdown_classifies_channel_completion() {
    wait_for_finished(Ok(())).unwrap();
    wait_for_finished(Err(RecvTimeoutError::Disconnected)).unwrap();
    assert!(
        wait_for_finished(Err(RecvTimeoutError::Timeout))
            .unwrap_err()
            .to_string()
            .starts_with("the secondary Arty Mio poll thread")
    );
}

#[test]
fn poll_interruption_retries_but_other_errors_propagate() {
    assert_eq!(poll_timeout(1, Duration::MAX), Some(Duration::ZERO));
    assert_eq!(poll_timeout(0, Duration::MAX), None);
    assert_eq!(poll_timeout(0, Duration::from_millis(2)), Some(Duration::from_millis(2)));
    let processed = AtomicUsize::new(0);
    poll_with(Ok(()), || {
        processed.fetch_add(1, Ordering::Relaxed);
        Ok(())
    })
    .unwrap();
    assert_eq!(processed.load(Ordering::Relaxed), 1);
    poll_with(Err(std::io::ErrorKind::Interrupted.into()), || {
        processed.fetch_add(1, Ordering::Relaxed);
        Ok(())
    })
    .unwrap();
    assert_eq!(processed.load(Ordering::Relaxed), 1);
    assert!(
        poll_with(Err(std::io::Error::other("scripted poll failure")), || Ok(()))
            .unwrap_err()
            .to_string()
            .starts_with("scripted poll failure")
    );
}

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn poll_wake_by_value_wakes_and_deactivation_is_latched() {
    let mut poll = Poll::new().unwrap();
    let mut events = Events::with_capacity(1);
    let (wake, _native) = PollWake::new_shared(poll.registry()).unwrap();
    let wake = StdArc::new(wake);
    Waker::from(StdArc::clone(&wake)).wake();
    poll.poll(&mut events, Some(Duration::ZERO)).unwrap();
    assert_eq!(events.iter().count(), 1);

    wake.deactivate();
    wake.wake_poll();
    poll.poll(&mut events, Some(Duration::ZERO)).unwrap();
    assert_eq!(events.iter().count(), 0);
}

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_helper_panic_resumes_during_shutdown() {
    let (panic_tx, panic_rx) = mpsc::channel();
    let owner_waker = Waker::from(StdArc::new(PanickingWake(panic_tx)));
    let (driver, poll_waker, registry) = SecondaryDriver::new().unwrap();
    let worker = Arc::new(WorkerState::new(std::thread::current().id(), registry, owner_waker, Sink::noop()));
    driver.attach(Arc::clone(&worker));

    let mut receiver = UdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    worker
        .registry()
        .register(&mut receiver, Token(0), mio::Interest::READABLE)
        .unwrap();
    let sender = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    sender.send_to(&[1], receiver.local_addr().unwrap()).unwrap();
    panic_rx.recv().unwrap();

    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = driver.shutdown(&poll_waker, &worker);
    }));
    assert!(panic.is_err());
    poll_waker.deactivate();
}

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn primary_full_capacity_batch_yields_after_each_budget() {
    let poll = Poll::new().unwrap();
    let owner = StdArc::new(WakeCounter::default());
    let worker = Arc::new(WorkerState::new(
        std::thread::current().id(),
        poll.registry().try_clone().unwrap(),
        Waker::from(StdArc::clone(&owner)),
        Sink::noop(),
    ));
    let mut driver = PrimaryDriver::new(poll);
    driver.pending.extend(std::iter::repeat_n(wake_event(), EVENT_CAPACITY));

    for remaining in [768, 512, 256, 0] {
        driver.execute_cycle(&worker, Duration::ZERO).unwrap();
        assert_eq!(driver.pending.len(), remaining);
    }

    assert_eq!(owner.count(), 3);
}

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn primary_poll_with_overflowing_events_wakes_owner() {
    for (event_capacity, event_count) in [
        (COMPLETION_BUDGET, COMPLETION_BUDGET),
        (COMPLETION_BUDGET + 2, COMPLETION_BUDGET + 1),
    ] {
        let poll = Poll::new().unwrap();
        let owner = StdArc::new(WakeCounter::default());
        let worker = Arc::new(WorkerState::new(
            std::thread::current().id(),
            poll.registry().try_clone().unwrap(),
            Waker::from(StdArc::clone(&owner)),
            Sink::noop(),
        ));
        let mut driver = PrimaryDriver::new(poll);

        driver
            .execute_cycle_with_wakes(&worker, Duration::ZERO, event_capacity, event_count)
            .unwrap();

        assert_eq!(owner.count(), 1);
        assert_eq!(
            driver.pending.is_empty(),
            event_capacity == event_count,
            "the scenarios isolate full-capacity and pending-work wake reasons"
        );
    }
}

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn poll_wake_cleanup_guards_deactivate_the_native_endpoint() {
    for cleanup_action in 0..3 {
        let mut poll = Poll::new().unwrap();
        let mut events = Events::with_capacity(1);
        let (wake, _native) = PollWake::new_shared(poll.registry()).unwrap();
        let wake = StdArc::new(wake);
        if cleanup_action == 0 {
            drop(PollWakeDeactivation(&wake));
        } else {
            let mode = DriverMode::Primary(PrimaryDriver::new(Poll::new().unwrap()));
            let mut cleanup = ShutdownCleanup::new(&mode, &wake);
            if cleanup_action == 1 {
                cleanup.finish();
                cleanup.finish();
            }
        }

        wake.wake_poll();
        poll.poll(&mut events, Some(Duration::ZERO)).unwrap();
        assert_eq!(events.iter().count(), 0);
    }
}

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_full_capacity_batch_resumes_after_the_last_budget() {
    let shared = SecondaryShared::default();
    {
        let mut state = shared.state();
        state.events.extend(std::iter::repeat_n(wake_event(), EVENT_CAPACITY));
        state.paused = true;
    }

    let mut events = Vec::with_capacity(COMPLETION_BUDGET);

    for remaining in [768, 512, 256] {
        let (resume, has_events) = drain_secondary_events(&shared, &mut events);
        assert_eq!(events.len(), COMPLETION_BUDGET);
        assert!(has_events);
        assert!(!resume);
        assert_eq!(shared.state().events.len(), remaining);
    }

    let (resume, has_events) = drain_secondary_events(&shared, &mut events);
    assert_eq!(events.len(), COMPLETION_BUDGET);
    assert!(!has_events);
    assert!(resume);
    assert!(!shared.state().paused);
}

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_cycle_resumes_and_wakes_owner_for_remaining_events() {
    let (mut driver, poll_waker, registry) = SecondaryDriver::new().unwrap();
    let owner = StdArc::new(WakeCounter::default());
    let worker = Arc::new(WorkerState::new(
        std::thread::current().id(),
        registry,
        Waker::from(StdArc::clone(&owner)),
        Sink::noop(),
    ));
    driver.attach(Arc::clone(&worker));
    {
        let mut state = driver.shared.state();
        state.events.extend(std::iter::repeat_n(wake_event(), COMPLETION_BUDGET + 1));
        state.paused = true;
    }

    driver.execute_cycle(&worker).unwrap();
    assert!(!driver.shared.state().events.is_empty());
    assert!(owner.count() > 0);
    driver.execute_cycle(&worker).unwrap();
    assert!(driver.shared.state().events.is_empty());
    worker.close_registrations();
    driver.shutdown(&poll_waker, &worker).unwrap();
    poll_waker.deactivate();
}

fn wake_event() -> mio::event::Event {
    let mut poll = Poll::new().unwrap();
    let waker = mio::Waker::new(poll.registry(), Token(0)).unwrap();
    let mut events = Events::with_capacity(1);
    waker.wake().unwrap();
    poll.poll(&mut events, Some(Duration::ZERO)).unwrap();
    events.iter().next().unwrap().clone()
}

/// Counts wake requests in driver unit tests.
#[derive(Default)]
struct WakeCounter(
    /// Stores wake calls across shared references to the counter.
    AtomicUsize,
);

impl WakeCounter {
    fn count(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }
}

impl Wake for WakeCounter {
    fn wake(self: StdArc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    fn wake_by_ref(self: &StdArc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

/// Panics after notifying the test that secondary event delivery reached it.
struct PanickingWake(
    /// Synchronizes the test with the helper thread's panic.
    mpsc::Sender<()>,
);

impl Wake for PanickingWake {
    fn wake(self: StdArc<Self>) {
        let _ = self.0.send(());
        panic!("scripted owner waker panic");
    }

    fn wake_by_ref(self: &StdArc<Self>) {
        let _ = self.0.send(());
        panic!("scripted owner waker panic");
    }
}
