// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public API contracts available without optional features.

use std::error::Error as _;
use std::fmt::{self, Write as _};
use std::future::Future as _;
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant, SystemTime, SystemTimeError};

use thread_aware::ThreadAware as _;
use tick::runtime::{ClockDriver, InactiveClock, Isolated, Shared};
use tick::{Clock, Delay, Error, SimpleClock, Stopwatch, Timer, TimerTick};

/// Counts inline driver notifications without publishing other state.
///
/// Relaxed ordering is sufficient because each test reads the tally synchronously
/// after the wake callback returns, and the atomic does not publish related state.
#[derive(Debug)]
struct CountingWake(AtomicUsize);

impl Wake for CountingWake {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

struct FailingWriter;

impl fmt::Write for FailingWriter {
    fn write_str(&mut self, _value: &str) -> fmt::Result {
        Err(fmt::Error)
    }
}

#[test]
fn public_types_have_their_threading_and_clone_contracts() {
    static_assertions::assert_impl_all!(Clock: Send, Sync, Clone, AsRef<Clock>);
    static_assertions::assert_impl_all!(Delay: Send, Sync);
    static_assertions::assert_impl_all!(Error: Send, Sync, thread_aware::ThreadAware);
    static_assertions::assert_impl_all!(InactiveClock: Send, Sync, Clone);
    static_assertions::assert_impl_all!(InactiveClock<Shared>: Send, Sync);
    static_assertions::assert_not_impl_any!(InactiveClock<Shared>: Clone);
    static_assertions::assert_impl_all!(Timer: Send, Sync);
    static_assertions::assert_impl_all!(TimerTick: Send, Sync, UnwindSafe, RefUnwindSafe);
    static_assertions::assert_not_impl_any!(TimerTick: Clone, Copy);
    static_assertions::assert_impl_all!(SimpleClock: Send, Sync, Clone, AsRef<SimpleClock>);
    static_assertions::assert_impl_all!(Stopwatch: Send, Sync, thread_aware::ThreadAware);
    static_assertions::assert_impl_all!(ClockDriver: Send, Sync);
    static_assertions::assert_not_impl_all!(ClockDriver: Clone);
    static_assertions::assert_impl_all!(Isolated: Send, Sync, Clone, Copy);
}

#[test]
fn inactive_clock_relocation_preserves_original_isolated_registration() {
    let builder = thread_aware::ThreadBuilder::default();
    let source = builder.build(std::thread::spawn(|| std::thread::current().id()).join().unwrap());
    let destination = builder.build(std::thread::current().id());
    let mut inactive = InactiveClock::new_isolated();

    let mut source_inactive = inactive.clone();
    source_inactive.relocate(None, &source);
    let source_wake = Arc::new(CountingWake(AtomicUsize::new(0)));
    let _source = source_inactive.activate(Waker::from(Arc::clone(&source_wake)));

    inactive.relocate(None, &destination);
    let destination_inactive = inactive.clone();
    let destination_wake = Arc::new(CountingWake(AtomicUsize::new(0)));
    let _destination = destination_inactive.activate(Waker::from(Arc::clone(&destination_wake)));

    inactive.relocate(Some(&destination), &source);
    let (clock, _driver) = inactive.activate(Waker::noop().clone());
    let source_before = source_wake.0.load(Ordering::Relaxed);
    let destination_before = destination_wake.0.load(Ordering::Relaxed);
    let mut delay = std::pin::pin!(clock.delay(Duration::from_secs(1)));
    let mut context = Context::from_waker(Waker::noop());
    assert!(delay.as_mut().poll(&mut context).is_pending());

    // `InactiveClock::activate` guarantees the owning driver is notified when a timer is
    // registered, without promising an exact wake count per event.
    assert!(source_wake.0.load(Ordering::Relaxed) > source_before);
    assert_eq!(destination_wake.0.load(Ordering::Relaxed), destination_before);
}

#[cfg_attr(
    miri,
    ignore = "requires a live host wall-clock read through SystemTime::now(), which Miri does not support; native and cargo careful retain coverage"
)]
#[test]
fn system_clock_reads_current_system_time() {
    let before = SystemTime::now();
    let (clock, _driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());

    assert!(clock.system_time() >= before);
}

#[cfg_attr(
    miri,
    ignore = "requires live host wall-clock reads through SystemTime::now(), which Miri does not support; native and cargo careful retain conversion coverage"
)]
#[test]
fn simple_clock_system_time_as_converts_successfully() {
    let before = SystemTime::now();
    let clock = SimpleClock::new_system();
    let converted = clock.system_time_as::<SystemTime>();
    let after = SystemTime::now();

    assert!((before..=after).contains(&converted));
}

#[test]
fn system_clock_instant_uses_the_system_instant_domain() {
    let before = Instant::now();
    let (clock, _driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
    let clock_instant = clock.instant();
    let after = Instant::now();

    assert!((before..=after).contains(&clock_instant));
}

#[cfg_attr(
    miri,
    ignore = "requires a live host wall-clock read through SystemTime::now(), which Miri does not support; native and cargo careful retain public conversion coverage"
)]
#[test]
fn system_time_as_converts_to_a_supported_public_type() {
    let (clock, _driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());

    let converted: SystemTime = clock.system_time_as();

    assert!(converted <= SystemTime::now());
}

#[test]
fn simple_system_clock_is_monotonic() {
    let clock = SimpleClock::new_system();
    let first = clock.instant();
    let second = clock.instant();

    assert!(second >= first);
}

#[test]
fn stopwatch_accepts_every_public_time_source_shape() {
    let simple_clock = SimpleClock::new_system();
    let (clock, _driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
    let clock_ref: &Clock = clock.as_ref();

    assert!(std::ptr::eq(std::ptr::from_ref(clock_ref), std::ptr::from_ref(&clock)));
    let _ = Stopwatch::new(&clock);
    let _ = Stopwatch::new(clock);
    let _ = Stopwatch::new(&simple_clock);
    let _ = Stopwatch::new(simple_clock);
}

#[test]
fn zero_delay_is_immediately_ready() {
    let (clock, _driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
    let mut delay = Delay::new(&clock, Duration::ZERO);

    assert_eq!(poll_delay(&mut delay), Poll::Ready(()));
}

#[test]
fn maximum_delay_stays_pending_without_a_driver_deadline() {
    let (clock, mut driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
    let mut delay = Delay::new(&clock, Duration::MAX);

    assert_eq!(poll_delay(&mut delay), Poll::Pending);
    assert_eq!(driver.advance_timers(Instant::now()).unwrap(), None);
}

#[test]
fn overflowing_delay_stays_pending_without_a_driver_deadline() {
    let (clock, mut driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
    let mut delay = Delay::new(&clock, Duration::MAX.saturating_sub(Duration::from_millis(1)));

    assert_eq!(poll_delay(&mut delay), Poll::Pending);
    assert_eq!(driver.advance_timers(Instant::now()).unwrap(), None);
    assert_eq!(poll_delay(&mut delay), Poll::Pending);
}

#[test]
fn dropping_a_delay_removes_its_public_driver_deadline() {
    let (clock, mut driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
    let mut delay = Delay::new(&clock, Duration::from_mins(1));
    assert_eq!(poll_delay(&mut delay), Poll::Pending);
    assert!(driver.advance_timers(Instant::now()).unwrap().is_some());

    drop(delay);

    assert_eq!(driver.advance_timers(Instant::now()).unwrap(), None);
}

#[test]
fn driver_consumed_delay_completes_before_the_precise_clock_reaches_its_deadline() {
    let (clock, mut driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
    let mut delay = Delay::new(&clock, Duration::from_mins(1));
    let waker = Waker::noop().clone();
    let mut context = Context::from_waker(&waker);
    let before_registration = Instant::now();
    assert_eq!(std::pin::pin!(&mut delay).poll(&mut context), Poll::Pending);
    let deadline = driver.advance_timers(before_registration).unwrap().unwrap();

    assert_eq!(driver.advance_timers(deadline).unwrap(), None);

    assert_eq!(std::pin::pin!(&mut delay).poll(&mut context), Poll::Ready(()));
}

#[test]
fn periodic_timer_is_lazy_and_first_poll_is_pending() {
    let (clock, mut driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
    let mut timer = Timer::new(&clock, Duration::from_mins(1));
    let now = Instant::now();
    assert_eq!(driver.advance_timers(now).unwrap(), None);

    assert!(poll_timer(&mut timer).is_pending());
    let deadline = driver.advance_timers(now).unwrap().unwrap();
    assert!(poll_timer(&mut timer).is_pending());

    assert_eq!(driver.advance_timers(now).unwrap(), Some(deadline));
}

#[test]
fn registered_periodic_timer_remains_pending_before_its_deadline() {
    let (clock, _driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
    let mut timer = Timer::new(&clock, Duration::from_mins(1));
    let waker = Waker::noop().clone();
    let mut context = Context::from_waker(&waker);

    assert!(std::pin::pin!(timer.next()).poll(&mut context).is_pending());
    assert!(std::pin::pin!(timer.next()).poll(&mut context).is_pending());
}

#[test]
fn near_maximum_period_never_registers_a_deadline() {
    let (clock, mut driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
    let mut timer = Timer::new(&clock, Duration::MAX.saturating_sub(Duration::from_millis(1)));

    assert!(poll_timer(&mut timer).is_pending());
    assert!(poll_timer(&mut timer).is_pending());
    assert_eq!(driver.advance_timers(Instant::now()).unwrap(), None);
}

#[test]
fn dropping_a_periodic_timer_removes_its_public_driver_deadline() {
    let (clock, mut driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
    let mut timer = Timer::new(&clock, Duration::from_mins(1));
    assert!(poll_timer(&mut timer).is_pending());
    assert!(driver.advance_timers(Instant::now()).unwrap().is_some());

    drop(timer);

    assert_eq!(driver.advance_timers(Instant::now()).unwrap(), None);
}

#[test]
fn driver_consumed_periodic_timer_yields_before_precise_time_reaches_its_deadline() {
    let (clock, mut driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
    let mut timer = Timer::new(&clock, Duration::from_mins(1));
    let waker = Waker::noop().clone();
    let mut context = Context::from_waker(&waker);
    let before_registration = Instant::now();
    assert!(std::pin::pin!(timer.next()).poll(&mut context).is_pending());
    let deadline = driver.advance_timers(before_registration).unwrap().unwrap();

    assert_eq!(driver.advance_timers(deadline).unwrap(), None);

    assert!(std::pin::pin!(timer.next()).poll(&mut context).is_ready());
    assert!(std::pin::pin!(timer.next()).poll(&mut context).is_pending());
}

#[test]
fn clock_gone_error_is_public_and_has_no_source() {
    let (clock, mut driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
    drop(clock);

    let error = driver.advance_timers(Instant::now()).unwrap_err();

    assert_eq!(error.to_string(), "all clock owners have been dropped");
    assert!(error.source().is_none());
}

#[test]
fn system_time_error_conversion_preserves_message_and_source() {
    let later = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
    let source = SystemTime::UNIX_EPOCH.duration_since(later).unwrap_err();
    let expected_duration = source.duration();

    let error = Error::from(source);

    assert_eq!(write!(FailingWriter, "{error}"), Err(fmt::Error));
    // Intentional implementation-detail check: conversion must retain the original SystemTimeError.
    let source = std::iter::successors(error.source(), |source| (*source).source())
        .find_map(|source| source.downcast_ref::<SystemTimeError>())
        .expect("conversion error must retain the SystemTimeError");
    assert_eq!(source.duration(), expected_duration);
    assert!(!error.is_timeout());
}

#[test]
fn pending_delay_keeps_the_driver_alive_after_the_original_clock_is_dropped() {
    let now = Instant::now();
    let (clock, mut driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
    let mut delay = clock.delay(Duration::from_secs(1));
    assert_eq!(poll_delay(&mut delay), Poll::Pending);
    drop(clock);

    driver.advance_timers(now).unwrap();
    driver.advance_timers(now + Duration::from_secs(2)).unwrap();
    drop(delay);

    driver.advance_timers(now + Duration::from_secs(2)).unwrap_err();
}

fn poll_delay(delay: &mut Delay) -> Poll<()> {
    let mut context = Context::from_waker(Waker::noop());
    std::pin::pin!(delay).poll(&mut context)
}

fn poll_timer(timer: &mut Timer) -> Poll<TimerTick> {
    let mut context = Context::from_waker(Waker::noop());
    std::pin::pin!(timer.next()).poll(&mut context)
}
