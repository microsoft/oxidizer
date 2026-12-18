// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![deny(missing_docs)]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]

//! Provides raw TCP connectivity on Arty for the Fetch stack.
//!
//! `fetch_mio` is a private crate intended only for use by `fetch`. Usage in
//! other scenarios is not supported.
//!
//! This crate provides multiplatform raw TCP connectivity on the Arty runtime
//! through `arty_mio` and exposes each connection as a Hyper asynchronous
//! stream. [`MioConnector`] accepts `http` and `https` URIs and connects to DNS
//! names or IP addresses.
//!
//! Every successful connection is a raw, unencrypted [`MioStream`]. Higher
//! layers in `fetch` own TLS, HTTP framing, pooling, and request retry policy;
//! [`fetch_hyper`] provides the Hyper transport and TLS layers.
//!
//! Every outbound connection enables `TCP_NODELAY`.
//! [`MioConnectorOptions`] controls optional receive and send buffer sizes.
//! Unset buffer sizes keep the operating-system defaults.
//!
//! A connector supports `ThreadAware` relocation to another worker in the same
//! runtime. A connected [`MioStream`] stays bound to the Arty worker on which
//! it was created.
//!
//! # Examples
//!
//! ```
//! use arty::task::Context;
//! use arty_mio::{MioContext, MioOptions};
//! use fetch_mio::{MioConnector, MioConnectorOptions};
//!
//! fn worker_connector(context: &Context) -> Result<MioConnector, arty::runtime::Error> {
//!     let io = context
//!         .io()
//!         .context::<MioContext>(|| Ok(MioOptions::default()))?;
//!     Ok(MioConnector::new(
//!         io,
//!         context.scheduler().clone(),
//!         context.clock().clone(),
//!         MioConnectorOptions::default(),
//!     ))
//! }
//! ```
//!
//! Pass the connector and
//! `Spawner::new_arty(context.scheduler().clone())` to [`HyperTransportBuilder`]
//! to integrate it with a transport, then select the TLS backend on that
//! transport.
//!
//! [`fetch_hyper`]: https://docs.rs/fetch_hyper/latest/fetch_hyper/
//! [`HyperTransportBuilder`]: https://docs.rs/fetch_hyper/latest/fetch_hyper/struct.HyperTransportBuilder.html

mod connector;
mod error;
mod stream;

#[cfg(feature = "benchmark")]
#[doc(hidden)]
pub use connector::benchmark;
pub use connector::{MioConnector, MioConnectorOptions};
pub use stream::MioStream;
