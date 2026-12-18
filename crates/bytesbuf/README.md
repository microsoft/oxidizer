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

### Service authors: zero-copy forwarding

Pass [`BytesView`][__link15] from reads to writes — slicing and advancing are zero-copy.

```rust
let header = incoming.range(..4); // zero-copy slice
incoming.advance(4); // strip header zero-copy
    
```

### Service authors: allocate from the sink’s [`BufferAllocator`][__link16]

Allocate outgoing data from the sink’s [`BufferAllocator`][__link17] so
registered transports (RIO, `io_uring`) send without a shadow copy; large reservations
split automatically along [`preferred_block_size`][__link18].

```rust
let mut buf = BytesBuf::with_capacity_in(64, sink_alloc);
buf.put_slice(b"response body");
let view = buf.into_view(); // zero-copy write into sink
    
```

### Library authors: [`BytesView`][__link19] in, `&mut BytesBuf<A>` out

Take [`BytesView`][__link20] for input and `&mut BytesBuf<A>` for output so callers control the
allocator with zero dynamic dispatch.

```rust
pub fn frame<A: Allocator + Clone + Send + 'static>(payload: BytesView, out: &mut BytesBuf<A>) {
    out.put_u32_be(payload.len() as u32);
    out.put_bytes(payload); // zero-copy append
}
```

### Library authors: non-generic builders using [`BufferAllocator`][__link21]

Accept `impl Allocator + Send + Sync + 'static`, store [`BufferAllocator`][__link22],
and default chunk size to [`preferred_block_size`][__link23].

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
}
```


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/bytesbuf">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQbPTp3K12xoq0biX-aGTYyb3AbSoAMzPxstf0bSr3SkQYGI9thYvRhcoQb2_Ir-_VxrxsbHji5QqIWKFwbsqLwzh0dl0QbMVlXSL0OQ19hZIGCaGJ5dGVzYnVmZjAuMTYuMQ
 [__link0]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesBuf
 [__link1]: https://doc.rust-lang.org/stable/core/?search=alloc::Allocator
 [__link10]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=raw::MemoryGuard
 [__link11]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=raw::RawBlockHeader
 [__link12]: https://doc.rust-lang.org/stable/std/?search=io::Read
 [__link13]: https://doc.rust-lang.org/stable/std/?search=io::BufRead
 [__link14]: https://doc.rust-lang.org/stable/std/?search=io::Write
 [__link15]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView
 [__link16]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=alloc::BufferAllocator
 [__link17]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=alloc::BufferAllocator
 [__link18]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=alloc::BufferAllocator::preferred_block_size
 [__link19]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView
 [__link2]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView
 [__link20]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView
 [__link21]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=alloc::BufferAllocator
 [__link22]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=alloc::BufferAllocator
 [__link23]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=alloc::BufferAllocator::preferred_block_size
 [__link3]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/alloc/index.html
 [__link4]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=alloc::BufferAllocator
 [__link5]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/buf/index.html
 [__link6]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/view/index.html
 [__link7]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesBuf
 [__link8]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/?search=BytesView
 [__link9]: https://docs.rs/bytesbuf/0.16.1/bytesbuf/raw/index.html
