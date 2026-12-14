// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Measures Arty Mio readiness polling operations.

#![allow(missing_docs, reason = "benchmark code")]
#![expect(clippy::unwrap_used, reason = "benchmark fixture failures provide sufficient context")]
#![expect(clippy::panic, reason = "benchmark fixture failures cannot continue")]

use std::borrow::Borrow;
use std::hint::black_box;
use std::io;
use std::net::UdpSocket as StdUdpSocket;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use arty_io_core::{Cycle, Driver, DriverOptions, DriverRole, IoContext};
use arty_mio::{MioContext, MioDriver, MioOptions, Registered, RegistrationClosed};
use criterion::Criterion;
use mio::event::Source;
use mio::net::UdpSocket;
use mio::{Interest, Registry, Token};
use thread_aware::ThreadBuilder;
use thread_aware_core::ThreadAware;

const READ_GROUP: &str = "arty_mio_readiness/poll_read_ready";
const WRITE_GROUP: &str = "arty_mio_readiness/poll_write_ready";
const INDEPENDENT_GROUP: &str = "arty_mio_readiness/independent_read_write";

type ReadinessPoll = Poll<Result<(), RegistrationClosed>>;

/// Provides a registration without operating-system handle pressure.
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

/// Supplies a waker that has stable identity and performs no wake work.
#[derive(Default)]
struct BenchWake;

#[expect(
    clippy::manual_noop_waker,
    reason = "the benchmark needs distinct waker identities without wake side effects"
)]
impl Wake for BenchWake {
    fn wake(self: Arc<Self>) {}
}

/// Records whether a setup poll receives its expected readiness notification.
#[derive(Default)]
struct ReadinessWake(AtomicBool);

impl ReadinessWake {
    /// Reports whether the driver notified this setup waiter.
    fn notified(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

impl Wake for ReadinessWake {
    fn wake(self: Arc<Self>) {
        // Release publishes the setup notification to the polling thread's Acquire.
        self.0.store(true, Ordering::Release);
    }
}

/// Keeps a real Udp registration and its readiness peer alive.
struct UdpReadinessState {
    /// Owns the socket observed by the benchmark.
    registration: Registered<UdpSocket>,
    /// Sends readiness-producing datagrams to the registered socket.
    sender: StdUdpSocket,
    /// Delivers native readiness to the registration.
    driver: Option<MioDriver>,
}

impl UdpReadinessState {
    fn new(interests: Interest) -> Self {
        let (io, driver) = context();
        let receiver = UdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let address = receiver.local_addr().unwrap();
        let sender = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        sender.connect(address).unwrap();
        let registration = io.register(receiver, interests).unwrap();
        Self {
            registration,
            sender,
            driver: Some(driver),
        }
    }

    /// Stages readable readiness and lets configured interests collect events.
    fn deliver_readable(&mut self) {
        let read = Arc::new(ReadinessWake::default());
        assert!(
            poll_read(&self.registration, &Waker::from(Arc::clone(&read))).is_pending(),
            "read readiness must not be present before readable setup"
        );
        self.sender.send(&[1]).unwrap();
        self.drive_until_notified(&read, "readable readiness setup timed out");
    }

    /// Waits until one registration reports both configured readiness directions.
    fn deliver_independent(&mut self) {
        let read = Arc::new(ReadinessWake::default());
        let write = Arc::new(ReadinessWake::default());
        assert!(
            poll_read(&self.registration, &Waker::from(Arc::clone(&read))).is_pending(),
            "read readiness must not be present before independent setup"
        );
        assert!(
            poll_write(&self.registration, &Waker::from(Arc::clone(&write))).is_pending(),
            "write readiness must not be present before independent setup"
        );
        self.sender.send(&[1]).unwrap();
        // This is a last-chance setup guard; a local loopback event should be ready
        // much sooner, while a driver regression must not leave setup unbounded.
        let deadline = Instant::now() + Duration::from_secs(1);
        while !read.notified() || !write.notified() {
            self.driver
                .as_mut()
                .unwrap()
                .execute_cycle(&mut Cycle::new(Duration::from_millis(1)))
                .unwrap();
            assert!(Instant::now() < deadline, "independent readiness setup timed out");
        }
    }

    /// Records writable readiness before a measured poll.
    fn deliver_writable(&mut self) {
        let write = Arc::new(ReadinessWake::default());
        assert!(
            poll_write(&self.registration, &Waker::from(Arc::clone(&write))).is_pending(),
            "write readiness must not be present before writable setup"
        );
        self.drive_until_notified(&write, "writable readiness setup timed out");
    }

    /// Runs bounded setup cycles until the requested waiter receives readiness.
    fn drive_until_notified(&mut self, wake: &ReadinessWake, timeout: &str) {
        // This is a last-chance setup guard; loopback readiness should arrive
        // sooner, while a driver regression must not leave setup unbounded.
        let deadline = Instant::now() + Duration::from_secs(1);
        while !wake.notified() {
            self.driver
                .as_mut()
                .unwrap()
                .execute_cycle(&mut Cycle::new(Duration::from_millis(1)))
                .unwrap();
            assert!(Instant::now() < deadline, "{timeout}");
        }
    }

    /// Clears the datagram queue after a readable benchmark iteration.
    fn drain_readable(&mut self) {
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

impl Drop for UdpReadinessState {
    fn drop(&mut self) {
        self.driver.take().unwrap().shutdown().unwrap();
    }
}

/// Keeps one pending registration available for repeated waker polls.
struct PendingState {
    /// Creates a fresh registration outside each measured poll.
    io: MioContext,
    /// Stores the registration after its setup or measured poll.
    registration: Option<Registered<BenchSource>>,
    /// Supplies the pending waiter identity.
    waker: Waker,
    /// Keeps the primary driver alive.
    driver: Option<MioDriver>,
}

impl PendingState {
    fn new() -> Self {
        let (io, driver) = context();
        Self {
            io,
            registration: None,
            waker: Waker::from(Arc::new(BenchWake)),
            driver: Some(driver),
        }
    }

    /// Installs a fresh pending registration outside the measured region.
    fn prepare_fresh(&mut self) {
        self.registration = Some(self.io.register(BenchSource, Interest::READABLE).unwrap());
    }
}

impl Drop for PendingState {
    fn drop(&mut self) {
        self.registration.take();
        self.driver.take().unwrap().shutdown().unwrap();
    }
}

/// Keeps a pending registration with one previously installed waiter.
struct RepollState {
    /// Supplies the registration being polled.
    registration: Registered<BenchSource>,
    /// Supplies the waiter that can be displaced.
    first: Waker,
    /// Supplies the incoming waiter.
    second: Waker,
    /// Keeps the primary driver alive.
    driver: Option<MioDriver>,
}

impl RepollState {
    fn new() -> Self {
        let (io, driver) = context();
        let registration = io.register(BenchSource, Interest::READABLE).unwrap();
        let first = Waker::from(Arc::new(BenchWake));
        let second = Waker::from(Arc::new(BenchWake));
        let mut context = Context::from_waker(&first);
        assert!(registration.poll_read_ready(&mut context).is_pending());
        Self {
            registration,
            first,
            second,
            driver: Some(driver),
        }
    }
}

impl Drop for RepollState {
    fn drop(&mut self) {
        self.driver.take().unwrap().shutdown().unwrap();
    }
}

fn context() -> (MioContext, MioDriver) {
    let mut io = MioContext::new(MioOptions::default());
    let thread = ThreadBuilder::default().build(std::thread::current().id());
    io.relocate(None, &thread);
    let driver = io
        .driver(DriverOptions::new(thread, Waker::noop().clone(), DriverRole::Primary))
        .unwrap();
    (io, driver)
}

fn poll_read<S>(registration: &Registered<S>, waker: &Waker) -> ReadinessPoll
where
    S: Source + Send + 'static,
{
    registration.poll_read_ready(&mut Context::from_waker(waker))
}

fn poll_write<S>(registration: &Registered<S>, waker: &Waker) -> ReadinessPoll
where
    S: Source + Send + 'static,
{
    registration.poll_write_ready(&mut Context::from_waker(waker))
}

fn time_read_fast_path(state: &mut UdpReadinessState, iterations: u64) -> Duration {
    let mut elapsed = Duration::ZERO;
    for _ in 0..iterations {
        state.deliver_readable();
        let start = Instant::now();
        let result = poll_read(&state.registration, Waker::noop());
        elapsed += start.elapsed();
        assert!(matches!(black_box(result), Poll::Ready(Ok(()))));
        state.drain_readable();
    }
    elapsed
}

fn time_pending_install_waker(state: &mut PendingState, iterations: u64) -> Duration {
    let mut elapsed = Duration::ZERO;
    for _ in 0..iterations {
        state.prepare_fresh();
        let start = Instant::now();
        let result = poll_read(state.registration.as_ref().unwrap(), &state.waker);
        elapsed += start.elapsed();
        assert!(matches!(black_box(result), Poll::Pending));
        state.registration.take();
    }
    elapsed
}

fn time_repoll_same_waker(state: &RepollState, iterations: u64) -> Duration {
    let start = Instant::now();
    for _ in 0..iterations {
        let result = poll_read(&state.registration, &state.first);
        assert!(matches!(black_box(result), Poll::Pending));
    }
    start.elapsed()
}

fn time_repoll_different_waker(state: &RepollState, iterations: u64) -> Duration {
    assert!(poll_read(&state.registration, &state.second).is_pending());
    let start = Instant::now();
    for i in 0..iterations {
        let waker = if i % 2 == 0 { &state.first } else { &state.second };
        let result = poll_read(&state.registration, waker);
        assert!(matches!(black_box(result), Poll::Pending));
    }
    start.elapsed()
}

#[metabench::benchmark(READ_READY_FAST_PATH, READ_GROUP, "ready_fast_path")]
#[bench::state(read_fast_path_state())]
fn read_ready_fast_path<S: Borrow<UdpReadinessState>>(state: S) -> (ReadinessPoll, S) {
    let result = poll_read(&state.borrow().registration, Waker::noop());
    (result, state)
}

#[metabench::benchmark(READ_PENDING_INSTALL_WAKER, READ_GROUP, "pending_install_waker")]
#[bench::state(pending_install_state())]
fn read_pending_install_waker<S: Borrow<PendingState>>(state: S) -> (ReadinessPoll, S) {
    let state_ref = state.borrow();
    let result = poll_read(state_ref.registration.as_ref().unwrap(), &state_ref.waker);
    (result, state)
}

#[metabench::benchmark(READ_REPOLL_SAME_WAKER, READ_GROUP, "repoll_same_waker")]
#[bench::state(Box::new(RepollState::new()))]
fn read_repoll_same_waker<S: Borrow<RepollState>>(state: S) -> (ReadinessPoll, S) {
    let state_ref = state.borrow();
    let result = poll_read(&state_ref.registration, &state_ref.first);
    (result, state)
}

#[metabench::benchmark(READ_REPOLL_DIFFERENT_WAKER, READ_GROUP, "repoll_different_waker")]
#[bench::state(Box::new(different_waker_state()))]
fn read_repoll_different_waker<S: Borrow<RepollState>>(state: S) -> (ReadinessPoll, S) {
    let state_ref = state.borrow();
    let result = poll_read(&state_ref.registration, &state_ref.second);
    (result, state)
}

#[metabench::benchmark(WRITE_READY_FAST_PATH, WRITE_GROUP, "ready_fast_path")]
#[bench::state(write_fast_path_state())]
fn write_ready_fast_path<S: Borrow<UdpReadinessState>>(state: S) -> (ReadinessPoll, S) {
    let result = poll_write(&state.borrow().registration, Waker::noop());
    (result, state)
}

#[metabench::benchmark(INDEPENDENT_READ_WRITE, INDEPENDENT_GROUP, "poll_both")]
#[bench::state(independent_state())]
fn independent_read_write<S: Borrow<UdpReadinessState>>(state: S) -> (ReadinessPoll, ReadinessPoll, S) {
    let state_ref = state.borrow();
    let read = poll_read(&state_ref.registration, Waker::noop());
    let write = poll_write(&state_ref.registration, Waker::noop());
    (read, write, state)
}

fn read_fast_path_state() -> Box<UdpReadinessState> {
    let mut state = Box::new(UdpReadinessState::new(Interest::READABLE));
    state.deliver_readable();
    state
}

fn write_fast_path_state() -> Box<UdpReadinessState> {
    let mut state = Box::new(UdpReadinessState::new(Interest::WRITABLE));
    state.deliver_writable();
    state
}

fn pending_install_state() -> Box<PendingState> {
    let mut state = Box::new(PendingState::new());
    state.prepare_fresh();
    state
}

fn different_waker_state() -> RepollState {
    let state = RepollState::new();
    let mut context = Context::from_waker(&state.first);
    assert!(state.registration.poll_read_ready(&mut context).is_pending());
    state
}

fn independent_state() -> Box<UdpReadinessState> {
    let mut state = Box::new(UdpReadinessState::new(Interest::READABLE | Interest::WRITABLE));
    state.deliver_independent();
    state
}

fn criterion_benchmarks(criterion: &mut Criterion) {
    let mut read = criterion.benchmark_group(READ_GROUP);
    let mut ready = UdpReadinessState::new(Interest::READABLE);
    read.bench_function(READ_READY_FAST_PATH.benchmark_name(), |bencher| {
        bencher.iter_custom(|iterations| time_read_fast_path(black_box(&mut ready), iterations));
    });
    drop(ready);

    let mut pending = PendingState::new();
    read.bench_function(READ_PENDING_INSTALL_WAKER.benchmark_name(), |bencher| {
        bencher.iter_custom(|iterations| time_pending_install_waker(black_box(&mut pending), iterations));
    });
    drop(pending);

    let same = RepollState::new();
    read.bench_function(READ_REPOLL_SAME_WAKER.benchmark_name(), |bencher| {
        bencher.iter_custom(|iterations| time_repoll_same_waker(black_box(&same), iterations));
    });
    drop(same);

    let different = RepollState::new();
    read.bench_function(READ_REPOLL_DIFFERENT_WAKER.benchmark_name(), |bencher| {
        bencher.iter_custom(|iterations| time_repoll_different_waker(black_box(&different), iterations));
    });
    drop(different);
    read.finish();

    let mut write = criterion.benchmark_group(WRITE_GROUP);
    write.bench_function(WRITE_READY_FAST_PATH.benchmark_name(), |bencher| {
        bencher.iter_batched_ref(
            write_fast_path_state,
            |state| {
                let result = poll_write(&state.registration, Waker::noop());
                assert!(matches!(black_box(result), Poll::Ready(Ok(()))));
            },
            criterion::BatchSize::PerIteration,
        );
    });
    write.finish();

    let mut independent = criterion.benchmark_group(INDEPENDENT_GROUP);
    independent.bench_function(INDEPENDENT_READ_WRITE.benchmark_name(), |bencher| {
        bencher.iter_batched_ref(
            independent_state,
            |state| {
                let read = poll_read(&state.registration, Waker::noop());
                let write = poll_write(&state.registration, Waker::noop());
                assert!(matches!(black_box(read), Poll::Ready(Ok(()))));
                assert!(matches!(black_box(write), Poll::Ready(Ok(()))));
            },
            criterion::BatchSize::PerIteration,
        );
    });
    independent.finish();
}

metabench::main!(
    criterion = criterion_benchmarks,
    benchmarks = [
        READ_READY_FAST_PATH,
        READ_PENDING_INSTALL_WAKER,
        READ_REPOLL_SAME_WAKER,
        READ_REPOLL_DIFFERENT_WAKER,
        WRITE_READY_FAST_PATH,
        INDEPENDENT_READ_WRITE
    ],
    allocator = std::alloc::System,
);
