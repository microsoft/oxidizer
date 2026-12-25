// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Smoke test verifying the builder produces a usable handler that can issue
//! a real HTTP request against a local mock server using the `native-tls`
//! backend and the `HttpAndHttps` request filter.

#![allow(clippy::unwrap_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyspawn::Spawner;
use bytes::Bytes;
use fetch_hyper::HyperTransportBuilder;
use fetch_options::{RequestFilter, TransportOptions};
use fetch_tls::TlsBackend;
use http::{Method, StatusCode, Version};
use http_extensions::{HttpBodyBuilder, HttpRequestBuilder, Result};
use hyper_util::rt::TokioIo;
use layered::Service as _;
use observed::Sink;
use templated_uri::BaseUri;
use tick::{Clock, ClockControl};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[derive(Clone)]
struct TokioConnector;

impl layered::Service<BaseUri> for TokioConnector {
    type Out = Result<TokioIo<tokio::net::TcpStream>>;

    async fn execute(&self, input: BaseUri) -> Self::Out {
        let stream = tokio::net::TcpStream::connect((input.authority().host(), input.effective_port().unwrap())).await?;
        Ok(TokioIo::new(stream))
    }
}

/// Records connection attempts made through the real Tokio connector.
#[derive(Clone)]
struct RecordingConnector {
    /// Performs the recorded transport operation.
    inner: TokioConnector,
    /// Shares the attempt count with each assertion point.
    connects: Arc<AtomicUsize>,
}

impl layered::Service<BaseUri> for RecordingConnector {
    type Out = Result<TokioIo<tokio::net::TcpStream>>;

    async fn execute(&self, input: BaseUri) -> Self::Out {
        // Sequential consistency orders attempt observations across connector clones used by Hyper.
        self.connects.fetch_add(1, Ordering::SeqCst);
        self.inner.execute(input).await
    }
}

fn build_tls() -> TlsBackend {
    native_tls::TlsConnector::new().unwrap().into()
}

fn test_clock() -> Clock {
    ClockControl::new().to_clock()
}

fn run_smoke_test(test: impl Future<Output = ()>) {
    testing::execute_or_terminate_process(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(test);
    });
}

/// Builds [`TransportOptions`] with `HttpAndHttps`, a 5s connect timeout, and
/// the caller-supplied list of supported HTTP versions (empty `versions` keeps
/// the default).
fn options(versions: &[Version]) -> TransportOptions {
    let mut options = TransportOptions::default();
    options.request_filter = RequestFilter::HttpAndHttps;
    options.connect_timeout = Duration::from_secs(5);
    if !versions.is_empty() {
        options.supported_http_versions = versions.to_vec();
    }
    options
}

async fn serve(body: impl Into<Bytes>) -> MockServer {
    serve_with(ResponseTemplate::new(200).set_body_bytes(body.into().to_vec())).await
}

async fn serve_with(response: impl wiremock::Respond + 'static) -> MockServer {
    let mock_server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/hello-world"))
        .respond_with(response)
        .mount(&mock_server)
        .await;

    mock_server
}

#[cfg_attr(
    miri,
    ignore = "Native Tokio loopback TCP and Wiremock server calls are unavailable in Miri; native transport tests cover the smoke paths."
)]
#[test]
fn real_http_request_succeeds() {
    run_smoke_test(async {
        let handler = HyperTransportBuilder::new(
            TokioConnector,
            Spawner::new_tokio(None),
            test_clock(),
            HttpBodyBuilder::new_fake(),
            options(&[]),
            Sink::noop(),
        )
        .build(build_tls());

        let server = serve(Bytes::from_static(b"Hello World!")).await;

        let body_builder = HttpBodyBuilder::new_fake();
        let request = HttpRequestBuilder::new(&body_builder)
            .method(Method::GET)
            .uri(server.uri() + "/hello-world")
            .build()
            .unwrap();

        let response = handler.execute(request).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    });
}

#[cfg_attr(
    miri,
    ignore = "Native Tokio loopback TCP and Wiremock server calls are unavailable in Miri; native transport tests cover the smoke paths."
)]
#[test]
fn https_only_filter_rejects_http_request() {
    run_smoke_test(async {
        let connects = Arc::new(AtomicUsize::new(0));
        // No explicit `request_filter` override: defaults to `RequestFilter::Https`.
        let mut opts = TransportOptions::default();
        opts.connect_timeout = Duration::from_secs(5);
        let handler = HyperTransportBuilder::new(
            RecordingConnector {
                inner: TokioConnector,
                connects: Arc::clone(&connects),
            },
            Spawner::new_tokio(None),
            test_clock(),
            HttpBodyBuilder::new_fake(),
            opts,
            Sink::noop(),
        )
        .build(build_tls());

        let server = serve(Bytes::from_static(b"Hello World!")).await;

        let body_builder = HttpBodyBuilder::new_fake();
        let request = HttpRequestBuilder::new(&body_builder)
            .method(Method::GET)
            .uri(server.uri() + "/hello-world")
            .build()
            .unwrap();

        _ = handler.execute(request).await.unwrap_err();
        assert_eq!(connects.load(Ordering::SeqCst), 0);
    });
}

#[cfg_attr(
    miri,
    ignore = "Native Tokio loopback TCP and Wiremock server calls are unavailable in Miri; native transport tests cover the smoke paths."
)]
#[test]
fn http2_only_rejected_when_server_negotiates_http1() {
    run_smoke_test(async {
        let connects = Arc::new(AtomicUsize::new(0));
        // Wiremock speaks plain HTTP/1.1. The client advertises only HTTP/2 and
        // HTTP/3 (so HTTP/2 prior-knowledge is not auto-enabled), causing
        // post-connect protocol verification to reject the HTTP/1.1 connection.
        let handler = HyperTransportBuilder::new(
            RecordingConnector {
                inner: TokioConnector,
                connects: Arc::clone(&connects),
            },
            Spawner::new_tokio(None),
            test_clock(),
            HttpBodyBuilder::new_fake(),
            options(&[Version::HTTP_2, Version::HTTP_3]),
            Sink::noop(),
        )
        .build(build_tls());

        let server = serve(Bytes::from_static(b"Hello World!")).await;

        let body_builder = HttpBodyBuilder::new_fake();
        let request = HttpRequestBuilder::new(&body_builder)
            .method(Method::GET)
            .uri(server.uri() + "/hello-world")
            .build()
            .unwrap();

        _ = handler.execute(request).await.unwrap_err();
        assert_eq!(connects.load(Ordering::SeqCst), 1);
    });
}

#[cfg_attr(
    miri,
    ignore = "Native Tokio loopback TCP and Wiremock server calls are unavailable in Miri; native transport tests cover the smoke paths."
)]
#[test]
fn http2_only_with_single_supported_version_uses_prior_knowledge() {
    run_smoke_test(async {
        // A single supported version of HTTP/2 triggers
        // `hyper_builder.http2_only(true)` (HTTP/2 prior-knowledge mode).
        // Wiremock supports HTTP/2, so prior-knowledge succeeds and the response
        // arrives over HTTP/2. If prior-knowledge were not enabled, the client
        // would speak HTTP/1.1 and the post-connect protocol verification step
        // would reject the response, so this test pins down the prior-knowledge
        // behavior selected by the `len == 1 && [0] == HTTP_2` branch.
        let handler = HyperTransportBuilder::new(
            TokioConnector,
            Spawner::new_tokio(None),
            test_clock(),
            HttpBodyBuilder::new_fake(),
            options(&[Version::HTTP_2]),
            Sink::noop(),
        )
        .build(build_tls());

        let server = serve(Bytes::from_static(b"Hello World!")).await;

        let body_builder = HttpBodyBuilder::new_fake();
        let request = HttpRequestBuilder::new(&body_builder)
            .method(Method::GET)
            .uri(server.uri() + "/hello-world")
            .build()
            .unwrap();

        let response = handler.execute(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.version(), Version::HTTP_2);
    });
}

#[cfg_attr(
    miri,
    ignore = "Native Tokio loopback TCP and Wiremock server calls are unavailable in Miri; native transport tests cover the smoke paths."
)]
#[test]
fn single_http1_version_does_not_enable_http2_only() {
    run_smoke_test(async {
        // Builder sees a single supported version of HTTP/1.1. Since the version
        // is not HTTP/2, prior-knowledge mode must NOT be enabled, otherwise the
        // request would fail against an HTTP/1.1 server.
        let handler = HyperTransportBuilder::new(
            TokioConnector,
            Spawner::new_tokio(None),
            test_clock(),
            HttpBodyBuilder::new_fake(),
            options(&[Version::HTTP_11]),
            Sink::noop(),
        )
        .build(build_tls());

        let server = serve(Bytes::from_static(b"Hello World!")).await;

        let body_builder = HttpBodyBuilder::new_fake();
        let request = HttpRequestBuilder::new(&body_builder)
            .method(Method::GET)
            .uri(server.uri() + "/hello-world")
            .build()
            .unwrap();

        let response = handler.execute(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        // Crucially, the response is HTTP/1.1: prior-knowledge HTTP/2 must NOT
        // have been enabled (which would have made wiremock answer over HTTP/2).
        assert_eq!(response.version(), Version::HTTP_11);
    });
}

#[cfg_attr(
    miri,
    ignore = "Native Tokio loopback TCP and Wiremock server calls are unavailable in Miri; native transport tests cover the smoke paths."
)]
#[test]
fn zero_lifetime_poisons_connection_after_request() {
    run_smoke_test(async {
        // ConnectionLifetime::Fixed(ZERO) makes every connection expired by the
        // time the response is delivered, exercising the poisoning branch in
        // hyper_handler::handle_poisoning that calls Connected::poison() and
        // ConnectionInfo::mark_poisoned().
        use fetch_options::ConnectionInfo;

        let mut opts = options(&[]);
        opts.connection_pool.connection_lifetime = fetch_options::ConnectionLifetime::fixed(Duration::ZERO);
        let control = ClockControl::new();
        let handler = HyperTransportBuilder::new(
            TokioConnector,
            Spawner::new_tokio(None),
            control.to_clock(),
            HttpBodyBuilder::new_fake(),
            opts,
            Sink::noop(),
        )
        .build(build_tls());

        let server = serve_with(move |_: &wiremock::Request| {
            // Advance only after connection tracking starts, but before response delivery, so
            // the connection is strictly older than its zero lifetime.
            control.advance(Duration::from_nanos(1));
            ResponseTemplate::new(200).set_body_bytes(b"Hello World!".to_vec())
        })
        .await;

        let body_builder = HttpBodyBuilder::new_fake();
        let request = HttpRequestBuilder::new(&body_builder)
            .method(Method::GET)
            .uri(server.uri() + "/hello-world")
            .build()
            .unwrap();

        let response = handler.execute(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let info = response.extensions().get::<ConnectionInfo>().unwrap();
        assert!(info.is_poisoned(), "connection should have been poisoned by zero lifetime");
    });
}
