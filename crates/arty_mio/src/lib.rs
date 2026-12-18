// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![deny(missing_docs)]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc(html_logo_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/arty/logo.png")]
#![doc(html_favicon_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/arty/favicon.ico")]

//! `arty_mio` implements an I/O subsystem for the Arty asynchronous runtime using the Mio I/O API.
//!
//! `arty_mio` is a low-level building block intended to sit behind higher-level
//! I/O endpoints rather than be called directly by application tasks. It
//! intentionally exposes [`MioContext`] and [`MioOptions`] directly so I/O
//! library authors can retrieve the runtime context and register a Mio
//! [`Source`](https://docs.rs/mio/latest/mio/event/trait.Source.html) without
//! wrapping its I/O methods. The caller owns the source, attempts each I/O
//! operation, and waits for readiness before a retry. The crate handles source
//! registration and readiness delivery.
//!
//! # Core types
//!
//! - [`MioContext`] creates and locates a worker driver, then registers sources
//!   with that driver.
//! - [`MioOptions`] configures the context, including its telemetry
//!   [`Sink`](https://docs.rs/observed/latest/observed/struct.Sink.html).
//! - [`Registered`] owns a registered source and lets a task wait for read or
//!   write readiness.
//! - [`RegisterError`] reports registration failures.
//!   [`RegistrationClosed`] reports driver shutdown on source borrows and
//!   readiness waits.
//!
//! Register the source with the required
//! [`Interest`](https://docs.rs/mio/latest/mio/struct.Interest.html), attempt the I/O operation, and wait for the matching
//! readiness after [`std::io::ErrorKind::WouldBlock`]. Readiness is only a
//! progress hint. A retry can also return `WouldBlock`. Read and write
//! readiness track independent waiters; readiness methods require `&mut self`,
//! so only one waiter can be active on a registration at a time through the
//! async methods, while direct polling can interleave read and write waits.
//!
//! Custom Mio source callbacks must not wait for progress from the associated
//! worker. The driver invokes registration callbacks on the registering thread
//! and invokes deregistration callbacks when the registration is dropped.
//! During shutdown, new registrations fail and existing registrations become
//! closed. A source borrow that already exists remains valid for its Rust
//! lifetime.
//!
//! # Examples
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
//!     let mio = context
//!         .io()
//!         .context::<MioContext>(|| Ok(MioOptions::default()))
//!         .map_err(io::Error::other)?;
//!     let mut registration = mio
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
//!                 registration.read_ready().await.map_err(io::Error::other)?;
//!             }
//!             Err(error) => return Err(error),
//!         }
//!     }
//! }
//! ```

pub use context::MioContext;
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
