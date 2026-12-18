// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared providers for the crate's unit tests.

use bytesbuf::alloc::DynAllocator;

/// Supplies the default allocator used by the unit-test binary.
#[expect(dead_code, reason = "available to unit tests when serialize feature is enabled")]
pub(crate) const fn default_allocator() -> DynAllocator {
    DynAllocator::global()
}
