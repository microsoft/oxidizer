// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Measures loopback connections and I/O through the fetch Mio transport stack.

#![allow(missing_docs, reason = "benchmark code")]
#![expect(
    clippy::panic,
    clippy::unwrap_used,
    reason = "benchmark fixture failures provide sufficient context"
)]

use std::borrow::BorrowMut;
use std::future::poll_fn;
use std::hint::black_box;
use std::io::{self, IoSlice, Read as _, Write as _};
use std::net::TcpListener;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use arty::runtime::{Runtime, ThreadPool};
use arty_mio::{MioContext, MioOptions};
use criterion::{BenchmarkId, Criterion, Throughput};
use fetch_mio::{MioConnector, MioConnectorOptions, MioStream};
use hyper::rt::{Read as _, ReadBuf, Write as _};
use layered::Service as _;
use templated_uri::BaseUri;

const CONNECT_GROUP: &str = "fetch_mio_loopback/connect";
const ROUNDTRIP_GROUP: &str = "fetch_mio_loopback/roundtrip";
const VECTORED_GROUP: &str = "fetch_mio_loopback/write_vectored";
/// Represents a small network message that fits comfortably in one socket transfer.
const LOW_PAYLOAD: NonZeroUsize = NonZeroUsize::new(64).unwrap();
/// Exercises transfer paths near a common large page of network payload.
const HIGH_PAYLOAD: NonZeroUsize = NonZeroUsize::new(65_536).unwrap();
/// Uses multiple slices to exercise scatter/gather behavior.
const VECTORED_SLICE_COUNT: usize = 4;

const TRANSFER_CASES: [(&str, NonZeroUsize); 2] = [("low", LOW_PAYLOAD), ("high", HIGH_PAYLOAD)];

/// Retains a connector and listener for repeated numeric loopback connections.
struct ConnectState {
    /// Runs connector resolution and connection registration on the Arty worker.
    runtime: LoopbackRuntime,
    /// Connects each iteration to the numeric loopback endpoint.
    connector: MioConnector,
    /// Supplies a prepared endpoint without DNS or URI parsing on the measured path.
    uri: BaseUri,
    /// Accepts and closes every successful connection.
    peer: Option<AcceptPeer>,
}

impl ConnectState {
    fn new() -> Self {
        let (peer, uri) = AcceptPeer::new();
        let runtime = LoopbackRuntime::new();
        let connector = runtime.connector();
        Self {
            runtime,
            connector,
            uri,
            peer: Some(peer),
        }
    }

    fn connect(&self, uri: BaseUri) -> MioStream {
        self.runtime.connect(&self.connector, uri)
    }
}

impl Drop for ConnectState {
    fn drop(&mut self) {
        self.peer.take();
    }
}

/// Retains one connected client and reusable transfer buffers.
struct TransferState {
    /// Runs Hyper I/O on the Arty worker that owns the registration.
    runtime: Option<LoopbackRuntime>,
    /// Sends and receives each measured payload.
    stream: Option<MioStream>,
    /// Supplies one fixed message for every iteration.
    payload: Box<[u8]>,
    /// Receives the echo without allocating on the measured path.
    received: Box<[u8]>,
    /// Echoes every message with one reusable server buffer.
    peer: Option<EchoPeer>,
}

impl TransferState {
    fn new(payload_size: NonZeroUsize) -> Self {
        let (peer, uri) = EchoPeer::new(payload_size);
        let runtime = LoopbackRuntime::new();
        let connector = runtime.connector();
        let stream = runtime.connect(&connector, uri);
        Self {
            runtime: Some(runtime),
            stream: Some(stream),
            payload: vec![0xA5; payload_size.get()].into_boxed_slice(),
            received: vec![0; payload_size.get()].into_boxed_slice(),
            peer: Some(peer),
        }
    }

    /// Runs one transfer while including Arty runtime entry in both benchmark modes.
    fn roundtrip(&mut self) -> usize {
        let runtime = self.runtime.as_ref().unwrap();
        let stream = self.stream.as_mut().unwrap();
        let payload = self.payload.as_ref();
        let received = self.received.as_mut();
        runtime
            .runtime
            .scheduler()
            .block_on(async move |_| {
                write_all(stream, payload).await;
                read_all(stream, received).await;
                received.len()
            })
            .unwrap()
    }
}

impl Drop for TransferState {
    fn drop(&mut self) {
        self.stream.take();
        if let Some(peer) = self.peer.take() {
            peer.join();
        }
        self.runtime.take();
    }
}

#[metabench::benchmark(NUMERIC_LOOPBACK, CONNECT_GROUP, "numeric_loopback")]
#[bench::state(Box::new(ConnectState::new()))]
fn numeric_loopback(state: Box<ConnectState>) -> (MioStream, Box<ConnectState>) {
    let uri = state.uri.clone();
    let stream = state.connect(uri);
    (stream, state)
}

#[metabench::benchmark(ROUNDTRIP, ROUNDTRIP_GROUP, "roundtrip")]
#[bench::low(Box::new(TransferState::new(LOW_PAYLOAD)))]
#[bench::high(Box::new(TransferState::new(HIGH_PAYLOAD)))]
fn roundtrip<S: BorrowMut<TransferState>>(mut state: S) -> (usize, S) {
    (state.borrow_mut().roundtrip(), state)
}

fn time_connect(state: &ConnectState, iterations: u64) -> Duration {
    let mut elapsed = Duration::ZERO;
    for _ in 0..iterations {
        let uri = state.uri.clone();
        let start = Instant::now();
        let stream = state.connect(uri);
        elapsed += start.elapsed();
        black_box(&stream);
        drop(stream);
    }
    elapsed
}

/// Measures the same runtime entry and scalar transfer as the native benchmark.
fn time_roundtrip(state: &mut TransferState, iterations: u64) -> Duration {
    let mut elapsed = Duration::ZERO;
    for _ in 0..iterations {
        let start = Instant::now();
        let length = state.roundtrip();
        elapsed += start.elapsed();
        black_box(length);
    }
    elapsed
}

/// Measures only vectored writes, then drains each echo outside the timed region.
fn time_write_vectored(state: &mut TransferState, iterations: u64) -> Duration {
    let runtime = state.runtime.as_ref().unwrap();
    let stream = state.stream.as_mut().unwrap();
    let payload = state.payload.as_ref();
    let received = state.received.as_mut();
    runtime
        .runtime
        .scheduler()
        .block_on(async move |_| {
            let mut elapsed = Duration::ZERO;
            for _ in 0..iterations {
                let start = Instant::now();
                write_vectored_all(stream, payload).await;
                elapsed += start.elapsed();
                read_all(stream, received).await;
                black_box(&received[..payload.len()]);
            }
            elapsed
        })
        .unwrap()
}

fn criterion_benchmarks(criterion: &mut Criterion) {
    let mut connect = criterion.benchmark_group(CONNECT_GROUP);
    let state = ConnectState::new();
    connect.bench_function(BenchmarkId::new(NUMERIC_LOOPBACK.benchmark_name(), "state"), |bencher| {
        bencher.iter_custom(|iterations| time_connect(black_box(&state), iterations));
    });
    drop(state);
    connect.finish();

    let mut roundtrip = criterion.benchmark_group(ROUNDTRIP_GROUP);
    for (case, size) in TRANSFER_CASES {
        roundtrip.throughput(Throughput::Bytes(size.get() as u64));
        let mut state = TransferState::new(size);
        roundtrip.bench_function(BenchmarkId::new(ROUNDTRIP.benchmark_name(), case), |bencher| {
            bencher.iter_custom(|iterations| time_roundtrip(black_box(&mut state), iterations));
        });
        drop(state);
    }
    roundtrip.finish();

    let mut vectored = criterion.benchmark_group(VECTORED_GROUP);
    for (case, size) in TRANSFER_CASES {
        vectored.throughput(Throughput::Bytes(size.get() as u64));
        let mut state = TransferState::new(size);
        vectored.bench_function(BenchmarkId::new("vectored_write_only", case), |bencher| {
            bencher.iter_custom(|iterations| time_write_vectored(black_box(&mut state), iterations));
        });
        drop(state);
    }
    vectored.finish();
}

metabench::main!(
    criterion = criterion_benchmarks,
    benchmarks = [NUMERIC_LOOPBACK, ROUNDTRIP],
    allocator = std::alloc::System,
);

/// Keeps a nonblocking accept loop independently stoppable during teardown.
struct AcceptPeer {
    /// Publishes teardown so the accept loop can exit without a wake-up socket.
    stop: Arc<AtomicBool>,
    /// Joins the accept loop after teardown.
    thread: Option<JoinHandle<()>>,
}

impl AcceptPeer {
    fn new() -> (Self, BaseUri) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let thread = thread::spawn({
            let stop = Arc::clone(&stop);
            move || {
                loop {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            // Acquire observes teardown so an already-connected
                            // client cannot keep the accept loop alive.
                            if stop.load(Ordering::Acquire) {
                                return;
                            }
                            drop(stream);
                        }
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            if stop.load(Ordering::Acquire) {
                                return;
                            }
                            thread::yield_now();
                        }
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                        Err(error) => panic!("loopback accept peer failed: {error}"),
                    }
                }
            }
        });
        let uri = format!("http://{address}/").parse().unwrap();
        (
            Self {
                stop,
                thread: Some(thread),
            },
            uri,
        )
    }
}

impl Drop for AcceptPeer {
    fn drop(&mut self) {
        // Release publishes teardown to the accept loop's acquire checks.
        self.stop.store(true, Ordering::Release);
        self.thread.take().unwrap().join().unwrap();
    }
}

/// Echoes complete fixed-size messages while reusing one server-side buffer.
struct EchoPeer {
    /// Publishes teardown so accept can exit before client setup completes.
    stop: Arc<AtomicBool>,
    /// Joins the echo loop after the client closes.
    thread: Option<JoinHandle<()>>,
}

impl EchoPeer {
    fn new(payload_size: NonZeroUsize) -> (Self, BaseUri) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let thread = thread::spawn({
            let stop = Arc::clone(&stop);
            move || {
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            // Windows accepted streams inherit the listener's
                            // nonblocking mode, but this echo loop uses blocking I/O.
                            stream
                                .set_nonblocking(false)
                                .expect("accepted loopback stream must support blocking mode");
                            // Acquire observes teardown before a real client is
                            // available and lets fixture setup abort promptly.
                            if stop.load(Ordering::Acquire) {
                                return;
                            }
                            break stream;
                        }
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            if stop.load(Ordering::Acquire) {
                                return;
                            }
                            thread::yield_now();
                        }
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                        Err(error) => panic!("loopback echo peer failed to accept: {error}"),
                    }
                };

                let mut buffer = vec![0; payload_size.get()];
                loop {
                    match stream.read_exact(&mut buffer) {
                        Ok(()) => stream.write_all(&buffer).unwrap(),
                        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return,
                        Err(error) => panic!("loopback echo peer failed to read: {error}"),
                    }
                }
            }
        });
        let uri = format!("http://{address}/").parse().unwrap();
        (
            Self {
                stop,
                thread: Some(thread),
            },
            uri,
        )
    }

    fn join(mut self) {
        self.thread.take().unwrap().join().unwrap();
    }
}

impl Drop for EchoPeer {
    fn drop(&mut self) {
        // Release publishes teardown to the setup and echo-loop checks.
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

/// Runs Arty operations on one worker so each registered stream keeps a stable driver.
struct LoopbackRuntime {
    /// Owns the Arty worker that drives Mio registrations.
    runtime: Runtime,
}

impl LoopbackRuntime {
    fn new() -> Self {
        // One worker makes every repeated operation use the same registration driver.
        let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
        Self { runtime }
    }

    fn connector(&self) -> MioConnector {
        self.runtime
            .scheduler()
            .block_on(async |context| {
                MioConnector::new(
                    context.io().context::<MioContext>(&MioOptions::default()),
                    context.scheduler().clone(),
                    context.clock().clone(),
                    MioConnectorOptions::default(),
                )
            })
            .unwrap()
    }

    /// Connects through Arty while counting the runtime entry in both benchmark modes.
    fn connect(&self, connector: &MioConnector, uri: BaseUri) -> MioStream {
        self.runtime
            .scheduler()
            .block_on(async move |_| connector.execute(uri).await)
            .unwrap()
            .unwrap()
    }
}

/// Writes one complete payload through Hyper's scalar write operation.
async fn write_all(stream: &mut MioStream, payload: &[u8]) {
    let mut written = 0;
    while written < payload.len() {
        let length = poll_fn(|context| Pin::new(&mut *stream).poll_write(context, &payload[written..]))
            .await
            .unwrap();
        assert_ne!(length, 0, "the loopback stream must not accept an empty write");
        written += length;
    }
}

/// Writes one complete payload while advancing over partial vectored writes.
async fn write_vectored_all(stream: &mut MioStream, payload: &[u8]) {
    let slice_size = payload.len() / VECTORED_SLICE_COUNT;
    let mut buffers: [IoSlice<'_>; VECTORED_SLICE_COUNT] = [
        IoSlice::new(&payload[..slice_size]),
        IoSlice::new(&payload[slice_size..slice_size * 2]),
        IoSlice::new(&payload[slice_size * 2..slice_size * 3]),
        IoSlice::new(&payload[slice_size * 3..]),
    ];
    let mut buffers = buffers.as_mut_slice();
    while !buffers.is_empty() {
        let length = poll_fn(|context| Pin::new(&mut *stream).poll_write_vectored(context, &*buffers))
            .await
            .unwrap();
        assert_ne!(length, 0, "the loopback stream must not accept an empty vectored write");
        IoSlice::advance_slices(&mut buffers, length);
    }
}

/// Reads one complete echoed payload into initialized but unfilled storage.
async fn read_all(stream: &mut MioStream, destination: &mut [u8]) {
    let mut read = 0;
    while read < destination.len() {
        let length = poll_fn(|context| {
            let mut buffer = ReadBuf::new(&mut destination[read..]);
            Pin::new(&mut *stream)
                .poll_read(context, buffer.unfilled())
                .map(|result| result.map(|()| buffer.filled().len()))
        })
        .await
        .unwrap();
        assert_ne!(length, 0, "the loopback peer must not close before echo completion");
        read += length;
    }
}
