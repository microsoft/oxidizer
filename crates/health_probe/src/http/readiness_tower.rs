// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tower service integration for HTTP readiness.
//!
//! Use [`Builder`] to create a [`ReadinessService`]. The service reads the
//! monitor for every request and ignores the request method, URI, headers, and
//! body.
//!
//! # Examples
//!
//! ```
//! # use std::error::Error;
//! #
//! # fn main() -> Result<(), Box<dyn Error>> {
//! # #[cfg(feature = "http-readiness-tower")] {
//! use axum::Router;
//! use axum::body::{Body, to_bytes};
//! use axum::routing::get_service;
//! use health::Aggregator;
//! use health_probe::http::readiness_tower::Builder;
//! use http::{Request, StatusCode};
//! use observed::Sink;
//! use tower::ServiceExt;
//!
//! let aggregator = Aggregator::new(Sink::noop());
//! let monitor = aggregator.monitor();
//!
//! // Create components and retain their publishers in application state.
//!
//! let service = Builder::new(monitor).build();
//! let app = Router::new().route("/health/ready", get_service(service));
//! let response = futures::executor::block_on(
//!     app.oneshot(
//!         Request::builder()
//!             .uri("/health/ready")
//!             .body(Body::empty())?,
//!     ),
//! )?;
//! assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
//! let body = futures::executor::block_on(to_bytes(response.into_body(), usize::MAX))?;
//! assert_eq!(body.as_ref(), b"false");
//! # }
//! # Ok(())
//! # }
//! ```

use std::convert::Infallible;
use std::future::{Ready, ready};
use std::task::{Context, Poll};

use ::http::{Request, Response};
use health::Monitor;
use tower_service::Service as TowerService;

/// Builds a [`ReadinessService`].
#[derive(Debug)]
#[must_use]
#[cfg_attr(docsrs, doc(cfg(feature = "http-readiness-tower")))]
pub struct Builder {
    monitor: Monitor,
}

impl Builder {
    /// Creates a builder that reads readiness from `monitor`.
    // #[gamma::skip(fn_value.default, tag = "unviable", reason = "The required monitor has no valid default readiness source.")]
    pub fn new(monitor: Monitor) -> Self {
        Self { monitor }
    }

    /// Builds the readiness service.
    // #[gamma::skip(fn_value.default, tag = "unviable", reason = "The readiness service requires the configured monitor and has no valid default.")]
    pub fn build(self) -> ReadinessService {
        ReadinessService { monitor: self.monitor }
    }
}

/// A Tower service that reports current readiness.
///
/// Create this service with [`Builder`].
#[derive(Clone, Debug)]
#[must_use]
#[cfg_attr(docsrs, doc(cfg(feature = "http-readiness-tower")))]
pub struct ReadinessService {
    monitor: Monitor,
}

impl ReadinessService {
    fn response(&self) -> Response<String> {
        super::readiness(self.monitor.health(), str::to_owned)
    }
}

impl<B> TowerService<Request<B>> for ReadinessService {
    type Response = Response<String>;
    type Error = Infallible;
    type Future = Ready<Result<Self::Response, Self::Error>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _request: Request<B>) -> Self::Future {
        ready(Ok(self.response()))
    }
}
