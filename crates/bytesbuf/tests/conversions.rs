// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Vector conversions and compatibility with the `bytes` crate.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

mod conversions {
    mod buf;
    mod from_bytes;
    mod from_vec;
    bytesbuf_testing::define_test_memory!();
    mod to_bytes;
    mod view;
}
