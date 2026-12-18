// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Verifies the public API behavior of the `fetch` Arty runtime integration.
//!
//! The suite covers `ArtyDeps` trait bounds, the `HttpClient::builder_arty` and
//! `HttpClient::new_arty` construction paths, end-to-end HTTP/1.1 requests over the Arty
//! transport, worker relocation, and emitted client telemetry events and dimensions.

#![allow(clippy::unwrap_used, reason = "test code")]

testing_aids::init_tracing!();

use std::fmt::Debug;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use arty::task::Context;
use bytesbuf::mem::{GlobalPool, OpaqueMemory};
use fetch::arty::ArtyDeps;
use fetch::tls::TlsOptions;
use fetch::{HttpClient, StatusCode, Version};
use observed::Sink;
use observed_testing::{CapturedEvent, TEST_ID, test_emitter};
use rcgen::{CertificateParams, KeyPair, PKCS_RSA_SHA256};
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use static_assertions::{assert_impl_all, assert_not_impl_any};
use thread_aware::ThreadAware;

/// Gives a loopback worker enough time to start and finish under load.
const WORKER_TIMEOUT: Duration = Duration::from_secs(10);
/// Bounds a complete handshake and header exchange while allowing loaded workers to progress.
const MAX_EXCHANGE_DURATION: Duration = Duration::from_secs(10);
/// Limits scripted request headers so a peer cannot grow the fixture buffer without bound.
const MAX_REQUEST_HEADER_BYTES: usize = 64 * 1_024;
/// Limits cleanup polling latency without consuming meaningful CPU time.
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(10);

assert_impl_all!(ArtyDeps: Clone, Debug, ThreadAware, Send, Sync, Unpin);
// The caller-supplied memory provider and Arty runtime context determine unwind safety.
assert_not_impl_any!(ArtyDeps: Copy, UnwindSafe, RefUnwindSafe);

/// Enforces one absolute deadline across every socket read and write.
struct DeadlineStream {
    /// Carries the accepted connection whose operation timeout is updated before each operation.
    inner: TcpStream,
    /// Defines the end of the complete TLS and HTTP exchange budget.
    deadline: Instant,
}

impl DeadlineStream {
    /// Wraps an accepted socket with a fresh complete-exchange deadline.
    fn new(inner: TcpStream) -> Self {
        Self {
            inner,
            deadline: Instant::now().checked_add(MAX_EXCHANGE_DURATION).unwrap(),
        }
    }

    /// Returns the positive time left before the complete exchange must stop.
    fn remaining(&self) -> io::Result<Duration> {
        match self.deadline.checked_duration_since(Instant::now()) {
            Some(remaining) if !remaining.is_zero() => Ok(remaining),
            _ => Err(io::Error::from(io::ErrorKind::TimedOut)),
        }
    }
}

impl Read for DeadlineStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let timeout = self.remaining()?;
        self.inner.set_read_timeout(Some(timeout))?;
        self.inner.read(buf)
    }
}

impl Write for DeadlineStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let timeout = self.remaining()?;
        self.inner.set_write_timeout(Some(timeout))?;
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let timeout = self.remaining()?;
        self.inner.set_write_timeout(Some(timeout))?;
        self.inner.flush()
    }
}

#[cfg_attr(miri, ignore = "native tests cover platform TLS initialization and Mio I/O setup")]
#[arty::test]
async fn public_constructors_build_clients(context: Context) {
    let deps = ArtyDeps::from_context(&context, GlobalPool::new(), Sink::noop());
    let _builder = HttpClient::builder_arty(deps.clone());
    let _client = HttpClient::new_arty(deps);
    let _client_from_context = HttpClient::new_arty(&context);
}

#[cfg_attr(miri, ignore = "native tests cover platform TLS initialization and Mio I/O setup")]
#[arty::test]
async fn explicit_dependencies_build_clients(context: Context) {
    let mut deps = ArtyDeps::from_context(&context, OpaqueMemory::new(GlobalPool::new()), Sink::noop());
    deps.clock = context.clock().clone();
    deps.memory = OpaqueMemory::new(GlobalPool::new());
    deps.sink = Sink::noop();
    _ = deps.scheduler();
    _ = deps.io();
    let _client = HttpClient::new_arty(deps);
}

#[cfg_attr(miri, ignore = "native tests cover OS sockets, Mio I/O, and platform TLS initialization")]
#[arty::test]
async fn arty_transport_sends_request_and_emits_client_telemetry(context: Context) {
    let server = LoopbackServer::start(
        b"GET /books HTTP/1.1\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
    );
    let (sink, processor) = test_emitter(TEST_ID);
    let client = HttpClient::builder_arty(ArtyDeps::from_context(&context, GlobalPool::new(), sink))
        .name("books_client")
        .insecure_allow_http()
        // The scripted loopback peer implements HTTP/1.1 only.
        .supported_http_versions(&[Version::HTTP_11])
        .build();

    let response = client.get(format!("http://{}/books", server.address())).fetch().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.into_body().into_text().await.unwrap(), "OK");
    server.join();

    let events = processor.events();
    let expected_events = [
        "http.client.connection.start",
        "http.client.connection.success",
        "http.client.request.complete",
        "http.client.request.total.complete",
    ];

    for expected_event in expected_events {
        let mut matching_events = events.iter().filter(|event| event.name() == expected_event);
        let Some(event) = matching_events.next() else {
            panic!("missing telemetry event: {expected_event}");
        };
        assert!(matching_events.next().is_none(), "duplicate telemetry event: {expected_event}");
        assert_eq!(event_field(event, "fetch.runtime").as_deref(), Some("arty"));
        assert_eq!(event_field(event, "fetch.transport").as_deref(), Some("hyper"));
        assert_eq!(event_field(event, "fetch.io").as_deref(), Some("mio"));
        assert_eq!(event_field(event, "http.client.name").as_deref(), Some("books_client"));
    }
}

#[cfg_attr(miri, ignore = "native tests cover OS sockets, Mio I/O, and rustls initialization")]
#[arty::test]
async fn arty_rustls_https_round_trip(context: Context) {
    let server = LoopbackTlsServer::start();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    roots.add(server.root().clone()).unwrap();
    let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
        .build()
        .unwrap();
    let tls = TlsOptions::builder_rustls()
        .crypto_provider(provider)
        .server_certificate_verifier(move |_| Arc::clone(&verifier) as Arc<_>)
        .build();
    let client = HttpClient::builder_arty(&context)
        .tls_options(tls)
        .supported_http_versions(&[Version::HTTP_11])
        .build();

    let response = client.get(format!("https://{}/secure", server.address())).fetch().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.into_body().into_text().await.unwrap(), "secure");
    server.join();
}

#[cfg_attr(miri, ignore = "native tests cover OS sockets, Mio I/O, and platform TLS initialization")]
#[arty::test(workers = 2)]
async fn relocated_arty_client_initializes_destination_worker_io(context: Context) {
    let destination = context
        .control()
        .workers()
        .find(|worker| worker.id() != context.thread().id())
        .unwrap();
    let server = LoopbackServer::start(
        b"GET /relocated HTTP/1.1\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\nRELOCATED",
    );
    let (sink, processor) = test_emitter(TEST_ID);
    let client = HttpClient::builder_arty(ArtyDeps::from_context(&context, GlobalPool::new(), sink))
        .insecure_allow_http()
        .supported_http_versions(&[Version::HTTP_11])
        .build();
    let uri = format!("http://{}/relocated", server.address());
    let source_worker_id = format!("{:?}", context.thread().id());
    let destination_worker_id = format!("{:?}", destination.id());

    let events = processor.events();
    assert!(events.iter().any(|event| {
        event.name() == "arty.mio.driver.started" && event_field(event, "worker.id").as_deref() == Some(source_worker_id.as_str())
    }));
    assert!(!events.iter().any(|event| {
        event.name() == "arty.mio.driver.started" && event_field(event, "worker.id").as_deref() == Some(destination_worker_id.as_str())
    }));

    let (worker_id, status_code, body) = context
        .scheduler()
        .spawn_at(&destination, (client, uri), |(client, uri)| async move {
            let response = client.get(uri).fetch().await.unwrap();
            let status_code = response.status().as_u16();
            let body = response.into_body().into_text().await.unwrap();

            (thread::current().id(), status_code, body)
        })
        .await
        .unwrap();

    assert_eq!(worker_id, destination.id());
    assert_eq!(status_code, StatusCode::OK.as_u16());
    assert_eq!(body, "RELOCATED");
    server.join();

    assert!(processor.events().iter().any(|event| {
        event.name() == "arty.mio.driver.started" && event_field(event, "worker.id").as_deref() == Some(destination_worker_id.as_str())
    }));
}

/// Serves one scripted HTTP/1.1 request on an OS-assigned loopback port.
///
/// The background worker coordinates shutdown on `Drop` without hiding an earlier test panic.
struct LoopbackServer {
    address: SocketAddr,
    /// Shares worker and `Drop` cleanup state under the invariant guarded by [`LoopbackState`].
    state: Arc<Mutex<LoopbackState>>,
    /// Keeps the background worker until `join` or `Drop` consumes it so it is joined at most once.
    thread: Option<JoinHandle<()>>,
}

/// Shares cleanup state between `serve_one` and [`LoopbackServer::drop`] under a `Mutex`.
///
/// The lock serializes socket registration with cleanup. Once cleanup sets `stopped`, a worker
/// cannot register a socket. Cleanup either takes a previously registered clone and shuts it down
/// outside the lock or leaves the bounded `accept` loop to observe `stopped`.
struct LoopbackState {
    /// Prevents a worker from registering a socket after cleanup begins.
    stopped: bool,
    /// Holds a clone of the accepted client socket so cleanup can interrupt request I/O.
    connection: Option<TcpStream>,
}

impl LoopbackServer {
    /// Binds a TCP listener on `127.0.0.1:0` and starts a background worker.
    ///
    /// The worker expects one request starting with `expected_request_line` and replies with
    /// `response`.
    fn start(expected_request_line: &'static [u8], response: &'static [u8]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(LoopbackState {
            stopped: false,
            connection: None,
        }));
        let thread = thread::spawn({
            let state = Arc::clone(&state);
            move || serve_one(&listener, &state, expected_request_line, response)
        });

        Self {
            address,
            state,
            thread: Some(thread),
        }
    }

    /// Returns the bound loopback endpoint for the test client.
    fn address(&self) -> SocketAddr {
        self.address
    }

    /// Waits for the worker to finish and propagates any server panic.
    fn join(mut self) {
        let thread = self.thread.take();
        thread.unwrap().join().unwrap();
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };

        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.stopped = true;
        let connection = state.connection.take();
        drop(state);

        if let Some(connection) = connection {
            _ = connection.shutdown(Shutdown::Both);
        }

        if !thread::panicking() && thread.is_finished() {
            _ = thread.join();
        }
    }
}

/// Accepts one TCP connection and reads through the HTTP header terminator (`\r\n\r\n`).
///
/// The worker verifies that the request starts with `expected_request_line`, writes and flushes
/// `response`, and exits.
///
/// The exchange applies one deadline and header-size cap to every socket operation.
fn serve_one(listener: &TcpListener, state: &Mutex<LoopbackState>, expected_request_line: &[u8], response: &[u8]) {
    /// Clears the shared socket clone when `serve_one` returns or unwinds.
    ///
    /// This keeps [`LoopbackServer::drop`] from shutting down a stale socket clone.
    struct ClearConnection<'a> {
        state: &'a Mutex<LoopbackState>,
    }

    impl Drop for ClearConnection<'_> {
        fn drop(&mut self) {
            if let Ok(mut state) = self.state.lock() {
                state.connection = None;
            }
        }
    }

    let Some((stream, _)) = accept_one(listener, state).unwrap() else {
        return;
    };
    stream.set_nonblocking(false).unwrap();
    // Clone before taking the state lock so a socket duplication panic cannot poison it.
    let connection = stream.try_clone().unwrap();
    let Ok(mut state_guard) = state.lock() else {
        return;
    };
    if state_guard.stopped {
        return;
    }
    state_guard.connection = Some(connection);
    let _clear_connection = ClearConnection { state };
    drop(state_guard);

    let mut stream = DeadlineStream::new(stream);
    exchange(&mut stream, expected_request_line, response);
}

/// Accepts one connection, polling until it arrives, cleanup starts, or the worker deadline.
fn accept_one(listener: &TcpListener, state: &Mutex<LoopbackState>) -> io::Result<Option<(TcpStream, SocketAddr)>> {
    let deadline = Instant::now().checked_add(WORKER_TIMEOUT).unwrap();

    loop {
        match listener.accept() {
            Ok(connection) => return Ok(Some(connection)),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let stopped = state.lock().is_ok_and(|state| state.stopped);
                if stopped {
                    return Ok(None);
                }
                assert!(Instant::now() < deadline, "loopback fixture accept timed out");
                thread::sleep(ACCEPT_POLL_INTERVAL);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// Runs a one-shot rustls HTTPS/1.1 loopback server.
struct LoopbackTlsServer {
    address: SocketAddr,
    root: CertificateDer<'static>,
    state: Arc<Mutex<LoopbackState>>,
    thread: Option<JoinHandle<()>>,
}

impl LoopbackTlsServer {
    /// Generates an ephemeral RSA self-signed certificate for the loopback address.
    fn start() -> Self {
        let key = KeyPair::generate_for(&PKCS_RSA_SHA256).unwrap();
        let certificate = CertificateParams::new(["127.0.0.1".to_owned()]).unwrap().self_signed(&key).unwrap();
        let root = certificate.der().clone();
        let private_key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.serialize_der()));
        let mut configuration = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![root.clone()], private_key)
            .unwrap();
        configuration.alpn_protocols = vec![b"http/1.1".to_vec()];

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(LoopbackState {
            stopped: false,
            connection: None,
        }));
        let thread = thread::spawn({
            let state = Arc::clone(&state);
            move || serve_one_tls(&listener, &state, configuration)
        });

        Self {
            address,
            root,
            state,
            thread: Some(thread),
        }
    }

    /// Returns the bound loopback endpoint for the HTTPS client.
    fn address(&self) -> SocketAddr {
        self.address
    }

    /// Returns the self-signed certificate that the client must trust.
    fn root(&self) -> &CertificateDer<'static> {
        &self.root
    }

    /// Waits for the TLS worker and propagates a server failure.
    fn join(mut self) {
        let thread = self.thread.take();
        thread.unwrap().join().unwrap();
    }
}

impl Drop for LoopbackTlsServer {
    fn drop(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };

        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.stopped = true;
        let connection = state.connection.take();
        drop(state);

        if let Some(connection) = connection {
            _ = connection.shutdown(Shutdown::Both);
        }

        if !thread::panicking() && thread.is_finished() {
            _ = thread.join();
        }
    }
}

/// Accepts one HTTPS connection, verifies its request, and writes a fixed response.
fn serve_one_tls(listener: &TcpListener, state: &Mutex<LoopbackState>, configuration: rustls::ServerConfig) {
    /// Clears the registered clone after the worker releases the accepted socket.
    struct ClearConnection<'a> {
        state: &'a Mutex<LoopbackState>,
    }

    impl Drop for ClearConnection<'_> {
        fn drop(&mut self) {
            if let Ok(mut state) = self.state.lock() {
                state.connection = None;
            }
        }
    }

    let Some((stream, _)) = accept_one(listener, state).unwrap() else {
        return;
    };
    stream.set_nonblocking(false).unwrap();
    // Clone before taking the state lock so a socket duplication panic cannot poison it.
    let connection = stream.try_clone().unwrap();
    let Ok(mut state_guard) = state.lock() else {
        return;
    };
    if state_guard.stopped {
        return;
    }
    state_guard.connection = Some(connection);
    let _clear_connection = ClearConnection { state };
    drop(state_guard);

    let connection = rustls::ServerConnection::new(Arc::new(configuration)).unwrap();
    let stream = DeadlineStream::new(stream);
    let mut stream = rustls::StreamOwned::new(connection, stream);
    exchange(
        &mut stream,
        b"GET /secure HTTP/1.1\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecure",
    );
}

/// Exchanges one complete HTTP request and fixed response under a single deadline.
fn exchange(stream: &mut (impl Read + Write), expected_request_line: &[u8], response: &[u8]) {
    let mut request = Vec::new();
    let mut buffer = [0; 1_024];

    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
        let length = stream.read(&mut buffer).unwrap();
        assert_ne!(length, 0);
        assert!(
            request.len().saturating_add(length) <= MAX_REQUEST_HEADER_BYTES,
            "loopback fixture request headers exceeded the size limit"
        );
        request.extend_from_slice(&buffer[..length]);
    }

    assert!(request.starts_with(expected_request_line));
    stream.write_all(response).unwrap();
    stream.flush().unwrap();
}

/// Looks up the dimension named `key` on `event` and formats its value as text.
///
/// Returns `None` when the dimension is absent.
fn event_field(event: &CapturedEvent, key: &str) -> Option<String> {
    event
        .dimensions()
        .into_iter()
        .find_map(|(field_key, value)| (field_key == key).then(|| value.to_string()))
}
