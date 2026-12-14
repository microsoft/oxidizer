// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Helpers shared across the public-API integration test files.

use std::alloc::Layout;
use std::ptr::NonNull;
use std::sync::Arc as StdArc;
use std::sync::atomic::{AtomicUsize, Ordering};

use allocator_api2::alloc::{AllocError, Allocator, Global};

/// Drops increment a shared counter, so tests can assert exact drop counts.
#[allow(
    dead_code,
    reason = "integration test binaries compile the shared fixture module independently, so not every binary uses the drop counter"
)]
pub(crate) struct DropCounter(pub(crate) StdArc<AtomicUsize>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// A distinct `'static` allocator for pinning tests.
#[derive(Clone, Copy, Debug)]
#[allow(
    dead_code,
    reason = "integration test binaries compile the shared fixture module independently, so only the pinning tests construct this allocator"
)]
pub(crate) struct StaticAllocator;

// SAFETY: allocations and deallocations are forwarded to `Global` unchanged.
unsafe impl Allocator for StaticAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        Global.allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: the caller guarantees that `ptr` refers to a currently
        // allocated block with a fitting `layout`; forwarding both unchanged
        // to `Global` preserves those guarantees.
        unsafe { Global.deallocate(ptr, layout) };
    }
}
