// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Measures driver-level operations with Criterion and the metabench harness.
//!
//! The benchmark covers driver waker wake-ups for primary and secondary roles,
//! wake-up-driven `execute_cycle` calls at low and high registration-table
//! sizes, loopback UDP readiness delivery followed by
//! `Registered::poll_read_ready`, and fixed-size loopback TCP echo round trips.

#![allow(missing_docs, reason = "benchmark code")]
#![expect(clippy::unwrap_used, reason = "benchmark fixture failures provide sufficient context")]
#![expect(clippy::panic, reason = "benchmark fixture and transport failures cannot continue")]

use std::borrow::{Borrow, BorrowMut};
use std::hint::black_box;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream as StdTcpStream, UdpSocket as StdUdpSocket};
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use arty_io_core::{Cycle, Driver, DriverOptions, DriverRole, IoContext};
use arty_mio::{MioContext, MioOptions, Registered, RegistrationClosed};
use criterion::{BenchmarkId, Criterion, Throughput};
use mio::event::Source;
use mio::net::{TcpStream, UdpSocket};
use mio::{Interest, Registry, Token};
use thread_aware::ThreadBuilder;
use thread_aware_core::ThreadAware;

type MioDriver = <MioContext as IoContext>::Driver;

const WAKER_PRIMARY_GROUP: &str = "arty_mio_driver/waker/primary";
const WAKER_SECONDARY_GROUP: &str = "arty_mio_driver/waker/secondary";
const WAKEUP_PRIMARY_GROUP: &str = "arty_mio_driver/execute_cycle_wakeup/primary";
const WAKEUP_SECONDARY_GROUP: &str = "arty_mio_driver/execute_cycle_wakeup/secondary";
const UDP_READY_PRIMARY_GROUP: &str = "arty_mio_driver/execute_cycle_udp_ready/primary";
const UDP_READY_SECONDARY_GROUP: &str = "arty_mio_driver/execute_cycle_udp_ready/secondary";
const TCP_ROUNDTRIP_GROUP: &str = "arty_mio_driver/loopback_tcp_roundtrip";
/// Selects the low active-table size for driver scaling benchmarks.
///
/// The low and high values are deliberately arbitrary comparison points. High
/// UDP cases use one real socket and fill the remaining slots with inert
/// `BenchSource` entries. Keep the numeric metabench case labels synchronized
/// if this value changes.
const LOW_REGISTRATIONS: NonZeroUsize = NonZeroUsize::new(1).unwrap();
/// Selects the high active-table size for driver scaling benchmarks.
///
/// The low and high values are deliberately arbitrary comparison points. High
/// UDP cases use one real socket and fill the remaining slots with inert
/// `BenchSource` entries. Keep the numeric metabench case labels synchronized
/// if this value changes.
const HIGH_REGISTRATIONS: NonZeroUsize = NonZeroUsize::new(1_024).unwrap();
/// Selects the small payload for loopback TCP round-trip benchmarks.
///
/// The low and high values are deliberately arbitrary points that compare
/// per-round-trip overhead with larger multi-chunk transfers. Keep the numeric
/// metabench case labels synchronized if this value changes.
const LOW_PAYLOAD: NonZeroUsize = NonZeroUsize::new(64).unwrap();
/// Selects the large payload for loopback TCP round-trip benchmarks.
///
/// The low and high values are deliberately arbitrary points that compare
/// per-round-trip overhead with larger multi-chunk transfers. Keep the numeric
/// metabench case labels synchronized if this value changes.
const HIGH_PAYLOAD: NonZeroUsize = NonZeroUsize::new(65_536).unwrap();
/// Limits untimed retries when loopback readiness lags the first driver cycle.
///
/// The retry path handles transient operating-system completion delays without
/// allowing a driver regression to make a Criterion iteration run forever.
const UDP_READY_RETRIES: usize = 1_024;

/// Provides a no-op Mio source that populates the registration table without
/// allocating operating-system socket handles.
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

/// Signals a channel when a secondary driver wakes its Arty owner.
struct ChannelWake(
    /// Sends each owner wake so fixture setup can observe event queuing outside
    /// the measured region.
    mpsc::Sender<()>,
);

impl Wake for ChannelWake {
    fn wake(self: Arc<Self>) {
        _ = self.0.send(());
    }
}

/// Owns a driver, cached waker, and inert registrations for wake-up benchmarks.
struct DriverState {
    /// Keeps the configured number of inert registrations active in the table.
    registrations: Vec<Registered<BenchSource>>,
    /// Compares a cached `Waker` with reacquiring one for every wake-up.
    waker: Waker,
    /// Runs the measured operation and moves into `shutdown()` during teardown.
    driver: Option<MioDriver>,
}

impl DriverState {
    /// Builds a driver for `role`, populates `active_count` table entries, and
    /// caches its waker.
    fn new(role: DriverRole, active_count: usize) -> Self {
        let (io, driver) = context(role, Waker::noop().clone());
        let registrations = (0..active_count)
            .map(|_| io.register(BenchSource, Interest::READABLE).unwrap())
            .collect();
        let waker = driver.waker();
        Self {
            registrations,
            waker,
            driver: Some(driver),
        }
    }

    /// Runs the full wake-up-and-drain path with a zero-timeout cycle.
    fn wake_and_cycle(&mut self) {
        let driver = self.driver.as_mut().unwrap();
        driver.waker().wake_by_ref();
        driver.execute_cycle(&mut Cycle::new(Duration::ZERO)).unwrap();
    }
}

impl Drop for DriverState {
    fn drop(&mut self) {
        self.registrations.clear();
        self.driver.take().unwrap().shutdown().unwrap();
    }
}

/// Owns a real loopback UDP registration and inert table entries for cycle
/// measurements.
struct UdpReadyState {
    /// Receives the datagram whose readiness the benchmark polls.
    registration: Registered<UdpSocket>,
    /// Sends datagrams during fixture setup outside the measured region.
    sender: StdUdpSocket,
    /// Fills the remaining slots in the target active table.
    registrations: Vec<Registered<BenchSource>>,
    /// Receives owner wakeups only for a secondary driver.
    owner_wakeup: Option<Receiver<()>>,
    /// Runs the selected driver role and moves into `shutdown()` during
    /// teardown.
    driver: Option<MioDriver>,
}

impl UdpReadyState {
    /// Binds a loopback UDP pair, registers the receiver on `role`, wires the
    /// secondary owner waker when needed, and fills the remaining table slots.
    fn new(role: DriverRole, active_count: NonZeroUsize) -> Self {
        let (owner_waker, owner_wakeup) = if role == DriverRole::Secondary {
            let (sender, receiver) = mpsc::channel();
            (Waker::from(Arc::new(ChannelWake(sender))), Some(receiver))
        } else {
            (Waker::noop().clone(), None)
        };
        let (io, driver) = context(role, owner_waker);
        let receiver = UdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let address = receiver.local_addr().unwrap();
        let sender = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        sender.connect(address).unwrap();
        let registration = io.register(receiver, Interest::READABLE).unwrap();
        let registrations = (1..active_count.get())
            .map(|_| io.register(BenchSource, Interest::READABLE).unwrap())
            .collect();
        Self {
            registration,
            sender,
            registrations,
            owner_wakeup,
            driver: Some(driver),
        }
    }

    /// Sends one datagram and, for a secondary driver, waits until its helper
    /// thread wakes the owner.
    fn prepare(&self) {
        self.sender.send(&[1]).unwrap();
        if let Some(receiver) = &self.owner_wakeup {
            receiver.recv_timeout(Duration::from_secs(1)).unwrap();
        }
    }

    /// Runs the measured zero-timeout driver cycle and polls UDP read readiness.
    fn execute(&mut self) -> Poll<Result<(), RegistrationClosed>> {
        self.driver
            .as_mut()
            .unwrap()
            .execute_cycle(&mut Cycle::new(Duration::ZERO))
            .unwrap();
        self.registration.poll_read_ready(&mut Context::from_waker(Waker::noop()))
    }

    /// Drains the setup datagram outside the measured region.
    fn consume(&mut self) {
        let mut buffer = [0; 1];
        let mut received = false;
        loop {
            match self.registration.source_mut().unwrap().recv(&mut buffer) {
                Ok(length) => {
                    assert_eq!(length, 1);
                    received = true;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(received, "the benchmark must receive its readiness datagram");
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => panic!("UDP readiness fixture failed to receive: {error}"),
            }
        }
    }
}

impl Drop for UdpReadyState {
    fn drop(&mut self) {
        self.registrations.clear();
        self.driver.take().unwrap().shutdown().unwrap();
    }
}

/// Owns a registered loopback TCP stream and fixed buffers for repeated
/// fixed-size echo round trips.
struct TcpRoundtripState {
    /// Keeps the client stream open and moves into teardown to signal EOF to
    /// the echo thread.
    registration: Option<Registered<TcpStream>>,
    /// Reuses outgoing bytes without allocating on the measured path.
    payload: Vec<u8>,
    /// Reuses the echo destination without allocating on the measured path.
    received: Vec<u8>,
    /// Allows `finish()` or `Drop` to join the echo thread exactly once.
    server: Option<JoinHandle<io::Result<()>>>,
    /// Advances readiness after nonblocking I/O returns `WouldBlock` and
    /// moves into idempotent shutdown.
    driver: Option<MioDriver>,
}

impl TcpRoundtripState {
    /// Spawns the loopback echo server, connects and registers a nonblocking
    /// client, and pre-allocates the fixed-size transfer buffers.
    fn new(payload_size: NonZeroUsize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept()?;
            let mut buffer = vec![0; payload_size.get()];
            loop {
                match stream.read_exact(&mut buffer) {
                    Ok(()) => stream.write_all(&buffer)?,
                    Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
                    Err(error) => return Err(error),
                }
            }
        });
        let stream = StdTcpStream::connect(address).unwrap();
        stream.set_nonblocking(true).unwrap();
        let stream = TcpStream::from_std(stream);
        let (io, driver) = context(DriverRole::Primary, Waker::noop().clone());
        let registration = io.register(stream, Interest::READABLE | Interest::WRITABLE).unwrap();
        Self {
            registration: Some(registration),
            payload: vec![0xA5; payload_size.get()],
            received: vec![0; payload_size.get()],
            server: Some(server),
            driver: Some(driver),
        }
    }

    /// Transfers the complete fixed payload through try-then-wait loops and
    /// reports the byte count read.
    fn roundtrip(&mut self) -> usize {
        let mut written = 0;
        while written < self.payload.len() {
            let result = self
                .registration
                .as_mut()
                .unwrap()
                .source_mut()
                .unwrap()
                .write(&self.payload[written..]);
            match result {
                Ok(0) => panic!("the TCP stream accepted no bytes"),
                Ok(length) => written += length,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => self.wait_write(),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => panic!("TCP write failed: {error}"),
            }
        }

        let mut read = 0;
        while read < self.received.len() {
            let result = self
                .registration
                .as_mut()
                .unwrap()
                .source_mut()
                .unwrap()
                .read(&mut self.received[read..]);
            match result {
                Ok(0) => panic!("the TCP peer closed before returning the echo"),
                Ok(length) => read += length,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => self.wait_read(),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => panic!("TCP read failed: {error}"),
            }
        }
        _ = black_box(self.received.as_slice());
        read
    }

    /// Polls write readiness and drives the primary driver until writing can
    /// make progress.
    fn wait_write(&mut self) {
        loop {
            let poll = self
                .registration
                .as_ref()
                .unwrap()
                .poll_write_ready(&mut Context::from_waker(Waker::noop()));
            if poll.is_ready() {
                return;
            }
            self.driver
                .as_mut()
                .unwrap()
                .execute_cycle(&mut Cycle::new(Duration::from_millis(1)))
                .unwrap();
        }
    }

    /// Polls read readiness and drives the primary driver until reading can
    /// make progress.
    fn wait_read(&mut self) {
        loop {
            let poll = self
                .registration
                .as_ref()
                .unwrap()
                .poll_read_ready(&mut Context::from_waker(Waker::noop()));
            if poll.is_ready() {
                return;
            }
            self.driver
                .as_mut()
                .unwrap()
                .execute_cycle(&mut Cycle::new(Duration::from_millis(1)))
                .unwrap();
        }
    }

    /// Closes the client transport and driver before joining the echo server.
    fn finish(&mut self) -> io::Result<()> {
        self.close_client();
        let Some(server) = self.server.take() else {
            return Ok(());
        };
        match server.join() {
            Ok(result) => result,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    /// Drops the client registration before shutting down the driver.
    fn close_client(&mut self) {
        self.registration.take();
        if let Some(driver) = self.driver.take() {
            driver.shutdown().unwrap();
        }
    }
}

impl Drop for TcpRoundtripState {
    fn drop(&mut self) {
        // Normal teardown reports fixture failures, while cleanup during an
        // existing panic must not replace the original panic with another.
        if std::thread::panicking() {
            self.registration.take();
            if let Some(driver) = self.driver.take() {
                _ = driver.shutdown();
            }
            if let Some(server) = self.server.take() {
                _ = server.join();
            }
        } else {
            self.finish().unwrap();
        }
    }
}

/// Creates a relocated `MioContext` and starts a driver with the requested role
/// and owner waker.
fn context(role: DriverRole, owner_waker: Waker) -> (MioContext, MioDriver) {
    let mut io = MioContext::new(MioOptions::default());
    let thread = ThreadBuilder::default().build(std::thread::current().id());
    io.relocate(None, &thread);
    let driver = io.driver(DriverOptions::new(thread, owner_waker, role)).unwrap();
    (io, driver)
}

/// Times repeated full wake-up-and-drain operations for Criterion.
fn time_wakeup(state: &mut DriverState, iterations: u64) -> Duration {
    let start = Instant::now();
    for _ in 0..iterations {
        state.wake_and_cycle();
    }
    start.elapsed()
}

/// Times only each reacquired waker's `wake_by_ref()` call, draining the wake-up
/// outside the timed window.
fn time_waker_wake(state: &mut DriverState, iterations: u64) -> Duration {
    let mut elapsed = Duration::ZERO;
    for _ in 0..iterations {
        let start = Instant::now();
        state.driver.as_ref().unwrap().waker().wake_by_ref();
        elapsed += start.elapsed();
        state
            .driver
            .as_mut()
            .unwrap()
            .execute_cycle(&mut Cycle::new(Duration::ZERO))
            .unwrap();
    }
    elapsed
}

/// Times only each cached waker's `wake_by_ref()` call, draining the wake-up
/// outside the timed window.
fn time_waker_wake_cached(state: &mut DriverState, iterations: u64) -> Duration {
    let mut elapsed = Duration::ZERO;
    for _ in 0..iterations {
        let start = Instant::now();
        state.waker.wake_by_ref();
        elapsed += start.elapsed();
        state
            .driver
            .as_mut()
            .unwrap()
            .execute_cycle(&mut Cycle::new(Duration::ZERO))
            .unwrap();
    }
    elapsed
}

/// Times only `UdpReadyState::execute`, keeping datagram preparation and drain
/// work outside the timed window.
fn time_udp_ready(state: &mut UdpReadyState, iterations: u64) -> Duration {
    let mut elapsed = Duration::ZERO;
    for _ in 0..iterations {
        state.prepare();
        let mut result = Poll::Pending;
        for _ in 0..=UDP_READY_RETRIES {
            let start = Instant::now();
            result = state.execute();
            if result.is_ready() {
                elapsed += start.elapsed();
                break;
            }
        }
        assert!(matches!(black_box(result), Poll::Ready(Ok(()))));
        state.consume();
    }
    elapsed
}

#[metabench::benchmark(WAKER_REACQUIRE_PRIMARY, WAKER_PRIMARY_GROUP, "reacquire")]
#[bench::state(Box::new(DriverState::new(DriverRole::Primary, 0)))]
fn waker_reacquire_primary<S: Borrow<DriverState>>(state: S) -> ((), S) {
    state.borrow().driver.as_ref().unwrap().waker().wake_by_ref();
    ((), state)
}

#[metabench::benchmark(WAKER_CACHED_PRIMARY, WAKER_PRIMARY_GROUP, "cached")]
#[bench::state(Box::new(DriverState::new(DriverRole::Primary, 0)))]
fn waker_cached_primary<S: Borrow<DriverState>>(state: S) -> ((), S) {
    state.borrow().waker.wake_by_ref();
    ((), state)
}

#[metabench::benchmark(WAKER_REACQUIRE_SECONDARY, WAKER_SECONDARY_GROUP, "reacquire")]
#[bench::state(Box::new(DriverState::new(DriverRole::Secondary, 0)))]
fn waker_reacquire_secondary<S: Borrow<DriverState>>(state: S) -> ((), S) {
    state.borrow().driver.as_ref().unwrap().waker().wake_by_ref();
    ((), state)
}

#[metabench::benchmark(WAKER_CACHED_SECONDARY, WAKER_SECONDARY_GROUP, "cached")]
#[bench::state(Box::new(DriverState::new(DriverRole::Secondary, 0)))]
fn waker_cached_secondary<S: Borrow<DriverState>>(state: S) -> ((), S) {
    state.borrow().waker.wake_by_ref();
    ((), state)
}

#[metabench::benchmark(WAKEUP_PRIMARY_LOW, WAKEUP_PRIMARY_GROUP, "1")]
#[bench::state(Box::new(DriverState::new(DriverRole::Primary, LOW_REGISTRATIONS.get())))]
fn wakeup_primary_low<S: BorrowMut<DriverState>>(mut state: S) -> ((), S) {
    state.borrow_mut().wake_and_cycle();
    ((), state)
}

#[metabench::benchmark(WAKEUP_PRIMARY_HIGH, WAKEUP_PRIMARY_GROUP, "1024")]
#[bench::state(Box::new(DriverState::new(DriverRole::Primary, HIGH_REGISTRATIONS.get())))]
fn wakeup_primary_high<S: BorrowMut<DriverState>>(mut state: S) -> ((), S) {
    state.borrow_mut().wake_and_cycle();
    ((), state)
}

#[metabench::benchmark(WAKEUP_SECONDARY_LOW, WAKEUP_SECONDARY_GROUP, "1")]
#[bench::state(Box::new(DriverState::new(DriverRole::Secondary, LOW_REGISTRATIONS.get())))]
fn wakeup_secondary_low<S: BorrowMut<DriverState>>(mut state: S) -> ((), S) {
    state.borrow_mut().wake_and_cycle();
    ((), state)
}

#[metabench::benchmark(WAKEUP_SECONDARY_HIGH, WAKEUP_SECONDARY_GROUP, "1024")]
#[bench::state(Box::new(DriverState::new(DriverRole::Secondary, HIGH_REGISTRATIONS.get())))]
fn wakeup_secondary_high<S: BorrowMut<DriverState>>(mut state: S) -> ((), S) {
    state.borrow_mut().wake_and_cycle();
    ((), state)
}

#[metabench::benchmark(UDP_PRIMARY_LOW, UDP_READY_PRIMARY_GROUP, "1")]
#[bench::state(udp_ready_state(DriverRole::Primary, LOW_REGISTRATIONS))]
fn udp_primary_low<S: BorrowMut<UdpReadyState>>(mut state: S) -> (Poll<Result<(), RegistrationClosed>>, S) {
    let result = state.borrow_mut().execute();
    (result, state)
}

#[metabench::benchmark(UDP_PRIMARY_HIGH, UDP_READY_PRIMARY_GROUP, "1024")]
#[bench::state(udp_ready_state(DriverRole::Primary, HIGH_REGISTRATIONS))]
fn udp_primary_high<S: BorrowMut<UdpReadyState>>(mut state: S) -> (Poll<Result<(), RegistrationClosed>>, S) {
    let result = state.borrow_mut().execute();
    (result, state)
}

#[metabench::benchmark(UDP_SECONDARY_LOW, UDP_READY_SECONDARY_GROUP, "1")]
#[bench::state(udp_ready_state(DriverRole::Secondary, LOW_REGISTRATIONS))]
fn udp_secondary_low<S: BorrowMut<UdpReadyState>>(mut state: S) -> (Poll<Result<(), RegistrationClosed>>, S) {
    let result = state.borrow_mut().execute();
    (result, state)
}

#[metabench::benchmark(UDP_SECONDARY_HIGH, UDP_READY_SECONDARY_GROUP, "1024")]
#[bench::state(udp_ready_state(DriverRole::Secondary, HIGH_REGISTRATIONS))]
fn udp_secondary_high<S: BorrowMut<UdpReadyState>>(mut state: S) -> (Poll<Result<(), RegistrationClosed>>, S) {
    let result = state.borrow_mut().execute();
    (result, state)
}

#[metabench::benchmark(TCP_ROUNDTRIP_LOW, TCP_ROUNDTRIP_GROUP, "64")]
#[bench::state(Box::new(TcpRoundtripState::new(LOW_PAYLOAD)))]
fn tcp_roundtrip_low<S: BorrowMut<TcpRoundtripState>>(mut state: S) -> (usize, S) {
    (state.borrow_mut().roundtrip(), state)
}

#[metabench::benchmark(TCP_ROUNDTRIP_HIGH, TCP_ROUNDTRIP_GROUP, "65536")]
#[bench::state(Box::new(TcpRoundtripState::new(HIGH_PAYLOAD)))]
fn tcp_roundtrip_high<S: BorrowMut<TcpRoundtripState>>(mut state: S) -> (usize, S) {
    (state.borrow_mut().roundtrip(), state)
}

/// Constructs metabench state with one datagram already staged for measurement.
fn udp_ready_state(role: DriverRole, active_count: NonZeroUsize) -> Box<UdpReadyState> {
    let state = Box::new(UdpReadyState::new(role, active_count));
    state.prepare();
    state
}

/// Registers the Criterion groups that match the metabench benchmark
/// identities.
fn criterion_benchmarks(criterion: &mut Criterion) {
    for (group_name, role, cases) in [
        (
            WAKER_PRIMARY_GROUP,
            DriverRole::Primary,
            [
                (WAKER_REACQUIRE_PRIMARY, time_waker_wake as fn(&mut DriverState, u64) -> Duration),
                (WAKER_CACHED_PRIMARY, time_waker_wake_cached),
            ],
        ),
        (
            WAKER_SECONDARY_GROUP,
            DriverRole::Secondary,
            [
                (WAKER_REACQUIRE_SECONDARY, time_waker_wake as fn(&mut DriverState, u64) -> Duration),
                (WAKER_CACHED_SECONDARY, time_waker_wake_cached),
            ],
        ),
    ] {
        let mut waker = criterion.benchmark_group(group_name);
        for (identity, time_operation) in cases {
            let mut state = DriverState::new(role, 0);
            waker.bench_function(BenchmarkId::new(identity.benchmark_name(), "state"), |bencher| {
                bencher.iter_custom(|iterations| time_operation(black_box(&mut state), iterations));
            });
            drop(state);
        }
        waker.finish();
    }

    for (group_name, role, cases) in [
        (
            WAKEUP_PRIMARY_GROUP,
            DriverRole::Primary,
            [(LOW_REGISTRATIONS, WAKEUP_PRIMARY_LOW), (HIGH_REGISTRATIONS, WAKEUP_PRIMARY_HIGH)],
        ),
        (
            WAKEUP_SECONDARY_GROUP,
            DriverRole::Secondary,
            [
                (LOW_REGISTRATIONS, WAKEUP_SECONDARY_LOW),
                (HIGH_REGISTRATIONS, WAKEUP_SECONDARY_HIGH),
            ],
        ),
    ] {
        let mut wakeup = criterion.benchmark_group(group_name);
        for (count, identity) in cases {
            let mut state = DriverState::new(role, count.get());
            wakeup.bench_function(BenchmarkId::new(identity.benchmark_name(), "state"), |bencher| {
                bencher.iter_custom(|iterations| time_wakeup(black_box(&mut state), iterations));
            });
            drop(state);
        }
        wakeup.finish();
    }

    for (group_name, role, cases) in [
        (
            UDP_READY_PRIMARY_GROUP,
            DriverRole::Primary,
            [(LOW_REGISTRATIONS, UDP_PRIMARY_LOW), (HIGH_REGISTRATIONS, UDP_PRIMARY_HIGH)],
        ),
        (
            UDP_READY_SECONDARY_GROUP,
            DriverRole::Secondary,
            [(LOW_REGISTRATIONS, UDP_SECONDARY_LOW), (HIGH_REGISTRATIONS, UDP_SECONDARY_HIGH)],
        ),
    ] {
        let mut udp = criterion.benchmark_group(group_name);
        for (count, identity) in cases {
            let mut state = UdpReadyState::new(role, count);
            udp.bench_function(BenchmarkId::new(identity.benchmark_name(), "state"), |bencher| {
                bencher.iter_custom(|iterations| time_udp_ready(black_box(&mut state), iterations));
            });
            drop(state);
        }
        udp.finish();
    }

    let mut tcp = criterion.benchmark_group(TCP_ROUNDTRIP_GROUP);
    for (size, identity) in [(LOW_PAYLOAD, TCP_ROUNDTRIP_LOW), (HIGH_PAYLOAD, TCP_ROUNDTRIP_HIGH)] {
        tcp.throughput(Throughput::Bytes(size.get() as u64));
        let mut state = TcpRoundtripState::new(size);
        tcp.bench_function(BenchmarkId::new(identity.benchmark_name(), "state"), |bencher| {
            bencher.iter(|| black_box(state.roundtrip()));
        });
        state.finish().unwrap();
    }
    tcp.finish();
}

metabench::main!(
    criterion = criterion_benchmarks,
    benchmarks = [
        WAKER_REACQUIRE_PRIMARY,
        WAKER_CACHED_PRIMARY,
        WAKER_REACQUIRE_SECONDARY,
        WAKER_CACHED_SECONDARY,
        WAKEUP_PRIMARY_LOW,
        WAKEUP_PRIMARY_HIGH,
        WAKEUP_SECONDARY_LOW,
        WAKEUP_SECONDARY_HIGH,
        UDP_PRIMARY_LOW,
        UDP_PRIMARY_HIGH,
        UDP_SECONDARY_LOW,
        UDP_SECONDARY_HIGH,
        TCP_ROUNDTRIP_LOW,
        TCP_ROUNDTRIP_HIGH
    ],
    allocator = std::alloc::System,
);
