// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(not(test))]
use alloc::vec::Vec;
use std::num::NonZero;

use thread_aware::ThreadAware;

use crate::BytesBuf;
use crate::mem::testing::std_alloc_block;
use crate::mem::{BlockSize, Memory};

/// A memory provider that delegates 1:1 to the Rust global allocator.
///
/// This is meant for test scenarios where the minimal set of memory provider
/// functionality is desired, to establish maximally controlled conditions.
///
/// # Performance
///
/// For general-purpose public use, the [`GlobalPool`][1] should be used instead,
/// as it is geared for actual efficiency - this here is just a simple passthrough implementation.
///
/// # Examples
///
/// Reserving memory returns exactly the requested capacity:
///
/// ```
/// use bytesbuf::BytesView;
/// use bytesbuf::mem::Memory;
/// use bytesbuf::mem::testing::TransparentMemory;
///
/// let memory = TransparentMemory::new();
///
/// // Capacity exactly matches the requested amount.
/// let buf = memory.reserve(100);
/// assert_eq!(buf.capacity(), 100);
///
/// // The resulting byte sequence uses a single contiguous slice.
/// let data = BytesView::copied_from_slice(b"Hello, world!", &memory);
/// assert_eq!(data.first_slice().len(), 13); // Entire content in one slice.
/// ```
///
/// [1]: crate::mem::GlobalPool
#[derive(Clone, Debug, Default, ThreadAware)]
pub struct TransparentMemory {
    // We may add more fields later, so this is a placeholder to ensure we do not empty-type this.
    _placeholder: (),
}

impl TransparentMemory {
    /// Creates a new instance of the memory provider.
    #[must_use]
    pub const fn new() -> Self {
        Self { _placeholder: () }
    }

    /// Reserves exactly `min_bytes` bytes of memory capacity.
    ///
    /// The memory reservation request will always be fulfilled, obtaining more memory from the
    /// operating system if necessary.
    ///
    /// # Zero-sized reservations
    ///
    /// Reserving zero bytes of memory is a valid operation and will return a [`BytesBuf`]
    /// with zero bytes of capacity.
    ///
    /// # Panics
    ///
    /// May panic if the operating system runs out of memory.
    #[must_use]
    #[expect(clippy::unused_self, reason = "for potential future functionality enrichment")]
    pub fn reserve(&self, len: usize) -> crate::BytesBuf {
        reserve(len)
    }
}

impl Memory for TransparentMemory {
    fn reserve(&self, min_bytes: usize) -> crate::BytesBuf {
        self.reserve(min_bytes)
    }
}

fn reserve(min_bytes: usize) -> crate::BytesBuf {
    // #[gamma::skip(expr.decrement, reason = "internal block-size cap of BlockSize::MAX - 1 produces an observably identical result; exercising > BlockSize::MAX requires >4 GiB allocation")]
    reserve_with_max_block_size(min_bytes, BlockSize::MAX as usize)
}

/// Runs the reservation path with a controlled block limit for bounded tests.
fn reserve_with_max_block_size(min_bytes: usize, max_block_size: usize) -> crate::BytesBuf {
    debug_assert!(
        max_block_size <= BlockSize::MAX as usize,
        "max_block_size must not exceed BlockSize::MAX"
    );

    let Some(min_bytes) = NonZero::new(min_bytes) else {
        return BytesBuf::default();
    };

    let block_count = reservation_block_count(min_bytes.get(), max_block_size);
    let mut bytes_remaining = min_bytes.get();

    let mut blocks = Vec::with_capacity(block_count);

    for _ in 0..block_count {
        let bytes_in_block = reservation_block_size(bytes_remaining, max_block_size);

        bytes_remaining = bytes_remaining
            .checked_sub(bytes_in_block.get() as usize)
            .expect("negative bytes remaining - algorithm error");

        blocks.push(std_alloc_block::allocate(bytes_in_block));
    }

    BytesBuf::from_blocks(blocks)
}

fn reservation_block_count(bytes: usize, max_block_size: usize) -> usize {
    bytes.div_ceil(max_block_size)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "the usize never contains a value outside bounds of BlockSize - guarded by min()"
)]
fn reservation_block_size(bytes_remaining: usize, max_block_size: usize) -> NonZero<BlockSize> {
    NonZero::new(crate::constants::split_block_length(bytes_remaining, max_block_size) as BlockSize)
        .expect("ran out of bytes before calculated block count - the math must be wrong")
}

#[test]
fn transparent_reservation_plans_keep_exact_block_counts_and_lengths() {
    let maximum = BlockSize::MAX as usize;
    let cases = [
        Some((1, 1)),
        Some((maximum - 1, 1)),
        Some((maximum, 1)),
        maximum.checked_add(1).map(|bytes| (bytes, 2)),
        maximum.checked_mul(2).map(|bytes| (bytes, 2)),
        usize::try_from(5_000_000_000_u64).ok().map(|bytes| {
            let count = bytes.div_ceil(maximum);
            (bytes, count)
        }),
    ];
    for (bytes, expected_count) in cases.into_iter().flatten() {
        let count = reservation_block_count(bytes, maximum);
        assert_eq!(count, expected_count);
        let mut remaining = bytes;
        let mut blocks = Vec::new();
        for _ in 0..count {
            let size = reservation_block_size(remaining, maximum).get() as usize;
            blocks.push(size);
            remaining -= size;
        }
        assert_eq!(remaining, 0);
        assert_eq!(blocks.iter().sum::<usize>(), bytes);
        assert_eq!(blocks[0], bytes.min(maximum));
        if Some(bytes) == maximum.checked_add(1) {
            assert_eq!(blocks, [maximum, 1]);
        }
    }
}

#[test]
fn transparent_reservation_preserves_contents_across_small_blocks() {
    let mut buffer = reserve_with_max_block_size(10, 3);
    assert_eq!(buffer.capacity(), 10);
    for byte in b"abcdefghij" {
        buffer.put_byte(*byte);
    }

    let data = buffer.consume_all();
    let mut lengths: Vec<_> = data.slices().map(|(slice, _)| slice.len()).collect();
    lengths.sort_unstable();
    let reconstructed: Vec<_> = data.slices().flat_map(|(slice, _)| slice.iter()).copied().collect();
    assert_eq!(lengths, [1, 3, 3, 3]);
    assert_eq!(reconstructed, b"abcdefghij");
    assert_eq!(data.len(), 10);
}
