// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Quote-aware block masks for record-boundary scans.
//!
//! A boundary scan must know, at every record ending, whether it lies inside a
//! quoted field. Rather than visiting each quote, ending and line feed in turn,
//! [`scan`] classifies 64 bytes at a time into bit masks and derives the quoted
//! region from the quote mask with a prefix XOR, so a caller can count the lines
//! and records of a whole block with a population count.
//!
//! # Parity-only input contract
//!
//! Callers must ensure that matching `quote` byte parity alone determines quoted
//! state under the input grammar (as in RFC 4180 doubled-quote CSV, where each
//! doubled quote toggles state twice with no net effect). The scanner does not
//! interpret escape bytes, recognize field boundaries, or validate CSV syntax.

#[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
use core::arch::aarch64::{vandq_u8, vceqq_u8, vdupq_n_u8, vgetq_lane_u64, vld1q_u8, vld1q_u8_x4, vpaddq_u8, vreinterpretq_u64_u8};
#[cfg(all(test, target_arch = "aarch64", target_endian = "little", target_feature = "neon"))]
use core::cell::Cell;
use core::convert::Infallible;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use core::mem;
use core::num::NonZeroUsize;
use core::ops::ControlFlow;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use crate::search::{X86_FEAT_AVX2, X86_FEAT_PCLMULQDQ, X86_FEAT_POPCNT, x86_has_all};

#[cfg(all(test, target_arch = "aarch64", target_endian = "little", target_feature = "neon"))]
std::thread_local! {
    static NEON_MASK_COMPARISONS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(target_arch = "x86")]
use core::arch::x86::{
    __m128i, __m256i, _mm_clmulepi64_si128, _mm_set_epi64x, _mm_set1_epi8, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8,
    _mm256_or_si256, _mm256_sad_epu8, _mm256_set1_epi8, _mm256_setzero_si256, _mm256_sub_epi8, _mm256_testz_si256,
};
#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::{
    __m128i, __m256i, _mm_clmulepi64_si128, _mm_set_epi64x, _mm_set1_epi8, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8,
    _mm256_or_si256, _mm256_sad_epu8, _mm256_set1_epi8, _mm256_setzero_si256, _mm256_sub_epi8, _mm256_testz_si256,
};

/// Bytes per block: one bit of a `u64` mask each.
pub const QUOTE_BLOCK_BYTES: usize = 64;

/// A record ending located within a summarized segment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SegmentEnding {
    /// Byte offset immediately after the ending, relative to the segment start.
    pub after: NonZeroUsize,
    /// Line feeds from the segment's first byte through this ending.
    pub line_feeds: u64,
}

/// Aggregated boundary-scan summary for a segment assumed to start outside quotes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SegmentSummary {
    /// Whether the segment flips quote parity.
    pub flips: bool,
    /// Total line feeds in the segment.
    pub line_feeds: u64,
    /// Total record-ending bytes in the segment.
    pub endings: u64,
    /// Record-ending bytes read outside quotes (when starting outside quotes).
    pub unquoted: u64,
    /// First record-ending byte read outside quotes.
    pub first_unquoted: Option<SegmentEnding>,
    /// First record-ending byte read inside quotes.
    pub first_quoted: Option<SegmentEnding>,
}

/// One classified block of a [`scan`].
///
/// Bit `i` of each mask describes the byte at `start + i`. Bits at and past
/// `len` are clear.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct QuoteBlock {
    /// Offset of the block's first byte in the scanned input.
    pub start: usize,
    /// Input bytes in the block, fewer than [`QUOTE_BLOCK_BYTES`] only in the last.
    pub len: usize,
    /// Bytes equal to the quote.
    pub quotes: u64,
    /// Bytes equal to the record ending.
    pub endings: u64,
    /// Line feeds.
    pub line_feeds: u64,
    /// The quote state once each byte has been read: an opening quote is set,
    /// a closing one clear.
    pub inside: u64,
}

impl QuoteBlock {
    /// Record endings read outside quotes.
    #[inline]
    #[must_use]
    pub const fn unquoted_endings(&self) -> u64 {
        self.endings & !self.inside
    }
}

/// Classifies `input` block by block, folding each block into `state` in order.
///
/// `in_quotes` is the quote state before `input[0]`. Returns the final state
/// and the quote state after the last byte, unless `visit` breaks first.
///
/// Every byte equal to `quote` toggles the quote state via prefix XOR; callers
/// must ensure quote-byte parity matches the input grammar (escape bytes,
/// field boundaries, and CSV syntax are not interpreted).
///
/// The state is threaded by value rather than captured by the visitor so that
/// it can stay in registers across the whole scan.
#[cfg_attr(
    target_arch = "x86_64",
    expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )
)]
pub fn scan<S, B>(
    input: &[u8],
    quote: u8,
    ending: u8,
    in_quotes: bool,
    state: S,
    visit: impl FnMut(S, &QuoteBlock) -> ControlFlow<B, S>,
) -> ControlFlow<B, (S, bool)> {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if input.len() >= QUOTE_BLOCK_BYTES && avx2_clmul_available() {
        // SAFETY: `avx2_clmul_available()` guarantees AVX2, PCLMULQDQ, and POPCNT
        // via runtime CPU detection under `std`/`test` and via compile-time
        // `target_feature` checks in `no_std` builds.
        return unsafe {
            if ending == b'\n' {
                scan_avx2::<_, _, true>(input, quote, ending, in_quotes, state, visit)
            } else {
                scan_avx2::<_, _, false>(input, quote, ending, in_quotes, state, visit)
            }
        };
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
    return scan_blocks(
        input,
        in_quotes,
        |block| masks_neon(block, quote, ending),
        prefix_xor_ladder,
        state,
        visit,
    );
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")))]
    return scan_portable(input, quote, ending, in_quotes, state, visit);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn avx2_clmul_available() -> bool {
    x86_has_all(X86_FEAT_AVX2 | X86_FEAT_PCLMULQDQ | X86_FEAT_POPCNT)
}

/// Runs the scan with scalar classification and a shift-XOR prefix.
///
/// This is what runs on a target without a vector kernel. It is factored out
/// to stay directly reachable from a test on every host.
#[cfg(any(test, not(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))))]
fn scan_portable<S, B>(
    input: &[u8],
    quote: u8,
    ending: u8,
    in_quotes: bool,
    state: S,
    visit: impl FnMut(S, &QuoteBlock) -> ControlFlow<B, S>,
) -> ControlFlow<B, (S, bool)> {
    scan_blocks(
        input,
        in_quotes,
        |block| masks_scalar(block, quote, ending),
        prefix_xor_ladder,
        state,
        visit,
    )
}

#[inline(always)]
#[expect(clippy::inline_always, reason = "specialize the quote-free branch with the classifier and visitor")]
fn scan_blocks<S, B>(
    input: &[u8],
    in_quotes: bool,
    classify: impl Fn(&[u8; QUOTE_BLOCK_BYTES]) -> [u64; 3],
    prefix_xor: impl Fn(u64) -> u64,
    mut state: S,
    mut visit: impl FnMut(S, &QuoteBlock) -> ControlFlow<B, S>,
) -> ControlFlow<B, (S, bool)> {
    // All ones while inside quotes, so it XORs the state into a whole block.
    let mut carry = u64::from(in_quotes).wrapping_neg();
    let (blocks, tail) = input.as_chunks::<QUOTE_BLOCK_BYTES>();
    for (index, block) in blocks.iter().enumerate() {
        let [quotes, endings, line_feeds] = classify(block);
        // #[gamma::skip(cond.always_false, reason = "with quotes and carry both zero, prefix_xor(0) XOR 0 yields the same zero inside mask")]
        if quotes == 0
            && carry == {
                // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "carry is zero or u64::MAX, never one; disabling the quote-free shortcut only computes prefix_xor(0) XOR 0, the identical zero inside mask, with the same visitor calls and state")]
                0
            }
        {
            state = visit(
                state,
                &QuoteBlock {
                    start: index * QUOTE_BLOCK_BYTES,
                    len: QUOTE_BLOCK_BYTES,
                    quotes,
                    endings,
                    line_feeds,
                    inside: 0,
                },
            )?;
            continue;
        }
        let inside = prefix_xor(quotes) ^ carry;
        carry = spread_top_bit(inside);
        state = visit(
            state,
            &QuoteBlock {
                start: index * QUOTE_BLOCK_BYTES,
                len: QUOTE_BLOCK_BYTES,
                quotes,
                endings,
                line_feeds,
                inside,
            },
        )?;
    }
    if !tail.is_empty() {
        // The padding is zero, which a zero quote or ending would match, so
        // every mask is cut back to the bytes that are really there.
        // #[gamma::skip(literal.int_increment, reason = "all classifier masks are ANDed with valid, so tail padding bits are discarded before use")]
        let mut padded = [0; QUOTE_BLOCK_BYTES];
        padded[..tail.len()].copy_from_slice(tail);
        let valid = u64::MAX >> (QUOTE_BLOCK_BYTES - tail.len());
        let [quotes, endings, line_feeds] = classify(&padded).map(|mask| mask & valid);
        let inside = prefix_xor(quotes) ^ carry;
        carry = spread_top_bit(inside);
        state = visit(
            state,
            &QuoteBlock {
                start: input.len() - tail.len(),
                len: tail.len(),
                quotes,
                endings,
                line_feeds,
                inside: inside & valid,
            },
        )?;
    }
    ControlFlow::Continue((state, carry != 0))
}

#[inline]
const fn spread_top_bit(mask: u64) -> u64 {
    (mask.cast_signed() >> 63).cast_unsigned()
}

/// Sets bit `i` when an odd number of bits at or below `i` are set.
#[inline]
const fn prefix_xor_ladder(mut bits: u64) -> u64 {
    bits ^= bits << 1;
    bits ^= bits << 2;
    bits ^= bits << 4;
    bits ^= bits << 8;
    bits ^= bits << 16;
    bits ^= bits << 32;
    bits
}

#[cfg(any(test, not(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))))]
#[inline]
fn masks_scalar(block: &[u8; QUOTE_BLOCK_BYTES], quote: u8, ending: u8) -> [u64; 3] {
    block
        .iter()
        .rev()
        // #[gamma::skip(literal.int_increment, reason = "exactly 64 one-bit shifts discard every bit of each initial u64 accumulator")]
        .fold([0; 3], |[quotes, endings, line_feeds], &byte| {
            [
                (quotes << 1) | u64::from(byte == quote),
                (endings << 1) | u64::from(byte == ending),
                (line_feeds << 1) | u64::from(byte == b'\n'),
            ]
        })
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,pclmulqdq,popcnt")]
#[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn scan_avx2<S, B, const NEWLINE_ENDING: bool>(
    input: &[u8],
    quote: u8,
    ending: u8,
    in_quotes: bool,
    mut state: S,
    mut visit: impl FnMut(S, &QuoteBlock) -> ControlFlow<B, S>,
) -> ControlFlow<B, (S, bool)> {
    let v_quote = _mm256_set1_epi8(quote.cast_signed());
    let v_ending = _mm256_set1_epi8(ending.cast_signed());
    let v_line_feed = _mm256_set1_epi8(b'\n'.cast_signed());
    let all_ones = _mm_set1_epi8(-1);
    let mut carry = u64::from(in_quotes).wrapping_neg();
    let len = input.len();
    let ptr = input.as_ptr();
    let mut offset = 0usize;

    while offset + QUOTE_BLOCK_BYTES <= len {
        // SAFETY: `offset + 64 <= len`, and AVX2 is enabled on this function.
        let (low, high) = unsafe {
            let p = ptr.add(offset);
            (
                _mm256_loadu_si256(p.cast::<__m256i>()),
                _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
            )
        };
        let quote_lo = _mm256_cmpeq_epi8(low, v_quote);
        let quote_hi = _mm256_cmpeq_epi8(high, v_quote);
        let quote_any = _mm256_or_si256(quote_lo, quote_hi);
        let ending_lo = _mm256_cmpeq_epi8(low, v_ending);
        let ending_hi = _mm256_cmpeq_epi8(high, v_ending);

        let (quotes, inside) = if _mm256_testz_si256(quote_any, quote_any) != 0 {
            (0, carry)
        } else {
            let quotes = u64::from(_mm256_movemask_epi8(quote_lo).cast_unsigned())
                | (u64::from(_mm256_movemask_epi8(quote_hi).cast_unsigned()) << 32);
            let product = _mm_clmulepi64_si128::<0>(_mm_set_epi64x(0, quotes.cast_signed()), all_ones);
            // SAFETY: `__m128i` and `[u64; 2]` are both 128 bits and accept any bit pattern.
            let [prefix, _] = unsafe { mem::transmute::<__m128i, [u64; 2]>(product) };
            let inside = prefix ^ carry;
            carry = spread_top_bit(inside);
            (quotes, inside)
        };

        let ending_any = _mm256_or_si256(ending_lo, ending_hi);
        let endings = if _mm256_testz_si256(ending_any, ending_any) != 0 {
            0
        } else {
            u64::from(_mm256_movemask_epi8(ending_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(ending_hi).cast_unsigned()) << 32)
        };
        let line_feeds = if NEWLINE_ENDING {
            endings
        } else {
            let lf_lo = _mm256_cmpeq_epi8(low, v_line_feed);
            let lf_hi = _mm256_cmpeq_epi8(high, v_line_feed);
            u64::from(_mm256_movemask_epi8(lf_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(lf_hi).cast_unsigned()) << 32)
        };

        state = visit(
            state,
            &QuoteBlock {
                start: offset,
                len: QUOTE_BLOCK_BYTES,
                quotes,
                endings,
                line_feeds,
                inside,
            },
        )?;
        offset += QUOTE_BLOCK_BYTES;
    }

    let tail = &input[offset..];
    if !tail.is_empty() {
        let mut padded = [0u8; QUOTE_BLOCK_BYTES];
        padded[..tail.len()].copy_from_slice(tail);
        let valid = u64::MAX >> (QUOTE_BLOCK_BYTES - tail.len());
        // SAFETY: `padded` is 64 bytes and AVX2 is enabled.
        let [quotes, endings, line_feeds] = unsafe {
            let p = padded.as_ptr();
            let low = _mm256_loadu_si256(p.cast::<__m256i>());
            let high = _mm256_loadu_si256(p.add(32).cast::<__m256i>());
            classify_avx2(low, high, v_quote, v_ending, v_line_feed, NEWLINE_ENDING).map(|mask| mask & valid)
        };
        let inside = if quotes == 0 {
            carry
        } else {
            let product = _mm_clmulepi64_si128::<0>(_mm_set_epi64x(0, quotes.cast_signed()), all_ones);
            // SAFETY: `__m128i` and `[u64; 2]` are both 128 bits and accept any bit pattern.
            let [prefix, _] = unsafe { mem::transmute::<__m128i, [u64; 2]>(product) };
            let inside = prefix ^ carry;
            carry = spread_top_bit(inside);
            inside
        };
        state = visit(
            state,
            &QuoteBlock {
                start: offset,
                len: tail.len(),
                quotes,
                endings,
                line_feeds,
                inside: inside & valid,
            },
        )?;
    }

    ControlFlow::Continue((state, carry != 0))
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn classify_avx2(
    low: __m256i,
    high: __m256i,
    quote: __m256i,
    ending: __m256i,
    line_feed: __m256i,
    newline_ending: bool,
) -> [u64; 3] {
    let mask = |needle| {
        // SAFETY: the caller enables AVX2.
        unsafe {
            let low = _mm256_movemask_epi8(_mm256_cmpeq_epi8(low, needle)).cast_unsigned();
            let high = _mm256_movemask_epi8(_mm256_cmpeq_epi8(high, needle)).cast_unsigned();
            u64::from(low) | (u64::from(high) << 32)
        }
    };
    let endings = mask(ending);
    [mask(quote), endings, if newline_ending { endings } else { mask(line_feed) }]
}

/// Summarizes record boundaries in a segment that starts outside quotes.
///
/// Follows the parity-only quote contract described at the module level and on
/// [`scan`]: every byte equal to `quote` toggles state, and escape bytes or CSV
/// syntax are not interpreted.
///
/// Uses AVX2, PCLMULQDQ, and hardware POPCNT (with 128-byte vertical newline
/// counting across quote-free spans) when available, falling back to
/// block-by-block summarization otherwise.
#[must_use]
#[cfg_attr(
    target_arch = "x86_64",
    expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )
)]
pub fn summarize_segment(input: &[u8], quote: u8, ending: u8) -> SegmentSummary {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if input.len() >= QUOTE_BLOCK_BYTES && avx2_clmul_available() {
        // SAFETY: `avx2_clmul_available()` guarantees AVX2, PCLMULQDQ, and POPCNT
        // via runtime CPU detection under `std`/`test` and via compile-time
        // `target_feature` checks in `no_std` builds.
        return unsafe {
            if ending == b'\n' {
                summarize_segment_avx2::<true>(input, quote, ending)
            } else {
                summarize_segment_avx2::<false>(input, quote, ending)
            }
        };
    }
    summarize_segment_from_blocks(input, quote, ending)
}

/// Summarizes a segment by folding blocks produced by [`scan`].
///
/// Note that [`scan`] still dispatches to specialized block classifiers (AVX2
/// or NEON) when available, rather than forcing scalar classification.
fn summarize_segment_from_blocks(input: &[u8], quote: u8, ending: u8) -> SegmentSummary {
    let newline_ending = ending == b'\n';
    let ControlFlow::Continue((mut summary, flips)) = scan(input, quote, ending, false, SegmentSummary::default(), |mut summary, block| {
        let line_feeds_mask = if
            // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "When the ending is LF, the classifier returns identical endings and line_feeds masks; selecting either performs the same mask operations")]
            newline_ending {
                block.endings
            } else {
                block.line_feeds
            };
        let unquoted = block.unquoted_endings();
        let quoted = block.endings & block.inside;
        let make_ending = |mask: u64| {
            let bit = mask.trailing_zeros();
            let through = u64::MAX >> (u64::BITS - 1 - bit);
            SegmentEnding {
                after: NonZeroUsize::MIN.saturating_add(block.start + bit as usize),
                line_feeds: summary.line_feeds + u64::from((line_feeds_mask & through).count_ones()),
            }
        };
        if summary.first_unquoted.is_none() && unquoted != 0 {
            summary.first_unquoted = Some(make_ending(unquoted));
        }
        if summary.first_quoted.is_none() && quoted != 0 {
            summary.first_quoted = Some(make_ending(quoted));
        }
        let lf_count = u64::from(line_feeds_mask.count_ones());
        summary.line_feeds += lf_count;
        if
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "For LF endings this bounded scalar counter is overwritten by line_feeds below; it neither changes scan work nor escapes through the visitor")]
        !newline_ending {
            summary.endings += u64::from(block.endings.count_ones());
        }
        summary.unquoted += u64::from(unquoted.count_ones());
        ControlFlow::<Infallible, _>::Continue(summary)
    });
    if newline_ending {
        summary.endings = summary.line_feeds;
    }
    summary.flips = flips;
    summary
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,pclmulqdq,popcnt")]
#[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
#[expect(
    clippy::too_many_lines,
    reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
)]
fn summarize_segment_avx2<const NEWLINE_ENDING: bool>(input: &[u8], quote: u8, ending: u8) -> SegmentSummary {
    let v_quote = _mm256_set1_epi8(quote.cast_signed());
    let v_ending = _mm256_set1_epi8(ending.cast_signed());
    let v_line_feed = _mm256_set1_epi8(b'\n'.cast_signed());
    let zero = _mm256_setzero_si256();
    let all_ones = _mm_set1_epi8(-1);

    let mut carry = 0u64;
    let mut line_feeds = 0u64;
    let mut endings_count = 0u64;
    let mut unquoted = 0u64;
    let mut first_unquoted: Option<SegmentEnding> = None;
    let mut first_quoted: Option<SegmentEnding> = None;
    let mut plain_streak = 0u32;

    let len = input.len();
    let ptr = input.as_ptr();
    let mut offset = 0usize;

    while offset + QUOTE_BLOCK_BYTES <= len {
        // Fast path for quote-free spans once `first_unquoted` is known and
        // we have seen two consecutive quote-free blocks: process 128 bytes per
        // step using vertical u8 accumulation (63 * 4 = 252 <= 255). The
        // two-block threshold is a heuristic starting point (not individually
        // tuned) that avoids paying for speculative 128-byte checks on
        // quote-heavy inputs while still entering the fast loop quickly on
        // long plain runs.
        if NEWLINE_ENDING && carry == 0 && first_unquoted.is_some() && plain_streak >= 2 && offset + 128 <= len {
            let mut acc = zero;
            let mut steps = 0u32;
            while offset + 128 <= len && steps < 63 {
                // SAFETY: `offset + 128 <= len`, AVX2 enabled.
                let (v0, v1, v2, v3) = unsafe {
                    let p = ptr.add(offset);
                    (
                        _mm256_loadu_si256(p.cast::<__m256i>()),
                        _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
                        _mm256_loadu_si256(p.add(64).cast::<__m256i>()),
                        _mm256_loadu_si256(p.add(96).cast::<__m256i>()),
                    )
                };
                let q01 = _mm256_or_si256(_mm256_cmpeq_epi8(v0, v_quote), _mm256_cmpeq_epi8(v1, v_quote));
                let q23 = _mm256_or_si256(_mm256_cmpeq_epi8(v2, v_quote), _mm256_cmpeq_epi8(v3, v_quote));
                let q_any = _mm256_or_si256(q01, q23);
                if _mm256_testz_si256(q_any, q_any) == 0 {
                    plain_streak = 0;
                    break;
                }
                acc = _mm256_sub_epi8(acc, _mm256_cmpeq_epi8(v0, v_ending));
                acc = _mm256_sub_epi8(acc, _mm256_cmpeq_epi8(v1, v_ending));
                acc = _mm256_sub_epi8(acc, _mm256_cmpeq_epi8(v2, v_ending));
                acc = _mm256_sub_epi8(acc, _mm256_cmpeq_epi8(v3, v_ending));
                offset += 128;
                steps += 1;
            }
            if steps > 0 {
                let sad = _mm256_sad_epu8(acc, zero);
                // SAFETY: `__m256i` and `[u64; 4]` are both 256 bits and accept any bit pattern.
                let lanes = unsafe { mem::transmute::<__m256i, [u64; 4]>(sad) };
                let count = lanes[0] + lanes[1] + lanes[2] + lanes[3];
                line_feeds += count;
                unquoted += count;
                if steps == 63 {
                    continue;
                }
                if offset + QUOTE_BLOCK_BYTES > len {
                    break;
                }
            }
        }

        // Tight branch-free loop once both first endings are known on LF-ending
        // quoted input: avoids first-ending checks and `por+vptest` overhead.
        if NEWLINE_ENDING && first_unquoted.is_some() && first_quoted.is_some() {
            while offset + QUOTE_BLOCK_BYTES <= len {
                // SAFETY: `offset + 64 <= len`, AVX2 enabled.
                let (low, high) = unsafe {
                    let p = ptr.add(offset);
                    (
                        _mm256_loadu_si256(p.cast::<__m256i>()),
                        _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
                    )
                };
                let quotes = u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(low, v_quote)).cast_unsigned())
                    | (u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(high, v_quote)).cast_unsigned()) << 32);
                let endings = u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(low, v_ending)).cast_unsigned())
                    | (u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(high, v_ending)).cast_unsigned()) << 32);
                let product = _mm_clmulepi64_si128::<0>(_mm_set_epi64x(0, quotes.cast_signed()), all_ones);
                // SAFETY: `__m128i` and `[u64; 2]` are both 128 bits and accept any bit pattern.
                let [prefix, _] = unsafe { mem::transmute::<__m128i, [u64; 2]>(product) };
                let inside = prefix ^ carry;
                carry = spread_top_bit(inside);
                line_feeds += u64::from(endings.count_ones());
                unquoted += u64::from((endings & !inside).count_ones());
                offset += QUOTE_BLOCK_BYTES;
            }
            break;
        }

        // SAFETY: `offset + 64 <= len`, AVX2 enabled.
        let (low, high) = unsafe {
            let p = ptr.add(offset);
            (
                _mm256_loadu_si256(p.cast::<__m256i>()),
                _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
            )
        };
        let quote_lo = _mm256_cmpeq_epi8(low, v_quote);
        let quote_hi = _mm256_cmpeq_epi8(high, v_quote);
        let quote_any = _mm256_or_si256(quote_lo, quote_hi);
        let ending_lo = _mm256_cmpeq_epi8(low, v_ending);
        let ending_hi = _mm256_cmpeq_epi8(high, v_ending);
        let ending_any = _mm256_or_si256(ending_lo, ending_hi);

        let inside = if _mm256_testz_si256(quote_any, quote_any) != 0 {
            plain_streak = plain_streak.saturating_add(1);
            carry
        } else {
            plain_streak = 0;
            let quotes = u64::from(_mm256_movemask_epi8(quote_lo).cast_unsigned())
                | (u64::from(_mm256_movemask_epi8(quote_hi).cast_unsigned()) << 32);
            let product = _mm_clmulepi64_si128::<0>(_mm_set_epi64x(0, quotes.cast_signed()), all_ones);
            // SAFETY: `__m128i` and `[u64; 2]` are both 128 bits and accept any bit pattern.
            let [prefix, _] = unsafe { mem::transmute::<__m128i, [u64; 2]>(product) };
            let inside = prefix ^ carry;
            carry = spread_top_bit(inside);
            inside
        };

        let endings = if _mm256_testz_si256(ending_any, ending_any) != 0 {
            0
        } else {
            u64::from(_mm256_movemask_epi8(ending_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(ending_hi).cast_unsigned()) << 32)
        };

        if NEWLINE_ENDING {
            if endings != 0 {
                let unq_mask = endings & !inside;
                if first_unquoted.is_none() && unq_mask != 0 {
                    let bit = unq_mask.trailing_zeros();
                    let through = u64::MAX >> (u64::BITS - 1 - bit);
                    first_unquoted = Some(SegmentEnding {
                        after: NonZeroUsize::MIN.saturating_add(offset + bit as usize),
                        line_feeds: line_feeds + u64::from((endings & through).count_ones()),
                    });
                }
                if first_quoted.is_none() {
                    let q_mask = endings & inside;
                    if q_mask != 0 {
                        let bit = q_mask.trailing_zeros();
                        let through = u64::MAX >> (u64::BITS - 1 - bit);
                        first_quoted = Some(SegmentEnding {
                            after: NonZeroUsize::MIN.saturating_add(offset + bit as usize),
                            line_feeds: line_feeds + u64::from((endings & through).count_ones()),
                        });
                    }
                }
                let e_count = u64::from(endings.count_ones());
                line_feeds += e_count;
                if inside == 0 {
                    unquoted += e_count;
                } else if inside != u64::MAX {
                    unquoted += u64::from(unq_mask.count_ones());
                }
            }
        } else {
            let lf_lo = _mm256_cmpeq_epi8(low, v_line_feed);
            let lf_hi = _mm256_cmpeq_epi8(high, v_line_feed);
            let lf_any = _mm256_or_si256(lf_lo, lf_hi);
            let lf_mask = if _mm256_testz_si256(lf_any, lf_any) != 0 {
                0
            } else {
                u64::from(_mm256_movemask_epi8(lf_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(lf_hi).cast_unsigned()) << 32)
            };
            if endings != 0 {
                let unq_mask = endings & !inside;
                if first_unquoted.is_none() && unq_mask != 0 {
                    let bit = unq_mask.trailing_zeros();
                    let through = u64::MAX >> (u64::BITS - 1 - bit);
                    first_unquoted = Some(SegmentEnding {
                        after: NonZeroUsize::MIN.saturating_add(offset + bit as usize),
                        line_feeds: line_feeds + u64::from((lf_mask & through).count_ones()),
                    });
                }
                if first_quoted.is_none() {
                    let q_mask = endings & inside;
                    if q_mask != 0 {
                        let bit = q_mask.trailing_zeros();
                        let through = u64::MAX >> (u64::BITS - 1 - bit);
                        first_quoted = Some(SegmentEnding {
                            after: NonZeroUsize::MIN.saturating_add(offset + bit as usize),
                            line_feeds: line_feeds + u64::from((lf_mask & through).count_ones()),
                        });
                    }
                }
                let e_count = u64::from(endings.count_ones());
                endings_count += e_count;
                if inside == 0 {
                    unquoted += e_count;
                } else if inside != u64::MAX {
                    unquoted += u64::from(unq_mask.count_ones());
                }
            }
            if lf_mask != 0 {
                line_feeds += u64::from(lf_mask.count_ones());
            }
        }
        offset += QUOTE_BLOCK_BYTES;
    }

    let tail = &input[offset..];
    if !tail.is_empty() {
        let mut padded = [0u8; QUOTE_BLOCK_BYTES];
        padded[..tail.len()].copy_from_slice(tail);
        let valid = u64::MAX >> (QUOTE_BLOCK_BYTES - tail.len());
        // SAFETY: `padded` is 64 bytes and AVX2 is enabled.
        let [quotes, endings, lf_mask] = unsafe {
            let p = padded.as_ptr();
            let low = _mm256_loadu_si256(p.cast::<__m256i>());
            let high = _mm256_loadu_si256(p.add(32).cast::<__m256i>());
            classify_avx2(low, high, v_quote, v_ending, v_line_feed, NEWLINE_ENDING).map(|mask| mask & valid)
        };
        let inside = if quotes == 0 {
            carry
        } else {
            let product = _mm_clmulepi64_si128::<0>(_mm_set_epi64x(0, quotes.cast_signed()), all_ones);
            // SAFETY: `__m128i` and `[u64; 2]` are both 128 bits and accept any bit pattern.
            let [prefix, _] = unsafe { mem::transmute::<__m128i, [u64; 2]>(product) };
            let inside = prefix ^ carry;
            carry = spread_top_bit(inside);
            inside
        } & valid;
        if endings != 0 {
            let unq_mask = endings & !inside;
            let q_mask = endings & inside;
            if first_unquoted.is_none() && unq_mask != 0 {
                let bit = unq_mask.trailing_zeros();
                let through = u64::MAX >> (u64::BITS - 1 - bit);
                first_unquoted = Some(SegmentEnding {
                    after: NonZeroUsize::MIN.saturating_add(offset + bit as usize),
                    line_feeds: line_feeds + u64::from((lf_mask & through).count_ones()),
                });
            }
            if first_quoted.is_none() && q_mask != 0 {
                let bit = q_mask.trailing_zeros();
                let through = u64::MAX >> (u64::BITS - 1 - bit);
                first_quoted = Some(SegmentEnding {
                    after: NonZeroUsize::MIN.saturating_add(offset + bit as usize),
                    line_feeds: line_feeds + u64::from((lf_mask & through).count_ones()),
                });
            }
            if !NEWLINE_ENDING {
                endings_count += u64::from(endings.count_ones());
            }
            unquoted += u64::from(unq_mask.count_ones());
        }
        line_feeds += u64::from(lf_mask.count_ones());
    }

    SegmentSummary {
        flips: carry != 0,
        line_feeds,
        endings: if NEWLINE_ENDING { line_feeds } else { endings_count },
        unquoted,
        first_unquoted,
        first_quoted,
    }
}

/// Classifies one block using NEON.
///
/// Like the structural kernels in [`crate::search`], this carries no
/// `#[target_feature]`: this is only built when NEON is enabled.
#[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
#[inline]
fn masks_neon(block: &[u8; QUOTE_BLOCK_BYTES], quote: u8, ending: u8) -> [u64; 3] {
    if ending == b'\n' {
        let [quotes, endings] = byte_masks_neon(block, [quote, ending]);
        [quotes, endings, endings]
    } else {
        byte_masks_neon(block, [quote, ending, b'\n'])
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
#[inline]
pub(crate) fn byte_masks_neon<const N: usize>(block: &[u8; QUOTE_BLOCK_BYTES], needles: [u8; N]) -> [u64; N] {
    const WEIGHTS: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "every operation is a NEON intrinsic justified by the single argument below"
    )]
    // SAFETY: The configuration enables NEON and the byte packing below
    // assumes little-endian lanes. `block` holds exactly
    // the 64 bytes the four-register load reads, and `WEIGHTS` the 16 its load
    // reads.
    unsafe {
        let bytes = vld1q_u8_x4(block.as_ptr());
        let weights = vld1q_u8(WEIGHTS.as_ptr());
        needles.map(|needle| {
            let needle = vdupq_n_u8(needle);
            let weigh = |lane| {
                #[cfg(test)]
                NEON_MASK_COMPARISONS.with(|count| count.set(count.get() + 1));
                vandq_u8(vceqq_u8(lane, needle), weights)
            };
            // Three rounds of pairwise sums fold each 8-byte run of weights
            // into one mask byte, in lane order.
            let low = vpaddq_u8(weigh(bytes.0), weigh(bytes.1));
            let high = vpaddq_u8(weigh(bytes.2), weigh(bytes.3));
            let quads = vpaddq_u8(low, high);
            let octets = vpaddq_u8(quads, quads);
            vgetq_lane_u64::<0>(vreinterpretq_u64_u8(octets))
        })
    }
}

#[cfg(test)]
mod focused_tests;

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;
    use core::ops::ControlFlow;

    use super::{QUOTE_BLOCK_BYTES, QuoteBlock, scan, scan_portable};

    /// The blocks a scan should produce, worked out one byte at a time.
    fn reference(input: &[u8], quote: u8, ending: u8, mut in_quotes: bool) -> (Vec<QuoteBlock>, bool) {
        let mut blocks = Vec::new();
        for (index, chunk) in input.chunks(QUOTE_BLOCK_BYTES).enumerate() {
            let mut block = QuoteBlock {
                start: index * QUOTE_BLOCK_BYTES,
                len: chunk.len(),
                ..QuoteBlock::default()
            };
            for (bit, &byte) in chunk.iter().enumerate() {
                if byte == quote {
                    in_quotes = !in_quotes;
                    block.quotes |= 1 << bit;
                }
                block.endings |= u64::from(byte == ending) << bit;
                block.line_feeds |= u64::from(byte == b'\n') << bit;
                block.inside |= u64::from(in_quotes) << bit;
            }
            blocks.push(block);
        }
        (blocks, in_quotes)
    }

    fn collect(portable: bool, input: &[u8], quote: u8, ending: u8, in_quotes: bool) -> (Vec<QuoteBlock>, bool) {
        let visit = |mut blocks: Vec<QuoteBlock>, block: &QuoteBlock| {
            blocks.push(*block);
            ControlFlow::<(), _>::Continue(blocks)
        };
        let outcome = if portable {
            scan_portable(input, quote, ending, in_quotes, Vec::new(), visit)
        } else {
            scan(input, quote, ending, in_quotes, Vec::new(), visit)
        };
        let ControlFlow::Continue(collected) = outcome else {
            unreachable!("the visitor never breaks");
        };
        collected
    }

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, bound: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            usize::try_from(self.0 % u64::try_from(bound).expect("a small bound")).expect("a small bound")
        }
    }

    #[test]
    fn every_kernel_matches_a_bytewise_classification() {
        let mut rng = Rng(0x5eed_0fb1_0c5c_a75e);
        // Miri interprets every intrinsic, so it gets enough cases to reach
        // each kernel's tail and carry paths rather than the full sweep.
        let cases = if cfg!(miri) { 40 } else { 2_000 };
        for case in 0..cases {
            let (quote, ending) = [(b'"', b'\n'), (b'\'', b'|'), (0, b'\n'), (b'"', 0), (b'\n', b'|')][case % 5];
            let len = [rng.below(3 * QUOTE_BLOCK_BYTES), rng.below(1_000)][case % 2];
            let alphabet = [quote, ending, b'\n', b'\r', b'a', 0, 0x80, 0xff];
            let input: Vec<u8> = (0..len).map(|_| alphabet[rng.below(alphabet.len())]).collect();
            let in_quotes = case % 3 == 0;
            let want = reference(&input, quote, ending, in_quotes);
            for portable in [false, true] {
                assert_eq!(
                    collect(portable, &input, quote, ending, in_quotes),
                    want,
                    "portable {portable}, case {case}, quote {quote} ending {ending} input {input:?}"
                );
            }
        }
    }

    #[test]
    fn a_visitor_that_breaks_stops_the_scan() {
        let input = [b'a'; 5 * QUOTE_BLOCK_BYTES];
        let outcome = scan(&input, b'"', b'\n', false, 0, |seen, block| {
            if block.start == 2 * QUOTE_BLOCK_BYTES {
                ControlFlow::Break(seen + 1)
            } else {
                ControlFlow::Continue(seen + 1)
            }
        });
        assert_eq!(outcome, ControlFlow::Break(3));
    }

    #[test]
    fn unquoted_endings_leave_out_endings_inside_quotes() {
        let outcome = scan(b"a\n\"b\nc\"\nd", b'"', b'\n', false, Vec::new(), |mut blocks, block| {
            blocks.push(*block);
            ControlFlow::<(), _>::Continue(blocks)
        });
        let ControlFlow::Continue((blocks, false)) = outcome else {
            unreachable!("the scan ends outside quotes");
        };
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].unquoted_endings(), 0b1000_0010);
        assert_eq!(blocks[0].line_feeds, 0b1001_0010);
    }

    #[test]
    fn summarize_segment_matches_bytewise_oracle_across_quote_free_and_quoted_spans() {
        let mut rng = Rng(0x7a1e_5a99_31c0_01de);
        let cases = if cfg!(miri) { 20 } else { 400 };
        for case in 0..cases {
            let (quote, ending) = [(b'"', b'\n'), (b'\'', b'|'), (b'"', b'\r')][case % 3];
            let len = match case % 4 {
                0 => rng.below(300),
                1 => 8_500 + rng.below(512), // exercises >63 vertical AVX2 steps
                2 => 1_000 + rng.below(512),
                _ => rng.below(65),
            };
            let plain_only = case % 5 == 0;
            let mut input = Vec::with_capacity(len);
            for i in 0..len {
                let b = if plain_only || (case % 5 == 1 && i < len / 2) {
                    [ending, b'\n', b'a', b',', b'\r'][rng.below(5)]
                } else {
                    [quote, ending, b'\n', b'a', b',', b'\r'][rng.below(6)]
                };
                input.push(b);
            }
            let want = super::focused_tests::reference_summary(&input, quote, ending);
            let got = super::summarize_segment(&input, quote, ending);
            let from_blocks = super::summarize_segment_from_blocks(&input, quote, ending);
            assert_eq!(got, want, "case {case} len {len} quote {quote} ending {ending}");
            assert_eq!(from_blocks, want, "from_blocks case {case} len {len} quote {quote} ending {ending}");
        }
    }
}
