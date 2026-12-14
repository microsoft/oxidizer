// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![deny(missing_docs)]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc(html_logo_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/arty/logo.png")]
#![doc(html_favicon_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/arty/favicon.ico")]

//! Mio I/O integration for the Arty runtime.
//!
//! [`MioContext`] selects the Arty worker that observes a new source.
//! [`MioContext::register`] returns one [`Registered`] value that owns the
//! source. Custom [`Source`](mio::event::Source) registration callbacks run on
//! the registration calling thread. If deregistration is needed, it runs on the
//! dropping thread. The source callbacks must finish without waiting for work
//! on the selected worker, later shutdown steps, or synchronous shutdown of
//! the same driver. Shutdown waits for these callbacks, including registration
//! rollback and drop-time deregistration.
//!
//! [`MioContext::register`] returns [`RegisterError`] when registration fails.
//! [`Registered`] provides shared and exclusive source access. Read and write
//! readiness use separate poll methods. Readiness is a hint after an I/O
//! operation returns `io::ErrorKind::WouldBlock`. Shutdown closes fresh source
//! access, but the `Registered` owner retains the source.
//!
//! # Example
//!
//! ```no_run
//! use std::io;
//!
//! use arty::task::Context;
//! use arty_mio::{MioContext, MioOptions};
//! use mio::Interest;
//! use mio::net::UdpSocket;
//!
//! async fn receive(context: &Context, socket: UdpSocket) -> io::Result<()> {
//!     let io = context.io().context::<MioContext>(&MioOptions::default());
//!     let mut registration = io
//!         .register(socket, Interest::READABLE)
//!         .map_err(io::Error::other)?;
//!     // This example expects one-byte datagrams.
//!     let mut buffer = [0; 1];
//!
//!     loop {
//!         match registration
//!             .source_mut()
//!             .map_err(io::Error::other)?
//!             .recv_from(&mut buffer)
//!         {
//!             Ok((length, _)) => {
//!                 println!("received {length} bytes: {:?}", &buffer[..length]);
//!                 return Ok(());
//!             }
//!             Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
//!                 std::future::poll_fn(|context| registration.poll_read_ready(context))
//!                     .await
//!                     .map_err(io::Error::other)?;
//!             }
//!             Err(error) => return Err(error),
//!         }
//!     }
//! }
//! ```

pub use context::MioContext;
pub use driver::MioDriver;
pub use error::{RegisterError, RegistrationClosed};
pub use options::MioOptions;
pub use registration::Registered;

mod context;
mod driver;
mod error;
mod options;
mod registration;
mod telemetry;
mod worker;
