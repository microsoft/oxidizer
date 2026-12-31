// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::boxed::Box;
#[cfg(target_arch = "x86")]
use core::arch::x86::{
    __m256i, _mm256_and_si256, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8, _mm256_or_si256, _mm256_set1_epi8,
    _mm256_setzero_si256, _mm256_testz_si256,
};
#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::{
    __m128i, __m256i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128, _mm_set1_epi8, _mm_setzero_si128, _mm_xor_si128,
    _mm256_and_si256, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8, _mm256_or_si256, _mm256_set1_epi8, _mm256_setzero_si256,
    _mm256_testz_si256,
};
#[cfg(test)]
use core::cell::Cell;
use core::fmt::{self, Debug, Formatter};
use core::slice;

#[cfg(target_arch = "x86_64")]
use super::byte_search::SSE2_BLOCK_BYTES;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use super::byte_search::{AVX2_BLOCK_BYTES, X86_FEAT_AVX2, X86_FEAT_POPCNT, avx2_available, x86_has_all};
use super::byte_search::{SkipSpanSummary, find1, scan_skip_span};

#[cfg(test)]
std::thread_local! {
    pub(super) static LITERAL_WORK: Cell<(usize, usize)> = const {
        Cell::new((0, 0))
    };
    pub(super) static TWO_WAY_COMPARISONS: Cell<usize> = const {
        Cell::new(0)
    };
    pub(super) static SUFFIX_COMPARISONS: Cell<usize> = const {
        Cell::new(0)
    };
}

#[cfg(test)]
fn record_literal_verification() {
    LITERAL_WORK.with(|work| {
        let (verifications, factorizations) = work.get();
        work.set((verifications + 1, factorizations));
    });
}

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
pub(super) const TWO_WAY_MIN_NEEDLE_BYTES: usize = {
    #[cfg(feature = "benchmarking")]
    {
        crate::tuning::threshold(option_env!("COSEVA_TUNE_TWO_WAY_MIN_NEEDLE_BYTES"), 8, 2, 64, 1)
    }
    #[cfg(not(feature = "benchmarking"))]
    {
        8
    }
};

/// Find the first occurrence of a multi-byte literal.
///
/// An empty needle matches at offset zero; a one-byte needle uses [`find1`].
/// A shorter needle (fewer than `TWO_WAY_MIN_NEEDLE_BYTES` bytes) selects an
/// anchor byte with `rare_byte_offset` — the final byte unless another byte
/// ranks at least `RANK_MARGIN` rarer — scans candidates with [`find1`], and
/// compares the full needle at each candidate. A longer needle also anchors
/// with `rare_byte_offset`, checks the first anchor hit directly, and
/// lazily builds a worst-case-linear two-way matcher only if that first
/// candidate misses and another candidate fits. [`Literal`] performs the
/// anchor selection and two-way factorization up front once when built, so
/// repeated searches reuse that setup across raw-input pushdown and decoded
/// field checks.
#[inline]
#[must_use]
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
pub(super) const BYTE_RANK: [u8; 256] = [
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
pub(super) fn rare_byte_offset(needle: &[u8]) -> usize {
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

/// Finds a needle shorter than `TWO_WAY_MIN_NEEDLE_BYTES` by scanning for its
/// byte at `anchor` and comparing the whole needle at each candidate.
///
/// Each candidate costs at most `needle.len()` byte comparisons (bounded by
/// `TWO_WAY_MIN_NEEDLE_BYTES - 1`) and advances the search by at least one
/// byte, so the work stays linear in the input.
#[inline(always)]
#[expect(clippy::inline_always, reason = "inlining avoids nested call overhead on short literal searches")]
#[cfg_attr(
    all(target_arch = "x86_64", target_feature = "sse2"),
    expect(clippy::cast_ptr_alignment, reason = "SSE2 unaligned loads accept arbitrary byte pointers")
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
pub(super) fn find_short(needle: &[u8], anchor: usize, input: &[u8]) -> Option<usize> {
    debug_assert!(
        (2..TWO_WAY_MIN_NEEDLE_BYTES).contains(&needle.len()),
        "a short needle must have 2..TWO_WAY_MIN_NEEDLE_BYTES ({TWO_WAY_MIN_NEEDLE_BYTES}) bytes, got {}",
        needle.len()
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
                    if short_bytes_eq(slice::from_raw_parts(ptr.add(start), nlen), needle) {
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
                    if short_bytes_eq(slice::from_raw_parts(ptr.add(start), nlen), needle) {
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
            if *cand_ptr.add(i) == target && short_bytes_eq(slice::from_raw_parts(ptr.add(i), nlen), needle) {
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
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
pub(super) unsafe fn find_short_avx2_pair(needle: &[u8], anchor: usize, input: &[u8], mut pos: usize) -> Option<usize> {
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
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
#[expect(
    clippy::too_many_lines,
    reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
)]
pub(super) fn find_short_avx2(needle: &[u8], anchor: usize, input: &[u8]) -> Option<usize> {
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
                if short_bytes_eq(slice::from_raw_parts(ptr.add(start), nlen), needle) {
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
                        if short_bytes_eq(slice::from_raw_parts(ptr.add(start), nlen), needle) {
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
                        if short_bytes_eq(slice::from_raw_parts(ptr.add(start), nlen), needle) {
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
                        if short_bytes_eq(slice::from_raw_parts(ptr.add(start), nlen), needle) {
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
                        if short_bytes_eq(slice::from_raw_parts(ptr.add(start), nlen), needle) {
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
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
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
#[cfg_attr(
    all(target_arch = "x86_64", target_feature = "sse2"),
    expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )
)]
pub(super) fn bytes_eq_long(left: &[u8], right: &[u8]) -> bool {
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    {
        let len = left.len();
        if len <= 16 {
            return left == right;
        }
        if len <= 32 {
            let left = left.as_ptr();
            let right = right.as_ptr();
            // SAFETY: `16 < len <= 32` and SSE2 is guaranteed on x86_64.
            unsafe {
                let a0 = _mm_loadu_si128(left.cast::<__m128i>());
                let b0 = _mm_loadu_si128(right.cast::<__m128i>());
                let a1 = _mm_loadu_si128(left.add(len - 16).cast::<__m128i>());
                let b1 = _mm_loadu_si128(right.add(len - 16).cast::<__m128i>());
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
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
pub(super) fn short_bytes_eq(left: &[u8], right: &[u8]) -> bool {
    #[cfg(test)]
    record_literal_verification();
    debug_assert_eq!(
        left.len(),
        right.len(),
        "short_bytes_eq requires equal-length candidate and needle windows"
    );
    let len = right.len();
    let left = left.as_ptr();
    let right = right.as_ptr();
    // SAFETY: `left.len() == right.len() == len`; all unaligned reads stay within `0..len`.
    unsafe {
        if len >= 4 {
            if
            // #[gamma::skip(cond.always_false, literal.int_decrement, literal.int_to_one, literal.int_to_zero, tag = "equivalent", reason = "the outer guard excludes lengths below four; omitting its four-byte shortcut compares the same word twice with identical equality, verification count, and allocation")]
            len == 4 {
                return left.cast::<u32>().read_unaligned() == right.cast::<u32>().read_unaligned();
            }
            if
            // #[gamma::skip(cond.always_false, relational.le_to_lt, literal.int_decrement, literal.int_to_one, literal.int_to_zero, tag = "equivalent", reason = "the bounded scalar fallback compares every byte; excluded lengths retain identical equality, verification count, and allocation")]
            len <= 8 {
                return left.cast::<u32>().read_unaligned() == right.cast::<u32>().read_unaligned()
                    && left.add(len - 4).cast::<u32>().read_unaligned() == right.add(len - 4).cast::<u32>().read_unaligned();
            }
        } else if len >= 2 {
            return left.cast::<u16>().read_unaligned() == right.cast::<u16>().read_unaligned()
                && *left.add(len - 1) == *right.add(len - 1);
        } else {
            return len == 0 || *left == *right;
        }
    }
    let mut index = 0;
    while index < len {
        // SAFETY: `index < len`.
        if unsafe { *left.add(index) != *right.add(index) } {
            return false;
        }
        // #[gamma::skip(literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        index += 1;
    }
    true
}

/// Crochemore-Perrin Two-Way factorization of a needle of at least two bytes.
///
/// The critical factorization splits `needle` at `crit_pos` into left half
/// `u = needle[..crit_pos]` and right half `v = needle[crit_pos..]` by taking
/// the larger maximal suffix under the normal and reversed byte orders. By the
/// critical factorization theorem, the local period at `crit_pos` equals the
/// global period of `needle`, so:
/// - a mismatch at index `i >= crit_pos` in the right half safely shifts `base`
///   by `i - crit_pos + 1` (and clears `memory`),
/// - when `v` matches and the left half mismatches (or `short_period` holds),
///   shifting by `period` never skips a valid match.
///
/// When `short_period` is true (`u` is a suffix of `needle[..crit_period + crit_pos]`),
/// a shift by `period` preserves a verified prefix of length `needle.len() - period`,
/// recorded in `memory` so the next iteration does not re-compare those bytes;
/// any larger jump (right-half mismatch or anchor skip via `find1`) invalidates
/// that overlap and resets `memory` to `0`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct TwoWay {
    crit_pos: usize,
    period: usize,
    anchor: usize,
    short_period: bool,
}

impl TwoWay {
    pub(super) fn with_anchor(needle: &[u8], anchor: usize) -> Self {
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
    pub(super) fn find(self, needle: &[u8], input: &[u8]) -> Option<usize> {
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
pub(super) enum LiteralSearchPlan {
    Single,
    Word2,
    Word4,
    Word8,
    Scalar,
    Wide,
}

/// Candidate-start count where `Literal::find` switches from inline word/scalar
/// loops to the wide SIMD/Two-Way path.
///
/// Counts candidate start offsets (`input.len() - needle_len + 1`), not needle
/// bytes. Below 16 candidates there is not even one full 16-byte SSE2 anchor
/// vector to scan, so inline unaligned word or scalar checks avoid vector setup.
const DIRECT_CANDIDATE_LIMIT: usize = 16;

#[inline]
pub(super) fn literal_search_plan(needle_len: usize, candidates: usize) -> LiteralSearchPlan {
    if candidates == 1 {
        LiteralSearchPlan::Single
    } else if candidates < DIRECT_CANDIDATE_LIMIT {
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
/// Unlike one-shot [`find_literal`], which selects an anchor on every call and
/// factorizes a long needle only after a first anchor miss, `Literal::new`
/// computes the anchor byte and (when `bytes.len() >= TWO_WAY_MIN_NEEDLE_BYTES`)
/// the two-way factorization once up front so repeated searches reuse them.
#[derive(Clone, Eq, Hash, PartialEq)]
pub struct Literal {
    bytes: Box<[u8]>,
    two_way: Option<TwoWay>,
    /// The offset a needle of 2 or more bytes anchors its search on.
    pub(super) anchor: usize,
    /// Pre-fetched byte at `anchor` to avoid dependent loads on short inputs.
    pub(super) anchor_byte: u8,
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
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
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
                        if *cand_ptr.add(i) == target && bytes_eq(slice::from_raw_parts(ptr.add(i), nlen), &self.bytes) {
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

    /// Finds the first occurrence of `self` while scanning the skipped prefix.
    ///
    /// Simultaneously verifies that `input[..hit]` contains no `quote` bytes
    /// and counts/locates `terminator` bytes in that prefix. Returns
    /// `(hit, scan_skip_span(&input[..hit], quote, terminator))`, where `hit`
    /// is `input.len()` when the literal is absent.
    #[must_use]
    #[inline]
    #[cfg_attr(
        target_arch = "x86_64",
        expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "grouped pointer and SIMD operations share a single verified safety precondition"
        )
    )]
    pub fn seek_and_scan_skip(&self, input: &[u8], quote: u8, terminator: u8) -> (usize, Option<SkipSpanSummary>) {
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
    ) -> (usize, Option<SkipSpanSummary>) {
        let hit = self.find(&input[base..]).map_or(input.len(), |offset| base + offset);
        if has_quote {
            return (hit, None);
        }
        let Some(tail_summary) = scan_skip_span(&input[base..hit], quote, terminator) else {
            return (hit, None);
        };
        let head_last = if term_count != 0 {
            last_base + (63 - last_mask.leading_zeros() as usize)
        } else {
            0
        };
        let head_summary = SkipSpanSummary::from_count_and_last(term_count, head_last);
        (hit, Some(head_summary.merge(base, tail_summary)))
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
    unsafe fn seek_and_scan_skip_avx2<const ANCHOR_ZERO: bool>(
        &self,
        input: &[u8],
        quote: u8,
        terminator: u8,
    ) -> (usize, Option<SkipSpanSummary>) {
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
                        if bytes_eq(slice::from_raw_parts(p.add(rel), nlen), &self.bytes) {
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
                            let last = if term_count != 0 {
                                last_base + (63 - last_mask.leading_zeros() as usize)
                            } else {
                                0
                            };
                            return (hit, Some(SkipSpanSummary::from_count_and_last(term_count, last)));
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
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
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
            let candidate = unsafe { slice::from_raw_parts(ptr.add(hit), nlen) };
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
        f.debug_struct("Literal")
            .field("len", &self.bytes.len())
            .field("anchor", &self.anchor)
            .field("two_way", &self.two_way.is_some())
            .finish_non_exhaustive()
    }
}

pub(super) fn maximal_suffix(needle: &[u8], reverse_order: bool) -> (usize, usize) {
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
