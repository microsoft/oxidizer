// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(not(any(test, feature = "std")), no_std)]

//! Types for creating and manipulating byte sequences.
//!
//! Built directly on Rust's native [`Allocator`](core::alloc::Allocator) API:
//!
//! * [`BytesBuf<A = Global>`] is an append-only, auto-growing byte sequence builder
//!   parameterized by its backing [`Allocator`](core::alloc::Allocator) (defaulting
//!   to `Global`, with zero size overhead for ZST allocators).
//! * [`BytesView`] is a non-generic, `'static`, zero-copy immutable view over one or
//!   more byte spans from any allocator or owner.
//!
//! Thematic submodules keep specialized items out of the crate root:
//!
//! * [`alloc`] — opt-in type-erased [`DynAllocator`](alloc::DynAllocator) for
//!   non-generic library builder boundaries.
//! * [`buf`] — method return-type helpers for [`BytesBuf`] (`Remaining`, `VectoredWrite`).
//! * [`view`] — slice iterator returned by [`BytesView::slices()`].
//! * [`raw`] — low-level I/O driver, DMA, FFI, and external-ring interop
//!   ([`MemoryGuard`](raw::MemoryGuard), [`RawBlockHeader`](raw::RawBlockHeader)).
//!
//! # Crate features
//!
//! * **`std`** *(enabled by default)* enables [`std::io::Read`], [`std::io::BufRead`],
//!   [`std::io::Write`], and `nm` metrics. Disable for `#![no_std]` environments
//!   (requires `alloc` and pointer-width atomics).
//! * **`bytes-compat`** enables interoperability with the `bytes` crate (`Buf`, `BufMut`,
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
#[cfg(any(test, feature = "bytes-compat"))]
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

/// Allocator erasure helpers for non-generic library builder boundaries.
pub mod alloc {
    pub use crate::dyn_allocator::DynAllocator;
}

/// Method return-type helpers for [`BytesBuf`].
pub mod buf {
    pub use crate::bytes_buf::{Remaining, VectoredWrite};
}

/// Low-level I/O driver, DMA, FFI, and external buffer-ring interop.
pub mod raw {
    pub use crate::block::RawBlockHeader;
    pub use crate::memory_guard::MemoryGuard;
}

/// Method return-type helpers for [`BytesView`].
pub mod view {
    pub use crate::bytes_view::Slices;
}
