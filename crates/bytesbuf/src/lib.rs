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
//! ## Writing bounded transforms and streaming chunk by chunk
//!
//! When one input chunk produces a bounded amount of output (such as framing, encryption, or
//! 1:1 transforms), accept [`BytesView`] for read-only input and `&mut BytesBuf<A>` for output.
//! Because `A` is generic over [`Allocator`](core::alloc::Allocator), callers keep full control
//! over where output lives with zero dynamic dispatch. To stream gigabytes in constant memory,
//! reuse a single output buffer and drain it after each chunk with
//! [`consume_all`](BytesBuf::consume_all), which detaches filled bytes as a [`BytesView`]
//! zero-copy while keeping unused spare capacity for the next chunk.
//!
//! ```
//! # use std::alloc::Allocator;
//! # use bytesbuf::{BytesBuf, BytesView};
//! pub fn frame<A: Allocator + Clone + Send + 'static>(payload: BytesView, out: &mut BytesBuf<A>) {
//!     out.put_u32_be(payload.len() as u32);
//!     out.put_bytes(payload); // zero-copy append
//! }
//!
//! # let chunks = [BytesView::from_static(b"hi")];
//! let mut out = BytesBuf::new();
//! for chunk in chunks {
//!     frame(chunk, &mut out);
//!     let ready = out.consume_all(); // flush chunk zero-copy; keep spare capacity
//!     
//! #   assert_eq!(ready, b"\x00\x00\x00\x02hi");
//! }
//! ```
//!
//! ## Building stateful or expanding streaming codecs
//!
//! When one input chunk can expand into arbitrarily many output bytes (such as decompression,
//! compression, or streaming parsers), appending everything into `&mut BytesBuf<A>` would allow
//! unbounded memory growth before the caller can flush. Instead, accept any
//! `impl Allocator + Send + Sync + 'static` in your constructor, store a
//! [`BufferAllocator`](alloc::BufferAllocator), and yield one bounded [`BytesView`] chunk at a
//! time (via a pull method, stream, or `Read`/`Write` adapter) sized to
//! [`preferred_block_size`](alloc::BufferAllocator::preferred_block_size). Consumer backpressure
//! then keeps live memory bounded to a single chunk across arbitrary stream lengths.
//!
//! ```
//! # use std::alloc::Allocator;
//! # use bytesbuf::{BytesBuf, BytesView};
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
//!     pub fn next_chunk(&mut self, src: &[u8]) -> BytesView {
//!         let mut buf = BytesBuf::with_capacity_in(self.chunk_size, self.alloc.clone());
//!         buf.put_slice(&src[..src.len().min(self.chunk_size)]);
//!         buf.into_view() // yield one bounded chunk under caller backpressure
//!     }
//! }
//! # let mut c = Codec::new_in(BufferAllocator::global());
//! # assert_eq!(c.next_chunk(b"abc"), b"abc");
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
