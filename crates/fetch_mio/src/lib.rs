// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![deny(missing_docs)]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]

//! Arty Mio connector for the [`fetch_hyper`] transport.
//!
//! [`MioConnector`] resolves HTTP and HTTPS endpoint addresses and opens
//! nonblocking TCP streams through [`arty_mio`]. The result is a raw TCP stream.
//! This crate does not create an already-secured HTTPS connection.
//! [`MioStream`] implements the Hyper I/O contracts consumed by `fetch_hyper`.
//!
//! Construct and use one connector on each Arty worker that needs a connector.
//! Cloning a connector preserves its retained Mio context, so a clone does not
//! change the worker attachment or move existing registrations. Existing
//! streams keep their original registration. The connector is cloneable for
//! Hyper, but it does not implement `ThreadAware`, the trait for relocating a
//! value after a runtime moves it to another thread.
//!
//! The connector can request receive and send buffer sizes and `TCP_NODELAY`.
//! Unset options leave the choice to the operating system.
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
//! To issue HTTP requests, pass this connector and
//! `Spawner::new_arty(context.scheduler().clone())` to [`HyperTransportBuilder`],
//! then build the transport with the selected TLS backend.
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
