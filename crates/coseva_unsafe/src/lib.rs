// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![no_std]
#![doc(hidden)]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![expect(
    clippy::inline_always,
    clippy::multiple_unsafe_ops_per_block,
    clippy::must_use_candidate,
    clippy::too_many_lines,
    clippy::unnecessary_semicolon,
    reason = "private hot-path internals retain the code shape and API annotations of their \
              former crate-private definitions"
)]
#![cfg_attr(
    target_arch = "x86_64",
    expect(clippy::question_mark, reason = "private x86_64 hot-path internals retain explicit option checks")
)]
//! Internal implementation details for the [`coseva`](https://docs.rs/coseva) crate.
//!
//! Do not depend on this crate directly. Use [`coseva`](https://docs.rs/coseva) instead.
//!
//! The `private-test-util` feature lets tests temporarily disable CPU features. It requires `std`.

extern crate alloc;
#[cfg(any(test, feature = "std"))]
extern crate std;

pub mod buf;
pub mod bytes;
pub mod quote_scan;
pub mod reclaim;
pub mod record;
pub mod search;
pub mod span;
pub mod storage;
#[cfg(any(test, feature = "std"))]
pub mod sync;
#[cfg(any(test, feature = "private-test-util"))]
#[cfg_attr(coverage_nightly, coverage(off))]
#[doc(hidden)]
pub mod test_support;
#[cfg(any(test, feature = "benchmarking"))]
pub mod tuning;
pub mod xxh3;
