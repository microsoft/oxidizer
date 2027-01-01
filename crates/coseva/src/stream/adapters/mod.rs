// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Convenience adapters built on top of [`crate::stream`].
//!
//! - [`SliceReader`]: zero-copy reader over an in-memory `&[u8]` or `&str`.
#![cfg_attr(
    any(test, feature = "std"),
    doc = "- [`IoReader`] *(requires `std`)*: streaming reader over any [`std::io::Read`]."
)]
#![cfg_attr(
    not(any(test, feature = "std")),
    doc = "- `IoReader` *(requires `std`)*: streaming reader over any `std::io::Read`."
)]
//! - [`BytesWriter`]: in-memory writer collecting output as
//!   [`BytesView`](https://docs.rs/bytesbuf/latest/bytesbuf/struct.BytesView.html),
//!   `Vec<u8>`, or `String`.
#![cfg_attr(
    any(test, feature = "std"),
    doc = "- [`IoWriter`] *(requires `std`)*: streaming writer over any [`std::io::Write`] with recoverable destination I/O errors."
)]
#![cfg_attr(
    not(any(test, feature = "std")),
    doc = "- `IoWriter` *(requires `std`)*: streaming writer over any `std::io::Write` with recoverable destination I/O errors."
)]

mod bytes_writer;
#[cfg(any(test, feature = "std"))]
mod io_reader;
#[cfg(any(test, feature = "std"))]
mod io_writer;
mod slice_reader;

#[doc(inline)]
pub use bytes_writer::{BytesWriter, PendingBytesRecord};
#[cfg(any(test, feature = "std"))]
#[doc(inline)]
pub use io_reader::IoReader;
#[cfg(any(test, feature = "std"))]
pub(crate) use io_writer::open_append_path;
#[cfg(any(test, feature = "std"))]
#[doc(inline)]
pub use io_writer::{IoPushError, IoWriter, PendingIoRecord};
#[doc(inline)]
pub use slice_reader::SliceReader;
