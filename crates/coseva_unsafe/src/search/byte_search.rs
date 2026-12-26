// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
use core::arch::aarch64::{uint8x16_t, vaddv_u8, vandq_u8, vceqq_u8, vdupq_n_u8, vget_high_u8, vget_low_u8, vld1q_u8, vorrq_u8};
#[cfg(target_arch = "x86")]
use core::arch::x86::{
    __m256i, _mm256_add_epi64, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8, _mm256_or_si256, _mm256_sad_epu8,
    _mm256_set1_epi8, _mm256_setr_epi8, _mm256_setzero_si256, _mm256_sub_epi8, _mm256_testz_si256,
};
#[cfg(all(target_arch = "x86_64", feature = "std", not(miri)))]
use core::arch::x86_64::{__cpuid, __cpuid_count, _xgetbv};
#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::{
    __m128i, __m256i, _mm_cmpeq_epi8, _mm_cvtsi64_si128, _mm_loadl_epi64, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128, _mm_set1_epi8,
    _mm_unpacklo_epi64, _mm256_add_epi64, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8, _mm256_or_si256, _mm256_sad_epu8,
    _mm256_set1_epi8, _mm256_setr_epi8, _mm256_setzero_si256, _mm256_sub_epi8, _mm256_subs_epu8, _mm256_testz_si256, _pext_u64,
};
#[cfg(test)]
use core::cell::Cell;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use core::mem;
use core::num::NonZeroUsize;
#[cfg(all(any(target_arch = "x86", target_arch = "x86_64"), feature = "std"))]
use core::sync::atomic::{AtomicU8, Ordering};

use super::structural_blocks::STRUCTURAL_BLOCK_BYTES;
#[cfg(any(test, not(all(target_arch = "aarch64", target_feature = "neon"))))]
use super::structural_blocks::StructuralBlocks;

#[cfg(test)]
std::thread_local! {
    pub(super) static PLAIN_SCAN_BYTES: Cell<usize> = const {
        Cell::new(0)
    };
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub(super) const AVX2_BLOCK_BYTES: usize = 32;
#[cfg(target_arch = "x86_64")]
pub(super) const SSE2_BLOCK_BYTES: usize = 16;
const SWAR_ONES: u64 = u64::MAX / u8::MAX as u64;
const SWAR_HIGHS: u64 = SWAR_ONES << 7;
/// How many leading bytes a `_near` search tests on non-SSE2 targets before it
/// switches to vector blocks.
///
/// On `x86_64` with baseline SSE2, `_near` always probes a fixed 16-byte SSE2
/// vector and ignores this constant. On other targets, callers search for the
/// next delimiter, quote, or record ending, which in short fields is a few
/// bytes away; the scalar prefix finds it without the fixed cost of a wider
/// vector search, but costs a test per byte when the hit is far. Sixteen is
/// half an AVX2 block. `benches/tuning.rs` compares 8/16/32 on hits at offsets
/// 8/16/32 and absence in a 256-byte input. Native ISA and hit-distance
/// distributions can change the useful probe length.
#[cfg_attr(
    all(target_arch = "x86_64", target_feature = "sse2", not(test)),
    expect(dead_code, reason = "x86_64 SSE2 uses a 16-byte vector probe instead of the scalar prefix probe")
)]
pub(super) const NEAR_PROBE_BYTES: usize = {
    #[cfg(any(test, feature = "benchmarking"))]
    {
        crate::tuning::threshold(option_env!("COSEVA_TUNE_NEAR_PROBE_BYTES"), 16, 1, 256, 1)
    }
    #[cfg(not(any(test, feature = "benchmarking")))]
    {
        16
    }
};
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
const NEON_BLOCK_BYTES: usize = 32;

/// Locates the first byte equal to `first`.
#[inline]
#[must_use]
pub fn find1(first: u8, input: &[u8]) -> Option<usize> {
    find::<1>(
        input, first,
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is one, so this pure constant argument is ignored by every search kernel")]
        0,
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is one, so this pure constant argument is ignored by every search kernel")]
        0,
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is one, so this pure constant argument is ignored by every search kernel")]
        0,
    )
}

/// Find the last occurrence of `needle` in `input`.
///
/// Used to locate the start of the record containing a candidate hit.
#[must_use]
pub fn rfind1(needle: u8, input: &[u8]) -> Option<usize> {
    let tail = input.len().saturating_sub(
        // #[gamma::skip(literal.int_decrement, literal.int_increment, literal.int_to_one, literal.int_to_zero, tag = "equivalent", reason = "any probe length partitions the input into disjoint suffix and prefix searches in reverse order, returning the same last match without allocation or state changes")]
        16,
    );
    if let Some(at) = input[tail..].iter().rposition(|&byte| byte == needle) {
        return Some(tail + at);
    }
    let input = &input[..tail];
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if input.len() >= AVX2_BLOCK_BYTES && avx2_available() {
        // SAFETY: Runtime detection proved AVX2 support.
        return unsafe { rfind1_avx2(needle, input) };
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    return rfind1_blocks(needle, input, |block| {
        block_mask_neon::<1>(
            block, needle,
            // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is one, so this pure constant argument never participates in a comparison or mask")]
            0,
            // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is one, so this pure constant argument never participates in a comparison or mask")]
            0,
            // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is one, so this pure constant argument never participates in a comparison or mask")]
            0,
        )
    });
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
    return input.iter().rposition(|&byte| byte == needle);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
fn rfind1_avx2(needle: u8, input: &[u8]) -> Option<usize> {
    let needle_vec = _mm256_set1_epi8(needle.cast_signed());
    rfind1_blocks(needle, input, |block| {
        _mm256_movemask_epi8(_mm256_cmpeq_epi8(load_avx2(block), needle_vec)).cast_unsigned()
    })
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64", all(target_arch = "aarch64", target_feature = "neon")))]
#[inline]
fn rfind1_blocks(needle: u8, input: &[u8], mut mask: impl FnMut(&[u8; STRUCTURAL_BLOCK_BYTES]) -> u32) -> Option<usize> {
    let (head, blocks) = input.as_rchunks::<STRUCTURAL_BLOCK_BYTES>();
    for (index, block) in blocks.iter().enumerate().rev() {
        let matches = mask(block);
        if matches != 0 {
            return Some(head.len() + index * STRUCTURAL_BLOCK_BYTES + matches.ilog2() as usize);
        }
    }
    head.iter().rposition(|&byte| byte == needle)
}

#[inline]
#[must_use]
pub fn count1(needle: u8, input: &[u8]) -> usize {
    if
    // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, relational.lt_to_gt, relational.lt_to_le, tag = "equivalent", reason = "all selected counting kernels accept every input length, partition bytes into complete blocks and scalar tails, and count each match once without allocation or observable state changes")]
    input.len() < STRUCTURAL_BLOCK_BYTES {
        return count1_scalar(needle, input);
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if avx2_available() {
        // SAFETY: Runtime detection proved AVX2 support.
        return unsafe { count1_avx2(needle, input) };
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    return count1_neon(needle, input);
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
    return count1_portable(needle, input);
}

/// Count occurrences using only a portable scalar scan.
///
/// This is what runs on a target without a dedicated counting kernel. It is
/// factored out to stay directly reachable from a test on every host.
#[cfg(any(test, not(all(target_arch = "aarch64", target_feature = "neon"))))]
pub(super) fn count1_portable(needle: u8, input: &[u8]) -> usize {
    StructuralBlocks::new(input, needle, needle, needle)
        .map(|block| block.matches())
        .sum()
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
fn count1_neon(needle: u8, input: &[u8]) -> usize {
    let (blocks, tail) = input.as_chunks::<NEON_BLOCK_BYTES>();
    let count = blocks.iter().fold(0, |count, block| {
        count
            + block_mask_neon::<1>(
                block, needle,
                // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is one, so this pure constant argument never participates in a comparison or mask")]
                0,
                // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is one, so this pure constant argument never participates in a comparison or mask")]
                0,
                // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is one, so this pure constant argument never participates in a comparison or mask")]
                0,
            )
            .count_ones() as usize
    });
    count + count1_scalar(needle, tail)
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline]
#[target_feature(enable = "avx2")]
fn load_avx2(block: &[u8; AVX2_BLOCK_BYTES]) -> __m256i {
    lanes!(
        _mm256_setr_epi8,
        block,
        0,
        1,
        2,
        3,
        4,
        5,
        6,
        7,
        8,
        9,
        10,
        11,
        12,
        13,
        14,
        15,
        16,
        17,
        18,
        19,
        20,
        21,
        22,
        23,
        24,
        25,
        26,
        27,
        28,
        29,
        30,
        31,
    )
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[expect(
    clippy::cast_possible_truncation,
    reason = "the summed byte count cannot exceed input.len(), which fits in usize"
)]
fn sum_u64_lanes_avx2(totals: __m256i) -> usize {
    // SAFETY: `__m256i` and `[u64; 4]` are both 256 bits and every bit pattern is valid.
    let lanes = unsafe { mem::transmute::<__m256i, [u64; 4]>(totals) };
    (lanes[0] + lanes[1] + lanes[2] + lanes[3]) as usize
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
fn count1_avx2(needle: u8, input: &[u8]) -> usize {
    let needle_vec = _mm256_set1_epi8(needle.cast_signed());
    let zero = _mm256_setzero_si256();
    let mut totals = zero;
    let (quads, rem) = input.as_chunks::<128>();
    // Each quad adds at most 4 per byte lane, so 60 quads fit in u8 (max 240 <= 255).
    for batch in quads.chunks(60) {
        let mut acc = zero;
        for quad in batch {
            let (blocks, _) = quad.as_chunks::<AVX2_BLOCK_BYTES>();
            acc = _mm256_sub_epi8(acc, _mm256_cmpeq_epi8(load_avx2(&blocks[0]), needle_vec));
            acc = _mm256_sub_epi8(acc, _mm256_cmpeq_epi8(load_avx2(&blocks[1]), needle_vec));
            acc = _mm256_sub_epi8(acc, _mm256_cmpeq_epi8(load_avx2(&blocks[2]), needle_vec));
            acc = _mm256_sub_epi8(acc, _mm256_cmpeq_epi8(load_avx2(&blocks[3]), needle_vec));
        }
        totals = _mm256_add_epi64(totals, _mm256_sad_epu8(acc, zero));
    }
    let (blocks, tail) = rem.as_chunks::<AVX2_BLOCK_BYTES>();
    let mut count = sum_u64_lanes_avx2(totals);
    if !blocks.is_empty() {
        let mut acc = zero;
        for block in blocks {
            acc = _mm256_sub_epi8(acc, _mm256_cmpeq_epi8(load_avx2(block), needle_vec));
        }
        count += sum_u64_lanes_avx2(_mm256_sad_epu8(acc, zero));
    }
    count + count1_scalar(needle, tail)
}

/// Counts occurrences of any of three bytes in `input`.
#[inline]
#[must_use]
pub fn count3(first: u8, second: u8, third: u8, input: &[u8]) -> usize {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if input.len() >= AVX2_BLOCK_BYTES && avx2_available() {
        // SAFETY: Runtime detection proved AVX2 support.
        return unsafe { count3_avx2(first, second, third, input) };
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    if
    // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, relational.ge_to_gt, relational.ge_to_le, tag = "equivalent", reason = "the NEON path counts disjoint complete blocks then its scalar tail; the scalar path counts the same byte membership once, with no allocation or state changes at any length")]
    input.len() >= NEON_BLOCK_BYTES {
        let (blocks, tail) = input.as_chunks::<NEON_BLOCK_BYTES>();
        let count = blocks.iter().fold(0, |count, block| {
            count
                + block_mask_neon::<3>(
                    block, first, second, third,
                    // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is three, so the fourth pure constant argument never participates in a comparison or mask")]
                    0,
                )
                .count_ones() as usize
        });
        return count + count3_scalar(first, second, third, tail);
    }
    count3_scalar(first, second, third, input)
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
fn count3_avx2(first: u8, second: u8, third: u8, input: &[u8]) -> usize {
    let v1 = _mm256_set1_epi8(first.cast_signed());
    let v2 = _mm256_set1_epi8(second.cast_signed());
    let v3 = _mm256_set1_epi8(third.cast_signed());
    let zero = _mm256_setzero_si256();
    let mut totals = zero;
    let (quads, rem) = input.as_chunks::<128>();
    for batch in quads.chunks(60) {
        let mut acc = zero;
        for quad in batch {
            let (blocks, _) = quad.as_chunks::<AVX2_BLOCK_BYTES>();
            for block in blocks {
                let b = load_avx2(block);
                let eq = _mm256_or_si256(
                    _mm256_or_si256(_mm256_cmpeq_epi8(b, v1), _mm256_cmpeq_epi8(b, v2)),
                    _mm256_cmpeq_epi8(b, v3),
                );
                acc = _mm256_sub_epi8(acc, eq);
            }
        }
        totals = _mm256_add_epi64(totals, _mm256_sad_epu8(acc, zero));
    }
    let (blocks, tail) = rem.as_chunks::<AVX2_BLOCK_BYTES>();
    let mut count = sum_u64_lanes_avx2(totals);
    if !blocks.is_empty() {
        let mut acc = zero;
        for block in blocks {
            let b = load_avx2(block);
            let eq = _mm256_or_si256(
                _mm256_or_si256(_mm256_cmpeq_epi8(b, v1), _mm256_cmpeq_epi8(b, v2)),
                _mm256_cmpeq_epi8(b, v3),
            );
            acc = _mm256_sub_epi8(acc, eq);
        }
        count += sum_u64_lanes_avx2(_mm256_sad_epu8(acc, zero));
    }
    count + count3_scalar(first, second, third, tail)
}

/// Counts occurrences of any of three bytes using a portable SWAR scalar loop.
#[inline]
#[must_use]
pub fn count3_scalar(first: u8, second: u8, third: u8, input: &[u8]) -> usize {
    let w1 = SWAR_ONES * u64::from(first);
    let w2 = SWAR_ONES * u64::from(second);
    let w3 = SWAR_ONES * u64::from(third);
    let (words, tail) = input.as_chunks::<8>();
    let mut count = 0usize;
    for chunk in words {
        let word = u64::from_le_bytes(*chunk);
        let mask = exact_zero_byte_mask(word ^ w1) | exact_zero_byte_mask(word ^ w2) | exact_zero_byte_mask(word ^ w3);
        count += mask.count_ones() as usize;
    }
    for &byte in tail {
        count += usize::from(byte == first || byte == second || byte == third);
    }
    count
}

#[inline]
const fn zero_byte_mask(word: u64) -> u64 {
    word.wrapping_sub(SWAR_ONES) & !word & SWAR_HIGHS
}

/// Sets the high bit of each byte lane iff that byte is `0`, with no
/// cross-lane borrow so `count_ones()` is exact for adjacent `0x00, 0x01` bytes.
#[inline]
const fn exact_zero_byte_mask(word: u64) -> u64 {
    let has_low_bits = (word & !SWAR_HIGHS).wrapping_add(!SWAR_HIGHS);
    !(has_low_bits | word) & SWAR_HIGHS
}

pub(super) fn count1_scalar(needle: u8, input: &[u8]) -> usize {
    let needle_word = SWAR_ONES * u64::from(needle);
    let (words, tail) = input.as_chunks::<8>();
    let mut count = 0usize;
    for chunk in words {
        let word = u64::from_le_bytes(*chunk);
        count += exact_zero_byte_mask(word ^ needle_word).count_ones() as usize;
    }
    for &byte in tail {
        count += usize::from(byte == needle);
    }
    count
}

/// Locates the first byte equal to either needle.
#[inline]
#[must_use]
pub fn find2(first: u8, second: u8, input: &[u8]) -> Option<usize> {
    find::<2>(
        input, first, second,
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is two, so this pure constant argument is ignored by every search kernel")]
        0,
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is two, so this pure constant argument is ignored by every search kernel")]
        0,
    )
}

/// Locates the first byte equal to any of three needles, without a scalar prefix.
///
/// The emitter's quoting test uses this: a field is scanned end to end and the
/// overwhelmingly common answer is "no match anywhere", so the scalar prefix
/// that pays off when a hit is expected within a few bytes is pure overhead.
#[inline]
#[must_use]
pub fn find3(first: u8, second: u8, third: u8, input: &[u8]) -> Option<usize> {
    find::<3>(
        input, first, second, third,
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is three, so the fourth pure constant argument is ignored by every search kernel")]
        0,
    )
}

/// Locates the first byte equal to any of four needles, without a scalar prefix.
///
/// The newline-terminated dialects need the fourth needle for `\r`; see
/// [`find3`] for why the scalar prefix is omitted.
#[inline]
#[must_use]
pub fn find4(first: u8, second: u8, third: u8, fourth: u8, input: &[u8]) -> Option<usize> {
    find::<4>(input, first, second, third, fourth)
}

/// Locates the first byte equal to `first`, testing the first few bytes one at
/// a time before switching to vector blocks.
///
/// The scalar prefix pays off when a hit is expected within a few bytes, such
/// as the end of a short field.
#[inline]
#[must_use]
pub fn find1_near(first: u8, input: &[u8]) -> Option<usize> {
    find_near::<1>(
        input, first,
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is one, so this pure constant argument is ignored by every search kernel")]
        0,
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is one, so this pure constant argument is ignored by every search kernel")]
        0,
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is one, so this pure constant argument is ignored by every search kernel")]
        0,
    )
}

/// Locates the first byte equal to either needle; see [`find1_near`].
#[inline]
#[must_use]
pub fn find2_near(first: u8, second: u8, input: &[u8]) -> Option<usize> {
    find_near::<2>(
        input, first, second,
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is two, so this pure constant argument is ignored by every search kernel")]
        0,
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is two, so this pure constant argument is ignored by every search kernel")]
        0,
    )
}

/// Locates the first byte equal to any of three needles; see [`find1_near`].
#[inline]
#[must_use]
pub fn find3_near(first: u8, second: u8, third: u8, input: &[u8]) -> Option<usize> {
    find_near::<3>(
        input, first, second, third,
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is three, so the fourth pure constant argument is ignored by every search kernel")]
        0,
    )
}

/// Locates the first byte equal to any of four needles; see [`find1_near`].
///
/// The general parsing kernel needs this: a `CrLf` dialect must stop on the
/// delimiter, the quote, `\n` and `\r`, and a `MySQL` dialect on the
/// delimiter, the quote, the record ending and `\`. Folding the extra needle
/// into the one comparison chain replaces a second full pass over the field.
#[inline]
#[must_use]
pub fn find4_near(first: u8, second: u8, third: u8, fourth: u8, input: &[u8]) -> Option<usize> {
    find_near::<4>(input, first, second, third, fourth)
}

/// Locates the first byte equal to any of the first `NEEDLES` needles.
///
/// Inputs of at least one block take the vector kernel; shorter ones are
/// scanned a byte at a time.
#[inline]
fn find<const NEEDLES: usize>(input: &[u8], first: u8, second: u8, third: u8, fourth: u8) -> Option<usize> {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if input.len() > AVX2_BLOCK_BYTES && avx2_available() {
        // SAFETY: Runtime detection proved AVX2 support.
        return unsafe { find_avx2::<NEEDLES>(input, first, second, third, fourth) };
    }
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    if input.len() >= SSE2_BLOCK_BYTES {
        // SAFETY: `target_feature = "sse2"` is statically enabled on x86_64.
        return unsafe { find_sse2_short::<NEEDLES>(input, first, second, third, fourth) };
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    if
    // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, relational.ge_to_gt, relational.ge_to_le, tag = "equivalent", reason = "NEON and the following complete searches accept all lengths and return the same first matching byte; their complete blocks and bounded tails require no allocation or state changes")]
    input.len() >= NEON_BLOCK_BYTES {
        return find_neon::<NEEDLES>(input, first, second, third, fourth);
    }
    if
    // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, relational.ge_to_gt, relational.ge_to_le, literal.int_decrement, literal.int_increment, literal.int_to_one, literal.int_to_zero, tag = "equivalent", reason = "SWAR accepts all lengths using complete eight-byte chunks and bounded tails, including scalar fallback below eight; either branch returns the first matching byte with no allocation or state changes")]
    input.len() >= 8 {
        return find_short_swar::<NEEDLES>(input, first, second, third, fourth);
    }
    find_scalar::<NEEDLES>(input, first, second, third, fourth)
}

/// [`find`] after a short prefix probe of the first [`NEAR_PROBE_BYTES`] bytes.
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
fn find_near<const NEEDLES: usize>(input: &[u8], first: u8, second: u8, third: u8, fourth: u8) -> Option<usize> {
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    {
        if input.len() >= SSE2_BLOCK_BYTES {
            // SAFETY: `input.len() >= 16` and SSE2 is statically enabled on x86_64.
            let mask = unsafe {
                let block = _mm_loadu_si128(input.as_ptr().cast::<__m128i>());
                let mut found = _mm_cmpeq_epi8(block, _mm_set1_epi8(first.cast_signed()));
                if NEEDLES >= 2 {
                    found = _mm_or_si128(found, _mm_cmpeq_epi8(block, _mm_set1_epi8(second.cast_signed())));
                }
                if NEEDLES >= 3 {
                    found = _mm_or_si128(found, _mm_cmpeq_epi8(block, _mm_set1_epi8(third.cast_signed())));
                }
                if NEEDLES >= 4 {
                    found = _mm_or_si128(found, _mm_cmpeq_epi8(block, _mm_set1_epi8(fourth.cast_signed())));
                }
                _mm_movemask_epi8(found).cast_unsigned()
            };
            if mask != 0 {
                return Some(mask.trailing_zeros() as usize);
            }
            if input.len() == SSE2_BLOCK_BYTES {
                return None;
            }
            return find::<NEEDLES>(&input[SSE2_BLOCK_BYTES..], first, second, third, fourth).map(|at| SSE2_BLOCK_BYTES + at);
        }
        find_short_swar::<NEEDLES>(input, first, second, third, fourth)
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
    {
        let probe = input.len().min(
            // #[gamma::skip(expr.decrement, expr.increment, tag = "equivalent", reason = "the tunable probe is at least one and bounded; changing it partitions the same input into ordered complete prefix and suffix searches with identical first match and no allocation or state changes")]
            NEAR_PROBE_BYTES,
        );
        let prefix = &input[..probe];
        if let Some(at) = find_short_swar::<NEEDLES>(prefix, first, second, third, fourth) {
            return Some(at);
        }
        find::<NEEDLES>(&input[probe..], first, second, third, fourth).map(|at| probe + at)
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[target_feature(enable = "sse2")]
#[inline]
#[expect(clippy::cast_ptr_alignment, reason = "`_mm_loadu_si128` handles arbitrary byte alignment")]
fn load_sse2(block: &[u8; SSE2_BLOCK_BYTES]) -> __m128i {
    // SAFETY: `block` has 16 readable bytes and SSE2 is enabled.
    unsafe { _mm_loadu_si128(block.as_ptr().cast::<__m128i>()) }
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[target_feature(enable = "sse2")]
#[inline]
fn set_mask_sse2<const NEEDLES: usize>(block: &[u8; SSE2_BLOCK_BYTES], first: u8, second: u8, third: u8, fourth: u8) -> u32 {
    let block = load_sse2(block);
    let mut found = _mm_cmpeq_epi8(block, _mm_set1_epi8(first.cast_signed()));
    if NEEDLES >= 2 {
        found = _mm_or_si128(found, _mm_cmpeq_epi8(block, _mm_set1_epi8(second.cast_signed())));
    }
    if NEEDLES >= 3 {
        found = _mm_or_si128(found, _mm_cmpeq_epi8(block, _mm_set1_epi8(third.cast_signed())));
    }
    if NEEDLES >= 4 {
        found = _mm_or_si128(found, _mm_cmpeq_epi8(block, _mm_set1_epi8(fourth.cast_signed())));
    }
    _mm_movemask_epi8(found).cast_unsigned()
}

/// Scans an input of 16..31 bytes (or longer without AVX2) using baseline SSE2.
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[target_feature(enable = "sse2")]
#[inline]
pub(super) fn find_sse2_short<const NEEDLES: usize>(input: &[u8], first: u8, second: u8, third: u8, fourth: u8) -> Option<usize> {
    let (blocks, tail) = input.as_chunks::<SSE2_BLOCK_BYTES>();
    for (index, block) in blocks.iter().enumerate() {
        let mask = set_mask_sse2::<NEEDLES>(block, first, second, third, fourth);
        if mask != 0 {
            return Some(index * SSE2_BLOCK_BYTES + mask.trailing_zeros() as usize);
        }
    }
    if tail.is_empty() {
        return None;
    }
    let scanned = blocks.len() * SSE2_BLOCK_BYTES;
    let Some(last) = input.last_chunk::<SSE2_BLOCK_BYTES>() else {
        return find_short_swar::<NEEDLES>(tail, first, second, third, fourth).map(|at| scanned + at);
    };
    let mask = set_mask_sse2::<NEEDLES>(last, first, second, third, fourth) >> (SSE2_BLOCK_BYTES - tail.len());
    (mask != 0).then(|| scanned + mask.trailing_zeros() as usize)
}

#[inline]
fn swar_match_mask<const NEEDLES: usize>(word: u64, first: u8, second: u8, third: u8, fourth: u8) -> u64 {
    let mut mask = zero_byte_mask(word ^ (SWAR_ONES * u64::from(first)));
    if NEEDLES >= 2 {
        mask |= zero_byte_mask(word ^ (SWAR_ONES * u64::from(second)));
    }
    if NEEDLES >= 3 {
        mask |= zero_byte_mask(word ^ (SWAR_ONES * u64::from(third)));
    }
    if NEEDLES >= 4 {
        mask |= zero_byte_mask(word ^ (SWAR_ONES * u64::from(fourth)));
    }
    mask
}

#[inline]
pub(super) fn find_short_swar<const NEEDLES: usize>(input: &[u8], first: u8, second: u8, third: u8, fourth: u8) -> Option<usize> {
    let (words, tail) = input.as_chunks::<8>();
    for (index, chunk) in words.iter().enumerate() {
        let mask = swar_match_mask::<NEEDLES>(u64::from_le_bytes(*chunk), first, second, third, fourth);
        if mask != 0 {
            return Some(index * 8 + (mask.trailing_zeros() as usize >> 3));
        }
    }
    if tail.is_empty() {
        return None;
    }
    let scanned = words.len() * 8;
    if let Some(last) = input.last_chunk::<8>() {
        let shift_stride =
            // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "The overlap is 1..=7 bytes and each SWAR hit occupies its byte's high bit; increasing this stride to nine shifts hits by at most seven extra bits, preserving the first tail hit and its byte index")]
            8;
        let mask = swar_match_mask::<NEEDLES>(u64::from_le_bytes(*last), first, second, third, fourth) >> ((8 - tail.len()) * shift_stride);
        return (mask != 0).then(|| scanned + (mask.trailing_zeros() as usize >> 3));
    }
    find_scalar::<NEEDLES>(tail, first, second, third, fourth).map(|at| scanned + at)
}

#[inline]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn find_scalar<const NEEDLES: usize>(input: &[u8], first: u8, second: u8, third: u8, fourth: u8) -> Option<usize> {
    let len = input.len();
    let ptr = input.as_ptr();
    let mut i = 0;
    while i < len {
        // SAFETY: `i < len`.
        if matches::<NEEDLES>(unsafe { *ptr.add(i) }, first, second, third, fourth) {
            return Some(i);
        }
        // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
        // #[gamma::skip(literal.int_decrement, reason = "interrupted campaign: timeout or out of memory")]
        i += 1;
    }
    None
}

#[inline]
const fn matches<const NEEDLES: usize>(byte: u8, first: u8, second: u8, third: u8, fourth: u8) -> bool {
    byte == first || (NEEDLES >= 2 && byte == second) || (NEEDLES >= 3 && byte == third) || (NEEDLES >= 4 && byte == fourth)
}

/// Bitflags for runtime-detected x86 SIMD/bit-manipulation features, cached
/// in a single atomic byte so hot record kernels pay one load instead of
/// three or four separate `std_detect` probes per record.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub const X86_FEAT_AVX2: u8 = 1 << 0;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub const X86_FEAT_BMI1: u8 = 1 << 1;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub const X86_FEAT_BMI2: u8 = 1 << 2;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub const X86_FEAT_POPCNT: u8 = 1 << 3;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub const X86_FEAT_PCLMULQDQ: u8 = 1 << 4;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub(super) const X86_FEAT_INIT: u8 = 1 << 7;

/// Single-byte cache of runtime-detected x86 CPU features.
///
/// Zero means uninitialized; any non-zero value has `X86_FEAT_INIT` set along
/// with the full immutable feature bitmask. Because the mask is self-contained
/// with no side payload and every thread computes the same CPUID result,
/// `Ordering::Relaxed` loads and stores are race-free and sufficient.
#[cfg(all(any(target_arch = "x86", target_arch = "x86_64"), feature = "std"))]
static X86_FEATURE_CACHE: AtomicU8 = AtomicU8::new(0);

#[cfg(all(target_arch = "x86_64", feature = "std", not(miri)))]
#[target_feature(enable = "xsave")]
#[inline]
unsafe fn xgetbv0() -> u64 {
    // SAFETY: caller verified CPUID leaf 1 ECX bit 27 (OSXSAVE).
    unsafe { _xgetbv(0) }
}

#[cfg(all(target_arch = "x86_64", any(test, all(feature = "std", not(miri)))))]
pub(super) fn cpuid_features(basic: u32, extended: Option<u32>, ymm_os_enabled: bool) -> u8 {
    let mut bits = X86_FEAT_INIT;
    if (basic & (1 << 1)) != 0 {
        bits |= X86_FEAT_PCLMULQDQ;
    }
    if (basic & (1 << 23)) != 0 {
        bits |= X86_FEAT_POPCNT;
    }
    if let Some(extended) = extended {
        if (extended & (1 << 3)) != 0 {
            bits |= X86_FEAT_BMI1;
        }
        if ymm_os_enabled && (extended & (1 << 5)) != 0 {
            bits |= X86_FEAT_AVX2;
        }
        if (extended & (1 << 8)) != 0 {
            bits |= X86_FEAT_BMI2;
        }
    }
    bits
}

#[cfg(all(any(target_arch = "x86", target_arch = "x86_64"), feature = "std"))]
#[cold]
#[inline(never)]
fn init_x86_features() -> u8 {
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    let bits = {
        let leaf0 = __cpuid(0);
        let leaf1 = __cpuid(1);
        let osxsave_and_avx = (leaf1.ecx & ((1 << 27) | (1 << 28))) == ((1 << 27) | (1 << 28));
        let ymm_os_enabled = osxsave_and_avx && {
            // SAFETY: OSXSAVE (CPUID.01H:ECX[27]) is verified above.
            (unsafe { xgetbv0() } & 0b110) == 0b110
        };
        let leaf7_ebx = (leaf0.eax >= 7).then(|| __cpuid_count(7, 0).ebx);
        cpuid_features(leaf1.ecx, leaf7_ebx, ymm_os_enabled)
    };
    // Miri supports the standard detector, but not inline CPUID assembly.
    #[cfg(any(target_arch = "x86", miri))]
    let bits = {
        let mut bits = X86_FEAT_INIT;
        if std::is_x86_feature_detected!("avx2") {
            bits |= X86_FEAT_AVX2;
        }
        if std::is_x86_feature_detected!("bmi1") {
            bits |= X86_FEAT_BMI1;
        }
        if std::is_x86_feature_detected!("bmi2") {
            bits |= X86_FEAT_BMI2;
        }
        if std::is_x86_feature_detected!("popcnt") {
            bits |= X86_FEAT_POPCNT;
        }
        if std::is_x86_feature_detected!("pclmulqdq") {
            bits |= X86_FEAT_PCLMULQDQ;
        }
        bits
    };
    X86_FEATURE_CACHE.store(bits, Ordering::Relaxed);
    bits
}

/// Returns the cached x86 feature bitmask in a single relaxed atomic load.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "single relaxed byte load replaces 3-4 std_detect calls on every record"
)]
#[must_use]
pub fn x86_features() -> u8 {
    #[cfg_attr(
        not(any(test, feature = "private-test-util")),
        expect(unused_mut, reason = "only test utilities mask CPU feature bits")
    )]
    let mut bits = {
        #[cfg(feature = "std")]
        {
            let cached = X86_FEATURE_CACHE.load(Ordering::Relaxed);
            if cached != 0 { cached } else { init_x86_features() }
        }
        #[cfg(not(feature = "std"))]
        {
            let mut b = X86_FEAT_INIT;
            if cfg!(target_feature = "avx2") {
                b |= X86_FEAT_AVX2;
            }
            if cfg!(target_feature = "bmi1") {
                b |= X86_FEAT_BMI1;
            }
            if cfg!(target_feature = "bmi2") {
                b |= X86_FEAT_BMI2;
            }
            if cfg!(target_feature = "popcnt") {
                b |= X86_FEAT_POPCNT;
            }
            if cfg!(target_feature = "pclmulqdq") {
                b |= X86_FEAT_PCLMULQDQ;
            }
            b
        }
    };
    #[cfg(any(test, feature = "private-test-util"))]
    {
        bits &= !test_support::disabled_x86_features();
    }
    bits
}

/// Whether all feature bits in `mask` are available on this CPU.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
#[expect(clippy::inline_always, reason = "compiles to one byte load and bitmask test")]
#[must_use]
pub fn x86_has_all(mask: u8) -> bool {
    (x86_features() & mask) == mask
}

/// Whether this CPU runs the AVX2 kernels.
///
/// With `std` this is detected at run time; without it, only a build that
/// enables AVX2 at compile time reaches those kernels. The function is
/// `#[inline]` so the check compiles to a load and a bit test in every
/// caller, including crates built without cross-crate LTO.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline]
#[must_use]
pub fn avx2_available() -> bool {
    x86_has_all(X86_FEAT_AVX2)
}

#[cfg(all(any(target_arch = "x86", target_arch = "x86_64"), any(test, feature = "private-test-util")))]
pub(crate) use crate::test_support;

/// Whether this CPU runs the BMI2 kernels; detected like [`avx2_available`].
#[cfg(target_arch = "x86_64")]
#[inline]
#[must_use]
pub fn bmi2_available() -> bool {
    x86_has_all(X86_FEAT_BMI2)
}

/// Whether this CPU has BMI1; detected like [`avx2_available`].
#[cfg(target_arch = "x86_64")]
#[inline]
#[must_use]
pub fn bmi1_available() -> bool {
    x86_has_all(X86_FEAT_BMI1)
}

/// Whether this CPU has POPCNT; detected like [`avx2_available`].
#[cfg(target_arch = "x86_64")]
#[inline]
#[must_use]
pub fn popcnt_available() -> bool {
    x86_has_all(X86_FEAT_POPCNT)
}

/// Whether this CPU has PCLMULQDQ; detected like [`avx2_available`].
#[cfg(target_arch = "x86_64")]
#[inline]
#[must_use]
pub fn pclmulqdq_available() -> bool {
    x86_has_all(X86_FEAT_PCLMULQDQ)
}

/// Result of scanning a quote-free prefix for record terminators.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SkipSpanSummary {
    /// The prefix contained no quote bytes and no record terminators.
    NoTerminators,
    /// The prefix contained no quote bytes and at least one record terminator.
    Terminators {
        /// Number of record terminators found in the prefix.
        count: NonZeroUsize,
        /// Byte offset of the last record terminator in the prefix.
        last_offset: usize,
    },
}

impl SkipSpanSummary {
    #[inline]
    pub(super) fn from_count_and_last(count: usize, last_offset: usize) -> Self {
        match NonZeroUsize::new(count) {
            Some(count) => Self::Terminators { count, last_offset },
            None => Self::NoTerminators,
        }
    }

    #[cfg(any(test, target_arch = "x86", target_arch = "x86_64"))]
    #[inline]
    pub(super) fn merge(self, base: usize, tail: Self) -> Self {
        match (self, tail) {
            (Self::NoTerminators, Self::NoTerminators) => Self::NoTerminators,
            (Self::NoTerminators, Self::Terminators { count, last_offset }) => Self::Terminators {
                count,
                last_offset: base + last_offset,
            },
            (Self::Terminators { count, last_offset }, Self::NoTerminators) => Self::Terminators { count, last_offset },
            (
                Self::Terminators { count: first, .. },
                Self::Terminators {
                    count: second,
                    last_offset,
                },
            ) => Self::Terminators {
                count: first.saturating_add(second.get()),
                last_offset: base + last_offset,
            },
        }
    }
}

/// Scans a skipped filter span for quotes and record terminators.
///
/// Returns `None` if `quote` occurs anywhere in `input`; otherwise returns
/// `Some(summary)` describing any record terminators found.
#[inline]
#[must_use]
pub fn scan_skip_span(input: &[u8], quote: u8, terminator: u8) -> Option<SkipSpanSummary> {
    #[cfg(target_arch = "x86_64")]
    if input.len() >= AVX2_BLOCK_BYTES {
        let feats = x86_features();
        if (feats & (X86_FEAT_AVX2 | X86_FEAT_POPCNT)) == (X86_FEAT_AVX2 | X86_FEAT_POPCNT) {
            // SAFETY: Runtime detection proved AVX2 and POPCNT support.
            return unsafe { scan_skip_span_avx2_popcnt(input, quote, terminator) };
        }
        if (feats & X86_FEAT_AVX2) != 0 {
            // SAFETY: Runtime detection proved AVX2 support.
            return unsafe { scan_skip_span_avx2(input, quote, terminator) };
        }
    }
    #[cfg(all(target_arch = "x86", not(target_arch = "x86_64")))]
    if input.len() >= AVX2_BLOCK_BYTES && avx2_available() {
        // SAFETY: Runtime detection proved AVX2 support.
        return unsafe { scan_skip_span_avx2(input, quote, terminator) };
    }
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    if input.len() >= SSE2_BLOCK_BYTES {
        // SAFETY: `target_feature = "sse2"` is statically enabled on x86_64.
        return unsafe { scan_skip_span_sse2(input, quote, terminator) };
    }
    scan_skip_span_scalar(input, quote, terminator)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,popcnt")]
#[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
#[expect(
    clippy::too_many_lines,
    reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
)]
fn scan_skip_span_avx2_popcnt(input: &[u8], quote: u8, terminator: u8) -> Option<SkipSpanSummary> {
    let v_quote = _mm256_set1_epi8(quote.cast_signed());
    let v_term = _mm256_set1_epi8(terminator.cast_signed());
    let len = input.len();
    let ptr = input.as_ptr();
    let mut base = 0usize;
    let mut count = 0usize;
    let mut last_base = 0usize;
    let mut last_mask = 0_u64;

    if quote < 35 && terminator < 35 {
        let v35 = _mm256_set1_epi8(35);
        while base + 128 <= len {
            // SAFETY: `base + 128 <= len`.
            unsafe {
                let p = ptr.add(base);
                let v0 = _mm256_loadu_si256(p.cast::<__m256i>());
                let v1 = _mm256_loadu_si256(p.add(32).cast::<__m256i>());
                let v2 = _mm256_loadu_si256(p.add(64).cast::<__m256i>());
                let v3 = _mm256_loadu_si256(p.add(96).cast::<__m256i>());
                let low = _mm256_or_si256(
                    _mm256_or_si256(_mm256_subs_epu8(v35, v0), _mm256_subs_epu8(v35, v1)),
                    _mm256_or_si256(_mm256_subs_epu8(v35, v2), _mm256_subs_epu8(v35, v3)),
                );
                if _mm256_testz_si256(low, low) != 0 {
                    base += 128;
                    continue;
                }
                let q = _mm256_or_si256(
                    _mm256_or_si256(_mm256_cmpeq_epi8(v0, v_quote), _mm256_cmpeq_epi8(v1, v_quote)),
                    _mm256_or_si256(_mm256_cmpeq_epi8(v2, v_quote), _mm256_cmpeq_epi8(v3, v_quote)),
                );
                if _mm256_testz_si256(q, q) == 0 {
                    return None;
                }
                let t0 = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v0, v_term)).cast_unsigned();
                let t1 = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v1, v_term)).cast_unsigned();
                let tm0 = u64::from(t0) | (u64::from(t1) << 32);
                if tm0 != 0 {
                    count += tm0.count_ones() as usize;
                    last_base = base;
                    last_mask = tm0;
                }
                let t2 = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v2, v_term)).cast_unsigned();
                let t3 = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v3, v_term)).cast_unsigned();
                let tm1 = u64::from(t2) | (u64::from(t3) << 32);
                if tm1 != 0 {
                    count += tm1.count_ones() as usize;
                    last_base = base + 64;
                    last_mask = tm1;
                }
            }
            base += 128;
        }
    }

    while base + 64 <= len {
        // SAFETY: `base + 64 <= len`.
        unsafe {
            let p = ptr.add(base);
            let v0 = _mm256_loadu_si256(p.cast::<__m256i>());
            let v1 = _mm256_loadu_si256(p.add(32).cast::<__m256i>());
            let q = _mm256_or_si256(_mm256_cmpeq_epi8(v0, v_quote), _mm256_cmpeq_epi8(v1, v_quote));
            if _mm256_testz_si256(q, q) == 0 {
                return None;
            }
            let t0 = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v0, v_term)).cast_unsigned();
            let t1 = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v1, v_term)).cast_unsigned();
            let tm = u64::from(t0) | (u64::from(t1) << 32);
            if tm != 0 {
                count += tm.count_ones() as usize;
                last_base = base;
                last_mask = tm;
            }
        }
        base += 64;
    }

    if base + AVX2_BLOCK_BYTES <= len {
        // SAFETY: `base + 32 <= len`.
        unsafe {
            let v = _mm256_loadu_si256(ptr.add(base).cast::<__m256i>());
            let q = _mm256_cmpeq_epi8(v, v_quote);
            if _mm256_testz_si256(q, q) == 0 {
                return None;
            }
            let tm = u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v, v_term)).cast_unsigned());
            if tm != 0 {
                count += tm.count_ones() as usize;
                last_base = base;
                last_mask = tm;
            }
        }
        base += AVX2_BLOCK_BYTES;
    }

    let rem = len - base;
    if rem != 0 {
        let tail_start = len - AVX2_BLOCK_BYTES;
        let skip = AVX2_BLOCK_BYTES - rem;
        let keep = u32::MAX << skip;
        // SAFETY: `scan_skip_span` only enters this function when `len >= 32`,
        // so `tail_start + 32 == len`.
        unsafe {
            let v = _mm256_loadu_si256(ptr.add(tail_start).cast::<__m256i>());
            let qm = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, v_quote)).cast_unsigned() & keep;
            if qm != 0 {
                return None;
            }
            let tm = u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v, v_term)).cast_unsigned() & keep);
            if tm != 0 {
                count += tm.count_ones() as usize;
                last_base = tail_start;
                last_mask = tm;
            }
        }
    }

    let last_offset = if last_mask != 0 {
        last_base + (63 - last_mask.leading_zeros() as usize)
    } else {
        0
    };
    Some(SkipSpanSummary::from_count_and_last(count, last_offset))
}

#[inline]
pub(super) fn scan_skip_span_scalar(input: &[u8], quote: u8, terminator: u8) -> Option<SkipSpanSummary> {
    let mut records = 0usize;
    let mut last = 0usize;
    for (at, &byte) in input.iter().enumerate() {
        if byte == quote {
            return None;
        }
        if byte == terminator {
            records += 1;
            last = at;
        }
    }
    Some(SkipSpanSummary::from_count_and_last(records, last))
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[target_feature(enable = "sse2")]
fn scan_skip_span_sse2(input: &[u8], quote: u8, terminator: u8) -> Option<SkipSpanSummary> {
    let v_quote = _mm_set1_epi8(quote.cast_signed());
    let v_term = _mm_set1_epi8(terminator.cast_signed());
    let (blocks, tail) = input.as_chunks::<SSE2_BLOCK_BYTES>();
    let mut count = 0usize;
    let mut last = 0usize;
    for (index, block) in blocks.iter().enumerate() {
        let v = load_sse2(block);
        if _mm_movemask_epi8(_mm_cmpeq_epi8(v, v_quote)) != 0 {
            return None;
        }
        let term_mask = _mm_movemask_epi8(_mm_cmpeq_epi8(v, v_term)).cast_unsigned();
        if term_mask != 0 {
            count += term_mask.count_ones() as usize;
            last = index * SSE2_BLOCK_BYTES + (31 - term_mask.leading_zeros() as usize);
        }
    }
    let base = blocks.len() * SSE2_BLOCK_BYTES;
    let tail_summary = scan_skip_span_scalar(tail, quote, terminator)?;
    Some(SkipSpanSummary::from_count_and_last(count, last).merge(base, tail_summary))
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
fn scan_skip_span_avx2(input: &[u8], quote: u8, terminator: u8) -> Option<SkipSpanSummary> {
    let v_quote = _mm256_set1_epi8(quote.cast_signed());
    let v_term = _mm256_set1_epi8(terminator.cast_signed());
    let (blocks, tail) = input.as_chunks::<AVX2_BLOCK_BYTES>();
    let mut count = 0usize;
    let mut last = 0usize;
    for (index, block) in blocks.iter().enumerate() {
        let v = load_avx2(block);
        if _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, v_quote)) != 0 {
            return None;
        }
        let term_mask = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, v_term)).cast_unsigned();
        if term_mask != 0 {
            count += term_mask.count_ones() as usize;
            last = index * AVX2_BLOCK_BYTES + (31 - term_mask.leading_zeros() as usize);
        }
    }
    let base = blocks.len() * AVX2_BLOCK_BYTES;
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    let tail_summary = if tail.len() >= SSE2_BLOCK_BYTES {
        scan_skip_span_sse2(tail, quote, terminator)?
    } else {
        scan_skip_span_scalar(tail, quote, terminator)?
    };
    #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
    let tail_summary = scan_skip_span_scalar(tail, quote, terminator)?;
    Some(SkipSpanSummary::from_count_and_last(count, last).merge(base, tail_summary))
}

/// Returns whether `input` contains any of three target bytes.
#[inline(always)]
#[expect(clippy::inline_always, reason = "inlining hoists SIMD splats out of per-field quoting loops")]
#[must_use]
pub fn contains_any3(a: u8, b: u8, c: u8, input: &[u8]) -> bool {
    contains_any::<3>(
        input, a, b, c,
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "NEEDLES is three, so the fourth pure constant argument is ignored by every membership kernel")]
        0,
    )
}

/// Returns whether `input` contains any of four target bytes.
#[inline(always)]
#[expect(clippy::inline_always, reason = "inlining hoists SIMD splats out of per-field quoting loops")]
#[must_use]
pub fn contains_any4(a: u8, b: u8, c: u8, d: u8, input: &[u8]) -> bool {
    contains_any::<4>(input, a, b, c, d)
}

/// Scans consecutive plain record start offsets into `out`.
///
/// Scans up to `out.len()` unquoted, newline-terminated records of at most
/// `max_record_len` bytes starting at `input[start..]`. Stops before any
/// record containing `quote`, exceeding `max_record_len`, or reaching EOF
/// without a line feed, returning `(written, next_start)`.
#[must_use]
pub fn scan_plain_record_starts(input: &[u8], start: usize, quote: u8, max_record_len: usize, out: &mut [u64]) -> (usize, usize) {
    if
    // #[gamma::skip(logical.or_remove_right, relational.ge_to_gt, tag = "equivalent", reason = "at or beyond EOF the saturating fast-path length is zero and the scalar scan has no iterations, returning the identical untouched output and start without reads or allocations")]
    out.is_empty() || start >= input.len() {
        return (0, start);
    }
    #[cfg(target_arch = "x86_64")]
    if input.len().saturating_sub(start) >= 32 && avx2_available() {
        // SAFETY: runtime detection established AVX2 support.
        return unsafe { scan_plain_record_starts_avx2(input, start, quote, max_record_len, out) };
    }
    scan_plain_record_starts_scalar(input, start, quote, max_record_len, out)
}

pub(super) fn scan_plain_record_starts_scalar(
    input: &[u8],
    start: usize,
    quote: u8,
    max_record_len: usize,
    out: &mut [u64],
) -> (usize, usize) {
    let mut written = 0;
    let mut rec_start = start;
    let mut pos = start;
    let len = input.len();
    let max_out = out.len();
    while pos < len {
        #[cfg(test)]
        PLAIN_SCAN_BYTES.with(|reads| reads.set(reads.get() + 1));
        let byte = input[pos];
        if byte == quote {
            return (written, rec_start);
        }
        if byte == b'\n' {
            let rec_end = pos + 1;
            if rec_end - rec_start > max_record_len {
                return (written, rec_start);
            }
            out[written] = rec_start as u64;
            written += 1;
            rec_start = rec_end;
            if written == max_out {
                return (written, rec_start);
            }
        } else if pos - rec_start >= max_record_len {
            return (written, rec_start);
        }
        // #[gamma::skip(literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        pos += 1;
    }
    (written, rec_start)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn scan_plain_record_starts_avx2(input: &[u8], start: usize, quote: u8, max_record_len: usize, out: &mut [u64]) -> (usize, usize) {
    let ptr = input.as_ptr();
    let len = input.len();
    let max_out = out.len();
    let out_ptr = out.as_mut_ptr();
    let v_nl = _mm256_set1_epi8(b'\n'.cast_signed());
    let v_quote = _mm256_set1_epi8(quote.cast_signed());

    let mut written = 0_usize;
    let mut rec_start = start;
    let mut pos = start;

    while len - pos >= 32 {
        // SAFETY: `pos + 32 <= len` bounds the unaligned load.
        let chunk = unsafe { _mm256_loadu_si256(ptr.add(pos).cast::<__m256i>()) };
        let q_mask = _mm256_movemask_epi8(_mm256_cmpeq_epi8(chunk, v_quote)).cast_unsigned();
        let mut nl_mask = _mm256_movemask_epi8(_mm256_cmpeq_epi8(chunk, v_nl)).cast_unsigned();

        if q_mask == 0 {
            if nl_mask == 0 {
                pos += 32;
                if pos - rec_start >= max_record_len {
                    return (written, rec_start);
                }
                continue;
            }
            while nl_mask != 0 {
                let tz = nl_mask.trailing_zeros() as usize;
                let rec_end = pos + tz + 1;
                if rec_end - rec_start > max_record_len {
                    return (written, rec_start);
                }
                // SAFETY: `written < max_out == out.len()`.
                unsafe { out_ptr.add(written).write(rec_start as u64) };
                written += 1;
                rec_start = rec_end;
                if written == max_out {
                    return (written, rec_start);
                }
                nl_mask &= nl_mask - 1;
            }
            pos += 32;
        } else {
            let first_q = q_mask.trailing_zeros();
            let mut valid_nl = nl_mask & ((1_u32 << first_q) - 1);
            while valid_nl != 0 {
                let tz = valid_nl.trailing_zeros() as usize;
                let rec_end = pos + tz + 1;
                if rec_end - rec_start > max_record_len {
                    return (written, rec_start);
                }
                // SAFETY: `written < max_out == out.len()`.
                unsafe { out_ptr.add(written).write(rec_start as u64) };
                written += 1;
                rec_start = rec_end;
                if written == max_out {
                    return (written, rec_start);
                }
                valid_nl &= valid_nl - 1;
            }
            return (written, rec_start);
        }
    }

    while pos < len {
        // SAFETY: `pos < len`.
        let byte = unsafe { *ptr.add(pos) };
        if byte == quote {
            return (written, rec_start);
        }
        if byte == b'\n' {
            let rec_end = pos + 1;
            if rec_end - rec_start > max_record_len {
                return (written, rec_start);
            }
            // SAFETY: `written < max_out == out.len()`.
            unsafe { out_ptr.add(written).write(rec_start as u64) };
            written += 1;
            rec_start = rec_end;
            if written == max_out {
                return (written, rec_start);
            }
        } else if pos - rec_start >= max_record_len {
            return (written, rec_start);
        }
        pos += 1;
    }
    (written, rec_start)
}

#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "inlining hoists constant bitmask / SIMD splats out of per-field quoting loops"
)]
pub(super) const fn matches_fast<const NEEDLES: usize>(byte: u8, first: u8, second: u8, third: u8, fourth: u8) -> bool {
    let combined =
        first | (if NEEDLES >= 2 { second } else { 0 }) | (if NEEDLES >= 3 { third } else { 0 }) | (if NEEDLES >= 4 { fourth } else { 0 });
    if combined < 64 {
        let mut mask = 1_u64 << first;
        if NEEDLES >= 2 {
            mask |= 1_u64 << second;
        }
        if NEEDLES >= 3 {
            mask |= 1_u64 << third;
        }
        if NEEDLES >= 4 {
            mask |= 1_u64 << fourth;
        }
        byte < 64 && ((mask >> byte) & 1) != 0
    } else {
        matches::<NEEDLES>(byte, first, second, third, fourth)
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "baseline SSE2 on x86_64 inlines directly into callers so needle vectors hoist out of loops"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn cmp_vec_sse2_inline<const NEEDLES: usize>(v: __m128i, v1: __m128i, v2: __m128i, v3: __m128i, v4: __m128i) -> __m128i {
    // SAFETY: `target_feature = "sse2"` is statically enabled on x86_64.
    unsafe {
        let mut m = _mm_cmpeq_epi8(v, v1);
        if NEEDLES >= 2 {
            m = _mm_or_si128(m, _mm_cmpeq_epi8(v, v2));
        }
        if NEEDLES >= 3 {
            m = _mm_or_si128(m, _mm_cmpeq_epi8(v, v3));
        }
        if NEEDLES >= 4 {
            m = _mm_or_si128(m, _mm_cmpeq_epi8(v, v4));
        }
        m
    }
}

#[inline(always)]
#[expect(clippy::inline_always, reason = "inlining hoists SIMD splats out of per-field quoting loops")]
#[cfg_attr(
    any(target_arch = "x86", target_arch = "x86_64"),
    expect(clippy::cast_ptr_alignment, reason = "SSE2 unaligned loads accept arbitrary byte pointers")
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
pub(super) fn contains_any<const NEEDLES: usize>(input: &[u8], first: u8, second: u8, third: u8, fourth: u8) -> bool {
    let len = input.len();
    let ptr = input.as_ptr();
    if len < 4 {
        // SAFETY: `len` is matched exactly so every pointer offset is in bounds.
        return unsafe {
            match len {
                0 => false,
                1 => matches_fast::<NEEDLES>(*ptr, first, second, third, fourth),
                2 => {
                    matches_fast::<NEEDLES>(*ptr, first, second, third, fourth)
                        || matches_fast::<NEEDLES>(*ptr.add(1), first, second, third, fourth)
                }
                _ => {
                    matches_fast::<NEEDLES>(*ptr, first, second, third, fourth)
                        || matches_fast::<NEEDLES>(*ptr.add(1), first, second, third, fourth)
                        || matches_fast::<NEEDLES>(*ptr.add(2), first, second, third, fourth)
                }
            }
        };
    }

    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    {
        // SAFETY: SSE2 is guaranteed on x86_64 and `len >= 4`.
        unsafe {
            let v1 = _mm_set1_epi8(first.cast_signed());
            let v2 = if NEEDLES >= 2 { _mm_set1_epi8(second.cast_signed()) } else { v1 };
            let v3 = if NEEDLES >= 3 { _mm_set1_epi8(third.cast_signed()) } else { v1 };
            let v4 = if NEEDLES >= 4 { _mm_set1_epi8(fourth.cast_signed()) } else { v1 };
            if len < SSE2_BLOCK_BYTES {
                if len >= 8 {
                    let lo = _mm_loadl_epi64(ptr.cast::<__m128i>());
                    let hi = _mm_loadl_epi64(ptr.add(len - 8).cast::<__m128i>());
                    let v = _mm_unpacklo_epi64(lo, hi);
                    return _mm_movemask_epi8(cmp_vec_sse2_inline::<NEEDLES>(v, v1, v2, v3, v4)) != 0;
                }
                let lo = u64::from(ptr.cast::<u32>().read_unaligned());
                let hi = u64::from(ptr.add(len - 4).cast::<u32>().read_unaligned());
                let v = _mm_cvtsi64_si128((lo | (hi << 32)).cast_signed());
                return (_mm_movemask_epi8(cmp_vec_sse2_inline::<NEEDLES>(v, v1, v2, v3, v4)) & 0xff) != 0;
            }
            if len > 32 {
                return contains_any_long::<NEEDLES>(input, first, second, third, fourth);
            }
            let head = _mm_loadu_si128(ptr.cast::<__m128i>());
            let m0 = cmp_vec_sse2_inline::<NEEDLES>(head, v1, v2, v3, v4);
            if len == SSE2_BLOCK_BYTES {
                return _mm_movemask_epi8(m0) != 0;
            }
            let tail = _mm_loadu_si128(ptr.add(len - SSE2_BLOCK_BYTES).cast::<__m128i>());
            let m1 = cmp_vec_sse2_inline::<NEEDLES>(tail, v1, v2, v3, v4);
            _mm_movemask_epi8(_mm_or_si128(m0, m1)) != 0
        }
    }

    #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
    {
        #[cfg(target_arch = "x86")]
        if len >= AVX2_BLOCK_BYTES && avx2_available() {
            // SAFETY: Runtime detection proved AVX2 support and `len >= 32`.
            return unsafe { contains_any_avx2::<NEEDLES>(input, first, second, third, fourth) };
        }
        if
        // #[gamma::skip(relational.ge_to_gt, literal.int_increment, tag = "equivalent", reason = "at length eight the alternate first and last four-byte loads cover the same eight bytes, with identical membership and no allocation or state changes")]
        len >= 8 {
            // SAFETY: `len >= 8` guarantees valid unaligned 8-byte loads.
            unsafe {
                if
                // #[gamma::skip(cond.always_false, relational.le_to_lt, literal.int_decrement, literal.int_to_one, literal.int_to_zero, tag = "equivalent", reason = "excluded short lengths use the complete bounded find kernel; both paths test the same membership without allocation or state changes")]
                len <= 16 {
                    let head = ptr.cast::<u64>().read_unaligned();
                    if
                    // #[gamma::skip(cond.always_false, literal.int_decrement, literal.int_to_one, literal.int_to_zero, tag = "equivalent", reason = "the surrounding length guard excludes lengths below eight; skipping the length-eight shortcut checks its identical word twice, without changing membership, allocation, or state")]
                    len == 8 {
                        return swar_match_mask::<NEEDLES>(head, first, second, third, fourth) != 0;
                    }
                    let tail = ptr.add(len - 8).cast::<u64>().read_unaligned();
                    return (swar_match_mask::<NEEDLES>(head, first, second, third, fourth)
                        | swar_match_mask::<NEEDLES>(tail, first, second, third, fourth))
                        != 0;
                }
                return find::<NEEDLES>(input, first, second, third, fourth).is_some();
            }
        }
        // SAFETY: `4 <= len < 8`.
        let word = unsafe {
            let lo = u64::from(ptr.cast::<u32>().read_unaligned());
            let hi = u64::from(ptr.add(len - 4).cast::<u32>().read_unaligned());
            lo | (hi << 32)
        };
        swar_match_mask::<NEEDLES>(word, first, second, third, fourth) != 0
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[inline(never)]
fn contains_any_long<const NEEDLES: usize>(input: &[u8], first: u8, second: u8, third: u8, fourth: u8) -> bool {
    if avx2_available() {
        // SAFETY: Runtime detection proved AVX2 support and caller guarantees `input.len() > 48`.
        return unsafe { contains_any_avx2::<NEEDLES>(input, first, second, third, fourth) };
    }
    // SAFETY: SSE2 is guaranteed on x86_64 and `input.len() >= 16`.
    unsafe { contains_any_sse2::<NEEDLES>(input, first, second, third, fourth) }
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[target_feature(enable = "sse2")]
#[inline]
unsafe fn cmp_vec_sse2<const NEEDLES: usize>(v: __m128i, v1: __m128i, v2: __m128i, v3: __m128i, v4: __m128i) -> __m128i {
    let mut m = _mm_cmpeq_epi8(v, v1);
    if NEEDLES >= 2 {
        m = _mm_or_si128(m, _mm_cmpeq_epi8(v, v2));
    }
    if NEEDLES >= 3 {
        m = _mm_or_si128(m, _mm_cmpeq_epi8(v, v3));
    }
    if NEEDLES >= 4 {
        m = _mm_or_si128(m, _mm_cmpeq_epi8(v, v4));
    }
    m
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[target_feature(enable = "sse2")]
#[inline]
#[expect(clippy::cast_ptr_alignment, reason = "SSE2 unaligned loads accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
pub(super) unsafe fn contains_any_sse2<const NEEDLES: usize>(input: &[u8], first: u8, second: u8, third: u8, fourth: u8) -> bool {
    let v1 = _mm_set1_epi8(first.cast_signed());
    let v2 = if NEEDLES >= 2 { _mm_set1_epi8(second.cast_signed()) } else { v1 };
    let v3 = if NEEDLES >= 3 { _mm_set1_epi8(third.cast_signed()) } else { v1 };
    let v4 = if NEEDLES >= 4 { _mm_set1_epi8(fourth.cast_signed()) } else { v1 };
    let len = input.len();
    let ptr = input.as_ptr();
    if len <= 32 {
        // SAFETY: caller guarantees `len >= 16`.
        unsafe {
            let head = _mm_loadu_si128(ptr.cast::<__m128i>());
            let m0 = cmp_vec_sse2::<NEEDLES>(head, v1, v2, v3, v4);
            if len == 16 {
                return _mm_movemask_epi8(m0) != 0;
            }
            let tail = _mm_loadu_si128(ptr.add(len - SSE2_BLOCK_BYTES).cast::<__m128i>());
            let m1 = cmp_vec_sse2::<NEEDLES>(tail, v1, v2, v3, v4);
            return _mm_movemask_epi8(_mm_or_si128(m0, m1)) != 0;
        }
    }
    let mut offset = 0usize;
    while offset + SSE2_BLOCK_BYTES <= len {
        // SAFETY: `offset + 16 <= len` and SSE2 is enabled on this function.
        let m = unsafe {
            let v = _mm_loadu_si128(ptr.add(offset).cast::<__m128i>());
            cmp_vec_sse2::<NEEDLES>(v, v1, v2, v3, v4)
        };
        if _mm_movemask_epi8(m) != 0 {
            return true;
        }
        offset += SSE2_BLOCK_BYTES;
    }
    if offset < len {
        // SAFETY: caller guarantees `len >= 16` and SSE2 is enabled on this function.
        let m = unsafe {
            let v = _mm_loadu_si128(ptr.add(len - SSE2_BLOCK_BYTES).cast::<__m128i>());
            cmp_vec_sse2::<NEEDLES>(v, v1, v2, v3, v4)
        };
        if _mm_movemask_epi8(m) != 0 {
            return true;
        }
    }
    false
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
pub(super) unsafe fn contains_any_avx2<const NEEDLES: usize>(input: &[u8], first: u8, second: u8, third: u8, fourth: u8) -> bool {
    let v1 = _mm256_set1_epi8(first.cast_signed());
    let v2 = if NEEDLES >= 2 { _mm256_set1_epi8(second.cast_signed()) } else { v1 };
    let v3 = if NEEDLES >= 3 { _mm256_set1_epi8(third.cast_signed()) } else { v1 };
    let v4 = if NEEDLES >= 4 { _mm256_set1_epi8(fourth.cast_signed()) } else { v1 };
    let len = input.len();
    let ptr = input.as_ptr();
    if len <= 64 {
        // SAFETY: caller guarantees `len >= 32`.
        unsafe {
            let head = _mm256_loadu_si256(ptr.cast::<__m256i>());
            let m0 = cmp_vec_avx2::<NEEDLES>(head, v1, v2, v3, v4);
            if _mm256_testz_si256(m0, m0) == 0 {
                return true;
            }
            if len == 32 {
                return false;
            }
            let tail = _mm256_loadu_si256(ptr.add(len - AVX2_BLOCK_BYTES).cast::<__m256i>());
            let m1 = cmp_vec_avx2::<NEEDLES>(tail, v1, v2, v3, v4);
            return _mm256_testz_si256(m1, m1) == 0;
        }
    }
    let mut offset = if len >= 128 {
        // Check the first 32 bytes immediately so early hits exit on 1 vector,
        // then finish the first 128-byte chunk in one combined check so 128-byte
        // inputs stay aligned to the 128-byte unrolled loop.
        // SAFETY: `len >= 128`.
        unsafe {
            let m0 = cmp_vec_avx2::<NEEDLES>(_mm256_loadu_si256(ptr.cast::<__m256i>()), v1, v2, v3, v4);
            if _mm256_testz_si256(m0, m0) == 0 {
                return true;
            }
            let m1 = cmp_vec_avx2::<NEEDLES>(_mm256_loadu_si256(ptr.add(32).cast::<__m256i>()), v1, v2, v3, v4);
            let m2 = cmp_vec_avx2::<NEEDLES>(_mm256_loadu_si256(ptr.add(64).cast::<__m256i>()), v1, v2, v3, v4);
            let m3 = cmp_vec_avx2::<NEEDLES>(_mm256_loadu_si256(ptr.add(96).cast::<__m256i>()), v1, v2, v3, v4);
            let any = _mm256_or_si256(_mm256_or_si256(m1, m2), m3);
            if _mm256_testz_si256(any, any) == 0 {
                return true;
            }
        }
        128
    } else {
        0
    };
    while offset + 128 <= len {
        // SAFETY: `offset + 128 <= len`.
        unsafe {
            let p = ptr.add(offset);
            let m0 = cmp_vec_avx2::<NEEDLES>(_mm256_loadu_si256(p.cast::<__m256i>()), v1, v2, v3, v4);
            let m1 = cmp_vec_avx2::<NEEDLES>(_mm256_loadu_si256(p.add(32).cast::<__m256i>()), v1, v2, v3, v4);
            let m2 = cmp_vec_avx2::<NEEDLES>(_mm256_loadu_si256(p.add(64).cast::<__m256i>()), v1, v2, v3, v4);
            let m3 = cmp_vec_avx2::<NEEDLES>(_mm256_loadu_si256(p.add(96).cast::<__m256i>()), v1, v2, v3, v4);
            let any = _mm256_or_si256(_mm256_or_si256(m0, m1), _mm256_or_si256(m2, m3));
            if _mm256_testz_si256(any, any) == 0 {
                return true;
            }
        }
        offset += 128;
    }
    while offset + AVX2_BLOCK_BYTES <= len {
        // SAFETY: `offset + 32 <= len`.
        unsafe {
            let m = cmp_vec_avx2::<NEEDLES>(_mm256_loadu_si256(ptr.add(offset).cast::<__m256i>()), v1, v2, v3, v4);
            if _mm256_testz_si256(m, m) == 0 {
                return true;
            }
        }
        offset += AVX2_BLOCK_BYTES;
    }
    if offset < len {
        // SAFETY: caller guarantees `len >= 32`.
        unsafe {
            let m = cmp_vec_avx2::<NEEDLES>(
                _mm256_loadu_si256(ptr.add(len - AVX2_BLOCK_BYTES).cast::<__m256i>()),
                v1,
                v2,
                v3,
                v4,
            );
            if _mm256_testz_si256(m, m) == 0 {
                return true;
            }
        }
    }
    false
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[inline]
pub(crate) fn csv_masks_avx2<const DELIMITER: u8>(input: &[u8; AVX2_BLOCK_BYTES]) -> (u32, u32, u32) {
    let block = load_avx2(input);
    let delimiter = _mm256_set1_epi8(DELIMITER.cast_signed());
    let quote = _mm256_set1_epi8(b'"'.cast_signed());
    let newline = _mm256_set1_epi8(b'\n'.cast_signed());
    (
        _mm256_movemask_epi8(_mm256_cmpeq_epi8(block, delimiter)).cast_unsigned(),
        _mm256_movemask_epi8(_mm256_cmpeq_epi8(block, quote)).cast_unsigned(),
        _mm256_movemask_epi8(_mm256_cmpeq_epi8(block, newline)).cast_unsigned(),
    )
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[inline]
pub(crate) fn byte_mask_avx2<const BYTE: u8>(input: &[u8; AVX2_BLOCK_BYTES]) -> u32 {
    _mm256_movemask_epi8(_mm256_cmpeq_epi8(load_avx2(input), _mm256_set1_epi8(BYTE.cast_signed()))).cast_unsigned()
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[inline]
pub(crate) fn csv_masks_ascii_avx2<const DELIMITER: u8>(input: &[u8; AVX2_BLOCK_BYTES]) -> (u32, u32, u32, bool) {
    let block = load_avx2(input);
    let delimiter = _mm256_set1_epi8(DELIMITER.cast_signed());
    let quote = _mm256_set1_epi8(b'"'.cast_signed());
    let newline = _mm256_set1_epi8(b'\n'.cast_signed());
    (
        _mm256_movemask_epi8(_mm256_cmpeq_epi8(block, delimiter)).cast_unsigned(),
        _mm256_movemask_epi8(_mm256_cmpeq_epi8(block, quote)).cast_unsigned(),
        _mm256_movemask_epi8(_mm256_cmpeq_epi8(block, newline)).cast_unsigned(),
        _mm256_movemask_epi8(block) == 0,
    )
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
pub(crate) fn csv_masks_words_avx2<const DELIMITER: u8>(input: &[u8; AVX2_BLOCK_BYTES]) -> (u32, u32, u32, [u64; 4]) {
    let block = load_avx2(input);
    let delimiter = _mm256_set1_epi8(DELIMITER.cast_signed());
    let quote = _mm256_set1_epi8(b'"'.cast_signed());
    let newline = _mm256_set1_epi8(b'\n'.cast_signed());
    // SAFETY: `__m256i` and four `u64` lanes are both exactly 256 bits, and
    // every bit pattern is valid for either representation.
    let words = unsafe { mem::transmute::<__m256i, [u64; 4]>(block) };
    (
        _mm256_movemask_epi8(_mm256_cmpeq_epi8(block, delimiter)).cast_unsigned(),
        _mm256_movemask_epi8(_mm256_cmpeq_epi8(block, quote)).cast_unsigned(),
        _mm256_movemask_epi8(_mm256_cmpeq_epi8(block, newline)).cast_unsigned(),
        words,
    )
}

#[cfg(target_arch = "x86_64")]
const PEXT_KEEP_MASK: [u64; 256] = {
    let mut table = [0_u64; 256];
    let mut removed = 0usize;
    while removed < 256 {
        let keep = !removed;
        let mut mask = 0_u64;
        let mut lane = 0usize;
        while lane < 8 {
            if (keep & (1 << lane)) != 0 {
                mask |= 0xff_u64 << (lane * 8);
            }
            lane += 1;
        }
        table[removed] = mask;
        removed += 1;
    }
    table
};

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "bmi2")]
#[inline]
pub(crate) fn pack_bytes_bmi2(word: u64, removed: u8) -> u64 {
    _pext_u64(word, PEXT_KEEP_MASK[usize::from(removed)])
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[inline]
pub(crate) fn byte_pair_masks_avx2<const FIRST: u8, const SECOND: u8>(input: &[u8; AVX2_BLOCK_BYTES]) -> (u32, u32) {
    let block = load_avx2(input);
    (
        _mm256_movemask_epi8(_mm256_cmpeq_epi8(block, _mm256_set1_epi8(FIRST.cast_signed()))).cast_unsigned(),
        _mm256_movemask_epi8(_mm256_cmpeq_epi8(block, _mm256_set1_epi8(SECOND.cast_signed()))).cast_unsigned(),
    )
}

/// Locates the first byte equal to any of the first `NEEDLES` needles.
///
/// The bytes after the last whole block are covered by rescanning the input's
/// final 32 bytes as one block and discarding the lanes already scanned, so
/// only an input shorter than one block is scanned a byte at a time.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
pub(super) fn find_avx2<const NEEDLES: usize>(input: &[u8], first: u8, second: u8, third: u8, fourth: u8) -> Option<usize> {
    let v1 = _mm256_set1_epi8(first.cast_signed());
    let v2 = if NEEDLES >= 2 { _mm256_set1_epi8(second.cast_signed()) } else { v1 };
    let v3 = if NEEDLES >= 3 { _mm256_set1_epi8(third.cast_signed()) } else { v1 };
    let v4 = if NEEDLES >= 4 { _mm256_set1_epi8(fourth.cast_signed()) } else { v1 };

    let len = input.len();
    let ptr = input.as_ptr();
    let mut offset = 0usize;

    if len >= 128 {
        while offset + 128 <= len {
            // SAFETY: `offset + 128 <= len`.
            unsafe {
                let p = ptr.add(offset);
                let m0 = cmp_vec_avx2::<NEEDLES>(_mm256_loadu_si256(p.cast::<__m256i>()), v1, v2, v3, v4);
                let m1 = cmp_vec_avx2::<NEEDLES>(_mm256_loadu_si256(p.add(32).cast::<__m256i>()), v1, v2, v3, v4);
                let m2 = cmp_vec_avx2::<NEEDLES>(_mm256_loadu_si256(p.add(64).cast::<__m256i>()), v1, v2, v3, v4);
                let m3 = cmp_vec_avx2::<NEEDLES>(_mm256_loadu_si256(p.add(96).cast::<__m256i>()), v1, v2, v3, v4);
                let any = _mm256_or_si256(_mm256_or_si256(m0, m1), _mm256_or_si256(m2, m3));
                if _mm256_testz_si256(any, any) == 0 {
                    let k0 = _mm256_movemask_epi8(m0).cast_unsigned();
                    if k0 != 0 {
                        return Some(offset + k0.trailing_zeros() as usize);
                    }
                    let k1 = _mm256_movemask_epi8(m1).cast_unsigned();
                    if k1 != 0 {
                        return Some(offset + 32 + k1.trailing_zeros() as usize);
                    }
                    let k2 = _mm256_movemask_epi8(m2).cast_unsigned();
                    if k2 != 0 {
                        return Some(offset + 64 + k2.trailing_zeros() as usize);
                    }
                    let k3 = _mm256_movemask_epi8(m3).cast_unsigned();
                    return Some(offset + 96 + k3.trailing_zeros() as usize);
                }
            }
            offset += 128;
        }
    }

    while offset + AVX2_BLOCK_BYTES <= len {
        // SAFETY: `offset + 32 <= len`.
        let found = unsafe { cmp_vec_avx2::<NEEDLES>(_mm256_loadu_si256(ptr.add(offset).cast::<__m256i>()), v1, v2, v3, v4) };
        let mask = _mm256_movemask_epi8(found).cast_unsigned();
        if mask != 0 {
            return Some(offset + mask.trailing_zeros() as usize);
        }
        offset += AVX2_BLOCK_BYTES;
    }

    if offset < len {
        let Some(tail_start) = len.checked_sub(AVX2_BLOCK_BYTES) else {
            return find_scalar::<NEEDLES>(&input[offset..], first, second, third, fourth).map(|at| offset + at);
        };
        // SAFETY: `tail_start + 32 == len`.
        let found = unsafe { cmp_vec_avx2::<NEEDLES>(_mm256_loadu_si256(ptr.add(tail_start).cast::<__m256i>()), v1, v2, v3, v4) };
        let mask = _mm256_movemask_epi8(found).cast_unsigned() >> (offset - tail_start);
        if mask != 0 {
            return Some(offset + mask.trailing_zeros() as usize);
        }
    }
    None
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline]
#[target_feature(enable = "avx2")]
fn cmp_vec_avx2<const NEEDLES: usize>(block: __m256i, v1: __m256i, v2: __m256i, v3: __m256i, v4: __m256i) -> __m256i {
    let mut found = _mm256_cmpeq_epi8(block, v1);
    if NEEDLES >= 2 {
        found = _mm256_or_si256(found, _mm256_cmpeq_epi8(block, v2));
    }
    if NEEDLES >= 3 {
        found = _mm256_or_si256(found, _mm256_cmpeq_epi8(block, v3));
    }
    if NEEDLES >= 4 {
        found = _mm256_or_si256(found, _mm256_cmpeq_epi8(block, v4));
    }
    found
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
pub(super) fn block_mask_avx2(input: &[u8; STRUCTURAL_BLOCK_BYTES], first: u8, second: u8, third: u8) -> u32 {
    let block = load_avx2(input);
    let first = _mm256_set1_epi8(first.cast_signed());
    let second = _mm256_set1_epi8(second.cast_signed());
    let third = _mm256_set1_epi8(third.cast_signed());
    let found = _mm256_or_si256(
        _mm256_or_si256(_mm256_cmpeq_epi8(block, first), _mm256_cmpeq_epi8(block, second)),
        _mm256_cmpeq_epi8(block, third),
    );
    _mm256_movemask_epi8(found).cast_unsigned()
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline]
pub(super) fn find_neon<const NEEDLES: usize>(input: &[u8], first: u8, second: u8, third: u8, fourth: u8) -> Option<usize> {
    let (blocks, tail) = input.as_chunks::<NEON_BLOCK_BYTES>();
    for (index, block) in blocks.iter().enumerate() {
        let mask = block_mask_neon::<NEEDLES>(block, first, second, third, fourth);
        if mask != 0 {
            return Some(index * NEON_BLOCK_BYTES + mask.trailing_zeros() as usize);
        }
    }
    if tail.is_empty() {
        return None;
    }
    let scanned = blocks.len() * NEON_BLOCK_BYTES;
    let Some(last) = input.last_chunk::<NEON_BLOCK_BYTES>() else {
        return find_scalar::<NEEDLES>(tail, first, second, third, fourth);
    };
    let mask = block_mask_neon::<NEEDLES>(last, first, second, third, fourth) >> (NEON_BLOCK_BYTES - tail.len());
    (mask != 0).then(|| scanned + mask.trailing_zeros() as usize)
}

/// Loads 16 bytes into a NEON vector.
///
/// Unlike x86, NEON has no pointer-free full-width load (`vld1q_u8` takes a
/// raw pointer; the alternatives cost an extra instruction or a target
/// feature), so `unsafe` is kept here but reduced to the trivial case: the
/// argument is exactly the 16 bytes the load reads.
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "single-instruction NEON load helper must fold directly into the caller's block loop"
)]
fn load_neon(half: &[u8; 16]) -> uint8x16_t {
    // SAFETY: the `target_feature = "neon"` gate on this function proves the
    // build targets Advanced SIMD, so the intrinsic is available, and `half`
    // is exactly the 16 bytes the load reads.
    unsafe { vld1q_u8(half.as_ptr()) }
}

/// Computes the structural bitmask for one 32-byte block using NEON.
///
/// The `#[target_feature(enable = "neon")]` attribute is deliberately omitted
/// so that this stays inlinable into the record parser. It would add nothing:
/// this function only exists when the whole build enables `neon`.
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "inlining folds the constant needle count into the NEON structural block scan"
)]
pub(super) fn block_mask_neon<const NEEDLES: usize>(
    input: &[u8; STRUCTURAL_BLOCK_BYTES],
    first: u8,
    second: u8,
    third: u8,
    fourth: u8,
) -> u32 {
    let (halves, _) = input.as_chunks::<16>();
    let low = load_neon(&halves[0]);
    let high = load_neon(&halves[1]);
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "every operation is a NEON intrinsic justified by the single target-feature argument below"
    )]
    // SAFETY: the `target_feature = "neon"` gate on this function proves the
    // build targets Advanced SIMD, so every intrinsic below is available.
    unsafe {
        let first = vdupq_n_u8(first);
        let second = vdupq_n_u8(second);
        let third = vdupq_n_u8(third);
        let fourth = vdupq_n_u8(fourth);
        let mut found_low = vceqq_u8(low, first);
        let mut found_high = vceqq_u8(high, first);
        if NEEDLES >= 2 {
            found_low = vorrq_u8(found_low, vceqq_u8(low, second));
            found_high = vorrq_u8(found_high, vceqq_u8(high, second));
        }
        if NEEDLES >= 3 {
            found_low = vorrq_u8(found_low, vceqq_u8(low, third));
            found_high = vorrq_u8(found_high, vceqq_u8(high, third));
        }
        if NEEDLES >= 4 {
            found_low = vorrq_u8(found_low, vceqq_u8(low, fourth));
            found_high = vorrq_u8(found_high, vceqq_u8(high, fourth));
        }
        u32::from(neon_half_mask(found_low)) | (u32::from(neon_half_mask(found_high)) << 16)
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline(always)]
fn neon_half_mask(found: uint8x16_t) -> u16 {
    const WEIGHTS: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "every operation is a NEON intrinsic justified by the single target-feature argument below"
    )]
    // SAFETY: the `target_feature = "neon"` gate on this function proves the
    // build targets Advanced SIMD, so every intrinsic below is available, and
    // `WEIGHTS` holds exactly the 16 bytes the load reads.
    unsafe {
        let weights = vld1q_u8(WEIGHTS.as_ptr());
        let selected = vandq_u8(found, weights);
        u16::from(vaddv_u8(vget_low_u8(selected))) | (u16::from(vaddv_u8(vget_high_u8(selected))) << 8)
    }
}
