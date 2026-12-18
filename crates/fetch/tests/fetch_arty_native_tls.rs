// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Verifies explicit `native-tls` configuration for the `fetch` Arty runtime integration.
//!
//! The suite covers a custom trusted root certificate and a server name override over HTTPS/1.1.

#![allow(clippy::unwrap_used, reason = "test code")]

testing_aids::init_tracing!();

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use arty::task::Context;
use bytesbuf::mem::GlobalPool;
use fetch::arty::ArtyDeps;
use fetch::tls::TlsOptions;
use fetch::{HttpClient, StatusCode, Version};
use observed::Sink;
use rcgen::{CertificateParams, KeyPair, PKCS_RSA_SHA256};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

/// Gives the test certificate and TLS override an arbitrary shared synthetic DNS name.
///
/// The name appears in the self-signed certificate's Subject Alternative Name and in the client's
/// `server_name_override`, so TLS hostname verification works against the loopback IP endpoint.
const SERVER_NAME: &str = "arty-native-tls.example.test";
/// Gives a loopback worker enough time to start and finish under load.
const WORKER_TIMEOUT: Duration = Duration::from_secs(10);
/// Bounds a complete TLS handshake and header exchange while allowing loaded workers to progress.
const MAX_EXCHANGE_DURATION: Duration = Duration::from_secs(10);
/// Limits scripted request headers so a peer cannot grow the fixture buffer without bound.
const MAX_REQUEST_HEADER_BYTES: usize = 64 * 1_024;
/// Limits cleanup polling latency without consuming meaningful CPU time.
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(10);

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

#[cfg(all(feature = "native-tls", not(feature = "rustls")))]
#[cfg_attr(miri, ignore = "native tests cover platform TLS initialization")]
#[arty::test]
async fn arty_native_tls_automatic_backend_builds(context: Context) {
    let _client = HttpClient::new_arty(&context);
    let _client = HttpClient::builder_arty(&context).build();
}

#[cfg_attr(miri, ignore = "native tests cover OS sockets, Mio I/O, and platform TLS initialization")]
#[arty::test]
async fn arty_transport_uses_explicit_native_tls(context: Context) {
    let server = LoopbackTlsServer::start();
    let endpoint = server.address().to_string();
    let tls = TlsOptions::builder_native_tls()
        .root_certificate(server.root().clone())
        .server_name_override(endpoint.as_str(), SERVER_NAME)
        .build();
    let client = HttpClient::builder_arty(ArtyDeps::from_context(&context, GlobalPool::new(), Sink::noop()))
        .tls_options(tls)
        .supported_http_versions(&[Version::HTTP_11])
        .build();

    let response = client.get(format!("https://{endpoint}/secure")).fetch().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.into_body().into_text().await.unwrap(), "secure");
    server.join();
}

/// Runs a one-shot HTTPS/1.1 loopback server with an ephemeral self-signed certificate.
///
/// The server exposes the certificate for caller trust and coordinates background thread cleanup
/// on `Drop` without hiding an earlier test panic.
struct LoopbackTlsServer {
    address: SocketAddr,
    /// Provides the DER-encoded self-signed server certificate to the client as a trusted root.
    root: native_tls::Certificate,
    /// Shares TLS worker and `Drop` cleanup state under the invariant guarded by [`LoopbackState`].
    state: Arc<Mutex<LoopbackState>>,
    /// Keeps the background worker until `join` or `Drop` consumes it so it is joined at most once.
    thread: Option<JoinHandle<()>>,
}

/// Shares cleanup state between `serve_one_tls` and [`LoopbackTlsServer::drop`] under a `Mutex`.
///
/// The lock serializes socket registration with cleanup. Once cleanup sets `stopped`, a worker
/// cannot register a socket. Cleanup either takes a previously registered clone and shuts it down
/// outside the lock or leaves the bounded `accept` loop to observe `stopped`.
struct LoopbackState {
    /// Prevents a worker from registering a socket after cleanup begins.
    stopped: bool,
    /// Holds a clone of the accepted client socket so cleanup can interrupt TLS or request I/O.
    connection: Option<TcpStream>,
}

impl LoopbackTlsServer {
    /// Generates an ephemeral RSA self-signed certificate for `SERVER_NAME`.
    ///
    /// The server configures HTTP/1.1 over TLS, binds a TCP listener on `127.0.0.1:0`, and starts
    /// the one-shot worker thread.
    fn start() -> Self {
        let key = KeyPair::generate_for(&PKCS_RSA_SHA256).unwrap();
        let certificate = CertificateParams::new([SERVER_NAME.to_owned()]).unwrap().self_signed(&key).unwrap();
        let root = native_tls::Certificate::from_der(certificate.der()).unwrap();
        let private_key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.serialize_der()));
        let mut configuration = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate.der().clone()], private_key)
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

    /// Returns the self-signed certificate that the client must trust as a root certificate.
    fn root(&self) -> &native_tls::Certificate {
        &self.root
    }

    /// Waits for the TLS worker to finish and propagates any server panic.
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

/// Accepts one TCP connection and completes a TLS handshake using `configuration`.
///
/// The worker reads through the HTTP header terminator (`\r\n\r\n`), verifies the expected
/// `GET /secure HTTP/1.1` request line, writes and flushes a fixed `200 OK` response, and exits.
///
/// The exchange applies one deadline and header-size cap across the TLS handshake and request.
fn serve_one_tls(listener: &TcpListener, state: &Mutex<LoopbackState>, configuration: rustls::ServerConfig) {
    /// Clears the shared socket clone when `serve_one_tls` returns or unwinds.
    ///
    /// This keeps [`LoopbackTlsServer::drop`] from shutting down a stale socket clone.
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

    assert!(request.starts_with(b"GET /secure HTTP/1.1\r\n"));
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecure")
        .unwrap();
    stream.flush().unwrap();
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
