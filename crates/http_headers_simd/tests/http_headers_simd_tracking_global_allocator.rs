// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Verifies `TrackingAllocator` installed as the process `#[global_allocator]`.

// Wrapping `std::alloc::System` in a custom `#[global_allocator]` triggers a known
// Windows Miri Stacked Borrows false positive in `std::sys::alloc::windows::dealloc`
// for over-aligned allocations inside libtest. Unit tests in `tracking.rs` retain
// direct Miri coverage of `TrackingAllocator`'s `GlobalAlloc` methods on all platforms,
// and non-Windows Miri runs exercise this process-wide target directly.
#![cfg(not(all(miri, windows)))]
#![expect(clippy::unwrap_used, reason = "test failures provide sufficient context")]

use std::alloc::{Layout, alloc, alloc_zeroed, dealloc, realloc};
use std::hint::black_box;
use std::slice;

use http_headers_simd::tracking::{TrackingAllocator, allocation_delta, allocation_stats, reset_peak_live_bytes};

#[global_allocator]
static ALLOCATOR: TrackingAllocator = TrackingAllocator::new();

fn smoke_check_global_installation() {
    let boxed = black_box(Box::new([0xAA_u8; 128]));
    assert_eq!(boxed[0], 0xAA);
    assert_eq!(boxed[127], 0xAA);

    let mut buffer = Vec::with_capacity(64);
    buffer.extend_from_slice(&[0x55_u8; 64]);
    buffer.reserve(512);
    buffer.truncate(32);
    buffer.shrink_to_fit();
    let buffer = black_box(buffer);
    assert_eq!(buffer.len(), 32);
    assert!(buffer.iter().all(|&byte| byte == 0x55));
}

fn assert_explicit_global_alloc_lifecycle() {
    let layout_128 = Layout::from_size_align(128, 8).unwrap();
    let layout_64 = Layout::from_size_align(64, 8).unwrap();
    let layout_512 = Layout::from_size_align(512, 8).unwrap();
    let layout_32 = Layout::from_size_align(32, 8).unwrap();

    // `ALLOCATOR` is installed process-wide, so libtest's main thread can allocate or
    // deallocate concurrently while this test thread runs. Route calls through the
    // `std::alloc` free functions with `black_box` so LLVM cannot elide heap allocations
    // in release builds, verifying process-global `#[global_allocator]` dispatch and
    // asserting monotonic lower bounds on cumulative counters here; `src/tracking.rs`
    // unit tests verify exact deltas in isolation without installing `TrackingAllocator`
    // globally.
    reset_peak_live_bytes();
    let before = allocation_stats();

    // SAFETY: `layout_128` has non-zero size and valid power-of-two alignment.
    let first = black_box(unsafe { alloc(layout_128) });
    assert!(!first.is_null());
    // SAFETY: `first` points to 128 writable bytes allocated with `layout_128`.
    unsafe { slice::from_raw_parts_mut(first, 128).fill(0xAA) };
    let first = black_box(first);
    let after_first_stats = allocation_stats();
    let after_first = allocation_delta(before, after_first_stats);
    assert!(after_first.allocations >= 1);
    assert!(after_first.allocated_bytes >= 128);
    assert!(after_first_stats.peak_live_bytes >= after_first_stats.live_bytes);

    let before_zeroed = allocation_stats();
    // SAFETY: `layout_64` has non-zero size and valid power-of-two alignment.
    let second = black_box(unsafe { alloc_zeroed(layout_64) });
    assert!(!second.is_null());
    assert!(
        // SAFETY: `second` points to 64 initialized zero bytes allocated with `layout_64`.
        unsafe { slice::from_raw_parts(second, 64) }.iter().all(|&byte| byte == 0)
    );
    let zeroed_delta = allocation_delta(before_zeroed, allocation_stats());
    assert!(zeroed_delta.allocations >= 1);
    assert!(zeroed_delta.allocated_bytes >= 64);

    // SAFETY: `second` points to 64 writable bytes allocated with `layout_64`.
    unsafe { slice::from_raw_parts_mut(second, 64).fill(0x33) };
    let before_grow = allocation_stats();
    // SAFETY: `second` is live for `layout_64` and `512` is a valid non-zero size.
    let grown = black_box(unsafe { realloc(black_box(second), layout_64, 512) });
    assert!(!grown.is_null());
    assert!(
        // SAFETY: `grown` preserves the original 64-byte prefix.
        unsafe { slice::from_raw_parts(grown, 64) }.iter().all(|&byte| byte == 0x33)
    );
    let grow_stats = allocation_stats();
    let grow_delta = allocation_delta(before_grow, grow_stats);
    assert!(grow_delta.allocations >= 1);
    assert!(grow_delta.allocated_bytes >= 512 - 64);
    assert!(grow_stats.peak_live_bytes >= grow_stats.live_bytes);

    // SAFETY: `grown` is live for `layout_512` and `32` is a valid non-zero size.
    let shrunk = black_box(unsafe { realloc(black_box(grown), layout_512, 32) });
    assert!(!shrunk.is_null());
    assert!(
        // SAFETY: `shrunk` preserves the 32-byte prefix.
        unsafe { slice::from_raw_parts(shrunk, 32) }.iter().all(|&byte| byte == 0x33)
    );

    // SAFETY: `shrunk` is live for `layout_32`.
    unsafe { dealloc(black_box(shrunk), layout_32) };
    // SAFETY: `first` is live for `layout_128`.
    unsafe { dealloc(black_box(first), layout_128) };
    let after_drop_stats = allocation_stats();
    assert!(after_drop_stats.peak_live_bytes >= after_drop_stats.live_bytes);
}

#[test]
fn global_allocator_installation_and_explicit_lifecycle() {
    smoke_check_global_installation();
    assert_explicit_global_alloc_lifecycle();
}
