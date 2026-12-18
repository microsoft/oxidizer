// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Verifies `TrackingAllocator` installed as the process `#[global_allocator]`.

// Wrapping `std::alloc::System` in a custom `#[global_allocator]` triggers a known
// Windows Miri Stacked Borrows false positive in `std::sys::alloc::windows::dealloc`
// for over-aligned allocations inside libtest. Unit tests in `tracking.rs` retain
// direct Miri coverage of `TrackingAllocator`'s `GlobalAlloc` methods.
#![cfg(not(miri))]
#![expect(clippy::unwrap_used, reason = "test failures provide sufficient context")]

use std::alloc::{GlobalAlloc, Layout};
use std::slice;

use http_headers_simd::tracking::{TrackingAllocator, allocation_delta, allocation_stats, reset_peak_live_bytes};

#[global_allocator]
static ALLOCATOR: TrackingAllocator = TrackingAllocator::new();

fn smoke_check_global_installation() {
    let boxed = Box::new([0xAA_u8; 128]);
    assert_eq!(boxed[0], 0xAA);
    assert_eq!(boxed[127], 0xAA);

    let mut buffer = Vec::with_capacity(64);
    buffer.extend_from_slice(&[0x55_u8; 64]);
    buffer.reserve(512);
    buffer.truncate(32);
    buffer.shrink_to_fit();
    assert_eq!(buffer.len(), 32);
    assert!(buffer.iter().all(|&byte| byte == 0x55));
}

fn assert_explicit_global_alloc_lifecycle() {
    let layout_128 = Layout::from_size_align(128, 8).unwrap();
    let layout_64 = Layout::from_size_align(64, 8).unwrap();
    let layout_512 = Layout::from_size_align(512, 8).unwrap();
    let layout_32 = Layout::from_size_align(32, 8).unwrap();

    reset_peak_live_bytes();
    let before = allocation_stats();

    // SAFETY: `layout_128` has non-zero size and valid power-of-two alignment.
    let first = unsafe { ALLOCATOR.alloc(layout_128) };
    assert!(!first.is_null());
    // SAFETY: `first` points to 128 writable bytes allocated with `layout_128`.
    unsafe { slice::from_raw_parts_mut(first, 128).fill(0xAA) };
    let after_first = allocation_delta(before, allocation_stats());
    assert_eq!(after_first.allocations, 1);
    assert_eq!(after_first.allocated_bytes, 128);
    assert_eq!(after_first.live_bytes, 128);
    assert_eq!(after_first.peak_live_bytes, 128);

    // SAFETY: `layout_64` has non-zero size and valid power-of-two alignment.
    let second = unsafe { ALLOCATOR.alloc_zeroed(layout_64) };
    assert!(!second.is_null());
    assert!(
        // SAFETY: `second` points to 64 initialized zero bytes allocated with `layout_64`.
        unsafe { slice::from_raw_parts(second, 64) }.iter().all(|&byte| byte == 0)
    );
    let before_grow = allocation_stats();

    // SAFETY: `second` is live for `layout_64` and `512` is a valid non-zero size.
    let grown = unsafe { ALLOCATOR.realloc(second, layout_64, 512) };
    assert!(!grown.is_null());
    let grow_delta = allocation_delta(before_grow, allocation_stats());
    assert_eq!(grow_delta.allocations, 1);
    assert_eq!(grow_delta.allocated_bytes, 512 - 64);
    let after_grow = allocation_delta(before, allocation_stats());
    assert_eq!(after_grow.live_bytes, 128 + 512);
    assert_eq!(after_grow.peak_live_bytes, 128 + 512);

    let before_shrink = allocation_stats();
    // SAFETY: `grown` is live for `layout_512` and `32` is a valid non-zero size.
    let shrunk = unsafe { ALLOCATOR.realloc(grown, layout_512, 32) };
    assert!(!shrunk.is_null());
    let shrink_delta = allocation_delta(before_shrink, allocation_stats());
    assert_eq!(shrink_delta.allocations, 0);
    assert_eq!(shrink_delta.allocated_bytes, 0);
    let after_shrink = allocation_delta(before, allocation_stats());
    assert_eq!(after_shrink.live_bytes, 128 + 32);
    assert_eq!(after_shrink.peak_live_bytes, 128 + 512);

    // SAFETY: `shrunk` is live for `layout_32`.
    unsafe { ALLOCATOR.dealloc(shrunk, layout_32) };
    // SAFETY: `first` is live for `layout_128`.
    unsafe { ALLOCATOR.dealloc(first, layout_128) };
    let after_drop = allocation_delta(before, allocation_stats());
    assert_eq!(after_drop.live_bytes, 0);
    assert_eq!(after_drop.peak_live_bytes, 128 + 512);
}

#[test]
fn global_allocator_installation_and_explicit_lifecycle() {
    // Keep global-installation smoke coverage separate from required counter deltas, and run both
    // sequentially in a single test so concurrent test-runner threads cannot perturb live counts.
    smoke_check_global_installation();
    assert_explicit_global_alloc_lifecycle();
}
