// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Test-only constructors for [`HttpClient`].
//!
//! These methods create clients that use a fake handler without network I/O. They require
//! `test-util` outside test builds.
//!
//! This module re-exports [`FakeHandler`] for canned responses.

use bytesbuf::mem::{MemoryShared, OpaqueMemory};
#[doc(no_inline)]
pub use http_extensions::FakeHandler;
use http_extensions::HttpBodyBuilder;
use observed::Sink;
use thread_aware::ThreadAware;
use tick::{Clock, ClockControl};

use crate::custom::{CustomContext, CustomDeps, Isolation, TelemetryLabels};
use crate::handlers::TransportHandler;
use crate::{HttpClient, HttpClientBuilder};

/// Dependencies for fake HTTP operations.
///
/// Fake clients require a clock and an `observed` sink. `FakeDeps::default()` and
/// `FakeDeps::from(&clock)` use [`Sink::noop()`](Sink::noop), which drops every event.
#[derive(Debug, Clone, ThreadAware)]
pub struct FakeDeps {
    /// Clock for testing time-based operations.
    pub clock: Clock,
    /// Memory provider for fake HTTP body allocations.
    pub memory: OpaqueMemory,
    /// Sink for `observed` telemetry.
    pub sink: Sink,
}

impl Default for FakeDeps {
    fn default() -> Self {
        Self::with_clock(&ClockControl::new().to_clock(), Sink::noop())
    }
}

impl From<&Clock> for FakeDeps {
    fn from(clock: &Clock) -> Self {
        Self::with_clock(clock, Sink::noop())
    }
}

impl FakeDeps {
    /// Creates fake-client dependencies with application-owned test resources.
    #[must_use]
    pub fn new(clock: &Clock, memory: impl MemoryShared, sink: Sink) -> Self {
        Self {
            clock: clock.clone(),
            memory: OpaqueMemory::new(memory),
            sink,
        }
    }

    /// Creates demo fake-client dependencies with the shared test memory provider.
    #[must_use]
    pub fn with_clock(clock: &Clock, sink: Sink) -> Self {
        Self::new(clock, HttpBodyBuilder::new_fake(), sink)
    }
}

impl HttpClient {
    /// Creates an HTTP client builder with a fake handler.
    ///
    /// Unlike [`HttpClient::new_fake`], this method returns a builder for more configuration.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[cfg(feature = "test-util")]
    /// # use std::time::Duration;
    /// # #[cfg(feature = "test-util")]
    /// # use fetch::HttpClient;
    /// # #[cfg(feature = "test-util")]
    /// # use fetch::fake::FakeDeps;
    /// # #[cfg(feature = "test-util")]
    /// # use http::StatusCode;
    /// # #[cfg(not(feature = "test-util"))] fn main() {}
    /// # #[cfg(feature = "test-util")]
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let client = HttpClient::builder_fake(StatusCode::NOT_FOUND, FakeDeps::default())
    ///     .connect_timeout(Duration::from_millis(100))
    ///     .insecure_allow_http()
    ///     .build();
    ///
    /// let response = client.get("http://test-url.local").fetch().await?;
    /// assert_eq!(response.status(), StatusCode::NOT_FOUND);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// This method requires `test-util` outside test builds.
    pub fn builder_fake(handler: impl Into<FakeHandler>, deps: impl Into<FakeDeps>) -> HttpClientBuilder {
        let deps = deps.into();
        let handler = handler.into();

        // Pass FakeHandler through CustomDeps::extras and clone it for each pool slot.
        Self::builder_custom_internal(
            TelemetryLabels {
                runtime: crate::constants::FAKE_RUNTIME_NAME.into(),
                transport: crate::constants::FAKE_TRANSPORT_NAME.into(),
                io: crate::constants::FAKE_IO_NAME.into(),
            },
            move |cx: CustomContext<FakeHandler>| TransportHandler::new(cx.extras),
            Isolation::Shared,
            CustomDeps {
                clock: deps.clock,
                memory: deps.memory,
                sink: deps.sink,
                extras: handler,
            },
        )
    }

    /// Creates an HTTP client that returns fake responses.
    ///
    /// The client permits HTTP and uses the minimal pipeline. It performs no network I/O.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[cfg(feature = "test-util")]
    /// # use fetch::HttpClient;
    /// # #[cfg(feature = "test-util")]
    /// # use http::StatusCode;
    /// # #[cfg(not(feature = "test-util"))] fn main() {}
    /// # #[cfg(feature = "test-util")]
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// // Always return one status code.
    /// let client = HttpClient::new_fake(StatusCode::OK);
    ///
    /// // Send a request without network I/O.
    /// let response = client.get("https://example.com").fetch().await?;
    /// assert_eq!(response.status(), StatusCode::OK);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// This method requires `test-util` outside test builds.
    pub fn new_fake(handler: impl Into<FakeHandler>) -> Self {
        Self::builder_fake(handler, FakeDeps::default())
            .insecure_allow_http()
            .minimal_pipeline()
            .build()
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::time::{Duration, SystemTime};

    use http::StatusCode;
    use http_extensions::FakeHandler;

    use super::FakeDeps;
    use crate::HttpClient;
    use crate::pipeline::Pipeline;

    #[test]
    fn ctor_fake_ok() {
        futures::executor::block_on(async {
            let client = HttpClient::new_fake(StatusCode::INTERNAL_SERVER_ERROR);

            let response = client.get("http://example.com").fetch().await.unwrap();

            assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
            assert!(matches!(client.pipeline(), Pipeline::Minimal(_)));
        });
    }

    #[test]
    fn test_builder_fake_with_custom_options() {
        futures::executor::block_on(async {
            let client = HttpClient::builder_fake(StatusCode::IM_A_TEAPOT, FakeDeps::default())
                .connect_timeout(Duration::from_millis(100))
                .insecure_allow_http()
                .minimal_pipeline()
                .build();

            let response = client.get("http://test-url.local").fetch().await.unwrap();
            assert_eq!(response.status(), StatusCode::IM_A_TEAPOT);
        });
    }

    #[test]
    fn fake_builder_no_clock() {
        let _client = HttpClient::builder_fake(FakeHandler::never_completes(), FakeDeps::default())
            .custom_pipeline(|root, ctx| {
                let dbg = format!("{:?}", ctx.clock());
                assert!(dbg.contains("kind: \"controlled\""));
                root
            })
            .build();
    }

    #[test]
    fn fake_builder_custom_clock() {
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let clock = tick::ClockControl::new_at(time).to_clock();

        let _client = HttpClient::builder_fake(FakeHandler::never_completes(), &clock)
            .custom_pipeline(move |root, ctx| {
                assert_eq!(ctx.clock().system_time(), time);
                root
            })
            .build();
    }
}
