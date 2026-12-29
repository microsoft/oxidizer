// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Allocator and drop fixtures for multitude integration tests.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]

mod allocators;
mod drops;

use core::hash::{Hash, Hasher};
use std::collections::hash_map::DefaultHasher;

pub use allocators::{
    FailOnceAllocator, FailingAllocator, PanicOnceAllocator, PanicOnceDeallocator, SendFailingAllocator, SendTrackingAllocator,
    TrackingAllocator,
};
pub use drops::{DropCounter, Droppy};

/// Calculates the standard-library hash of a value.
#[must_use]
pub fn hash_of<T: Hash + ?Sized>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}
