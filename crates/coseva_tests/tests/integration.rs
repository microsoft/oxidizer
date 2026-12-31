// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Compiled behavior and hygiene of the exported macros.
//!
//! The `coseva` package is depended on under the name `renamed_coseva` (see
//! this test package's `Cargo.toml`). Binding it back to the crate-root name
//! `coseva` is all a downstream consumer needs for the derive's absolute
//! `::coseva::…` paths and the exported `csv_format!` macro to resolve.

#![expect(dead_code, reason = "derived input fields exercise generated code without every field being read")]

extern crate renamed_coseva as coseva;

mod cases;
