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
//! use bytesbuf::{BytesBuf, BytesView};
//!
//! let mut buf = BytesBuf::with_capacity(64);
//! buf.put_slice(b"Hello, ");
//! buf.put_slice(b"world!");
//!
//! let view: BytesView = buf.into_view();
//! assert_eq!(view, b"Hello, world!");
//! ```
//!
//! # Recommended Patterns
//!
//! ## Service authors: zero-copy forwarding (source → sink)
//!
//! Pass [`BytesView`] directly from reads to writes — slicing and cloning are zero-copy
//! reference-counted operations.
//!
//! ```
//! use bytesbuf::{BytesBuf, BytesView};
//!
//! fn forward_without_header(mut incoming: BytesView) -> BytesView {
//!     let _header = incoming.range(..4); // zero-copy header view
//!     incoming.advance(4); // advance past header zero-copy
//!     incoming // forward remaining payload zero-copy
//! }
//!
//! let incoming = BytesBuf::from_slice(b"HDR!payload").into_view();
//! assert_eq!(forward_without_header(incoming), b"payload");
//! ```
//!
//! ## Service authors: allocate from the sink's [`BufferAllocator`](alloc::BufferAllocator)
//!
//! When generating data that will be written to a registered I/O sink (such as Winsock RIO
//! or `io_uring`), allocate output from the sink's [`BufferAllocator`](alloc::BufferAllocator)
//! so the transport transmits it without a shadow copy. Large reservations automatically split
//! along [`preferred_block_size`](alloc::BufferAllocator::preferred_block_size).
//!
//! ```
//! use bytesbuf::BytesBuf;
//! use bytesbuf::alloc::BufferAllocator;
//!
//! fn build_response(sink_alloc: BufferAllocator, body: &[u8]) -> bytesbuf::BytesView {
//!     let mut buf = BytesBuf::with_capacity_in(body.len(), sink_alloc);
//!     buf.put_slice(body);
//!     buf.into_view()
//! }
//!
//! let view = build_response(BufferAllocator::global(), b"ok");
//! assert_eq!(view, b"ok");
//! ```
//!
//! ## Library authors: accept [`BytesView`] for input, `&mut BytesBuf<A>` for output
//!
//! Take [`BytesView`] for read-only input (non-generic, `'static`) and `&mut BytesBuf<A>`
//! when writing into a caller-supplied buffer so the caller keeps control of allocation
//! (including custom slabs or arenas) with zero dynamic dispatch.
//!
//! ```
//! use std::alloc::Allocator;
//!
//! use bytesbuf::{BytesBuf, BytesView};
//!
//! pub fn encode_frame<A: Allocator + Clone + Send + 'static>(
//!     payload: BytesView,
//!     out: &mut BytesBuf<A>,
//! ) {
//!     out.put_u32_be(payload.len() as u32);
//!     out.put_bytes(payload); // zero-copy append
//! }
//!
//! let mut out = BytesBuf::new();
//! encode_frame(BytesView::from_static(b"hi"), &mut out);
//! assert_eq!(out.into_view(), b"\x00\x00\x00\x02hi");
//! ```
//!
//! ## Library authors: store [`BufferAllocator`](alloc::BufferAllocator) on non-generic builders
//!
//! When a public struct (such as a codec resource pool or HTTP body builder) should not expose
//! a generic allocator type parameter, accept `impl Allocator + Send + Sync + 'static` in its
//! constructor, store [`BufferAllocator`](alloc::BufferAllocator), and respect
//! [`preferred_block_size`](alloc::BufferAllocator::preferred_block_size) for default chunking.
//!
//! ```
//! use std::alloc::Allocator;
//!
//! use bytesbuf::alloc::BufferAllocator;
//! use bytesbuf::{BytesBuf, BytesView};
//!
//! pub struct Encoder {
//!     alloc: BufferAllocator,
//!     chunk_size: usize,
//! }
//!
//! impl Encoder {
//!     pub fn new_in(alloc: impl Allocator + Send + Sync + 'static) -> Self {
//!         let alloc = BufferAllocator::new(alloc);
//!         let chunk_size = alloc.preferred_block_size().map_or(65_536, |n| n.get());
//!         Self { alloc, chunk_size }
//!     }
//!
//!     pub fn encode(&self, data: &[u8]) -> BytesView {
//!         let mut buf =
//!             BytesBuf::with_capacity_in(data.len().min(self.chunk_size), self.alloc.clone());
//!         buf.put_slice(data);
//!         buf.into_view()
//!     }
//! }
//!
//! let enc = Encoder::new_in(BufferAllocator::global());
//! assert_eq!(enc.encode(b"abc"), b"abc");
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
