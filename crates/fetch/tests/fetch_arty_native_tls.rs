// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Verifies explicit `native-tls` configuration for the `fetch` Arty runtime integration.
//!
//! The suite covers a custom trusted root certificate and a server name override over HTTPS/1.1.

#![allow(clippy::unwrap_used, reason = "test code")]

testing_aids::init_tracing!();

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use arty::task::Context;
use bytesbuf::mem::GlobalPool;
use fetch::arty::ArtyDeps;
use fetch::tls::TlsOptions;
use fetch::{HttpClient, StatusCode};
use observed::Sink;
use rcgen::{CertificateParams, KeyPair, PKCS_RSA_SHA256};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

/// Gives the test certificate and TLS override an arbitrary shared synthetic DNS name.
///
/// The name appears in the self-signed certificate's Subject Alternative Name and in the client's
/// `server_name_override`, so TLS hostname verification works against the loopback IP endpoint.
const SERVER_NAME: &str = "arty-native-tls.example.test";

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
        .supported_http_versions(&[http::Version::HTTP_11])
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
/// Holding the lock prevents the worker from storing a socket or starting a TLS handshake after
/// `Drop` sets `stopped`. This ensures that `Drop` either shuts down an active socket or wakes
/// `accept` cleanly.
struct LoopbackState {
    /// Stops a worker that wakes from `accept` during cleanup from starting a TLS handshake.
    stopped: bool,
    /// Holds a clone of the accepted client socket so `Drop` can interrupt TLS or request I/O.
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

        if thread.is_finished() {
            _ = thread.join();
            return;
        }

        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.stopped = true;
        if let Some(connection) = state.connection.take() {
            _ = connection.shutdown(Shutdown::Both);
            drop(state);
            _ = thread.join();
            return;
        }
        drop(state);

        // A successful loopback connection wakes a worker blocked in `accept`.
        // If it fails, detach rather than risk hiding the original test failure.
        if TcpStream::connect(self.address).is_ok() {
            _ = thread.join();
        }
    }
}

/// Accepts one TCP connection and completes a TLS handshake using `configuration`.
///
/// The worker reads through the HTTP header terminator (`\r\n\r\n`), verifies the expected
/// `GET /secure HTTP/1.1` request line, writes and flushes a fixed `200 OK` response, and exits.
///
/// The socket read timeout is a last-chance watchdog for unexpected cleanup delays, not a normal
/// request deadline.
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

    let (stream, _) = listener.accept().unwrap();
    let Ok(mut state_guard) = state.lock() else {
        return;
    };
    if state_guard.stopped {
        return;
    }
    // A cloned socket lets fallback cleanup interrupt the TLS handshake or request read
    // without taking ownership of the stream used by the server worker.
    state_guard.connection = Some(stream.try_clone().unwrap());
    let _clear_connection = ClearConnection { state };
    drop(state_guard);

    // This is a last-chance watchdog, not a request deadline. Normal requests complete locally.
    stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let connection = rustls::ServerConnection::new(Arc::new(configuration)).unwrap();
    let mut stream = rustls::StreamOwned::new(connection, stream);
    let mut request = Vec::new();
    let mut buffer = [0; 1_024];
    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
        let length = stream.read(&mut buffer).unwrap();
        assert_ne!(length, 0);
        request.extend_from_slice(&buffer[..length]);
    }

    assert!(request.starts_with(b"GET /secure HTTP/1.1\r\n"));
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecure")
        .unwrap();
    stream.flush().unwrap();
}
