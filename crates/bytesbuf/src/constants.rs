// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::num::NonZero;

use crate::mem::BlockSize;

// If a lock is poisoned then safety invariants may have been violated and execution cannot
// continue because we can no longer uphold our security and privacy guarantees.
#[cfg(any(test, feature = "std"))]
pub(crate) const ERR_POISONED_LOCK: &str =
    "poisoned lock - cannot continue execution because security and privacy guarantees can no longer be upheld";

/// If a `BytesView` or `BytesBuf` needs to track no more than this many spans, its metadata
/// (and only its metadata) will be entirely allocated inline, without a separate heap allocation.
///
/// The idea is that a typical byte sequence is short and at most experiences non-contiguous memory
/// when either giant (in which case a little extra heap allocation may not hurt much) or when
/// encountering boundary conditions in streaming scenarios (in which case the increase in span
/// count is likely only temporary and will remain under this threshold).
///
/// This is purely an efficiency fine-tuning knob and does not have any effect on correctness.
/// We should fine-tune this based on real-world data if/when we get any.
///
/// Benchmark before changing this value: lowering it to 4 speeds up operations on
/// sequences that stay within 4 spans but regresses those of 5 to 8 spans (which then spill to the
/// heap), and raising it to 16 is slower across the board because the larger inline metadata costs
/// more to move and clone than the heap allocations it avoids. Gather a real-world distribution of
/// span counts at view-creation time before re-tuning, rather than optimizing for a synthetic
/// workload.
///
/// This is contractually PRIVATE but is marked `pub` so benchmarks can reference it.
/// We may also reference it in other Oxidizer crates to ensure that the same constant is
/// used where it needs to match on higher layers for efficiency. Once we separate this
/// package from Oxidizer, we probably need to make this part of the public API.
#[doc(hidden)]
pub const MAX_INLINE_SPANS: usize = 8;

/// Chooses the next block length without exceeding the configured block limit.
pub(crate) fn split_block_length(remaining: usize, max_block_size: NonZero<BlockSize>) -> usize {
    remaining.min(max_block_size.get() as usize)
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    use core::num::NonZero;

    use super::split_block_length;
    use crate::mem::BlockSize;

    #[test]
    fn split_block_length_handles_synthetic_very_large_lengths() {
        let maximum = BlockSize::MAX as usize;
        let max_cap = NonZero::<BlockSize>::MAX;
        let cases = [
            Some((0, 0)),
            Some((maximum - 1, maximum - 1)),
            Some((maximum, maximum)),
            maximum.checked_add(1).map(|input| (input, maximum)),
            maximum.checked_add(1000).map(|input| (input, maximum)),
            maximum.checked_mul(2).map(|input| (input, maximum)),
        ];

        for (remaining, expected) in cases.into_iter().flatten() {
            assert_eq!(split_block_length(remaining, max_cap), expected);
        }
    }
}
