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
//! runtime. Each socket remains registered with the Mio driver to which its
//! [`MioConnector`] was bound when it registered the socket. Moving the
//! connector without relocation does not rebind it, and moving an
//! [`MioStream`] value does not migrate the socket registration. Relocating the
//! connector through `ThreadAware::relocate` rebinds it for future connections.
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
//! Configure [`HyperTransportBuilder`] with the connector and
//! `Spawner::new_arty(context.scheduler().clone())`, then call
//! `.build(tls_backend)` to select the TLS backend and create the transport.
//! See the [`fetch_mio_http_loopback` example] for a complete setup.
//!
//! [`fetch_hyper`]: https://docs.rs/fetch_hyper/latest/fetch_hyper/
//! [`HyperTransportBuilder`]: https://docs.rs/fetch_hyper/latest/fetch_hyper/struct.HyperTransportBuilder.html
//! [`fetch_mio_http_loopback` example]: https://github.com/microsoft/oxidizer/blob/main/crates/fetch_mio/examples/fetch_mio_http_loopback.rs

mod connector;
mod error;
mod stream;

#[cfg(feature = "private-test-util")]
#[doc(hidden)]
pub use connector::benchmark;
pub use connector::{MioConnector, MioConnectorOptions};
pub use stream::MioStream;

#[cfg(test)]
pub(crate) fn manual_driver() -> (arty_mio::MioContext, <arty_mio::MioContext as arty_io_core::IoContext>::Driver) {
    use std::task::Waker;
    use std::thread::current;

    use arty_io_core::{DriverOptions, DriverRole, IoContext};
    use arty_mio::{MioContext, MioOptions};
    use thread_aware::ThreadBuilder;

    let mut context = MioContext::new(MioOptions::default());
    let worker = ThreadBuilder::default().build(current().id());
    let driver = context
        .driver(DriverOptions::new(worker, Waker::noop().clone(), DriverRole::Primary))
        .unwrap();
    (context, driver)
}
