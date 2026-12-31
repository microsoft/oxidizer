// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Declares opt-in compile-time tuning `cfg` flags for `coseva_unsafe`.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(coseva_tune_reclaim)");
}
