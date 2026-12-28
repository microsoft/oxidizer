// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Connecting I/O libraries to Arty.
//!
//! An I/O context connects a library to its runtime-integrated driver. I/O
//! libraries implement [`IoContext`](arty_io_core::IoContext) and
//! [`Driver`](arty_io_core::Driver) from `arty_io_core`, which must be a direct
//! dependency.
//!
//! # Use an I/O library
//!
//! An I/O library accepts an [`Io`] from the application, and exposes its endpoint or client, not
//! its context. The library gets the context from the `Io` internally, so that the context
//! relocates with the Arty worker:
//!
//! ```
//! # use std::task::Waker;
//! # use arty::core::{Thread, ThreadAware};
//! # use arty::io::{ContextHandle, Io};
//! # use arty::runtime::Error;
//! # use arty::task::Context;
//! # use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, IoContext};
//! # #[derive(Clone)]
//! # struct ExampleIo;
//! # impl ExampleIo {
//! #     fn submit(&self, _request: &str) {}
//! # }
//! # impl ThreadAware for ExampleIo {
//! #     fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
//! # }
//! # impl IoContext for ExampleIo {
//! #     type ContextOptions = ();
//! #     type Driver = ExampleDriver;
//! #
//! #     fn new((): Self::ContextOptions) -> Self {
//! #         Self
//! #     }
//! #
//! #     fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
//! #         Ok(ExampleDriver)
//! #     }
//! # }
//! # struct ExampleDriver;
//! # impl Driver for ExampleDriver {
//! #     fn waker(&self) -> Waker {
//! #         Waker::noop().clone()
//! #     }
//! #
//! #     fn execute_cycle(&mut self, _cycle: &mut Cycle) -> Result<(), DriverError> {
//! #         Ok(())
//! #     }
//! #
//! #     fn shutdown(self) -> Result<(), DriverError> {
//! #         Ok(())
//! #     }
//! # }
//! # struct ExampleEndpoint {
//! #     context: ContextHandle<ExampleIo>,
//! # }
//! # impl ExampleEndpoint {
//! #     fn new(io: &Io) -> Result<Self, Error> {
//! #         Ok(Self { context: io.context::<ExampleIo>(|| Ok(()))? })
//! #     }
//! #
//! #     fn submit(&self, request: &str) {
//! #         self.context.submit(request);
//! #     }
//! # }
//! # #[cfg(all(feature = "macros", feature = "rt"))]
//! #[arty::main]
//! async fn main(cx: Context) -> Result<(), Error> {
//!     ExampleEndpoint::new(cx.io())?.submit("request");
//!     Ok(())
//! }
//! # #[cfg(not(all(feature = "macros", feature = "rt")))] fn main() {}
//! ```
//!
//! # Library configuration
//!
//! A context may need application-level inputs such as a memory provider, a
//! clock, or credentials. The library accepts those values through its own
//! builder rather than exposing
//! [`IoContext::ContextOptions`](arty_io_core::IoContext::ContextOptions).
//! The builder keeps the [`Io`] and its other dependencies, then supplies an
//! options provider when it creates the endpoint.
//!
//! Each context type has at most one initialization attempt in a runtime. The
//! request that starts that attempt supplies its options provider. If the
//! provider returns an error, Arty keeps that error as the source of the
//! resulting [`Error`](crate::runtime::Error). The error is non-fatal for the
//! runtime: that I/O driver is unavailable, and the context type stays
//! unavailable for the runtime's lifetime without claiming the primary driver
//! role. Concurrent waiters and later callers fail without running their
//! options providers. The runtime remains available for other tasks and other
//! I/O context types.
//!
//! Once the options provider succeeds, the runtime has committed to providing
//! that I/O service. Failure to create or operate a worker's driver is fatal,
//! so Arty shuts down the runtime. Options provider and context constructor
//! panics also prevent another initialization attempt without claiming the
//! primary driver role, while the panic itself follows the runtime's panic
//! handling rules (see [`TaskPanic`](crate::runtime::hook::TaskPanic) and the
//! [panic guide](https://github.com/microsoft/oxidizer/blob/main/crates/arty/docs/PANICS.md)).
//!
//! # Driver roles
//!
//! The first context type whose shared context is successfully published as
//! ready receives the [`Primary`](arty_io_core::DriverRole::Primary) role. It
//! can wait for I/O. Starting initialization does not reserve the role.
//! Publication happens before Arty creates a worker-local driver. Drivers for
//! later context types are
//! [`Secondary`](arty_io_core::DriverRole::Secondary). They must not wait for I/O.
//! [`Io::context`] creates each context type once per runtime. A successful
//! request that starts initialization determines its options, and Arty reuses
//! the context without running later options providers. Each worker creates
//! its driver when it first requests that context.
//!
//! The [I/O guide](https://github.com/microsoft/oxidizer/blob/main/crates/arty/docs/IO.md)
//! describes cross-thread access, failures, and shutdown.

mod driver_host;
mod handle;

pub(crate) use driver_host::RuntimeDriverHost;
pub use handle::{ContextHandle, Io};
