// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![deny(missing_docs)]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]

//! `fetch_mio` connects HTTP endpoints on the Arty runtime through `arty_mio` and bridges sockets to Hyper.
//!
//! `arty_mio` is Arty's Mio-based I/O subsystem implementation. It registers
//! nonblocking sockets using the Mio I/O API and this crate bridges them to
//! Hyper's asynchronous I/O traits.
//!
//! [`MioConnector`] accepts `http` and `https` URIs, resolves host names off
//! Arty's asynchronous workers, and races suitable addresses with Happy
//! Eyeballs. It returns the first connection that completes.
//!
//! Every successful connection is a raw, unencrypted [`MioStream`]. Add TLS in
//! the transport layer for `https`; [`fetch_hyper`] can provide that layer.
//! Every outbound connection enables `TCP_NODELAY`.
//! [`MioConnectorOptions`] controls optional receive and send buffer sizes.
//! Unset buffer sizes keep the operating-system defaults.
//!
//! Construct and invoke the connector on the intended Arty worker. Clones keep
//! the current worker attachment without moving existing registrations.
//! Relocating a connector via `ThreadAware` to another worker in the same
//! runtime switches subsequent connections to that worker's driver. A
//! connected [`MioStream`] keeps its registration for its lifetime.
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
