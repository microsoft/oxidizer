<div align="center">
 <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/bytesbuf/logo.png" alt="Bytesbuf Logo" width="96">

# Bytesbuf

[![crate.io](https://img.shields.io/crates/v/bytesbuf.svg)](https://crates.io/crates/bytesbuf)
[![docs.rs](https://docs.rs/bytesbuf/badge.svg)](https://docs.rs/bytesbuf)
[![MSRV](https://img.shields.io/crates/msrv/bytesbuf)](https://crates.io/crates/bytesbuf)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Types for creating and manipulating byte sequences.

* [`BytesBuf`][__link0] is an append-only, auto-growing byte sequence builder parameterized by its
  [`Allocator`][__link1] (defaulting to `Global`).
* [`BytesView`][__link2] is an immutable, `'static`, zero-copy view over one or more byte spans.
* [`alloc`][__link3] provides [`BufferAllocator`][__link4] for type-erased allocators
  with optional block-size hints.
* [`buf`][__link5] and [`view`][__link6] contain iterator and guard types returned by [`BytesBuf`][__link7] and [`BytesView`][__link8].
* [`raw`][__link9] provides [`MemoryGuard`][__link10] and [`RawBlockHeader`][__link11]
  for DMA, FFI, and external buffer-ring interop.

## Choosing a constructor

|Goal|Recommended API|
|----|---------------|
|Build bytes incrementally|[`BytesBuf::new`][__link12] or [`BytesBuf::with_capacity`][__link13] → [`.into_view()`][__link14]|
|Copy a borrowed `&[u8]`|[`BytesBuf::from_slice`][__link15] / [`BytesBuf::from_slice_in`][__link16] → [`.into_view()`][__link17]|
|Wrap `'static` bytes (zero alloc)|[`BytesView::from_static`][__link18]|
|Wrap owned `Vec<u8>`, `String`, `Bytes` (zero copy)|`BytesView::from(...)` / [`BytesView::from_owner`][__link19]|
|Concatenate existing views (zero copy)|[`BytesView::from_views`][__link20]|
|Wrap DMA/arena/pooled memory (`unsafe`)|[`BytesBuf::from_raw_owner_mut`][__link21] / [`BytesBuf::from_raw_header_mut`][__link22] / [`BytesView::from_raw_header`][__link23]|

## Crate features

* **`std`** *(enabled by default)* enables [`std::io::Read`][__link24], [`std::io::BufRead`][__link25],
  [`std::io::Write`][__link26], and `nm` metrics. Disable for `#![no_std]` environments
  (requires `alloc` and pointer-width atomics).
* **`bytes`** enables interoperability with the `bytes` crate (`Buf`, `BufMut`,
  `From<Bytes>`, `to_bytes()`).
* **`seismograph`** enables lazy logical buffer identities for I/O recording and implies `std`.
* **`test-util`** enables test utilities and implies `std`.

## Quick Start

```rust
use bytesbuf::{BytesBuf, BytesView};

let mut buf = BytesBuf::with_capacity(64);
buf.put_slice(b"Hello, ");
buf.put_slice(b"world!");

let view: BytesView = buf.into_view();
assert_eq!(view, b"Hello, world!");
```

## Recommended Patterns

### Service authors: zero-copy forwarding (source → sink)

Pass [`BytesView`][__link27] directly from reads to writes — slicing and cloning are zero-copy
reference-counted operations.

```rust
use bytesbuf::{BytesBuf, BytesView};

fn forward_without_header(mut incoming: BytesView) -> BytesView {
    let _header = incoming.range(..4); // zero-copy header view
    incoming.advance(4);               // advance past header zero-copy
    incoming                           // forward remaining payload zero-copy
}

let incoming = BytesBuf::from_slice(b"HDR!payload").into_view();
assert_eq!(forward_without_header(incoming), b"payload");
```

### Service authors: allocate from the sink’s [`BufferAllocator`][__link28]

When generating data that will be written to a registered I/O sink (such as Winsock RIO
or `io_uring`), allocate output from the sink’s [`BufferAllocator`][__link29]
so the transport transmits it without a shadow copy. Large reservations automatically split
along [`preferred_block_size`][__link30].

```rust
use bytesbuf::BytesBuf;
use bytesbuf::alloc::BufferAllocator;

fn build_response(sink_alloc: BufferAllocator, body: &[u8]) -> bytesbuf::BytesView {
    let mut buf = BytesBuf::with_capacity_in(body.len(), sink_alloc);
    buf.put_slice(body);
    buf.into_view()
}

let view = build_response(BufferAllocator::global(), b"ok");
assert_eq!(view, b"ok");
```

### Library authors: accept [`BytesView`][__link31] for input, `&mut BytesBuf<A>` for output

Take [`BytesView`][__link32] for read-only input (non-generic, `'static`) and `&mut BytesBuf<A>`
when writing into a caller-supplied buffer so the caller keeps control of allocation
(including custom slabs or arenas) with zero dynamic dispatch.

```rust
use std::alloc::Allocator;
use bytesbuf::{BytesBuf, BytesView};

pub fn encode_frame<A: Allocator + Clone + Send + 'static>(
    payload: BytesView,
    out: &mut BytesBuf<A>,
) {
    out.put_u32_be(payload.len() as u32);
    out.put_bytes(payload); // zero-copy append
}

let mut out = BytesBuf::new();
encode_frame(BytesView::from_static(b"hi"), &mut out);
assert_eq!(out.into_view(), b"\x00\x00\x00\x02hi");
```

### Library authors: store [`BufferAllocator`][__link33] on non-generic builders

When a public struct (such as a codec resource pool or HTTP body builder) should not expose
a generic allocator type parameter, accept `impl Allocator + Send + Sync + 'static` in its
constructor, store [`BufferAllocator`][__link34], and respect
[`preferred_block_size`][__link35] for default chunking.

```rust
use std::alloc::Allocator;
use bytesbuf::{BytesBuf, BytesView};
use bytesbuf::alloc::BufferAllocator;

pub struct Encoder {
    alloc: BufferAllocator,
    chunk_size: usize,
}

impl Encoder {
    pub fn new_in(alloc: impl Allocator + Send + Sync + 'static) -> Self {
        let alloc = BufferAllocator::new(alloc);
        let chunk_size = alloc.preferred_block_size().map_or(65_536, |n| n.get());
        Self { alloc, chunk_size }
    }

    pub fn encode(&self, data: &[u8]) -> BytesView {
        let mut buf = BytesBuf::with_capacity_in(data.len().min(self.chunk_size), self.alloc.clone());
        buf.put_slice(data);
        buf.into_view()
    }
}

let enc = Encoder::new_in(BufferAllocator::global());
assert_eq!(enc.encode(b"abc"), b"abc");
```


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/bytesbuf">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQbPTp3K12xoq0biX-aGTYyb3AbSoAMzPxstf0bSr3SkQYGI9thYvRhcoQbPdaf3xBw9s4bsvzUbvpKT6kb3Y2nnPClrlwbvnH52mBRTzVhZIGCaGJ5dGVzYnVmZjAuMTYuMQ
 [__link0]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesBuf
 [__link1]: https://doc.rust-lang.org/stable/core/?search=alloc::Allocator
 [__link10]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=raw::MemoryGuard
 [__link11]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=raw::RawBlockHeader
 [__link12]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesBuf::new
 [__link13]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesBuf::with_capacity
 [__link14]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesBuf::into_view
 [__link15]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesBuf::from_slice
 [__link16]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesBuf::from_slice_in
 [__link17]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesBuf::into_view
 [__link18]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView::from_static
 [__link19]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView::from_owner
 [__link2]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView
 [__link20]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView::from_views
 [__link21]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesBuf::from_raw_owner_mut
 [__link22]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesBuf::from_raw_header_mut
 [__link23]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView::from_raw_header
 [__link24]: https://doc.rust-lang.org/stable/std/?search=io::Read
 [__link25]: https://doc.rust-lang.org/stable/std/?search=io::BufRead
 [__link26]: https://doc.rust-lang.org/stable/std/?search=io::Write
 [__link27]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView
 [__link28]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=alloc::BufferAllocator
 [__link29]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=alloc::BufferAllocator
 [__link3]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/alloc/index.html
 [__link30]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=alloc::BufferAllocator::preferred_block_size
 [__link31]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView
 [__link32]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView
 [__link33]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=alloc::BufferAllocator
 [__link34]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=alloc::BufferAllocator
 [__link35]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=alloc::BufferAllocator::preferred_block_size
 [__link4]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=alloc::BufferAllocator
 [__link5]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/buf/index.html
 [__link6]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/view/index.html
 [__link7]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesBuf
 [__link8]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView
 [__link9]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/raw/index.html
