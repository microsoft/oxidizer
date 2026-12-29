// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Fixtures for performables integration tests.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]
#![expect(missing_docs, reason = "private test fixtures")]
#![expect(missing_debug_implementations, reason = "private test fixtures")]

pub mod edge_cases;
pub mod serializer;
pub mod waker;
