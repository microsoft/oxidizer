// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(
    all(coverage_nightly, any(test, feature = "futures-stream", feature = "test-util")),
    feature(coverage_attribute)
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

//! Asynchronous I/O traits and adapters for [`bytesbuf`] byte sequences.
//!
//! * [`Read`] reads byte sequences asynchronously into [`BytesBuf`](bytesbuf::BytesBuf).
//! * [`Write`] writes immutable [`BytesView`](bytesbuf::BytesView) byte sequences asynchronously.
//! * [`Error`] reports errors from extension methods and dynamic-dispatch wrappers.
//! * [`ext`] provides convenience methods ([`ReadExt`](ext::ReadExt), [`WriteExt`](ext::WriteExt)).
//! * [`dynamic`] provides dyn-compatible traits ([`DynRead`](dynamic::DynRead),
//!   [`DynWrite`](dynamic::DynWrite), [`DynReadWrite`](dynamic::DynReadWrite)) and
//!   owned type-erased handles ([`DynReader`](dynamic::DynReader),
//!   [`DynWriter`](dynamic::DynWriter), [`DynStream`](dynamic::DynStream)).
//! * `futures` *(feature `futures-stream`)* adapts [`Read`] into a `futures::Stream`.
//! * `testing` *(feature `test-util`)* provides deterministic in-memory test fakes.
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
