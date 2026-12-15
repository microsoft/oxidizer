// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![deny(missing_docs)]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc(html_logo_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/arty/logo.png")]
#![doc(html_favicon_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/arty/favicon.ico")]

//! Mio operating-system readiness integration for the Arty asynchronous runtime.
//!
//! Arty observes readiness notifications and wakes tasks. The caller retains
//! direct ownership of each Mio [`mio::event::Source`](https://docs.rs/mio/latest/mio/event/trait.Source.html) and performs all
//! I/O, framing, retries, and cancellation. This crate provides source
//! registration, readiness delivery, and driver lifecycle integration; it does
//! not provide DNS, framing, TLS, retry policy, or completion-based I/O.
//!
//! # Core types
//!
//! - [`MioContext`] is a cloneable, thread-aware
//!   [`IoContext`](https://docs.rs/arty_io_core/latest/arty_io_core/trait.IoContext.html). It constructs Arty's worker I/O driver.
//!   New registrations prefer the calling Arty worker and otherwise use the
//!   context's retained attachment. Relocation changes only where later
//!   registrations attach.
//! - [`MioOptions`] configures context creation. It can install an
//!   [`observed::Sink`](https://docs.rs/observed/latest/observed/struct.Sink.html) for driver lifecycle and failure telemetry. The default
//!   sink is a no-op, and successful steady-state operations emit no telemetry.
//! - [`Registered`] owns a registered source, exposes its driver-scoped
//!   [`mio::Token`](https://docs.rs/mio/latest/mio/struct.Token.html), provides shared and exclusive source access, and tracks
//!   read and write readiness independently.
//! - [`RegisterError`] represents registration failure, while
//!   [`RegistrationClosed`] represents closure after driver shutdown.
//!
//! Register the desired [`mio::Interest`](https://docs.rs/mio/latest/mio/struct.Interest.html), attempt nonblocking I/O, and poll for
//! readiness after [`std::io::ErrorKind::WouldBlock`] before retrying. Readiness
//! is a progress hint: wakeups can be spurious, and retries can still observe
//! `WouldBlock`. Repeated notifications coalesce into at most one pending hint
//! per direction. Read and write waiters remain independent.
//!
//! Custom [`mio::event::Source`](https://docs.rs/mio/latest/mio/event/trait.Source.html) registration and rollback callbacks
//! run synchronously on the registering thread. Drop-time deregistration, when
//! required, runs synchronously on the dropping thread. These callbacks must
//! finish without waiting for progress from the owning worker, readiness
//! dispatch, later shutdown steps, or synchronous shutdown or drop of the same
//! driver. Shutdown waits for callbacks that are already in progress, closes
//! fresh source access, and permits at most one readiness hint recorded before
//! closure to be consumed per direction. The [`Registered`] value retains
//! source ownership until it is dropped.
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
//!     let mio = context.io().context::<MioContext>(&MioOptions::default());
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
