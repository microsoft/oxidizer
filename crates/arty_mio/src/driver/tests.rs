// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests primary and secondary driver behavior through private hooks.

use std::error::Error as StdError;
use std::io::{Error, ErrorKind};
use std::net::UdpSocket as StdUdpSocket;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc as StdArc, mpsc};
use std::task::{Wake, Waker};
use std::thread::current;
use std::time::Duration;

use mio::net::UdpSocket;
use mio::{Events, Interest, Poll, Token, Waker as MioWaker};
use observed::Sink;
use performables::arc::Arc;

use super::lifecycle::{DriverMode, PollWakeDeactivation, ShutdownCleanup};
use super::poll_wake::PollWake;
use super::primary::{PrimaryDriver, collect_batch, poll_timeout, poll_with};
use super::secondary::{
    SecondaryDriver, SecondaryShared, drain_secondary_events, receive_started, receive_started_and_join, record_runtime_result,
    run_secondary_thread, start_secondary,
};
use super::{EVENT_CAPACITY, EVENT_DISPATCH_BUDGET};
use crate::error::{NativePollFailed, PollCreationFailed, SecondaryThreadStoppedDuringCreation};
use crate::registration::RegistrationEntry;
use crate::worker::{DRIVER_WAKE_TOKEN, WorkerState};

/// Verifies that a cycle returns the first of several helper poll failures.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_background_failure_becomes_driver_error() {
    let (mut driver, poll_waker, registry) = SecondaryDriver::new().unwrap();
    let worker = Arc::new(WorkerState::new(current().id(), registry, Waker::noop().clone(), Sink::noop()));
    driver.attach(Arc::clone(&worker));
    {
        let mut state = driver.shared.state();
        state.events.push_back(wake_event());
        state.paused = true;
    }
    driver.shared.fail(Error::other("scripted first poll failure"));
    driver.shared.fail(Error::other("scripted later poll failure"));

    let error = driver.execute_cycle(&worker).unwrap_err();
    assert_error_chain_contains(&error, "could not poll for native events", "scripted first poll failure");
    let state = driver.shared.state();
    assert_eq!(state.events.len(), 1);
    assert!(state.paused);
    drop(state);

    worker.close_registrations();
    driver.shutdown(&poll_waker, &worker).unwrap();
    poll_waker.deactivate();
}

/// Verifies that shutdown returns a retained worker failure not consumed by a
/// cycle.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_shutdown_returns_the_worker_first_cause() {
    let (driver, poll_waker, registry) = SecondaryDriver::new().unwrap();
    let worker = Arc::new(WorkerState::new(current().id(), registry, Waker::noop().clone(), Sink::noop()));
    driver.attach(Arc::clone(&worker));
    driver.shared.fail(Error::other("scripted first shutdown failure"));
    driver.shared.fail(Error::other("scripted later shutdown failure"));

    worker.close_registrations();
    let error = driver.shutdown(&poll_waker, &worker).unwrap_err();
    assert_error_chain_contains(&error, "could not poll for native events", "scripted first shutdown failure");
    poll_waker.deactivate();
}

/// Verifies that shutdown permanently deactivates the public [`PollWake`].
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_shutdown_deactivates_the_poll_waker() {
    let (driver, _driver_poll_waker, registry) = SecondaryDriver::new().unwrap();
    let worker = Arc::new(WorkerState::new(current().id(), registry, Waker::noop().clone(), Sink::noop()));
    driver.attach(Arc::clone(&worker));

    let mut poll = Poll::new().unwrap();
    let mut events = Events::with_capacity(1);
    let (poll_waker, _native_waker) = PollWake::new_shared(poll.registry()).unwrap();

    worker.close_registrations();
    driver.shutdown(&poll_waker, &worker).unwrap();

    poll_waker.wake_poll();
    poll.poll(&mut events, Some(Duration::ZERO)).unwrap();
    assert_eq!(events.iter().count(), 0);
}

/// Verifies that startup forwards an explicit channel error unchanged.
#[test]
fn secondary_startup_returns_the_original_error() {
    let shared = SecondaryShared::default();
    let (started_tx, started_rx) = mpsc::channel();
    started_tx
        .send(Err(PollCreationFailed::from(Error::new(
            ErrorKind::PermissionDenied,
            "scripted poll creation failure",
        ))
        .into()))
        .unwrap();

    let error = receive_started(&shared, &started_rx).err().unwrap();
    assert_error_chain_contains(&error, "could not create its native poll", "scripted poll creation failure");
}

/// Verifies that channel closure falls back to the shared first creation cause.
#[test]
fn secondary_startup_uses_the_shared_first_cause_when_the_channel_closes() {
    let shared = SecondaryShared::default();
    shared.record_creation_failure(
        PollCreationFailed::from(Error::new(ErrorKind::PermissionDenied, "scripted shared creation failure")).into(),
    );
    let (started_tx, started_rx) = mpsc::channel();
    drop(started_tx);

    let error = receive_started(&shared, &started_rx).err().unwrap();
    assert_error_chain_contains(&error, "could not create its native poll", "scripted shared creation failure");
}

/// Verifies that an unexplained startup channel close reports helper exit.
#[test]
fn secondary_startup_reports_an_unobserved_channel_close() {
    let shared = SecondaryShared::default();
    let (started_tx, started_rx) = mpsc::channel();
    drop(started_tx);

    let error = receive_started(&shared, &started_rx).err().unwrap();
    assert!(error.source().unwrap().is::<SecondaryThreadStoppedDuringCreation>());
}

/// Verifies that repeated shared creation failures retain the first cause.
#[test]
fn secondary_startup_preserves_the_first_shared_cause() {
    let shared = SecondaryShared::default();
    shared.record_creation_failure(PollCreationFailed::from(Error::other("scripted first creation failure")).into());
    shared.record_creation_failure(PollCreationFailed::from(Error::other("scripted later creation failure")).into());
    let (started_tx, started_rx) = mpsc::channel();
    drop(started_tx);

    let error = receive_started(&shared, &started_rx).err().unwrap();
    assert_error_chain_contains(&error, "could not create its native poll", "scripted first creation failure");
}

/// Verifies that startup joins a normally exited helper and reports its typed
/// error.
#[test]
fn secondary_startup_returns_the_typed_error_after_the_helper_exits_normally() {
    let shared = SecondaryShared::default();
    let (started_tx, started_rx) = mpsc::channel();
    let thread = std::thread::spawn(move || drop(started_tx));

    let error = receive_started_and_join(&shared, &started_rx, thread).err().unwrap();
    assert!(error.source().unwrap().is::<SecondaryThreadStoppedDuringCreation>());
}

/// Verifies that startup propagates a helper thread's panic payload.
#[test]
fn secondary_startup_propagates_the_helper_panic() {
    let shared = SecondaryShared::default();
    let (started_tx, started_rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let _started_tx = started_tx;
        panic!("scripted secondary startup panic");
    });

    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        _ = receive_started_and_join(&shared, &started_rx, thread);
    }));
    let payload = panic.unwrap_err();
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"scripted secondary startup panic"));
}

/// Verifies that startup ends on both resource creation and channel-send
/// failure.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_startup_reports_creation_and_send_failures() {
    let shared = SecondaryShared::default();
    let (started_tx, started_rx) = mpsc::sync_channel(1);
    let error = PollCreationFailed::from(Error::other("scripted creation failure")).into();
    assert!(start_secondary(Err(error), &shared, &started_tx,).is_none());
    assert!(started_rx.try_recv().unwrap().is_err());

    let poll = Poll::new().unwrap();
    let (poll_wake, shutdown_waker) = PollWake::new_shared(poll.registry()).unwrap();
    let (started_tx, started_rx) = mpsc::sync_channel(1);
    drop(started_rx);
    let registry = poll.registry().try_clone().unwrap();
    assert!(start_secondary(Ok((poll, StdArc::new(poll_wake), shutdown_waker, registry)), &shared, &started_tx,).is_none());
}

/// Verifies that an injected creation failure is reported without polling.
#[test]
fn secondary_thread_reports_creation_failure_without_spawning() {
    let shared = Arc::new(SecondaryShared::default());
    let (started_tx, started_rx) = mpsc::sync_channel(1);

    run_secondary_thread(
        Err(PollCreationFailed::from(Error::other("injected creation failure")).into()),
        &shared,
        &started_tx,
    );

    let started = started_rx.try_recv().unwrap();
    let Err(error) = started else {
        panic!("injected creation failure must be reported through the startup channel");
    };
    assert_error_chain_contains(&error, "could not create its native poll", "injected creation failure");
}

/// Verifies runtime failure retention before attachment and first-cause
/// retention after attachment.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_runtime_failure_is_retained_before_and_after_attachment() {
    let shared = SecondaryShared::default();
    record_runtime_result(
        Err(NativePollFailed::from(Error::other("scripted creation-time runtime failure")).into()),
        &shared,
    );
    let (started_tx, started_rx) = mpsc::channel();
    drop(started_tx);
    let error = receive_started(&shared, &started_rx).err().unwrap();
    assert!(error.source().unwrap().is::<SecondaryThreadStoppedDuringCreation>());

    let poll = Poll::new().unwrap();
    let owner = StdArc::new(WakeCounter::default());
    let worker = Arc::new(WorkerState::new(
        current().id(),
        poll.registry().try_clone().unwrap(),
        Waker::from(StdArc::clone(&owner)),
        Sink::noop(),
    ));
    shared.set_worker_for_test(Arc::clone(&worker));
    record_runtime_result(
        Err(NativePollFailed::from(Error::other("scripted first runtime failure")).into()),
        &shared,
    );
    assert_eq!(owner.count(), 1);
    record_runtime_result(
        Err(NativePollFailed::from(Error::other("scripted later runtime failure")).into()),
        &shared,
    );
    assert_eq!(owner.count(), 1);
    assert_error_chain_contains(
        &worker.take_failure().unwrap(),
        "could not poll for native events",
        "scripted first runtime failure",
    );
}

/// Verifies wait-budget mapping and the complete native poll error policy.
#[test]
fn poll_interruption_retries_but_other_errors_propagate() {
    assert_eq!(poll_timeout(Duration::MAX), None);
    assert_eq!(poll_timeout(Duration::from_millis(2)), Some(Duration::from_millis(2)));
    let processed = AtomicUsize::new(0);
    poll_with(Ok(()), |()| {
        processed.fetch_add(1, Ordering::Relaxed);
        Ok(())
    })
    .unwrap();
    assert_eq!(processed.load(Ordering::Relaxed), 1);
    poll_with(Err(ErrorKind::Interrupted.into()), |()| {
        processed.fetch_add(1, Ordering::Relaxed);
        Ok(())
    })
    .unwrap();
    assert_eq!(processed.load(Ordering::Relaxed), 1);
    let error = poll_with(Err(Error::other("scripted poll failure")), |()| Ok(())).unwrap_err();
    assert_error_chain_contains(&error, "could not poll for native events", "scripted poll failure");
}

/// Verifies that wake-by-value signals the native poll and deactivation is
/// permanent.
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

/// Verifies that wake-by-reference signals the native poll with the driver
/// token.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn poll_wake_by_ref_wakes_the_native_poll() {
    let mut poll = Poll::new().unwrap();
    let mut events = Events::with_capacity(1);
    let (wake, _native) = PollWake::new_shared(poll.registry()).unwrap();
    let wake = Waker::from(StdArc::new(wake));

    wake.wake_by_ref();
    poll.poll(&mut events, Some(Duration::ZERO)).unwrap();

    assert_eq!(events.iter().next().unwrap().token(), DRIVER_WAKE_TOKEN);
}

/// Verifies full-buffer detection for complete and partial native event fills.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn collect_batch_reports_whether_the_native_buffer_is_full() {
    let full_events = wake_events_for([Token(1)]);
    let mut full_batch = Vec::new();
    assert!(collect_batch(&full_events, &mut full_batch));
    assert_eq!(full_batch.len(), full_events.capacity());

    let mut poll = Poll::new().unwrap();
    let waker = MioWaker::new(poll.registry(), Token(1)).unwrap();
    let mut partial_events = Events::with_capacity(2);
    waker.wake().unwrap();
    poll.poll(&mut partial_events, Some(Duration::ZERO)).unwrap();
    let mut partial_batch = Vec::new();
    assert!(!collect_batch(&partial_events, &mut partial_batch));
    assert_eq!(partial_batch.len(), 1);
}

/// Verifies that helper panic resumes when secondary shutdown joins the thread.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_helper_panic_resumes_during_shutdown() {
    let (panic_tx, panic_rx) = mpsc::channel();
    let owner_waker = Waker::from(StdArc::new(PanickingWake(panic_tx)));
    let (driver, poll_waker, registry) = SecondaryDriver::new().unwrap();
    let worker = Arc::new(WorkerState::new(current().id(), registry, owner_waker, Sink::noop()));
    driver.attach(Arc::clone(&worker));

    let mut source = UdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let sender = StdUdpSocket::bind("127.0.0.1:0").unwrap();
    worker
        .registry()
        .unwrap()
        .register(&mut source, Token(0), Interest::READABLE)
        .unwrap();
    sender.send_to(&[1], source.local_addr().unwrap()).unwrap();
    panic_rx.recv().unwrap();

    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        _ = driver.shutdown(&poll_waker, &worker);
    }));
    assert!(panic.is_err());
    poll_waker.deactivate();
}

/// Verifies that a primary cycle forwards its finite wait budget unchanged.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn primary_idle_cycle_forwards_its_wait_budget() {
    let poll = Poll::new().unwrap();
    let worker = Arc::new(WorkerState::new(
        current().id(),
        poll.registry().try_clone().unwrap(),
        Waker::noop().clone(),
        Sink::noop(),
    ));
    let mut driver = PrimaryDriver::new(poll);
    let max_wait = Duration::from_millis(7);

    driver
        .execute_cycle_with_poll(&worker, max_wait, |_, _, batch, timeout| {
            assert!(batch.is_empty());
            assert_eq!(timeout, Some(max_wait));
            Ok(false)
        })
        .unwrap();
}

/// Verifies that a full primary buffer wakes the owner and dispatches one batch.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn primary_full_buffer_wakes_owner_and_dispatches_one_batch() {
    let poll = Poll::new().unwrap();
    let owner = StdArc::new(WakeCounter::default());
    let worker = Arc::new(WorkerState::new(
        current().id(),
        poll.registry().try_clone().unwrap(),
        Waker::from(StdArc::clone(&owner)),
        Sink::noop(),
    ));
    let mut driver = PrimaryDriver::new(poll);

    driver
        .execute_cycle_with_poll(&worker, Duration::ZERO, |_, _, batch, timeout| {
            assert_eq!(timeout, Some(Duration::ZERO));
            batch.clear();
            batch.extend(std::iter::repeat_n(wake_event(), EVENT_DISPATCH_BUDGET));
            Ok(true)
        })
        .unwrap();

    assert_eq!(driver.batch.len(), EVENT_DISPATCH_BUDGET);
    assert_eq!(owner.count(), 1);
}

/// Verifies that each primary cycle clears its reused dispatch batch.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn primary_dispatch_clears_the_previous_batch() {
    let poll = Poll::new().unwrap();
    let worker = Arc::new(WorkerState::new(
        current().id(),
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

    driver
        .execute_cycle_with_poll(&worker, Duration::ZERO, |_, events, batch, _| {
            *events = wake_events_for([first_token]);
            Ok(collect_batch(events, batch))
        })
        .unwrap();
    assert_eq!((first_wake.count(), second_wake.count()), (1, 0));
    assert!(matches!(first.poll_read(Waker::noop()), std::task::Poll::Ready(Ok(()))));
    assert!(first.poll_read(&Waker::from(StdArc::clone(&first_wake))).is_pending());

    driver
        .execute_cycle_with_poll(&worker, Duration::ZERO, |_, events, batch, _| {
            *events = wake_events_for([second_token]);
            Ok(collect_batch(events, batch))
        })
        .unwrap();

    assert_eq!((first_wake.count(), second_wake.count()), (1, 1));
}

/// Verifies that explicit cleanup, idempotent finish, and guard drop deactivate
/// the native endpoint.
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

/// Verifies full-capacity secondary draining releases backpressure only on the
/// final bounded batch.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_full_capacity_batch_resumes_after_the_last_budget() {
    let shared = SecondaryShared::default();
    {
        let mut state = shared.state();
        state.events.extend(std::iter::repeat_n(wake_event(), EVENT_CAPACITY));
        state.paused = true;
    }

    let mut events = Vec::with_capacity(EVENT_DISPATCH_BUDGET);
    let mut remaining = EVENT_CAPACITY;

    while remaining > EVENT_DISPATCH_BUDGET {
        remaining -= EVENT_DISPATCH_BUDGET;
        let (resume, has_events) = drain_secondary_events(&shared, &mut events);
        assert_eq!(events.len(), EVENT_DISPATCH_BUDGET);
        assert!(has_events);
        assert!(!resume);
        assert_eq!(shared.state().events.len(), remaining);
    }

    let (resume, has_events) = drain_secondary_events(&shared, &mut events);
    assert_eq!(events.len(), remaining);
    assert!(!has_events);
    assert!(resume);
    assert!(!shared.state().paused);
}

/// Verifies an idle drain does not resume a helper that is not paused.
#[test]
fn secondary_idle_drain_does_not_request_resume() {
    let shared = SecondaryShared::default();
    let mut events = Vec::new();

    let (resume, has_events) = drain_secondary_events(&shared, &mut events);

    assert!(!resume);
    assert!(!has_events);
    assert!(!shared.state().paused);
}

/// Verifies that the last secondary batch wakes a helper waiting for resume.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_last_batch_notifies_a_waiting_helper() {
    let (mut driver, poll_waker, registry) = SecondaryDriver::new().unwrap();
    let worker = Arc::new(WorkerState::new(current().id(), registry, Waker::noop().clone(), Sink::noop()));
    driver.attach(Arc::clone(&worker));
    {
        let mut state = driver.shared.state();
        state.events.push_back(wake_event());
        state.paused = true;
    }

    let (waiting_tx, waiting_rx) = mpsc::channel();
    let (continued_tx, continued_rx) = mpsc::channel();
    let waiter = std::thread::spawn({
        let shared = Arc::clone(&driver.shared);
        move || {
            shared.wait_until_resumed(|| {
                waiting_tx.send(()).unwrap();
            });
            continued_tx.send(()).unwrap();
        }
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

/// Verifies that shutdown releases a helper waiting for a worker that never
/// attaches.
#[test]
fn secondary_shutdown_without_a_worker_releases_the_worker_waiter() {
    let shared = Arc::new(SecondaryShared::default());
    let (waiting_tx, waiting_rx) = mpsc::channel();
    let (completed_tx, completed_rx) = mpsc::channel();
    let waiter = std::thread::spawn({
        let shared = Arc::clone(&shared);
        move || {
            let result = shared.worker(|| {
                waiting_tx.send(()).unwrap();
            });
            completed_tx.send(result).unwrap();
        }
    });
    waiting_rx.recv().unwrap();

    shared.set_shutdown_for_test();
    let result = completed_rx.recv().unwrap();
    waiter.join().unwrap();
    assert!(result.is_err());
}

/// Verifies that a helper waits until worker attachment and receives the exact
/// shared `Arc`.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_worker_waits_for_attachment() {
    let shared = Arc::new(SecondaryShared::default());
    let poll = Poll::new().unwrap();
    let worker = Arc::new(WorkerState::new(
        current().id(),
        poll.registry().try_clone().unwrap(),
        Waker::noop().clone(),
        Sink::noop(),
    ));
    let (waiting_tx, waiting_rx) = mpsc::channel();
    let (completed_tx, completed_rx) = mpsc::channel();
    let waiter = std::thread::spawn({
        let shared = Arc::clone(&shared);
        move || {
            let result = shared.worker(|| {
                waiting_tx.send(()).unwrap();
            });
            completed_tx.send(result).unwrap();
        }
    });
    waiting_rx.recv().unwrap();

    shared.set_worker_for_test(Arc::clone(&worker));

    let returned_worker = completed_rx.recv().unwrap().unwrap();
    waiter.join().unwrap();
    assert!(Arc::ptr_eq(&returned_worker, &worker));
}

/// Verifies that a partial secondary cycle re-wakes the owner and drains the
/// remainder on the next cycle.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_cycle_resumes_and_wakes_owner_for_remaining_events() {
    let (mut driver, poll_waker, registry) = SecondaryDriver::new().unwrap();
    let owner = StdArc::new(WakeCounter::default());
    let worker = Arc::new(WorkerState::new(
        current().id(),
        registry,
        Waker::from(StdArc::clone(&owner)),
        Sink::noop(),
    ));
    driver.attach(Arc::clone(&worker));
    {
        let mut state = driver.shared.state();
        state.events.extend(std::iter::repeat_n(wake_event(), EVENT_DISPATCH_BUDGET + 1));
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

/// Synthesizes one real Mio wake event carrying the zero token.
fn wake_event() -> mio::event::Event {
    wake_event_for(Token(0))
}

/// Synthesizes a native `Events` buffer with one wake per supplied token.
fn wake_events_for<const N: usize>(tokens: [Token; N]) -> Events {
    let mut poll = Poll::new().unwrap();
    let wakers = tokens.map(|token| MioWaker::new(poll.registry(), token).unwrap());
    for waker in &wakers {
        waker.wake().unwrap();
    }
    let mut events = Events::with_capacity(N);
    poll.poll(&mut events, Some(Duration::ZERO)).unwrap();
    events
}

/// Synthesizes one real Mio wake event carrying `token`.
fn wake_event_for(token: Token) -> mio::event::Event {
    let mut poll = Poll::new().unwrap();
    let waker = MioWaker::new(poll.registry(), token).unwrap();
    let mut events = Events::with_capacity(1);
    waker.wake().unwrap();
    poll.poll(&mut events, Some(Duration::ZERO)).unwrap();
    events.iter().next().unwrap().clone()
}

/// Verifies that operation context and the retained source are both visible.
fn assert_error_chain_contains(error: &(dyn StdError + 'static), operation: &str, cause: &str) {
    assert!(
        error.to_string().contains(operation),
        "error did not report operation context {operation:?}: {error}"
    );

    let mut source = error.source();
    while let Some(error) = source {
        if error.to_string().contains(cause) {
            return;
        }
        source = error.source();
    }

    panic!("error chain did not retain cause {cause:?}");
}

/// Counts task wake requests across shared references in driver tests.
#[derive(Default)]
struct WakeCounter(
    /// Stores the accumulated wake count.
    AtomicUsize,
);

impl WakeCounter {
    /// Reads the number of recorded wake requests.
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

/// Signals the test and then panics to exercise helper panic propagation.
struct PanickingWake(
    /// Synchronizes the assertion with the helper thread's panic.
    mpsc::Sender<()>,
);

impl Wake for PanickingWake {
    fn wake(self: StdArc<Self>) {
        _ = self.0.send(());
        panic!("scripted owner waker panic");
    }

    fn wake_by_ref(self: &StdArc<Self>) {
        _ = self.0.send(());
        panic!("scripted owner waker panic");
    }
}
