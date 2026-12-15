// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![deny(missing_docs)]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]

//! Provides an Arty Mio TCP connector and Hyper-compatible asynchronous stream
//! for the [`fetch_hyper`] transport.
//!
//! [`MioConnector`] validates `http` and `https` endpoint URIs, resolves
//! host names off Arty's asynchronous workers, and opens nonblocking TCP streams
//! through `arty_mio`. For host names, it interleaves resolved IPv4 and IPv6
//! addresses and dials them with staggered parallel attempts. A connector
//! returns the first successful connection.
//!
//! [`MioConnector`] returns a raw, unencrypted [`MioStream`] for both `http` and
//! `https`. A layer above the connector, such as [`fetch_hyper`], performs TLS
//! negotiation. [`MioConnectorOptions`] configures receive and send buffer
//! sizes and `TCP_NODELAY` through
//! [`SocketOptions`](https://docs.rs/fetch_options/latest/fetch_options/struct.SocketOptions.html).
//! Every option is initially unset, so the operating system chooses the
//! default.
//!
//! Construct and invoke a connector on its intended Arty worker. New
//! registrations prefer the calling worker's driver and fall back to the
//! retained `MioContext` attachment when that worker has no matching active
//! driver. [`MioConnector`] implements `Clone` for Hyper's service model. Cloning preserves the retained context; it does not retarget
//! the clone or move existing registrations. The connector intentionally does
//! not implement `ThreadAware`, the trait for relocating values across threads.
//! Once connected, a [`MioStream`] remains bound to its registration for its
//! entire lifetime.
//!
//! # Examples
//!
//! ```
//! use arty::task::Context;
//! use arty_mio::{MioContext, MioOptions};
//! use fetch_mio::{MioConnector, MioConnectorOptions};
//!
//! fn worker_connector(context: &Context) -> MioConnector {
//!     let io = context.io().context::<MioContext>(&MioOptions::default());
//!     MioConnector::new(
//!         io,
//!         context.scheduler().clone(),
//!         context.clock().clone(),
//!         MioConnectorOptions::default(),
//!     )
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
