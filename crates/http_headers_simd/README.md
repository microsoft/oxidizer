<div align="center">
 <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/http_headers_simd/logo.png" alt="Http Headers Simd Logo" width="96">

# Http Headers Simd

[![crate.io](https://img.shields.io/crates/v/http_headers_simd.svg)](https://crates.io/crates/http_headers_simd)
[![docs.rs](https://docs.rs/http_headers_simd/badge.svg)](https://docs.rs/http_headers_simd)
[![MSRV](https://img.shields.io/crates/msrv/http_headers_simd)](https://crates.io/crates/http_headers_simd)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

SIMD implementation details for the
[`http_headers`][__link0] crate.

**Do not depend on this crate directly.** Use `http_headers` instead.

The default `std` feature enables runtime CPU-feature detection, including
AVX2, SSSE3, and SSE4.2 on x86/x86-64. With default features disabled, x86
and x86-64 use compile-time features plus cached runtime `CPUID` detection
for SSSE3 and SSE4.2 when those features are not enabled at compile time,
while AVX2 requires compile-time target support (`target_feature = "avx2"`).
SSE2 is guaranteed on x86-64 and requires compile-time support on x86.
`AArch64` NEON availability follows compile-time target features. When a
wider instruction set is unavailable, operations may fall back to another
available SIMD tier (such as SSE4.2, SSSE3, or SSE2) before falling back to
scalar code.

The `private-test-util` feature exposes unstable repository benchmark
helpers and backend reporting. Allocation tracking additionally requires
`std` outside this crate’s own unit tests.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/http_headers_simd">source code</a>.
</sub>

 [__link0]: https://docs.rs/http_headers
