// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Measures readiness polling paths with Criterion and the metabench harness.
//!
//! The benchmark covers ready and pending `poll_read_ready` paths, same-waker
//! re-polls, different-waker replacement, the ready `poll_write_ready` path, and
//! independent read and write polling on one registration.

#![allow(missing_docs, reason = "benchmark code")]
#![expect(clippy::unwrap_used, reason = "benchmark fixture failures provide sufficient context")]
#![expect(clippy::panic, reason = "benchmark fixture failures cannot continue")]

use std::borrow::BorrowMut;
use std::hint::black_box;
use std::io;
use std::net::UdpSocket as StdUdpSocket;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use arty_io_core::{Cycle, Driver, DriverOptions, DriverRole, IoContext};
use arty_mio::{MioContext, MioOptions, Registered, RegistrationClosed};
use criterion::{BenchmarkId, Criterion};
use mio::event::Source;
use mio::net::UdpSocket;
use mio::{Interest, Registry, Token};
use thread_aware::ThreadBuilder;

type MioDriver = <MioContext as IoContext>::Driver;

const READ_GROUP: &str = "arty_mio_readiness/poll_read_ready";
const WRITE_GROUP: &str = "arty_mio_readiness/poll_write_ready";
const INDEPENDENT_GROUP: &str = "arty_mio_readiness/independent_read_write";

/// Abbreviates the result shared by read and write readiness polling
/// benchmarks.
type ReadinessPoll = Poll<Result<(), RegistrationClosed>>;

/// Provides a no-op Mio source for polls that do not require operating-system
/// readiness events.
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

/// Provides a distinct, no-op waker allocation for pending-poll benchmarks.
///
/// `Waker::noop()` cannot distinguish same-waker re-polls from waiter
/// replacement.
#[derive(Default)]
struct BenchWake;

#[expect(
    clippy::manual_noop_waker,
    reason = "the benchmark needs distinct waker identities without wake side effects"
)]
impl Wake for BenchWake {
    fn wake(self: Arc<Self>) {}
}

/// Records whether readiness setup notified its polling waiter.
///
/// `Release` stores and `Acquire` loads make the notification visible to the
/// setup polling thread.
#[derive(Default)]
struct ReadinessWake(AtomicBool);

impl ReadinessWake {
    /// Reports whether the driver delivered the setup notification.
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

/// Owns a real loopback UDP registration, peer sender, and primary driver for
/// staging genuine operating-system readiness before measurement.
struct UdpReadinessState {
    /// Supplies the socket whose readiness the benchmark polls.
    registration: Registered<UdpSocket>,
    /// Sends datagrams that make the registered socket readable.
    sender: StdUdpSocket,
    /// Delivers native readiness and moves into `shutdown()` during teardown.
    driver: Option<MioDriver>,
}

impl UdpReadinessState {
    /// Binds a loopback UDP pair and registers the receiver with `interests` on
    /// a primary driver.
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

    /// Installs a read waiter, sends one datagram, and waits for readable
    /// readiness before measurement.
    fn deliver_readable(&mut self) {
        let read = Arc::new(ReadinessWake::default());
        assert!(
            poll_read(&mut self.registration, &Waker::from(Arc::clone(&read))).is_pending(),
            "read readiness must not be present before readable setup"
        );
        self.sender.send(&[1]).unwrap();
        self.drive_until_notified(&read, "readable readiness setup timed out");
    }

    /// Runs bounded setup cycles until `wake` fires or the guard reports
    /// `timeout`.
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

    /// Drains the setup datagram after a measured readable poll.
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

/// Reuses one primary driver while preparing fresh writable UDP registrations
/// outside the measured window.
struct WriteReadyState {
    /// Registers fresh loopback receivers for each measured poll.
    io: MioContext,
    /// Holds the current writable registration between setup and measurement.
    registration: Option<Registered<UdpSocket>>,
    /// Keeps the primary driver alive and moves into `shutdown()` during
    /// teardown.
    driver: Option<MioDriver>,
}

impl WriteReadyState {
    /// Starts the primary driver used to stage writable readiness.
    fn new() -> Self {
        let (io, driver) = context();
        Self {
            io,
            registration: None,
            driver: Some(driver),
        }
    }

    /// Registers a fresh loopback receiver and waits for writable readiness
    /// before timing starts.
    fn prepare_fresh(&mut self) {
        self.registration.take();
        let receiver = UdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        self.registration = Some(self.io.register(receiver, Interest::WRITABLE).unwrap());

        let write = Arc::new(ReadinessWake::default());
        assert!(
            poll_write(self.registration.as_mut().unwrap(), &Waker::from(Arc::clone(&write))).is_pending(),
            "write readiness must not be present before writable setup"
        );
        // This is a last-chance setup guard; loopback readiness should arrive
        // sooner, while a driver regression must not leave setup unbounded.
        let deadline = Instant::now() + Duration::from_secs(1);
        while !write.notified() {
            self.driver
                .as_mut()
                .unwrap()
                .execute_cycle(&mut Cycle::new(Duration::from_millis(1)))
                .unwrap();
            assert!(Instant::now() < deadline, "writable readiness setup timed out");
        }
    }
}

impl Drop for WriteReadyState {
    fn drop(&mut self) {
        self.registration.take();
        self.driver.take().unwrap().shutdown().unwrap();
    }
}

/// Reuses one primary driver and sender while preparing fresh loopback
/// registrations for independent read and write readiness.
struct IndependentReadyState {
    /// Registers fresh loopback receivers for each measured poll pair.
    io: MioContext,
    /// Holds the current independently ready registration.
    registration: Option<Registered<UdpSocket>>,
    /// Sends setup datagrams to each fresh receiver.
    sender: StdUdpSocket,
    /// Keeps the primary driver alive and moves into `shutdown()` during
    /// teardown.
    driver: Option<MioDriver>,
}

impl IndependentReadyState {
    /// Starts the primary driver and reusable loopback sender.
    fn new() -> Self {
        let (io, driver) = context();
        Self {
            io,
            registration: None,
            sender: StdUdpSocket::bind("127.0.0.1:0").unwrap(),
            driver: Some(driver),
        }
    }

    /// Registers a fresh receiver and delivers read and write readiness before
    /// timing starts.
    fn prepare_fresh(&mut self) {
        self.registration.take();
        let receiver = UdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        self.sender.connect(receiver.local_addr().unwrap()).unwrap();
        self.registration = Some(self.io.register(receiver, Interest::READABLE | Interest::WRITABLE).unwrap());

        let read = Arc::new(ReadinessWake::default());
        let write = Arc::new(ReadinessWake::default());
        assert!(
            poll_read(self.registration.as_mut().unwrap(), &Waker::from(Arc::clone(&read)),).is_pending(),
            "read readiness must not be present before independent setup"
        );
        assert!(
            poll_write(self.registration.as_mut().unwrap(), &Waker::from(Arc::clone(&write)),).is_pending(),
            "write readiness must not be present before independent setup"
        );
        self.sender.send(&[1]).unwrap();
        // This is a last-chance setup guard; a local loopback event should be
        // ready sooner, while a driver regression must not leave setup
        // unbounded.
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

    /// Drains the setup datagram after a measured poll pair.
    fn consume(&mut self) {
        let mut buffer = [0; 1];
        let mut received = false;
        loop {
            match self.registration.as_mut().unwrap().source_mut().unwrap().recv(&mut buffer) {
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

impl Drop for IndependentReadyState {
    fn drop(&mut self) {
        self.registration.take();
        self.driver.take().unwrap().shutdown().unwrap();
    }
}

/// Creates a fresh pending registration before each first-waiter benchmark.
struct PendingState {
    /// Registers fresh sources outside each timed poll.
    io: MioContext,
    /// Holds the current registration and moves it out between iterations.
    registration: Option<Registered<BenchSource>>,
    /// Supplies the waiter installed by the measured read poll.
    waker: Waker,
    /// Keeps the primary driver alive and moves into `shutdown()` during
    /// teardown.
    driver: Option<MioDriver>,
}

impl PendingState {
    /// Starts the primary driver and creates the waiter used by measured polls.
    fn new() -> Self {
        let (io, driver) = context();
        Self {
            io,
            registration: None,
            waker: Waker::from(Arc::new(BenchWake)),
            driver: Some(driver),
        }
    }

    /// Creates the next pending registration before timing begins.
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

/// Holds a pending registration with its initial waiter already installed for
/// re-poll benchmarks.
struct RepollState {
    /// Supplies the pending registration used by each measured poll.
    registration: Registered<BenchSource>,
    /// Supplies the initial waiter and the same-waker re-poll identity.
    first: Waker,
    /// Supplies the distinct waiter that can replace `first`.
    second: Waker,
    /// Keeps the primary driver alive and moves into `shutdown()` during
    /// teardown.
    driver: Option<MioDriver>,
}

impl RepollState {
    /// Registers a pending source, creates two distinct wakers, and installs
    /// `first` with an initial read poll.
    fn new() -> Self {
        let (io, driver) = context();
        let mut registration = io.register(BenchSource, Interest::READABLE).unwrap();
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

/// Creates a relocated `MioContext` and its primary driver on the current
/// thread.
fn context() -> (MioContext, MioDriver) {
    let mut io = MioContext::new(MioOptions::default());
    let thread = ThreadBuilder::default().build(std::thread::current().id());
    let driver = io
        .driver(DriverOptions::new(thread, Waker::noop().clone(), DriverRole::Primary))
        .unwrap();
    (io, driver)
}

/// Wraps `Registered::poll_read_ready` with a task context for `waker`.
fn poll_read<S>(registration: &mut Registered<S>, waker: &Waker) -> ReadinessPoll
where
    S: Source + Send + 'static,
{
    registration.poll_read_ready(&mut Context::from_waker(waker))
}

/// Wraps `Registered::poll_write_ready` with a task context for `waker`.
fn poll_write<S>(registration: &mut Registered<S>, waker: &Waker) -> ReadinessPoll
where
    S: Source + Send + 'static,
{
    registration.poll_write_ready(&mut Context::from_waker(waker))
}

/// Times only ready `poll_read_ready` calls, keeping delivery and drain work
/// outside the measured window.
fn time_read_fast_path(state: &mut UdpReadinessState, iterations: u64) -> Duration {
    let mut elapsed = Duration::ZERO;
    for _ in 0..iterations {
        state.deliver_readable();
        let start = Instant::now();
        let result = poll_read(&mut state.registration, Waker::noop());
        elapsed += start.elapsed();
        assert!(matches!(black_box(result), Poll::Ready(Ok(()))));
        state.drain_readable();
    }
    elapsed
}

/// Times only the first-waiter `poll_read_ready` call, keeping registration
/// setup and teardown outside the measured window.
fn time_pending_install_waker(state: &mut PendingState, iterations: u64) -> Duration {
    let mut elapsed = Duration::ZERO;
    for _ in 0..iterations {
        state.prepare_fresh();
        let start = Instant::now();
        let result = poll_read(state.registration.as_mut().unwrap(), &state.waker);
        elapsed += start.elapsed();
        assert!(matches!(black_box(result), Poll::Pending));
        state.registration.take();
    }
    elapsed
}

/// Times pending read polls that keep the same stored waiter.
fn time_repoll_same_waker(state: &mut RepollState, iterations: u64) -> Duration {
    let start = Instant::now();
    for _ in 0..iterations {
        let result = poll_read(&mut state.registration, &state.first);
        assert!(matches!(black_box(result), Poll::Pending));
    }
    start.elapsed()
}

/// Times pending read polls that alternate wakers so every iteration replaces
/// the stored waiter.
fn time_repoll_different_waker(state: &mut RepollState, iterations: u64) -> Duration {
    assert!(poll_read(&mut state.registration, &state.second).is_pending());
    let start = Instant::now();
    for i in 0..iterations {
        let waker = if i % 2 == 0 { &state.first } else { &state.second };
        let result = poll_read(&mut state.registration, waker);
        assert!(matches!(black_box(result), Poll::Pending));
    }
    start.elapsed()
}

/// Times only ready `poll_write_ready` calls, keeping fresh registration and
/// readiness setup outside the measured window.
fn time_write_fast_path(state: &mut WriteReadyState, iterations: u64) -> Duration {
    let mut elapsed = Duration::ZERO;
    for _ in 0..iterations {
        state.prepare_fresh();
        let start = Instant::now();
        let result = poll_write(state.registration.as_mut().unwrap(), Waker::noop());
        elapsed += start.elapsed();
        assert!(matches!(black_box(result), Poll::Ready(Ok(()))));
        state.registration.take();
    }
    elapsed
}

/// Times only ready read and write polls, keeping fresh registration and
/// readiness setup outside the measured window.
fn time_independent_read_write(state: &mut IndependentReadyState, iterations: u64) -> Duration {
    let mut elapsed = Duration::ZERO;
    for _ in 0..iterations {
        state.prepare_fresh();
        let registration = state.registration.as_mut().unwrap();
        let start = Instant::now();
        let read = poll_read(registration, Waker::noop());
        let write = poll_write(registration, Waker::noop());
        elapsed += start.elapsed();
        assert!(matches!(black_box(read), Poll::Ready(Ok(()))));
        assert!(matches!(black_box(write), Poll::Ready(Ok(()))));
        state.consume();
        state.registration.take();
    }
    elapsed
}

#[metabench::benchmark(READ_READY_FAST_PATH, READ_GROUP, "ready_fast_path")]
#[bench::state(read_fast_path_state())]
fn read_ready_fast_path<S: BorrowMut<UdpReadinessState>>(mut state: S) -> (ReadinessPoll, S) {
    let result = poll_read(&mut state.borrow_mut().registration, Waker::noop());
    (result, state)
}

#[metabench::benchmark(READ_PENDING_INSTALL_WAKER, READ_GROUP, "pending_install_waker")]
#[bench::state(pending_install_state())]
fn read_pending_install_waker<S: BorrowMut<PendingState>>(mut state: S) -> (ReadinessPoll, S) {
    let state_ref = state.borrow_mut();
    let result = poll_read(state_ref.registration.as_mut().unwrap(), &state_ref.waker);
    (result, state)
}

#[metabench::benchmark(READ_REPOLL_SAME_WAKER, READ_GROUP, "repoll_same_waker")]
#[bench::state(Box::new(RepollState::new()))]
fn read_repoll_same_waker<S: BorrowMut<RepollState>>(mut state: S) -> (ReadinessPoll, S) {
    let state_ref = state.borrow_mut();
    let result = poll_read(&mut state_ref.registration, &state_ref.first);
    (result, state)
}

#[metabench::benchmark(READ_REPOLL_DIFFERENT_WAKER, READ_GROUP, "repoll_different_waker")]
#[bench::state(Box::new(different_waker_state()))]
fn read_repoll_different_waker<S: BorrowMut<RepollState>>(mut state: S) -> (ReadinessPoll, S) {
    let state_ref = state.borrow_mut();
    let result = poll_read(&mut state_ref.registration, &state_ref.second);
    (result, state)
}

#[metabench::benchmark(WRITE_READY_FAST_PATH, WRITE_GROUP, "ready_fast_path")]
#[bench::state(write_fast_path_state())]
fn write_ready_fast_path<S: BorrowMut<WriteReadyState>>(mut state: S) -> (ReadinessPoll, S) {
    let result = poll_write(state.borrow_mut().registration.as_mut().unwrap(), Waker::noop());
    (result, state)
}

#[metabench::benchmark(INDEPENDENT_READ_WRITE, INDEPENDENT_GROUP, "poll_both")]
#[bench::state(independent_state())]
fn independent_read_write<S: BorrowMut<IndependentReadyState>>(mut state: S) -> (ReadinessPoll, ReadinessPoll, S) {
    let state_ref = state.borrow_mut();
    let registration = state_ref.registration.as_mut().unwrap();
    let read = poll_read(registration, Waker::noop());
    let write = poll_write(registration, Waker::noop());
    (read, write, state)
}

/// Builds metabench state with read readiness already delivered.
fn read_fast_path_state() -> Box<UdpReadinessState> {
    let mut state = Box::new(UdpReadinessState::new(Interest::READABLE));
    state.deliver_readable();
    state
}

/// Builds metabench state with write readiness delivered.
fn write_fast_path_state() -> Box<WriteReadyState> {
    let mut state = Box::new(WriteReadyState::new());
    state.prepare_fresh();
    state
}

/// Builds metabench state with a fresh registration ready for its first poll.
fn pending_install_state() -> Box<PendingState> {
    let mut state = Box::new(PendingState::new());
    state.prepare_fresh();
    state
}

/// Builds metabench state ready for a poll with a replacement waiter.
fn different_waker_state() -> RepollState {
    let mut state = RepollState::new();
    let mut context = Context::from_waker(&state.first);
    assert!(state.registration.poll_read_ready(&mut context).is_pending());
    state
}

/// Builds metabench state with independent read and write readiness delivered.
fn independent_state() -> Box<IndependentReadyState> {
    let mut state = Box::new(IndependentReadyState::new());
    state.prepare_fresh();
    state
}

/// Registers Criterion groups matching the metabench benchmark identities.
fn criterion_benchmarks(criterion: &mut Criterion) {
    let mut read = criterion.benchmark_group(READ_GROUP);
    let mut ready = UdpReadinessState::new(Interest::READABLE);
    read.bench_function(BenchmarkId::new(READ_READY_FAST_PATH.benchmark_name(), "state"), |bencher| {
        bencher.iter_custom(|iterations| time_read_fast_path(black_box(&mut ready), iterations));
    });
    drop(ready);

    let mut pending = PendingState::new();
    read.bench_function(BenchmarkId::new(READ_PENDING_INSTALL_WAKER.benchmark_name(), "state"), |bencher| {
        bencher.iter_custom(|iterations| time_pending_install_waker(black_box(&mut pending), iterations));
    });
    drop(pending);

    let mut same = RepollState::new();
    read.bench_function(BenchmarkId::new(READ_REPOLL_SAME_WAKER.benchmark_name(), "state"), |bencher| {
        bencher.iter_custom(|iterations| time_repoll_same_waker(black_box(&mut same), iterations));
    });
    drop(same);

    let mut different = RepollState::new();
    read.bench_function(BenchmarkId::new(READ_REPOLL_DIFFERENT_WAKER.benchmark_name(), "state"), |bencher| {
        bencher.iter_custom(|iterations| time_repoll_different_waker(black_box(&mut different), iterations));
    });
    drop(different);
    read.finish();

    let mut write = criterion.benchmark_group(WRITE_GROUP);
    let mut write_ready = WriteReadyState::new();
    write.bench_function(BenchmarkId::new(WRITE_READY_FAST_PATH.benchmark_name(), "state"), |bencher| {
        bencher.iter_custom(|iterations| time_write_fast_path(black_box(&mut write_ready), iterations));
    });
    drop(write_ready);
    write.finish();

    let mut independent = criterion.benchmark_group(INDEPENDENT_GROUP);
    let mut independent_ready = IndependentReadyState::new();
    independent.bench_function(BenchmarkId::new(INDEPENDENT_READ_WRITE.benchmark_name(), "state"), |bencher| {
        bencher.iter_custom(|iterations| time_independent_read_write(black_box(&mut independent_ready), iterations));
    });
    drop(independent_ready);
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
