// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(
    clippy::unwrap_used,
    reason = "Non-production code uses unwrap to fail immediately when a test or demonstration cannot proceed"
)]
#![allow(
    clippy::panic,
    reason = "The benchmark must stop when its child server cannot become ready"
)]

//! Representative real-transport Criterion benchmark for the Oxidizer HTTP client.
//!
//! A shrunk-down stand-in for the full HTTP load test: it drives the **real Oxidizer client**
//! (real runtime, real per-core IO, real hyper transport) against the real load-test server over
//! loopback, issuing the request-response scenario (10 KiB request body, realistic headers, ~9 KiB
//! response). It measures **per-request work** through Criterion and [`all_the_time`].
//!
//! Criterion records per-request wall-clock time and reports requests/second at the fixed operating
//! point. [`all_the_time`] observes the same request batches and reports per-request processor time
//! alongside the Criterion output. Processor time is largely independent of core count and machine
//! size, so it is the representative signal.
//!
//! Allocation-per-request is outside this representative wall-clock benchmark.
//!
//! The header set and response processing mirror the canonical scenario in
//! `http_load_client/src/examples/request_response.rs` so the representative workload cannot drift.
//!
//! The server runs as a **separate child process** (located through `CARGO_BIN_EXE_http_load_server`)
//! so process-wide processor-time accounting observes only the client. Each request drains the
//! response body and asserts a success status via `ensure_success`, so a failed request aborts the
//! benchmark rather than being recorded as artificially cheap.

#![allow(
    clippy::cast_precision_loss,
    clippy::arithmetic_side_effects,
    clippy::unnecessary_wraps,
    reason = "benchmark code"
)]

use std::io::Read as _;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, ChildStderr, Command, ExitStatus, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};
use std::{fmt, io};

use all_the_time::Session;
use bytes::Bytes;
use bytesbuf::BytesView;
use criterion::{Criterion, Throughput};
use fetch::StatusExt as _;
use fetch::tokio::TokioDeps;
use http::HeaderMap;
use http::header::{ACCEPT_LANGUAGE, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use http::{HeaderName, HeaderValue, Version};
use observed::Sink;
use tick::Clock;

const PAYLOAD_SIZE: usize = 10 * 1024;
const WARMUP_REQUESTS: u64 = 10;
const SERVER_START_ATTEMPTS: usize = 5;
const SERVER_READY_TIMEOUT: Duration = Duration::from_secs(15);

// The header set mirrors `http_load_client/src/examples/request_response.rs` exactly so the
// benchmark and the full load test exercise the same workload.
const CONTENT_TYPE_HEADER: HeaderValue = HeaderValue::from_static("application/octet-stream");
const USER_AGENT_HEADER: HeaderValue = HeaderValue::from_static(
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36 Edg/135.0.0.0",
);
const AUTHORIZATION_HEADER: HeaderValue = HeaderValue::from_static("******");
const TRACE_PARENT: HeaderName = HeaderName::from_static("traceparent");
const TRACE_PARENT_HEADER: HeaderValue =
    HeaderValue::from_static("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01");
const ACCEPT_LANGUAGE_HEADER: HeaderValue =
    HeaderValue::from_static("en-US,en;q=0.9,cs;q=0.8,cy;q=0.7");

/// A child server process. Its stderr is captured so a startup failure can be reported; the child
/// is killed when the guard is dropped.
struct ServerProcess {
    child: Child,
    stderr: Option<ChildStderr>,
}

impl ServerProcess {
    /// Polls whether the child has already exited, propagating any polling error rather than
    /// masking it as "still running".
    fn exit_status(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    /// Reads whatever the child wrote to stderr (best effort). Only meaningful once the child has
    /// exited, when its stderr is at EOF.
    fn drain_stderr(&mut self) -> String {
        let mut buffer = String::new();
        if let Some(mut stderr) = self.stderr.take() {
            let _ = stderr.read_to_string(&mut buffer);
        }
        buffer
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Why a start attempt did not yield a ready server.
enum StartFailure {
    /// The child exited before accepting connections (e.g. the port was taken between reservation
    /// and bind, or a deterministic startup error).
    Exited(ExitStatus, String),
    /// The readiness timeout elapsed while the child was still running.
    Timeout,
}

impl fmt::Display for StartFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exited(status, stderr) => {
                write!(f, "server exited before ready ({status})")?;
                let stderr = stderr.trim();
                if !stderr.is_empty() {
                    write!(f, "; stderr: {stderr}")?;
                }
                Ok(())
            }
            Self::Timeout => write!(
                f,
                "server did not accept connections within {SERVER_READY_TIMEOUT:?}"
            ),
        }
    }
}

/// Reserves an ephemeral loopback port by binding and immediately releasing it.
///
/// There is an inherent race: the port is free when reserved but could be taken by another
/// process before the server binds it. [`start_server_on_free_port`] retries to absorb this.
fn reserve_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .expect("failed to reserve a loopback port")
        .local_addr()
        .expect("failed to read reserved port")
        .port()
}

fn spawn_server(port: u16) -> ServerProcess {
    let exe = env!("CARGO_BIN_EXE_http_load_server");
    let mut child = Command::new(exe)
        .args(["--bind-address", "127.0.0.1", "--port", &port.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn http_load_server");

    let stderr = child.stderr.take();
    ServerProcess { child, stderr }
}

/// Waits until the server accepts connections, or reports why it did not.
fn wait_until_ready(server: &mut ServerProcess, port: u16) -> Result<(), StartFailure> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let deadline = Instant::now() + SERVER_READY_TIMEOUT;

    loop {
        if let Some(status) = server.exit_status().expect("failed to poll server process") {
            return Err(StartFailure::Exited(status, server.drain_stderr()));
        }
        if TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(StartFailure::Timeout);
        }
        sleep(Duration::from_millis(100));
    }
}

/// Starts the server on a free loopback port, retrying to absorb the reserve-then-bind race.
fn start_server_on_free_port() -> (ServerProcess, u16) {
    let mut last_failure = None;

    for attempt in 1..=SERVER_START_ATTEMPTS {
        let port = reserve_port();
        let mut server = spawn_server(port);
        match wait_until_ready(&mut server, port) {
            Ok(()) => return (server, port),
            Err(failure) => {
                last_failure = Some(format!("attempt {attempt} (port {port}): {failure}"));
            }
        }
        // `server` is dropped here (killed) before retrying with a fresh port.
    }

    panic!(
        "server did not become ready after {SERVER_START_ATTEMPTS} attempts; last failure: {}",
        last_failure.unwrap_or_else(|| "unknown".to_string())
    );
}

fn build_client(clock: &Clock) -> fetch::HttpClient {
    fetch::HttpClient::builder_tokio(TokioDeps::with_clock(clock, Sink::noop()))
        .insecure_allow_http()
        .supported_http_versions(&[Version::HTTP_2])
        .minimal_pipeline()
        .build()
}

fn set_common_headers(headers: &mut HeaderMap) {
    headers.insert(CONTENT_TYPE, CONTENT_TYPE_HEADER);
    headers.insert(USER_AGENT, USER_AGENT_HEADER);
    headers.insert(AUTHORIZATION, AUTHORIZATION_HEADER);
    headers.insert(TRACE_PARENT, TRACE_PARENT_HEADER);
    headers.insert(ACCEPT_LANGUAGE, ACCEPT_LANGUAGE_HEADER);
}

/// Issues one request-response request, iterating the response headers and fully draining the body
/// exactly as the canonical `http_load_client` scenario does.
///
/// `ensure_success` asserts a 2xx status, so a failed request aborts the benchmark instead of
/// being recorded as artificially cheap.
async fn request_once(client: &fetch::HttpClient, url: &str, payload: &BytesView) {
    let mut requester = client.post(url).bytes(payload.clone());
    set_common_headers(
        requester
            .headers_mut()
            .expect("request should carry headers"),
    );

    let response = requester
        .fetch()
        .await
        .expect("request failed")
        .ensure_success()
        .expect("server returned a non-success status");

    let _header_count = response.headers().iter().count();

    let _body = response
        .into_body()
        .into_bytes()
        .await
        .expect("failed to read response body");
}

async fn warm(client: &fetch::HttpClient, url: &str, payload: &BytesView) {
    for _ in 0..WARMUP_REQUESTS {
        request_once(client, url, payload).await;
    }
}

fn main() {
    let (server, port) = start_server_on_free_port();
    let _server = server;

    let url = format!("http://{}:{port}/request-response", Ipv4Addr::LOCALHOST);
    let payload = BytesView::from(Bytes::from(vec![0_u8; PAYLOAD_SIZE]));

    let tokio_runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Tokio runtime initialization failed");
    let clock = tokio_runtime.block_on(async { Clock::new_tokio() });

    let mut criterion = Criterion::default().configure_from_args();
    let processor_time = Session::new().no_file();
    let processor_time_operation = processor_time.operation("request_response");
    let mut group = criterion.benchmark_group("http_client_request_response");
    // Report requests/second alongside the wall-clock timing at the fixed operating point.
    group.throughput(Throughput::Elements(1));

    group.bench_function("wallclock", |b| {
        b.iter_custom(|iters| {
            let url = url.as_str();
            let payload = &payload;
            let processor_time_operation = &processor_time_operation;
            tokio_runtime.block_on({
                let clock = clock.clone();
                async move {
                    let client = build_client(&clock);
                    warm(&client, url, payload).await;

                    // Whole-process measurement includes the IO subsystem's background threads.
                    // The server is a separate process, so this stays client-scoped.
                    let _processor_time_span =
                        processor_time_operation.measure_process().iterations(iters);
                    let start = Instant::now();
                    for _ in 0..iters {
                        request_once(&client, url, payload).await;
                    }
                    start.elapsed()
                }
            })
        });
    });

    group.finish();

    criterion.final_summary();
    drop(tokio_runtime);
}
