// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![deny(missing_docs)]
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]

//! Arty Mio connector for [`fetch_hyper`].
//!
//! [`MioConnector`] resolves HTTP and HTTPS endpoint addresses and opens
//! nonblocking TCP streams through [`arty_mio`]. The result is a raw TCP stream.
//! This crate does not create an already-secured HTTPS connection.
//! [`MioStream`] implements [`fetch_hyper::HyperIo`].
//!
//! Construct and use one connector on each Arty worker that needs a connector.
//! Existing streams keep their original registration. The connector is
//! cloneable for Hyper, but it does not implement `ThreadAware`.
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

mod connector;
mod error;
mod stream;

#[cfg(feature = "benchmark")]
#[doc(hidden)]
pub use connector::benchmark;
pub use connector::{MioConnector, MioConnectorOptions};
pub use stream::MioStream;
