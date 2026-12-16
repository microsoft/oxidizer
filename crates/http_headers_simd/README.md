# http_headers_simd ![License: MIT](https://img.shields.io/badge/license-MIT-blue) [![http_headers_simd on crates.io](https://img.shields.io/crates/v/http_headers_simd)](https://crates.io/crates/http_headers_simd) [![http_headers_simd on docs.rs](https://docs.rs/http_headers_simd/badge.svg)](https://docs.rs/http_headers_simd) [![Source Code Repository](https://img.shields.io/badge/Code-On%20GitHub-blue?logo=GitHub)](https://github.com/microsoft/oxidizer/tree/main/crates/http_headers_simd) [![Rust Version: 1.95.0](https://img.shields.io/badge/rustc-1.95.0-orange.svg)](https://github.com/rust-lang/rust/releases/tag/1.95.0)

SIMD implementation details for the
[`http_headers`][__link0] crate.

**Do not depend on this crate directly.** Use `http_headers` instead.

The default `std` feature enables runtime CPU-feature detection.
With default features disabled, x86 and x86-64 use compile-time features
plus cached runtime `CPUID` detection for SSSE3 and SSE4.2 when those features
are not enabled at compile time. SSE2 is guaranteed on x86-64 and requires
compile-time support on x86. `AArch64` NEON availability follows compile-time
target features. Unavailable accelerated paths fall back to scalar code.

The `private-test-util` feature exposes unstable repository
instrumentation only.


 [__link0]: https://docs.rs/http_headers
