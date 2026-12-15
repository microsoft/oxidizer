// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Measures small-read and `WouldBlock` polling on a loopback `MioStream`.

#![allow(missing_docs, reason = "benchmark code")]
#![expect(clippy::unwrap_used, reason = "benchmark fixture failures provide sufficient context")]

use std::hint::black_box;
use std::io::{self, Write as _};
use std::net::{Shutdown, TcpListener, TcpStream as StdTcpStream};
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};
use std::thread::{self, spawn};
use std::time::{Duration, Instant};

use arty::runtime::{Runtime, ThreadPool};
use arty_mio::{MioContext, MioOptions};
use criterion::{BenchmarkId, Criterion};
use fetch_mio::{MioConnector, MioConnectorOptions, MioStream};
use hyper::rt::{Read as _, ReadBuf};
use layered::Service as _;
use templated_uri::BaseUri;

/// Identifies the read-path benchmark group.
const GROUP: &str = "fetch_mio_read_path/read";
/// Provides a small caller read-buffer capacity.
const LOW_CAPACITY: NonZeroUsize = NonZeroUsize::new(1_024).unwrap();
/// Provides a large caller read buffer for capacity-dependent measurements.
const HIGH_CAPACITY: NonZeroUsize = NonZeroUsize::new(65_536).unwrap();
/// Defines the low and high parameterized read-buffer cases.
const CASES: [(&str, NonZeroUsize); 2] = [("low", LOW_CAPACITY), ("high", HIGH_CAPACITY)];

/// Retains a loopback stream and reusable read buffer for benchmark iterations.
struct ReadState {
    /// Drives the connector and stream on one Arty worker.
    runtime: Option<Runtime>,
    /// Provides the production Hyper read path under measurement.
    stream: Option<MioStream>,
    /// Controls which bytes become readable on the loopback peer.
    peer: StdTcpStream,
    /// Supplies reusable initialized storage for reads.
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
                    context.io().context::<MioContext>(&MioOptions::default()),
                    context.scheduler().clone(),
                    context.clock().clone(),
                    MioConnectorOptions::default(),
                );
                connector.execute(uri).await
            })
            .unwrap()
            .unwrap();
        let peer = server.join().unwrap();

        Self {
            runtime: Some(runtime),
            stream: Some(stream),
            peer,
            destination: vec![0; capacity.get()].into_boxed_slice(),
        }
    }

    /// Polls the stream once with the reusable read buffer.
    fn poll_read(&mut self) -> Poll<io::Result<usize>> {
        let mut destination = ReadBuf::new(&mut self.destination);
        Pin::new(self.stream.as_mut().unwrap())
            .poll_read(&mut Context::from_waker(Waker::noop()), destination.unfilled())
            .map(|result| result.map(|()| destination.filled().len()))
    }

    /// Makes one byte available to the stream.
    fn prefill(&mut self) {
        self.peer.write_all(&[42]).unwrap();
    }

    /// Waits until the peer's byte can be read through the stream.
    fn read_one(&mut self) -> Poll<io::Result<usize>> {
        self.prefill();
        loop {
            let result = self.poll_read();
            if result.is_ready() {
                return result;
            }
            thread::yield_now();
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
        loop {
            let start = Instant::now();
            let result = state.poll_read();
            let poll_elapsed = start.elapsed();
            if matches!(&result, Poll::Pending) {
                thread::yield_now();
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

metabench::main!(
    criterion = criterion_benchmarks,
    benchmarks = [SMALL_READ, WOULD_BLOCK],
    allocator = std::alloc::System,
);
