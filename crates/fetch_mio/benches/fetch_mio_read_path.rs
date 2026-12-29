// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Measures loopback reads and blocked read polls.

#![allow(
    missing_docs,
    reason = "benchmark measurement executables with harness = false are driven by metabench::main!, not exported library APIs"
)]
#![expect(clippy::unwrap_used, reason = "benchmark fixture failures provide sufficient context")]

use std::hint::black_box;
use std::io::{self, Write as _};
use std::net::{Shutdown, TcpListener, TcpStream as StdTcpStream};
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};
use std::thread::{spawn, yield_now};
use std::time::{Duration, Instant};

use arty::runtime::{Runtime, ThreadPool};
use arty_mio::{MioContext, MioOptions};
use criterion::{BenchmarkId, Criterion};
use fetch_mio::{MioConnector, MioConnectorOptions, MioStream};
use hyper::rt::{Read as _, ReadBuf};
use layered::Service as _;
use templated_uri::BaseUri;

/// Names the read-path benchmark group.
const GROUP: &str = "fetch_mio_read_path/read";
/// Supplies a stable low comparison point for a small destination buffer.
///
/// Both ready cases read one byte and both blocked cases return `Poll::Pending`,
/// so this sweep changes only destination capacity.
const LOW_CAPACITY: NonZeroUsize = NonZeroUsize::new(1_024).unwrap();
/// Completes the stable low/high pair with a large destination buffer.
///
/// Both ready cases read one byte and both blocked cases return `Poll::Pending`,
/// so this sweep changes only destination capacity.
const HIGH_CAPACITY: NonZeroUsize = NonZeroUsize::new(65_536).unwrap();
/// Defines the parameterized buffer cases.
const CASES: [(&str, NonZeroUsize); 2] = [("low", LOW_CAPACITY), ("high", HIGH_CAPACITY)];
/// Bounds retry diagnosis without including elapsed time in the measured poll.
const BENCHMARK_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Retains a stream and reusable read buffer.
struct ReadState {
    /// Drives the connector and stream.
    runtime: Option<Runtime>,
    /// Supplies the measured stream path.
    stream: Option<MioStream>,
    /// Makes peer bytes readable.
    peer: StdTcpStream,
    /// Stores reusable read capacity.
    destination: Box<[u8]>,
}

impl ReadState {
    fn new(capacity: NonZeroUsize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = spawn(move || listener.accept().unwrap().0);
        let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
        let uri: BaseUri = format!("http://{address}/").parse().unwrap();
        let stream = runtime
            .scheduler()
            .block_on(async move |context| {
                let connector = MioConnector::new(
                    context.io().context::<MioContext>(|| Ok(MioOptions::default())).unwrap(),
                    context.scheduler().clone(),
                    context.clock().clone(),
                    MioConnectorOptions::default(),
                );
                connector.execute(uri).await
            })
            .unwrap()
            .unwrap();
        let peer = server.join().unwrap();
        peer.set_nodelay(true).unwrap();

        Self {
            runtime: Some(runtime),
            stream: Some(stream),
            peer,
            destination: vec![0; capacity.get()].into_boxed_slice(),
        }
    }

    /// Polls one read with reusable storage.
    fn poll_read(&mut self) -> Poll<io::Result<usize>> {
        let mut destination = ReadBuf::new(&mut self.destination);
        Pin::new(self.stream.as_mut().unwrap())
            .poll_read(&mut Context::from_waker(Waker::noop()), destination.unfilled())
            .map(|result| result.map(|()| destination.filled().len()))
    }

    /// Makes one peer byte available.
    fn prefill(&mut self) {
        self.peer.write_all(&[42]).unwrap();
    }

    /// Reads one peer byte.
    fn read_one(&mut self) -> Poll<io::Result<usize>> {
        self.prefill();
        let deadline_started = Instant::now();
        loop {
            let result = self.poll_read();
            if result.is_ready() {
                return result;
            }
            assert!(
                deadline_started.elapsed() < BENCHMARK_READ_TIMEOUT,
                "ReadState::read_one exceeded its diagnostic retry deadline"
            );
            yield_now();
        }
    }
}

impl Drop for ReadState {
    fn drop(&mut self) {
        self.stream.take();
        _ = self.peer.shutdown(Shutdown::Both);
        if let Some(runtime) = self.runtime.take() {
            runtime.stop().unwrap();
        }
    }
}

#[metabench::benchmark(SMALL_READ, GROUP, "send_plus_read")]
#[bench::low(Box::new(ReadState::new(LOW_CAPACITY)))]
#[bench::high(Box::new(ReadState::new(HIGH_CAPACITY)))]
fn small_read(mut state: Box<ReadState>) -> (Poll<io::Result<usize>>, Box<ReadState>) {
    let result = state.read_one();
    assert!(matches!(&result, Poll::Ready(Ok(1))));
    (result, state)
}

#[metabench::benchmark(WOULD_BLOCK, GROUP, "would_block")]
#[bench::low(Box::new(ReadState::new(LOW_CAPACITY)))]
#[bench::high(Box::new(ReadState::new(HIGH_CAPACITY)))]
fn would_block(mut state: Box<ReadState>) -> (Poll<io::Result<usize>>, Box<ReadState>) {
    let result = state.poll_read();
    assert!(matches!(&result, Poll::Pending));
    (result, state)
}

fn time_small_reads(state: &mut ReadState, iterations: u64) -> Duration {
    let mut elapsed = Duration::ZERO;
    for _ in 0..iterations {
        state.prefill();
        let deadline_started = Instant::now();
        loop {
            let start = Instant::now();
            let result = state.poll_read();
            let poll_elapsed = start.elapsed();
            if matches!(&result, Poll::Pending) {
                assert!(
                    deadline_started.elapsed() < BENCHMARK_READ_TIMEOUT,
                    "time_small_reads exceeded its diagnostic retry deadline"
                );
                yield_now();
                continue;
            }

            elapsed += poll_elapsed;
            assert!(matches!(&result, Poll::Ready(Ok(1))));
            _ = black_box(result);
            break;
        }
    }
    elapsed
}

fn time_would_block_reads(state: &mut ReadState, iterations: u64) -> Duration {
    let start = Instant::now();
    for _ in 0..iterations {
        let result = state.poll_read();
        assert!(matches!(&result, Poll::Pending));
        _ = black_box(result);
    }
    start.elapsed()
}

fn criterion_benchmarks(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group(GROUP);

    for (case, capacity) in CASES {
        let mut state = ReadState::new(capacity);
        group.bench_function(BenchmarkId::new("successful_poll_only", case), |bencher| {
            bencher.iter_custom(|iterations| time_small_reads(black_box(&mut state), iterations));
        });
        drop(state);

        let mut state = ReadState::new(capacity);
        group.bench_function(BenchmarkId::new(WOULD_BLOCK.benchmark_name(), case), |bencher| {
            bencher.iter_custom(|iterations| time_would_block_reads(black_box(&mut state), iterations));
        });
        drop(state);
    }

    group.finish();
}

metabench::main!(criterion = criterion_benchmarks, benchmarks = [SMALL_READ, WOULD_BLOCK],);
