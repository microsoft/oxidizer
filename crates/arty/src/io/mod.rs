// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Connecting I/O libraries to Arty.
//!
//! An I/O context gives an I/O library access to its driver, and the driver processes the I/O
//! requests of that library. I/O libraries implement [`IoContext`](arty_io_core::IoContext) and
//! [`Driver`](arty_io_core::Driver) from `arty_io_core`, and must add that crate as a direct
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
//! # use arty::io::Io;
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
//! #     context: ExampleIo,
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
//! A context can need inputs such as a memory provider, a clock, or credentials. The library
//! accepts them through its own builder as application-level values, such as `OpaqueMemory`,
//! instead of exposing [`IoContext::ContextOptions`](arty_io_core::IoContext::ContextOptions).
//! The builder keeps the [`Io`] and the other dependencies. When it builds the endpoint, it
//! passes a provider that assembles the context options to [`context`](Io::context). Arty calls
//! the provider only if it needs to initialize the context. The provider returns
//! options or a boxed error. An options error does not stop the runtime, claim a
//! driver role, or cache failure. A later call can try again. A driver creation
//! error stops the runtime.
//!
//! # Driver roles
//!
//! The driver for the first context type registered in the runtime is
//! [`Primary`](arty_io_core::DriverRole::Primary). It can wait for I/O.
//! Drivers for later context types are
//! [`Secondary`](arty_io_core::DriverRole::Secondary). They must not wait for I/O.
//! [`Io::context`] creates each context type once per runtime.
//! The first successful initialization determines the context's options.
//! Arty skips the options provider when it reuses the initialized context.
//! Each worker creates its driver when it first requests that context.
//!
//! The [I/O guide](https://github.com/microsoft/oxidizer/blob/main/crates/arty/docs/IO.md)
//! describes cross-thread access, failures, and shutdown.

mod driver_host;
mod handle;

pub(crate) use driver_host::RuntimeDriverHost;
pub use handle::Io;
