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

## Crate features

* **`std`** *(enabled by default)* enables [`std::io::Read`][__link12], [`std::io::BufRead`][__link13],
  [`std::io::Write`][__link14], and `nm` metrics. Disable for `#![no_std]` environments
  (requires `alloc` and pointer-width atomics).
* **`bytes`** enables interoperability with the `bytes` crate (`Buf`, `BufMut`,
  `From<Bytes>`, `to_bytes()`).
* **`seismograph`** enables lazy logical buffer identities for I/O recording and implies `std`.
* **`test-util`** enables test utilities and implies `std`.

## Quick Start

```rust
let mut buf = BytesBuf::with_capacity(64);
buf.put_slice(b"Hello, world!");
let view = buf.into_view();
```

## Recommended Patterns

### Forwarding data without copying

Services that inspect, frame, or proxy payloads should pass [`BytesView`][__link15] values straight
from reads to writes. Slicing with [`range`][__link16], trimming with
[`advance`][__link17], and cloning a view only adjust offsets and atomic
reference counts — the underlying bytes are never copied, and kernel-registered slab
memory remains eligible for zero-copy transmission downstream.

```rust
let header = incoming.range(..4); // zero-copy slice
incoming.advance(4); // strip header zero-copy

```

### Allocating buffers for an I/O sink

When your service constructs new bytes to send over a socket or write to a file, ask the
destination for its [`BufferAllocator`][__link18] (for example via
`stream.tx_allocator()` in `bytesbuf_io`) and build the payload with
[`BytesBuf::with_capacity_in`][__link19]. On standard backends this resolves to `Global` with zero
heap overhead; on kernel-registered backends such as Winsock RIO or Linux `io_uring`, it
allocates directly from registered slab memory so the transport avoids a shadow copy. Any
reservation larger than [`preferred_block_size`][__link20]
is split automatically across multiple slab-sized spans.

```rust
let mut buf = BytesBuf::with_capacity_in(64, sink_alloc);
buf.put_slice(b"response body");
let view = buf.into_view(); // zero-copy write into sink

```

### Writing bounded transforms and streaming chunk by chunk

When one input chunk produces a bounded amount of output (such as framing, encryption, or
1:1 transforms), accept [`BytesView`][__link21] for read-only input and `&mut BytesBuf<A>` for output.
Because `A` is generic over [`Allocator`][__link22], callers keep full control
over where output lives with zero dynamic dispatch. To stream gigabytes in constant memory,
reuse a single output buffer and drain it after each chunk with
[`consume_all`][__link23], which detaches filled bytes as a [`BytesView`][__link24]
zero-copy while keeping unused spare capacity for the next chunk.

```rust
pub fn frame<A: Allocator + Clone + Send + 'static>(payload: BytesView, out: &mut BytesBuf<A>) {
    out.put_u32_be(payload.len() as u32);
    out.put_bytes(payload); // zero-copy append
}

let mut out = BytesBuf::new();
for chunk in chunks {
    frame(chunk, &mut out);
    let ready = out.consume_all(); // flush chunk zero-copy; keep spare capacity
    
}
```

### Building stateful or expanding streaming codecs

When one input chunk can expand into arbitrarily many output bytes (such as decompression,
compression, or streaming parsers), appending everything into `&mut BytesBuf<A>` would allow
unbounded memory growth before the caller can flush. Instead, accept any
`impl Allocator + Send + Sync + 'static` in your constructor, store a
[`BufferAllocator`][__link25], and yield one bounded [`BytesView`][__link26] chunk at a
time (via a pull method, stream, or `Read`/`Write` adapter) sized to
[`preferred_block_size`][__link27]. Consumer backpressure
then keeps live memory bounded to a single chunk across arbitrary stream lengths.

```rust
pub struct Codec {
    alloc: BufferAllocator,
    chunk_size: usize,
}
impl Codec {
    pub fn new_in(alloc: impl Allocator + Send + Sync + 'static) -> Self {
        let alloc = BufferAllocator::new(alloc);
        let chunk_size = alloc.preferred_block_size().map_or(65_536, |n| n.get());
        Self { alloc, chunk_size }
    }
    pub fn next_chunk(&mut self, src: &[u8]) -> BytesView {
        let mut buf = BytesBuf::with_capacity_in(self.chunk_size, self.alloc.clone());
        buf.put_slice(&src[..src.len().min(self.chunk_size)]);
        buf.into_view() // yield one bounded chunk under caller backpressure
    }
}
```


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/bytesbuf">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQbPTp3K12xoq0biX-aGTYyb3AbSoAMzPxstf0bSr3SkQYGI9thYvRhcoQbQlT5ty2MtIUba7dlbdO7jGwbb5TQSv4NFfIbwy6NBEPXPMlhZIGCaGJ5dGVzYnVmZjAuMTYuMQ
 [__link0]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesBuf
 [__link1]: https://doc.rust-lang.org/stable/core/?search=alloc::Allocator
 [__link10]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=raw::MemoryGuard
 [__link11]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=raw::RawBlockHeader
 [__link12]: https://doc.rust-lang.org/stable/std/?search=io::Read
 [__link13]: https://doc.rust-lang.org/stable/std/?search=io::BufRead
 [__link14]: https://doc.rust-lang.org/stable/std/?search=io::Write
 [__link15]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView
 [__link16]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView::range
 [__link17]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView::advance
 [__link18]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=alloc::BufferAllocator
 [__link19]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesBuf::with_capacity_in
 [__link2]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView
 [__link20]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=alloc::BufferAllocator::preferred_block_size
 [__link21]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView
 [__link22]: https://doc.rust-lang.org/stable/core/?search=alloc::Allocator
 [__link23]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesBuf::consume_all
 [__link24]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView
 [__link25]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=alloc::BufferAllocator
 [__link26]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView
 [__link27]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=alloc::BufferAllocator::preferred_block_size
 [__link3]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/alloc/index.html
 [__link4]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=alloc::BufferAllocator
 [__link5]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/buf/index.html
 [__link6]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/view/index.html
 [__link7]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesBuf
 [__link8]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView
 [__link9]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/raw/index.html
