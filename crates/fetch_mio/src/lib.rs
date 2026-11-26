// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![deny(missing_docs)]
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]

//! Arty Mio connector for [`fetch_hyper`].
//!
//! [`MioConnector`] resolves HTTP endpoints and opens nonblocking Mio TCP
//! streams through [`arty_mio`]. [`MioStream`] implements
//! [`fetch_hyper::HyperIo`].
//!
//! Create one connector for each Arty worker that uses Fetch. The
//! [`arty_mio::MioContext`] value assigned to that worker registers each new
//! stream. The connector is cloneable for Hyper, but it does not implement
//! `ThreadAware`.
//!
//! Get the scheduler with `context.scheduler()`. Pass one clone to
//! [`MioConnector::new`] and another clone to
//! [`anyspawn::Spawner::new_arty`]. Get `MioContext` through `context.io()` and
//! pass it to `MioConnector::new`.
//!
//! ```
//! use anyspawn::Spawner;
//! use arty::task::Context;
//! use arty_mio::{MioContext, MioOptions};
//! use fetch_mio::{MioConnector, MioConnectorOptions};
//!
//! fn worker_transport_parts(context: &Context) -> (MioConnector, Spawner) {
//!     let io = context.io().context::<MioContext>(&MioOptions::default());
//!     let connector = MioConnector::new(
//!         io,
//!         context.scheduler().clone(),
//!         context.clock().clone(),
//!         MioConnectorOptions::default(),
//!     );
//!     let spawner = Spawner::new_arty(context.scheduler().clone());
//!     (connector, spawner)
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
