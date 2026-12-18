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
//! ## Forwarding data without copying
//!
//! Services that inspect, frame, or proxy payloads should pass [`BytesView`] values straight
//! from reads to writes. Slicing with [`range`](BytesView::range), trimming with
//! [`advance`](BytesView::advance), and cloning a view only adjust offsets and atomic
//! reference counts — the underlying bytes are never copied, and kernel-registered slab
//! memory remains eligible for zero-copy transmission downstream.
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
//! ## Allocating buffers for an I/O sink
//!
//! When your service constructs new bytes to send over a socket or write to a file, ask the
//! destination for its [`BufferAllocator`](alloc::BufferAllocator) (for example via
//! `stream.tx_allocator()` in `bytesbuf_io`) and build the payload with
//! [`BytesBuf::with_capacity_in`]. On standard backends this resolves to `Global` with zero
//! heap overhead; on kernel-registered backends such as Winsock RIO or Linux `io_uring`, it
//! allocates directly from registered slab memory so the transport avoids a shadow copy. Any
//! reservation larger than [`preferred_block_size`](alloc::BufferAllocator::preferred_block_size)
//! is split automatically across multiple slab-sized spans.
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
//! ## Writing library functions that transform bytes
//!
//! Library functions that read and emit bytes should accept [`BytesView`] for read-only input
//! (non-generic and `'static`) and `&mut BytesBuf<A>` when writing into a caller-supplied
//! output buffer. Because `A` is generic over [`Allocator`](core::alloc::Allocator), callers
//! using `Global`, custom arenas, or registered I/O slabs keep full control over where output
//! lives with zero dynamic dispatch or extra copies.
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
//! ## Storing an allocator in non-generic builders
//!
//! Public structs that should not expose a generic allocator parameter — such as compression
//! resource pools, HTTP body builders, or serialization codecs — should accept any
//! `impl Allocator + Send + Sync + 'static` in their constructor and store a
//! [`BufferAllocator`](alloc::BufferAllocator). Reading
//! [`preferred_block_size`](alloc::BufferAllocator::preferred_block_size) lets streaming
//! libraries default their output chunk size to match the backing slab automatically, falling
//! back to a sensible default (such as 64 KiB) when no hint is present.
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
