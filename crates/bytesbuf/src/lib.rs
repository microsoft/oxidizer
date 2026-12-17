// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(not(any(test, feature = "std")), no_std)]

//! Types for creating and manipulating byte sequences.
//!
//! Built directly on Rust's native [`alloc::alloc::Allocator`] API:
//!
//! * [`BytesBuf<A = Global>`] is an append-only, auto-growing byte sequence builder
//!   parameterized by its backing [`Allocator`](alloc::alloc::Allocator) (defaulting
//!   to [`Global`](alloc::alloc::Global), with zero size overhead for ZST allocators).
//! * [`BytesView`] is a non-generic, `'static`, zero-copy immutable view over one or
//!   more byte spans from any allocator or owner.
//! * [`MemoryGuard`] is a non-generic lifetime guard that pins backing memory across
//!   asynchronous I/O and cancellation.
//! * [`RawBlockHeader`] is an intrusive reference-counted header for zero-allocation
//!   external/pooled buffer rings.
//! * [`DynAllocator`] is a compact (16-byte) opt-in type-erased [`Allocator`](alloc::alloc::Allocator)
//!   for non-generic library builder boundaries.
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

extern crate alloc;

mod block;
mod buf;
mod buf_put;
#[cfg(any(test, feature = "bytes-compat"))]
mod bytes_compat;
mod constants;
mod dyn_allocator;
mod memory_guard;
mod span;
mod span_builder;
mod sync_fence;
mod telemetry;
mod vec;
mod view;
mod view_get;
#[cfg(any(test, feature = "std"))]
mod view_read;

pub use block::RawBlockHeader;
pub use buf::{BytesBuf, BytesBufRemaining, BytesBufVectoredWrite};
#[doc(hidden)]
pub use constants::MAX_INLINE_SPANS;
pub use dyn_allocator::DynAllocator;
pub use memory_guard::MemoryGuard;
pub(crate) use span::Span;
pub(crate) use span_builder::SpanBuilder;
pub use view::{BytesView, BytesViewSlices};
