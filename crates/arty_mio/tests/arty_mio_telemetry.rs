// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public telemetry behavior for Mio lifecycle and failure events.

#![allow(clippy::unwrap_used, reason = "test code")]

testing_aids::init_tracing!();

use std::error::Error as StdError;
use std::io;
use std::net::UdpSocket as StdUdpSocket;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use arty_io_core::{Cycle, Driver, DriverOptions, DriverRole, IoContext};
use arty_mio::{MioContext, MioDriver, MioOptions, Registered, RegistrationClosed};
use mio::event::Source;
use mio::net::UdpSocket;
use mio::{Interest, Registry, Token};
use observed::Value;
use observed_testing::{CapturedEvent, MockProcessor, TEST_ID, test_emitter};
use thread_aware::ThreadBuilder;
use thread_aware_core::ThreadAware;

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn lifecycle_events_emit_once_per_driver() {
    for (role, role_label) in [(DriverRole::Primary, "primary"), (DriverRole::Secondary, "secondary")] {
        let (sink, processor) = test_emitter(TEST_ID);
        let (_io, driver) = driver(MioOptions::default().sink(sink), role);

        assert_eq!(event_names(&processor), ["arty.mio.driver.started"]);

        driver.shutdown().unwrap();

        assert_eq!(event_names(&processor), ["arty.mio.driver.started", "arty.mio.driver.stopped"]);
        let events = processor.events();
        assert_dimension(&events[0], "io.driver.role", role_label);
        assert_dimension(&events[1], "outcome", "succeeded");
    }
}

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn driver_creation_failures_are_reported_for_thread_and_install_errors() {
    let (sink, processor) = test_emitter(TEST_ID);
    let mut io = MioContext::new(MioOptions::default().sink(sink));
    let current = ThreadBuilder::default().build(std::thread::current().id());
    io.relocate(None, &current);
    let driver = io
        .driver(DriverOptions::new(current, Waker::noop().clone(), DriverRole::Primary))
        .unwrap();

    let duplicate = ThreadBuilder::default().build(std::thread::current().id());
    _ = io
        .driver(DriverOptions::new(duplicate, Waker::noop().clone(), DriverRole::Primary))
        .unwrap_err();
    let foreign = std::thread::spawn(|| ThreadBuilder::default().build(std::thread::current().id()))
        .join()
        .unwrap();
    _ = io
        .driver(DriverOptions::new(foreign, Waker::noop().clone(), DriverRole::Primary))
        .unwrap_err();

    let failures = events_named(&processor, "arty.mio.driver.failed");
    assert_eq!(failures.len(), 2);
    assert!(failures.iter().all(|event| {
        event
            .dimensions()
            .into_iter()
            .any(|(field, value)| field == "operation" && value == Value::from("creation".to_owned()))
    }));
    driver.shutdown().unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn registration_failure_is_classified_and_reported_once() {
    let (sink, processor) = test_emitter(TEST_ID);
    let (io, driver) = driver(MioOptions::default().sink(sink), DriverRole::Primary);

    for _ in 0..2 {
        let error = io.register(FailingRegisterSource, Interest::READABLE).err().unwrap();
        assert!(error.to_string().starts_with("scripted registration failure"));
    }

    let failures = events_named(&processor, "arty.mio.source.operation_failed");
    assert_eq!(failures.len(), 1);
    assert_dimension(&failures[0], "operation", "registration");
    assert_dimension(&failures[0], "error.kind", "Other");
    assert_dimension(&failures[0], "error.message", "scripted registration failure");

    driver.shutdown().unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn closed_driver_registration_failure_is_reported() {
    let (sink, processor) = test_emitter(TEST_ID);
    let (io, driver) = driver(MioOptions::default().sink(sink), DriverRole::Primary);
    driver.shutdown().unwrap();

    let error = io.register(FailingRegisterSource, Interest::READABLE).err().unwrap();
    assert!(error.to_string().starts_with("the Arty Mio driver is closed"));
    let failures = events_named(&processor, "arty.mio.source.operation_failed");
    assert_eq!(failures.len(), 1);
    assert_dimension(&failures[0], "operation", "registration");
}

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn deregistration_failure_reports_the_source_and_driver_boundaries() {
    let (sink, processor) = test_emitter(TEST_ID);
    let (io, mut driver) = driver(MioOptions::default().sink(sink), DriverRole::Primary);
    let registration = io.register(FailingDeregisterSource, Interest::READABLE).unwrap();

    drop(registration);
    let error = driver.execute_cycle(&mut Cycle::new(Duration::ZERO)).unwrap_err();
    assert_error_chain_contains(&error, "could not deregister a native source", "scripted deregistration failure");

    let source_failure = events_named(&processor, "arty.mio.source.operation_failed");
    assert_eq!(source_failure.len(), 1);
    assert_dimension(&source_failure[0], "operation", "deregistration");
    assert_dimension(&source_failure[0], "error.kind", "Other");

    let driver_failure = events_named(&processor, "arty.mio.driver.failed");
    assert_eq!(driver_failure.len(), 1);
    assert_dimension(&driver_failure[0], "operation", "cycle");
    assert_dimension(&driver_failure[0], "error.kind", "Other");

    let registration = io.register(FailingDeregisterSource, Interest::READABLE).unwrap();
    drop(registration);
    let error = driver.shutdown().err().unwrap();
    assert_error_chain_contains(&error, "could not deregister a native source", "scripted deregistration failure");
    assert_eq!(events_named(&processor, "arty.mio.driver.failed").len(), 1);
}

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn shutdown_reports_an_unreported_driver_failure() {
    let (sink, processor) = test_emitter(TEST_ID);
    let (io, driver) = driver(MioOptions::default().sink(sink), DriverRole::Primary);
    let registration = io.register(FailingDeregisterSource, Interest::READABLE).unwrap();
    drop(registration);

    let error = driver.shutdown().err().unwrap();
    assert_error_chain_contains(&error, "could not deregister a native source", "scripted deregistration failure");
    let failures = events_named(&processor, "arty.mio.driver.failed");
    assert_eq!(failures.len(), 1);
    assert_dimension(&failures[0], "operation", "shutdown");
    let stopped = events_named(&processor, "arty.mio.driver.stopped");
    assert_dimension(&stopped[0], "outcome", "failed");
}

#[test]
fn unattached_context_failure_is_reported_once() {
    let (sink, processor) = test_emitter(TEST_ID);
    let io = MioContext::new(MioOptions::default().sink(sink));

    for _ in 0..2 {
        let error = io.register(FailingRegisterSource, Interest::READABLE).err().unwrap();
        assert!(
            error
                .to_string()
                .starts_with("the Arty Mio context is not attached to a worker driver")
        );
        assert_eq!(events_named(&processor, "arty.mio.context.attachment_failed").len(), 1);
    }

    let failures = events_named(&processor, "arty.mio.context.attachment_failed");
    assert_eq!(failures.len(), 1);
    assert_dimension(&failures[0], "error.kind", "NotConnected");
}

#[test]
#[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
fn successful_registration_and_readiness_emit_no_events() {
    let (sink, processor) = test_emitter(TEST_ID);
    let (io, mut driver) = driver(MioOptions::default().sink(sink), DriverRole::Primary);
    let receiver = UdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let sender = StdUdpSocket::bind("127.0.0.1:0").unwrap();
    sender.connect(receiver.local_addr().unwrap()).unwrap();
    let registration = io.register(receiver, Interest::READABLE).unwrap();

    sender.send(&[1]).unwrap();
    driver.execute_cycle(&mut Cycle::new(Duration::from_secs(1))).unwrap();
    assert!(poll_read_ready(&registration).is_ready());
    drop(registration);

    assert_eq!(event_names(&processor), ["arty.mio.driver.started"]);
    driver.shutdown().unwrap();
    assert_eq!(event_names(&processor), ["arty.mio.driver.started", "arty.mio.driver.stopped"]);
}

fn driver(options: MioOptions, role: DriverRole) -> (MioContext, MioDriver) {
    let mut io = MioContext::new(options);
    let worker = ThreadBuilder::default().build(std::thread::current().id());
    io.relocate(None, &worker);
    let driver = io.driver(DriverOptions::new(worker, Waker::noop().clone(), role)).unwrap();
    (io, driver)
}

fn poll_read_ready<S>(registration: &Registered<S>) -> Poll<Result<(), RegistrationClosed>>
where
    S: Source + Send + 'static,
{
    registration.poll_read_ready(&mut Context::from_waker(Waker::noop()))
}

/// Checks that an error exposes both operation context and its retained cause.
fn assert_error_chain_contains(error: &(dyn StdError + 'static), operation: &str, cause: &str) {
    assert!(
        error.to_string().contains(operation),
        "error did not report operation context {operation:?}: {error}"
    );

    let mut source = error.source();
    let mut retained = false;
    while let Some(error) = source {
        if error.to_string().contains(cause) {
            retained = true;
            break;
        }
        source = error.source();
    }

    assert!(retained, "error chain did not retain cause {cause:?}");
}

fn event_names(processor: &MockProcessor) -> Vec<String> {
    processor.events().iter().map(|event| event.name().to_owned()).collect()
}

fn events_named(processor: &MockProcessor, name: &str) -> Vec<CapturedEvent> {
    processor.events().into_iter().filter(|event| event.name() == name).collect()
}

fn assert_dimension(event: &CapturedEvent, key: &str, expected: &str) {
    let value = event
        .dimensions()
        .into_iter()
        .find_map(|(field, value)| (field == key).then_some(value))
        .unwrap();
    if key == "error.message" {
        assert!(matches!(&value, Value::String(_)));
        if let Value::String(value) = value {
            assert!(value.as_str().starts_with(expected));
        }
    } else {
        assert_eq!(value, Value::from(expected.to_owned()));
    }
}

/// Fails registration to exercise registration-error telemetry.
struct FailingRegisterSource;

impl Source for FailingRegisterSource {
    fn register(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> io::Result<()> {
        Err(io::Error::other("scripted registration failure"))
    }

    fn reregister(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> io::Result<()> {
        unreachable!("the test source never registers")
    }

    fn deregister(&mut self, _registry: &Registry) -> io::Result<()> {
        unreachable!("the test source never registers")
    }
}

/// Fails deregistration to exercise deregistration-error telemetry.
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
