// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![no_std]
#![doc(hidden)]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
//! Internal implementation details for the [`coseva`](https://docs.rs/coseva) crate.
//!
//! Do not depend on this crate directly. Use [`coseva`](https://docs.rs/coseva) instead.
//!
//! The `private-test-util` feature lets tests temporarily mask selected x86 CPU
//! features when `coseva` chooses an implementation on the current thread. It
//! requires `std`.

extern crate alloc;
#[cfg(any(test, feature = "std"))]
extern crate std;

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
pub mod write_buf;
pub mod xxh3;
