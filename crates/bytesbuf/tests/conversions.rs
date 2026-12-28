// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Compatibility with the `bytes` crate.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

mod conversions {
    use bytesbuf_testing::define_test_memory;

    mod buf;
    mod from_bytes;
    define_test_memory!();
    mod to_bytes;
    mod view;
}
