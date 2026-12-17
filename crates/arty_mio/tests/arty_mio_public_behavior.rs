// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Verifies `arty_mio`'s public ownership, registration, readiness, driver,
//! error, and shutdown contracts.
//!
//! The suite covers compile-time traits, `Debug` and error chains, worker-thread
//! driver creation and cleanup, caller-thread source lifecycle callbacks,
//! context cloning and relocation, readiness retention and waiter replacement,
//! primary and secondary driver parity, rollback and retained failures, and
//! registration closure during shutdown or drop.

#![allow(clippy::unwrap_used, reason = "test code")]
#![expect(clippy::panic, reason = "the polling helper reports a failed test precondition")]

use std::cell::Cell;
use std::error::Error;
use std::fmt::{Debug, Display};
use std::io;
use std::io::Write as _;
use std::net::{TcpListener, TcpStream as StdTcpStream, UdpSocket as StdUdpSocket};
use std::panic::{AssertUnwindSafe, RefUnwindSafe, UnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::ThreadId;
use std::time::Duration;

use arty_io_core::{Cycle, Driver, DriverOptions, DriverRole, IoContext};
use arty_mio::{MioContext, MioOptions, ReadinessError, RegisterError, Registered, RegistrationClosed};
use mio::event::Source;
use mio::net::{TcpStream, UdpSocket};
use mio::{Interest, Registry, Token};
use static_assertions::{assert_impl_all, assert_not_impl_any};
use thread_aware::ThreadBuilder;
use thread_aware_core::ThreadAware;

type MioDriver = <MioContext as IoContext>::Driver;

assert_impl_all!(MioContext: Clone, Send, Sync, ThreadAware);
assert_impl_all!(MioContext: UnwindSafe, RefUnwindSafe);
assert_impl_all!(MioOptions: Clone, Send, Sync, Default, Debug);
assert_impl_all!(MioOptions: UnwindSafe, RefUnwindSafe);
assert_not_impl_any!(MioOptions: Copy);
assert_impl_all!(MioDriver: Driver);
assert_impl_all!(MioDriver: UnwindSafe, RefUnwindSafe);
assert_impl_all!(ReadinessError: Send, Sync, Debug, Display, Error);
assert_impl_all!(ReadinessError: UnwindSafe, RefUnwindSafe);
assert_impl_all!(RegistrationClosed: Send, Sync, Debug, Display, Error);
assert_impl_all!(RegistrationClosed: UnwindSafe, RefUnwindSafe);
assert_impl_all!(RegisterError: Send, Sync, Debug, Display, Error);
assert_not_impl_any!(RegisterError: UnwindSafe, RefUnwindSafe);
assert_impl_all!(Registered<TcpStream>: Send, Unpin);
assert_impl_all!(Registered<TcpStream>: UnwindSafe, RefUnwindSafe);
assert_not_impl_any!(Registered<NotRefUnwindSafeSource>: RefUnwindSafe);

/// Verifies that public `Debug` output exposes state and preserves error
/// metadata needed by callers.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn debug_output_reports_public_state_and_error_metadata() {
    let io = MioContext::new(MioOptions::default());
    assert!(format!("{io:?}").contains("MioContext"));
    assert!(format!("{io:?}").contains("attached: false"));
    assert!(format!("{:?}", MioOptions::default()).contains("MioOptions"));

    let (io, driver) = driver(DriverRole::Primary, Waker::noop().clone());
    assert!(format!("{io:?}").contains("attached: true"));
    assert!(format!("{driver:?}").contains("MioDriver"));
    assert!(format!("{driver:?}").contains("active: true"));
    driver.shutdown().unwrap();

    let error = io.register(recording_source(), Interest::READABLE).err().unwrap();
    let error_debug = format!("{error:?}");
    assert!(error_debug.contains("RegisterError"));
    assert!(error_debug.contains("has_source: true"));
    assert!(error_debug.contains("has_backtrace:"));
}

/// Verifies that `IoContext::driver` rejects creation on a thread other than
/// the worker specified in `DriverOptions`.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn driver_rejects_creation_on_another_thread() {
    let mut io = MioContext::new(MioOptions::default());
    let foreign = std::thread::spawn(|| ThreadBuilder::default().build(std::thread::current().id()))
        .join()
        .unwrap();

    let error = io
        .driver(DriverOptions::new(foreign, Waker::noop().clone(), DriverRole::Primary))
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        "the caller must create the Arty Mio driver on the worker specified in its options"
    );
}

/// Verifies duplicate-driver cleanup and replacement for primary and secondary
/// workers.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn duplicate_driver_creation_cleans_up_primary_and_secondary_pollers() {
    for role in [DriverRole::Primary, DriverRole::Secondary] {
        let (mut io, first) = driver(role, Waker::noop().clone());
        let stale = io.clone();
        let worker = ThreadBuilder::default().build(std::thread::current().id());

        let error = io.driver(DriverOptions::new(worker, Waker::noop().clone(), role)).err().unwrap();
        assert!(error.to_string().contains("already has an Arty Mio driver"));

        first.shutdown().unwrap();
        let replacement = io
            .driver(DriverOptions::new(
                ThreadBuilder::default().build(std::thread::current().id()),
                Waker::noop().clone(),
                role,
            ))
            .unwrap();
        let registration = stale.register(recording_source(), Interest::READABLE).unwrap();
        drop(registration);
        replacement.shutdown().unwrap();
    }
}

/// Verifies that dropping a driver closes access and readiness operations on
/// every live registration.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn dropping_driver_closes_live_registrations() {
    let (io, driver) = driver(DriverRole::Primary, Waker::noop().clone());
    let mut registration = io.register(recording_source(), Interest::READABLE).unwrap();
    assert!(format!("{registration:?}").contains("Registered"));

    drop(driver);
    let closed = registration.source().unwrap_err();
    assert_eq!(closed.to_string(), "the Arty Mio registration is closed");
    assert!(closed.source().is_none());
    _ = registration.source_mut().unwrap_err();
    _ = expect_ready(poll_read_ready(&registration, Waker::noop())).unwrap_err();
}

/// Verifies that shutdown returns retained native deregistration failures with
/// operation and source context for either driver role.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn shutdown_returns_retained_deregistration_failure_for_each_role() {
    for role in [DriverRole::Primary, DriverRole::Secondary] {
        let (io, driver) = driver(role, Waker::noop().clone());
        let registration = io.register(FailingDeregisterSource, Interest::READABLE).unwrap();
        drop(registration);

        let error = driver.shutdown().err().unwrap();
        assert_error_chain_contains(&error, "could not deregister a native source", "scripted deregistration failure");
    }
}

/// Verifies that polling consumes read readiness and a `WouldBlock` read rearms
/// the registration for future delivery.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn read_readiness_is_consumed_and_rearms_after_would_block() {
    let (io, mut driver) = driver(DriverRole::Primary, Waker::noop().clone());
    let (receiver, sender) = udp_pair();
    let mut registration = io.register(receiver, Interest::READABLE).unwrap();

    sender.send(&[1]).unwrap();
    poll_until(&mut driver, || {
        matches!(poll_read_ready(&registration, Waker::noop()), Poll::Ready(Ok(())))
    });

    let mut buffer = [0; 8];
    assert_eq!(registration.source_mut().unwrap().recv(&mut buffer).unwrap(), 1);
    assert_eq!(
        registration.source_mut().unwrap().recv(&mut buffer).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(poll_read_ready(&registration, Waker::noop()).is_pending());

    sender.send(&[2]).unwrap();
    poll_until(&mut driver, || {
        matches!(poll_read_ready(&registration, Waker::noop()), Poll::Ready(Ok(())))
    });

    drop(registration);
    driver.shutdown().unwrap();
}

/// Verifies lossless pre-poll readiness retention and replacement of a pending
/// waiter by the next waker.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn readiness_before_first_poll_and_waiter_replacement_are_lossless() {
    let (io, mut driver) = driver(DriverRole::Primary, Waker::noop().clone());
    let (receiver, sender) = udp_pair();
    let mut registration = io.register(receiver, Interest::READABLE).unwrap();

    sender.send(&[1]).unwrap();
    poll_until(&mut driver, || {
        matches!(poll_read_ready(&registration, Waker::noop()), Poll::Ready(Ok(())))
    });
    let mut buffer = [0; 8];
    assert_eq!(registration.source_mut().unwrap().recv(&mut buffer).unwrap(), 1);
    assert_eq!(
        registration.source_mut().unwrap().recv(&mut buffer).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );

    let first = Arc::new(WakeCounter::default());
    let second = Arc::new(WakeCounter::default());
    assert!(poll_read_ready(&registration, &Waker::from(Arc::clone(&first))).is_pending());
    assert!(poll_read_ready(&registration, &Waker::from(Arc::clone(&second))).is_pending());

    sender.send(&[2]).unwrap();
    poll_until(&mut driver, || second.count() == 1);
    assert_eq!((first.count(), second.count()), (0, 1));

    drop(registration);
    driver.shutdown().unwrap();
}

/// Verifies that readable and writable TCP waiters progress independently on
/// one registration.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn tcp_readiness_delivers_readable_and_writable_waiters() {
    let (io, mut driver) = driver(DriverRole::Primary, Waker::noop().clone());
    let (stream, mut peer) = tcp_pair();
    let registration = io.register(stream, Interest::READABLE | Interest::WRITABLE).unwrap();
    let read_wake = Arc::new(WakeCounter::default());
    let write_wake = Arc::new(WakeCounter::default());

    assert!(poll_read_ready(&registration, &Waker::from(Arc::clone(&read_wake))).is_pending());
    assert!(poll_write_ready(&registration, &Waker::from(Arc::clone(&write_wake))).is_pending());
    poll_until(&mut driver, || write_wake.count() != 0);
    expect_ready(poll_write_ready(&registration, Waker::noop())).unwrap();

    peer.write_all(&[1]).unwrap();
    poll_until(&mut driver, || read_wake.count() != 0);

    assert_eq!(read_wake.count(), 1);
    assert!(write_wake.count() >= 1);
    expect_ready(poll_read_ready(&registration, Waker::noop())).unwrap();

    drop(registration);
    driver.shutdown().unwrap();
}

/// Verifies that a secondary driver wakes its owner and later dispatches the
/// queued native readiness during `execute_cycle`.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn secondary_driver_dispatches_readiness_and_wakes_the_owner() {
    let (owner_tx, owner_rx) = mpsc::channel();
    let owner_waker = Waker::from(Arc::new(ChannelWake(owner_tx)));
    let (io, mut driver) = driver(DriverRole::Secondary, owner_waker);
    let (receiver, sender) = udp_pair();
    let registration = io.register(receiver, Interest::READABLE).unwrap();
    assert!(owner_rx.try_recv().is_err());

    driver.execute_cycle(&mut Cycle::new(Duration::ZERO)).unwrap();
    sender.send(&[1]).unwrap();
    owner_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    driver.execute_cycle(&mut Cycle::new(Duration::ZERO)).unwrap();

    expect_ready(poll_read_ready(&registration, Waker::noop())).unwrap();
    drop(registration);
    driver.shutdown().unwrap();
}

/// Verifies that cloned contexts invoke `Source::register` synchronously on the
/// caller thread for both driver roles.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn cloned_registries_run_source_registration_on_the_caller_thread() {
    let current = std::thread::current().id();
    let (primary_io, primary_driver) = driver(DriverRole::Primary, Waker::noop().clone());
    let primary_source = recording_source();
    let (primary_tx, primary_rx) = mpsc::channel();
    let primary_registration = primary_io
        .register(primary_source.registration_reporter(primary_tx), Interest::READABLE)
        .unwrap();
    assert_eq!(primary_rx.recv().unwrap(), current);

    let (secondary_io, secondary_driver) = driver(DriverRole::Secondary, Waker::noop().clone());
    let secondary_source = recording_source();
    let (secondary_tx, secondary_rx) = mpsc::channel();
    let secondary_registration = secondary_io
        .register(secondary_source.registration_reporter(secondary_tx), Interest::READABLE)
        .unwrap();
    assert_eq!(secondary_rx.recv().unwrap(), current);

    drop(primary_registration);
    drop(secondary_registration);
    primary_driver.shutdown().unwrap();
    secondary_driver.shutdown().unwrap();
}

/// Verifies that dropping `Registered<S>` invokes `Source::deregister`
/// synchronously on the caller thread for both driver roles.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn drop_deregisters_through_the_cloned_registry_on_the_caller_thread() {
    let current = std::thread::current().id();
    let (primary_io, primary_driver) = driver(DriverRole::Primary, Waker::noop().clone());
    let primary_source = recording_source();
    let (primary_tx, primary_rx) = mpsc::channel();
    let primary_registration = primary_io
        .register(primary_source.deregistration_reporter(primary_tx), Interest::READABLE)
        .unwrap();

    drop(primary_registration);
    assert_eq!(primary_rx.recv().unwrap(), current);

    let (secondary_io, secondary_driver) = driver(DriverRole::Secondary, Waker::noop().clone());
    let secondary_source = recording_source();
    let (secondary_tx, secondary_rx) = mpsc::channel();
    let secondary_registration = secondary_io
        .register(secondary_source.deregistration_reporter(secondary_tx), Interest::READABLE)
        .unwrap();

    drop(secondary_registration);
    assert_eq!(secondary_rx.recv().unwrap(), current);

    primary_driver.shutdown().unwrap();
    secondary_driver.shutdown().unwrap();
}

/// Verifies that a cloned `MioContext` retains its driver attachment and
/// registers synchronously on a non-worker caller thread.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn context_clone_registers_on_the_calling_thread() {
    let (io, driver) = driver(DriverRole::Primary, Waker::noop().clone());
    let (thread_tx, thread_rx) = mpsc::channel();
    let source = recording_source().registration_reporter(thread_tx);

    let registration = std::thread::scope(|scope| {
        let task = scope.spawn({
            let io = io.clone();
            move || io.register(source, Interest::READABLE)
        });
        task.join().unwrap().unwrap()
    });
    assert_ne!(thread_rx.recv().unwrap(), std::thread::current().id());
    drop(registration);

    driver.shutdown().unwrap();
}

/// Verifies that `ThreadAware::relocate` attaches an otherwise local
/// context so later registrations use the destination worker.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn relocation_updates_a_context_that_has_no_local_worker() {
    let io = MioContext::new(MioOptions::default());
    let (destination_tx, destination_rx) = mpsc::channel();

    std::thread::scope(|scope| {
        let (release_tx, release_rx) = mpsc::channel();
        let helper = scope.spawn({
            let mut io = io.clone();
            move || {
                let destination = ThreadBuilder::default().build(std::thread::current().id());
                let retained = ThreadBuilder::default().build(std::thread::current().id());
                let driver = io
                    .driver(DriverOptions::new(destination, Waker::noop().clone(), DriverRole::Primary))
                    .unwrap();
                destination_tx.send(retained).unwrap();
                _ = release_rx.recv();
                driver.shutdown().unwrap();
            }
        });

        let mut relocated = io.clone();
        relocated.relocate(None, &destination_rx.recv().unwrap());
        let registration = relocated.register(recording_source(), Interest::READABLE);
        release_tx.send(()).unwrap();
        drop(registration.unwrap());
        helper.join().unwrap();
    });
}

/// Verifies that registration on an unattached context fails and releases the
/// source on the calling thread.
#[test]
fn unattached_context_rejects_registration_and_releases_the_source() {
    let io = MioContext::new(MioOptions::default());
    let (token_tx, _token_rx) = mpsc::channel();
    let (drop_tx, drop_rx) = mpsc::channel();

    let error = io
        .register(FailingRegisterSource { token_tx, drop_tx }, Interest::READABLE)
        .err()
        .unwrap();

    assert!(
        error
            .to_string()
            .starts_with("the Arty Mio context is not attached to a worker driver")
    );
    assert_eq!(drop_rx.recv().unwrap(), std::thread::current().id());
}

/// Verifies that relocation affects future registrations only and leaves
/// existing handles attached to their original drivers.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn relocation_keeps_existing_sources_on_their_original_poller() {
    let (io, mut driver) = driver(DriverRole::Primary, Waker::noop().clone());
    let (old_source, old_sender) = udp_pair();
    let old_registration = io.register(old_source, Interest::READABLE).unwrap();
    assert!(poll_read_ready(&old_registration, Waker::noop()).is_pending());
    let (destination_ready_tx, destination_ready_rx) = mpsc::channel();

    std::thread::scope(|scope| {
        let (release_tx, release_rx) = mpsc::channel();
        let destination = scope.spawn({
            let mut io = io.clone();
            move || {
                let thread = ThreadBuilder::default().build(std::thread::current().id());
                let destination_driver = io
                    .driver(DriverOptions::new(thread.clone(), Waker::noop().clone(), DriverRole::Primary))
                    .unwrap();
                destination_ready_tx.send(thread).unwrap();
                _ = release_rx.recv();
                destination_driver.shutdown().unwrap();
            }
        });

        let mut relocated = io.clone();
        relocated.relocate(None, &destination_ready_rx.recv().unwrap());
        let registration = scope
            .spawn(move || relocated.register(recording_source(), Interest::READABLE))
            .join()
            .unwrap()
            .unwrap();

        old_sender.send(&[1]).unwrap();
        poll_until(&mut driver, || {
            matches!(poll_read_ready(&old_registration, Waker::noop()), Poll::Ready(Ok(())))
        });
        driver.shutdown().unwrap();
        _ = registration.source().unwrap();

        drop(registration);
        release_tx.send(()).unwrap();
        destination.join().unwrap();
    });

    drop(old_registration);
}

/// Verifies that shutdown closes access without taking source ownership and
/// leaves destruction to `Registered<S>` for either driver role.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn driver_shutdown_closes_registration_without_taking_source_ownership() {
    for role in [DriverRole::Primary, DriverRole::Secondary] {
        let current = std::thread::current().id();
        let (io, driver) = driver(role, Waker::noop().clone());
        let (deregister_tx, deregister_rx) = mpsc::channel();
        let (drop_tx, drop_rx) = mpsc::channel();
        let registration = io
            .register(
                recording_source().deregistration_reporter(deregister_tx).drop_reporter(drop_tx),
                Interest::READABLE,
            )
            .unwrap();
        _ = registration.source().unwrap();

        driver.shutdown().unwrap();

        assert!(
            registration
                .source()
                .err()
                .unwrap()
                .to_string()
                .starts_with("the Arty Mio registration is closed")
        );
        assert_eq!(deregister_rx.try_recv(), Err(mpsc::TryRecvError::Empty));
        assert_eq!(drop_rx.try_recv(), Err(mpsc::TryRecvError::Empty));
        drop(registration);
        assert_eq!(drop_rx.recv().unwrap(), current);
        assert_eq!(deregister_rx.recv(), Err(mpsc::RecvError));
    }
}

/// Verifies that an existing source borrow survives concurrent shutdown while
/// later access closes and source destruction occurs on the owner thread.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn shutdown_can_race_source_access_and_releases_on_the_owner_thread() {
    let current = std::thread::current().id();
    let (io, driver) = driver(DriverRole::Primary, Waker::noop().clone());
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (drop_tx, drop_rx) = mpsc::channel();
    let registration = io.register(recording_source().drop_reporter(drop_tx), Interest::READABLE).unwrap();

    let owner = std::thread::spawn(move || {
        let mut registration = registration;
        {
            let source = registration.source_mut().unwrap();
            entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            // The driver can close fresh access without invalidating this borrow's lifetime.
            assert!(source.reporter.is_none());
        }
        assert!(
            registration
                .source_mut()
                .err()
                .unwrap()
                .to_string()
                .starts_with("the Arty Mio registration is closed")
        );
        drop(registration);
    });

    entered_rx.recv().unwrap();
    driver.shutdown().unwrap();
    release_tx.send(()).unwrap();
    owner.join().unwrap();

    assert_ne!(drop_rx.recv().unwrap(), current);
}

/// Verifies that a drop-time deregistration failure becomes a fatal cycle
/// error and wakes the owner for either driver role.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn drop_deregistration_failure_is_reported_by_each_driver_role() {
    let (primary_io, mut primary_driver) = driver(DriverRole::Primary, Waker::noop().clone());
    let primary = primary_io.register(FailingDeregisterSource, Interest::READABLE).unwrap();
    drop(primary);

    let error = primary_driver.execute_cycle(&mut Cycle::new(Duration::ZERO)).unwrap_err();
    assert_error_chain_contains(&error, "could not deregister a native source", "scripted deregistration failure");
    primary_driver.shutdown().unwrap();

    let (owner_tx, owner_rx) = mpsc::channel();
    let (secondary_io, mut secondary_driver) = driver(DriverRole::Secondary, Waker::from(Arc::new(ChannelWake(owner_tx))));
    let secondary = secondary_io.register(FailingDeregisterSource, Interest::READABLE).unwrap();
    while owner_rx.try_recv().is_ok() {}
    drop(secondary);
    owner_rx.try_recv().unwrap();

    let error = secondary_driver.execute_cycle(&mut Cycle::new(Duration::ZERO)).unwrap_err();
    assert_error_chain_contains(&error, "could not deregister a native source", "scripted deregistration failure");
    secondary_driver.shutdown().unwrap();
}

/// Verifies that successful registration and deregistration do not wake the
/// driver owner for either driver role.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn successful_registry_operations_do_not_wake_the_driver_owner() {
    for role in [DriverRole::Primary, DriverRole::Secondary] {
        let owner = Arc::new(WakeCounter::default());
        let (io, driver) = driver(role, Waker::from(Arc::clone(&owner)));
        let registration = io.register(recording_source(), Interest::READABLE).unwrap();
        assert_eq!(owner.count(), 0);
        drop(registration);
        assert_eq!(owner.count(), 0);
        driver.shutdown().unwrap();
    }
}

/// Verifies that failed registration releases the source on the caller thread
/// and never reuses the failed token for either driver role.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn failed_registration_releases_the_source_and_does_not_reuse_its_token() {
    for role in [DriverRole::Primary, DriverRole::Secondary] {
        let (io, driver) = driver(role, Waker::noop().clone());
        let (failed_token_tx, failed_token_rx) = mpsc::channel();
        let (drop_tx, drop_rx) = mpsc::channel();
        let error = io
            .register(
                FailingRegisterSource {
                    token_tx: failed_token_tx,
                    drop_tx,
                },
                Interest::READABLE,
            )
            .err()
            .unwrap();
        assert!(error.to_string().starts_with("scripted registration failure"));
        let failed_token = failed_token_rx.recv().unwrap();
        assert_eq!(drop_rx.recv().unwrap(), std::thread::current().id());

        let (next_token_tx, next_token_rx) = mpsc::channel();
        let registration = io.register(TokenReportingSource(next_token_tx), Interest::READABLE).unwrap();
        assert_ne!(next_token_rx.recv().unwrap(), failed_token);

        drop(registration);
        driver.shutdown().unwrap();
    }
}

/// Verifies that a panicking registration rolls back before clean shutdown for
/// either driver role.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn panicking_registration_rolls_back_before_shutdown() {
    for role in [DriverRole::Primary, DriverRole::Secondary] {
        let (io, driver) = driver(role, Waker::noop().clone());
        let result = catch_unwind(AssertUnwindSafe(|| {
            _ = io.register(PanickingRegisterSource, Interest::READABLE);
        }));

        assert!(result.is_err());
        driver.shutdown().unwrap();
    }
}

/// Verifies that `Driver::waker()` remains distinct, wakes without blocking, and
/// becomes inert after shutdown.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn driver_waker_is_distinct_nonblocking_and_inert_after_drop() {
    let owner_waker = Waker::from(Arc::new(WakeCounter::default()));
    let (_io, mut driver) = driver(DriverRole::Primary, owner_waker.clone());
    let driver_waker = driver.waker();

    assert!(!driver_waker.will_wake(&owner_waker));
    driver_waker.wake_by_ref();
    driver.execute_cycle(&mut Cycle::new(Duration::ZERO)).unwrap();

    driver.shutdown().unwrap();
    driver_waker.wake_by_ref();
}

/// Verifies that shutdown wakes pending waiters, closes live access, and
/// rejects later registration.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn shutdown_closes_live_registration_and_rejects_later_registration() {
    let (io, driver) = driver(DriverRole::Primary, Waker::noop().clone());
    let mut live = io.register(recording_source(), Interest::READABLE).unwrap();
    let live_wake = Arc::new(WakeCounter::default());
    assert!(poll_read_ready(&live, &Waker::from(Arc::clone(&live_wake))).is_pending());

    driver.shutdown().unwrap();

    assert!(
        live.source_mut()
            .err()
            .unwrap()
            .to_string()
            .starts_with("the Arty Mio registration is closed")
    );
    assert_eq!(live_wake.count(), 1);
    assert!(
        expect_ready(poll_read_ready(&live, Waker::noop()))
            .unwrap_err()
            .to_string()
            .starts_with("the Arty Mio registration is closed")
    );
    let later_source = recording_source();
    let error = io.register(later_source, Interest::READABLE).err().unwrap();
    assert!(error.to_string().starts_with("the Arty Mio driver is closed"));
}

/// Verifies that shutdown lets callers consume one recorded readiness signal
/// before subsequent polls report closure.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn shutdown_reports_accumulated_readiness_before_closure() {
    let (io, mut driver) = driver(DriverRole::Primary, Waker::noop().clone());
    let (receiver, sender) = udp_pair();
    let registration = io.register(receiver, Interest::READABLE).unwrap();

    let wake = Arc::new(WakeCounter::default());
    assert!(poll_read_ready(&registration, &Waker::from(Arc::clone(&wake))).is_pending());

    sender.send(&[1]).unwrap();
    poll_until(&mut driver, || wake.count() == 1);
    driver.shutdown().unwrap();

    expect_ready(poll_read_ready(&registration, Waker::noop())).unwrap();
    assert!(
        expect_ready(poll_read_ready(&registration, Waker::noop()))
            .unwrap_err()
            .to_string()
            .starts_with("the Arty Mio registration is closed")
    );
}

/// Starts a relocated `MioContext` and `MioDriver` for one contract test.
fn driver(role: DriverRole, owner_waker: Waker) -> (MioContext, MioDriver) {
    let mut io = MioContext::new(MioOptions::default());
    let worker = ThreadBuilder::default().build(std::thread::current().id());
    io.relocate(None, &worker);
    let driver = io.driver(DriverOptions::new(worker, owner_waker, role)).unwrap();
    (io, driver)
}

/// Creates a connected loopback UDP receiver and sender pair.
fn udp_pair() -> (UdpSocket, StdUdpSocket) {
    let receiver = UdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let sender = StdUdpSocket::bind("127.0.0.1:0").unwrap();
    sender.connect(receiver.local_addr().unwrap()).unwrap();
    (receiver, sender)
}

/// Creates connected loopback Mio and standard TCP endpoints.
fn tcp_pair() -> (TcpStream, StdTcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let peer = StdTcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (stream, _) = listener.accept().unwrap();
    stream.set_nonblocking(true).unwrap();
    (TcpStream::from_std(stream), peer)
}

/// Creates a lifecycle-recording source without enabled reporters.
fn recording_source() -> RecordingSource {
    RecordingSource {
        reporter: None,
        deregister_reporter: None,
        drop_reporter: None,
    }
}

/// Polls `Registered::poll_read_ready` with a task context for `waker`.
fn poll_read_ready<S>(registration: &Registered<S>, waker: &Waker) -> Poll<Result<(), ReadinessError>>
where
    S: Source + Send + 'static,
{
    registration.poll_read_ready(&mut Context::from_waker(waker))
}

/// Polls `Registered::poll_write_ready` with a task context for `waker`.
fn poll_write_ready<S>(registration: &Registered<S>, waker: &Waker) -> Poll<Result<(), ReadinessError>>
where
    S: Source + Send + 'static,
{
    registration.poll_write_ready(&mut Context::from_waker(waker))
}

/// Extracts a ready value and panics when readiness has not arrived.
fn expect_ready<T>(poll: Poll<T>) -> T {
    match poll {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("the future must be ready"),
    }
}

/// Drives event-driven cycles until `condition` holds.
fn poll_until(driver: &mut MioDriver, mut condition: impl FnMut() -> bool) {
    // Each cycle wakes immediately on operating-system readiness rather than
    // polling on a short timer or treating a timeout as a test failure.
    while !condition() {
        driver.execute_cycle(&mut Cycle::new(Duration::from_mins(1))).unwrap();
    }
}

/// Verifies that a second concurrent `read_ready` future fails immediately
/// with `ReadinessError` without stranding the first waiter.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn concurrent_read_ready_future_fails_without_stranding_first_waiter() {
    use std::future::Future as _;

    let (io, mut mio_driver) = driver(DriverRole::Primary, Waker::noop().clone());
    let (receiver, sender) = udp_pair();
    let registration = io.register(receiver, Interest::READABLE).unwrap();

    {
        let first_counter = Arc::new(WakeCounter::default());
        let first_waker = Waker::from(Arc::clone(&first_counter));
        let second_counter = Arc::new(WakeCounter::default());
        let second_waker = Waker::from(Arc::clone(&second_counter));
        let mut first = std::pin::pin!(registration.read_ready());
        let mut second = std::pin::pin!(registration.read_ready());

        assert!(first.as_mut().poll(&mut Context::from_waker(&first_waker)).is_pending());
        let concurrent_error = expect_ready(second.as_mut().poll(&mut Context::from_waker(&second_waker))).unwrap_err();
        assert!(!concurrent_error.to_string().is_empty());
        assert_eq!(second_counter.count(), 0);

        sender.send(&[1]).unwrap();
        poll_until(&mut mio_driver, || first_counter.count() > 0);
        expect_ready(first.as_mut().poll(&mut Context::from_waker(&first_waker))).unwrap();
    }

    drop(registration);
    mio_driver.shutdown().unwrap();
}

/// Verifies that a second concurrent `write_ready` future fails immediately
/// with `ReadinessError` without stranding the first waiter.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn concurrent_write_ready_future_fails_without_stranding_first_waiter() {
    use std::future::Future as _;

    let (io, mut mio_driver) = driver(DriverRole::Primary, Waker::noop().clone());
    let socket = UdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let registration = io.register(socket, Interest::WRITABLE).unwrap();

    {
        let first_counter = Arc::new(WakeCounter::default());
        let first_waker = Waker::from(Arc::clone(&first_counter));
        let second_counter = Arc::new(WakeCounter::default());
        let second_waker = Waker::from(Arc::clone(&second_counter));
        let mut first = std::pin::pin!(registration.write_ready());
        let mut second = std::pin::pin!(registration.write_ready());

        assert!(first.as_mut().poll(&mut Context::from_waker(&first_waker)).is_pending());
        let concurrent_error = expect_ready(second.as_mut().poll(&mut Context::from_waker(&second_waker))).unwrap_err();
        assert!(!concurrent_error.to_string().is_empty());
        assert_eq!(second_counter.count(), 0);

        poll_until(&mut mio_driver, || first_counter.count() > 0);
        expect_ready(first.as_mut().poll(&mut Context::from_waker(&first_waker))).unwrap();
    }

    drop(registration);
    mio_driver.shutdown().unwrap();
}

/// Verifies that dropping a pending readiness future releases its direction so
/// a subsequent waiter can register and receive readiness.
#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn dropping_pending_readiness_future_releases_direction_for_next_waiter() {
    use std::future::Future as _;

    let (io, mut mio_driver) = driver(DriverRole::Primary, Waker::noop().clone());
    let (receiver, sender) = udp_pair();
    let registration = io.register(receiver, Interest::READABLE).unwrap();

    let first_counter = Arc::new(WakeCounter::default());
    let first_waker = Waker::from(Arc::clone(&first_counter));
    {
        let mut first = std::pin::pin!(registration.read_ready());
        assert!(first.as_mut().poll(&mut Context::from_waker(&first_waker)).is_pending());
    }

    {
        let second_counter = Arc::new(WakeCounter::default());
        let second_waker = Waker::from(Arc::clone(&second_counter));
        let mut second = std::pin::pin!(registration.read_ready());
        assert!(second.as_mut().poll(&mut Context::from_waker(&second_waker)).is_pending());

        sender.send(&[1]).unwrap();
        poll_until(&mut mio_driver, || second_counter.count() > 0);
        assert_eq!(first_counter.count(), 0);
        expect_ready(second.as_mut().poll(&mut Context::from_waker(&second_waker))).unwrap();
    }

    drop(registration);
    mio_driver.shutdown().unwrap();
}

/// Records wake counts deterministically for driver and waiter assertions.
#[derive(Default)]
struct WakeCounter(
    /// Stores the aggregate wake count across cloned wakers.
    AtomicUsize,
);

impl WakeCounter {
    /// Returns the total number of recorded wake calls.
    fn count(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }
}

impl Wake for WakeCounter {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

/// Verifies both the public operation context and the retained underlying
/// cause in an error chain.
fn assert_error_chain_contains(error: &(dyn Error + 'static), operation: &str, cause: &str) {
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

/// Sends a channel message whenever a driver wakes its Arty owner.
struct ChannelWake(
    /// Carries owner wake notifications into the test assertion.
    mpsc::Sender<()>,
);

impl Wake for ChannelWake {
    fn wake(self: Arc<Self>) {
        _ = self.0.send(());
    }
}

/// Records the threads that execute source lifecycle callbacks.
#[derive(Debug)]
struct RecordingSource {
    /// Receives the thread that calls `Source::register`.
    reporter: Option<mpsc::Sender<ThreadId>>,
    /// Receives the thread that calls `Source::deregister`.
    deregister_reporter: Option<mpsc::Sender<ThreadId>>,
    /// Receives the thread that owns source destruction.
    drop_reporter: Option<mpsc::Sender<ThreadId>>,
}

impl RecordingSource {
    /// Attaches a channel that receives the registration callback's thread.
    fn registration_reporter(mut self, reporter: mpsc::Sender<ThreadId>) -> Self {
        self.reporter = Some(reporter);
        self
    }

    /// Attaches a channel that receives the deregistration callback's thread.
    fn deregistration_reporter(mut self, reporter: mpsc::Sender<ThreadId>) -> Self {
        self.deregister_reporter = Some(reporter);
        self
    }

    /// Attaches a channel that receives the source drop thread.
    fn drop_reporter(mut self, reporter: mpsc::Sender<ThreadId>) -> Self {
        self.drop_reporter = Some(reporter);
        self
    }
}

impl Drop for RecordingSource {
    fn drop(&mut self) {
        if let Some(reporter) = &self.drop_reporter {
            _ = reporter.send(std::thread::current().id());
        }
    }
}

impl Source for RecordingSource {
    fn register(&mut self, registry: &Registry, token: Token, interests: Interest) -> io::Result<()> {
        if let Some(reporter) = &self.reporter {
            _ = reporter.send(std::thread::current().id());
        }
        _ = (registry, token, interests);
        Ok(())
    }

    fn reregister(&mut self, registry: &Registry, token: Token, interests: Interest) -> io::Result<()> {
        _ = (registry, token, interests);
        Ok(())
    }

    fn deregister(&mut self, registry: &Registry) -> io::Result<()> {
        if let Some(reporter) = &self.deregister_reporter {
            _ = reporter.send(std::thread::current().id());
        }
        _ = registry;
        Ok(())
    }
}

/// Produces a deterministic native deregistration failure.
struct FailingDeregisterSource;

impl Source for FailingDeregisterSource {
    fn register(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> io::Result<()> {
        Ok(())
    }

    fn reregister(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> io::Result<()> {
        Ok(())
    }

    fn deregister(&mut self, _registry: &Registry) -> io::Result<()> {
        Err(io::Error::other("scripted deregistration failure"))
    }
}

/// Panics during native registration to exercise rollback while unwinding.
struct PanickingRegisterSource;

impl Source for PanickingRegisterSource {
    fn register(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> io::Result<()> {
        panic!("scripted registration panic");
    }

    fn reregister(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> io::Result<()> {
        unreachable!("the test source never registers")
    }

    fn deregister(&mut self, _registry: &Registry) -> io::Result<()> {
        unreachable!("the test source never registers")
    }
}

/// Fails native registration and reports the failed token and cleanup thread.
struct FailingRegisterSource {
    /// Receives the token assigned to the failed registration attempt.
    token_tx: mpsc::Sender<Token>,
    /// Receives the thread that drops the source after failure.
    drop_tx: mpsc::Sender<ThreadId>,
}

impl Drop for FailingRegisterSource {
    fn drop(&mut self) {
        _ = self.drop_tx.send(std::thread::current().id());
    }
}

impl Source for FailingRegisterSource {
    fn register(&mut self, _registry: &Registry, token: Token, _interests: Interest) -> io::Result<()> {
        self.token_tx.send(token).unwrap();
        Err(io::Error::other("scripted registration failure"))
    }

    fn reregister(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> io::Result<()> {
        unreachable!("the test source never registers")
    }

    fn deregister(&mut self, _registry: &Registry) -> io::Result<()> {
        unreachable!("the test source never registers")
    }
}

/// Reports the token assigned by a successful registration.
struct TokenReportingSource(
    /// Receives the assigned registration token.
    mpsc::Sender<Token>,
);

impl Source for TokenReportingSource {
    fn register(&mut self, _registry: &Registry, token: Token, _interests: Interest) -> io::Result<()> {
        self.0.send(token).unwrap();
        Ok(())
    }

    fn reregister(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> io::Result<()> {
        Ok(())
    }

    fn deregister(&mut self, _registry: &Registry) -> io::Result<()> {
        Ok(())
    }
}

/// Provides a test source whose shared state is `!RefUnwindSafe`.
struct NotRefUnwindSafeSource {
    /// Uses interior mutability to prevent `RefUnwindSafe` implementation.
    _state: Cell<()>,
}

impl Source for NotRefUnwindSafeSource {
    fn register(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> io::Result<()> {
        Ok(())
    }

    fn reregister(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> io::Result<()> {
        Ok(())
    }

    fn deregister(&mut self, _registry: &Registry) -> io::Result<()> {
        Ok(())
    }
}
