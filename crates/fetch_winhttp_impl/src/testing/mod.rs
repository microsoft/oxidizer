// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Localhost fixtures for exercising the transport out of process.
//!
//! `TestServer` serves plaintext or TLS traffic over TCP, negotiating HTTP/1.1
//! or HTTP/2; `Http3Server` serves HTTP/3 over QUIC. Both are scripted with
//! `ResponsePlan` values and observed through a `ServerSnapshot`. `ResetServer`
//! serves nothing and resets every connection it accepts, which is how the
//! transport's connection-failure path is reached. No fixture depends on
//! wall-clock time: a plan that must stay in flight stalls indefinitely and is
//! aborted at shutdown.
//!
//! The module is not part of any supported API. It is reached only through the
//! `private-test-util` feature, which `fetch_winhttp` turns on in its own
//! dev-dependency on this crate, so the integration tests, benchmarks and
//! examples that drive these fixtures can live beside the public API they
//! exercise. See
//! [`docs/private-test-utils.md`](https://github.com/microsoft/oxidizer/blob/main/docs/private-test-utils.md).

#![expect(
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::unwrap_used,
    reason = "fixture code: a failed assumption should abort the run, and its panics are not a contract"
)]

mod http3_server;
mod recording;
mod reset_server;
mod server;
mod startup;

use std::future::poll_fn;
use std::io::Read as _;
use std::pin::Pin;
use std::sync::LazyLock;
use std::time::Duration;

use bytesbuf::mem::{GlobalPool, OpaqueMemory};
use fetch::{HttpBodyBuilder, HttpClient, HttpClientBuilder};
use http::{HeaderMap, Version};
use http_body::Body as _;
pub use http3_server::Http3Server;
use observed::Sink;
pub use recording::{RecordedRequest, ResponseFrame, ResponsePlan, ResponseScript, ServerSnapshot};
pub use reset_server::ResetServer;
pub use server::TestServer;
use tick::Clock;

use crate::{HttpClientWinHttpExt as _, WinHttpDeps, WinHttpTlsConfig};

/// Supplies the one general-purpose provider for WinHTTP test support.
pub(crate) static MEMORY: LazyLock<GlobalPool> = LazyLock::new(GlobalPool::new);

/// A client built over the WinHTTP transport, paired with its body builder.
///
/// The body builder is returned alongside the client because response body
/// options are applied per request rather than at client build time.
#[derive(Debug)]
pub struct TestClient {
    /// The client under test.
    pub client: HttpClient,
    /// Builds the response body options each request is issued with.
    pub body_builder: HttpBodyBuilder,
}

/// Builds a ready-to-use client over the WinHTTP transport.
///
/// An empty `versions` slice leaves protocol selection to the `fetch` default.
/// The connect timeout is unbounded so a fixture is never decided by wall-clock
/// time; callers supply the clock so tests can freeze it while examples drive a
/// real runtime clock.
pub fn client(versions: &[Version], tls: WinHttpTlsConfig, clock: Clock) -> TestClient {
    let (builder, body_builder) = client_builder(versions, tls, clock);

    TestClient {
        client: builder.build(),
        body_builder,
    }
}

/// Builds an unfinished client, for callers that need to configure it further.
///
/// Plain HTTP is allowed so a fixture can be reached without TLS.
pub fn client_builder(versions: &[Version], tls: WinHttpTlsConfig, clock: Clock) -> (HttpClientBuilder, HttpBodyBuilder) {
    let memory: OpaqueMemory = MEMORY.clone().into();
    let body_builder = HttpBodyBuilder::new(memory.clone(), &clock);
    let deps = WinHttpDeps::builder(clock, memory, Sink::noop()).tls(tls).build();
    let mut builder = HttpClient::builder_winhttp(deps)
        .insecure_allow_http()
        .connect_timeout(Duration::MAX)
        .minimal_pipeline();
    if !versions.is_empty() {
        builder = builder.supported_http_versions(versions);
    }

    (builder, body_builder)
}

/// Drains a response body frame by frame, separating the data from the trailer section.
///
/// `HttpBody::into_bytes` and `into_text` discard trailers, so any test that asserts on a trailer
/// section has to poll the frames itself.
pub async fn collect_frames(mut body: fetch::HttpBody) -> (Vec<u8>, Option<HeaderMap>) {
    let mut data = Vec::new();
    let mut trailers = None;

    while let Some(frame) = poll_fn(|context| Pin::new(&mut body).poll_frame(context)).await {
        let frame = frame.unwrap();
        match frame.into_data() {
            Ok(mut bytes) => {
                bytes.read_to_end(&mut data).unwrap();
            }
            Err(frame) => trailers = Some(frame.into_trailers().unwrap()),
        }
    }

    (data, trailers)
}

async fn stop_connections(connections: &mut tokio::task::JoinSet<()>) {
    // #[gamma::skip(stmt.delete_call, tag = "resource", reason = "Nov 4 SARIF 18bb869c9606 timed out while joining connection tasks whose abort call was deleted")]
    connections.abort_all();
    while connections.join_next().await.is_some() {}
}

#[cfg(test)]
mod gamma_round2 {
    use super::*;

    struct GammaTaskDrop(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    impl Drop for GammaTaskDrop {
        fn drop(&mut self) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[tokio::test]
    #[cfg_attr(
        all(miri, windows),
        ignore = "native Windows tests cover fixture task shutdown; Tokio runtime initialization uses IOCP"
    )]
    async fn gamma_round2_connection_shutdown_aborts_and_joins_every_task() {
        let drops = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..3 {
            let probe = GammaTaskDrop(std::sync::Arc::clone(&drops));
            tasks.spawn(async move {
                let _probe = probe;
                std::future::pending::<()>().await;
            });
        }
        stop_connections(&mut tasks).await;
        assert!(tasks.is_empty());
        assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[test]
    fn gamma_round2_fixture_builder_sets_only_explicit_http_versions() {
        for (versions, expected) in [
            (vec![], vec![Version::HTTP_11, Version::HTTP_2]),
            (vec![Version::HTTP_3], vec![Version::HTTP_3]),
        ] {
            let (builder, _) = client_builder(&versions, WinHttpTlsConfig::default(), Clock::new_frozen());
            assert!(format!("{builder:?}").contains(&format!("supported_http_versions: {expected:?}")));
        }
    }
}
