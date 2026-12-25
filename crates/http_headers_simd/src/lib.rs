// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(not(feature = "std"), no_std)]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![deny(unsafe_op_in_unsafe_fn)]
#![doc(hidden)]
#![doc(html_logo_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/http_headers_simd/logo.png")]
#![doc(
    html_favicon_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/http_headers_simd/favicon.ico"
)]

//! SIMD implementation details for the
//! [`http_headers`](https://docs.rs/http_headers) crate.
//!
//! **Do not depend on this crate directly.** Use `http_headers` instead.
//!
//! The default `std` feature enables runtime CPU-feature detection, including
//! AVX2, SSSE3, and SSE4.2 on x86/x86-64. With default features disabled, x86
//! and x86-64 use compile-time features plus cached runtime `CPUID` detection
//! for SSSE3 and SSE4.2 when those features are not enabled at compile time,
//! while AVX2 requires compile-time target support (`target_feature = "avx2"`).
//! SSE2 is guaranteed on x86-64 and requires compile-time support on x86.
//! `AArch64` NEON availability follows compile-time target features. When a
//! wider instruction set is unavailable, operations may fall back to another
//! available SIMD tier (such as SSE4.2, SSSE3, or SSE2) before falling back to
//! scalar code.
//!
//! The `benchmarking` and `test-util` features expose unstable repository
//! instrumentation only.

#[cfg(test)]
extern crate std;

mod api;
mod base64;
mod dispatch;
mod list;
mod range;
mod scalar;
#[cfg(any(test, feature = "test-util"))]
#[cfg_attr(coverage_nightly, coverage(off))]
mod test_support;
#[cfg(test)]
mod test_support_tests;
mod uri;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod x86;

#[cfg(target_arch = "aarch64")]
mod arm;

#[cfg(any(test, all(feature = "benchmarking", feature = "std")))]
pub mod tracking;

#[cfg(any(test, feature = "benchmarking"))]
pub mod benchmarking;

#[cfg(any(test, feature = "benchmarking", feature = "test-util"))]
#[doc(inline)]
pub use api::{Backend, backend, backend_for, simd_threshold};
#[doc(inline)]
pub use api::{
    all_base64_alphabet, as_simple_uri_reference, ascii_str, eq_ignore_ascii_case, find_either, find_interesting, is_field_value,
    is_simple_uri_path, is_token, is_token68, scan_byte_range_set, scan_token_list,
};
#[doc(inline)]
pub use list::{EmptyMembers, TokenListScan};
#[cfg(any(test, feature = "test-util"))]
#[doc(hidden)]
pub use test_support::{case_partners, lane_bytes, lanes};
