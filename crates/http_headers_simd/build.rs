// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Declares the exhaustive Miri test configuration for compiler lint checks.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(anvil_miri_exhaustive)");
}
