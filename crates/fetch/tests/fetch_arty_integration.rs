// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Verifies the public API behavior of the `fetch` Arty runtime integration.
//!
//! The suite covers `ArtyDeps` trait bounds, the `HttpClient::builder_arty` and
//! `HttpClient::new_arty` construction paths, end-to-end HTTP/1.1 requests over the Arty
//! transport, worker relocation, and emitted client telemetry events and dimensions.

#![allow(
    clippy::unwrap_used,
    reason = "fixture setup and operations expected to succeed should fail the test on error"
)]

testing_aids::init_tracing!();

mod arty_loopback;

use std::alloc::{AllocError, Allocator, Global, Layout};
use std::fmt::Debug;
use std::io::{self, Read, Write};
use std::net::SocketAddr;
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};
use std::thread;

use arty::task::Context;
use arty_loopback::{LoopbackWorker, MAX_REQUEST_HEADER_BYTES};
use bytesbuf::BytesBuf;
use bytesbuf::alloc::BufferAllocator;
use fetch::arty::ArtyDeps;
use fetch::tls::TlsOptions;
use fetch::{HttpBodyBuilder, HttpClient, StatusCode, Version};
use observed::Sink;
use observed_testing::{CapturedEvent, TEST_ID, test_emitter};
use rcgen::{CertificateParams, KeyPair, PKCS_RSA_SHA256};
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use static_assertions::{assert_impl_all, assert_not_impl_any};
use thread_aware::ThreadAware;

assert_impl_all!(ArtyDeps: Clone, Debug, ThreadAware, Send, Sync, Unpin);
// The caller-supplied allocator and Arty runtime context determine unwind safety.
assert_not_impl_any!(ArtyDeps: Copy, UnwindSafe, RefUnwindSafe);

#[cfg_attr(miri, ignore = "pure safe ArtyDeps Debug formatting is covered natively")]
#[arty::test]
async fn arty_deps_debug_formats_nonempty_output(context: Context) {
    let deps = ArtyDeps::from_context(&context, Sink::noop());
    let debug = format!("{deps:?}");
    assert!(!debug.is_empty());
}

#[cfg_attr(miri, ignore = "native tests cover platform TLS initialization and Mio I/O setup")]
#[arty::test]
async fn public_constructors_build_clients(context: Context) {
    let deps = ArtyDeps::from_context(&context, Sink::noop());
    let _builder = HttpClient::builder_arty(deps.clone());
    let _client = HttpClient::new_arty(deps);
    let _client_from_context = HttpClient::new_arty(&context);
}

#[cfg_attr(miri, ignore = "native tests cover platform TLS initialization and Mio I/O setup")]
#[arty::test]
async fn explicit_dependencies_preserve_caller_selected_allocator(context: Context) {
    #[derive(Clone, Debug)]
    struct CountingAlloc(Arc<Mutex<Vec<usize>>>);

    // SAFETY: delegates directly to Global.
    unsafe impl Allocator for CountingAlloc {
        fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            self.0.lock().unwrap().push(layout.size());
            Global.allocate(layout)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
            // SAFETY: forwarded to Global with identical ptr/layout.
            unsafe { Global.deallocate(ptr, layout) }
        }
    }

    let allocations = Arc::new(Mutex::new(Vec::new()));
    let alloc = BufferAllocator::new(CountingAlloc(Arc::clone(&allocations)));
    let deps = ArtyDeps::from_context_in(&context, alloc, Sink::noop());
    _ = deps.scheduler();
    _ = deps.io();
    let client = HttpClient::new_arty(deps);

    let builder: &HttpBodyBuilder = client.as_ref();
    assert!(BytesBuf::with_capacity_in(17, builder.allocator().clone()).capacity() >= 17);
    assert_eq!(allocations.lock().unwrap().len(), 1);
}

#[cfg_attr(miri, ignore = "native tests cover OS sockets, Mio I/O, and platform TLS initialization")]
#[arty::test]
async fn arty_transport_sends_request_and_emits_client_telemetry(context: Context) {
    let server = LoopbackServer::start(
        b"GET /books HTTP/1.1\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
    );
    let (sink, processor) = test_emitter(TEST_ID);
    let client = HttpClient::builder_arty(ArtyDeps::from_context(&context, sink))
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
    let client = HttpClient::builder_arty(ArtyDeps::from_context(&context, sink))
        .insecure_allow_http()
        .supported_http_versions(&[Version::HTTP_11])
        .build();
    let uri = format!("http://{}/relocated", server.address());
    let source_worker_id = format!("{:?}", context.thread().id());
    let destination_worker_id = format!("{:?}", destination.id());

    // The Arty transport-construction contract initializes the source worker's Mio driver with
    // this capture sink. The destination starts without a driver event. Seeing that event after
    // `spawn_at` verifies worker-local I/O initialization, rather than only a successful request.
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
    /// Owns acceptance and cleanup for the fixture's background exchange.
    worker: LoopbackWorker,
}

impl LoopbackServer {
    /// Binds a TCP listener on `127.0.0.1:0` and starts a background worker.
    ///
    /// The worker expects one request starting with `expected_request_line` and replies with
    /// `response`.
    fn start(expected_request_line: &'static [u8], response: &'static [u8]) -> Self {
        let worker = LoopbackWorker::start(move |mut stream| exchange(&mut stream, expected_request_line, response));

        Self { worker }
    }

    /// Returns the bound loopback endpoint for the test client.
    fn address(&self) -> SocketAddr {
        self.worker.address()
    }

    /// Waits for the worker to finish and propagates any server panic.
    fn join(self) {
        self.worker.join();
    }
}

/// Runs a one-shot rustls HTTPS/1.1 loopback server.
struct LoopbackTlsServer {
    root: CertificateDer<'static>,
    /// Owns acceptance and cleanup for the fixture's TLS exchange.
    worker: LoopbackWorker,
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

        let worker = LoopbackWorker::start(move |stream| {
            let connection = rustls::ServerConnection::new(Arc::new(configuration)).unwrap();
            let mut stream = rustls::StreamOwned::new(connection, stream);
            exchange(
                &mut stream,
                b"GET /secure HTTP/1.1\r\n",
                b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecure",
            )
        });

        Self { root, worker }
    }

    /// Returns the bound loopback endpoint for the HTTPS client.
    fn address(&self) -> SocketAddr {
        self.worker.address()
    }

    /// Returns the self-signed certificate that the client must trust.
    fn root(&self) -> &CertificateDer<'static> {
        &self.root
    }

    /// Waits for the TLS worker and propagates a server failure.
    fn join(self) {
        self.worker.join();
    }
}

/// Exchanges one complete HTTP request and fixed response with bounded request headers.
fn exchange(stream: &mut (impl Read + Write), expected_request_line: &[u8], response: &[u8]) -> io::Result<()> {
    let mut request = Vec::new();
    let mut buffer = [0; 1_024];

    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
        let length = stream.read(&mut buffer)?;
        if length == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "loopback fixture connection closed during request headers",
            ));
        }
        assert!(
            request.len().saturating_add(length) <= MAX_REQUEST_HEADER_BYTES,
            "loopback fixture request headers exceeded the size limit"
        );
        request.extend_from_slice(&buffer[..length]);
    }

    assert!(request.starts_with(expected_request_line));
    stream.write_all(response)?;
    stream.flush()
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
