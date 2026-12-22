// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Verifies construction and explicit `native-tls` configuration for the Arty integration.
//!
//! The conditional smoke test checks that automatic TLS options construct Arty clients. The
//! explicit test performs an HTTPS round trip with a trusted root and server-name override.

#![allow(
    clippy::unwrap_used,
    reason = "fixture setup and operations expected to succeed should fail the test on error"
)]

testing_aids::init_tracing!();

mod arty_loopback;

use std::io::{self, Read, Write};
use std::net::SocketAddr;
use std::sync::Arc;

use arty::task::Context;
use arty_loopback::{LoopbackWorker, MAX_REQUEST_HEADER_BYTES};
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
    /// Provides the DER-encoded self-signed server certificate to the client as a trusted root.
    root: native_tls::Certificate,
    /// Owns acceptance and cleanup for the fixture's TLS exchange.
    worker: LoopbackWorker,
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

        let worker = LoopbackWorker::start(move |stream| {
            let connection = rustls::ServerConnection::new(Arc::new(configuration)).unwrap();
            let mut stream = rustls::StreamOwned::new(connection, stream);
            exchange(&mut stream)
        });

        Self { root, worker }
    }

    /// Returns the bound loopback endpoint for the HTTPS client.
    fn address(&self) -> SocketAddr {
        self.worker.address()
    }

    /// Returns the self-signed certificate that the client must trust as a root certificate.
    fn root(&self) -> &native_tls::Certificate {
        &self.root
    }

    /// Waits for the TLS worker to finish and propagates any server panic.
    fn join(self) {
        self.worker.join();
    }
}

/// Completes one TLS-backed request exchange with the accepted stream.
///
/// The worker reads through the HTTP header terminator (`\r\n\r\n`), verifies the expected
/// `GET /secure HTTP/1.1` request line, writes and flushes a fixed `200 OK` response, and exits.
///
/// The exchange limits request headers to prevent unbounded fixture memory use.
fn exchange(stream: &mut (impl Read + Write)) -> io::Result<()> {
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

    assert!(request.starts_with(b"GET /secure HTTP/1.1\r\n"));
    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecure")?;
    stream.flush()
}
