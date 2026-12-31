// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(target_arch = "x86")]
use core::arch::x86::{
    __m256i, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8, _mm256_or_si256, _mm256_set1_epi8, _mm256_testz_si256,
};
#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::{
    __m128i, __m256i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128, _mm_set1_epi8, _mm256_cmpeq_epi8,
    _mm256_loadu_si256, _mm256_movemask_epi8, _mm256_or_si256, _mm256_set1_epi8, _mm256_testz_si256,
};
use core::fmt;

#[cfg(target_arch = "x86_64")]
use super::byte_search::SSE2_BLOCK_BYTES;
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
use super::byte_search::block_mask_neon;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use super::byte_search::{avx2_available, block_mask_avx2};

/// One bit per byte fills the `u32` mask and matches one AVX2 or two NEON vectors.
pub(super) const STRUCTURAL_BLOCK_BYTES: usize = 32;

/// One non-empty 32-byte structural match block from [`StructuralBlocks`].
///
/// Bit `i` of `mask` is set when `input[start + i]` matches one of the three
/// target bytes supplied to [`StructuralBlocks`]. Yielded offsets are absolute
/// byte offsets in `input`, formed as `start + i`.
#[derive(Clone, Copy)]
pub struct StructuralBlock<'input> {
    pub(super) input: &'input [u8],
    pub(super) start: usize,
    pub(super) mask: u32,
}

impl fmt::Debug for StructuralBlock<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StructuralBlock")
            .field("input_len", &self.input.len())
            .field("start", &self.start)
            .field("mask", &self.mask)
            .finish_non_exhaustive()
    }
}

impl StructuralBlock<'_> {
    // gamma::skip(fn_value.some, reason = "mutation causes non-termination or unbounded resource use")
    #[inline]
    pub fn next_offset(&mut self) -> Option<usize> {
        if self.mask == 0 {
            // gamma::skip(option.none_to_some, reason = "mutation causes non-termination or unbounded resource use")
            // #[gamma::skip(option.none_to_some, reason = "interrupted campaign: timeout or out of memory")]
            return None;
        }
        let relative = self.mask.trailing_zeros() as usize;
        // gamma::skip(assign.and_to_or, reason = "mutation causes non-termination or unbounded resource use")
        // gamma::skip(stmt.delete_assign, reason = "mutation causes non-termination or unbounded resource use")
        // gamma::skip(arith.sub_to_add, reason = "mutation causes non-termination or unbounded resource use")
        // gamma::skip(arith.sub_to_div, reason = "mutation causes non-termination or unbounded resource use")
        // gamma::skip(literal.int_decrement, reason = "mutation causes non-termination or unbounded resource use")
        // #[gamma::skip(assign.and_to_or, stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
        // #[gamma::skip(arith.sub_to_add, arith.sub_to_div, reason = "interrupted campaign: timeout or out of memory")]
        // #[gamma::skip(literal.int_decrement, reason = "interrupted campaign: timeout or out of memory")]
        self.mask &= self.mask - 1;
        Some(self.start + relative)
    }

    // gamma::skip(fn_value.some, reason = "mutation causes non-termination or unbounded resource use")
    /// Return the next structural offset and the byte at that offset.
    #[inline]
    pub fn next_match(&mut self) -> Option<(usize, u8)> {
        if self.mask == 0 {
            // gamma::skip(option.none_to_some, reason = "mutation causes non-termination or unbounded resource use")
            return None;
        }
        let relative = self.mask.trailing_zeros() as usize;
        // gamma::skip(assign.and_to_or, reason = "mutation causes non-termination or unbounded resource use")
        self.mask &= self.mask - 1;
        // SAFETY: every set mask bit was computed from a byte in `input`.
        let byte = unsafe { *self.input.get_unchecked(self.start + relative) };
        Some((self.start + relative, byte))
    }

    #[cfg(any(test, feature = "benchmarking"))]
    #[must_use]
    pub const fn count(&self) -> usize {
        self.mask.count_ones() as usize
    }

    #[cfg(any(test, not(all(target_arch = "aarch64", target_feature = "neon"))))]
    pub(super) const fn matches(&self) -> usize {
        self.mask.count_ones() as usize
    }
}

/// Sparse iterator over 32-byte blocks in `input` matching any of three bytes.
///
/// Each block is aligned to the 32-byte grid anchored at `input[0]`. Blocks
/// with no matching byte (after applying `skip_below`) are skipped without
/// being yielded, so each returned [`StructuralBlock`] has at least one match.
pub struct StructuralBlocks<'input> {
    input: &'input [u8],
    first: u8,
    second: u8,
    third: u8,
    /// Grid-aligned start offset of the next 32-byte block to classify.
    pub(super) next_block: usize,
    /// Minimum input offset to report; bits below this offset in the first
    /// resumed block are masked off.
    pub(super) skip_below: usize,
    /// Whether the AVX2 classifier runs. Detecting it once here keeps the
    /// feature check out of the per-block loop.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    avx2: bool,
}

impl fmt::Debug for StructuralBlocks<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("StructuralBlocks");
        debug
            .field("input_len", &self.input.len())
            .field("first", &self.first)
            .field("second", &self.second)
            .field("third", &self.third)
            .field("next_block", &self.next_block)
            .field("skip_below", &self.skip_below);
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        debug.field("avx2", &self.avx2);
        debug.finish_non_exhaustive()
    }
}

impl<'input> StructuralBlocks<'input> {
    #[inline]
    #[must_use]
    pub fn new(input: &'input [u8], first: u8, second: u8, third: u8) -> Self {
        Self {
            input,
            first,
            second,
            third,
            next_block: 0,
            skip_below: 0,
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            avx2: avx2_available(),
        }
    }

    /// Scans `input` from `position`, anchoring the block grid to `input[0]`.
    ///
    /// Because the grid is anchored to the whole input rather than to
    /// `position`, consecutive scans see the same block boundaries.
    /// Yielded offsets are relative to `input[0]`, not to `position`.
    #[inline]
    #[must_use]
    pub fn resume(input: &'input [u8], first: u8, second: u8, third: u8, position: usize) -> Self {
        Self {
            input,
            first,
            second,
            third,
            next_block: position & !(STRUCTURAL_BLOCK_BYTES - 1),
            skip_below: position,
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            avx2: avx2_available(),
        }
    }

    #[inline]
    pub(super) fn block_mask(&self, remaining: &[u8], block_len: usize) -> u32 {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64", all(target_arch = "aarch64", target_feature = "neon")))]
        if
        // #[gamma::skip(relational.eq_to_ne, tag = "equivalent", reason = "the iterator supplies block_len as remaining length capped at 32; a partial input cannot pass split_first_chunk, and scalar classification of a full block produces the identical mask without allocation or state changes")]
        block_len == STRUCTURAL_BLOCK_BYTES
            && let Some((block, _)) = remaining.split_first_chunk::<STRUCTURAL_BLOCK_BYTES>()
        {
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            if self.avx2 {
                // SAFETY: `avx2` holds the runtime detection result, which proved AVX2 support.
                return unsafe { block_mask_avx2(block, self.first, self.second, self.third) };
            }
            #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
            {
                return block_mask_neon::<3>(
                    block,
                    self.first,
                    self.second,
                    self.third,
                    // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is three, so the fourth pure constant argument never participates in a comparison or mask")]
                    0,
                );
            }
        }
        scalar_block_mask(&remaining[..block_len], self.first, self.second, self.third)
    }
}

impl<'input> Iterator for StructuralBlocks<'input> {
    type Item = StructuralBlock<'input>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if self.avx2 && self.next_block < self.input.len() && self.input.len() - self.next_block >= STRUCTURAL_BLOCK_BYTES {
            // SAFETY: `avx2` holds the runtime detection result, which proved AVX2 support.
            let (start, mask, next_offset) =
                unsafe { next_structural_block_avx2(self.input, self.next_block, self.skip_below, self.first, self.second, self.third) };
            self.next_block = next_offset;
            if mask != 0 {
                return Some(StructuralBlock {
                    input: self.input,
                    start,
                    mask,
                });
            }
        }
        while
        // gamma::skip(relational.lt_to_le, reason = "mutation causes non-termination or unbounded resource use")
        // gamma::skip(cond.negate, reason = "mutation causes non-termination or unbounded resource use")
        // #[gamma::skip(cond.negate, relational.lt_to_le, reason = "interrupted campaign: timeout or out of memory")]
        self.next_block < self.input.len() {
            let start = self.next_block;
            // gamma::skip(expr.increment, reason = "mutation causes non-termination or unbounded resource use")
            let remaining = &self.input[
            // #[gamma::skip(expr.increment, reason = "interrupted campaign: timeout or out of memory")]
            start..];
            let block_len = remaining.len().min(STRUCTURAL_BLOCK_BYTES);
            let mut mask = self.block_mask(remaining, block_len);
            // gamma::skip(stmt.delete_assign, reason = "mutation causes non-termination or unbounded resource use")
            // gamma::skip(arith.add_to_mul, reason = "mutation causes non-termination or unbounded resource use")
            // gamma::skip(assign_value.default, reason = "mutation causes non-termination or unbounded resource use")
            // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
            self.next_block = start + block_len;
            let skipped = self.skip_below.saturating_sub(start);
            debug_assert!(
                skipped < STRUCTURAL_BLOCK_BYTES,
                "skip distance is not inside the block, so the mask shift below \
                 would overflow"
            );
            mask &= u32::MAX << skipped;
            if mask != 0 {
                return Some(StructuralBlock {
                    input: self.input,
                    start,
                    mask,
                });
            }
        }
        None
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn next_structural_block_avx2(
    input: &[u8],
    mut offset: usize,
    skip_below: usize,
    first: u8,
    second: u8,
    third: u8,
) -> (usize, u32, usize) {
    let len = input.len();
    let ptr = input.as_ptr();
    let v1 = _mm256_set1_epi8(first.cast_signed());
    let v2 = _mm256_set1_epi8(second.cast_signed());
    let v3 = _mm256_set1_epi8(third.cast_signed());

    if skip_below > offset && offset + STRUCTURAL_BLOCK_BYTES <= len {
        // SAFETY: `offset + 32 <= len`.
        let block = unsafe { _mm256_loadu_si256(ptr.add(offset).cast::<__m256i>()) };
        let found = _mm256_or_si256(
            _mm256_or_si256(_mm256_cmpeq_epi8(block, v1), _mm256_cmpeq_epi8(block, v2)),
            _mm256_cmpeq_epi8(block, v3),
        );
        let skipped = skip_below - offset;
        let mask = _mm256_movemask_epi8(found).cast_unsigned() & (u32::MAX << skipped);
        if mask != 0 {
            return (offset, mask, offset + STRUCTURAL_BLOCK_BYTES);
        }
        offset += STRUCTURAL_BLOCK_BYTES;
    }

    // 128-byte (4x32B) fast skip loop for wide/sparse structural scans.
    while offset + 128 <= len {
        // SAFETY: `offset + 128 <= len`.
        let (f0, f1, f2, f3) = unsafe {
            let p = ptr.add(offset);
            let b0 = _mm256_loadu_si256(p.cast::<__m256i>());
            let b1 = _mm256_loadu_si256(p.add(32).cast::<__m256i>());
            let b2 = _mm256_loadu_si256(p.add(64).cast::<__m256i>());
            let b3 = _mm256_loadu_si256(p.add(96).cast::<__m256i>());
            let f0 = _mm256_or_si256(
                _mm256_or_si256(_mm256_cmpeq_epi8(b0, v1), _mm256_cmpeq_epi8(b0, v2)),
                _mm256_cmpeq_epi8(b0, v3),
            );
            let f1 = _mm256_or_si256(
                _mm256_or_si256(_mm256_cmpeq_epi8(b1, v1), _mm256_cmpeq_epi8(b1, v2)),
                _mm256_cmpeq_epi8(b1, v3),
            );
            let f2 = _mm256_or_si256(
                _mm256_or_si256(_mm256_cmpeq_epi8(b2, v1), _mm256_cmpeq_epi8(b2, v2)),
                _mm256_cmpeq_epi8(b2, v3),
            );
            let f3 = _mm256_or_si256(
                _mm256_or_si256(_mm256_cmpeq_epi8(b3, v1), _mm256_cmpeq_epi8(b3, v2)),
                _mm256_cmpeq_epi8(b3, v3),
            );
            (f0, f1, f2, f3)
        };
        let any = _mm256_or_si256(_mm256_or_si256(f0, f1), _mm256_or_si256(f2, f3));
        if _mm256_testz_si256(any, any) == 0 {
            let m0 = _mm256_movemask_epi8(f0).cast_unsigned();
            if m0 != 0 {
                return (offset, m0, offset + 32);
            }
            let m1 = _mm256_movemask_epi8(f1).cast_unsigned();
            if m1 != 0 {
                return (offset + 32, m1, offset + 64);
            }
            let m2 = _mm256_movemask_epi8(f2).cast_unsigned();
            if m2 != 0 {
                return (offset + 64, m2, offset + 96);
            }
            let m3 = _mm256_movemask_epi8(f3).cast_unsigned();
            return (offset + 96, m3, offset + 128);
        }
        offset += 128;
    }

    while offset + STRUCTURAL_BLOCK_BYTES <= len {
        // SAFETY: `offset + 32 <= len`.
        let block = unsafe { _mm256_loadu_si256(ptr.add(offset).cast::<__m256i>()) };
        let found = _mm256_or_si256(
            _mm256_or_si256(_mm256_cmpeq_epi8(block, v1), _mm256_cmpeq_epi8(block, v2)),
            _mm256_cmpeq_epi8(block, v3),
        );
        let mask = _mm256_movemask_epi8(found).cast_unsigned();
        if mask != 0 {
            return (offset, mask, offset + STRUCTURAL_BLOCK_BYTES);
        }
        offset += STRUCTURAL_BLOCK_BYTES;
    }

    (offset, 0, offset)
}

#[inline]
#[cfg_attr(
    all(target_arch = "x86_64", target_feature = "sse2"),
    expect(clippy::cast_ptr_alignment, reason = "SSE2 unaligned loads accept arbitrary byte pointers")
)]
#[cfg_attr(
    all(target_arch = "x86_64", target_feature = "sse2"),
    expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )
)]
fn scalar_block_mask(input: &[u8], first: u8, second: u8, third: u8) -> u32 {
    debug_assert!(
        input.len() <= STRUCTURAL_BLOCK_BYTES,
        "block is wider than the mask has bits, so trailing bytes would be \
         silently dropped from the scan"
    );
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    if input.len() >= SSE2_BLOCK_BYTES {
        // SAFETY: `target_feature = "sse2"` is statically enabled on x86_64 and `input.len() >= 16`.
        let lo = unsafe {
            let v1 = _mm_set1_epi8(first.cast_signed());
            let v2 = _mm_set1_epi8(second.cast_signed());
            let v3 = _mm_set1_epi8(third.cast_signed());
            let block = _mm_loadu_si128(input.as_ptr().cast::<__m128i>());
            let found = _mm_or_si128(
                _mm_or_si128(_mm_cmpeq_epi8(block, v1), _mm_cmpeq_epi8(block, v2)),
                _mm_cmpeq_epi8(block, v3),
            );
            _mm_movemask_epi8(found).cast_unsigned()
        };
        if input.len() == SSE2_BLOCK_BYTES {
            return lo;
        }
        // SAFETY: `input.len() > 16`, so an overlapping 16-byte tail load at `len - 16` is in bounds.
        let hi = unsafe {
            let v1 = _mm_set1_epi8(first.cast_signed());
            let v2 = _mm_set1_epi8(second.cast_signed());
            let v3 = _mm_set1_epi8(third.cast_signed());
            let shift = input.len() - SSE2_BLOCK_BYTES;
            let block = _mm_loadu_si128(input.as_ptr().add(shift).cast::<__m128i>());
            let found = _mm_or_si128(
                _mm_or_si128(_mm_cmpeq_epi8(block, v1), _mm_cmpeq_epi8(block, v2)),
                _mm_cmpeq_epi8(block, v3),
            );
            _mm_movemask_epi8(found).cast_unsigned() << shift
        };
        return lo | hi;
    }
    input.iter().enumerate().fold(0, |mask, (index, &byte)| {
        mask | (u32::from(byte == first || byte == second || byte == third) << index)
    })
}
