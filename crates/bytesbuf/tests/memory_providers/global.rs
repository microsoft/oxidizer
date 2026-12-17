// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests behavior through the public API.

use bytesbuf::mem::{BlockSize, GlobalPool, MemoryShared};
use static_assertions::assert_impl_all;
use thread_aware::{Relocator, ThreadAware};

/// Largest block supplied by the global memory provider.
const MAX_BLOCK_SIZE: usize = 65_536;

assert_impl_all!(GlobalPool: MemoryShared, ThreadAware);

#[test]
fn smoke_test() {
    let memory = GlobalPool::new();

    // Nothing to assert with 0-sized, any capacity is acceptable. Just as long as it works.
    _ = memory.reserve(0);

    let builder = memory.reserve(1);
    assert!(builder.capacity() >= 1);

    let builder = memory.reserve(100);
    assert!(builder.capacity() >= 100);

    let builder = memory.reserve(1000);
    assert!(builder.capacity() >= 1000);

    let builder = memory.reserve(10000);
    assert!(builder.capacity() >= 10000);

    let builder = memory.reserve(100_000);
    assert!(builder.capacity() >= 100_000);

    let builder = memory.reserve(1_000_000);
    assert!(builder.capacity() >= 1_000_000);
}

#[test]
fn piece_by_piece() {
    const BLOCK_SIZE: usize = 65_536;
    const LEN_BYTES: BlockSize = 1000;

    // We grab a block of memory and split the single block into multiple views piece by piece.
    let memory = GlobalPool::new();

    let mut buf = memory.reserve(BLOCK_SIZE);

    let mut views = Vec::new();

    while buf.remaining_capacity() > 0 {
        #[expect(clippy::cast_possible_truncation, reason = "intentionally truncating")]
        let value = views.len() as u8;

        buf.put_byte_repeated(value, (LEN_BYTES as usize).min(buf.remaining_capacity()));

        // Sanity check against silly mutations.
        debug_assert!(!buf.is_empty());

        views.push(buf.consume_all());
    }

    #[expect(clippy::cast_possible_truncation, reason = "block size is small")]
    let expected_count = (BLOCK_SIZE as BlockSize).div_ceil(LEN_BYTES);
    assert_eq!(views.len(), expected_count as usize);

    assert!(!views.is_empty());

    for (i, sequence) in views.iter().enumerate() {
        #[expect(clippy::cast_possible_truncation, reason = "intentionally truncating")]
        let expected_value = i as u8;

        assert_eq!(sequence.first_slice()[0], expected_value);
    }
}

#[test]
fn large_content_survives_trip() {
    // The Miri payload enters a second block without filling it; the tail length is arbitrary.
    const PAYLOAD_LEN: usize = if cfg!(miri) { MAX_BLOCK_SIZE + 257 } else { 10 * 1024 * 1024 };

    #[cfg(miri)]
    let pattern = {
        // Bulk initialization keeps the interpreted setup bounded. Sentinels
        // check the bytes on both sides of the physical block boundary and tail.
        let mut pattern = vec![0x5a_u8; PAYLOAD_LEN];
        pattern[0] = 0x11;
        pattern[MAX_BLOCK_SIZE - 1] = 0x22;
        pattern[MAX_BLOCK_SIZE] = 0x33;
        pattern[PAYLOAD_LEN - 1] = 0x44;
        pattern
    };
    #[cfg(not(miri))]
    let pattern = testing::repeating_incrementing_bytes().take(PAYLOAD_LEN).collect::<Vec<_>>();

    let memory = GlobalPool::new();

    let mut buf = memory.reserve(PAYLOAD_LEN);

    buf.put_slice(pattern.as_slice());

    let message = buf.consume_all();

    // Verify the sequence contains the expected pattern
    assert_eq!(message.len(), PAYLOAD_LEN);
    assert_eq!(message, pattern.as_slice());
}

#[test]
fn two_large_views_different_patterns() {
    // Each Miri payload enters a second block without filling it; the tail length is arbitrary.
    const PAYLOAD_LEN: usize = if cfg!(miri) { MAX_BLOCK_SIZE + 257 } else { 10 * 1024 * 1024 };

    #[cfg(miri)]
    let (pattern1, pattern2) = {
        // Distinct bulk patterns and sentinels prove that simultaneous views
        // remain independent across the physical block boundary.
        let mut first = vec![0x3c_u8; PAYLOAD_LEN];
        let mut second = vec![0xc3_u8; PAYLOAD_LEN];
        first[0] = 0x01;
        first[MAX_BLOCK_SIZE - 1] = 0x02;
        first[MAX_BLOCK_SIZE] = 0x03;
        first[PAYLOAD_LEN - 1] = 0x04;
        second[0] = 0xf1;
        second[MAX_BLOCK_SIZE - 1] = 0xf2;
        second[MAX_BLOCK_SIZE] = 0xf3;
        second[PAYLOAD_LEN - 1] = 0xf4;
        (first, second)
    };
    #[cfg(not(miri))]
    let pattern1 = testing::repeating_incrementing_bytes().take(PAYLOAD_LEN).collect::<Vec<_>>();

    #[cfg(not(miri))]
    let pattern2 = testing::repeating_reverse_incrementing_bytes()
        .take(PAYLOAD_LEN)
        .collect::<Vec<_>>();

    let memory = GlobalPool::new();

    // Create the first sequence with its distinct pattern.
    let mut sb1 = memory.reserve(PAYLOAD_LEN);
    sb1.put_slice(pattern1.as_slice());

    // Create the second sequence with another distinct pattern.
    let mut sb2 = memory.reserve(PAYLOAD_LEN);
    sb2.put_slice(pattern2.as_slice());

    let view1 = sb1.consume_all();
    let view2 = sb2.consume_all();

    // Verify both views have correct size
    assert_eq!(view1.len(), PAYLOAD_LEN);
    assert_eq!(view2.len(), PAYLOAD_LEN);

    assert_eq!(view1, pattern1.as_slice());
    assert_eq!(view2, pattern2.as_slice());
}

#[test]
fn small_reservation_has_requested_capacity() {
    let memory = GlobalPool::new();

    let buf = memory.reserve(500);
    assert!(buf.capacity() >= 500);
    assert!(buf.is_empty());
}

#[test]
fn reservation_at_1k_has_requested_capacity() {
    let memory = GlobalPool::new();

    let buf = memory.reserve(1024);
    assert!(buf.capacity() >= 1024);
    assert!(buf.is_empty());
}

#[test]
fn reservation_over_1k_has_requested_capacity() {
    let memory = GlobalPool::new();

    let buf = memory.reserve(1025);
    assert!(buf.capacity() >= 1025);
    assert!(buf.is_empty());
}

#[test]
fn reservation_at_4k_has_requested_capacity() {
    let memory = GlobalPool::new();

    let buf = memory.reserve(4096);
    assert!(buf.capacity() >= 4096);
    assert!(buf.is_empty());
}

#[test]
fn reservation_over_4k_has_requested_capacity() {
    let memory = GlobalPool::new();

    let buf = memory.reserve(4097);
    assert!(buf.capacity() >= 4097);
    assert!(buf.is_empty());
}

#[test]
fn reservation_at_16k_has_requested_capacity() {
    let memory = GlobalPool::new();

    let buf = memory.reserve(16_384);
    assert!(buf.capacity() >= 16_384);
    assert!(buf.is_empty());
}

#[test]
fn reservation_over_16k_has_requested_capacity() {
    let memory = GlobalPool::new();

    let buf = memory.reserve(16_385);
    assert!(buf.capacity() >= 16_385);
    assert!(buf.is_empty());
}

#[test]
fn reservation_at_64k_has_requested_capacity() {
    let memory = GlobalPool::new();

    let buf = memory.reserve(65_536);
    assert!(buf.capacity() >= 65_536);
    assert!(buf.is_empty());
}

#[test]
fn medium_reservation_has_requested_capacity() {
    let memory = GlobalPool::new();

    let buf = memory.reserve(70_000);
    assert!(buf.capacity() >= 70_000);
    assert!(buf.is_empty());
}

#[test]
fn large_reservation_has_requested_capacity() {
    let memory = GlobalPool::new();

    let buf = memory.reserve(200_000);
    assert!(buf.capacity() >= 200_000);
    assert!(buf.is_empty());
}

#[test]
fn zero_reservation() {
    let memory = GlobalPool::new();

    let buf = memory.reserve(0);
    assert!(buf.is_empty());
}

#[test]
fn reservation_over_64k_has_requested_capacity() {
    let memory = GlobalPool::new();

    let buf = memory.reserve(66_036);
    assert!(buf.capacity() >= 66_036);
    assert!(buf.is_empty());
}

#[test]
fn relocated_pool_works() {
    let mut memory = GlobalPool::new();

    // Allocate from the original pool.
    let mut buf = memory.reserve(100);
    buf.put_byte(42);
    let view = buf.consume_all();
    assert_eq!(view.first_slice()[0], 42);

    // Relocate the pool to a different thread coordinate.
    _ = Relocator::between_threads().relocate(&mut memory);

    // The relocated pool should work independently.
    let mut buf2 = memory.reserve(200);
    buf2.put_byte(99);
    let view2 = buf2.consume_all();
    assert_eq!(view2.first_slice()[0], 99);
}
