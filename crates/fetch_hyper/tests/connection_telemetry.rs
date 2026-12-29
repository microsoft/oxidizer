// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests of the connection events when a request is dropped while its connection setup runs.

#![allow(clippy::unwrap_used, reason = "test code")]

use std::future::pending;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

use anyspawn::Spawner;
use fetch_hyper::{HyperTransport, HyperTransportBuilder};
use fetch_options::{RequestFilter, TransportOptions};
use future_assert::FutureTestExt;
use http_extensions::{HttpBodyBuilder, HttpRequest, HttpRequestBuilder, Result};
use hyper_util::rt::TokioIo;
use layered::Service as _;
use observed::enrichment::EnrichFutureExt;
use observed::{Enrichment, Severity, Sink};
use observed_testing::{ExpectedEvent, TEST_ID, test_emitter};
use templated_uri::BaseUri;
use tick::ClockControl;

/// A connector that never sets up a connection.
#[derive(Clone)]
struct PendingConnector;

impl layered::Service<BaseUri> for PendingConnector {
    type Out = Result<TokioIo<tokio::net::TcpStream>>;

    async fn execute(&self, _input: BaseUri) -> Self::Out {
        pending().await
    }
}

#[derive(Enrichment)]
struct Region {
    #[dimension(log = "cloud.region", metric = "cloud.region")]
    #[unredacted]
    region: &'static str,
}

#[tokio::test]
#[cfg_attr(miri, ignore = "native tests cover platform TLS FFI")]
async fn dropped_request_reports_abandoned_connection() {
    let control = ClockControl::new();
    let (sink, processor) = test_emitter(TEST_ID);
    let transport = transport(&control, sink);
    let mut request = Box::pin(transport.execute(request()));

    request.as_mut().unwrap_pending();
    control.advance(Duration::from_millis(1500));
    drop(request);

    assert_eq!(processor.events(), [start(), abandoned(1.5)]);
}

#[tokio::test]
#[cfg_attr(miri, ignore = "native tests cover platform TLS FFI")]
async fn abandoned_connection_has_enrichment_of_request() {
    let control = ClockControl::new();
    let (sink, processor) = test_emitter(TEST_ID);
    let transport = transport(&control, sink.clone());
    // The enrichment applies only while the request is polled, and the request is dropped outside a poll.
    let mut request = Box::pin(transport.execute(request()).enrich(&sink, Region { region: "westus" }));

    request.as_mut().unwrap_pending();
    drop(request);

    assert_eq!(
        processor.events(),
        [
            start().dimension("cloud.region", "westus"),
            abandoned(0.0).dimension("cloud.region", "westus"),
        ]
    );
}

#[tokio::test]
#[cfg_attr(miri, ignore = "native tests cover platform TLS FFI")]
async fn request_dropped_during_panic_reports_no_abandoned_connection() {
    let control = ClockControl::new();
    let (sink, processor) = test_emitter(TEST_ID);
    let transport = transport(&control, sink);
    let mut request = Box::pin(transport.execute(request()));
    request.as_mut().unwrap_pending();

    let panic = catch_unwind(AssertUnwindSafe(move || {
        let _request = request;
        panic!("the caller panicked");
    }))
    .unwrap_err();

    assert_eq!(*panic.downcast::<&str>().unwrap(), "the caller panicked");
    assert_eq!(processor.events(), [start()]);
}

/// A transport on the clock of `control`, whose connections are never set up.
fn transport(control: &ClockControl, sink: Sink) -> HyperTransport {
    let mut options = TransportOptions::default();
    options.request_filter = RequestFilter::HttpAndHttps;
    HyperTransportBuilder::new(
        PendingConnector,
        Spawner::new_tokio(None),
        control.to_clock(),
        HttpBodyBuilder::new_fake(),
        options,
        sink,
    )
    .client_attributes("tokio", "hyper", "test-io", "books")
    .build(native_tls::TlsConnector::new().unwrap().into())
}

fn request() -> HttpRequest {
    HttpRequestBuilder::new_fake().uri("http://example.com/books").build().unwrap()
}

fn start() -> ExpectedEvent {
    ExpectedEvent::new("http.client.connection.start", Severity::Debug)
        .body("connecting to a remote endpoint")
        .dimension("fetch.runtime", "tokio")
        .dimension("fetch.transport", "hyper")
        .dimension("fetch.io", "test-io")
        .dimension("http.client.name", "books")
        .dimension("server.address", "example.com")
        .dimension("server.port", 80_u16)
        .dimension("url.full", "http://example.com/")
        .dimension("url.scheme", "http")
}

fn abandoned(setup_duration_secs: f64) -> ExpectedEvent {
    ExpectedEvent::new("http.client.connection.abandoned", Severity::Warn)
        .body("server connection abandoned")
        .dimension("error.type", "abandoned")
        .dimension("fetch.runtime", "tokio")
        .dimension("fetch.transport", "hyper")
        .dimension("fetch.io", "test-io")
        .dimension("http.client.connection.setup.duration", setup_duration_secs)
        .dimension("http.client.name", "books")
        .dimension("server.address", "example.com")
        .dimension("server.port", 80_u16)
        .dimension("url.full", "http://example.com/")
        .dimension("url.scheme", "http")
        .metric()
}
