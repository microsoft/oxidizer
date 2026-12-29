// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Make the shared fixture's test-only scope explicit for coverage filtering.
#![cfg(test)]

use bytesbuf_testing::define_test_memory_block;

define_test_memory_block!(crate::mem);
