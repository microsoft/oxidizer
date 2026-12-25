// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared test helpers used by per-module unit tests in `src/`.
//!
//! Only compiled under `cfg(test)`.

#![expect(dead_code, reason = "shared test scaffolding; not every helper is used by every test module")]
#![cfg_attr(coverage_nightly, coverage(off))]

use core::alloc::Layout;
use core::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use allocator_api2::alloc::{AllocError, Allocator, Global};

use crate::internal::constants::CHUNK_ALIGN;

/// A highly aligned fixture that remains below the smart-pointer cap.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(any(test, feature = "bytemuck"), derive(bytemuck::Zeroable))]
#[cfg_attr(any(test, feature = "zerocopy"), derive(zerocopy::FromZeros))]
#[repr(C, align(4096))]
pub(crate) struct SmartPtrOverAligned(pub(crate) u8);

/// [`SmartPtrOverAligned`] with a destructor, for paths that branch on
/// `needs_drop::<T>()`.
#[derive(Debug)]
#[repr(C, align(4096))]
pub(crate) struct SmartPtrOverAlignedDrop(pub(crate) u8);

#[expect(clippy::empty_drop, reason = "the impl exists to make needs_drop::<T>() true")]
impl Drop for SmartPtrOverAlignedDrop {
    fn drop(&mut self) {}
}

/// A highly aligned fixture that remains below the chunk cap.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(any(test, feature = "bytemuck"), derive(bytemuck::Zeroable))]
#[cfg_attr(any(test, feature = "zerocopy"), derive(zerocopy::FromZeros))]
#[repr(C, align(8192))]
pub(crate) struct ChunkOverAligned(pub(crate) u8);

// These portable fixtures stay below the production caps. Their 1:2
// smart-pointer-to-chunk ratio preserves the boundary used by synthetic-cap tests.
const _: () = {
    assert!(align_of::<ChunkOverAligned>() < CHUNK_ALIGN);
    assert!(align_of::<SmartPtrOverAligned>() == align_of::<ChunkOverAligned>() / 2);
    assert!(align_of::<SmartPtrOverAlignedDrop>() == align_of::<SmartPtrOverAligned>());
};

/// Send-and-Sync allocator that fails after a fixed number of successful
/// allocations.
#[derive(Clone)]
struct FailingAllocator {
    remaining: Arc<AtomicUsize>,
}

impl FailingAllocator {
    fn new(allow_n_allocs: usize) -> Self {
        Self {
            remaining: Arc::new(AtomicUsize::new(allow_n_allocs)),
        }
    }
}

// SAFETY: forwards to Global; counters are atomic.
unsafe impl Allocator for FailingAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let mut cur = self.remaining.load(Ordering::Relaxed);
        loop {
            if cur == 0 {
                return Err(AllocError);
            }
            match self
                .remaining
                .compare_exchange_weak(cur, cur - 1, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
        Global.allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: forwarded per Allocator contract.
        unsafe { Global.deallocate(ptr, layout) };
    }
}
