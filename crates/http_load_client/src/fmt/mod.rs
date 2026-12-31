// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Fixed-precision formatting of [`SystemTime`][std::time::SystemTime] for tabular output.
//!
//! The variable-precision RFC 3339 output produced by most libraries trims
//! trailing fractional zeros, so successive timestamps can differ in width. That
//! breaks column alignment and defeats lexicographic-equals-chronological sorting
//! in CSV files. [`EcmaScript`] pins the fractional component to exactly three
//! digits (milliseconds), matching the fixed-width profile that other tooling in
//! this project (for example, the .NET client) already emits.
//!
//! This module mirrors the structure of `tick::fmt` so it can be lifted upstream
//! into the `tick` crate with minimal changes.

mod ecma_script;

pub use ecma_script::{EcmaScript, SystemTimeExt};
