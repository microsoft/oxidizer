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
* [`alloc`][__link3] provides [`DynAllocator`][__link4] for type-erased allocators.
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
use bytesbuf::{BytesBuf, BytesView};

let mut buf = BytesBuf::with_capacity(64);
buf.put_slice(b"Hello, ");
buf.put_slice(b"world!");

let view: BytesView = buf.into_view();
assert_eq!(view, b"Hello, world!");
```


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/bytesbuf">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQbPTp3K12xoq0biX-aGTYyb3AbSoAMzPxstf0bSr3SkQYGI9thYvRhcoQb8494cT8KzSkbcTa6_Lta6W4bYPVqH__6K9kbKTle0vt5MdRhZIGCaGJ5dGVzYnVmZjAuMTYuMA
 [__link0]: https://docs.rs/bytesbuf/0.16.0/bytesbuf/?search=BytesBuf
 [__link1]: https://doc.rust-lang.org/stable/core/?search=alloc::Allocator
 [__link10]: https://docs.rs/bytesbuf/0.16.0/bytesbuf/?search=raw::MemoryGuard
 [__link11]: https://docs.rs/bytesbuf/0.16.0/bytesbuf/?search=raw::RawBlockHeader
 [__link12]: https://doc.rust-lang.org/stable/std/?search=io::Read
 [__link13]: https://doc.rust-lang.org/stable/std/?search=io::BufRead
 [__link14]: https://doc.rust-lang.org/stable/std/?search=io::Write
 [__link2]: https://docs.rs/bytesbuf/0.16.0/bytesbuf/?search=BytesView
 [__link3]: https://docs.rs/bytesbuf/0.16.0/bytesbuf/alloc/index.html
 [__link4]: https://docs.rs/bytesbuf/0.16.0/bytesbuf/?search=alloc::DynAllocator
 [__link5]: https://docs.rs/bytesbuf/0.16.0/bytesbuf/buf/index.html
 [__link6]: https://docs.rs/bytesbuf/0.16.0/bytesbuf/view/index.html
 [__link7]: https://docs.rs/bytesbuf/0.16.0/bytesbuf/?search=BytesBuf
 [__link8]: https://docs.rs/bytesbuf/0.16.0/bytesbuf/?search=BytesView
 [__link9]: https://docs.rs/bytesbuf/0.16.0/bytesbuf/raw/index.html
