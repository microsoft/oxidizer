// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Verifies `TrackingAllocator` installed as the process `#[global_allocator]`.

use http_headers_simd::tracking::{TrackingAllocator, allocation_delta, allocation_stats, reset_peak_live_bytes};

#[global_allocator]
static ALLOCATOR: TrackingAllocator = TrackingAllocator::new();

#[test]
fn global_allocator_tracks_box_and_vec_lifecycle() {
    reset_peak_live_bytes();
    let before = allocation_stats();

    let boxed = Box::new([0xAA_u8; 128]);
    let after_box = allocation_delta(before, allocation_stats());
    assert!(after_box.allocations >= 1);
    assert!(after_box.allocated_bytes >= 128);
    assert!(after_box.live_bytes >= 128);
    assert!(after_box.peak_live_bytes >= 128);

    let mut buffer = Vec::with_capacity(64);
    buffer.extend_from_slice(&[0x55_u8; 64]);
    let before_grow = allocation_stats();
    buffer.reserve(512);
    let grow_delta = allocation_delta(before_grow, allocation_stats());
    assert!(grow_delta.allocations >= 1);
    assert!(grow_delta.allocated_bytes >= 512);

    let before_shrink = allocation_stats();
    buffer.truncate(32);
    buffer.shrink_to_fit();
    let after_shrink = allocation_stats();
    assert!(after_shrink.live_bytes <= before_shrink.live_bytes);

    drop(buffer);
    drop(boxed);
    let after_drop = allocation_delta(before, allocation_stats());
    assert_eq!(after_drop.live_bytes, 0);
    assert!(after_drop.peak_live_bytes >= 512);
}
