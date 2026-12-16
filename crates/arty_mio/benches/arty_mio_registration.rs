// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Measures registration lifecycle costs with Criterion and the metabench
//! harness.
//!
//! The benchmark covers real loopback UDP registration, bookkeeping at low and
//! high active-table sizes for primary and secondary drivers, deregistration at
//! the same scales, and steady-state registration with telemetry disabled or
//! connected to an `observed::Sink`.

#![allow(missing_docs, reason = "benchmark code")]
#![expect(clippy::unwrap_used, reason = "benchmark fixture failures provide sufficient context")]

use std::borrow::{Borrow, BorrowMut};
use std::hint::black_box;
use std::io;
use std::num::NonZeroUsize;
use std::task::Waker;
use std::time::{Duration, Instant};

use arty_io_core::{Cycle, Driver, DriverOptions, DriverRole, IoContext};
use arty_mio::{MioContext, MioOptions, Registered};
use criterion::{BenchmarkId, Criterion};
use mio::event::Source;
use mio::net::UdpSocket;
use mio::{Interest, Registry, Token};
use observed::Sink;
use observed_testing::{TEST_ID, test_emitter};
use thread_aware::ThreadBuilder;
use thread_aware_core::ThreadAware;

type MioDriver = <MioContext as IoContext>::Driver;

const REGISTER_PRIMARY_GROUP: &str = "arty_mio_registration/register/primary";
const REGISTER_SECONDARY_GROUP: &str = "arty_mio_registration/register/secondary";
const REGISTER_UDP_GROUP: &str = "arty_mio_registration/register_udp";
const DEREGISTER_PRIMARY_GROUP: &str = "arty_mio_registration/deregister/primary";
const DEREGISTER_SECONDARY_GROUP: &str = "arty_mio_registration/deregister/secondary";
const TELEMETRY_GROUP: &str = "arty_mio_registration/telemetry";
/// Selects the low active-table size for registration scaling benchmarks.
///
/// The low and high values are deliberately arbitrary comparison points. Keep
/// the numeric metabench case labels synchronized if this value changes.
const LOW_REGISTRATIONS: NonZeroUsize = NonZeroUsize::new(1).unwrap();
/// Selects the high active-table size for registration scaling benchmarks.
///
/// The low and high values are deliberately arbitrary comparison points. Keep
/// the numeric metabench case labels synchronized if this value changes.
const HIGH_REGISTRATIONS: NonZeroUsize = NonZeroUsize::new(1_024).unwrap();

/// Provides a no-op Mio source that isolates registration bookkeeping from
/// operating-system socket calls.
#[derive(Default)]
struct BenchSource;

impl Source for BenchSource {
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

/// Owns a context, selected driver, and target-size registration table for
/// registration lifecycle benchmarks.
struct RegistrationState {
    /// Performs the measured registrations on the selected driver.
    io: MioContext,
    /// Keeps background registrations alive at the target table size.
    registrations: Vec<Registered<BenchSource>>,
    /// Keeps the selected driver alive, then moves into `shutdown()` after the
    /// registration table is cleared.
    driver: Option<MioDriver>,
}

impl RegistrationState {
    /// Pre-populates one fewer than `active_count` entries so the measured
    /// registration reaches the target table size.
    fn registering(role: DriverRole, active_count: NonZeroUsize, sink: Option<Sink>) -> Self {
        let mut state = Self::new(role, sink);
        for _ in 1..active_count.get() {
            state
                .registrations
                .push(state.io.register(BenchSource, Interest::READABLE).unwrap());
        }
        state
    }

    /// Pre-populates `active_count` entries so dropping one measures
    /// deregistration from the target table size.
    fn deregistering(role: DriverRole, active_count: NonZeroUsize) -> Self {
        let mut state = Self::new(role, None);
        for _ in 0..active_count.get() {
            state
                .registrations
                .push(state.io.register(BenchSource, Interest::READABLE).unwrap());
        }
        state
    }

    /// Creates a context and driver for `role`, optionally attaching a
    /// telemetry sink.
    fn new(role: DriverRole, sink: Option<Sink>) -> Self {
        let options = sink.map_or_else(MioOptions::default, |sink| MioOptions::default().sink(sink));
        let mut io = MioContext::new(options);
        let thread = ThreadBuilder::default().build(std::thread::current().id());
        io.relocate(None, &thread);
        let driver = io.driver(DriverOptions::new(thread, Waker::noop().clone(), role)).unwrap();
        Self {
            io,
            registrations: Vec::new(),
            driver: Some(driver),
        }
    }

    /// Performs the one-source registration used as the measured operation.
    fn register(&self) -> Registered<BenchSource> {
        self.io.register(BenchSource, Interest::READABLE).unwrap()
    }
}

impl Drop for RegistrationState {
    fn drop(&mut self) {
        self.registrations.clear();
        self.driver.take().unwrap().shutdown().unwrap();
    }
}

/// Stages an unregistered loopback UDP socket for real registration
/// benchmarks.
struct UdpRegistrationState {
    /// Performs the measured UDP registration.
    io: MioContext,
    /// Moves into the measured registration and receives a fresh socket
    /// during untimed preparation.
    source: Option<UdpSocket>,
    /// Keeps the primary driver alive and moves into `shutdown()` during
    /// teardown.
    driver: Option<MioDriver>,
}

impl UdpRegistrationState {
    /// Starts a primary driver, warms up a register-drop-cycle sequence, and
    /// prepares a fresh socket so one-time setup does not skew measurement.
    fn new() -> Self {
        let mut io = MioContext::new(MioOptions::default());
        let thread = ThreadBuilder::default().build(std::thread::current().id());
        io.relocate(None, &thread);
        let driver = io
            .driver(DriverOptions::new(thread, Waker::noop().clone(), DriverRole::Primary))
            .unwrap();
        let source = UdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let mut state = Self {
            io,
            source: Some(source),
            driver: Some(driver),
        };
        let registration = state.io.register(state.source.take().unwrap(), Interest::READABLE).unwrap();
        drop(registration);
        state
            .driver
            .as_mut()
            .unwrap()
            .execute_cycle(&mut Cycle::new(Duration::ZERO))
            .unwrap();
        state.prepare();
        state
    }

    /// Binds a fresh unregistered loopback socket outside the timed
    /// registration operation.
    fn prepare(&mut self) {
        self.source = Some(UdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap());
    }
}

impl Drop for UdpRegistrationState {
    fn drop(&mut self) {
        self.driver.take().unwrap().shutdown().unwrap();
    }
}

/// Times only `RegistrationState::register`, dropping each registration
/// outside the measured window.
fn time_register(state: &RegistrationState, iterations: u64) -> Duration {
    let mut elapsed = Duration::ZERO;
    for _ in 0..iterations {
        let start = Instant::now();
        let registration = black_box(state.register());
        elapsed += start.elapsed();
        drop(registration);
    }
    elapsed
}

/// Pops and drops one registration inside the timed window, then restores the
/// target table size outside it.
fn time_deregister(state: &mut RegistrationState, iterations: u64) -> Duration {
    let mut elapsed = Duration::ZERO;
    for _ in 0..iterations {
        let registration = state.registrations.pop().unwrap();
        let start = Instant::now();
        drop(black_box(registration));
        elapsed += start.elapsed();
        state.registrations.push(state.register());
    }
    elapsed
}

#[metabench::benchmark(REGISTER_UDP, REGISTER_UDP_GROUP, "primary")]
#[bench::state(Box::new(UdpRegistrationState::new()))]
fn register_udp<S: BorrowMut<UdpRegistrationState>>(mut state: S) -> (Registered<UdpSocket>, S) {
    let state_ref = state.borrow_mut();
    let registration = state_ref.io.register(state_ref.source.take().unwrap(), Interest::READABLE).unwrap();
    (registration, state)
}

#[metabench::benchmark(REGISTER_PRIMARY_LOW, REGISTER_PRIMARY_GROUP, "1")]
#[bench::state(Box::new(RegistrationState::registering(DriverRole::Primary, LOW_REGISTRATIONS, None)))]
fn register_primary_low<S: Borrow<RegistrationState>>(state: S) -> (Registered<BenchSource>, S) {
    (state.borrow().register(), state)
}

#[metabench::benchmark(REGISTER_PRIMARY_HIGH, REGISTER_PRIMARY_GROUP, "1024")]
#[bench::state(Box::new(RegistrationState::registering(DriverRole::Primary, HIGH_REGISTRATIONS, None)))]
fn register_primary_high<S: Borrow<RegistrationState>>(state: S) -> (Registered<BenchSource>, S) {
    (state.borrow().register(), state)
}

#[metabench::benchmark(REGISTER_SECONDARY_LOW, REGISTER_SECONDARY_GROUP, "1")]
#[bench::state(Box::new(RegistrationState::registering(DriverRole::Secondary, LOW_REGISTRATIONS, None)))]
fn register_secondary_low<S: Borrow<RegistrationState>>(state: S) -> (Registered<BenchSource>, S) {
    (state.borrow().register(), state)
}

#[metabench::benchmark(REGISTER_SECONDARY_HIGH, REGISTER_SECONDARY_GROUP, "1024")]
#[bench::state(Box::new(RegistrationState::registering(DriverRole::Secondary, HIGH_REGISTRATIONS, None)))]
fn register_secondary_high<S: Borrow<RegistrationState>>(state: S) -> (Registered<BenchSource>, S) {
    (state.borrow().register(), state)
}

#[metabench::benchmark(DEREGISTER_PRIMARY_LOW, DEREGISTER_PRIMARY_GROUP, "1")]
#[bench::state(Box::new(RegistrationState::deregistering(DriverRole::Primary, LOW_REGISTRATIONS)))]
fn deregister_primary_low<S: BorrowMut<RegistrationState>>(mut state: S) -> ((), S) {
    let registration = state.borrow_mut().registrations.pop().unwrap();
    drop(registration);
    ((), state)
}

#[metabench::benchmark(DEREGISTER_PRIMARY_HIGH, DEREGISTER_PRIMARY_GROUP, "1024")]
#[bench::state(Box::new(RegistrationState::deregistering(DriverRole::Primary, HIGH_REGISTRATIONS)))]
fn deregister_primary_high<S: BorrowMut<RegistrationState>>(mut state: S) -> ((), S) {
    let registration = state.borrow_mut().registrations.pop().unwrap();
    drop(registration);
    ((), state)
}

#[metabench::benchmark(DEREGISTER_SECONDARY_LOW, DEREGISTER_SECONDARY_GROUP, "1")]
#[bench::state(Box::new(RegistrationState::deregistering(DriverRole::Secondary, LOW_REGISTRATIONS)))]
fn deregister_secondary_low<S: BorrowMut<RegistrationState>>(mut state: S) -> ((), S) {
    let registration = state.borrow_mut().registrations.pop().unwrap();
    drop(registration);
    ((), state)
}

#[metabench::benchmark(DEREGISTER_SECONDARY_HIGH, DEREGISTER_SECONDARY_GROUP, "1024")]
#[bench::state(Box::new(RegistrationState::deregistering(DriverRole::Secondary, HIGH_REGISTRATIONS)))]
fn deregister_secondary_high<S: BorrowMut<RegistrationState>>(mut state: S) -> ((), S) {
    let registration = state.borrow_mut().registrations.pop().unwrap();
    drop(registration);
    ((), state)
}

#[metabench::benchmark(REGISTER_TELEMETRY_DISABLED, TELEMETRY_GROUP, "disabled")]
#[bench::state(Box::new(RegistrationState::registering(DriverRole::Primary, LOW_REGISTRATIONS, None)))]
fn register_telemetry_disabled<S: Borrow<RegistrationState>>(state: S) -> (Registered<BenchSource>, S) {
    (state.borrow().register(), state)
}

#[metabench::benchmark(REGISTER_TELEMETRY_ENABLED, TELEMETRY_GROUP, "enabled")]
#[bench::state(enabled_telemetry_state())]
fn register_telemetry_enabled<S: Borrow<RegistrationState>>(state: S) -> (Registered<BenchSource>, S) {
    (state.borrow().register(), state)
}

/// Builds registration state with an `observed_testing` emitter sink so
/// active-sink overhead can be compared with the default no-op sink.
fn enabled_telemetry_state() -> Box<RegistrationState> {
    let (sink, processor) = test_emitter(TEST_ID);
    black_box(&processor);
    Box::new(RegistrationState::registering(DriverRole::Primary, LOW_REGISTRATIONS, Some(sink)))
}

/// Registers Criterion groups matching the metabench benchmark identities.
fn criterion_benchmarks(criterion: &mut Criterion) {
    let mut udp = criterion.benchmark_group(REGISTER_UDP_GROUP);
    let mut state = UdpRegistrationState::new();
    udp.bench_function(BenchmarkId::new(REGISTER_UDP.benchmark_name(), "state"), |bencher| {
        bencher.iter_custom(|iterations| {
            let mut elapsed = Duration::ZERO;
            for _ in 0..iterations {
                let start = Instant::now();
                let registration = register_udp(black_box(&mut state)).0;
                elapsed += start.elapsed();
                drop(registration);
                state
                    .driver
                    .as_mut()
                    .unwrap()
                    .execute_cycle(&mut Cycle::new(Duration::ZERO))
                    .unwrap();
                state.prepare();
            }
            elapsed
        });
    });
    drop(state);
    udp.finish();

    for (group_name, role, cases) in [
        (
            REGISTER_PRIMARY_GROUP,
            DriverRole::Primary,
            [
                (LOW_REGISTRATIONS, REGISTER_PRIMARY_LOW),
                (HIGH_REGISTRATIONS, REGISTER_PRIMARY_HIGH),
            ],
        ),
        (
            REGISTER_SECONDARY_GROUP,
            DriverRole::Secondary,
            [
                (LOW_REGISTRATIONS, REGISTER_SECONDARY_LOW),
                (HIGH_REGISTRATIONS, REGISTER_SECONDARY_HIGH),
            ],
        ),
    ] {
        let mut register = criterion.benchmark_group(group_name);
        for (count, identity) in cases {
            let state = RegistrationState::registering(role, count, None);
            register.bench_function(BenchmarkId::new(identity.benchmark_name(), "state"), |bencher| {
                bencher.iter_custom(|iterations| time_register(black_box(&state), iterations));
            });
            drop(state);
        }
        register.finish();
    }

    for (group_name, role, cases) in [
        (
            DEREGISTER_PRIMARY_GROUP,
            DriverRole::Primary,
            [
                (LOW_REGISTRATIONS, DEREGISTER_PRIMARY_LOW),
                (HIGH_REGISTRATIONS, DEREGISTER_PRIMARY_HIGH),
            ],
        ),
        (
            DEREGISTER_SECONDARY_GROUP,
            DriverRole::Secondary,
            [
                (LOW_REGISTRATIONS, DEREGISTER_SECONDARY_LOW),
                (HIGH_REGISTRATIONS, DEREGISTER_SECONDARY_HIGH),
            ],
        ),
    ] {
        let mut deregister = criterion.benchmark_group(group_name);
        for (count, identity) in cases {
            let mut state = RegistrationState::deregistering(role, count);
            deregister.bench_function(BenchmarkId::new(identity.benchmark_name(), "state"), |bencher| {
                bencher.iter_custom(|iterations| time_deregister(black_box(&mut state), iterations));
            });
            drop(state);
        }
        deregister.finish();
    }

    let disabled = RegistrationState::registering(DriverRole::Primary, LOW_REGISTRATIONS, None);
    let enabled = enabled_telemetry_state();
    let mut telemetry = criterion.benchmark_group(TELEMETRY_GROUP);
    telemetry.bench_function(BenchmarkId::new(REGISTER_TELEMETRY_DISABLED.benchmark_name(), "state"), |bencher| {
        bencher.iter_custom(|iterations| time_register(black_box(&disabled), iterations));
    });
    telemetry.bench_function(BenchmarkId::new(REGISTER_TELEMETRY_ENABLED.benchmark_name(), "state"), |bencher| {
        bencher.iter_custom(|iterations| time_register(black_box(&enabled), iterations));
    });
    telemetry.finish();
}

metabench::main!(
    criterion = criterion_benchmarks,
    benchmarks = [
        REGISTER_UDP,
        REGISTER_PRIMARY_LOW,
        REGISTER_PRIMARY_HIGH,
        REGISTER_SECONDARY_LOW,
        REGISTER_SECONDARY_HIGH,
        DEREGISTER_PRIMARY_LOW,
        DEREGISTER_PRIMARY_HIGH,
        DEREGISTER_SECONDARY_LOW,
        DEREGISTER_SECONDARY_HIGH,
        REGISTER_TELEMETRY_DISABLED,
        REGISTER_TELEMETRY_ENABLED
    ],
    allocator = std::alloc::System,
);
