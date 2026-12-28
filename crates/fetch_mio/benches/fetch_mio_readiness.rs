// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Compares boxed and direct readiness polling for blocked reads and writes followed by a successful eager retry.

#![allow(
    missing_docs,
    reason = "benchmark measurement executables with harness = false are driven by metabench::main!, not exported library APIs"
)]
#![expect(
    clippy::panic,
    reason = "unexpected fixture or I/O outcomes invalidate the benchmark, so stop rather than report a timing"
)]

use std::hint::black_box;
use std::io::ErrorKind::WouldBlock;
use std::io::{self, IoSlice};
use std::mem::{MaybeUninit, replace};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use criterion::{BatchSize, BenchmarkId, Criterion};
use fetch_mio::{StreamCore, StreamIo};
use hyper::rt::{ReadBuf, ReadBufCursor};

/// Names the read-readiness benchmark group.
const READ_GROUP: &str = "fetch_mio_readiness/read";
/// Names the write-readiness benchmark group.
const WRITE_GROUP: &str = "fetch_mio_readiness/write";

/// Stores a boxed baseline readiness wait.
type ReadinessFuture = Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'static>>;

/// Carries one read-readiness fixture.
struct ReadInput<C> {
    /// Runs the measured read path.
    core: C,
    /// Controls readiness.
    signal: Signal,
    /// Receives the read byte.
    destination: [u8; 1],
}

/// Carries one write-readiness fixture.
struct WriteInput<C> {
    /// Runs the measured write path.
    core: C,
    /// Controls readiness.
    signal: Signal,
}

/// Retains read input and pending-poll results.
struct ReadOutput<C> {
    /// Retains the measured input.
    input: ReadInput<C>,
    /// Records pending read polls.
    pending_polls: usize,
}

/// Retains write input and results.
struct WriteOutput<C> {
    /// Retains the measured input.
    input: WriteInput<C>,
    /// Records pending write polls.
    pending_polls: usize,
    /// Records the written length.
    bytes_written: usize,
}

fn boxed_read_input() -> ReadInput<BoxedCore<ScriptedIo>> {
    let io = ScriptedIo::read();
    let signal = io.readable.clone();
    ReadInput {
        core: BoxedCore::new(io),
        signal,
        destination: [0],
    }
}

fn direct_read_input() -> ReadInput<StreamCore<ScriptedIo>> {
    let io = ScriptedIo::read();
    let signal = io.readable.clone();
    ReadInput {
        core: StreamCore::new(io),
        signal,
        destination: [0],
    }
}

fn boxed_write_input() -> WriteInput<BoxedCore<ScriptedIo>> {
    let io = ScriptedIo::write();
    let signal = io.writable.clone();
    WriteInput {
        core: BoxedCore::new(io),
        signal,
    }
}

fn direct_write_input() -> WriteInput<StreamCore<ScriptedIo>> {
    let io = ScriptedIo::write();
    let signal = io.writable.clone();
    WriteInput {
        core: StreamCore::new(io),
        signal,
    }
}

#[metabench::benchmark(READ_BOXED, READ_GROUP, "boxed_discarded_wait_eager_retry")]
#[bench::pending_then_eager_retry(boxed_read_input())]
fn read_boxed(mut input: ReadInput<BoxedCore<ScriptedIo>>) -> ReadOutput<BoxedCore<ScriptedIo>> {
    {
        let mut buffer = ReadBuf::new(&mut input.destination);
        let mut context = Context::from_waker(Waker::noop());
        assert!(input.core.poll_read(&mut context, buffer.unfilled()).is_pending());
        assert!(input.signal.signal(), "initial Pending poll must register a readiness waiter");
        assert!(input.core.poll_read(&mut context, buffer.unfilled()).is_ready());
        assert_eq!(buffer.filled(), &[42]);
    }
    ReadOutput { input, pending_polls: 1 }
}

#[metabench::benchmark(READ_DIRECT, READ_GROUP, "direct_eager_retry")]
#[bench::pending_then_eager_retry(direct_read_input())]
fn read_direct(mut input: ReadInput<StreamCore<ScriptedIo>>) -> ReadOutput<StreamCore<ScriptedIo>> {
    {
        let mut buffer = ReadBuf::new(&mut input.destination);
        let mut context = Context::from_waker(Waker::noop());
        assert!(input.core.poll_read(&mut context, buffer.unfilled()).is_pending());
        assert!(input.signal.signal(), "initial Pending poll must register a readiness waiter");
        assert!(input.core.poll_read(&mut context, buffer.unfilled()).is_ready());
        assert_eq!(buffer.filled(), &[42]);
    }
    ReadOutput { input, pending_polls: 1 }
}

#[metabench::benchmark(WRITE_BOXED, WRITE_GROUP, "boxed_discarded_wait_eager_retry")]
#[bench::pending_then_eager_retry(boxed_write_input())]
fn write_boxed(mut input: WriteInput<BoxedCore<ScriptedIo>>) -> WriteOutput<BoxedCore<ScriptedIo>> {
    let mut context = Context::from_waker(Waker::noop());
    assert!(input.core.poll_write(&mut context, &[42]).is_pending());
    assert!(input.signal.signal(), "initial Pending poll must register a readiness waiter");
    let Poll::Ready(Ok(bytes_written)) = input.core.poll_write(&mut context, &[42]) else {
        panic!("the scripted write must complete after readiness");
    };
    WriteOutput {
        input,
        pending_polls: 1,
        bytes_written,
    }
}

#[metabench::benchmark(WRITE_DIRECT, WRITE_GROUP, "direct_eager_retry")]
#[bench::pending_then_eager_retry(direct_write_input())]
fn write_direct(mut input: WriteInput<StreamCore<ScriptedIo>>) -> WriteOutput<StreamCore<ScriptedIo>> {
    let mut context = Context::from_waker(Waker::noop());
    assert!(input.core.poll_write(&mut context, &[42]).is_pending());
    assert!(input.signal.signal(), "initial Pending poll must register a readiness waiter");
    let Poll::Ready(Ok(bytes_written)) = input.core.poll_write(&mut context, &[42]) else {
        panic!("the scripted write must complete after readiness");
    };
    WriteOutput {
        input,
        pending_polls: 1,
        bytes_written,
    }
}

#[metabench::benchmark(WRITE_VECTORED_DIRECT, WRITE_GROUP, "direct_vectored_eager_retry")]
#[bench::pending_then_eager_retry(direct_write_input())]
fn write_vectored_direct(mut input: WriteInput<StreamCore<ScriptedIo>>) -> WriteOutput<StreamCore<ScriptedIo>> {
    let mut context = Context::from_waker(Waker::noop());
    let buffers = [IoSlice::new(&[42])];
    assert!(input.core.poll_write_vectored(&mut context, &buffers).is_pending());
    assert!(input.signal.signal(), "initial Pending poll must register a readiness waiter");
    let Poll::Ready(Ok(bytes_written)) = input.core.poll_write_vectored(&mut context, &buffers) else {
        panic!("the scripted vectored write must complete after readiness");
    };
    WriteOutput {
        input,
        pending_polls: 1,
        bytes_written,
    }
}

fn criterion_benchmarks(criterion: &mut Criterion) {
    let mut read = criterion.benchmark_group(READ_GROUP);
    read.bench_function(
        BenchmarkId::new(READ_BOXED.benchmark_name(), "pending_then_eager_retry"),
        |bencher| {
            bencher.iter_batched(
                boxed_read_input,
                |input| {
                    let output = read_boxed(input);
                    black_box(output.pending_polls);
                    output.input
                },
                BatchSize::PerIteration,
            );
        },
    );
    read.bench_function(
        BenchmarkId::new(READ_DIRECT.benchmark_name(), "pending_then_eager_retry"),
        |bencher| {
            bencher.iter_batched(
                direct_read_input,
                |input| {
                    let output = read_direct(input);
                    black_box(output.pending_polls);
                    output.input
                },
                BatchSize::PerIteration,
            );
        },
    );
    read.finish();

    let mut write = criterion.benchmark_group(WRITE_GROUP);
    write.bench_function(
        BenchmarkId::new(WRITE_BOXED.benchmark_name(), "pending_then_eager_retry"),
        |bencher| {
            bencher.iter_batched(
                boxed_write_input,
                |input| {
                    let output = write_boxed(input);
                    black_box((output.pending_polls, output.bytes_written));
                    output.input
                },
                BatchSize::PerIteration,
            );
        },
    );
    write.bench_function(
        BenchmarkId::new(WRITE_DIRECT.benchmark_name(), "pending_then_eager_retry"),
        |bencher| {
            bencher.iter_batched(
                direct_write_input,
                |input| {
                    let output = write_direct(input);
                    black_box((output.pending_polls, output.bytes_written));
                    output.input
                },
                BatchSize::PerIteration,
            );
        },
    );
    write.bench_function(
        BenchmarkId::new(WRITE_VECTORED_DIRECT.benchmark_name(), "pending_then_eager_retry"),
        |bencher| {
            bencher.iter_batched(
                direct_write_input,
                |input| {
                    let output = write_vectored_direct(input);
                    black_box((output.pending_polls, output.bytes_written));
                    output.input
                },
                BatchSize::PerIteration,
            );
        },
    );
    write.finish();
}

/// Implements the boxed-readiness baseline.
struct BoxedCore<I> {
    /// Performs scripted I/O.
    io: I,
    /// Retains read readiness.
    read_wait: Option<ReadinessFuture>,
    /// Retains write readiness.
    write_wait: Option<ReadinessFuture>,
}

impl<I> BoxedCore<I> {
    fn new(io: I) -> Self {
        Self {
            io,
            read_wait: None,
            write_wait: None,
        }
    }
}

impl BoxedCore<ScriptedIo> {
    fn poll_read(&mut self, context: &mut Context<'_>, mut buffer: ReadBufCursor<'_>) -> Poll<io::Result<()>> {
        loop {
            // SAFETY: `ScriptedIo::read` preserves already-initialized bytes on
            // every path: `WouldBlock` writes nothing, while success initializes
            // only the first slot and reports one.
            match self.io.read(unsafe { buffer.as_mut() }) {
                Ok(length) => {
                    // The eager retry succeeds before the stored boxed wait is
                    // polled to completion, so it is deliberately discarded.
                    self.read_wait = None;
                    // SAFETY: `ScriptedIo::read` initialized the reported prefix.
                    unsafe {
                        buffer.advance(length);
                    }
                    return Poll::Ready(Ok(()));
                }
                Err(error) if error.kind() == WouldBlock => {}
                Err(error) => {
                    self.read_wait = None;
                    return Poll::Ready(Err(error));
                }
            }

            let future = self.read_wait.get_or_insert_with(|| self.io.readiness(Direction::Read));
            match future.as_mut().poll(context) {
                Poll::Ready(result) => {
                    self.read_wait = None;
                    result?;
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }

    fn poll_write(&mut self, context: &mut Context<'_>, buffer: &[u8]) -> Poll<io::Result<usize>> {
        loop {
            match self.io.write(buffer) {
                Ok(length) => {
                    // The eager retry succeeds before the stored boxed wait is
                    // polled to completion, so it is deliberately discarded.
                    self.write_wait = None;
                    return Poll::Ready(Ok(length));
                }
                Err(error) if error.kind() == WouldBlock => {}
                Err(error) => {
                    self.write_wait = None;
                    return Poll::Ready(Err(error));
                }
            }

            let future = self.write_wait.get_or_insert_with(|| self.io.readiness(Direction::Write));
            match future.as_mut().poll(context) {
                Poll::Ready(result) => {
                    self.write_wait = None;
                    result?;
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

/// Scripts a blocked operation before completion.
struct ScriptedIo {
    /// Selects the direction that may perform scripted I/O.
    direction: Direction,
    /// Counts calls in the active direction.
    calls: usize,
    /// Controls the read-ready signal.
    readable: Signal,
    /// Controls the write-ready signal.
    writable: Signal,
}

impl ScriptedIo {
    fn read() -> Self {
        Self {
            direction: Direction::Read,
            calls: 0,
            readable: Signal::default(),
            writable: Signal::default(),
        }
    }

    fn write() -> Self {
        Self {
            direction: Direction::Write,
            calls: 0,
            readable: Signal::default(),
            writable: Signal::default(),
        }
    }

    fn readiness(&self, direction: Direction) -> ReadinessFuture {
        self.assert_direction(direction);
        let signal = match direction {
            Direction::Read => self.readable.clone(),
            Direction::Write => self.writable.clone(),
        };
        Box::pin(SignalFuture { signal })
    }

    /// Rejects operations outside the fixture's active I/O direction.
    fn assert_direction(&self, direction: Direction) {
        assert_eq!(
            self.direction, direction,
            "the scripted I/O operation must use the fixture's active direction"
        );
    }
}

// SAFETY: `ScriptedIo::read` preserves already-initialized bytes. `WouldBlock`
// writes nothing, while success writes only the first slot with
// `MaybeUninit::write` and reports one.
unsafe impl StreamIo for ScriptedIo {
    fn read(&mut self, buffer: &mut [MaybeUninit<u8>]) -> io::Result<usize> {
        self.assert_direction(Direction::Read);
        self.calls += 1;
        if self.calls == 1 {
            return Err(WouldBlock.into());
        }
        buffer[0].write(42);
        Ok(1)
    }

    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.assert_direction(Direction::Write);
        self.calls += 1;
        if self.calls == 1 {
            return Err(WouldBlock.into());
        }
        Ok(buffer.len())
    }

    fn write_vectored(&mut self, buffers: &[IoSlice<'_>]) -> io::Result<usize> {
        self.write(buffers.first().map_or(&[], |buffer| &**buffer))
    }

    fn shutdown(&self) -> io::Result<()> {
        Ok(())
    }

    fn poll_read_ready(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.assert_direction(Direction::Read);
        self.readable.poll_ready(context)
    }

    fn poll_write_ready(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.assert_direction(Direction::Write);
        self.writable.poll_ready(context)
    }
}

/// Shares controlled readiness across polls.
///
/// Both readiness operations use the same mutex: `poll_ready` atomically
/// consumes readiness or registers a waker, and `signal` atomically publishes
/// readiness and takes a waiter. This prevents a signal from being lost between
/// the readiness check and waker registration. The selected waker is invoked
/// after releasing the mutex.
#[derive(Clone, Default)]
struct Signal {
    /// Stores signal state.
    state: Arc<Mutex<SignalState>>,
}

impl Signal {
    fn poll_ready(&self, context: &Context<'_>) -> Poll<io::Result<()>> {
        let mut state = self.state.lock().expect(
            "benchmark readiness state cannot be poisoned because the harness supplies no-op wakers whose clone and drop cannot panic",
        );
        match &mut *state {
            SignalState::Ready => {
                *state = SignalState::Idle;
                Poll::Ready(Ok(()))
            }
            SignalState::Idle => {
                *state = SignalState::Waiting(context.waker().clone());
                Poll::Pending
            }
            SignalState::Waiting(waker) => {
                if !waker.will_wake(context.waker()) {
                    waker.clone_from(context.waker());
                }
                Poll::Pending
            }
        }
    }

    fn signal(&self) -> bool {
        let waker = {
            let mut state = self
                .state
                .lock()
                .expect("benchmark readiness state cannot be poisoned because wake publication cannot panic while holding it");
            match replace(&mut *state, SignalState::Ready) {
                SignalState::Waiting(waker) => Some(waker),
                SignalState::Idle | SignalState::Ready => None,
            }
        };
        if let Some(waker) = waker {
            waker.wake();
            true
        } else {
            false
        }
    }
}

/// Stores the mutually exclusive readiness states.
#[derive(Default)]
enum SignalState {
    /// Waits for the first poll or signal.
    #[default]
    Idle,
    /// Stores the waker registered by a pending poll.
    Waiting(Waker),
    /// Supplies readiness to the next poll.
    Ready,
}

/// Adapts a signal to a future.
struct SignalFuture {
    /// Supplies readiness.
    signal: Signal,
}

impl Future for SignalFuture {
    type Output = io::Result<()>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.signal.poll_ready(cx)
    }
}

/// Selects the I/O direction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Direction {
    /// Selects reads.
    Read,
    /// Selects writes.
    Write,
}

metabench::main!(
    criterion = criterion_benchmarks,
    benchmarks = [READ_BOXED, READ_DIRECT, WRITE_BOXED, WRITE_DIRECT, WRITE_VECTORED_DIRECT],
);
