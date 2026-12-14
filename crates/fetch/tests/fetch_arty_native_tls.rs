// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native TLS behavior for the Arty runtime integration.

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

/// Matches the DNS name encoded in the test certificate and supplied through the TLS override.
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

/// Runs one HTTPS peer with a caller-trusted certificate for the Arty native-TLS test.
struct LoopbackTlsServer {
    address: SocketAddr,
    root: native_tls::Certificate,
    state: Arc<Mutex<LoopbackState>>,
    /// Present until the test checks the server's normal completion.
    thread: Option<JoinHandle<()>>,
}

/// Coordinates cleanup between the TLS worker and its test-owned guard.
struct LoopbackState {
    /// Prevents a peer accepted during cleanup from starting another TLS handshake.
    stopped: bool,
    /// Lets fallback cleanup wake a worker blocked during the TLS handshake or request read.
    connection: Option<TcpStream>,
}

impl LoopbackTlsServer {
    /// Generates a loopback certificate and starts the one-shot HTTPS peer.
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

    /// Returns the listener endpoint used by the HTTPS client.
    fn address(&self) -> SocketAddr {
        self.address
    }

    /// Returns the test certificate that the client must trust.
    fn root(&self) -> &native_tls::Certificate {
        &self.root
    }

    /// Checks that the HTTPS peer completed without panicking.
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

/// Accepts one native-TLS connection and returns a fixed HTTP/1.1 response.
fn serve_one_tls(listener: &TcpListener, state: &Mutex<LoopbackState>, configuration: rustls::ServerConfig) {
    /// Clears the test socket clone when the worker exits or unwinds.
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
