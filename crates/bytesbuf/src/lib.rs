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
//! * [`alloc`] provides [`BufferAllocator`](alloc::BufferAllocator) for type-erased allocators
//!   with optional block-size hints.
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
//! # use bytesbuf::BytesBuf;
//! let mut buf = BytesBuf::with_capacity(64);
//! buf.put_slice(b"Hello, world!");
//! let view = buf.into_view();
//! # assert_eq!(view, b"Hello, world!");
//! ```
//!
//! # Recommended Patterns
//!
//! ## Service authors: zero-copy forwarding
//!
//! Pass [`BytesView`] from reads to writes — slicing and advancing are zero-copy.
//!
//! ```
//! # use bytesbuf::BytesView;
//! # let mut incoming = BytesView::from_static(b"HDR!payload");
//! let header = incoming.range(..4); // zero-copy slice
//! incoming.advance(4); // strip header zero-copy
//!     
//! # assert_eq!(header, b"HDR!");
//! # assert_eq!(incoming, b"payload");
//! ```
//!
//! ## Service authors: allocate from the sink's [`BufferAllocator`](alloc::BufferAllocator)
//!
//! Allocate outgoing data from the sink's [`BufferAllocator`](alloc::BufferAllocator) so
//! registered transports (RIO, `io_uring`) send without a shadow copy; large reservations
//! split automatically along [`preferred_block_size`](alloc::BufferAllocator::preferred_block_size).
//!
//! ```
//! # use bytesbuf::BytesBuf;
//! # use bytesbuf::alloc::BufferAllocator;
//! # let sink_alloc = BufferAllocator::global();
//! let mut buf = BytesBuf::with_capacity_in(64, sink_alloc);
//! buf.put_slice(b"response body");
//! let view = buf.into_view(); // zero-copy write into sink
//!     
//! # assert_eq!(view, b"response body");
//! ```
//!
//! ## Library authors: [`BytesView`] in, `&mut BytesBuf<A>` out
//!
//! Take [`BytesView`] for input and `&mut BytesBuf<A>` for output so callers control the
//! allocator with zero dynamic dispatch.
//!
//! ```
//! # use std::alloc::Allocator;
//! # use bytesbuf::{BytesBuf, BytesView};
//! pub fn frame<A: Allocator + Clone + Send + 'static>(payload: BytesView, out: &mut BytesBuf<A>) {
//!     out.put_u32_be(payload.len() as u32);
//!     out.put_bytes(payload); // zero-copy append
//! }
//! # let mut out = BytesBuf::new();
//! # frame(BytesView::from_static(b"hi"), &mut out);
//! # assert_eq!(out.into_view(), b"\x00\x00\x00\x02hi");
//! ```
//!
//! ## Library authors: non-generic builders using [`BufferAllocator`](alloc::BufferAllocator)
//!
//! Accept `impl Allocator + Send + Sync + 'static`, store [`BufferAllocator`](alloc::BufferAllocator),
//! and default chunk size to [`preferred_block_size`](alloc::BufferAllocator::preferred_block_size).
//!
//! ```
//! # use std::alloc::Allocator;
//! # use bytesbuf::alloc::BufferAllocator;
//! pub struct Codec {
//!     alloc: BufferAllocator,
//!     chunk_size: usize,
//! }
//! impl Codec {
//!     pub fn new_in(alloc: impl Allocator + Send + Sync + 'static) -> Self {
//!         let alloc = BufferAllocator::new(alloc);
//!         let chunk_size = alloc.preferred_block_size().map_or(65_536, |n| n.get());
//!         Self { alloc, chunk_size }
//!     }
//! }
//! # let c = Codec::new_in(BufferAllocator::global());
//! # assert_eq!(c.chunk_size, 65_536);
//! # assert!(c.alloc.is_global());
//! ```

#![doc(html_logo_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/bytesbuf/logo.png")]
#![doc(html_favicon_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/bytesbuf/favicon.ico")]

extern crate alloc as std_alloc;

mod block;
mod buf_put;
mod buffer_allocator;
mod bytes_buf;
#[cfg(any(test, feature = "bytes"))]
mod bytes_compat;
mod bytes_view;
mod constants;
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

/// Type-erased allocator helpers for builder and I/O boundaries.
pub mod alloc {
    pub use crate::buffer_allocator::BufferAllocator;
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
