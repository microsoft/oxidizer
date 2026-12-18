// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(
    all(coverage_nightly, any(test, feature = "futures-stream", feature = "test-util")),
    feature(coverage_attribute)
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

//! Asynchronous I/O abstractions expressed via [`bytesbuf`] types.
//!
//! The crate root exposes only the core traits and error type:
//!
//! * [`Read`] — asynchronous byte sources reading into [`BytesBuf`](bytesbuf::BytesBuf).
//! * [`Write`] — asynchronous byte sinks writing [`BytesView`](bytesbuf::BytesView).
//! * [`Error`] — error type used by extension helpers and dynamic-dispatch wrappers.
//!
//! Specialized functionality lives in thematic submodules:
//!
//! * [`ext`] — universal convenience extension traits ([`ReadExt`](ext::ReadExt),
//!   [`WriteExt`](ext::WriteExt), [`ReadInspectDecision`](ext::ReadInspectDecision)).
//! * [`dynamic`] — dyn-compatible traits ([`DynRead`](dynamic::DynRead),
//!   [`DynWrite`](dynamic::DynWrite), [`DynReadWrite`](dynamic::DynReadWrite)) and
//!   zero-allocation steady-state handles ([`DynReader`](dynamic::DynReader),
//!   [`DynWriter`](dynamic::DynWriter), [`DynStream`](dynamic::DynStream)).
//! * `futures` *(feature `futures-stream`)* — `futures::Stream` adapter.
//! * `testing` *(feature `test-util`)* — deterministic in-memory test fakes.
//!
//! [`bytesbuf`]: https://docs.rs/bytesbuf

#![doc(html_logo_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/bytesbuf_io/logo.png")]
#![doc(html_favicon_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/bytesbuf_io/favicon.ico")]

mod dyn_io;
mod error;
mod read;
mod read_ext;
#[cfg(any(test, feature = "futures-stream"))]
mod read_futures;
mod write;
mod write_ext;

pub use error::Error;
pub use read::Read;
pub use write::Write;

/// Universal convenience extension traits for [`Read`] and [`Write`].
pub mod ext {
    pub use crate::read_ext::{ReadExt, ReadInspectDecision};
    pub use crate::write_ext::WriteExt;
}

/// Dynamic dispatch (`dyn`) traits and type-erased handles.
///
/// Provides boxed-future traits and zero-allocation steady-state handles for
/// [`Read`] and [`Write`].
pub mod dynamic {
    pub use crate::dyn_io::{BoxFuture, DynRead, DynReadWrite, DynReader, DynStream, DynWrite, DynWriter};
}

/// Adapters integrating [`Read`] with the `futures` ecosystem.
#[cfg(any(test, feature = "futures-stream"))]
#[cfg_attr(docsrs, doc(cfg(feature = "futures-stream")))]
pub mod futures {
    pub use crate::read_futures::ReadAsFuturesStream;
}

#[cfg(any(test, feature = "test-util"))]
pub mod testing;
