// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![deny(missing_docs)]

//! Readiness adapters for [`health`](https://docs.rs/process_health/latest/health/).
//!
//! The TCP adapter listens on a dedicated port after it observes
//! [`health::Health::Healthy`](https://docs.rs/process_health/latest/health/?search=Health::Healthy).
//! It closes the port after it observes another state. The HTTP adapter reads a
//! [`health::Monitor`](https://docs.rs/process_health/latest/health/?search=Monitor) for each
//! request. A healthy process returns status `200 OK` with the JSON body `true`. A degraded or
//! unhealthy process returns `503 Service Unavailable` with the JSON body `false`. Responses
//! contain no component details and disable caching.
//!
//! # Features
//!
//! - `http-readiness-tower` enables the Tower readiness service.
//! - `tcp-readiness-tokio` enables the Tokio TCP readiness server.
//!
//! No features are enabled by default.
//!
//! # HTTP usage
//!
//! Create a monitor and build a Tower service. The application owns the route
//! and HTTP method selection.
//!
//! ```
//! # fn main() {
//! # #[cfg(feature = "http-readiness-tower")] {
//! use axum::Router;
//! use axum::routing::get_service;
//! use health::Aggregator;
//! use health_probe::http::readiness_tower::Builder;
//! use observed::Sink;
//!
//! let aggregator = Aggregator::new(Sink::noop());
//! let monitor = aggregator.monitor();
//!
//! // Create components and retain their publishers in application state.
//!
//! let readiness = Builder::new(monitor).build();
//! let app = Router::new().route("/health/ready", get_service(readiness));
//! # let _: Router = app;
//! # }
//! # }
//! ```
//!
//! # TCP usage
//!
//! Create a component publisher and retain it in application state. Poll the readiness server
//! beside the application future so an initial bind error stops the process.
//!
//! ```no_run
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! # #[cfg(feature = "tcp-readiness-tokio")] {
//! # tokio::runtime::Runtime::new()?.block_on(async {
//! use health::{Aggregator, Health};
//! use health_probe::tcp::readiness_tokio;
//! use observed::Sink;
//! use tick::Clock;
//!
//! let aggregator = Aggregator::new(Sink::noop());
//! let startup = aggregator.component("startup");
//! let mut publisher = startup.publisher_with(Health::Unhealthy, [("phase", "starting")]);
//! let monitor = aggregator.monitor();
//!
//! let readiness =
//!     readiness_tokio::Builder::new(monitor, "0.0.0.0:8081".parse()?, Clock::new_tokio()).serve();
//!
//! // Initialization succeeded.
//! publisher.publish(Health::Healthy, [("phase", "running")]);
//!
//! let application = async {
//!     // Run the application until shutdown.
//!     std::future::pending::<()>().await;
//! };
//!
//! tokio::select! {
//!     result = readiness => result?,
//!     () = application => {}
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! # })?;
//! # }
//! # Ok(())
//! # }
//! ```

#[cfg(any(test, feature = "http-readiness-tower"))]
pub mod http;

#[cfg(any(test, feature = "tcp-readiness-tokio"))]
pub mod tcp;
