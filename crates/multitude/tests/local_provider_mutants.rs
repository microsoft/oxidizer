// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Contract tests for local chunk provider accounting and cache behavior.

#![cfg(feature = "stats")]
#![allow(clippy::unwrap_used, reason = "test setup must fail immediately")]

use core::alloc::Layout;

use allocator_api2::alloc::Allocator;
use multitude::LocalArena;

#[test]
fn fresh_provider_statistics_are_zero() {
    let stats = LocalArena::new().stats();

    assert_eq!(stats.normal_chunks_allocated, 0);
    assert_eq!(stats.oversized_chunks_allocated, 0);
    assert_eq!(stats.normal_chunks_reused, 0);
    assert_eq!(stats.total_bytes_allocated, 0);
    assert_eq!(stats.peak_bytes_allocated, 0);
    assert_eq!(stats.cached_chunks, 0);
    assert_eq!(stats.cached_bytes, 0);
    assert_eq!(stats.wasted_tail_bytes, 0);
    assert_eq!(stats.normal_chunks_allocated_since_reset, 0);
    assert_eq!(stats.oversized_chunks_allocated_since_reset, 0);
    assert_eq!(stats.backing_bytes_allocated_since_reset, 0);
    assert_eq!(stats.normal_chunks_reused_since_reset, 0);
}

#[test]
fn normal_provider_statistics_track_allocation_cache_and_reset() {
    let mut arena = LocalArena::builder().with_capacity(1024).build();
    let cached = arena.stats();
    assert_eq!(cached.normal_chunks_allocated, 1);
    assert_eq!(cached.normal_chunks_allocated_since_reset, 1);
    assert_eq!(cached.backing_bytes_allocated_since_reset, 1024);
    assert_eq!(cached.total_bytes_allocated, 1024);
    assert_eq!(cached.peak_bytes_allocated, 1024);
    assert_eq!(cached.cached_chunks, 1);
    assert_eq!(cached.cached_bytes, 1024);

    let owner = arena.alloc_rc(7_u8);
    let acquired = arena.stats();
    assert_eq!(acquired.normal_chunks_allocated, 1);
    assert_eq!(acquired.normal_chunks_reused, 1);
    assert_eq!(acquired.normal_chunks_reused_since_reset, 1);
    assert_eq!(acquired.cached_chunks, 0);
    assert_eq!(acquired.cached_bytes, 0);

    arena.reset();
    let reset = arena.stats();
    assert_eq!(reset.normal_chunks_allocated_since_reset, 0);
    assert_eq!(reset.oversized_chunks_allocated_since_reset, 0);
    assert_eq!(reset.backing_bytes_allocated_since_reset, 0);
    assert_eq!(reset.normal_chunks_reused_since_reset, 0);
    drop(owner);

    let returned = arena.stats();
    assert_eq!(returned.cached_chunks, 1);
    assert_eq!(returned.cached_bytes, 1024);
    let replacement = arena.alloc_rc(9_u8);
    assert_eq!(*replacement, 9);
    assert_eq!(arena.stats().normal_chunks_reused, 1);
    assert_eq!(arena.stats().normal_chunks_reused_since_reset, 0);
}

#[test]
fn provider_statistics_keep_peak_and_oversized_accounting_exact() {
    let arena = LocalArena::builder().with_capacity(512).max_normal_alloc(4096).build();
    let first = arena.alloc_rc(1_u8);
    let second = arena.alloc_box([0_u8; 700]);
    let normal = arena.stats();
    assert!(normal.total_bytes_allocated > 512);
    assert_eq!(normal.peak_bytes_allocated, normal.total_bytes_allocated);
    assert_eq!(normal.normal_chunks_allocated, 2);
    assert_eq!(normal.backing_bytes_allocated_since_reset, normal.total_bytes_allocated);
    drop((first, second));

    let oversized = LocalArena::builder().max_normal_alloc(4096).build();
    let value = oversized.alloc_box([0_u8; 8192]);
    let allocated = oversized.stats();
    assert_eq!(allocated.normal_chunks_allocated, 0);
    assert_eq!(allocated.oversized_chunks_allocated, 1);
    assert_eq!(allocated.oversized_chunks_allocated_since_reset, 1);
    assert!(allocated.total_bytes_allocated > 8192);
    assert_eq!(allocated.peak_bytes_allocated, allocated.total_bytes_allocated);
    drop(value);
    assert_eq!(oversized.stats().total_bytes_allocated, 0);
    assert_eq!(oversized.stats().oversized_chunks_allocated, 1);
}

#[test]
fn reset_discards_wasted_tail_statistics() {
    let mut arena = LocalArena::builder().with_capacity(512).max_normal_alloc(4096).build();
    let local = arena.alloc(1_u8);
    drop(local);
    _ = arena.alloc_box([0_u8; 700]);
    assert!(arena.stats().wasted_tail_bytes > 0);

    arena.reset();
    assert_eq!(arena.stats().wasted_tail_bytes, 0);
}

#[test]
fn cache_floor_refund_preserves_exact_backing_accounting() {
    let arena = LocalArena::builder()
        .with_capacity(512)
        .max_normal_alloc(4096)
        .byte_budget(1536)
        .build();

    let _value = arena.alloc_box([0_u8; 700]);

    let stats = arena.stats();
    assert_eq!(stats.total_bytes_allocated, 1024);
    assert_eq!(stats.cached_bytes, 0);
    assert_eq!(stats.peak_bytes_allocated, 1024);
}

#[test]
fn reset_clears_oversized_allocation_generation_counter() {
    let mut arena = LocalArena::builder().max_normal_alloc(4096).build();
    let _value = arena.alloc_box([0_u8; 8192]);
    assert_eq!(arena.stats().oversized_chunks_allocated_since_reset, 1);

    arena.reset();

    assert_eq!(arena.stats().oversized_chunks_allocated_since_reset, 0);
}

#[test]
fn releasing_one_byte_waste_updates_live_statistics_exactly() {
    use std::ptr::NonNull;

    let arena = LocalArena::builder().with_capacity(512).max_normal_alloc(4096).build();
    let allocator = &arena;
    let byte_layout = Layout::from_size_align(1, 1).unwrap();
    let mut allocations = std::vec::Vec::<NonNull<u8>>::new();
    let mut single_byte_tail_found = false;

    for _ in 0..512 {
        allocations.push(allocator.allocate(byte_layout).unwrap().cast());
        if arena.stats().wasted_tail_bytes == 1 {
            single_byte_tail_found = true;
            break;
        }
    }
    assert!(single_byte_tail_found, "one-byte arena chunks must expose each remaining byte");

    let retained = allocator.allocate(Layout::from_size_align(2, 1).unwrap()).unwrap().cast::<u8>();
    let with_retired_waste = arena.stats().wasted_tail_bytes;

    for pointer in allocations {
        // SAFETY: each pointer came from this allocator with `byte_layout`.
        unsafe { allocator.deallocate(pointer, byte_layout) };
    }

    assert_eq!(
        with_retired_waste - arena.stats().wasted_tail_bytes,
        1,
        "releasing the retired chunk must subtract its exact recorded waste"
    );
    // SAFETY: `retained` came from this allocator with the matching layout.
    unsafe { allocator.deallocate(retained, Layout::from_size_align(2, 1).unwrap()) };
}
