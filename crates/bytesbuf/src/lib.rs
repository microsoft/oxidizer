// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(not(any(test, feature = "std")), no_std)]

//! Types for creating and manipulating byte sequences.
//!
//! * [`BytesBuf`] is an append-only, auto-growing byte sequence builder parameterized by its
//!   [`Allocator`](core::alloc::Allocator) (defaulting to `Global`).
//! * [`BytesView`] is an immutable, `'static`, zero-copy view over one or more byte spans.
//! * [`alloc`] provides [`DynAllocator`](alloc::DynAllocator) for type-erased allocators.
//! * [`buf`] and [`view`] contain iterator and guard types returned by [`BytesBuf`] and [`BytesView`].
//! * [`raw`] provides [`MemoryGuard`](raw::MemoryGuard) and [`RawBlockHeader`](raw::RawBlockHeader)
//!   for DMA, FFI, and external buffer-ring interop.
//!
//! # Choosing a constructor
//!
//! | Goal | Recommended API |
//! |------|-----------------|
//! | Build bytes incrementally | [`BytesBuf::new`] or [`BytesBuf::with_capacity`] → [`.into_view()`](BytesBuf::into_view) |
//! | Copy a borrowed `&[u8]` | [`BytesBuf::from_slice`] / [`BytesBuf::from_slice_in`] → [`.into_view()`](BytesBuf::into_view) |
//! | Wrap `'static` bytes (zero alloc) | [`BytesView::from_static`] |
//! | Wrap owned `Vec<u8>`, `String`, `Bytes` (zero copy) | `BytesView::from(...)` / [`BytesView::from_owner`] |
//! | Concatenate existing views (zero copy) | [`BytesView::from_views`] |
//! | Wrap DMA/arena/pooled memory (`unsafe`) | [`BytesBuf::from_raw_owner_mut`] / [`BytesBuf::from_raw_header_mut`] / [`BytesView::from_raw_header`] |
//!
//! # Crate features
//!
//! * **`std`** *(enabled by default)* enables [`std::io::Read`], [`std::io::BufRead`],
//!   [`std::io::Write`], and `nm` metrics. Disable for `#![no_std]` environments
//!   (requires `alloc` and pointer-width atomics).
//! * **`bytes`** enables interoperability with the `bytes` crate (`Buf`, `BufMut`,
//!   `From<Bytes>`, `to_bytes()`).
//! * **`seismograph`** enables lazy logical buffer identities for I/O recording and implies `std`.
//! * **`test-util`** enables test utilities and implies `std`.
//!
//! # Quick Start
//!
//! ```
//! use bytesbuf::{BytesBuf, BytesView};
//!
//! let mut buf = BytesBuf::with_capacity(64);
//! buf.put_slice(b"Hello, ");
//! buf.put_slice(b"world!");
//!
//! let view: BytesView = buf.into_view();
//! assert_eq!(view, b"Hello, world!");
//! ```

#![doc(html_logo_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/bytesbuf/logo.png")]
#![doc(html_favicon_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/bytesbuf/favicon.ico")]

extern crate alloc as std_alloc;

mod block;
mod buf_put;
mod bytes_buf;
#[cfg(any(test, feature = "bytes"))]
mod bytes_compat;
mod bytes_view;
mod constants;
mod dyn_allocator;
mod memory_guard;
mod span;
mod span_builder;
mod sync_fence;
mod telemetry;
mod vec;
mod view_get;
#[cfg(any(test, feature = "std"))]
mod view_read;

pub use bytes_buf::BytesBuf;
pub use bytes_view::BytesView;
pub(crate) use constants::MAX_INLINE_SPANS;
pub(crate) use span::Span;
pub(crate) use span_builder::SpanBuilder;

/// Type-erased allocator helpers for builder boundaries.
pub mod alloc {
    pub use crate::dyn_allocator::DynAllocator;
}

/// Method return-type helpers for [`BytesBuf`].
pub mod buf {
    pub use crate::bytes_buf::{Remaining, VectoredWrite};
}

/// Low-level I/O driver, DMA, FFI, and ring interop.
pub mod raw {
    pub use crate::block::RawBlockHeader;
    pub use crate::memory_guard::MemoryGuard;
}

/// Method return-type helpers for [`BytesView`].
pub mod view {
    pub use crate::bytes_view::Slices;
}
