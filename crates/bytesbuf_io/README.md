<div align="center">
 <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/bytesbuf_io/logo.png" alt="Bytesbuf Io Logo" width="96">

# Bytesbuf Io

[![crate.io](https://img.shields.io/crates/v/bytesbuf_io.svg)](https://crates.io/crates/bytesbuf_io)
[![docs.rs](https://docs.rs/bytesbuf_io/badge.svg)](https://docs.rs/bytesbuf_io)
[![MSRV](https://img.shields.io/crates/msrv/bytesbuf_io)](https://crates.io/crates/bytesbuf_io)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Asynchronous I/O traits and adapters for [`bytesbuf`][__link0] byte sequences.

* [`Read`][__link1] reads byte sequences asynchronously into [`BytesBuf`][__link2].
* [`Write`][__link3] writes immutable [`BytesView`][__link4] byte sequences asynchronously.
* [`Error`][__link5] reports errors from extension methods and dynamic-dispatch wrappers.
* [`ext`][__link6] provides convenience extension traits (such as [`ReadExt`][__link7]).
* [`dynamic`][__link8] provides dyn-compatible traits ([`DynRead`][__link9],
  [`DynWrite`][__link10], [`DynReadWrite`][__link11]) and
  owned type-erased handles ([`DynReader`][__link12],
  [`DynWriter`][__link13], [`DynStream`][__link14]).
* `futures` *(feature `futures-stream`)* adapts [`Read`][__link15] into a `futures::Stream`.
* `testing` *(feature `test-util`)* provides deterministic in-memory test fakes.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/bytesbuf_io">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQbPTp3K12xoq0biX-aGTYyb3AbSoAMzPxstf0bSr3SkQYGI9thYvRhcoQb0-3kLRP6bWMb0-Q1hLklpcQbbUgWhisDNU8bLXMIYp22YJ9hZIKCaGJ5dGVzYnVmZjAuMTYuMoJrYnl0ZXNidWZfaW9mMC4xNi4y
 [__link0]: https://docs.rs/bytesbuf
 [__link1]: https://docs.rs/bytesbuf_io/0.16.2/bytesbuf_io/?search=Read
 [__link10]: https://docs.rs/bytesbuf_io/0.16.2/bytesbuf_io/?search=dynamic::DynWrite
 [__link11]: https://docs.rs/bytesbuf_io/0.16.2/bytesbuf_io/?search=dynamic::DynReadWrite
 [__link12]: https://docs.rs/bytesbuf_io/0.16.2/bytesbuf_io/?search=dynamic::DynReader
 [__link13]: https://docs.rs/bytesbuf_io/0.16.2/bytesbuf_io/?search=dynamic::DynWriter
 [__link14]: https://docs.rs/bytesbuf_io/0.16.2/bytesbuf_io/?search=dynamic::DynStream
 [__link15]: https://docs.rs/bytesbuf_io/0.16.2/bytesbuf_io/?search=Read
 [__link2]: https://docs.rs/bytesbuf/0.16.2/bytesbuf/?search=BytesBuf
 [__link3]: https://docs.rs/bytesbuf_io/0.16.2/bytesbuf_io/?search=Write
 [__link4]: https://docs.rs/bytesbuf/0.16.2/bytesbuf/?search=BytesView
 [__link5]: https://docs.rs/bytesbuf_io/0.16.2/bytesbuf_io/?search=Error
 [__link6]: https://docs.rs/bytesbuf_io/0.16.2/bytesbuf_io/ext/index.html
 [__link7]: https://docs.rs/bytesbuf_io/0.16.2/bytesbuf_io/?search=ext::ReadExt
 [__link8]: https://docs.rs/bytesbuf_io/0.16.2/bytesbuf_io/dynamic/index.html
 [__link9]: https://docs.rs/bytesbuf_io/0.16.2/bytesbuf_io/?search=dynamic::DynRead
