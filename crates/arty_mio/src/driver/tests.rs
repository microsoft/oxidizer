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
    SecondaryDriver, SecondaryShared, drain_secondary_events, receive_started, record_runtime_result, run_secondary_thread,
    start_secondary, wait_for_finished,
};
use super::{COMPLETION_BUDGET, DriverMode, EVENT_CAPACITY, PollWakeDeactivation, ShutdownCleanup};
use crate::registration::RegistrationEntry;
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
fn secondary_thread_reports_creation_failure_without_spawning() {
    let shared = Arc::new(SecondaryShared::default());
    let (started_tx, started_rx) = mpsc::sync_channel(1);
    let (finished_tx, finished_rx) = mpsc::channel();

    run_secondary_thread(
        Err(std::io::Error::other("injected creation failure")),
        &shared,
        &started_tx,
        &finished_tx,
    );

    let started = started_rx.try_recv().unwrap();
    let Err(error) = started else {
        panic!("injected creation failure must be reported through the startup channel");
    };
    assert!(error.to_string().starts_with("injected creation failure"));
    assert_eq!(finished_rx.try_recv(), Ok(()));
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
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_shutdown_propagates_a_real_timeout() {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let owner_waker = Waker::from(StdArc::new(BlockingWake {
        entered: entered_tx,
        release: std::sync::Mutex::new(release_rx),
    }));
    let (mut driver, poll_waker, registry) = SecondaryDriver::new().unwrap();
    let worker = Arc::new(WorkerState::new(std::thread::current().id(), registry, owner_waker, Sink::noop()));
    driver.attach(Arc::clone(&worker));
    let mut receiver = UdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    worker
        .registry()
        .register(&mut receiver, Token(0), mio::Interest::READABLE)
        .unwrap();
    let sender = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    sender.send_to(&[1], receiver.local_addr().unwrap()).unwrap();
    entered_rx.recv().unwrap();

    let error = driver.shutdown_with_limit(&poll_waker, &worker, Duration::ZERO).unwrap_err();
    assert!(error.to_string().starts_with("the secondary Arty Mio poll thread"));

    release_tx.send(()).unwrap();
    driver.finished.recv().unwrap();
    driver.shutdown(&poll_waker, &worker).unwrap();
    poll_waker.deactivate();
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
    for (event_buffer_full, event_count) in [(true, COMPLETION_BUDGET), (false, COMPLETION_BUDGET + 1)] {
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
            .execute_cycle_with_poll(&worker, Duration::ZERO, |_, _, pending, _| {
                pending.extend(std::iter::repeat_n(wake_event(), event_count));
                Ok(event_buffer_full)
            })
            .unwrap();

        assert_eq!(owner.count(), 1);
        assert_eq!(
            driver.pending.is_empty(),
            event_count == COMPLETION_BUDGET,
            "the scenarios isolate full-capacity and pending-work wake reasons"
        );
    }
}

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn primary_dispatch_clears_the_previous_batch() {
    let poll = Poll::new().unwrap();
    let worker = Arc::new(WorkerState::new(
        std::thread::current().id(),
        poll.registry().try_clone().unwrap(),
        Waker::noop().clone(),
        Sink::noop(),
    ));
    let first = Arc::new(RegistrationEntry::default());
    let second = Arc::new(RegistrationEntry::default());
    let first_token = worker.allocate_token().unwrap();
    let second_token = worker.allocate_token().unwrap();
    for (token, entry) in [(first_token, &first), (second_token, &second)] {
        worker.begin_registration(token, Arc::clone(entry)).unwrap();
        assert!(worker.finish_registration(token, entry, true));
        worker.commit_registration();
    }
    let first_wake = StdArc::new(WakeCounter::default());
    let second_wake = StdArc::new(WakeCounter::default());
    assert!(first.poll_read(&Waker::from(StdArc::clone(&first_wake))).is_pending());
    assert!(second.poll_read(&Waker::from(StdArc::clone(&second_wake))).is_pending());
    let mut driver = PrimaryDriver::new(poll);

    driver.pending.push_back(wake_event_for(first_token));
    driver.execute_cycle(&worker, Duration::ZERO).unwrap();
    assert_eq!((first_wake.count(), second_wake.count()), (1, 0));
    assert!(first.poll_read(Waker::noop()).is_ready());
    assert!(first.poll_read(&Waker::from(StdArc::clone(&first_wake))).is_pending());

    driver.pending.push_back(wake_event_for(second_token));
    driver.execute_cycle(&worker, Duration::ZERO).unwrap();

    assert_eq!((first_wake.count(), second_wake.count()), (1, 1));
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
fn secondary_last_batch_notifies_a_waiting_helper() {
    let (mut driver, poll_waker, registry) = SecondaryDriver::new().unwrap();
    let worker = Arc::new(WorkerState::new(
        std::thread::current().id(),
        registry,
        Waker::noop().clone(),
        Sink::noop(),
    ));
    driver.attach(Arc::clone(&worker));
    {
        let mut state = driver.shared.state();
        state.events.push_back(wake_event());
        state.paused = true;
    }

    let (waiting_tx, waiting_rx) = mpsc::channel();
    let (continued_tx, continued_rx) = mpsc::channel();
    let shared = Arc::clone(&driver.shared);
    let waiter = std::thread::spawn(move || {
        shared.wait_until_resumed(|| {
            waiting_tx.send(()).unwrap();
        });
        continued_tx.send(()).unwrap();
    });
    waiting_rx.recv().unwrap();

    driver.execute_cycle(&worker).unwrap();
    continued_rx.recv().unwrap();
    waiter.join().unwrap();
    assert!(!driver.shared.state().paused);

    worker.close_registrations();
    driver.shutdown(&poll_waker, &worker).unwrap();
    poll_waker.deactivate();
}

#[test]
fn secondary_shutdown_without_a_worker_releases_the_worker_waiter() {
    let shared = Arc::new(SecondaryShared::default());
    let (waiting_tx, waiting_rx) = mpsc::channel();
    let (completed_tx, completed_rx) = mpsc::channel();
    let waiter_shared = Arc::clone(&shared);
    let waiter = std::thread::spawn(move || {
        let result = waiter_shared.worker(|| {
            waiting_tx.send(()).unwrap();
        });
        completed_tx.send(result).unwrap();
    });
    waiting_rx.recv().unwrap();

    shared.set_shutdown_for_test();
    let result = completed_rx.recv().unwrap();
    waiter.join().unwrap();
    assert!(result.is_err());
}

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_worker_waits_for_attachment() {
    let shared = Arc::new(SecondaryShared::default());
    let poll = Poll::new().unwrap();
    let worker = Arc::new(WorkerState::new(
        std::thread::current().id(),
        poll.registry().try_clone().unwrap(),
        Waker::noop().clone(),
        Sink::noop(),
    ));
    let (waiting_tx, waiting_rx) = mpsc::channel();
    let (completed_tx, completed_rx) = mpsc::channel();
    let waiter_shared = Arc::clone(&shared);
    let waiter = std::thread::spawn(move || {
        let result = waiter_shared.worker(|| {
            waiting_tx.send(()).unwrap();
        });
        completed_tx.send(result).unwrap();
    });
    waiting_rx.recv().unwrap();

    shared.set_worker_for_test(Arc::clone(&worker));

    let returned_worker = completed_rx.recv().unwrap().unwrap();
    waiter.join().unwrap();
    assert!(Arc::ptr_eq(&returned_worker, &worker));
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
    wake_event_for(Token(0))
}

fn wake_event_for(token: Token) -> mio::event::Event {
    let mut poll = Poll::new().unwrap();
    let waker = mio::Waker::new(poll.registry(), token).unwrap();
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

/// Blocks owner wake delivery until the test releases the secondary helper.
struct BlockingWake {
    /// Reports that the helper reached the owner wake call.
    entered: mpsc::Sender<()>,
    /// Keeps the helper blocked until the test observes the shutdown timeout.
    release: std::sync::Mutex<mpsc::Receiver<()>>,
}

impl Wake for BlockingWake {
    fn wake(self: StdArc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &StdArc<Self>) {
        self.entered.send(()).unwrap();
        self.release.lock().unwrap().recv().unwrap();
    }
}
