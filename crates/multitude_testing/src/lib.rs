// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Allocator and drop fixtures for multitude integration tests.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]
#![expect(missing_docs, reason = "private test fixtures")]
#![expect(missing_debug_implementations, reason = "private test fixtures")]
#![expect(clippy::must_use_candidate, reason = "callers use the fixture-returning methods as needed")]
#![expect(
    clippy::new_without_default,
    reason = "constructors with shared fixture state do not imply a general default"
)]
#![expect(
    clippy::too_long_first_doc_paragraph,
    reason = "allocator fixtures explain the injected failure and safe-use limits together"
)]

mod allocators;
mod drops;

use core::hash::{Hash, Hasher};
use std::collections::hash_map::DefaultHasher;

pub use allocators::{
    FailOnceAllocator, FailingAllocator, PanicOnceAllocator, PanicOnceDeallocator, SendFailingAllocator, SendTrackingAllocator,
    SyncFailingAllocator, TrackingAllocator,
};
pub use drops::{DropCounter, Droppy};

pub fn hash_of<T: Hash>(v: &T) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}
