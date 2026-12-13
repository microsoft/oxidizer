// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![forbid(unsafe_code)]
#![doc(hidden)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(
    coverage_nightly,
    allow(
        unused_features,
        reason = "coverage_nightly also compiles the non-test library, where cfg(test)-gated coverage(off) attributes are absent"
    )
)]
//! Implementation of the procedural macros for the [`coseva`](https://docs.rs/coseva) crate.
//!
//! Do not depend on this crate directly. Use the re-exports from
//! [`coseva`](https://docs.rs/coseva) instead.

mod attrs;
mod decode;
mod derive;
mod encode;
mod shared;

#[cfg(test)]
use derive::default_root;
#[doc(inline)]
pub use derive::{derive_csv_decode, derive_csv_encode};

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests;
