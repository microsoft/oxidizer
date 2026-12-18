// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Byte-search and structural-mask kernels.

use alloc::boxed::Box;
#[cfg(target_arch = "x86")]
use core::arch::x86::{
    __m256i, _mm256_add_epi64, _mm256_and_si256, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8, _mm256_or_si256,
    _mm256_sad_epu8, _mm256_set1_epi8, _mm256_setr_epi8, _mm256_setzero_si256, _mm256_sub_epi8, _mm256_testz_si256,
};
#[cfg(all(target_arch = "x86_64", any(test, feature = "std"), not(miri)))]
use core::arch::x86_64::{__cpuid, __cpuid_count, _xgetbv};
#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::{
    __m128i, __m256i, _mm_cmpeq_epi8, _mm_cvtsi64_si128, _mm_loadl_epi64, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128, _mm_set1_epi8,
    _mm_unpacklo_epi64, _mm256_add_epi64, _mm256_and_si256, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8, _mm256_or_si256,
    _mm256_sad_epu8, _mm256_set1_epi8, _mm256_setr_epi8, _mm256_setzero_si256, _mm256_sub_epi8, _mm256_subs_epu8, _mm256_testz_si256,
    _pext_u64,
};
use core::fmt::{self, Debug, Formatter};
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use core::mem;

#[cfg(test)]
std::thread_local! {
    static LITERAL_WORK: core::cell::Cell<(usize, usize)> = const {
        core::cell::Cell::new((0, 0))
    };
    static PLAIN_SCAN_BYTES: core::cell::Cell<usize> = const {
        core::cell::Cell::new(0)
    };
    static TWO_WAY_COMPARISONS: core::cell::Cell<usize> = const {
        core::cell::Cell::new(0)
    };
    static SUFFIX_COMPARISONS: core::cell::Cell<usize> = const {
        core::cell::Cell::new(0)
    };
}

#[cfg(test)]
fn record_literal_verification() {
    LITERAL_WORK.with(|work| {
        let (verifications, factorizations) = work.get();
        work.set((verifications + 1, factorizations));
    });
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
const AVX2_BLOCK_BYTES: usize = 32;
#[cfg(target_arch = "x86_64")]
const SSE2_BLOCK_BYTES: usize = 16;
const SWAR_ONES: u64 = u64::MAX / u8::MAX as u64;
const SWAR_HIGHS: u64 = SWAR_ONES << 7;
/// Shortest needle the literal search verifies with the two-way algorithm.
///
/// A shorter needle checks each candidate by direct comparison: at most seven
/// byte tests, with only a rank lookup per needle byte as setup. The two-way
/// algorithm stays linear for any needle length but first factorizes the
/// needle, which [`find_literal`] does on every call and [`Literal`] once. A
/// larger value raises the direct check's worst case per candidate; a smaller
/// one adds the factorization to shorter needles. The `literal_search` bench
/// measures each path. `benches/tuning.rs` compares thresholds 4/8/16 using
/// prepared and one-shot searches with periodic near-hits, early/late matches
/// and absence; other byte distributions can change the best threshold.
const TWO_WAY_MIN_NEEDLE_BYTES: usize = {
    #[cfg(any(test, feature = "benchmarking"))]
    {
        crate::tuning::threshold(option_env!("COSEVA_TUNE_TWO_WAY_MIN_NEEDLE_BYTES"), 8, 2, 64, 1)
    }
    #[cfg(not(any(test, feature = "benchmarking")))]
    {
        8
    }
};
/// How many leading bytes a `_near` search tests one at a time before it
/// switches to vector blocks.
///
/// Callers search for the next delimiter, quote, or record ending, which in
/// short fields is a few bytes away. The byte loop finds it without the fixed
/// cost of a vector search, but costs a test per byte when the hit is far. Sixteen is half an
/// AVX2 block. `benches/tuning.rs` compares 8/16/32 on hits at offsets
/// 8/16/32 and absence in a 256-byte input. Native ISA and hit-distance
/// distributions can change the useful probe length.
#[cfg_attr(
    all(target_arch = "x86_64", target_feature = "sse2", not(test)),
    expect(dead_code, reason = "x86_64 SSE2 uses a 16-byte vector probe instead of the scalar prefix probe")
)]
const NEAR_PROBE_BYTES: usize = {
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
/// One bit per byte fills the `u32` mask and matches one AVX2 or two NEON vectors.
const STRUCTURAL_BLOCK_BYTES: usize = 32;

/// Builds a SIMD vector by listing every lane of `block` in ascending order.
///
/// The `setr`-flavoured intrinsics take their lanes in memory order and accept
/// plain integers rather than a pointer, so a whole block can be loaded without
/// `unsafe`. LLVM recognizes the pattern and folds it back into the single
/// unaligned load it would have emitted for `_mm256_loadu_si256`, so this costs
/// nothing; it merely removes the raw pointer and the readability proof that
/// came with it.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
macro_rules! lanes {
    ($intrinsic:path, $block:expr, $($index:literal),+ $(,)?) => {
        $intrinsic($($block[$index].cast_signed()),+)
    };
}

#[derive(Clone, Copy, Debug)]
pub struct StructuralBlock<'input> {
    input: &'input [u8],
    start: usize,
    mask: u32,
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
    pub const fn count(&self) -> usize {
        self.mask.count_ones() as usize
    }

    #[cfg(any(test, not(all(target_arch = "aarch64", target_feature = "neon"))))]
    const fn matches(&self) -> usize {
        self.mask.count_ones() as usize
    }
}

#[derive(Debug)]
pub struct StructuralBlocks<'input> {
    input: &'input [u8],
    first: u8,
    second: u8,
    third: u8,
    next_block: usize,
    skip_below: usize,
    /// Whether the AVX2 classifier runs. Detecting it once here keeps the
    /// feature check out of the per-block loop.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    avx2: bool,
}

impl<'input> StructuralBlocks<'input> {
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
    fn block_mask(&self, remaining: &[u8], block_len: usize) -> u32 {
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
        if self.avx2 && self.next_block + STRUCTURAL_BLOCK_BYTES <= self.input.len() {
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

/// Locates the first byte equal to `first`.
#[inline]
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

/// Find the first occurrence of a multi-byte literal.
///
/// An empty needle matches at offset zero; a one-byte needle uses [`find1`].
/// A needle of up to seven bytes scans with [`find1`] for its final byte, or
/// for another byte that a static frequency rank rates clearly rarer, and
/// compares the whole needle at each candidate. A longer one scans for its
/// final byte and verifies each candidate by worst-case-linear two-way
/// matching. Either way the work is linear in the input. [`Literal`] runs the
/// same search with the needle's setup done once, which is what
/// `Predicate::contains` in the facade crate uses for both the raw-input
/// pushdown and already-decoded field values, so the two share one
/// implementation instead of each carrying their own.
pub fn find_literal(needle: &[u8], input: &[u8]) -> Option<usize> {
    match needle {
        [] => Some(0),
        &[first] => find1(first, input),
        _ if needle.len() > input.len() => None,
        _ if needle.len() < TWO_WAY_MIN_NEEDLE_BYTES => find_short(needle, rare_byte_offset(needle), input),
        _ => {
            let anchor = rare_byte_offset(needle);
            let candidates_end = input.len() - needle.len() + anchor + 1;
            let hit = find1(needle[anchor], &input[anchor..candidates_end])?;
            if &input[hit..hit + needle.len()] == needle {
                return Some(hit);
            }
            let next = hit + 1;
            if next + needle.len() > input.len() {
                return None;
            }
            TwoWay::with_anchor(needle, anchor)
                .find(needle, &input[next..])
                .map(|offset| next + offset)
        }
    }
}

/// How common each byte value is in typical text, higher for more common.
///
/// This is the `memchr` crate's default `memmem` rank table (MIT or
/// Unlicense, by Andrew Gallant), derived from a corpus of source code, prose
/// and binaries. Bytes `0xC0` and above rank highest because they lead UTF-8
/// sequences.
#[rustfmt::skip]
const BYTE_RANK: [u8; 256] = [
     55,  52,  51,  50,  49,  48,  47,  46,  45, 103, 242,  66,  67, 229,  44,  43, // 0x00
     42,  41,  40,  39,  38,  37,  36,  35,  34,  33,  56,  32,  31,  30,  29,  28, // 0x10
    255, 148, 164, 149, 136, 160, 155, 173, 221, 222, 134, 122, 232, 202, 215, 224, // 0x20
    208, 220, 204, 187, 183, 179, 177, 168, 178, 200, 226, 195, 154, 184, 174, 126, // 0x30
    120, 191, 157, 194, 170, 189, 162, 161, 150, 193, 142, 137, 171, 176, 185, 167, // 0x40
    186, 112, 175, 192, 188, 156, 140, 143, 123, 133, 128, 147, 138, 146, 114, 223, // 0x50
    151, 249, 216, 238, 236, 253, 227, 218, 230, 247, 135, 180, 241, 233, 246, 244, // 0x60
    231, 139, 245, 243, 251, 235, 201, 196, 240, 214, 152, 182, 205, 181, 127,  27, // 0x70
    212, 211, 210, 213, 228, 197, 169, 159, 131, 172, 105,  80,  98,  96,  97,  81, // 0x80
    207, 145, 116, 115, 144, 130, 153, 121, 107, 132, 109, 110, 124, 111,  82, 108, // 0x90
    118, 141, 113, 129, 119, 125, 165, 117,  92, 106,  83,  72,  99,  93,  65,  79, // 0xA0
    166, 237, 163, 199, 190, 225, 209, 203, 198, 217, 219, 206, 234, 248, 158, 239, // 0xB0
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, // 0xC0
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, // 0xD0
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, // 0xE0
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, // 0xF0
];

/// How much rarer than the final byte another byte must rank before a short
/// search anchors on it instead.
///
/// The common lowercase letters rank within about 25 of each other, and which
/// of them is rarer in a given column depends on the data rather than on the
/// table. A margin of 32 moves the anchor only to a byte of a clearly rarer
/// class, such as an uppercase letter, most digits, or a rare letter.
///
/// Measured in Callgrind instructions against the final-byte anchor, the
/// margin keeps every gain of a pure rank and none of its losses. Both cut
/// `filter` `equals_filtered/thousandth` from 205,813 to 65,058 (`Boston`
/// anchors on `B`) and `literal_search` `short_absent/dense_final_byte` from
/// 26,214,426 to 262,648. With no margin, `osto` anchors on the `s` that
/// every `Massachusetts` holds, raising `contains_filtered/thousandth` from
/// 133,829 to 373,273, and `short_absent/common_ranked_byte` costs 28,311,656
/// instead of 262,643.
const RANK_MARGIN: u8 = 32;

/// The offset a short search anchors on: the byte [`BYTE_RANK`] rates
/// rarest, preferring the later offset on a tie, unless it is not at least
/// [`RANK_MARGIN`] rarer than the final byte, which is then the anchor.
fn rare_byte_offset(needle: &[u8]) -> usize {
    let Some((&last, _)) = needle.split_last() else {
        return 0;
    };
    let final_rank = BYTE_RANK[usize::from(last)];
    // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "a positive rank improvement is required to return rarest, and that improvement necessarily overwrites its initializer; otherwise the unchanged final-byte offset is returned")]
    let mut rarest = 0;
    let mut rank = final_rank;
    for (offset, &byte) in needle.iter().enumerate().rev() {
        if BYTE_RANK[usize::from(byte)] < rank {
            rank = BYTE_RANK[usize::from(byte)];
            rarest = offset;
        }
    }
    if final_rank - rank >= RANK_MARGIN {
        rarest
    } else {
        needle.len() - 1
    }
}

/// Finds a needle of 2 to 7 bytes by scanning for its byte at `anchor` and
/// comparing the whole needle at each candidate.
///
/// Each candidate costs at most seven byte comparisons and advances the
/// search by at least one byte, so the work stays linear in the input.
#[inline(always)]
#[expect(clippy::inline_always, reason = "inlining avoids nested call overhead on short literal searches")]
#[cfg_attr(
    all(target_arch = "x86_64", target_feature = "sse2"),
    expect(clippy::cast_ptr_alignment, reason = "SSE2 unaligned loads accept arbitrary byte pointers")
)]
fn find_short(needle: &[u8], anchor: usize, input: &[u8]) -> Option<usize> {
    debug_assert!(
        (2..TWO_WAY_MIN_NEEDLE_BYTES).contains(&needle.len()),
        "a short needle has 2 to 7 bytes"
    );
    debug_assert!(input.len() >= needle.len(), "the caller must reject a needle longer than the input");
    debug_assert!(anchor < needle.len(), "the anchor lies inside the needle");

    let nlen = needle.len();
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if input.len() >= AVX2_BLOCK_BYTES + nlen && avx2_available() {
        // SAFETY: Runtime detection proved AVX2 support.
        return unsafe { find_short_avx2(needle, anchor, input) };
    }

    let target = needle[anchor];
    // Number of candidate start offsets (0..=max_start, always >= 1).
    let count = input.len() - nlen + 1;
    let ptr = input.as_ptr();

    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    if count >= SSE2_BLOCK_BYTES {
        // SAFETY: SSE2 is guaranteed on x86_64 and `anchor + count <= input.len()`.
        unsafe {
            let v0 = _mm_set1_epi8(target.cast_signed());
            let mut pos = 0usize;
            let cand_ptr = ptr.add(anchor);
            while pos + SSE2_BLOCK_BYTES <= count {
                let block = _mm_loadu_si128(cand_ptr.add(pos).cast::<__m128i>());
                let mut mask = _mm_movemask_epi8(_mm_cmpeq_epi8(block, v0)).cast_unsigned();
                while mask != 0 {
                    let start = pos + mask.trailing_zeros() as usize;
                    if short_bytes_eq(core::slice::from_raw_parts(ptr.add(start), nlen), needle) {
                        return Some(start);
                    }
                    mask &= mask - 1;
                }
                pos += SSE2_BLOCK_BYTES;
            }
            if pos < count {
                let tail_base = count - SSE2_BLOCK_BYTES;
                let block = _mm_loadu_si128(cand_ptr.add(tail_base).cast::<__m128i>());
                let mut mask = _mm_movemask_epi8(_mm_cmpeq_epi8(block, v0)).cast_unsigned() >> (pos - tail_base);
                while mask != 0 {
                    let start = pos + mask.trailing_zeros() as usize;
                    if short_bytes_eq(core::slice::from_raw_parts(ptr.add(start), nlen), needle) {
                        return Some(start);
                    }
                    mask &= mask - 1;
                }
            }
            return None;
        }
    }

    #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
    if count >= 32 {
        let candidates = &input[..anchor + count];
        let mut at = anchor;
        while let Some(&byte) = candidates.get(at) {
            if byte != target {
                at += 1 + find1(target, &candidates[at + 1..])?;
            }
            let start = at - anchor;
            if short_bytes_eq(&input[start..start + nlen], needle) {
                return Some(start);
            }
            // #[gamma::skip(assign.add_to_sub, stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
            // #[gamma::skip(literal.int_decrement, reason = "interrupted campaign: timeout or out of memory")]
            at += 1;
        }
        return None;
    }

    // SSE2 handles counts of at least 16 above; other targets handle counts of at least 32 above.
    // SAFETY: `count = input.len() - nlen + 1`, so for all `i < count`,
    // `i + anchor < input.len()` and `i + nlen <= input.len()`.
    unsafe {
        let cand_ptr = ptr.add(anchor);
        let mut i = 0usize;
        while i < count {
            #[cfg(test)]
            assert!(i <= input.len() - nlen, "candidate exceeds readable input");
            if *cand_ptr.add(i) == target && short_bytes_eq(core::slice::from_raw_parts(ptr.add(i), nlen), needle) {
                return Some(i);
            }
            // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
            // #[gamma::skip(literal.int_decrement, reason = "interrupted campaign: timeout or out of memory")]
            i += 1;
        }
    }
    None
}

/// Checks a single 32-byte AVX2 anchor match lane without spilling vectors.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn verify_short_lane_avx2(eq_lane: __m256i, base: usize, max_start: usize, needle: &[u8], input: &[u8]) -> Option<usize> {
    let nlen = needle.len();
    let mut mask = _mm256_movemask_epi8(eq_lane).cast_unsigned();
    if nlen == 2 {
        let start = base + mask.trailing_zeros() as usize;
        return (start <= max_start).then_some(start);
    }
    while mask != 0 {
        let start = base + mask.trailing_zeros() as usize;
        if start <= max_start && short_bytes_eq(&input[start..start + nlen], needle) {
            return Some(start);
        }
        mask &= mask - 1;
    }
    None
}

/// Two-byte AVX2 fallback for dense-anchor inputs (e.g. `"aaba"` in `"aaaa..."`)
/// once the fast single-byte scan encounters false positives.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads accept arbitrary byte pointers")]
unsafe fn find_short_avx2_pair(needle: &[u8], anchor: usize, input: &[u8], mut pos: usize) -> Option<usize> {
    let nlen = needle.len();
    let b0 = needle[anchor];
    let mut second = if anchor == 0 { nlen - 1 } else { 0 };
    if needle[second] == b0 {
        for (i, &b) in needle.iter().enumerate() {
            if b != b0 {
                second = i;
                break;
            }
        }
    }
    let v0 = _mm256_set1_epi8(b0.cast_signed());
    let v1 = _mm256_set1_epi8(needle[second].cast_signed());
    let max_start = input.len() - nlen;
    let max_vec_start = max_start + 1;
    let ptr = input.as_ptr();

    while pos + 128 <= max_vec_start {
        // SAFETY: `pos + 128 <= max_vec_start`, so `pos + {anchor,second} + 128 <= input.len()`.
        unsafe {
            let p0 = ptr.add(pos + anchor);
            let q0 = ptr.add(pos + second);
            let eq0 = _mm256_and_si256(
                _mm256_cmpeq_epi8(_mm256_loadu_si256(p0.cast::<__m256i>()), v0),
                _mm256_cmpeq_epi8(_mm256_loadu_si256(q0.cast::<__m256i>()), v1),
            );
            let eq1 = _mm256_and_si256(
                _mm256_cmpeq_epi8(_mm256_loadu_si256(p0.add(32).cast::<__m256i>()), v0),
                _mm256_cmpeq_epi8(_mm256_loadu_si256(q0.add(32).cast::<__m256i>()), v1),
            );
            let eq2 = _mm256_and_si256(
                _mm256_cmpeq_epi8(_mm256_loadu_si256(p0.add(64).cast::<__m256i>()), v0),
                _mm256_cmpeq_epi8(_mm256_loadu_si256(q0.add(64).cast::<__m256i>()), v1),
            );
            let eq3 = _mm256_and_si256(
                _mm256_cmpeq_epi8(_mm256_loadu_si256(p0.add(96).cast::<__m256i>()), v0),
                _mm256_cmpeq_epi8(_mm256_loadu_si256(q0.add(96).cast::<__m256i>()), v1),
            );
            let any = _mm256_or_si256(_mm256_or_si256(eq0, eq1), _mm256_or_si256(eq2, eq3));
            if _mm256_testz_si256(any, any) == 0 {
                if _mm256_testz_si256(eq0, eq0) == 0
                    && let Some(found) = verify_short_lane_avx2(eq0, pos, max_start, needle, input)
                {
                    return Some(found);
                }
                if _mm256_testz_si256(eq1, eq1) == 0
                    && let Some(found) = verify_short_lane_avx2(eq1, pos + 32, max_start, needle, input)
                {
                    return Some(found);
                }
                if _mm256_testz_si256(eq2, eq2) == 0
                    && let Some(found) = verify_short_lane_avx2(eq2, pos + 64, max_start, needle, input)
                {
                    return Some(found);
                }
                if _mm256_testz_si256(eq3, eq3) == 0
                    && let Some(found) = verify_short_lane_avx2(eq3, pos + 96, max_start, needle, input)
                {
                    return Some(found);
                }
            }
        }
        pos += 128;
    }

    while pos + AVX2_BLOCK_BYTES <= max_vec_start {
        // SAFETY: `pos + 32 <= max_vec_start`, so `pos + {anchor,second} + 32 <= input.len()`.
        unsafe {
            let eq0 = _mm256_and_si256(
                _mm256_cmpeq_epi8(_mm256_loadu_si256(ptr.add(pos + anchor).cast()), v0),
                _mm256_cmpeq_epi8(_mm256_loadu_si256(ptr.add(pos + second).cast()), v1),
            );
            if _mm256_testz_si256(eq0, eq0) == 0
                && let Some(found) = verify_short_lane_avx2(eq0, pos, max_start, needle, input)
            {
                return Some(found);
            }
        }
        pos += AVX2_BLOCK_BYTES;
    }

    if pos <= max_start {
        let tail_base = max_vec_start - AVX2_BLOCK_BYTES;
        // SAFETY: caller ensures `input.len() >= 32 + nlen`.
        unsafe {
            let eq0 = _mm256_and_si256(
                _mm256_cmpeq_epi8(_mm256_loadu_si256(ptr.add(tail_base + anchor).cast()), v0),
                _mm256_cmpeq_epi8(_mm256_loadu_si256(ptr.add(tail_base + second).cast()), v1),
            );
            if _mm256_testz_si256(eq0, eq0) == 0 {
                let mut mask = _mm256_movemask_epi8(eq0).cast_unsigned();
                mask >>= pos - tail_base;
                while mask != 0 {
                    let start = pos + mask.trailing_zeros() as usize;
                    if nlen == 2 || short_bytes_eq(&input[start..start + nlen], needle) {
                        return Some(start);
                    }
                    mask &= mask - 1;
                }
            }
        }
    }
    None
}

/// Adaptive AVX2 scan for short needles (2..7 bytes).
///
/// Probes the first 32-byte block before unrolling 128 bytes per iteration on
/// the single rarest anchor byte (`v0`) for maximum throughput; if false
/// positives appear, switches to two-byte SIMD filtering
/// (`find_short_avx2_pair`) for the remainder.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads accept arbitrary byte pointers")]
fn find_short_avx2(needle: &[u8], anchor: usize, input: &[u8]) -> Option<usize> {
    let nlen = needle.len();
    let v0 = _mm256_set1_epi8(needle[anchor].cast_signed());
    let max_start = input.len() - nlen;
    let max_vec_start = max_start + 1;
    let ptr = input.as_ptr();

    // Probe the first 32B block before loading 128B so matches near the start
    // of the haystack avoid three unnecessary vector loads.
    assert!(
        AVX2_BLOCK_BYTES <= max_vec_start,
        "find_short dispatches AVX2 only with a full vector of candidate starts"
    );
    // SAFETY: `32 <= max_vec_start` and `anchor < nlen`.
    unsafe {
        let eq0 = _mm256_cmpeq_epi8(_mm256_loadu_si256(ptr.add(anchor).cast::<__m256i>()), v0);
        let mut mask = _mm256_movemask_epi8(eq0).cast_unsigned();
        if mask != 0 {
            while mask != 0 {
                let start = mask.trailing_zeros() as usize;
                if short_bytes_eq(core::slice::from_raw_parts(ptr.add(start), nlen), needle) {
                    return Some(start);
                }
                mask &= mask - 1;
            }
            return find_short_avx2_pair(needle, anchor, input, AVX2_BLOCK_BYTES);
        }
    }
    let mut pos = AVX2_BLOCK_BYTES;

    while pos + 128 <= max_vec_start {
        // SAFETY: `pos + 128 <= max_vec_start`, so `pos + anchor + 128 <= input.len()`.
        unsafe {
            let p0 = ptr.add(pos + anchor);
            let eq0 = _mm256_cmpeq_epi8(_mm256_loadu_si256(p0.cast::<__m256i>()), v0);
            let eq1 = _mm256_cmpeq_epi8(_mm256_loadu_si256(p0.add(32).cast::<__m256i>()), v0);
            let eq2 = _mm256_cmpeq_epi8(_mm256_loadu_si256(p0.add(64).cast::<__m256i>()), v0);
            let eq3 = _mm256_cmpeq_epi8(_mm256_loadu_si256(p0.add(96).cast::<__m256i>()), v0);
            let any = _mm256_or_si256(_mm256_or_si256(eq0, eq1), _mm256_or_si256(eq2, eq3));
            if _mm256_testz_si256(any, any) == 0 {
                let m0 = _mm256_movemask_epi8(eq0).cast_unsigned();
                if m0 != 0 {
                    let mut mask = m0;
                    while mask != 0 {
                        let start = pos + mask.trailing_zeros() as usize;
                        if short_bytes_eq(core::slice::from_raw_parts(ptr.add(start), nlen), needle) {
                            return Some(start);
                        }
                        mask &= mask - 1;
                    }
                }
                let m1 = _mm256_movemask_epi8(eq1).cast_unsigned();
                if m1 != 0 {
                    let mut mask = m1;
                    while mask != 0 {
                        let start = pos + 32 + mask.trailing_zeros() as usize;
                        if short_bytes_eq(core::slice::from_raw_parts(ptr.add(start), nlen), needle) {
                            return Some(start);
                        }
                        mask &= mask - 1;
                    }
                }
                let m2 = _mm256_movemask_epi8(eq2).cast_unsigned();
                if m2 != 0 {
                    let mut mask = m2;
                    while mask != 0 {
                        let start = pos + 64 + mask.trailing_zeros() as usize;
                        if short_bytes_eq(core::slice::from_raw_parts(ptr.add(start), nlen), needle) {
                            return Some(start);
                        }
                        mask &= mask - 1;
                    }
                }
                let m3 = _mm256_movemask_epi8(eq3).cast_unsigned();
                if m3 != 0 {
                    let mut mask = m3;
                    while mask != 0 {
                        let start = pos + 96 + mask.trailing_zeros() as usize;
                        if short_bytes_eq(core::slice::from_raw_parts(ptr.add(start), nlen), needle) {
                            return Some(start);
                        }
                        mask &= mask - 1;
                    }
                }
                // False positive(s) in this 128B block: switch to two-byte SIMD
                // filtering for the remainder to guard against dense anchors.
                return find_short_avx2_pair(needle, anchor, input, pos + 128);
            }
        }
        pos += 128;
    }

    while pos + AVX2_BLOCK_BYTES <= max_vec_start {
        // SAFETY: `pos + 32 <= max_vec_start`.
        unsafe {
            let eq0 = _mm256_cmpeq_epi8(_mm256_loadu_si256(ptr.add(pos + anchor).cast()), v0);
            if _mm256_testz_si256(eq0, eq0) == 0 {
                let mut mask = _mm256_movemask_epi8(eq0).cast_unsigned();
                while mask != 0 {
                    let start = pos + mask.trailing_zeros() as usize;
                    if short_bytes_eq(&input[start..start + nlen], needle) {
                        return Some(start);
                    }
                    mask &= mask - 1;
                }
            }
        }
        pos += AVX2_BLOCK_BYTES;
    }

    if pos <= max_start {
        let tail_base = max_vec_start - AVX2_BLOCK_BYTES;
        // SAFETY: caller ensures `input.len() >= 32 + nlen`.
        unsafe {
            let eq0 = _mm256_cmpeq_epi8(_mm256_loadu_si256(ptr.add(tail_base + anchor).cast()), v0);
            if _mm256_testz_si256(eq0, eq0) == 0 {
                let mut mask = _mm256_movemask_epi8(eq0).cast_unsigned() >> (pos - tail_base);
                while mask != 0 {
                    let start = pos + mask.trailing_zeros() as usize;
                    if short_bytes_eq(&input[start..start + nlen], needle) {
                        return Some(start);
                    }
                    mask &= mask - 1;
                }
            }
        }
    }
    None
}

/// Inline byte-slice equality optimized for short fields (`<= 32` bytes) so
/// filter predicates and literal verifiers avoid out-of-line `bcmp` calls.
#[must_use]
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "inlining eliminates out-of-line calls on short predicate comparisons"
)]
pub fn bytes_eq(left: &[u8], right: &[u8]) -> bool {
    #[cfg(test)]
    record_literal_verification();
    let len = left.len();
    if len != right.len() {
        return false;
    }
    let lp = left.as_ptr();
    let rp = right.as_ptr();
    if
    // #[gamma::skip(cond.always_false, relational.le_to_lt, literal.int_decrement, literal.int_to_one, literal.int_to_zero, tag = "equivalent", reason = "the cold equality kernel also accepts short slices and compares all bytes; changing dispatch preserves equality, verification count, and allocation")]
    len <= 16 {
        // SAFETY: `left.len() == right.len() == len`; all unaligned reads stay within `0..len`.
        unsafe {
            if
            // #[gamma::skip(relational.ge_to_gt, literal.int_increment, tag = "equivalent", reason = "length eight can use the first and last four-byte loads instead, which cover the identical complete slice without allocation or different verification counts")]
            len >= 8 {
                return lp.cast::<u64>().read_unaligned() == rp.cast::<u64>().read_unaligned()
                    && lp.add(len - 8).cast::<u64>().read_unaligned() == rp.add(len - 8).cast::<u64>().read_unaligned();
            }
            if len >= 4 {
                return lp.cast::<u32>().read_unaligned() == rp.cast::<u32>().read_unaligned()
                    && lp.add(len - 4).cast::<u32>().read_unaligned() == rp.add(len - 4).cast::<u32>().read_unaligned();
            }
            if len >= 2 {
                return lp.cast::<u16>().read_unaligned() == rp.cast::<u16>().read_unaligned() && *lp.add(len - 1) == *rp.add(len - 1);
            }
            return len == 0 || *lp == *rp;
        }
    }
    bytes_eq_long(left, right)
}

#[cold]
#[inline(never)]
#[cfg_attr(
    all(target_arch = "x86_64", target_feature = "sse2"),
    expect(clippy::cast_ptr_alignment, reason = "SSE2 unaligned reads accept arbitrary byte pointers")
)]
fn bytes_eq_long(left: &[u8], right: &[u8]) -> bool {
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    {
        let len = left.len();
        if len <= 16 {
            return left == right;
        }
        if len <= 32 {
            use core::arch::x86_64::{_mm_setzero_si128, _mm_xor_si128};
            let lp = left.as_ptr();
            let rp = right.as_ptr();
            // SAFETY: `16 < len <= 32` and SSE2 is guaranteed on x86_64.
            unsafe {
                let a0 = _mm_loadu_si128(lp.cast::<__m128i>());
                let b0 = _mm_loadu_si128(rp.cast::<__m128i>());
                let a1 = _mm_loadu_si128(lp.add(len - 16).cast::<__m128i>());
                let b1 = _mm_loadu_si128(rp.add(len - 16).cast::<__m128i>());
                let diff = _mm_or_si128(_mm_xor_si128(a0, b0), _mm_xor_si128(a1, b1));
                return _mm_movemask_epi8(_mm_cmpeq_epi8(diff, _mm_setzero_si128())) == 0xFFFF;
            }
        }
    }
    left == right
}

/// Inline byte-slice equality for short needles so LLVM does not emit an
/// out-of-line `bcmp` call on every candidate confirmation.
#[inline]
fn short_bytes_eq(left: &[u8], right: &[u8]) -> bool {
    #[cfg(test)]
    record_literal_verification();
    debug_assert_eq!(left.len(), right.len());
    let len = right.len();
    let lp = left.as_ptr();
    let rp = right.as_ptr();
    // SAFETY: `left.len() == right.len() == len`; all unaligned reads stay within `0..len`.
    unsafe {
        if len >= 4 {
            if
            // #[gamma::skip(cond.always_false, literal.int_decrement, literal.int_to_one, literal.int_to_zero, tag = "equivalent", reason = "the outer guard excludes lengths below four; omitting its four-byte shortcut compares the same word twice with identical equality, verification count, and allocation")]
            len == 4 {
                return lp.cast::<u32>().read_unaligned() == rp.cast::<u32>().read_unaligned();
            }
            if
            // #[gamma::skip(cond.always_false, relational.le_to_lt, literal.int_decrement, literal.int_to_one, literal.int_to_zero, tag = "equivalent", reason = "the bounded scalar fallback compares every byte; excluded lengths retain identical equality, verification count, and allocation")]
            len <= 8 {
                return lp.cast::<u32>().read_unaligned() == rp.cast::<u32>().read_unaligned()
                    && lp.add(len - 4).cast::<u32>().read_unaligned() == rp.add(len - 4).cast::<u32>().read_unaligned();
            }
        } else if len >= 2 {
            return lp.cast::<u16>().read_unaligned() == rp.cast::<u16>().read_unaligned() && *lp.add(len - 1) == *rp.add(len - 1);
        } else {
            return len == 0 || *lp == *rp;
        }
    }
    let mut index = 0;
    while index < len {
        // SAFETY: `index < len`.
        if unsafe { *lp.add(index) != *rp.add(index) } {
            return false;
        }
        // #[gamma::skip(literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        index += 1;
    }
    true
}

/// A two-way factorization of a needle of at least two bytes: where the
/// needle splits into a left and right half, and the period that decides how
/// far a full mismatch may shift it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct TwoWay {
    crit_pos: usize,
    period: usize,
    anchor: usize,
    short_period: bool,
}

impl TwoWay {
    fn with_anchor(needle: &[u8], anchor: usize) -> Self {
        #[cfg(test)]
        LITERAL_WORK.with(|work| {
            let (verifications, factorizations) = work.get();
            work.set((verifications, factorizations + 1));
        });
        debug_assert!(needle.len() >= 2, "the two-way factorization needs a needle of at least two bytes");

        let ascending_suffix = maximal_suffix(needle, false);
        let descending_suffix = maximal_suffix(needle, true);
        let (crit_pos, crit_period) = if
        // #[gamma::skip(relational.gt_to_ge, tag = "equivalent", reason = "equal maximal-suffix positions in both byte orders require a uniform needle, for which both factorizations are (0, 1)")]
        ascending_suffix.0 > descending_suffix.0 {
            ascending_suffix
        } else {
            descending_suffix
        };

        let short_period = needle[..crit_pos] == needle[crit_period..crit_period + crit_pos];
        let period = if short_period {
            crit_period
        } else {
            crit_pos.max(needle.len() - crit_pos) + 1
        };
        Self {
            crit_pos,
            period,
            anchor,
            short_period,
        }
    }

    /// Finds `needle`, which must be the needle `self` was built from and no
    /// longer than `input`.
    fn find(self, needle: &[u8], input: &[u8]) -> Option<usize> {
        debug_assert!(input.len() >= needle.len(), "the caller must reject a needle longer than the input");

        let Self {
            crit_pos,
            period,
            anchor,
            short_period,
        } = self;
        let anchor_byte = needle[anchor];
        let last_start = input.len() - needle.len();
        let candidates_end = last_start + anchor + 1;
        let mut base = 0;
        let mut memory = 0;
        #[cfg(test)]
        let mut comparisons = 0_usize;

        loop {
            if base > last_start {
                return None;
            }

            if input[base + anchor] != anchor_byte {
                base += 1 + find1(anchor_byte, &input[base + anchor + 1..candidates_end])?;
                memory = 0;
            }

            let mut i = if
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "when short_period is false, memory remains zero, so max(crit_pos, memory) equals crit_pos without changing comparisons")]
            short_period {
                crit_pos.max(memory)
            } else {
                crit_pos
            };
            while i < needle.len() {
                #[cfg(test)]
                {
                    comparisons += 1;
                    assert!(comparisons <= input.len().saturating_mul(4), "two-way comparison budget exceeded");
                    TWO_WAY_COMPARISONS.with(|count| count.set(count.get() + 1));
                }
                if needle[i] != input[base + i] {
                    break;
                }
                i += 1;
            }
            if i < needle.len() {
                base += i - crit_pos + 1;
                if
                // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "when short_period is false, memory is already zero and resetting it is an identity")]
                short_period {
                    memory = 0;
                }
                continue;
            }

            let back_limit = if
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "when short_period is false, memory remains zero, so selecting memory instead of zero preserves the exact backward comparisons")]
            short_period { memory } else { 0 };
            let mut mismatch = false;
            let mut j = crit_pos;
            while j > back_limit {
                j -= 1;
                #[cfg(test)]
                {
                    comparisons += 1;
                    assert!(comparisons <= input.len().saturating_mul(4), "two-way comparison budget exceeded");
                    TWO_WAY_COMPARISONS.with(|count| count.set(count.get() + 1));
                }
                if needle[j] != input[base + j] {
                    mismatch = true;
                    break;
                }
            }
            if !mismatch {
                return Some(base);
            }
            base += period;
            if
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "when short_period is false, every use of memory selects its other branch, so storing unused local memory changes no result or comparison")]
            short_period {
                memory = needle.len() - period;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LiteralSearchPlan {
    Single,
    Word2,
    Word4,
    Word8,
    Scalar,
    Wide,
}

#[inline]
fn literal_search_plan(needle_len: usize, candidates: usize) -> LiteralSearchPlan {
    if candidates == 1 {
        LiteralSearchPlan::Single
    } else if candidates < 16 {
        match needle_len {
            2 => LiteralSearchPlan::Word2,
            4 => LiteralSearchPlan::Word4,
            8 => LiteralSearchPlan::Word8,
            _ => LiteralSearchPlan::Scalar,
        }
    } else {
        LiteralSearchPlan::Wide
    }
}

/// A literal prepared for repeated searches.
///
/// [`find_literal`] factorizes a needle of eight or more bytes, or ranks the
/// bytes of a shorter one, before every search. A `Literal` does that once,
/// when it is built, so searching many short inputs for the same needle costs
/// only the searches.
#[derive(Clone, Eq, Hash, PartialEq)]
pub struct Literal {
    bytes: Box<[u8]>,
    two_way: Option<TwoWay>,
    /// The offset a needle of 2 or more bytes anchors its search on.
    anchor: usize,
    /// Pre-fetched byte at `anchor` to avoid dependent loads on short inputs.
    anchor_byte: u8,
}

impl Literal {
    /// Prepares `bytes` for searching.
    #[must_use]
    pub fn new(bytes: impl Into<Box<[u8]>>) -> Self {
        let bytes = bytes.into();
        let anchor = rare_byte_offset(&bytes);
        let anchor_byte = bytes.get(anchor).copied().unwrap_or(0);
        let two_way = (bytes.len() >= TWO_WAY_MIN_NEEDLE_BYTES).then(|| TwoWay::with_anchor(&bytes, anchor));
        Self {
            bytes,
            two_way,
            anchor,
            anchor_byte,
        }
    }

    /// The literal's bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Finds the first occurrence of the literal in `input`, with the same
    /// result as [`find_literal`].
    ///
    /// This is one call, as [`find_literal`] is, rather than inlined, which
    /// would leave a field predicate built on it two calls and too large to
    /// inline into the caller's record loop.
    #[must_use]
    #[inline]
    pub fn find(&self, input: &[u8]) -> Option<usize> {
        let nlen = self.bytes.len();
        if nlen > input.len() {
            return None;
        }
        if nlen <= 1 {
            return if nlen == 0 { Some(0) } else { find1(self.anchor_byte, input) };
        }
        let count = input.len() - nlen + 1;
        let ptr = input.as_ptr();
        let anchor = self.anchor;
        let target = self.anchor_byte;
        // SAFETY: word plans select their exact needle width, and each candidate
        // fits in the input because `count = input.len() - nlen + 1`.
        unsafe {
            match literal_search_plan(nlen, count) {
                LiteralSearchPlan::Single => bytes_eq(input, &self.bytes).then_some(0),
                LiteralSearchPlan::Wide => self.find_wide(input, count),
                LiteralSearchPlan::Word4 => {
                    #[cfg(test)]
                    assert_eq!(nlen, 4, "word plan must match its readable needle width");
                    let needle_word = self.bytes.as_ptr().cast::<u32>().read_unaligned();
                    let mut i = 0usize;
                    while i < count {
                        #[cfg(test)]
                        assert!(i <= input.len() - nlen, "candidate exceeds readable input");
                        if ptr.add(i).cast::<u32>().read_unaligned() == needle_word {
                            return Some(i);
                        }
                        // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
                        // #[gamma::skip(literal.int_decrement, reason = "interrupted campaign: timeout or out of memory")]
                        i += 1;
                    }
                    None
                }
                LiteralSearchPlan::Word2 => {
                    #[cfg(test)]
                    assert_eq!(nlen, 2, "word plan must match its readable needle width");
                    let needle_word = self.bytes.as_ptr().cast::<u16>().read_unaligned();
                    let mut i = 0usize;
                    while i < count {
                        #[cfg(test)]
                        assert!(i <= input.len() - nlen, "candidate exceeds readable input");
                        if ptr.add(i).cast::<u16>().read_unaligned() == needle_word {
                            return Some(i);
                        }
                        // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
                        // #[gamma::skip(literal.int_decrement, reason = "interrupted campaign: timeout or out of memory")]
                        i += 1;
                    }
                    None
                }
                LiteralSearchPlan::Word8 => {
                    #[cfg(test)]
                    assert_eq!(nlen, 8, "word plan must match its readable needle width");
                    let needle_word = self.bytes.as_ptr().cast::<u64>().read_unaligned();
                    let mut i = 0usize;
                    while i < count {
                        #[cfg(test)]
                        assert!(i <= input.len() - nlen, "candidate exceeds readable input");
                        if ptr.add(i).cast::<u64>().read_unaligned() == needle_word {
                            return Some(i);
                        }
                        // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
                        // #[gamma::skip(literal.int_decrement, reason = "interrupted campaign: timeout or out of memory")]
                        i += 1;
                    }
                    None
                }
                LiteralSearchPlan::Scalar => {
                    let cand_ptr = ptr.add(anchor);
                    let mut i = 0usize;
                    while i < count {
                        #[cfg(test)]
                        assert!(i <= input.len() - nlen, "candidate exceeds readable input");
                        if *cand_ptr.add(i) == target && bytes_eq(core::slice::from_raw_parts(ptr.add(i), nlen), &self.bytes) {
                            return Some(i);
                        }
                        // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
                        // #[gamma::skip(literal.int_decrement, reason = "interrupted campaign: timeout or out of memory")]
                        i += 1;
                    }
                    None
                }
            }
        }
    }

    /// Finds the first occurrence of `self` in `input` while simultaneously
    /// verifying that the skipped prefix `input[..hit]` contains no `quote`
    /// bytes and counting/locating `terminator` bytes in that prefix.
    ///
    /// Returns `(hit, scan_skip_span(&input[..hit], quote, terminator))`, where
    /// `hit` is `input.len()` when the literal is absent.
    #[must_use]
    #[inline]
    pub fn seek_and_scan_skip(&self, input: &[u8], quote: u8, terminator: u8) -> (usize, Option<(usize, Option<usize>)>) {
        #[cfg(target_arch = "x86_64")]
        if self.bytes.len() >= 2
            && self.two_way.is_none()
            && input.len() >= self.bytes.len() + 63
            && x86_has_all(X86_FEAT_AVX2 | X86_FEAT_POPCNT)
        {
            // SAFETY: `x86_has_all(X86_FEAT_AVX2 | X86_FEAT_POPCNT)` verified AVX2 and POPCNT support.
            return unsafe {
                if self.anchor == 0 {
                    self.seek_and_scan_skip_avx2::<true>(input, quote, terminator)
                } else {
                    self.seek_and_scan_skip_avx2::<false>(input, quote, terminator)
                }
            };
        }
        let hit = self.find(input).unwrap_or(input.len());
        (hit, scan_skip_span(&input[..hit], quote, terminator))
    }

    #[cfg(target_arch = "x86_64")]
    #[cold]
    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "cold tail helper receives live register state from the AVX2 loop"
    )]
    fn seek_and_scan_skip_tail(
        &self,
        input: &[u8],
        base: usize,
        quote: u8,
        terminator: u8,
        has_quote: bool,
        term_count: usize,
        last_base: usize,
        last_mask: u64,
    ) -> (usize, Option<(usize, Option<usize>)>) {
        let hit = self.find(&input[base..]).map_or(input.len(), |offset| base + offset);
        if has_quote {
            return (hit, None);
        }
        let Some((tail_count, tail_last)) = scan_skip_span(&input[base..hit], quote, terminator) else {
            return (hit, None);
        };
        let total = term_count + tail_count;
        let last = tail_last
            .map(|offset| base + offset)
            .or_else(|| (term_count != 0).then(|| last_base + (63 - last_mask.leading_zeros() as usize)));
        (hit, Some((total, last)))
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,popcnt")]
    #[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads accept arbitrary byte pointers")]
    unsafe fn seek_and_scan_skip_avx2<const ANCHOR_ZERO: bool>(
        &self,
        input: &[u8],
        quote: u8,
        terminator: u8,
    ) -> (usize, Option<(usize, Option<usize>)>) {
        let len = input.len();
        let nlen = self.bytes.len();
        let count = len - nlen + 1;
        let ptr = input.as_ptr();
        let anchor = if ANCHOR_ZERO { 0 } else { self.anchor };
        let v_anchor = _mm256_set1_epi8(self.anchor_byte.cast_signed());
        let v_quote = _mm256_set1_epi8(quote.cast_signed());
        let v_term = _mm256_set1_epi8(terminator.cast_signed());
        let mut q_any = _mm256_setzero_si256();
        let mut base = 0usize;
        let mut term_count = 0usize;
        let mut last_base = 0usize;
        let mut last_mask = 0_u64;

        while base + 128 <= count {
            // SAFETY: `base + 128 <= count = len - nlen + 1`, so `base + 128 <= len`
            // and `base + anchor + 128 <= len`.
            unsafe {
                let p = ptr.add(base);
                let v0 = _mm256_loadu_si256(p.cast::<__m256i>());
                let v1 = _mm256_loadu_si256(p.add(32).cast::<__m256i>());
                let v2 = _mm256_loadu_si256(p.add(64).cast::<__m256i>());
                let v3 = _mm256_loadu_si256(p.add(96).cast::<__m256i>());
                let (a0, a1, a2, a3) = if ANCHOR_ZERO {
                    (v0, v1, v2, v3)
                } else {
                    let pa = p.add(anchor);
                    (
                        _mm256_loadu_si256(pa.cast::<__m256i>()),
                        _mm256_loadu_si256(pa.add(32).cast::<__m256i>()),
                        _mm256_loadu_si256(pa.add(64).cast::<__m256i>()),
                        _mm256_loadu_si256(pa.add(96).cast::<__m256i>()),
                    )
                };
                let m0 = _mm256_cmpeq_epi8(a0, v_anchor);
                let m1 = _mm256_cmpeq_epi8(a1, v_anchor);
                let m2 = _mm256_cmpeq_epi8(a2, v_anchor);
                let m3 = _mm256_cmpeq_epi8(a3, v_anchor);
                let m01 = _mm256_or_si256(m0, m1);
                let m23 = _mm256_or_si256(m2, m3);
                let m_any = _mm256_or_si256(m01, m23);
                let q0 = _mm256_cmpeq_epi8(v0, v_quote);
                let q1 = _mm256_cmpeq_epi8(v1, v_quote);
                let t0 = _mm256_cmpeq_epi8(v0, v_term);
                let t1 = _mm256_cmpeq_epi8(v1, v_term);
                if _mm256_testz_si256(m_any, m_any) != 0 {
                    let q2 = _mm256_cmpeq_epi8(v2, v_quote);
                    let q3 = _mm256_cmpeq_epi8(v3, v_quote);
                    q_any = _mm256_or_si256(q_any, _mm256_or_si256(_mm256_or_si256(q0, q1), _mm256_or_si256(q2, q3)));
                    let t2 = _mm256_cmpeq_epi8(v2, v_term);
                    let t3 = _mm256_cmpeq_epi8(v3, v_term);
                    let t01 = _mm256_or_si256(t0, t1);
                    let t23 = _mm256_or_si256(t2, t3);
                    let t_any = _mm256_or_si256(t01, t23);
                    if _mm256_testz_si256(t_any, t_any) == 0 {
                        let term_mask_lo = u64::from(_mm256_movemask_epi8(t0).cast_unsigned())
                            | (u64::from(_mm256_movemask_epi8(t1).cast_unsigned()) << 32);
                        let term_mask_hi = u64::from(_mm256_movemask_epi8(t2).cast_unsigned())
                            | (u64::from(_mm256_movemask_epi8(t3).cast_unsigned()) << 32);
                        term_count += (term_mask_lo.count_ones() + term_mask_hi.count_ones()) as usize;
                        if term_mask_hi != 0 {
                            last_base = base + 64;
                            last_mask = term_mask_hi;
                        } else {
                            last_base = base;
                            last_mask = term_mask_lo;
                        }
                    }
                    base += 128;
                    continue;
                }
                // Anchor hit in this 128B block; if the first 64B half has no anchor,
                // commit its quote/terminator state and step into the second half.
                if _mm256_testz_si256(m01, m01) != 0 {
                    q_any = _mm256_or_si256(q_any, _mm256_or_si256(q0, q1));
                    let t01 = _mm256_or_si256(t0, t1);
                    if _mm256_testz_si256(t01, t01) == 0 {
                        let term_mask_lo = u64::from(_mm256_movemask_epi8(t0).cast_unsigned())
                            | (u64::from(_mm256_movemask_epi8(t1).cast_unsigned()) << 32);
                        term_count += term_mask_lo.count_ones() as usize;
                        last_base = base;
                        last_mask = term_mask_lo;
                    }
                    base += 64;
                }
                break;
            }
        }

        while base + 64 <= count {
            // SAFETY: `base + 64 <= count = len - nlen + 1`, so `base + 64 <= len`
            // and `base + anchor + 64 <= len`.
            unsafe {
                let p = ptr.add(base);
                let v0 = _mm256_loadu_si256(p.cast::<__m256i>());
                let v1 = _mm256_loadu_si256(p.add(32).cast::<__m256i>());
                let (a0, a1) = if ANCHOR_ZERO {
                    (v0, v1)
                } else {
                    let pa = p.add(anchor);
                    (
                        _mm256_loadu_si256(pa.cast::<__m256i>()),
                        _mm256_loadu_si256(pa.add(32).cast::<__m256i>()),
                    )
                };
                let m0 = _mm256_cmpeq_epi8(a0, v_anchor);
                let m1 = _mm256_cmpeq_epi8(a1, v_anchor);
                let m_any = _mm256_or_si256(m0, m1);
                if _mm256_testz_si256(m_any, m_any) == 0 {
                    let mm0 = _mm256_movemask_epi8(m0).cast_unsigned();
                    let mm1 = _mm256_movemask_epi8(m1).cast_unsigned();
                    let mut mask = u64::from(mm0) | (u64::from(mm1) << 32);
                    while mask != 0 {
                        let rel = mask.trailing_zeros() as usize;
                        if bytes_eq(core::slice::from_raw_parts(p.add(rel), nlen), &self.bytes) {
                            let hit = base + rel;
                            if _mm256_testz_si256(q_any, q_any) == 0 {
                                return (hit, None);
                            }
                            if rel != 0 {
                                let prefix_mask = (1_u64 << rel) - 1;
                                let q0 = _mm256_cmpeq_epi8(v0, v_quote);
                                let q1 = _mm256_cmpeq_epi8(v1, v_quote);
                                let qm0 = _mm256_movemask_epi8(q0).cast_unsigned();
                                let qm1 = _mm256_movemask_epi8(q1).cast_unsigned();
                                let qm = (u64::from(qm0) | (u64::from(qm1) << 32)) & prefix_mask;
                                if qm != 0 {
                                    return (hit, None);
                                }
                                let t0 = _mm256_cmpeq_epi8(v0, v_term);
                                let t1 = _mm256_cmpeq_epi8(v1, v_term);
                                let tm0 = _mm256_movemask_epi8(t0).cast_unsigned();
                                let tm1 = _mm256_movemask_epi8(t1).cast_unsigned();
                                let tm = (u64::from(tm0) | (u64::from(tm1) << 32)) & prefix_mask;
                                if tm != 0 {
                                    term_count += tm.count_ones() as usize;
                                    last_base = base;
                                    last_mask = tm;
                                }
                            }
                            let last = (term_count != 0).then(|| last_base + (63 - last_mask.leading_zeros() as usize));
                            return (hit, Some((term_count, last)));
                        }
                        mask &= mask - 1;
                    }
                }
                let q0 = _mm256_cmpeq_epi8(v0, v_quote);
                let q1 = _mm256_cmpeq_epi8(v1, v_quote);
                q_any = _mm256_or_si256(q_any, _mm256_or_si256(q0, q1));
                let t0 = _mm256_cmpeq_epi8(v0, v_term);
                let t1 = _mm256_cmpeq_epi8(v1, v_term);
                let t_any = _mm256_or_si256(t0, t1);
                if _mm256_testz_si256(t_any, t_any) == 0 {
                    let tm0 = _mm256_movemask_epi8(t0).cast_unsigned();
                    let tm1 = _mm256_movemask_epi8(t1).cast_unsigned();
                    let tm = u64::from(tm0) | (u64::from(tm1) << 32);
                    term_count += tm.count_ones() as usize;
                    last_base = base;
                    last_mask = tm;
                }
            }
            base += 64;
        }

        self.seek_and_scan_skip_tail(
            input,
            base,
            quote,
            terminator,
            _mm256_testz_si256(q_any, q_any) == 0,
            term_count,
            last_base,
            last_mask,
        )
    }

    #[inline(never)]
    fn find_wide(&self, input: &[u8], count: usize) -> Option<usize> {
        let nlen = self.bytes.len();
        let ptr = input.as_ptr();
        let anchor = self.anchor;
        let target = self.anchor_byte;
        if let Some(two_way) = self.two_way {
            // Fast first-anchor probe with SIMD `find1` and inline `bytes_eq`
            // before falling back to worst-case-linear Two-Way matching.
            let candidates_end = count + anchor;
            let hit = find1(target, &input[anchor..candidates_end])?;
            // SAFETY: `hit < count`, so `hit + nlen <= input.len()`.
            let candidate = unsafe { core::slice::from_raw_parts(ptr.add(hit), nlen) };
            if bytes_eq(candidate, &self.bytes) {
                return Some(hit);
            }
            let next = hit + 1;
            if next + nlen > input.len() {
                return None;
            }
            return two_way.find(&self.bytes, &input[next..]).map(|offset| next + offset);
        }
        find_short(&self.bytes, anchor, input)
    }
}

impl Debug for Literal {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        self.bytes.fmt(f)
    }
}

fn maximal_suffix(needle: &[u8], reverse_order: bool) -> (usize, usize) {
    #[cfg(test)]
    let mut comparisons = 0_usize;
    let mut pos = 0;
    let mut candidate = 1;
    let mut offset = 0;
    let mut period = 1;

    while let Some(&next) = needle.get(candidate + offset) {
        #[cfg(test)]
        {
            comparisons += 1;
            assert!(
                comparisons <= needle.len().saturating_mul(4),
                "maximal-suffix comparison budget exceeded"
            );
            SUFFIX_COMPARISONS.with(|count| count.set(count.get() + 1));
        }
        let current = needle[pos + offset];
        let candidate_is_smaller = if reverse_order { next > current } else { next < current };
        if candidate_is_smaller {
            candidate += offset + 1;
            offset = 0;
            period = candidate - pos;
        } else if next == current {
            if offset + 1 == period {
                candidate += offset + 1;
                offset = 0;
            } else {
                offset += 1;
            }
        } else {
            pos = candidate;
            candidate += 1;
            offset = 0;
            period = 1;
        }
    }
    (pos, period)
}

/// Find the last occurrence of `needle` in `input`.
///
/// Used to locate the start of the record containing a candidate hit.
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
fn count1_portable(needle: u8, input: &[u8]) -> usize {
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
    let lanes = unsafe { core::mem::transmute::<__m256i, [u64; 4]>(totals) };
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

fn count1_scalar(needle: u8, input: &[u8]) -> usize {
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
pub fn find4(first: u8, second: u8, third: u8, fourth: u8, input: &[u8]) -> Option<usize> {
    find::<4>(input, first, second, third, fourth)
}

/// Locates the first byte equal to `first`, testing the first few bytes one at
/// a time before switching to vector blocks.
///
/// The scalar prefix pays off when a hit is expected within a few bytes, such
/// as the end of a short field.
#[inline]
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
fn find_sse2_short<const NEEDLES: usize>(input: &[u8], first: u8, second: u8, third: u8, fourth: u8) -> Option<usize> {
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
fn find_short_swar<const NEEDLES: usize>(input: &[u8], first: u8, second: u8, third: u8, fourth: u8) -> Option<usize> {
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
const X86_FEAT_INIT: u8 = 1 << 7;

#[cfg(all(any(target_arch = "x86", target_arch = "x86_64"), any(test, feature = "std")))]
static X86_FEATURE_CACHE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

#[cfg(all(target_arch = "x86_64", any(test, feature = "std"), not(miri)))]
#[target_feature(enable = "xsave")]
#[inline]
unsafe fn xgetbv0() -> u64 {
    // SAFETY: caller verified CPUID leaf 1 ECX bit 27 (OSXSAVE).
    unsafe { _xgetbv(0) }
}

#[cfg(all(any(target_arch = "x86", target_arch = "x86_64"), any(test, feature = "std")))]
#[cfg(all(target_arch = "x86_64", any(test, not(miri))))]
fn cpuid_features(basic: u32, extended: Option<u32>, ymm_os_enabled: bool) -> u8 {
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

#[cfg(all(any(target_arch = "x86", target_arch = "x86_64"), any(test, feature = "std")))]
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
    X86_FEATURE_CACHE.store(bits, core::sync::atomic::Ordering::Relaxed);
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
        #[cfg(any(test, feature = "std"))]
        {
            let cached = X86_FEATURE_CACHE.load(core::sync::atomic::Ordering::Relaxed);
            if cached != 0 { cached } else { init_x86_features() }
        }
        #[cfg(not(any(test, feature = "std")))]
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

#[cfg(any(test, all(feature = "private-test-util", any(target_arch = "x86", target_arch = "x86_64"))))]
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

/// Single-pass scan of a skipped filter span: returns `None` if `quote` occurs
/// anywhere in `input`, otherwise `Some((terminator_count, last_terminator))`.
#[inline]
#[must_use]
pub fn scan_skip_span(input: &[u8], quote: u8, terminator: u8) -> Option<(usize, Option<usize>)> {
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
fn scan_skip_span_avx2_popcnt(input: &[u8], quote: u8, terminator: u8) -> Option<(usize, Option<usize>)> {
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

    let last = (last_mask != 0).then(|| last_base + (63 - last_mask.leading_zeros() as usize));
    Some((count, last))
}

#[inline]
fn scan_skip_span_scalar(input: &[u8], quote: u8, terminator: u8) -> Option<(usize, Option<usize>)> {
    let mut records = 0usize;
    let mut last = None;
    for (at, &byte) in input.iter().enumerate() {
        if byte == quote {
            return None;
        }
        if byte == terminator {
            records += 1;
            last = Some(at);
        }
    }
    Some((records, last))
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[target_feature(enable = "sse2")]
fn scan_skip_span_sse2(input: &[u8], quote: u8, terminator: u8) -> Option<(usize, Option<usize>)> {
    let v_quote = _mm_set1_epi8(quote.cast_signed());
    let v_term = _mm_set1_epi8(terminator.cast_signed());
    let (blocks, tail) = input.as_chunks::<SSE2_BLOCK_BYTES>();
    let mut count = 0usize;
    let mut last = None;
    for (index, block) in blocks.iter().enumerate() {
        let v = load_sse2(block);
        if _mm_movemask_epi8(_mm_cmpeq_epi8(v, v_quote)) != 0 {
            return None;
        }
        let term_mask = _mm_movemask_epi8(_mm_cmpeq_epi8(v, v_term)).cast_unsigned();
        if term_mask != 0 {
            count += term_mask.count_ones() as usize;
            last = Some(index * SSE2_BLOCK_BYTES + (31 - term_mask.leading_zeros() as usize));
        }
    }
    let base = blocks.len() * SSE2_BLOCK_BYTES;
    let (tail_count, tail_last) = scan_skip_span_scalar(tail, quote, terminator)?;
    Some((count + tail_count, tail_last.map(|at| base + at).or(last)))
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
fn scan_skip_span_avx2(input: &[u8], quote: u8, terminator: u8) -> Option<(usize, Option<usize>)> {
    let v_quote = _mm256_set1_epi8(quote.cast_signed());
    let v_term = _mm256_set1_epi8(terminator.cast_signed());
    let (blocks, tail) = input.as_chunks::<AVX2_BLOCK_BYTES>();
    let mut count = 0usize;
    let mut last = None;
    for (index, block) in blocks.iter().enumerate() {
        let v = load_avx2(block);
        if _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, v_quote)) != 0 {
            return None;
        }
        let term_mask = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, v_term)).cast_unsigned();
        if term_mask != 0 {
            count += term_mask.count_ones() as usize;
            last = Some(index * AVX2_BLOCK_BYTES + (31 - term_mask.leading_zeros() as usize));
        }
    }
    let base = blocks.len() * AVX2_BLOCK_BYTES;
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    let (tail_count, tail_last) = if tail.len() >= SSE2_BLOCK_BYTES {
        scan_skip_span_sse2(tail, quote, terminator)?
    } else {
        scan_skip_span_scalar(tail, quote, terminator)?
    };
    #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
    let (tail_count, tail_last) = scan_skip_span_scalar(tail, quote, terminator)?;
    Some((count + tail_count, tail_last.map(|at| base + at).or(last)))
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

/// Scan up to `out.len()` consecutive plain (unquoted, newline-terminated,
/// at most `max_record_len` bytes) record start offsets from `input[start..]`.
///
/// Stops before any record containing `quote`, exceeding `max_record_len`,
/// or reaching EOF without a line feed. Returns `(written, next_start)`.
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

fn scan_plain_record_starts_scalar(input: &[u8], start: usize, quote: u8, max_record_len: usize, out: &mut [u64]) -> (usize, usize) {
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
const fn matches_fast<const NEEDLES: usize>(byte: u8, first: u8, second: u8, third: u8, fourth: u8) -> bool {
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
fn contains_any<const NEEDLES: usize>(input: &[u8], first: u8, second: u8, third: u8, fourth: u8) -> bool {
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
unsafe fn contains_any_sse2<const NEEDLES: usize>(input: &[u8], first: u8, second: u8, third: u8, fourth: u8) -> bool {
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
unsafe fn contains_any_avx2<const NEEDLES: usize>(input: &[u8], first: u8, second: u8, third: u8, fourth: u8) -> bool {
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
fn find_avx2<const NEEDLES: usize>(input: &[u8], first: u8, second: u8, third: u8, fourth: u8) -> Option<usize> {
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
fn block_mask_avx2(input: &[u8; STRUCTURAL_BLOCK_BYTES], first: u8, second: u8, third: u8) -> u32 {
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
fn find_neon<const NEEDLES: usize>(input: &[u8], first: u8, second: u8, third: u8, fourth: u8) -> Option<usize> {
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
    reason = "measured on x86: block loads must fold into the record parser to keep it inlinable"
)]
fn load_neon(half: &[u8; 16]) -> core::arch::aarch64::uint8x16_t {
    // SAFETY: the `target_feature = "neon"` gate on this function proves the
    // build targets Advanced SIMD, so the intrinsic is available, and `half`
    // is exactly the 16 bytes the load reads.
    unsafe { core::arch::aarch64::vld1q_u8(half.as_ptr()) }
}

/// Computes the structural bitmask for one 32-byte block using NEON.
///
/// The `#[target_feature(enable = "neon")]` attribute is deliberately omitted
/// so that this stays inlinable into the record parser. It would add nothing:
/// this function only exists when the whole build enables `neon`.
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline(always)]
fn block_mask_neon<const NEEDLES: usize>(input: &[u8; STRUCTURAL_BLOCK_BYTES], first: u8, second: u8, third: u8, fourth: u8) -> u32 {
    use core::arch::aarch64::{vceqq_u8, vdupq_n_u8, vorrq_u8};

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
fn neon_half_mask(found: core::arch::aarch64::uint8x16_t) -> u16 {
    use core::arch::aarch64::{vaddv_u8, vandq_u8, vget_high_u8, vget_low_u8};

    const WEIGHTS: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "every operation is a NEON intrinsic justified by the single target-feature argument below"
    )]
    // SAFETY: the `target_feature = "neon"` gate on this function proves the
    // build targets Advanced SIMD, so every intrinsic below is available, and
    // `WEIGHTS` holds exactly the 16 bytes the load reads.
    unsafe {
        let weights = core::arch::aarch64::vld1q_u8(WEIGHTS.as_ptr());
        let selected = vandq_u8(found, weights);
        u16::from(vaddv_u8(vget_low_u8(selected))) | (u16::from(vaddv_u8(vget_high_u8(selected))) << 8)
    }
}

#[cfg(test)]
#[path = "search_tests.rs"]
mod focused_tests;

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;

    use super::{
        Literal, NEAR_PROBE_BYTES, STRUCTURAL_BLOCK_BYTES, StructuralBlock, StructuralBlocks, TWO_WAY_MIN_NEEDLE_BYTES, count1,
        count1_portable, find_literal, find1, find1_near, find2, find2_near, find3, find3_near, find4, find4_near, rfind1,
    };

    #[test]
    fn native_and_portable_counts_and_block_masks_match_scalar_oracles() {
        let input: Vec<u8> = (0..129).map(|i| if i % 7 == 0 { b',' } else { b'x' }).collect();
        let check = || {
            for len in [0, 1, 31, 32, 33, 64, 129] {
                for needle in *b",xz" {
                    assert_eq!(
                        count1(needle, &input[..len]),
                        input[..len].iter().fold(0, |count, &byte| count + usize::from(byte == needle)),
                    );
                }
            }
            let blocks = StructuralBlocks::new(&input, b',', b'"', b'\n');
            let expected = input[..32]
                .iter()
                .enumerate()
                .fold(0, |mask, (i, &byte)| mask | (u32::from(matches!(byte, b',' | b'"' | b'\n')) << i));
            assert_eq!(blocks.block_mask(&input, 32), expected);
        };
        check();
        super::test_support::without_avx2(check);
    }

    #[test]
    fn prepared_literal_diagnostics_do_not_emit_control_bytes() {
        let literal = Literal::new(b"needle\n\x1b\xff".as_slice());
        assert_eq!(literal.find(b"xneedle\n\x1b\xffy"), Some(1));
        let shown = alloc::format!("{literal:?}");
        assert!(shown.contains("10, 27, 255"));
        assert!(!shown.contains(['\n', '\x1b', '\u{fffd}']));
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn cpuid_mapping_respects_leaf_availability_and_os_vector_state() {
        use super::{X86_FEAT_AVX2, X86_FEAT_BMI1, X86_FEAT_BMI2, X86_FEAT_INIT, X86_FEAT_PCLMULQDQ, X86_FEAT_POPCNT, cpuid_features};

        let scalar = (1 << 1) | (1 << 23);
        let vector = (1 << 27) | (1 << 28);
        let extended = (1 << 3) | (1 << 5) | (1 << 8);
        let non_avx = X86_FEAT_INIT | X86_FEAT_PCLMULQDQ | X86_FEAT_POPCNT | X86_FEAT_BMI1 | X86_FEAT_BMI2;
        for (leaf1, leaf7, ymm, expected) in [
            (0, None, false, X86_FEAT_INIT),
            (1 << 1, None, false, X86_FEAT_INIT | X86_FEAT_PCLMULQDQ),
            (1 << 23, None, false, X86_FEAT_INIT | X86_FEAT_POPCNT),
            (0, Some(1 << 3), false, X86_FEAT_INIT | X86_FEAT_BMI1),
            (0, Some(1 << 8), false, X86_FEAT_INIT | X86_FEAT_BMI2),
            (vector, Some(1 << 5), true, X86_FEAT_INIT | X86_FEAT_AVX2),
            (vector, Some(1 << 5), false, X86_FEAT_INIT),
            (scalar | vector, Some(extended), true, non_avx | X86_FEAT_AVX2),
            (scalar | vector, Some(extended), false, non_avx),
            (scalar | vector, None, true, X86_FEAT_INIT | X86_FEAT_PCLMULQDQ | X86_FEAT_POPCNT),
            (0, Some(0), false, X86_FEAT_INIT),
        ] {
            assert_eq!(
                cpuid_features(leaf1, leaf7, ymm),
                expected,
                "leaf1={leaf1:x} leaf7={leaf7:?} ymm={ymm}"
            );
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn direct_cpuid_x86_features_match_std_detect() {
        let feats = super::x86_features();
        assert_eq!((feats & super::X86_FEAT_AVX2) != 0, std::is_x86_feature_detected!("avx2"),);
        assert_eq!((feats & super::X86_FEAT_BMI1) != 0, std::is_x86_feature_detected!("bmi1"),);
        assert_eq!((feats & super::X86_FEAT_BMI2) != 0, std::is_x86_feature_detected!("bmi2"),);
        assert_eq!((feats & super::X86_FEAT_POPCNT) != 0, std::is_x86_feature_detected!("popcnt"),);
        assert_eq!((feats & super::X86_FEAT_PCLMULQDQ) != 0, std::is_x86_feature_detected!("pclmulqdq"),);
    }

    #[test]
    fn bytes_eq_matches_slice_equality_for_all_short_and_long_lengths() {
        for len in 0_u8..=33 {
            let left: Vec<u8> = (0..len).map(|i| i.wrapping_mul(17).wrapping_add(3)).collect();
            let mut right = left.clone();
            assert!(super::bytes_eq(&left, &right));
            for diff_at in 0..usize::from(len) {
                right[diff_at] ^= 0x01;
                assert!(!super::bytes_eq(&left, &right), "len={len} diff_at={diff_at}");
                right[diff_at] ^= 0x01;
            }
            if len > 0 {
                assert!(!super::bytes_eq(&left, &right[..usize::from(len) - 1]));
            }
        }
    }

    /// Deterministic xorshift generator so the differential tests are
    /// reproducible without pulling in a dependency.
    struct Rng(u64);

    impl Rng {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn byte_from(&mut self, alphabet: &[u8]) -> u8 {
            let slot = usize::try_from(self.next_u64() % alphabet.len() as u64).expect("a value reduced modulo the length fits usize");
            alphabet[slot]
        }
    }

    #[expect(
        clippy::naive_bytecount,
        reason = "this is the trivial reference the SIMD count is differentially checked against"
    )]
    fn naive_count1(needle: u8, input: &[u8]) -> usize {
        input.iter().filter(|&&byte| byte == needle).count()
    }

    fn naive_find1(needle: u8, input: &[u8]) -> Option<usize> {
        input.iter().position(|&byte| byte == needle)
    }

    fn naive_find_literal(needle: &[u8], input: &[u8]) -> Option<usize> {
        if needle.is_empty() {
            return Some(0);
        }
        if needle.len() > input.len() {
            return None;
        }
        (0..=input.len() - needle.len()).find(|&start| input[start..].starts_with(needle))
    }

    /// Lengths clustered around the 32-byte block boundary catch tail
    /// off-by-ones, which are the classic scanning-primitive defect.
    const INTERESTING_LENGTHS: &[usize] = &[0, 1, 2, 7, 8, 9, 15, 16, 17, 31, 32, 33, 47, 48, 49, 63, 64, 65, 95, 96, 97];

    #[test]
    fn primitives_match_naive_over_random_inputs() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        // A small alphabet makes the needles land frequently, including in the
        // partial trailing block that the tail path handles separately.
        let alphabet = b"ab\n,\"";
        for &len in INTERESTING_LENGTHS {
            for _ in 0..if cfg!(miri) { 2 } else { 64 } {
                let input: Vec<u8> = (0..len).map(|_| rng.byte_from(alphabet)).collect();
                for &needle in b"ab\n,\"z" {
                    assert_eq!(
                        count1(needle, &input),
                        naive_count1(needle, &input),
                        "count1 needle {needle} len {len} input {input:?}"
                    );
                    assert_eq!(
                        count1_portable(needle, &input),
                        naive_count1(needle, &input),
                        "count1_portable needle {needle} len {len} input {input:?}"
                    );
                    assert_eq!(
                        find1(needle, &input),
                        naive_find1(needle, &input),
                        "find1 needle {needle} len {len} input {input:?}"
                    );
                    assert_eq!(
                        find1_near(needle, &input),
                        naive_find1(needle, &input),
                        "find1_near needle {needle} len {len} input {input:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn count1_handles_every_full_block_and_tail_offset() {
        for len in 0..=STRUCTURAL_BLOCK_BYTES * 3 {
            let mut input = vec![b'x'; len];
            assert_eq!(count1(b'a', &input), 0, "length {len}");

            for at in 0..len {
                input[at] = b'a';
                assert_eq!(count1(b'a', &input), 1, "length {len}, offset {at}");
                input[at] = b'x';
            }

            input.fill(b'a');
            assert_eq!(count1(b'a', &input), len, "dense length {len}");
        }
    }

    #[test]
    fn count_scalar_does_not_borrow_across_adjacent_xor_one_bytes() {
        let input = [0x05, 0x58, b'\n', b'\n' ^ 1, 0x02, 0xe8, 0x2f, 0x16];
        assert_eq!(super::count1_scalar(b'\n', &input), 1);
        assert_eq!(count1(b'\n', &input), 1);
        assert_eq!(super::count3_scalar(b',', b'"', b'\n', &input), 1);
        assert_eq!(super::count3(b',', b'"', b'\n', &input), 1);
    }

    #[test]
    fn find2_find3_and_find4_match_naive() {
        let mut rng = Rng(0x1234_5678_9ABC_DEF0);
        let alphabet = b"abcde";
        for &len in INTERESTING_LENGTHS {
            for _ in 0..if cfg!(miri) { 2 } else { 64 } {
                let input: Vec<u8> = (0..len).map(|_| rng.byte_from(alphabet)).collect();
                let naive2 = input.iter().position(|&b| b == b'a' || b == b'c');
                assert_eq!(find2(b'a', b'c', &input), naive2, "find2 len {len}");
                assert_eq!(find2_near(b'a', b'c', &input), naive2, "find2_near len {len}");
                let naive3 = input.iter().position(|&b| b == b'a' || b == b'c' || b == b'e');
                assert_eq!(find3(b'a', b'c', b'e', &input), naive3, "find3 len {len}");
                assert_eq!(find3_near(b'a', b'c', b'e', &input), naive3, "find3_near len {len}");
                let naive4 = input.iter().position(|&b| b == b'a' || b == b'c' || b == b'd' || b == b'e');
                assert_eq!(find4(b'a', b'c', b'd', b'e', &input), naive4, "find4 len {len}");
                assert_eq!(find4_near(b'a', b'c', b'd', b'e', &input), naive4, "find4_near len {len}");
            }
        }
    }

    /// Runs every byte-set search over `input` with the needle set `b"abcd"`
    /// and checks each against a byte-at-a-time oracle.
    fn assert_byte_set_searches_match_naive(input: &[u8], context: &dyn core::fmt::Debug) {
        let mut naive = [None; 4];
        for (at, &byte) in input.iter().enumerate().rev() {
            if let Some(slot) = b"abcd".iter().position(|&needle| needle == byte) {
                naive[slot..].fill(Some(at));
            }
        }
        let [one, two, three, four] = naive;
        assert_eq!(find1(b'a', input), one, "find1 {context:?}");
        assert_eq!(find1_near(b'a', input), one, "find1_near {context:?}");
        assert_eq!(find2(b'a', b'b', input), two, "find2 {context:?}");
        assert_eq!(find2_near(b'a', b'b', input), two, "find2_near {context:?}");
        assert_eq!(find3(b'a', b'b', b'c', input), three, "find3 {context:?}");
        assert_eq!(find3_near(b'a', b'b', b'c', input), three, "find3_near {context:?}");
        assert_eq!(find4(b'a', b'b', b'c', b'd', input), four, "find4 {context:?}");
        assert_eq!(find4_near(b'a', b'b', b'c', b'd', input), four, "find4_near {context:?}");
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if super::avx2_available() {
            // SAFETY: Runtime detection proved AVX2 support.
            let direct = unsafe { super::find_avx2::<4>(input, b'a', b'b', b'c', b'd') };
            assert_eq!(direct, four, "find_avx2 {context:?}");
        }
    }

    /// Lengths past the `_near` probe plus three vector widths, so the probe,
    /// whole blocks and the overlapping final block are all reached.
    const BYTE_SET_MAX_LEN: usize = NEAR_PROBE_BYTES + 3 * 32 + 1;

    fn retain_scan_boundary(value: usize, maximum: usize) -> bool {
        !cfg!(miri)
            || [
                0,
                1,
                2,
                3,
                7,
                8,
                9,
                15,
                16,
                17,
                31,
                32,
                33,
                63,
                64,
                65,
                127,
                128,
                129,
                511,
                512,
                513,
                2047,
                2048,
                2049,
                NEAR_PROBE_BYTES.saturating_sub(1),
                NEAR_PROBE_BYTES,
                NEAR_PROBE_BYTES + 1,
                maximum.saturating_sub(1),
                maximum,
            ]
            .contains(&value)
    }

    #[test]
    fn byte_set_searches_find_one_hit_at_every_position_length_and_alignment() {
        let mut buffer = [b'x'; BYTE_SET_MAX_LEN + 32];
        for start in (0..32).filter(|start| !cfg!(miri) || [0, 1, 15, 16, 31].contains(start)) {
            for len in (0..=BYTE_SET_MAX_LEN).filter(|len| retain_scan_boundary(*len, BYTE_SET_MAX_LEN)) {
                let input = &mut buffer[start..start + len];
                assert_byte_set_searches_match_naive(input, &(start, len, "absent"));
                for hit in (0..len).filter(|hit| retain_scan_boundary(*hit, len.saturating_sub(1))) {
                    let needle = b"abcd"[hit % 4];
                    input[hit] = needle;
                    assert_byte_set_searches_match_naive(input, &(start, len, hit));
                    let last = len - 1;
                    input[last] = b'a';
                    assert_byte_set_searches_match_naive(input, &(start, len, hit, "decoy"));
                    input[last] = b'x';
                    input[hit] = b'x';
                }
            }
        }
    }

    #[test]
    fn byte_set_searches_match_naive_over_random_sparse_inputs() {
        let mut rng = Rng(0x0DDB_A11C_AFE5_EED5);
        let mut buffer = [0; BYTE_SET_MAX_LEN + 32];
        for _ in 0..if cfg!(miri) { 128 } else { 4096 } {
            let start = usize::try_from(rng.next_u64() % 32).expect("below 32 fits usize");
            let len = usize::try_from(rng.next_u64() % (BYTE_SET_MAX_LEN as u64 + 1)).expect("a bounded length fits usize");
            for byte in &mut buffer {
                // Roughly one byte in 64 is a needle, so most inputs reach the
                // vector blocks and some reach the final block before a hit.
                *byte = if rng.next_u64().is_multiple_of(64) {
                    rng.byte_from(b"abcd")
                } else {
                    rng.byte_from(b"efghxyz,\"\n\r\x00\xff")
                };
            }
            let input = &buffer[start..start + len];
            assert_byte_set_searches_match_naive(input, &input);
        }
    }

    #[test]
    fn find_literal_matches_naive() {
        let mut rng = Rng(0xDEAD_BEEF_CAFE_F00D);
        let alphabet = b"ab";
        for &len in INTERESTING_LENGTHS {
            for _ in 0..if cfg!(miri) { 2 } else { 64 } {
                let input: Vec<u8> = (0..len).map(|_| rng.byte_from(alphabet)).collect();
                for needle in [b"".as_slice(), b"a", b"b", b"ab", b"ba", b"aa", b"abab", b"abba", b"aaaa"] {
                    assert_eq!(
                        find_literal(needle, &input),
                        naive_find_literal(needle, &input),
                        "needle {needle:?} len {len} input {input:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn find_literal_matches_naive_for_generated_shapes_and_offsets() {
        let mut rng = Rng(0xA076_1D64_78BD_642F);
        let alphabet = b"abcd";
        for haystack_len in 0..=160 {
            for needle_len in 0..=haystack_len.min(24) + 1 {
                let input: Vec<u8> = (0..haystack_len).map(|_| rng.byte_from(alphabet)).collect();
                let needle: Vec<u8> = (0..needle_len).map(|_| rng.byte_from(alphabet)).collect();
                let expected = naive_find_literal(&needle, &input);
                assert_eq!(find_literal(&needle, &input), expected, "needle {needle:?}, input {input:?}");
                assert_eq!(
                    Literal::new(needle.as_slice()).find(&input),
                    expected,
                    "prepared needle {needle:?}, input {input:?}"
                );
            }
        }

        for needle in [b"ababaca".as_slice(), b"aaabaaaaab", b"abcabdabca", b"baaaaaaaab", b"cabcaabcab"] {
            for match_at in [0usize, 1, 7, 31, 32, 63, 96] {
                let mut input = vec![b'x'; match_at + needle.len() + 17];
                input[match_at..match_at + needle.len()].copy_from_slice(needle);
                assert_eq!(find_literal(needle, &input), Some(match_at));
            }
        }
    }

    /// Needles on both sides of the two-way threshold, placed at every position
    /// of every input length up to past three vector widths, at every
    /// alignment, among copies of their final byte that the rest of the needle
    /// rejects.
    #[test]
    fn find_literal_finds_needles_at_every_position_length_and_alignment() {
        let mut buffer = [b'x'; BYTE_SET_MAX_LEN + 32];
        for needle_len in [2, 3, 7, 8, 9, 12] {
            let needle = &b"abcdefghijkl"[..needle_len];
            let literal = Literal::new(needle);
            let last = needle[needle_len - 1];
            let decoy = |at: usize| if at.is_multiple_of(3) { last } else { b'x' };
            for start in (0..32).filter(|start| !cfg!(miri) || [0, 1, 15, 16, 31].contains(start)) {
                for len in (0..=BYTE_SET_MAX_LEN).filter(|len| retain_scan_boundary(*len, BYTE_SET_MAX_LEN)) {
                    let input = &mut buffer[start..start + len];
                    for (at, byte) in input.iter_mut().enumerate() {
                        *byte = decoy(at);
                    }
                    assert_eq!(find_literal(needle, input), None, "{needle:?} {start} {len}");
                    assert_eq!(literal.find(input), None, "{needle:?} {start} {len}");
                    let candidate_count = (len + 1).saturating_sub(needle_len);
                    for hit in (0..candidate_count).filter(|hit| retain_scan_boundary(*hit, candidate_count.saturating_sub(1))) {
                        input[hit..hit + needle_len].copy_from_slice(needle);
                        let context = (needle, start, len, hit);
                        assert_eq!(find_literal(needle, input), Some(hit), "{context:?}");
                        assert_eq!(literal.find(input), Some(hit), "{context:?}");
                        for (at, byte) in input.iter_mut().enumerate().skip(hit).take(needle_len) {
                            *byte = decoy(at);
                        }
                    }
                }
            }
        }
    }

    /// The short search at every anchor offset, not only the one the rank
    /// picks, against the naive oracle for every needle and haystack over a
    /// small alphabet.
    #[test]
    fn find_short_matches_naive_at_every_anchor() {
        for needle_len in 2..TWO_WAY_MIN_NEEDLE_BYTES.min(5) {
            for needle in all_strings(b"ab", needle_len) {
                let max_haystack_len = if cfg!(miri) { needle_len + 1 } else { 9 };
                for haystack_len in needle_len..=max_haystack_len {
                    for haystack in all_strings(b"ab", haystack_len) {
                        let expected = naive_find_literal(&needle, &haystack);
                        for anchor in 0..needle_len {
                            assert_eq!(
                                super::find_short(&needle, anchor, &haystack),
                                expected,
                                "needle {needle:?} anchor {anchor} haystack {haystack:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// Every byte string of a given length over `alphabet`, generated in
    /// lexicographic order. Small enough lengths make this genuinely
    /// exhaustive rather than sampled, covering every short periodic shape
    /// and possible match offset.
    fn all_strings(alphabet: &[u8], len: usize) -> Vec<Vec<u8>> {
        let mut all = vec![Vec::new()];
        for _ in 0..len {
            let mut next = Vec::with_capacity(all.len() * alphabet.len());
            for prefix in &all {
                for &byte in alphabet {
                    let mut s = prefix.clone();
                    s.push(byte);
                    next.push(s);
                }
            }
            all = next;
        }
        all
    }

    /// Exhaustively checks `find_literal` against the naive oracle for every
    /// needle of up to 6 bytes over `{a, b}` against every haystack of up to
    /// 10 bytes over `{a, b}`, and every needle of up to 4 bytes over
    /// `{a, b, c}` against every haystack of up to 7 bytes over `{a, b, c}`.
    /// These needles are all shorter than `TWO_WAY_MIN_NEEDLE_BYTES`, so this
    /// covers the empty, one-byte, and short-needle paths only. The two-way
    /// path is covered by
    /// `find_literal_matches_naive_exhaustively_for_two_way_needles`.
    #[test]
    fn find_literal_matches_naive_exhaustively_for_small_inputs() {
        let populations = if cfg!(miri) {
            [(b"ab".as_slice(), 6, 4), (b"abc".as_slice(), 4, 3)]
        } else {
            [(b"ab".as_slice(), 10, 6), (b"abc".as_slice(), 7, 4)]
        };
        for (alphabet, max_haystack_len, max_needle_len) in populations {
            let haystacks_by_len: Vec<Vec<Vec<u8>>> = (0..=max_haystack_len).map(|len| all_strings(alphabet, len)).collect();
            let needles_by_len: Vec<Vec<Vec<u8>>> = (0..=max_needle_len).map(|len| all_strings(alphabet, len)).collect();
            for needles in &needles_by_len {
                for needle in needles {
                    for haystacks in &haystacks_by_len {
                        for haystack in haystacks {
                            assert_eq!(
                                find_literal(needle, haystack),
                                naive_find_literal(needle, haystack),
                                "needle {needle:?} haystack {haystack:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// Exhaustively checks `find_literal` and `Literal::find` against the
    /// naive oracle for every needle of `TWO_WAY_MIN_NEEDLE_BYTES` bytes over
    /// `{a, b}` against every haystack over `{a, b}` that is up to four bytes
    /// longer. Every such needle takes the two-way path, and this covers every
    /// critical factorization a two-symbol needle of that length can have.
    /// Longer needles and haystacks are sampled by the tests below instead,
    /// because enumerating them is too slow for an unoptimized test build.
    #[test]
    fn find_literal_matches_naive_exhaustively_for_two_way_needles() {
        let needle_len = TWO_WAY_MIN_NEEDLE_BYTES;
        let extra_bytes = if cfg!(miri) { 1 } else { 4 };
        let haystacks: Vec<Vec<u8>> = (needle_len..=needle_len + extra_bytes)
            .flat_map(|len| all_strings(b"ab", len))
            .collect();
        for (index, needle) in all_strings(b"ab", needle_len).into_iter().enumerate() {
            if cfg!(miri) && ![0, 1, 17, 85, 136, 170, 254, 255].contains(&index) {
                continue;
            }
            let prepared = Literal::new(needle.as_slice());
            for haystack in &haystacks {
                let expected = naive_find_literal(&needle, haystack);
                assert_eq!(find_literal(&needle, haystack), expected, "needle {needle:?} haystack {haystack:?}");
                assert_eq!(
                    prepared.find(haystack),
                    expected,
                    "prepared needle {needle:?} haystack {haystack:?}"
                );
            }
        }
    }

    /// Two-way needles whose match is lost if `maximal_suffix` treats an equal
    /// byte as smaller in either comparison order, which moves the critical
    /// position.
    #[test]
    fn find_literal_finds_needles_that_need_a_strict_maximal_suffix_order() {
        let cases: [(&[u8], &[u8], usize); 2] = [(b"aabaaaaa", b"bbbabbbaaabaaaaa", 8), (b"aaabaaab", b"aababaaabaaabababbaabb", 5)];
        for (needle, haystack, expected) in cases {
            assert_eq!(naive_find_literal(needle, haystack), Some(expected));
            assert_eq!(
                find_literal(needle, haystack),
                Some(expected),
                "needle {needle:?} haystack {haystack:?}"
            );
            assert_eq!(
                Literal::new(needle).find(haystack),
                Some(expected),
                "prepared needle {needle:?} haystack {haystack:?}"
            );
        }
    }

    /// Needles chosen to force every combination of short/long period and
    /// critical-position split against long, highly repetitive haystacks —
    /// the shapes that made the old `needle[0]`-anchored scan quadratic,
    /// because almost every candidate position matched almost the whole
    /// needle before finally failing.
    #[test]
    fn find_literal_matches_naive_for_periodic_needles_over_repetition() {
        let needles: [&[u8]; 10] = [
            b"aab",
            b"aba",
            b"abab",
            b"ababab",
            b"aabaa",
            b"aaaab",
            b"aaaaa",
            b"abcabc",
            b"abcabcabc",
            b"aaaaaaaaab", // classic naive-worst-case shape: long run, rare tail byte
        ];
        for &len in INTERESTING_LENGTHS {
            for repeat_unit in [b"a".as_slice(), b"ab", b"aab", b"abc"] {
                let haystack: Vec<u8> = repeat_unit.iter().copied().cycle().take(len).collect();
                for &needle in &needles {
                    let expected = naive_find_literal(needle, &haystack);
                    assert_eq!(
                        find_literal(needle, &haystack),
                        expected,
                        "needle {needle:?} unit {repeat_unit:?} len {len}"
                    );
                    assert_eq!(
                        Literal::new(needle).find(&haystack),
                        expected,
                        "prepared needle {needle:?} unit {repeat_unit:?} len {len}"
                    );
                }
            }
        }
    }

    /// Two-way needles that repeat a short unit, sometimes with one byte
    /// changed, against random haystacks over a slightly larger alphabet: the
    /// shapes where a shift by the period carries a partial match forward and
    /// a later skip to the next anchor byte must discard it.
    #[test]
    fn find_literal_matches_naive_for_near_periodic_needles() {
        let mut rng = Rng(0x0123_4567_89AB_CDEF);
        let mut random_below = |bound: usize| usize::try_from(rng.next_u64() % bound as u64).expect("a bounded value fits usize");
        let mut bytes = Rng(0xFEDC_BA98_7654_3210);
        for _ in 0..if cfg!(miri) { 256 } else { 20_000 } {
            let unit_len = 1 + random_below(4);
            let needle_len = TWO_WAY_MIN_NEEDLE_BYTES + random_below(8);
            let haystack_len = needle_len + random_below(24);
            let unit: Vec<u8> = (0..unit_len).map(|_| bytes.byte_from(b"ab")).collect();
            let mut needle: Vec<u8> = unit.iter().copied().cycle().take(needle_len).collect();
            if random_below(2) == 0 {
                needle[random_below(needle_len)] = bytes.byte_from(b"abc");
            }
            let haystack: Vec<u8> = (0..haystack_len).map(|_| bytes.byte_from(b"abc")).collect();
            let expected = naive_find_literal(&needle, &haystack);
            assert_eq!(
                find_literal(&needle, &haystack),
                expected,
                "needle {needle:?} haystack {haystack:?}"
            );
            assert_eq!(
                Literal::new(needle.as_slice()).find(&haystack),
                expected,
                "prepared needle {needle:?} haystack {haystack:?}"
            );
        }
    }

    /// High byte values (including negatives if ever reinterpreted as `i8`)
    /// exercise the same signed/unsigned pitfalls the SIMD scan's
    /// `cast_signed` conversions already guard against, this time through
    /// the two-way engine's anchor and comparison paths.
    #[test]
    fn find_literal_matches_naive_for_non_ascii_bytes() {
        let mut rng = Rng(0x1357_9BDF_2468_ACE0);
        let alphabet: &[u8] = &[0x00, 0x7F, 0x80, 0xC3, 0xFF];
        for &len in INTERESTING_LENGTHS {
            for _ in 0..if cfg!(miri) { 2 } else { 32 } {
                let input: Vec<u8> = (0..len).map(|_| rng.byte_from(alphabet)).collect();
                for needle_len in 0..=5 {
                    let needle: Vec<u8> = (0..needle_len).map(|_| rng.byte_from(alphabet)).collect();
                    assert_eq!(
                        find_literal(&needle, &input),
                        naive_find_literal(&needle, &input),
                        "needle {needle:?} len {len} input {input:?}"
                    );
                }
            }
        }
    }

    /// The construction that made the old anchor-on-`needle[0]` scan
    /// quadratic (a common leading byte, a rare trailing byte, run lengths
    /// far past any small-input special case) must still resolve quickly at
    /// a scale where a quadratic algorithm would not finish in any
    /// reasonable test budget. This doesn't assert a time bound (that's
    /// what `benches/literal_search.rs`'s permanent benchmark is for) — it
    /// just pins down the actual answers at a size where "doesn't finish"
    /// would itself be the failure.
    #[test]
    fn find_literal_stays_fast_on_adversarial_repetition() {
        let length = if cfg!(miri) { 4096 } else { 1_000_000 };
        let haystack_absent = vec![b'a'; length];
        let needle = [b"a".repeat(49), b"z".to_vec()].concat();
        assert_eq!(find_literal(&needle, &haystack_absent), None);

        let mut haystack_present = vec![b'a'; length];
        let match_at = haystack_present.len() - needle.len();
        haystack_present[match_at..].copy_from_slice(&needle);
        assert_eq!(find_literal(&needle, &haystack_present), Some(match_at));

        // A single early, otherwise-invisible match embedded well before the
        // tail must still be the one reported (leftmost match, not just "a
        // match exists").
        let early = if cfg!(miri) { 121 } else { 12345 };
        let late = length - 1000;
        let mut haystack_early = vec![b'a'; length];
        haystack_early[early..early + needle.len()].copy_from_slice(&needle);
        haystack_early[late..late + needle.len()].copy_from_slice(&needle);
        assert_eq!(find_literal(&needle, &haystack_early), Some(early));
    }

    /// `rfind1` searches backwards in widening windows, so a needle further
    /// back than the initial window must still be found, and an input with no
    /// needle at all must widen all the way to the front before giving up.
    #[test]
    fn rfind1_widens_its_window_past_the_first_pass() {
        // Past 128 bytes (one widening), past 512 (two), and past 2048 (three).
        for distance in [200usize, 700, 3000] {
            let mut input = vec![b'.'; distance];
            input[0] = b'x';
            assert_eq!(rfind1(b'x', &input), Some(0), "a needle {distance} bytes back must be found");
            assert_eq!(
                rfind1(b'y', &input),
                None,
                "widening must terminate at the front of a {distance}-byte input"
            );
        }
    }

    /// `rfind1` widens its scan window from 128 bytes by factors of four, and
    /// each widening scans only the newly exposed prefix. A byte dropped at one
    /// of those seams would be invisible to any input shorter than the initial
    /// window, so this walks a single needle across every offset of inputs that
    /// span one, two, and three widenings, plus the exact clamp to `0`.
    #[test]
    fn rfind1_finds_a_needle_at_every_offset_across_widenings() {
        for len in [129usize, 512, 513, 640, 1400, 2049] {
            for at in (0..len).filter(|at| retain_scan_boundary(*at, len - 1)) {
                let mut input = vec![b'.'; len];
                input[at] = b'x';
                assert_eq!(rfind1(b'x', &input), Some(at), "needle at offset {at} of {len} must not be skipped");
            }
        }
    }

    /// The same widening path, checked against the naive scan on inputs dense
    /// with matches, so the *last* occurrence is what comes back rather than
    /// merely some occurrence.
    #[test]
    fn rfind1_matches_naive_past_the_initial_window() {
        let mut rng = Rng(0x2545_F491_4F6C_DD1D);
        let alphabet = b"abc";
        for len in [129usize, 512, 513, 640, 1400, 2049] {
            for _ in 0..if cfg!(miri) { 2 } else { 16 } {
                let input: Vec<u8> = (0..len).map(|_| rng.byte_from(alphabet)).collect();
                for needle in *b"abz" {
                    assert_eq!(
                        rfind1(needle, &input),
                        input.iter().rposition(|&byte| byte == needle),
                        "rfind1 needle {needle} len {len}"
                    );
                }
            }
        }
    }

    #[test]
    fn rfind1_matches_naive() {
        let mut rng = Rng(0x0F0F_0F0F_1111_2222);
        let alphabet = b"abc";
        for &len in INTERESTING_LENGTHS {
            for _ in 0..if cfg!(miri) { 2 } else { 64 } {
                let input: Vec<u8> = (0..len).map(|_| rng.byte_from(alphabet)).collect();
                for needle in *b"abz" {
                    assert_eq!(
                        rfind1(needle, &input),
                        input.iter().rposition(|&byte| byte == needle),
                        "rfind1 needle {needle} len {len} input {input:?}"
                    );
                }
            }
        }
    }

    fn structural_offsets(input: &[u8], first: u8, second: u8, third: u8) -> Vec<usize> {
        let mut offsets = Vec::new();
        for mut block in StructuralBlocks::new(input, first, second, third) {
            while let Some(offset) = block.next_offset() {
                offsets.push(offset);
            }
        }
        offsets
    }

    #[test]
    fn finds_bytes_at_every_block_boundary() {
        for len in 0..=96 {
            let mut input = vec![b'x'; len];
            assert_eq!(find1(b'a', &input), None);
            assert_eq!(find2(b'a', b'b', &input), None);
            assert_eq!(find3_near(b'a', b'b', b'c', &input), None);

            for at in 0..len {
                input[at] = b'a';
                assert_eq!(find1(b'a', &input), Some(at));
                assert_eq!(find2(b'b', b'a', &input), Some(at));
                assert_eq!(find3_near(b'b', b'c', b'a', &input), Some(at));
                input[at] = b'x';
            }
        }
    }

    #[test]
    fn structural_blocks_match_scalar_search() {
        for len in 0usize..=128 {
            let input: Vec<_> = (0..len)
                .map(|index| u8::try_from((index * 37 + len * 11) % 251).expect("value is reduced modulo 251"))
                .collect();
            let expected: Vec<_> = input
                .iter()
                .enumerate()
                .filter_map(|(index, &byte)| (byte == 3 || byte == 71 || byte == 199).then_some(index))
                .collect();
            assert_eq!(structural_offsets(&input, 3, 71, 199), expected);
        }
    }

    #[test]
    fn structural_blocks_find_every_position_and_tail_length() {
        for len in 0usize..=96 {
            let mut input = vec![b'x'; len];
            assert_eq!(structural_offsets(&input, b',', b'"', b'\n'), [] as [usize; 0]);

            for at in 0..len {
                for needle in *b",\"\n" {
                    input[at] = needle;
                    assert_eq!(
                        structural_offsets(&input, b',', b'"', b'\n'),
                        [at],
                        "length {len}, offset {at}, needle {needle}"
                    );
                    input[at] = b'x';
                }
            }
        }
    }

    #[test]
    fn structural_blocks_preserve_dense_offsets() {
        for len in 0usize..=96 {
            let input: Vec<_> = (0..len).map(|index| b",\"\n"[index % 3]).collect();
            assert_eq!(structural_offsets(&input, b',', b'"', b'\n'), (0..len).collect::<Vec<_>>());
        }
    }

    #[test]
    fn structural_search_resume_and_next_match() {
        let input = b"0,2,4,6,8,10,12,14,16,18,20,22,24,26,28,30,32,34,36,38,40,42,44,46,48,50";
        let mut search = StructuralBlocks::new(input, b',', b'"', b'\n');
        let mut first_block = search.next().expect("the structural input contains commas in its first block");

        let mut matches = Vec::new();
        while let Some(m) = first_block.next_match() {
            matches.push(m);
        }
        assert_ne!(matches, [] as [(usize, u8); 0]);
        assert_eq!(first_block.next_match(), None);

        let mut resumed = StructuralBlocks::resume(input, b',', b'"', b'\n', 5);
        let mut resumed_block = resumed
            .next()
            .expect("the resumed structural scan has comma matches after offset 5");
        let (first_offset, byte) = resumed_block
            .next_match()
            .expect("the resumed block contains a comma after offset 5");
        assert!(first_offset >= 5);
        assert_eq!(byte, b',');

        let mut adjacent = StructuralBlock {
            input: b",\"",
            start: 0,
            mask: 0b11,
        };
        assert_eq!(adjacent.next_match(), Some((0, b',')));
        assert_eq!(adjacent.next_match(), Some((1, b'"')));
        assert_eq!(adjacent.next_match(), None);
    }

    #[test]
    fn structural_resume_and_mask_progress_are_exact() {
        let mut input = [b'x'; STRUCTURAL_BLOCK_BYTES * 2 + 1];
        for offset in [0usize, 7, 31, 32, 47, 63, 64] {
            input[offset] = b',';
        }

        let mut search = StructuralBlocks::new(&input, b',', b'"', b'\n');
        let mut first = search.next().expect("first block has matches");
        assert_eq!(first.matches(), 3);
        assert_eq!(
            [first.next_offset(), first.next_offset(), first.next_offset()],
            [Some(0), Some(7), Some(31)]
        );
        assert_eq!(first.next_offset(), None);

        let mut resumed = StructuralBlocks::resume(&input, b',', b'"', b'\n', 31);
        assert_eq!(resumed.next_block, 0);
        assert_eq!(resumed.skip_below, 31);
        let mut block = resumed.next().expect("resumed block retains offset 31");
        assert_eq!(block.next_match(), Some((31, b',')));
        assert_eq!(block.next_match(), None);

        let second = resumed.next().expect("second whole block has matches");
        assert_eq!(second.matches(), 3);

        let mut tail = resumed.next().expect("one-byte tail has a match");
        assert_eq!(tail.next_offset(), Some(STRUCTURAL_BLOCK_BYTES * 2));
        assert_eq!(tail.next_offset(), None);
        assert!(resumed.next().is_none());

        let mut empty = StructuralBlock {
            input: &input,
            start: 0,
            mask: 0,
        };
        assert_eq!(empty.next_offset(), None);
        assert_eq!(empty.next_match(), None);

        let no_matches = [b'x'; STRUCTURAL_BLOCK_BYTES * 2 + 1];
        assert!(StructuralBlocks::new(&no_matches, b',', b'"', b'\n').next().is_none());

        let mut boundary = [b'x'; STRUCTURAL_BLOCK_BYTES];
        boundary[30] = b',';
        boundary[31] = b',';
        let mut resumed = StructuralBlocks::resume(&boundary, b',', b'"', b'\n', 31);
        let mut block = resumed.next().expect("offset 31 remains");
        assert_eq!(block.next_offset(), Some(31));
        assert_eq!(block.next_offset(), None);
    }
}
