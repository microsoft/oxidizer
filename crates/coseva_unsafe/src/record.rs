// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Default-dialect SIMD record materializers.

use alloc::vec::Vec;
use core::any::type_name;
#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::{
    __m128i, __m256i, _blsmsk_u64, _blsr_u64, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8, _mm_storeu_si128,
    _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8, _mm256_or_si256, _mm256_set1_epi8, _mm256_setzero_si256,
    _mm256_storeu_si256, _mm256_subs_epu8, _mm256_testz_si256,
};
#[cfg(test)]
use core::cell::Cell;
use core::mem::MaybeUninit;
use core::ops::ControlFlow;
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use core::ops::Range;
#[cfg(target_arch = "x86_64")]
use core::slice;
use core::{fmt, ptr};
#[cfg(test)]
use std::panic;

#[cfg(all(test, target_arch = "x86_64"))]
use crate::search::popcnt_available;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use crate::search::{
    X86_FEAT_AVX2, X86_FEAT_BMI1, X86_FEAT_BMI2, X86_FEAT_PCLMULQDQ, X86_FEAT_POPCNT, avx2_available, byte_pair_masks_avx2,
    csv_masks_ascii_avx2, csv_masks_avx2, x86_features, x86_has_all,
};
#[cfg(target_arch = "x86_64")]
use crate::search::{bmi1_available, bmi2_available, byte_mask_avx2, csv_masks_words_avx2, pack_bytes_bmi2};
use crate::search::{find1_near, find3_near};
use crate::span::{Source, Span, SpanStorage};
use crate::storage::{EndOffsets, RecordStorage};

#[cfg(test)]
std::thread_local! {
    static BORROWED_QUOTED_MASK_WORK: Cell<(usize, usize)> = const {
        Cell::new((0, 0))
    };
}

/// Extra refill certification performed by [`PlainMaskCache`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PlainMaskCertification {
    /// No extra byte or empty-field certification.
    #[default]
    None,
    /// Certify absence of empty unquoted fields (used for Postgres CSV NULLs).
    NoEmptyFields,
    /// Certify strict CRLF endings (`\r` only immediately before `\n`).
    StrictCrLf,
    /// Certify absence of a specific byte (such as an escape or NULL sentinel).
    AbsentByte(u8),
}

/// Cached 256-byte SIMD structural masks reused across consecutive plain records.
///
/// Each refill scans four 64-byte blocks from the same input slice so every
/// byte is classified at most once.
#[derive(Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "internal SIMD mask cache tracks independent fast-path certification flags"
)]
#[cfg_attr(
    not(target_arch = "x86_64"),
    expect(dead_code, reason = "SIMD mask cache fields are populated and read only on x86_64")
)]
pub struct PlainMaskCache {
    input_ptr: usize,
    input_len: usize,
    buf_start: usize,
    buf_len: usize,
    extra_cert_start: usize,
    no_empty_cert_start: usize,
    delimiter: u8,
    has_quotes: bool,
    /// Heuristic carried from the previous parsed record to the next: set to
    /// `consumed > 64` (one 64-byte SIMD block) after parsing a record so the
    /// next call bypasses `cached_tail` and scans directly. Both the borrowed
    /// and packed plain-record paths share this 64-byte cutoff.
    prefer_direct: bool,
    certification: PlainMaskCertification,
    extra_byte: u8,
    /// True when the active window is certified to contain only strict CRLF
    /// (`\r` only immediately before `\n`). Kept separate from `extra_byte` so
    /// strict-CRLF certification can never be mistaken for "zero `\r` bytes".
    strict_crlf: bool,
    no_empty_fields: bool,
    delims: [MaybeUninit<u64>; 5],
    quotes: [MaybeUninit<u64>; 5],
    newlines: [MaybeUninit<u64>; 5],
}

impl Default for PlainMaskCache {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for PlainMaskCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = type_name::<Self>().rsplit("::").next().expect("type name is non-empty");
        f.debug_struct(name)
            .field("buf_start", &self.buf_start)
            .field("buf_len", &self.buf_len)
            .field("delimiter", &self.delimiter)
            .field("has_quotes", &self.has_quotes)
            .finish_non_exhaustive()
    }
}

impl PlainMaskCache {
    /// Creates an empty cache without zeroing the uninitialized mask slots.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self::with_certification(PlainMaskCertification::None)
    }

    /// Creates an empty cache configured with an explicit refill certification
    /// mode.
    #[inline]
    #[must_use]
    pub const fn with_certification(certification: PlainMaskCertification) -> Self {
        Self {
            input_ptr: 0,
            input_len: 0,
            buf_start: 0,
            buf_len: 0,
            extra_cert_start: usize::MAX,
            no_empty_cert_start: usize::MAX,
            delimiter: 0,
            has_quotes: false,
            prefer_direct: false,
            certification,
            extra_byte: 0,
            strict_crlf: false,
            no_empty_fields: false,
            delims: [MaybeUninit::uninit(); 5],
            quotes: [MaybeUninit::uninit(); 5],
            newlines: [MaybeUninit::uninit(); 5],
        }
    }

    /// Discards any cached masks.
    #[inline]
    pub fn invalidate(&mut self) {
        self.buf_len = 0;
        self.extra_cert_start = usize::MAX;
        self.no_empty_cert_start = usize::MAX;
        self.extra_byte = 0;
        self.strict_crlf = false;
        self.no_empty_fields = false;
    }

    /// Fast certification check that a plain record `input[start..end]` inside
    /// the certified cached span contains zero occurrences of `byte`.
    #[inline]
    #[must_use]
    pub fn certified_extra_byte_end(&self, byte: u8, start: usize, end: usize) -> bool {
        byte != 0 && self.extra_byte == byte && start >= self.extra_cert_start && end <= self.buf_start + self.buf_len
    }

    /// Fast certification check that a plain record `input[start..end]` inside
    /// the certified cached span has strict CRLF termination and no stray `\r`.
    #[inline]
    #[must_use]
    pub fn certified_strict_crlf_end(&self, start: usize, end: usize) -> bool {
        self.strict_crlf && start >= self.extra_cert_start && end >= start + 2 && end <= self.buf_start + self.buf_len
    }

    /// Fast certification check that a plain record `input[start..end]` inside
    /// the certified cached span contains no empty fields.
    #[inline]
    #[must_use]
    pub fn certified_no_empty_fields_end(&self, start: usize, end: usize) -> bool {
        self.no_empty_fields && start >= self.no_empty_cert_start && end <= self.buf_start + self.buf_len
    }

    /// Returns whether `input[start..end]` lies inside the certified cached
    /// span and was certified to contain zero occurrences of `byte`.
    #[inline]
    #[must_use]
    pub fn certified_no_byte(&self, input: &[u8], start: usize, end: usize, byte: u8) -> bool {
        byte != 0
            && self.extra_byte == byte
            && self.buf_len != 0
            && self.input_ptr == input.as_ptr() as usize
            && self.input_len == input.len()
            && start >= self.extra_cert_start
            && end <= self.buf_start + self.buf_len
    }

    /// Returns whether `input[start..end]` (which ends with `b'\n'`) lies
    /// inside the certified cached span and was certified to have `b'\r'`
    /// immediately before `b'\n'` and nowhere else in `start..end - 2`.
    #[inline]
    #[must_use]
    pub fn certified_strict_crlf(&self, input: &[u8], start: usize, end: usize) -> bool {
        self.strict_crlf
            && end >= start + 2
            && self.input_ptr == input.as_ptr() as usize
            && self.input_len == input.len()
            && start >= self.extra_cert_start
            && end <= self.buf_start + self.buf_len
    }

    /// Returns `(delimiters, quotes, newlines)` for the 64-byte window
    /// starting at `pos` when a complete record (`newlines != 0`) lies within
    /// the cached range.
    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    fn window(&self, input: &[u8], pos: usize, delimiter: u8) -> Option<(u64, u64, u64)> {
        let rel = pos.wrapping_sub(self.buf_start);
        if rel < self.buf_len && self.delimiter == delimiter && self.input_ptr == input.as_ptr() as usize && self.input_len == input.len() {
            let idx = rel >> 6;
            let bit = rel & 63;
            // SAFETY: `self.buf_len <= 256`, so `rel < self.buf_len` implies
            // `idx <= 3` and `idx + 1 <= 4 < 5`. `fill_256` initializes slots
            // `0..=4` and `store_single` initializes slots `0..=1` with trailing
            // sentinel zeros.
            let n = unsafe {
                let n0 = self.newlines.get_unchecked(idx).assume_init();
                let n1 = self.newlines.get_unchecked(idx + 1).assume_init();
                Self::shift_mask_pair(n0, n1, bit)
            };
            if n != 0 {
                // SAFETY: same `idx` bounds and slot-initialization invariants as `newlines` above.
                let (d, q) = unsafe {
                    let d0 = self.delims.get_unchecked(idx).assume_init();
                    let d1 = self.delims.get_unchecked(idx + 1).assume_init();
                    let d = Self::shift_mask_pair(d0, d1, bit);
                    let q = if self.has_quotes {
                        let q0 = self.quotes.get_unchecked(idx).assume_init();
                        let q1 = self.quotes.get_unchecked(idx + 1).assume_init();
                        Self::shift_mask_pair(q0, q1, bit)
                    } else {
                        0
                    };
                    (d, q)
                };
                return Some((d, q, n));
            }
        }
        None
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "intentionally extracts the low 64 bits of the shifted 128-bit mask"
    )]
    fn shift_mask_pair(lo: u64, hi: u64, bit: usize) -> u64 {
        ((u128::from(lo) | (u128::from(hi) << 64)) >> bit) as u64
    }

    /// Returns `(chunk_idx, bit_offset, chunk_count)` when `pos` lies inside
    /// the cached range so callers can drain all remaining cached chunks before
    /// refilling.
    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    fn cached_tail(&self, input: &[u8], pos: usize, delimiter: u8) -> Option<(usize, usize, usize)> {
        let rel = pos.wrapping_sub(self.buf_start);
        (rel < self.buf_len && self.delimiter == delimiter && self.input_ptr == input.as_ptr() as usize && self.input_len == input.len())
            .then(|| (rel >> 6, rel & 63, self.buf_len.div_ceil(64)))
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::too_many_arguments,
        reason = "internal hot-path cache setter receives precomputed SIMD masks directly"
    )]
    fn store_single(&mut self, input: &[u8], pos: usize, block_end: usize, delimiter: u8, delimiters: u64, quotes: u64, newlines: u64) {
        self.input_ptr = input.as_ptr() as usize;
        self.input_len = input.len();
        self.buf_start = pos;
        self.buf_len = block_end - pos;
        self.delimiter = delimiter;
        self.has_quotes = quotes != 0;
        self.extra_cert_start = usize::MAX;
        self.no_empty_cert_start = usize::MAX;
        self.extra_byte = 0;
        self.strict_crlf = false;
        self.no_empty_fields = false;
        self.delims[0].write(delimiters);
        self.delims[1].write(0);
        self.quotes[0].write(quotes);
        self.quotes[1].write(0);
        self.newlines[0].write(newlines);
        self.newlines[1].write(0);
    }

    /// Scans `4 x 64` bytes = 256 bytes starting at `start` into the cache,
    /// returning per-chunk ASCII certification bits valid only for this call's
    /// immutable borrow of `input`.
    ///
    /// # Safety
    ///
    /// Caller must ensure `AVX2` is enabled and `input.len() - start >= 256`.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn fill_256<const DELIMITER: u8, const CERTIFY_ASCII: bool>(&mut self, input: &[u8], start: usize) -> u8 {
        match self.certification {
            PlainMaskCertification::None => {
                // SAFETY: caller guarantees AVX2 and `start + 256 <= input.len()`.
                unsafe { self.fill_256_mode::<DELIMITER, CERTIFY_ASCII, 0, false>(input, start, 0) }
            }
            PlainMaskCertification::NoEmptyFields => {
                // SAFETY: caller guarantees AVX2 and `start + 256 <= input.len()`.
                unsafe { self.fill_256_mode::<DELIMITER, CERTIFY_ASCII, 0, true>(input, start, 0) }
            }
            PlainMaskCertification::StrictCrLf => {
                // SAFETY: caller guarantees AVX2 and `start + 256 <= input.len()`.
                unsafe { self.fill_256_mode::<DELIMITER, CERTIFY_ASCII, b'\r', false>(input, start, 0) }
            }
            PlainMaskCertification::AbsentByte(byte) => {
                // SAFETY: caller guarantees AVX2 and `start + 256 <= input.len()`.
                unsafe { self.fill_256_mode::<DELIMITER, CERTIFY_ASCII, b'\\', false>(input, start, byte) }
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    #[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads accept arbitrary byte pointers")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    #[expect(
        clippy::too_many_lines,
        reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
    )]
    unsafe fn fill_256_mode<const DELIMITER: u8, const CERTIFY_ASCII: bool, const EXTRA: u8, const WATCH_EMPTY: bool>(
        &mut self,
        input: &[u8],
        start: usize,
        watched_byte: u8,
    ) -> u8 {
        // SAFETY: `start + 256 <= input.len()`.
        let ptr = unsafe { input.as_ptr().add(start) };
        let v_delim = _mm256_set1_epi8(DELIMITER.cast_signed());
        let v_quote = _mm256_set1_epi8(b'"'.cast_signed());
        let v_nl = _mm256_set1_epi8(b'\n'.cast_signed());
        let v_extra = if EXTRA == b'\r' || WATCH_EMPTY {
            _mm256_set1_epi8(b'\r'.cast_signed())
        } else if EXTRA != 0 {
            _mm256_set1_epi8(watched_byte.cast_signed())
        } else {
            _mm256_setzero_si256()
        };

        let contiguous = self.buf_len != 0
            && self.buf_start + self.buf_len == start
            && self.input_ptr == input.as_ptr() as usize
            && self.input_len == input.len()
            && self.delimiter == DELIMITER;
        self.input_ptr = input.as_ptr() as usize;
        self.input_len = input.len();
        self.buf_start = start;
        self.buf_len = 256;
        self.delimiter = DELIMITER;
        let mut ascii_chunks: u8 = if CERTIFY_ASCII { 0x1F } else { 0 };
        let mut quotes_or = 0_u64;
        let mut extra_hit = _mm256_setzero_si256();
        let mut prev_cr: u64 = if EXTRA == b'\r' && start > 0 {
            // SAFETY: `start > 0` and `start < input.len()`.
            u64::from(unsafe { *input.get_unchecked(start - 1) } == b'\r')
        } else {
            0
        };
        let mut strict_crlf = true;
        let mut prev_special: u64 = if WATCH_EMPTY && start > 0 {
            // SAFETY: `start > 0` and `start < input.len()`.
            let prev = unsafe { *input.get_unchecked(start - 1) };
            u64::from(prev == DELIMITER || prev == b'\n')
        } else {
            1
        };
        let mut no_empty = true;

        let mut c = 0;
        while c < 4 {
            // SAFETY: `(c + 1) * 64 <= 256 <= input.len() - start`.
            let (v0, v1) = unsafe {
                let p = ptr.add(c << 6);
                (
                    _mm256_loadu_si256(p.cast::<__m256i>()),
                    _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
                )
            };
            if CERTIFY_ASCII && _mm256_movemask_epi8(_mm256_or_si256(v0, v1)) != 0 {
                ascii_chunks &= !(1_u8 << c);
            }
            let delim_lo = _mm256_cmpeq_epi8(v0, v_delim);
            let delim_hi = _mm256_cmpeq_epi8(v1, v_delim);
            let quote_lo = _mm256_cmpeq_epi8(v0, v_quote);
            let quote_hi = _mm256_cmpeq_epi8(v1, v_quote);
            let nl_lo = _mm256_cmpeq_epi8(v0, v_nl);
            let nl_hi = _mm256_cmpeq_epi8(v1, v_nl);

            let d_mask = u64::from(_mm256_movemask_epi8(delim_lo).cast_unsigned())
                | (u64::from(_mm256_movemask_epi8(delim_hi).cast_unsigned()) << 32);
            self.delims[c].write(d_mask);
            let q_any = _mm256_or_si256(quote_lo, quote_hi);
            let q_mask = if _mm256_testz_si256(q_any, q_any) != 0 {
                0
            } else {
                u64::from(_mm256_movemask_epi8(quote_lo).cast_unsigned())
                    | (u64::from(_mm256_movemask_epi8(quote_hi).cast_unsigned()) << 32)
            };
            self.quotes[c].write(q_mask);
            quotes_or |= q_mask;
            let n_mask =
                u64::from(_mm256_movemask_epi8(nl_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(nl_hi).cast_unsigned()) << 32);
            self.newlines[c].write(n_mask);

            if WATCH_EMPTY {
                let s = d_mask | n_mask;
                no_empty &= (s & ((s << 1) | prev_special)) == 0;
                prev_special = s >> 63;
                extra_hit = _mm256_or_si256(
                    extra_hit,
                    _mm256_or_si256(_mm256_cmpeq_epi8(v0, v_extra), _mm256_cmpeq_epi8(v1, v_extra)),
                );
            } else if EXTRA == b'\r' {
                let cr_mask = u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v0, v_extra)).cast_unsigned())
                    | (u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v1, v_extra)).cast_unsigned()) << 32);
                strict_crlf &= ((cr_mask << 1) | prev_cr) == n_mask;
                prev_cr = cr_mask >> 63;
            } else if EXTRA != 0 {
                extra_hit = _mm256_or_si256(
                    extra_hit,
                    _mm256_or_si256(_mm256_cmpeq_epi8(v0, v_extra), _mm256_cmpeq_epi8(v1, v_extra)),
                );
            }
            c += 1;
        }
        self.delims[4].write(0);
        self.quotes[4].write(0);
        self.newlines[4].write(0);
        self.has_quotes = quotes_or != 0;
        let new_no_empty = WATCH_EMPTY && no_empty && _mm256_testz_si256(extra_hit, extra_hit) != 0;
        let new_strict_crlf = EXTRA == b'\r' && strict_crlf;
        let new_extra = if EXTRA != 0 && EXTRA != b'\r' && _mm256_testz_si256(extra_hit, extra_hit) != 0 {
            watched_byte
        } else {
            0
        };
        self.no_empty_cert_start = if new_no_empty {
            if contiguous && self.no_empty_fields {
                self.no_empty_cert_start
            } else {
                start
            }
        } else {
            usize::MAX
        };
        self.no_empty_fields = new_no_empty;
        self.extra_cert_start = if new_strict_crlf {
            if contiguous && self.strict_crlf {
                self.extra_cert_start
            } else {
                start
            }
        } else if new_extra != 0 {
            if contiguous && self.extra_byte == new_extra {
                self.extra_cert_start
            } else {
                start
            }
        } else {
            usize::MAX
        };
        self.extra_byte = new_extra;
        self.strict_crlf = new_strict_crlf;
        ascii_chunks
    }

    /// Refill the cache from a `64..256` byte tail at `start`, preserving
    /// `watch_byte` and `watch_empty` certifications across the final rows,
    /// and returning per-chunk ASCII certification bits valid only for this
    /// call's immutable borrow of `input`.
    ///
    /// # Safety
    /// Caller guarantees AVX2 is available and `64 <= input.len() - start < 256`.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn fill_tail<const DELIMITER: u8, const CERTIFY_ASCII: bool>(&mut self, input: &[u8], start: usize) -> u8 {
        match self.certification {
            PlainMaskCertification::None => {
                // SAFETY: caller guarantees AVX2 and `64 <= input.len() - start < 256`.
                unsafe { self.fill_tail_mode::<DELIMITER, CERTIFY_ASCII, 0, false>(input, start, 0) }
            }
            PlainMaskCertification::NoEmptyFields => {
                // SAFETY: caller guarantees AVX2 and `64 <= input.len() - start < 256`.
                unsafe { self.fill_tail_mode::<DELIMITER, CERTIFY_ASCII, 0, true>(input, start, 0) }
            }
            PlainMaskCertification::StrictCrLf => {
                // SAFETY: caller guarantees AVX2 and `64 <= input.len() - start < 256`.
                unsafe { self.fill_tail_mode::<DELIMITER, CERTIFY_ASCII, b'\r', false>(input, start, 0) }
            }
            PlainMaskCertification::AbsentByte(byte) => {
                // SAFETY: caller guarantees AVX2 and `64 <= input.len() - start < 256`.
                unsafe { self.fill_tail_mode::<DELIMITER, CERTIFY_ASCII, b'\\', false>(input, start, byte) }
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    #[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads accept arbitrary byte pointers")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    #[expect(
        clippy::too_many_lines,
        reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
    )]
    unsafe fn fill_tail_mode<const DELIMITER: u8, const CERTIFY_ASCII: bool, const EXTRA: u8, const WATCH_EMPTY: bool>(
        &mut self,
        input: &[u8],
        start: usize,
        watched_byte: u8,
    ) -> u8 {
        let rem = input.len() - start;
        let chunks = rem.div_ceil(64);
        // SAFETY: `start < input.len()`.
        let ptr = unsafe { input.as_ptr().add(start) };
        let v_delim = _mm256_set1_epi8(DELIMITER.cast_signed());
        let v_quote = _mm256_set1_epi8(b'"'.cast_signed());
        let v_nl = _mm256_set1_epi8(b'\n'.cast_signed());
        let v_extra = if EXTRA == b'\r' || WATCH_EMPTY {
            _mm256_set1_epi8(b'\r'.cast_signed())
        } else if EXTRA != 0 {
            _mm256_set1_epi8(watched_byte.cast_signed())
        } else {
            _mm256_setzero_si256()
        };

        let contiguous = self.buf_len != 0
            && self.buf_start + self.buf_len == start
            && self.input_ptr == input.as_ptr() as usize
            && self.input_len == input.len()
            && self.delimiter == DELIMITER;
        self.input_ptr = input.as_ptr() as usize;
        self.input_len = input.len();
        self.buf_start = start;
        self.buf_len = rem;
        self.delimiter = DELIMITER;
        let mut ascii_chunks: u8 = if CERTIFY_ASCII { 0x1F } else { 0 };
        let mut quotes_or = 0_u64;
        let mut extra_hit = _mm256_setzero_si256();
        let mut prev_cr: u64 = if EXTRA == b'\r' && start > 0 {
            // SAFETY: `start > 0` and `start < input.len()`.
            u64::from(unsafe { *input.get_unchecked(start - 1) } == b'\r')
        } else {
            0
        };
        let mut strict_crlf = true;
        let mut prev_special: u64 = if WATCH_EMPTY && start > 0 {
            // SAFETY: `start > 0` and `start < input.len()`.
            let prev = unsafe { *input.get_unchecked(start - 1) };
            u64::from(prev == DELIMITER || prev == b'\n')
        } else {
            1
        };
        let mut no_empty = true;

        let mut c = 0;
        while c < chunks {
            let offset = c << 6;
            let avail = rem - offset;
            // SAFETY: `offset < rem == input.len() - start`.
            let (v0, v1) = unsafe {
                let p = ptr.add(offset);
                if avail >= 64 {
                    (
                        _mm256_loadu_si256(p.cast::<__m256i>()),
                        _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
                    )
                } else {
                    load_padded_block_64(p, avail)
                }
            };
            if CERTIFY_ASCII && _mm256_movemask_epi8(_mm256_or_si256(v0, v1)) != 0 {
                ascii_chunks &= !(1_u8 << c);
            }
            let delim_lo = _mm256_cmpeq_epi8(v0, v_delim);
            let delim_hi = _mm256_cmpeq_epi8(v1, v_delim);
            let quote_lo = _mm256_cmpeq_epi8(v0, v_quote);
            let quote_hi = _mm256_cmpeq_epi8(v1, v_quote);
            let nl_lo = _mm256_cmpeq_epi8(v0, v_nl);
            let nl_hi = _mm256_cmpeq_epi8(v1, v_nl);

            let d_mask = u64::from(_mm256_movemask_epi8(delim_lo).cast_unsigned())
                | (u64::from(_mm256_movemask_epi8(delim_hi).cast_unsigned()) << 32);
            self.delims[c].write(d_mask);
            let q_any = _mm256_or_si256(quote_lo, quote_hi);
            let q_mask = if _mm256_testz_si256(q_any, q_any) != 0 {
                0
            } else {
                u64::from(_mm256_movemask_epi8(quote_lo).cast_unsigned())
                    | (u64::from(_mm256_movemask_epi8(quote_hi).cast_unsigned()) << 32)
            };
            self.quotes[c].write(q_mask);
            quotes_or |= q_mask;
            let n_mask =
                u64::from(_mm256_movemask_epi8(nl_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(nl_hi).cast_unsigned()) << 32);
            self.newlines[c].write(n_mask);

            if WATCH_EMPTY {
                let s = d_mask | n_mask;
                no_empty &= (s & ((s << 1) | prev_special)) == 0;
                prev_special = s >> 63;
                extra_hit = _mm256_or_si256(
                    extra_hit,
                    _mm256_or_si256(_mm256_cmpeq_epi8(v0, v_extra), _mm256_cmpeq_epi8(v1, v_extra)),
                );
            } else if EXTRA == b'\r' {
                let cr_mask = u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v0, v_extra)).cast_unsigned())
                    | (u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v1, v_extra)).cast_unsigned()) << 32);
                strict_crlf &= ((cr_mask << 1) | prev_cr) == n_mask;
                prev_cr = cr_mask >> 63;
            } else if EXTRA != 0 {
                extra_hit = _mm256_or_si256(
                    extra_hit,
                    _mm256_or_si256(_mm256_cmpeq_epi8(v0, v_extra), _mm256_cmpeq_epi8(v1, v_extra)),
                );
            }
            c += 1;
        }
        self.delims[chunks].write(0);
        self.quotes[chunks].write(0);
        self.newlines[chunks].write(0);
        self.has_quotes = quotes_or != 0;
        let new_no_empty = WATCH_EMPTY && no_empty && _mm256_testz_si256(extra_hit, extra_hit) != 0;
        let new_strict_crlf = EXTRA == b'\r' && strict_crlf;
        let new_extra = if EXTRA != 0 && EXTRA != b'\r' && _mm256_testz_si256(extra_hit, extra_hit) != 0 {
            watched_byte
        } else {
            0
        };
        self.no_empty_cert_start = if new_no_empty {
            if contiguous && self.no_empty_fields {
                self.no_empty_cert_start
            } else {
                start
            }
        } else {
            usize::MAX
        };
        self.no_empty_fields = new_no_empty;
        self.extra_cert_start = if new_strict_crlf {
            if contiguous && self.strict_crlf {
                self.extra_cert_start
            } else {
                start
            }
        } else if new_extra != 0 {
            if contiguous && self.extra_byte == new_extra {
                self.extra_cert_start
            } else {
                start
            }
        } else {
            usize::MAX
        };
        self.extra_byte = new_extra;
        self.strict_crlf = new_strict_crlf;
        ascii_chunks
    }
}

/// The longest record, line feed included, that the batched kernels parse
/// before they decline it.
///
/// The kernels check no resource limit. Their callers offer them a record only
/// under coseva's default limits, and a record this short cannot break those:
/// it holds fewer bytes than the field and record limits and fewer fields than
/// the field-count limit. Within that bound, a larger value lets longer plain
/// records stay on the vector path, and a smaller one caps the bytes a kernel
/// scans before a late decline, such as a quote or a missing line feed, makes
/// another parser scan them again. The default equals coseva's
/// `PLAIN_FRAME_BYTES`. `benches/tuning.rs` compares 2/4/8 KiB on plain
/// 16-field records; late quotes and malformed-record bailout costs are not
/// represented by that corpus.
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
const MAX_BATCHED_RECORD: usize = {
    #[cfg(any(test, feature = "benchmarking"))]
    {
        crate::tuning::threshold(option_env!("COSEVA_TUNE_MAX_BATCHED_RECORD"), 4096, 64, 8192, 64)
    }
    #[cfg(not(any(test, feature = "benchmarking")))]
    {
        4 * 1024
    }
};

/// Rejects, at compile time, a `DELIMITER` the kernels would misread as
/// structure: the zero that pads a short final block, the quote, or a
/// line-ending byte.
const fn assert_kernel_delimiter(delimiter: u8) {
    assert!(
        delimiter != 0 && delimiter != b'"' && delimiter != b'\n' && delimiter != b'\r',
        "a kernel delimiter must not be the zero padding byte, the quote, or a line-ending byte"
    );
}

/// Parse the leading quoted fields of a default-dialect record.
///
/// On `None`, `output` keeps whatever the kernel appended before it declined,
/// which can include the bytes of an unfinished field. The caller removes
/// that partial output.
#[inline(always)]
#[expect(clippy::inline_always, reason = "the wrapper must not add a call boundary in front of the parser")]
pub fn try_parse_default_quoted_prefix<const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
    max_record_bytes: usize,
    max_field_bytes: usize,
    max_fields: usize,
) -> Option<(usize, bool)> {
    try_parse_quoted_prefix::<b',', CHECK_FIELD_LIMIT>(input, output, max_record_bytes, max_field_bytes, max_fields)
}

/// Parse the leading quoted fields of a record whose dialect differs from the
/// default one only in `DELIMITER`.
///
/// On `None`, `output` keeps whatever the kernel appended before it declined,
/// which can include the bytes of an unfinished field. The caller removes
/// that partial output.
// gamma::skip(fn_value.some, reason = "mutation causes non-termination or unbounded resource use")
#[inline(never)]
#[cfg_attr(
    all(target_arch = "x86_64", target_feature = "sse2"),
    expect(
        clippy::cast_ptr_alignment,
        reason = "SSE2 unaligned loads and unaligned short copies accept arbitrary byte pointers"
    )
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
#[expect(
    clippy::too_many_lines,
    reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
)]
pub fn try_parse_quoted_prefix<const DELIMITER: u8, const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
    max_record_bytes: usize,
    max_field_bytes: usize,
    max_fields: usize,
) -> Option<(usize, bool)> {
    const {
        assert_kernel_delimiter(DELIMITER);
    }
    let len = input.len().min(max_record_bytes);
    if len == 0 {
        // #[gamma::skip(return_value.default, reason = "Option::default() is None, exactly the value already returned here")]
        return None;
    }
    let ptr = input.as_ptr();
    let (bytes, ends) = output.parts_mut();
    let mut bytes_len = bytes.len();
    let mut bytes_cap = bytes.capacity();
    let mut bytes_ptr = bytes.as_mut_ptr();
    let mut ends_len = ends.len();
    let mut ends_cap = ends.capacity();
    let mut ends_ptr = ends.as_mut_ptr();

    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    let v_quote = {
        // SAFETY: SSE2 is guaranteed on x86_64.
        unsafe { _mm_set1_epi8(b'"'.cast_signed()) }
    };

    let mut location: usize = 0;
    let result = loop {
        if location >= len {
            // #[gamma::skip(loop.break_value_default, reason = "Option::default() is None, exactly the value already returned here")]
            break None;
        }
        if input[location] != b'"' {
            break Some((location, false));
        }
        if ends_len >= max_fields {
            // #[gamma::skip(loop.break_value_default, reason = "Option::default() is None, exactly the value already returned here")]
            break None;
        }

        let mut field_bytes_left = max_field_bytes;
        let mut segment_start = location + 1;
        let mut cursor = segment_start;

        let field_done: Option<(usize, bool)> = loop {
            #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
            let at = {
                let mut found = None;
                while cursor + 16 <= len {
                    // SAFETY: `cursor + 16 <= len` and SSE2 is guaranteed on x86_64.
                    let mask = unsafe {
                        let v = _mm_loadu_si128(ptr.add(cursor).cast::<__m128i>());
                        _mm_movemask_epi8(_mm_cmpeq_epi8(v, v_quote)).cast_unsigned()
                    };
                    if mask != 0 {
                        found = Some(cursor + mask.trailing_zeros() as usize);
                        break;
                    }
                    cursor += 16;
                }
                if found.is_none() && cursor < len {
                    if len >= 16 {
                        let base = len - 16;
                        // SAFETY: `len >= 16` and `cursor >= base`.
                        let mask = unsafe {
                            let v = _mm_loadu_si128(ptr.add(base).cast::<__m128i>());
                            _mm_movemask_epi8(_mm_cmpeq_epi8(v, v_quote)).cast_unsigned()
                        } >> (cursor - base);
                        if mask != 0 {
                            found = Some(cursor + mask.trailing_zeros() as usize);
                        }
                    } else {
                        let mut p = cursor;
                        while p < len {
                            // SAFETY: `p < len`.
                            if unsafe { *ptr.add(p) } == b'"' {
                                found = Some(p);
                                break;
                            }
                            p += 1;
                        }
                    }
                }
                let Some(at) = found else {
                    break None;
                };
                at
            };
            #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
            let at = {
                // SAFETY: `cursor <= len`.
                let remaining = unsafe { input.get_unchecked(cursor..len) };
                let Some(rel) = find1_near(b'"', remaining) else {
                    // #[gamma::skip(loop.break_value_default, reason = "Option::default() is None, exactly the value already returned here")]
                    break None;
                };
                cursor + rel
            };

            let seg_len = at - segment_start;
            if consume_field_raw_bytes(&mut field_bytes_left, seg_len, CHECK_FIELD_LIMIT).is_break() {
                // #[gamma::skip(loop.break_value_default, reason = "Option::default() is None, exactly the value already returned here")]
                break None;
            }
            if bytes_cap - bytes_len < seg_len + 1 {
                // SAFETY: `bytes_len` initialized bytes; grow capacity before writing.
                // #[gamma::skip(call_result.default, reason = "default_after preserves this call and its unit result is already Default")]
                unsafe { reserve_packed_bytes(bytes, bytes_len, seg_len + 64) };
                bytes_cap = bytes.capacity();
                bytes_ptr = bytes.as_mut_ptr();
            }
            // SAFETY: `bytes_cap - bytes_len >= seg_len + 1`, `segment_start + seg_len <= len`,
            // and `ptr` (input) does not alias `bytes_ptr`.
            unsafe {
                crate::bytes::copy_short_nonoverlapping(ptr.add(segment_start), bytes_ptr.add(bytes_len), seg_len);
            }
            bytes_len += seg_len;

            let after_quote = at + 1;
            if after_quote < len && input[after_quote] == b'"' {
                if consume_field_raw_bytes(&mut field_bytes_left, 2, CHECK_FIELD_LIMIT).is_break() {
                    // #[gamma::skip(loop.break_value_default, reason = "Option::default() is None, exactly the value already returned here")]
                    break None;
                }
                // SAFETY: `bytes_cap - bytes_len >= 1` because we ensured `seg_len + 1` above.
                unsafe {
                    bytes_ptr.add(bytes_len).write(b'"');
                }
                bytes_len += 1;
                cursor = at + 2;
                segment_start = cursor;
                continue;
            }

            if ends_len == ends_cap {
                // SAFETY: `ends_len` initialized elements; grow capacity before writing.
                // #[gamma::skip(call_result.default, reason = "default_after preserves this call and its unit result is already Default")]
                unsafe { reserve_packed_ends(ends, ends_len, 16) };
                ends_cap = ends.capacity();
                ends_ptr = ends.as_mut_ptr();
            }
            // SAFETY: `ends_len < ends_cap`.
            unsafe {
                ends_ptr.add(ends_len).write(bytes_len);
            }
            ends_len += 1;

            if after_quote < len {
                let next_byte = input[after_quote];
                if next_byte == DELIMITER {
                    location = after_quote + 1;
                    // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "the offset of a false field_done result is discarded by Some((_, false)); location already holds the next field offset")]
                    break Some((0, false));
                }
                if next_byte == b'\n' {
                    break Some((after_quote + 1, true));
                }
                if next_byte == b'\r' && after_quote + 1 < len {
                    let followed_by_nl = input[after_quote + 1] == b'\n';
                    if followed_by_nl {
                        break Some((after_quote + 2, true));
                    }
                }
            }
            // #[gamma::skip(loop.break_value_default, reason = "Option::default() is None, exactly the value already returned here")]
            break None;
        };

        match field_done {
            Some((_, false)) => {}
            other => break other,
        }
    };

    // SAFETY: all bytes up to `bytes_len` and ends up to `ends_len` are initialized.
    unsafe {
        bytes.set_len(bytes_len);
        ends.set_len(ends_len);
    }
    result
}

/// Parse one default-dialect record that may mix quoted and unquoted fields
/// directly into `RecordStorage`.
///
/// Uses SIMD acceleration when supported by the target and input, and falls
/// back to the portable path otherwise. This is a comma-delimited wrapper
/// around [`try_parse_quoted_record`]: on `None`, `output` may contain partial
/// data and the caller must clear it before retrying or reusing it.
#[inline(always)]
#[expect(clippy::inline_always, reason = "the wrapper must not add a call boundary in front of the parser")]
pub fn try_parse_default_quoted_record<const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
    max_record_bytes: usize,
    max_field_bytes: usize,
    max_fields: usize,
) -> Option<(usize, bool)> {
    try_parse_quoted_record::<b',', CHECK_FIELD_LIMIT>(input, output, max_record_bytes, max_field_bytes, max_fields)
}

/// Parse one full record (mixing quoted and unquoted fields) into packed
/// `RecordStorage` 64 bytes at a time using AVX2 + CLMUL quote-parity + BMI2
/// byte packing.
///
/// Handles plain fields, quoted fields, interior quotes, and doubled `""`
/// escapes in a single pass. Returns `None` on malformed quote placement,
/// exceeded limits, or unterminated EOF so the caller truncates `output` and
/// falls back to the SSE2/scalar parser.
///
/// # Safety
///
/// The CPU must support AVX2, BMI1, BMI2, POPCNT, and PCLMULQDQ, and `len <= input.len()`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt,pclmulqdq")]
#[expect(
    clippy::cast_ptr_alignment,
    reason = "AVX2 unaligned loads and unaligned u64 writes accept arbitrary byte pointers"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
#[expect(
    clippy::too_many_lines,
    reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
)]
unsafe fn try_parse_quoted_record_x86_clmul<const DELIMITER: u8, const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    len: usize,
    output: &mut RecordStorage,
    max_field_bytes: usize,
    max_fields: usize,
) -> Option<(usize, bool)> {
    let (bytes, ends) = output.parts_mut();
    let mut bytes_len = bytes.len();
    let mut ends_len = ends.len();
    let input_ptr = input.as_ptr();

    let v_delim = _mm256_set1_epi8(DELIMITER.cast_signed());
    let v_quote = _mm256_set1_epi8(b'"'.cast_signed());
    let v_nl = _mm256_set1_epi8(b'\n'.cast_signed());

    let mut base = 0usize;
    let mut inside = 0_u64;
    let mut opening_allowed = 1_u64;
    let mut closing_pending = 0_u64;
    let mut raw_field_start = 0usize;
    let mut padded = MaybeUninit::<[u8; 64]>::uninit();

    loop {
        if base >= len {
            return None;
        }
        // Fast path inside long quoted fields (such as prose): scan 128 bytes
        // at a time for quotes only and copy directly until a quote appears.
        if inside != 0 && closing_pending == 0 {
            let mut bytes_cap = bytes.capacity();
            let mut bytes_ptr = bytes.as_mut_ptr();
            let mut advanced = false;
            while base + 128 <= len {
                // SAFETY: `base + 128 <= len <= input.len()`.
                let (v0, v1, v2, v3) = unsafe {
                    let p = input_ptr.add(base);
                    (
                        _mm256_loadu_si256(p.cast::<__m256i>()),
                        _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
                        _mm256_loadu_si256(p.add(64).cast::<__m256i>()),
                        _mm256_loadu_si256(p.add(96).cast::<__m256i>()),
                    )
                };
                let eq_q = _mm256_or_si256(
                    _mm256_or_si256(_mm256_cmpeq_epi8(v0, v_quote), _mm256_cmpeq_epi8(v1, v_quote)),
                    _mm256_or_si256(_mm256_cmpeq_epi8(v2, v_quote), _mm256_cmpeq_epi8(v3, v_quote)),
                );
                if _mm256_testz_si256(eq_q, eq_q) == 0 {
                    break;
                }
                if CHECK_FIELD_LIMIT && (base + 128) - raw_field_start > max_field_bytes {
                    return None;
                }
                if bytes_cap - bytes_len < 136 {
                    // SAFETY: first `bytes_len` bytes are initialized.
                    unsafe { reserve_packed_bytes(bytes, bytes_len, 512) };
                    bytes_cap = bytes.capacity();
                    bytes_ptr = bytes.as_mut_ptr();
                }
                // SAFETY: `bytes` has >= 136 spare bytes past `bytes_len`.
                unsafe {
                    let dst = bytes_ptr.add(bytes_len);
                    _mm256_storeu_si256(dst.cast::<__m256i>(), v0);
                    _mm256_storeu_si256(dst.add(32).cast::<__m256i>(), v1);
                    _mm256_storeu_si256(dst.add(64).cast::<__m256i>(), v2);
                    _mm256_storeu_si256(dst.add(96).cast::<__m256i>(), v3);
                }
                bytes_len += 128;
                base += 128;
                advanced = true;
            }
            while base + 64 <= len {
                // SAFETY: `base + 64 <= len <= input.len()`.
                let (v0, v1) = unsafe {
                    let p = input_ptr.add(base);
                    (
                        _mm256_loadu_si256(p.cast::<__m256i>()),
                        _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
                    )
                };
                let eq_q = _mm256_or_si256(_mm256_cmpeq_epi8(v0, v_quote), _mm256_cmpeq_epi8(v1, v_quote));
                if _mm256_testz_si256(eq_q, eq_q) == 0 {
                    break;
                }
                if CHECK_FIELD_LIMIT && (base + 64) - raw_field_start > max_field_bytes {
                    return None;
                }
                if bytes_cap - bytes_len < 72 {
                    // SAFETY: first `bytes_len` bytes are initialized.
                    unsafe { reserve_packed_bytes(bytes, bytes_len, 256) };
                    bytes_cap = bytes.capacity();
                    bytes_ptr = bytes.as_mut_ptr();
                }
                // SAFETY: `bytes` has >= 72 spare bytes past `bytes_len`.
                unsafe {
                    let dst = bytes_ptr.add(bytes_len);
                    _mm256_storeu_si256(dst.cast::<__m256i>(), v0);
                    _mm256_storeu_si256(dst.add(32).cast::<__m256i>(), v1);
                }
                bytes_len += 64;
                base += 64;
                advanced = true;
            }
            if advanced {
                opening_allowed = 0;
            }
            if base >= len {
                return None;
            }
        }
        let valid_len = (len - base).min(64);
        let (block_ptr, v0, v1) = if valid_len == 64 {
            // SAFETY: `base + 64 <= len <= input.len()`.
            unsafe {
                let p = input_ptr.add(base);
                (
                    p,
                    _mm256_loadu_si256(p.cast::<__m256i>()),
                    _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
                )
            }
        } else {
            let p = padded.as_mut_ptr().cast::<u8>();
            // SAFETY: `0 < valid_len < 64` and `base + valid_len <= input.len()`.
            unsafe {
                fill_padded_block_64(input_ptr.add(base), valid_len, p);
                (
                    p.cast_const(),
                    _mm256_loadu_si256(p.cast::<__m256i>()),
                    _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
                )
            }
        };

        let delim_lo = _mm256_cmpeq_epi8(v0, v_delim);
        let delim_hi = _mm256_cmpeq_epi8(v1, v_delim);
        let quote_lo = _mm256_cmpeq_epi8(v0, v_quote);
        let quote_hi = _mm256_cmpeq_epi8(v1, v_quote);
        let nl_lo = _mm256_cmpeq_epi8(v0, v_nl);
        let nl_hi = _mm256_cmpeq_epi8(v1, v_nl);

        let eq_q = _mm256_or_si256(quote_lo, quote_hi);
        if inside == 0 && closing_pending == 0 && _mm256_testz_si256(eq_q, eq_q) != 0 {
            let delimiters = u64::from(_mm256_movemask_epi8(delim_lo).cast_unsigned())
                | (u64::from(_mm256_movemask_epi8(delim_hi).cast_unsigned()) << 32);
            let newlines =
                u64::from(_mm256_movemask_epi8(nl_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(nl_hi).cast_unsigned()) << 32);
            let end_bit = newlines & newlines.wrapping_neg();
            let finish = end_bit != 0;
            if !finish && valid_len < 64 {
                return None;
            }
            let live = end_bit.wrapping_sub(1);
            let separators = delimiters & live;
            let rel_end = if finish { end_bit.trailing_zeros() as usize } else { 64 };
            let sep_count = separators.count_ones() as usize;
            // Every block either finishes a final field or leaves an open field
            // that will finish in a later block, so total fields are at least
            // `ends_len + sep_count + 1`.
            if sep_count >= max_fields.saturating_sub(ends_len) {
                return None;
            }
            if CHECK_FIELD_LIMIT {
                let mut s = separators;
                let mut fstart = raw_field_start;
                while s != 0 {
                    let fend = base + s.trailing_zeros() as usize;
                    if fend - fstart > max_field_bytes {
                        return None;
                    }
                    fstart = fend + 1;
                    s &= s - 1;
                }
                if finish {
                    if (base + rel_end) - fstart > max_field_bytes {
                        return None;
                    }
                } else {
                    raw_field_start = fstart;
                    if (base + 64) - raw_field_start > max_field_bytes {
                        return None;
                    }
                }
            }
            let mut removed = separators;
            if finish {
                if rel_end != 0 {
                    // SAFETY: `rel_end - 1 < 64` and `block_ptr` is valid for 64 bytes.
                    if unsafe { *block_ptr.add(rel_end - 1) } == b'\r' {
                        removed |= 1_u64 << (rel_end - 1);
                    }
                } else if base > 0 {
                    // SAFETY: `base > 0` and `base <= input.len()`, so `base - 1` is in bounds.
                    let prev_cr = unsafe { *input_ptr.add(base - 1) } == b'\r';
                    if prev_cr {
                        bytes_len -= 1;
                    }
                }
            }
            if bytes.capacity() - bytes_len < 72 {
                // SAFETY: first `bytes_len` bytes are initialized.
                unsafe { reserve_packed_bytes(bytes, bytes_len, 72) };
            }
            let needed_ends = separators.count_ones() as usize + usize::from(finish);
            if ends.capacity() - ends_len < needed_ends {
                // SAFETY: first `ends_len` elements are initialized.
                unsafe { reserve_packed_ends(ends, ends_len, needed_ends.max(8)) };
            }
            if !finish && separators == 0 {
                // SAFETY: `bytes` has >= 72 spare bytes past `bytes_len`.
                unsafe {
                    let dst = bytes.as_mut_ptr().add(bytes_len);
                    _mm256_storeu_si256(dst.cast::<__m256i>(), v0);
                    _mm256_storeu_si256(dst.add(32).cast::<__m256i>(), v1);
                }
                bytes_len += 64;
                opening_allowed = 0;
                base += 64;
                continue;
            }
            // SAFETY: CPU features are checked by the caller, `block_ptr` is
            // valid for 64 bytes, `bytes` has at least 72 spare bytes past
            // `bytes_len`, and `ends` has at least `needed_ends`
            // (`separators.count_ones() + usize::from(finish)`) spare entries
            // past `ends_len`.
            unsafe {
                append_packed_block_64(
                    block_ptr,
                    rel_end,
                    removed,
                    separators,
                    finish,
                    bytes,
                    &mut bytes_len,
                    ends,
                    &mut ends_len,
                );
            }
            if finish {
                // SAFETY: `bytes_len` and `ends_len` elements are initialized.
                unsafe {
                    bytes.set_len(bytes_len);
                    ends.set_len(ends_len);
                }
                return Some((base + rel_end + 1, true));
            }
            opening_allowed = separators >> 63;
            base += 64;
            continue;
        }

        let delimiters =
            u64::from(_mm256_movemask_epi8(delim_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(delim_hi).cast_unsigned()) << 32);
        let quotes =
            u64::from(_mm256_movemask_epi8(quote_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(quote_hi).cast_unsigned()) << 32);
        let newlines =
            u64::from(_mm256_movemask_epi8(nl_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(nl_hi).cast_unsigned()) << 32);

        // SAFETY: caller guarantees PCLMULQDQ support.
        let parity = unsafe { quote_parity_clmul(quotes) } ^ inside;
        let next_inside = 0_u64.wrapping_sub(parity >> 63);
        let ends_mask = newlines & !parity;
        let end_bit = ends_mask & ends_mask.wrapping_neg();
        let finish = end_bit != 0;
        if !finish && valid_len < 64 {
            return None;
        }
        let live = end_bit.wrapping_sub(1);
        let separators = delimiters & !parity & live;
        let opening = quotes & parity & live;
        let closing = quotes & !parity & live;
        let rel_end = if finish { end_bit.trailing_zeros() as usize } else { 64 };

        let carriage_return_in_block = finish
            && rel_end != 0
            // SAFETY: `rel_end - 1 < 64` and `block_ptr` is valid for 64 bytes.
            && unsafe { *block_ptr.add(rel_end - 1) } == b'\r';
        let followers = separators | opening | end_bit | ((end_bit >> 1) * u64::from(carriage_return_in_block));
        if opening & !((separators | closing) << 1 | opening_allowed) != 0
            || closing & !(followers >> 1) & (u64::MAX >> 1) != 0
            || closing_pending & !followers != 0
        {
            return None;
        }

        let sep_count = separators.count_ones() as usize;
        if sep_count >= max_fields.saturating_sub(ends_len) {
            return None;
        }
        if CHECK_FIELD_LIMIT {
            let mut s = separators;
            let mut fstart = raw_field_start;
            while s != 0 {
                let fend = base + s.trailing_zeros() as usize;
                if fend - fstart > max_field_bytes {
                    return None;
                }
                fstart = fend + 1;
                s &= s - 1;
            }
            if finish {
                if (base + rel_end) - fstart > max_field_bytes {
                    return None;
                }
            } else {
                raw_field_start = fstart;
                if (base + 64) - raw_field_start > max_field_bytes {
                    return None;
                }
            }
        }

        if finish && rel_end == 0 && base > 0 {
            // SAFETY: `base - 1 < len <= input.len()`.
            if unsafe { *input_ptr.add(base - 1) } == b'\r' {
                bytes_len -= 1;
            }
        }

        let doubled_quotes = closing & (opening >> 1);
        let keep_quote = (doubled_quotes << 1) | (closing_pending & opening);
        let mut removed = separators | closing | (opening & !keep_quote);
        if carriage_return_in_block {
            removed |= end_bit >> 1;
        }

        if bytes.capacity() - bytes_len < 72 {
            // SAFETY: first `bytes_len` bytes are initialized.
            unsafe { reserve_packed_bytes(bytes, bytes_len, 72) };
        }
        let needed_ends = separators.count_ones() as usize + usize::from(finish);
        if ends.capacity() - ends_len < needed_ends {
            // SAFETY: first `ends_len` elements are initialized.
            unsafe { reserve_packed_ends(ends, ends_len, needed_ends.max(8)) };
        }

        let base_out = bytes_len;
        if removed == 0 {
            if rel_end == 64 {
                // SAFETY: `bytes` has >= 72 spare bytes past `base_out`.
                unsafe {
                    let dst = bytes.as_mut_ptr().add(base_out);
                    _mm256_storeu_si256(dst.cast::<__m256i>(), v0);
                    _mm256_storeu_si256(dst.add(32).cast::<__m256i>(), v1);
                }
                bytes_len = base_out + 64;
            } else {
                let mut offset = 0usize;
                // SAFETY: `block_ptr` has 64 readable bytes and `bytes` has >= 72 spare.
                unsafe {
                    let dst = bytes.as_mut_ptr().add(base_out);
                    while offset < rel_end {
                        let word = block_ptr.add(offset).cast::<u64>().read_unaligned();
                        dst.add(offset).cast::<u64>().write_unaligned(word);
                        offset += 8;
                    }
                }
                bytes_len = base_out + rel_end;
            }
        } else {
            let mut rem = if rel_end < 64 { removed | (!0_u64 << rel_end) } else { removed };
            let mut offset = 0usize;
            // SAFETY: `block_ptr` has 64 readable bytes and `bytes` has >= 72 spare.
            unsafe {
                let mut dst = bytes.as_mut_ptr().add(base_out);
                if rel_end >= 32 && (rem & u64::from(u32::MAX)) == 0 {
                    _mm256_storeu_si256(dst.cast::<__m256i>(), v0);
                    dst = dst.add(32);
                    rem >>= 32;
                    offset = 32;
                }
                while offset < rel_end {
                    if offset == 32 && rel_end == 64 && rem == 0 {
                        _mm256_storeu_si256(dst.cast::<__m256i>(), v1);
                        dst = dst.add(32);
                        break;
                    }
                    #[expect(clippy::cast_possible_truncation, reason = "extracts low 8-bit lane mask")]
                    let r = rem as u8;
                    let word = block_ptr.add(offset).cast::<u64>().read_unaligned();
                    if r == 0 {
                        dst.cast::<u64>().write_unaligned(word);
                        dst = dst.add(8);
                    } else {
                        let packed = pack_bytes_bmi2(word, r);
                        dst.cast::<u64>().write_unaligned(packed);
                        dst = dst.add(8 - r.count_ones() as usize);
                    }
                    rem >>= 8;
                    offset += 8;
                }
                bytes_len = dst.offset_from_unsigned(bytes.as_ptr());
            }
        }

        let keep_mask = !removed;
        let mut seps = separators;
        // SAFETY: `ends` has >= `needed_ends` spare slots past `ends_len`.
        unsafe {
            let mut ends_ptr = ends.as_mut_ptr().add(ends_len);
            while seps & seps.wrapping_sub(1) != 0 {
                let b0 = seps & seps.wrapping_neg();
                seps &= seps - 1;
                let b1 = seps & seps.wrapping_neg();
                seps &= seps - 1;
                let k0 = (keep_mask & b0.wrapping_sub(1)).count_ones() as usize;
                let k1 = (keep_mask & b1.wrapping_sub(1)).count_ones() as usize;
                ends_ptr.write(base_out + k0);
                ends_ptr.add(1).write(base_out + k1);
                ends_ptr = ends_ptr.add(2);
            }
            if seps != 0 {
                let sep_bit = seps & seps.wrapping_neg();
                let kept_before = (keep_mask & sep_bit.wrapping_sub(1)).count_ones() as usize;
                ends_ptr.write(base_out + kept_before);
                ends_ptr = ends_ptr.add(1);
            }
            if finish {
                ends_ptr.write(bytes_len);
                ends_ptr = ends_ptr.add(1);
            }
            ends_len = ends_ptr.offset_from_unsigned(ends.as_mut_ptr());
        }

        if finish {
            // SAFETY: `bytes_len` and `ends_len` elements are initialized.
            unsafe {
                bytes.set_len(bytes_len);
                ends.set_len(ends_len);
            }
            return Some((base + rel_end + 1, true));
        }

        inside = next_inside;
        opening_allowed = (separators | closing) >> 63;
        closing_pending = closing >> 63;
        base += 64;
    }
}

/// Parses one full record mixing quoted and unquoted fields for a custom
/// `DELIMITER`.
///
/// Writes directly into the packed storage buffers without falling back to the
/// structural block scanner. On `None`, `output` may contain partial output
/// that the caller clears.
#[inline(never)]
pub fn try_parse_quoted_record<const DELIMITER: u8, const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
    max_record_bytes: usize,
    max_field_bytes: usize,
    max_fields: usize,
) -> Option<(usize, bool)> {
    const {
        assert_kernel_delimiter(DELIMITER);
    }
    #[cfg(target_arch = "x86_64")]
    {
        let len = input.len().min(max_record_bytes);
        if len >= 128 && x86_has_all(X86_FEAT_AVX2 | X86_FEAT_BMI1 | X86_FEAT_BMI2 | X86_FEAT_POPCNT | X86_FEAT_PCLMULQDQ) {
            let orig_bytes_len = output.bytes_len();
            let orig_ends_len = output.len();
            // SAFETY: `x86_has_all` proved AVX2, BMI1, BMI2, POPCNT, and PCLMULQDQ.
            if let Some(parsed) = unsafe {
                try_parse_quoted_record_x86_clmul::<DELIMITER, CHECK_FIELD_LIMIT>(input, len, output, max_field_bytes, max_fields)
            } {
                return Some(parsed);
            }
            output.truncate_storage(orig_ends_len, orig_bytes_len);
        }
    }

    try_parse_quoted_record_portable::<DELIMITER, CHECK_FIELD_LIMIT>(input, output, max_record_bytes, max_field_bytes, max_fields)
}

#[inline(never)]
#[cfg_attr(
    all(target_arch = "x86_64", target_feature = "sse2"),
    expect(
        clippy::cast_ptr_alignment,
        reason = "SSE2 unaligned loads and unaligned short copies accept arbitrary byte pointers"
    )
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
#[expect(
    clippy::too_many_lines,
    reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
)]
fn try_parse_quoted_record_portable<const DELIMITER: u8, const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
    max_record_bytes: usize,
    max_field_bytes: usize,
    max_fields: usize,
) -> Option<(usize, bool)> {
    let len = input.len().min(max_record_bytes);
    if len == 0 {
        // #[gamma::skip(return_value.default, reason = "Option::default() is None, exactly the value already returned here")]
        return None;
    }
    let ptr = input.as_ptr();

    let (bytes, ends) = output.parts_mut();
    let mut bytes_len = bytes.len();
    let mut bytes_cap = bytes.capacity();
    if bytes_cap == 0 {
        bytes.reserve(len.min(128));
        bytes_cap = bytes.capacity();
    }
    let mut bytes_ptr = bytes.as_mut_ptr();
    let mut ends_len = ends.len();
    let mut ends_cap = ends.capacity();
    let mut ends_ptr = ends.as_mut_ptr();

    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    let (v_quote, v_delim, v_nl) = {
        // SAFETY: SSE2 is guaranteed on x86_64.
        unsafe {
            (
                _mm_set1_epi8(b'"'.cast_signed()),
                _mm_set1_epi8(DELIMITER.cast_signed()),
                _mm_set1_epi8(b'\n'.cast_signed()),
            )
        }
    };

    let mut location: usize = 0;
    let result = loop {
        if location >= len {
            // #[gamma::skip(loop.break_value_default, reason = "Option::default() is None, exactly the value already returned here")]
            break None;
        }
        if input[location] == b'"' {
            if ends_len >= max_fields {
                // #[gamma::skip(loop.break_value_default, reason = "Option::default() is None, exactly the value already returned here")]
                break None;
            }
            let mut field_bytes_left = max_field_bytes;
            let mut segment_start = location + 1;
            let mut cursor = segment_start;

            let field_done: Option<(usize, bool)> = loop {
                #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
                let at = {
                    let mut found = None;
                    while cursor + 16 <= len {
                        // SAFETY: `cursor + 16 <= len` and SSE2 is guaranteed on x86_64.
                        let mask = unsafe {
                            let v = _mm_loadu_si128(ptr.add(cursor).cast::<__m128i>());
                            _mm_movemask_epi8(_mm_cmpeq_epi8(v, v_quote)).cast_unsigned()
                        };
                        if mask != 0 {
                            found = Some(cursor + mask.trailing_zeros() as usize);
                            break;
                        }
                        cursor += 16;
                    }
                    if found.is_none() && cursor < len {
                        if len >= 16 {
                            let base = len - 16;
                            // SAFETY: `len >= 16` and `cursor >= base`.
                            let mask = unsafe {
                                let v = _mm_loadu_si128(ptr.add(base).cast::<__m128i>());
                                _mm_movemask_epi8(_mm_cmpeq_epi8(v, v_quote)).cast_unsigned()
                            } >> (cursor - base);
                            if mask != 0 {
                                found = Some(cursor + mask.trailing_zeros() as usize);
                            }
                        } else {
                            let mut p = cursor;
                            while p < len {
                                // SAFETY: `p < len`.
                                if unsafe { *ptr.add(p) } == b'"' {
                                    found = Some(p);
                                    break;
                                }
                                p += 1;
                            }
                        }
                    }
                    let Some(at) = found else {
                        break None;
                    };
                    at
                };
                #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
                let at = {
                    // SAFETY: `cursor <= len`.
                    let remaining = unsafe { input.get_unchecked(cursor..len) };
                    let Some(rel) = find1_near(b'"', remaining) else {
                        // #[gamma::skip(loop.break_value_default, reason = "Option::default() is None, exactly the value already returned here")]
                        break None;
                    };
                    cursor + rel
                };

                let seg_len = at - segment_start;
                if consume_field_raw_bytes(&mut field_bytes_left, seg_len, CHECK_FIELD_LIMIT).is_break() {
                    // #[gamma::skip(loop.break_value_default, reason = "Option::default() is None, exactly the value already returned here")]
                    break None;
                }
                if bytes_cap - bytes_len < seg_len + 1 {
                    // SAFETY: `bytes_len` initialized bytes; grow capacity before writing.
                    // #[gamma::skip(call_result.default, reason = "default_after preserves this call and its unit result is already Default")]
                    unsafe { reserve_packed_bytes(bytes, bytes_len, seg_len + 64) };
                    bytes_cap = bytes.capacity();
                    bytes_ptr = bytes.as_mut_ptr();
                }
                // SAFETY: `bytes_cap - bytes_len >= seg_len + 1`, `segment_start + seg_len <= len`,
                // and `ptr` does not alias `bytes_ptr`.
                unsafe {
                    crate::bytes::copy_short_nonoverlapping(ptr.add(segment_start), bytes_ptr.add(bytes_len), seg_len);
                }
                bytes_len += seg_len;

                let after_quote = at + 1;
                if after_quote < len && input[after_quote] == b'"' {
                    if consume_field_raw_bytes(&mut field_bytes_left, 2, CHECK_FIELD_LIMIT).is_break() {
                        // #[gamma::skip(loop.break_value_default, reason = "Option::default() is None, exactly the value already returned here")]
                        break None;
                    }
                    // SAFETY: `bytes_cap - bytes_len >= 1`.
                    unsafe {
                        bytes_ptr.add(bytes_len).write(b'"');
                    }
                    bytes_len += 1;
                    // #[gamma::skip(literal.int_to_zero, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    // #[gamma::skip(stmt.delete_assign, tag = "outofmem", reason = "written by cargo gamma suppress 2026-12-11")]
                    cursor = at + 2;
                    segment_start = cursor;
                    continue;
                }

                if ends_len == ends_cap {
                    // SAFETY: `ends_len` initialized elements; grow capacity before writing.
                    // #[gamma::skip(call_result.default, reason = "default_after preserves this call and its unit result is already Default")]
                    unsafe { reserve_packed_ends(ends, ends_len, 16) };
                    ends_cap = ends.capacity();
                    ends_ptr = ends.as_mut_ptr();
                }
                // SAFETY: `ends_len < ends_cap`.
                unsafe {
                    ends_ptr.add(ends_len).write(bytes_len);
                }
                ends_len += 1;

                if after_quote < len {
                    let next_byte = input[after_quote];
                    if next_byte == DELIMITER {
                        location = after_quote + 1;
                        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "the offset of a false field_done result is discarded by Some((_, false)); location already holds the next field offset")]
                        break Some((0, false));
                    }
                    if next_byte == b'\n' {
                        break Some((after_quote + 1, true));
                    }
                    if next_byte == b'\r' && after_quote + 1 < len {
                        let followed_by_nl = input[after_quote + 1] == b'\n';
                        if followed_by_nl {
                            // #[gamma::skip(literal.bool_flip, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                            break Some((after_quote + 2, true));
                        }
                    }
                }
                // #[gamma::skip(loop.break_value_default, reason = "Option::default() is None, exactly the value already returned here")]
                break None;
            };

            match field_done {
                Some((_, false)) => continue,
                other => break other,
            }
        }

        #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
        if !CHECK_FIELD_LIMIT && location + 16 <= len {
            // Fast multi-field plain-run drain: one 16B SSE2 load can classify
            // and emit multiple consecutive short unquoted fields at once.
            // SAFETY: `location + 16 <= len` and SSE2 is guaranteed on x86_64.
            let (d_mask, q_mask, n_mask) = unsafe {
                let v = _mm_loadu_si128(ptr.add(location).cast::<__m128i>());
                (
                    _mm_movemask_epi8(_mm_cmpeq_epi8(v, v_delim)).cast_unsigned(),
                    _mm_movemask_epi8(_mm_cmpeq_epi8(v, v_quote)).cast_unsigned(),
                    _mm_movemask_epi8(_mm_cmpeq_epi8(v, v_nl)).cast_unsigned(),
                )
            };
            let any = d_mask | q_mask | n_mask;
            if any != 0 {
                let qn = q_mask | n_mask;
                let first_qn = qn.trailing_zeros();
                let mut seps = if first_qn < 16 {
                    d_mask & ((1_u32 << first_qn) - 1)
                } else {
                    d_mask
                };
                if seps != 0 {
                    let finishes_record = first_qn < 16 && (n_mask & (1_u32 << first_qn)) != 0;
                    let sep_count = seps.count_ones() as usize;
                    if sep_count >= max_fields.saturating_sub(ends_len) {
                        break None;
                    }
                    if bytes_cap - bytes_len < 16 {
                        // SAFETY: `bytes_len` initialized bytes.
                        unsafe { reserve_packed_bytes(bytes, bytes_len, 64) };
                        bytes_cap = bytes.capacity();
                        bytes_ptr = bytes.as_mut_ptr();
                    }
                    let needed_ends = sep_count + usize::from(finishes_record);
                    if ends_cap - ends_len < needed_ends {
                        // SAFETY: `ends_len` initialized elements.
                        unsafe { reserve_packed_ends(ends, ends_len, needed_ends.max(32)) };
                        ends_cap = ends.capacity();
                        ends_ptr = ends.as_mut_ptr();
                    }
                    let base_loc = location;
                    let mut rel_start = 0usize;
                    while seps != 0 {
                        let rel_d = seps.trailing_zeros() as usize;
                        seps &= seps - 1;
                        let flen = rel_d - rel_start;
                        // SAFETY: `bytes_cap - bytes_len >= 16 >= flen`, `ends_len < ends_cap`,
                        // and `base_loc + rel_d < len`.
                        unsafe {
                            crate::bytes::copy_short_nonoverlapping(ptr.add(base_loc + rel_start), bytes_ptr.add(bytes_len), flen);
                            bytes_len += flen;
                            ends_ptr.add(ends_len).write(bytes_len);
                        }
                        ends_len += 1;
                        rel_start = rel_d + 1;
                    }
                    location = base_loc + rel_start;
                    if first_qn < 16 {
                        let rel_qn = first_qn as usize;
                        if finishes_record {
                            // Newline before any quote inside the same 16B block.
                            let mut rel_end = rel_qn;
                            if rel_end > rel_start
                                // SAFETY: `base_loc + rel_end - 1 < len`.
                                && unsafe { *ptr.add(base_loc + rel_end - 1) } == b'\r'
                            {
                                rel_end -= 1;
                            }
                            let flen = rel_end - rel_start;
                            // SAFETY: `bytes_cap - bytes_len >= 16 >= flen` and `ends_len < ends_cap`.
                            unsafe {
                                crate::bytes::copy_short_nonoverlapping(ptr.add(base_loc + rel_start), bytes_ptr.add(bytes_len), flen);
                                bytes_len += flen;
                                ends_ptr.add(ends_len).write(bytes_len);
                            }
                            ends_len += 1;
                            break Some((base_loc + rel_qn + 1, true));
                        }
                        if rel_qn == rel_start {
                            continue;
                        }
                        break None;
                    }
                    continue;
                }
            }
        }

        #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
        let at = {
            use core::arch::x86_64::_mm_or_si128;
            let mut cursor = location;
            let mut found = None;
            while cursor + 16 <= len {
                // SAFETY: `cursor + 16 <= len` and SSE2 is guaranteed on x86_64.
                let mask = unsafe {
                    let v = _mm_loadu_si128(ptr.add(cursor).cast::<__m128i>());
                    let eq = _mm_or_si128(
                        _mm_or_si128(_mm_cmpeq_epi8(v, v_delim), _mm_cmpeq_epi8(v, v_nl)),
                        _mm_cmpeq_epi8(v, v_quote),
                    );
                    _mm_movemask_epi8(eq).cast_unsigned()
                };
                if mask != 0 {
                    found = Some(cursor + mask.trailing_zeros() as usize);
                    break;
                }
                cursor += 16;
            }
            if found.is_none() && cursor < len {
                if len >= 16 {
                    let base = len - 16;
                    // SAFETY: `len >= 16` and `cursor >= base`.
                    let mask = unsafe {
                        let v = _mm_loadu_si128(ptr.add(base).cast::<__m128i>());
                        let eq = _mm_or_si128(
                            _mm_or_si128(_mm_cmpeq_epi8(v, v_delim), _mm_cmpeq_epi8(v, v_nl)),
                            _mm_cmpeq_epi8(v, v_quote),
                        );
                        _mm_movemask_epi8(eq).cast_unsigned()
                    } >> (cursor - base);
                    if mask != 0 {
                        found = Some(cursor + mask.trailing_zeros() as usize);
                    }
                } else {
                    let mut p = cursor;
                    while p < len {
                        // SAFETY: `p < len`.
                        let b = unsafe { *ptr.add(p) };
                        if b == DELIMITER || b == b'\n' || b == b'"' {
                            found = Some(p);
                            break;
                        }
                        p += 1;
                    }
                }
            }
            let Some(at) = found else {
                break None;
            };
            at
        };
        #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
        let at = {
            // SAFETY: `location <= len`.
            let remaining = unsafe { input.get_unchecked(location..len) };
            let Some(rel) = find3_near(DELIMITER, b'"', b'\n', remaining) else {
                // #[gamma::skip(loop.break_value_default, reason = "Option::default() is None, exactly the value already returned here")]
                break None;
            };
            location + rel
        };

        let byte = input[at];
        if byte == b'"' {
            // #[gamma::skip(loop.break_value_default, reason = "Option::default() is None, exactly the value already returned here")]
            break None;
        }
        let is_nl = byte == b'\n';
        let field_end = if is_nl && at > location && input[at - 1] == b'\r' {
            at - 1
        } else {
            at
        };
        let flen = field_end - location;
        if CHECK_FIELD_LIMIT && flen > max_field_bytes {
            // #[gamma::skip(loop.break_value_default, reason = "Option::default() is None, exactly the value already returned here")]
            break None;
        }
        if ends_len >= max_fields {
            // #[gamma::skip(loop.break_value_default, reason = "Option::default() is None, exactly the value already returned here")]
            break None;
        }
        if bytes_cap - bytes_len < flen {
            // SAFETY: `bytes_len` initialized bytes; grow capacity before writing.
            // #[gamma::skip(call_result.default, reason = "default_after preserves this call and its unit result is already Default")]
            unsafe { reserve_packed_bytes(bytes, bytes_len, flen + 64) };
            bytes_cap = bytes.capacity();
            bytes_ptr = bytes.as_mut_ptr();
        }
        // SAFETY: `bytes_cap - bytes_len >= flen`, `location + flen <= len`,
        // and `ptr` does not alias `bytes_ptr`.
        unsafe {
            crate::bytes::copy_short_nonoverlapping(ptr.add(location), bytes_ptr.add(bytes_len), flen);
        }
        bytes_len += flen;
        if ends_len == ends_cap {
            // SAFETY: `ends_len` initialized elements; grow capacity before writing.
            // #[gamma::skip(call_result.default, reason = "default_after preserves this call and its unit result is already Default")]
            unsafe { reserve_packed_ends(ends, ends_len, 16) };
            ends_cap = ends.capacity();
            ends_ptr = ends.as_mut_ptr();
        }
        #[cfg(test)]
        assert!(ends_len < ends.capacity());
        // SAFETY: `ends_len < ends_cap`.
        unsafe {
            ends_ptr.add(ends_len).write(bytes_len);
        }
        ends_len += 1;

        if is_nl {
            break Some((at + 1, true));
        }
        location = at + 1;
    };

    // SAFETY: all bytes up to `bytes_len` and ends up to `ends_len` are initialized.
    unsafe {
        bytes.set_len(bytes_len);
        ends.set_len(ends_len);
    }
    result
}

/// Parse one default-dialect record into owned buffers.
///
/// On `None`, `output` keeps whatever the kernel appended before it declined,
/// which can include the bytes of an unfinished field. The caller removes
/// that partial output.
#[inline(always)]
#[expect(clippy::inline_always, reason = "the default record parser is the primary owned hot path")]
pub fn try_parse_default_record<const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
    max_record_bytes: usize,
    max_field_bytes: usize,
    max_fields: usize,
) -> Option<usize> {
    try_parse_record::<b',', CHECK_FIELD_LIMIT>(input, output, max_record_bytes, max_field_bytes, max_fields)
}

/// Parse one record whose dialect differs from the default one only in
/// `DELIMITER` into owned buffers.
///
/// On `None`, `output` keeps whatever the kernel appended before it declined,
/// which can include the bytes of an unfinished field. The caller removes
/// that partial output.
#[inline(always)]
#[expect(clippy::inline_always, reason = "the default record parser is the primary owned hot path")]
pub fn try_parse_record<const DELIMITER: u8, const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
    max_record_bytes: usize,
    max_field_bytes: usize,
    max_fields: usize,
) -> Option<usize> {
    const {
        assert_kernel_delimiter(DELIMITER);
    }
    let (bytes, ends) = output.parts_mut();
    let scan_end = input.len().min(max_record_bytes);
    let input = &input[..scan_end];
    let mut location = 0;
    loop {
        let &first = input.get(location)?;
        if ends.len() >= max_fields {
            // #[gamma::skip(return_value.default, reason = "Option::default() is None, exactly the value already returned here")]
            return None;
        }
        if first == b'"' {
            let mut field_bytes_left = max_field_bytes;
            let mut segment_start = location + 1;
            let mut cursor = segment_start;
            loop {
                // The slicing in this parser and in the two prefix parsers is
                // unchecked because indexing measured slower: checked slicing
                // at all their sites cost 1.8% on matrix_byte_record
                // byte_record_slice/quoted (3,128,091 to 3,183,343 Ir) and
                // 2.3% on prose (590,153 to 603,548 Ir).
                // SAFETY: `location` was read above, and each cursor comes
                // from an in-bounds quote plus one or two bytes.
                let remaining = unsafe { input.get_unchecked(cursor..) };
                let at = cursor + find1_near(b'"', remaining)?;
                // SAFETY: the search result is inside `remaining`.
                let segment = unsafe { input.get_unchecked(segment_start..at) };
                if consume_field_raw_bytes(&mut field_bytes_left, segment.len(), CHECK_FIELD_LIMIT).is_break() {
                    // #[gamma::skip(return_value.default, reason = "Option::default() is None, exactly the value already returned here")]
                    return None;
                }
                // #[gamma::skip(call_result.default, reason = "default_after preserves this append and its unit result is already Default")]
                append_segment(bytes, segment);
                if input.get(at + 1) == Some(&b'"') {
                    if consume_field_raw_bytes(&mut field_bytes_left, 2, CHECK_FIELD_LIMIT).is_break() {
                        // #[gamma::skip(return_value.default, reason = "Option::default() is None, exactly the value already returned here")]
                        return None;
                    }
                    bytes.push(b'"');
                    // gamma::skip(stmt.delete_assign, reason = "mutation causes non-termination or unbounded resource use")
                    // gamma::skip(arith.add_to_sub, reason = "mutation causes non-termination or unbounded resource use")
                    // gamma::skip(literal.int_to_zero, reason = "mutation causes non-termination or unbounded resource use")
                    cursor = at + 2;
                    segment_start = cursor;
                    // gamma::skip(loop.continue_to_break, reason = "mutation causes non-termination or unbounded resource use")
                    // #[gamma::skip(loop.continue_to_break, reason = "interrupted campaign: timeout or out of memory")]
                    continue;
                }
                ends.push(bytes.len());
                let after_quote = at + 1;
                match input.get(after_quote) {
                    Some(&byte) if byte == DELIMITER => {
                        location = after_quote + 1;
                        break;
                    }
                    Some(b'\n') => return Some(after_quote + 1),
                    Some(b'\r') if input.get(after_quote + 1) == Some(&b'\n') => {
                        return Some(after_quote + 2);
                    }
                    // #[gamma::skip(return_value.default, reason = "Option::default() is None, exactly the value already returned here")]
                    _ => return None,
                }
            }
        } else {
            // SAFETY: `location` names `first`, read above.
            let remaining = unsafe { input.get_unchecked(location..) };
            let at = location + find3_near(DELIMITER, b'"', b'\n', remaining)?;
            // SAFETY: the search result is inside `remaining`.
            let byte = unsafe { *input.get_unchecked(at) };
            if byte == b'"' {
                // #[gamma::skip(return_value.default, reason = "Option::default() is None, exactly the value already returned here")]
                return None;
            }
            let field_end = if byte == b'\n'
                && at > location
                // SAFETY: `at > location` and the search proved `at` in bounds.
                && {
                    #[cfg(test)]
                    assert!(at > 0, "a CR lookbehind needs a preceding input byte");
                    // SAFETY: the preceding guards prove this byte is in the input.
                    (unsafe { *input.get_unchecked(at - 1) }) == b'\r'
                } {
                at - 1
            } else {
                at
            };
            // SAFETY: `location <= field_end <= at < input.len()`.
            let segment = unsafe { input.get_unchecked(location..field_end) };
            if CHECK_FIELD_LIMIT && segment.len() > max_field_bytes {
                // #[gamma::skip(return_value.default, reason = "Option::default() is None, exactly the value already returned here")]
                return None;
            }
            // #[gamma::skip(call_result.default, reason = "default_after preserves this append and its unit result is already Default")]
            append_segment(bytes, segment);
            ends.push(bytes.len());
            location = at + 1;
            if byte == b'\n' {
                return Some(location);
            }
        }
    }
}

/// Whether the packed default-dialect materializer is available.
#[cfg(target_arch = "x86_64")]
#[inline]
#[must_use]
pub fn default_plain_packed_available() -> bool {
    packed_features_available(avx2_available(), bmi2_available())
}

#[cfg(target_arch = "x86_64")]
const fn packed_features_available(avx2: bool, bmi2: bool) -> bool {
    matches!((avx2, bmi2), (true, true))
}

#[cold]
#[inline(never)]
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn no_simd_option<T>() -> Option<T> {
    None
}

/// Why the plain borrowed kernel left a record to another parser.
///
/// Word-sized so `Result<usize, PlainDecline>` returns in two registers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum PlainDecline {
    /// The record holds a quote.
    Quote,
    /// No SIMD, no line feed before the end of the input, or a record longer
    /// than the batched limit.
    Other,
}

#[cold]
#[inline(never)]
#[cfg(target_arch = "x86_64")]
fn no_simd_plain() -> Result<usize, PlainDecline> {
    Err(PlainDecline::Other)
}

// gamma::skip(fn_value.ok, reason = "mutation causes non-termination or unbounded resource use")
/// Parse one plain borrowed record with SIMD delimiter masks.
///
/// Returns the bytes consumed through the line feed. The storage is left
/// unchanged on a decline.
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
pub fn try_parse_default_borrowed_plain<const DELIMITER: u8>(
    input: &[u8],
    record_start: usize,
    spans: &mut SpanStorage,
) -> Result<usize, PlainDecline> {
    const {
        assert_kernel_delimiter(DELIMITER);
    }
    #[cfg(target_arch = "x86_64")]
    match (spans.accepts_input(input), avx2_available(), bmi1_available()) {
        (true, true, true) => {
            // SAFETY: runtime detection proved AVX2 and BMI1 support, and the
            // match proved `spans.accepts_input(input)`.
            unsafe { try_parse_default_borrowed_plain_simd::<DELIMITER>(input, record_start, spans) }
        }
        _ => no_simd_plain(),
    }
    #[cfg(target_arch = "aarch64")]
    if spans.accepts_input(input) {
        // SAFETY: NEON is enabled and storage accepts every offset in `input`.
        unsafe { try_parse_default_borrowed_plain_simd::<DELIMITER>(input, record_start, spans) }
    } else {
        Err(PlainDecline::Other)
    }
}

/// Outcome of attempting a borrowed default-record specialization.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BorrowedQuoted {
    Parsed { consumed: usize, terminated: bool },
    Unsupported,
    TooLong,
}

/// Parse a default-CSV borrowed record, copying only escaped field segments.
pub fn try_parse_default_borrowed_record(
    input: &[u8],
    record_start: usize,
    storage: &mut SpanStorage,
    max_record_bytes: usize,
    max_field_bytes: usize,
    max_fields: usize,
) -> BorrowedQuoted {
    try_parse_default_borrowed_record_impl::<true>(input, record_start, storage, max_record_bytes, max_field_bytes, max_fields)
}

/// Parse without per-field limit checks after the caller proves the complete
/// input window is smaller than every configured limit.
pub fn try_parse_default_borrowed_record_bounded(input: &[u8], record_start: usize, storage: &mut SpanStorage) -> BorrowedQuoted {
    try_parse_default_borrowed_record_impl::<false>(
        input,
        record_start,
        storage,
        // #[gamma::skip(expr.decrement, tag = "equivalent", reason = "a Rust slice has at most isize::MAX bytes, so usize::MAX minus one still cannot bound its record length")]
        usize::MAX,
        // #[gamma::skip(expr.decrement, tag = "equivalent", reason = "a field's raw width is at most the isize::MAX-byte input slice, strictly below usize::MAX minus one")]
        usize::MAX,
        // #[gamma::skip(expr.decrement, tag = "equivalent", reason = "at most input length plus one fields can occur, still no more than usize::MAX minus one")]
        usize::MAX,
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
)]
fn try_parse_default_borrowed_record_impl<const CHECK_LIMITS: bool>(
    input: &[u8],
    record_start: usize,
    storage: &mut SpanStorage,
    max_record_bytes: usize,
    max_field_bytes: usize,
    max_fields: usize,
) -> BorrowedQuoted {
    if !storage.accepts_input(input) {
        return BorrowedQuoted::Unsupported;
    }
    let (spans, scratch) = storage.parts_mut();
    let Some(suffix) = input.get(record_start..) else {
        return BorrowedQuoted::Unsupported;
    };
    let scan_len = suffix.len().min(max_record_bytes);
    let scan = &suffix[..scan_len];
    let original_len = spans.len();
    let original_scratch_len = scratch.len();
    let mut fields_added = 0;
    let mut field_start = 0;
    macro_rules! bail {
        ($outcome:expr) => {{
            spans.truncate(original_len);
            scratch.truncate(original_scratch_len);
            return $outcome;
        }};
    }

    loop {
        // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "the only unchecked caller supplies usize::MAX fields, which no valid input slice or span vector can reach")]
        if CHECK_LIMITS && fields_added == max_fields {
            bail!(BorrowedQuoted::Unsupported);
        }
        // gamma::skip(cond.always_true, reason = "mutation causes non-termination or unbounded resource use")
        // gamma::skip(cond.negate, reason = "mutation causes non-termination or unbounded resource use")
        // gamma::skip(relational.eq_to_ne, reason = "mutation causes non-termination or unbounded resource use")
        if field_start == scan.len() {
            if scan_len < suffix.len() {
                bail!(BorrowedQuoted::TooLong);
            }
            spans.push(Span::from_valid_range(
                Source::Input,
                record_start + field_start..record_start + field_start,
                false,
            ));
            return BorrowedQuoted::Parsed {
                consumed: field_start,
                terminated: false,
            };
        }

        if scan[field_start] == b'"' {
            let content_start = field_start + 1;
            let scratch_start = scratch.len();
            let mut segment_start = content_start;
            let mut cursor = content_start;
            let closing = loop {
                let Some(relative) = find1_near(b'"', &scan[cursor..]) else {
                    bail!(if scan_len < suffix.len() {
                        BorrowedQuoted::TooLong
                    } else {
                        BorrowedQuoted::Unsupported
                    });
                };
                let quote = cursor + relative;
                if scan.get(quote + 1) != Some(&b'"') {
                    break quote;
                }
                scratch.extend_from_slice(&scan[segment_start..quote]);
                scratch.push(b'"');
                // gamma::skip(stmt.delete_assign, reason = "mutation causes non-termination or unbounded resource use")
                // gamma::skip(assign_value.default, reason = "mutation causes non-termination or unbounded resource use")
                // gamma::skip(arith.add_to_sub, reason = "mutation causes non-termination or unbounded resource use")
                // gamma::skip(literal.int_to_zero, reason = "mutation causes non-termination or unbounded resource use")
                // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
                // #[gamma::skip(literal.int_to_zero, reason = "interrupted campaign: timeout or out of memory")]
                cursor = quote + 2;
                segment_start = cursor;
            };
            // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "the only unchecked caller supplies usize::MAX bytes; the raw quoted field is within an isize::MAX-byte slice")]
            if CHECK_LIMITS && closing + 1 - field_start > max_field_bytes {
                bail!(BorrowedQuoted::Unsupported);
            }
            let copied = scratch.len() != scratch_start;
            if copied {
                scratch.extend_from_slice(&scan[segment_start..closing]);
                spans.push(Span::from_valid_range(Source::Scratch, scratch_start..scratch.len(), true));
            } else {
                spans.push(Span::from_valid_range(
                    Source::Input,
                    record_start + content_start..record_start + closing,
                    true,
                ));
            }
            match scan.get(closing + 1) {
                Some(b',') => {
                    fields_added += 1;
                    field_start = closing + 2;
                }
                Some(b'\n') => {
                    return BorrowedQuoted::Parsed {
                        consumed: closing + 2,
                        terminated: true,
                    };
                }
                Some(b'\r') if scan.get(closing + 2) == Some(&b'\n') => {
                    return BorrowedQuoted::Parsed {
                        consumed: closing + 3,
                        terminated: true,
                    };
                }
                None if scan_len == suffix.len() => {
                    return BorrowedQuoted::Parsed {
                        consumed: closing + 1,
                        terminated: false,
                    };
                }
                _ => {
                    bail!(BorrowedQuoted::Unsupported);
                }
            }
            continue;
        }

        let Some(relative) = find3_near(b',', b'"', b'\n', &scan[field_start..]) else {
            // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "the unchecked caller supplies usize::MAX field bytes, so this bounded slice width cannot exceed it")]
            if scan_len < suffix.len() || CHECK_LIMITS && scan.len() - field_start > max_field_bytes {
                bail!(BorrowedQuoted::TooLong);
            }
            spans.push(Span::from_valid_range(
                Source::Input,
                record_start + field_start..record_start + scan.len(),
                false,
            ));
            return BorrowedQuoted::Parsed {
                consumed: scan.len(),
                terminated: false,
            };
        };
        let structural = field_start + relative;
        match scan[structural] {
            b',' => {
                // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "the unchecked caller supplies usize::MAX field bytes, larger than every input-slice field width")]
                if CHECK_LIMITS && structural - field_start > max_field_bytes {
                    bail!(BorrowedQuoted::Unsupported);
                }
                spans.push(Span::from_valid_range(
                    Source::Input,
                    record_start + field_start..record_start + structural,
                    false,
                ));
                fields_added += 1;
                // gamma::skip(stmt.delete_assign, reason = "mutation causes non-termination or unbounded resource use")
                // gamma::skip(assign_value.default, reason = "mutation causes non-termination or unbounded resource use")
                // gamma::skip(arith.add_to_mul, reason = "mutation causes non-termination or unbounded resource use")
                // gamma::skip(literal.int_decrement, reason = "mutation causes non-termination or unbounded resource use")
                field_start = structural + 1;
            }
            b'\n' => {
                let field_end = if structural > field_start && scan[structural - 1] == b'\r' {
                    structural - 1
                } else {
                    structural
                };
                // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "the unchecked caller supplies usize::MAX field bytes, larger than every input-slice field width")]
                if CHECK_LIMITS && field_end - field_start > max_field_bytes {
                    bail!(BorrowedQuoted::Unsupported);
                }
                spans.push(Span::from_valid_range(
                    Source::Input,
                    record_start + field_start..record_start + field_end,
                    false,
                ));
                return BorrowedQuoted::Parsed {
                    consumed: structural + 1,
                    terminated: true,
                };
            }
            _ => {
                bail!(BorrowedQuoted::Unsupported);
            }
        }
    }
}

/// Emits separator offsets from `separators` into `cursor`, unrolled two bits
/// at a time so each `trailing_zeros()` operand is statically known non-zero.
///
/// # Safety
///
/// At least `separators.count_ones()` slots must be writable starting at `cursor`.
#[cfg(target_arch = "x86_64")]
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "bmi1")]
#[inline]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn emit_plain_separators_bmi1(mut separators: u64, base: usize, mut cursor: *mut usize) -> *mut usize {
    let mut next = _blsr_u64(separators);
    while next != 0 {
        let b0 = separators.trailing_zeros() as usize;
        let b1 = next.trailing_zeros() as usize;
        separators = _blsr_u64(next);
        next = _blsr_u64(separators);
        // SAFETY: caller reserved at least `separators.count_ones()` writable slots.
        unsafe {
            cursor.write(base + b0);
            cursor.add(1).write(base + b1);
            cursor = cursor.add(2);
        }
    }
    if separators != 0 {
        // SAFETY: at least one writable slot remains for the final bit.
        unsafe {
            cursor.write(base + separators.trailing_zeros() as usize);
            cursor = cursor.add(1);
        }
    }
    cursor
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn emit_plain_separators(mut separators: u64, base: usize, mut cursor: *mut usize) -> *mut usize {
    let mut next = separators & separators.wrapping_sub(1);
    while next != 0 {
        let b0 = separators.trailing_zeros() as usize;
        let b1 = next.trailing_zeros() as usize;
        separators = next & next.wrapping_sub(1);
        next = separators & separators.wrapping_sub(1);
        // SAFETY: caller reserved at least `separators.count_ones()` writable slots.
        unsafe {
            cursor.write(base + b0);
            cursor.add(1).write(base + b1);
            cursor = cursor.add(2);
        }
    }
    if separators != 0 {
        // SAFETY: at least one writable slot remains for the final bit.
        unsafe {
            cursor.write(base + separators.trailing_zeros() as usize);
            cursor = cursor.add(1);
        }
    }
    cursor
}

/// Parse one plain borrowed record, reusing cached 64-byte SIMD masks across
/// consecutive records in the same input slice.
#[cfg_attr(
    target_arch = "aarch64",
    expect(
        clippy::needless_pass_by_ref_mut,
        reason = "shared signature with x86_64, where the structural mask cache is updated"
    )
)]
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[inline(always)]
#[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
#[cfg_attr(
    target_arch = "x86_64",
    expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )
)]
pub fn try_parse_default_borrowed_plain_cached<const DELIMITER: u8>(
    input: &[u8],
    record_start: usize,
    storage: &mut SpanStorage,
    cache: &mut PlainMaskCache,
) -> Result<usize, PlainDecline> {
    const {
        assert_kernel_delimiter(DELIMITER);
    }
    #[cfg(target_arch = "x86_64")]
    {
        if !storage.accepts_input(input) {
            return Err(PlainDecline::Other);
        }
        let (plain_ends, spans) = storage.plain_parts_mut();
        if spans.is_empty()
            && let Some((delimiters, quotes, newlines)) = cache.window(input, record_start, DELIMITER)
        {
            let relevant = newlines.wrapping_sub(1) & !newlines;
            if quotes & relevant != 0 {
                plain_ends.clear();
                return Err(PlainDecline::Quote);
            }
            if plain_ends.capacity() < 65 {
                plain_ends.reserve(65);
            }
            let mut cursor = plain_ends.as_mut_ptr();
            // SAFETY: `plain_ends.capacity() >= 65`.
            unsafe {
                cursor.write(record_start.wrapping_sub(1));
                cursor = cursor.add(1);
                cursor = emit_plain_separators(delimiters & relevant, record_start, cursor);
                let rel = newlines.trailing_zeros() as usize;
                let newline = record_start + rel;
                let last_field_start = (*cursor.sub(1)).wrapping_add(1);
                let field_end = if newline > last_field_start && *input.get_unchecked(newline - 1) == b'\r' {
                    newline - 1
                } else {
                    newline
                };
                cursor.write(field_end);
                plain_ends.set_len(cursor.add(1).offset_from_unsigned(plain_ends.as_ptr()));
                return Ok(rel + 1);
            }
        }
        if x86_has_all(X86_FEAT_AVX2 | X86_FEAT_BMI1 | X86_FEAT_POPCNT) {
            // SAFETY: runtime detection proved AVX2, BMI1, and POPCNT support, and
            // `storage.accepts_input(input)` bounds every offset in `input`.
            return unsafe { try_parse_default_borrowed_plain_cached_x86::<DELIMITER>(input, record_start, storage, cache) };
        }
        Err(PlainDecline::Other)
    }
    #[cfg(target_arch = "aarch64")]
    {
        let _ = cache;
        try_parse_default_borrowed_plain::<DELIMITER>(input, record_start, storage)
    }
}

#[cfg(target_arch = "x86_64")]
#[cold]
#[inline(never)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn grow_plain_ends(plain_ends: &mut Vec<usize>, cursor: *mut usize, min_additional: usize) -> (*mut usize, *mut usize) {
    // SAFETY: `cursor` is within `plain_ends`'s allocation and every element before it is initialized.
    let len = unsafe { cursor.offset_from_unsigned(plain_ends.as_ptr()) };
    // SAFETY: the first `len` elements are initialized.
    unsafe { plain_ends.set_len(len) };
    plain_ends.reserve(min_additional);
    let base = plain_ends.as_mut_ptr();
    // SAFETY: `len <= plain_ends.capacity()`.
    unsafe { (base.add(len), base.add(plain_ends.capacity())) }
}

#[cfg(target_arch = "x86_64")]
#[cold]
#[inline(never)]
fn append_plain_ends_to_spans(plain_ends: &mut Vec<usize>, spans: &mut Vec<Span>) {
    let count = plain_ends.len().saturating_sub(1);
    spans.reserve(count);
    for i in 0..count {
        let start = plain_ends[i].wrapping_add(1);
        let end = plain_ends[i + 1];
        // SAFETY: `plain_ends` only contains validated ordered offsets `<= Span::MAX_OFFSET`.
        spans.push(unsafe { Span::from_range_unchecked(Source::Input, start..end, false) });
    }
    plain_ends.clear();
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi1,popcnt")]
#[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
#[expect(
    clippy::too_many_lines,
    reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
)]
unsafe fn try_parse_default_borrowed_plain_cached_x86<const DELIMITER: u8>(
    input: &[u8],
    record_start: usize,
    storage: &mut SpanStorage,
    cache: &mut PlainMaskCache,
) -> Result<usize, PlainDecline> {
    let (plain_ends, spans) = storage.plain_parts_mut();
    plain_ends.clear();
    let had_spans = !spans.is_empty();
    let mut base = record_start;

    if plain_ends.capacity() < 65 {
        plain_ends.reserve(65);
    }
    let mut cursor = plain_ends.as_mut_ptr();
    // SAFETY: `cursor` points to `plain_ends`'s buffer of length `plain_ends.capacity()`.
    let mut cap_end = unsafe { cursor.add(plain_ends.capacity()) };
    // Write leading sentinel so field `i` is always `plain_ends[i].wrapping_add(1)..plain_ends[i + 1]`.
    // SAFETY: capacity >= 65 >= 1.
    unsafe {
        cursor.write(record_start.wrapping_sub(1));
        cursor = cursor.add(1);
    }

    let input_len = input.len();
    let input_ptr = input.as_ptr();

    if !cache.prefer_direct {
        // Consume any remaining cached chunks starting at `record_start` so rows
        // crossing a 256-byte refill edge never re-scan bytes already in the cache.
        if let Some((start_idx, start_bit, chunk_count)) = cache.cached_tail(input, base, DELIMITER) {
            let mut c = start_idx;
            let mut bit = start_bit;
            let buf_end = cache.buf_start + cache.buf_len;
            while c < chunk_count {
                // SAFETY: `c < chunk_count <= 4`, initialized by `fill_256` or `store_single`.
                let (mut delimiters, mut quotes, mut newlines) = unsafe {
                    (
                        cache.delims.get_unchecked(c).assume_init(),
                        if cache.has_quotes {
                            cache.quotes.get_unchecked(c).assume_init()
                        } else {
                            0
                        },
                        cache.newlines.get_unchecked(c).assume_init(),
                    )
                };
                let chunk_end = (cache.buf_start + ((c + 1) << 6)).min(buf_end);
                let avail = chunk_end - base;
                if bit != 0 {
                    delimiters >>= bit;
                    quotes >>= bit;
                    newlines >>= bit;
                    bit = 0;
                }
                if newlines != 0 {
                    let relevant = newlines.wrapping_sub(1) & !newlines;
                    if quotes & relevant != 0 {
                        plain_ends.clear();
                        return Err(PlainDecline::Quote);
                    }
                    // SAFETY: `cursor` stays within `plain_ends`'s allocation up to `cap_end`.
                    if unsafe { cap_end.offset_from_unsigned(cursor) } < 64 {
                        // SAFETY: all elements before `cursor` are initialized.
                        let (new_cursor, _) = unsafe { grow_plain_ends(plain_ends, cursor, 64) };
                        cursor = new_cursor;
                    }
                    // SAFETY: at least 64 slots remain before `cap_end`.
                    cursor = unsafe { emit_plain_separators_bmi1(delimiters & relevant, base, cursor) };
                    let rel = newlines.trailing_zeros() as usize;
                    let newline = base + rel;
                    let consumed = newline + 1 - record_start;
                    // SAFETY: `cursor` was incremented past the sentinel, so `cursor.sub(1)` is initialized.
                    let last_field_start = unsafe { (*cursor.sub(1)).wrapping_add(1) };
                    // SAFETY: `newline > last_field_start >= record_start`, so `newline - 1 < input_len`.
                    let field_end = if newline > last_field_start && unsafe { *input.get_unchecked(newline - 1) } == b'\r' {
                        newline - 1
                    } else {
                        newline
                    };
                    // SAFETY: the final field owns a reserved slot after the separators.
                    unsafe {
                        cursor.write(field_end);
                        plain_ends.set_len(cursor.add(1).offset_from_unsigned(plain_ends.as_ptr()));
                    }
                    if had_spans {
                        append_plain_ends_to_spans(plain_ends, spans);
                    }
                    if consumed > 64 {
                        cache.prefer_direct = true;
                        cache.invalidate();
                    }
                    return Ok(consumed);
                }
                if quotes != 0 {
                    plain_ends.clear();
                    return Err(PlainDecline::Quote);
                }
                if delimiters != 0 {
                    // SAFETY: `cursor` stays within `plain_ends`'s allocation up to `cap_end`.
                    if unsafe { cap_end.offset_from_unsigned(cursor) } < 64 {
                        // SAFETY: all elements before `cursor` are initialized.
                        let grown = unsafe { grow_plain_ends(plain_ends, cursor, 64) };
                        cursor = grown.0;
                        cap_end = grown.1;
                    }
                    // SAFETY: at least 64 slots remain before `cap_end`.
                    cursor = unsafe { emit_plain_separators_bmi1(delimiters, base, cursor) };
                }
                base += avail;
                c += 1;
            }
        }

        // Refill 256B into the cache when enough input remains, then consume
        // the freshly scanned chunks without rescanning any byte.
        if base - record_start < 64 && input_len.saturating_sub(base) >= 256 {
            // SAFETY: AVX2 is active and `input_len - base >= 256`.
            let _ = unsafe { cache.fill_256::<DELIMITER, false>(input, base) };
            for c in 0..4 {
                // SAFETY: `fill_256` initialized slots `0..4`.
                let (delimiters, quotes, newlines) = unsafe {
                    (
                        cache.delims.get_unchecked(c).assume_init(),
                        if cache.has_quotes {
                            cache.quotes.get_unchecked(c).assume_init()
                        } else {
                            0
                        },
                        cache.newlines.get_unchecked(c).assume_init(),
                    )
                };
                if newlines != 0 {
                    let relevant = newlines.wrapping_sub(1) & !newlines;
                    if quotes & relevant != 0 {
                        plain_ends.clear();
                        return Err(PlainDecline::Quote);
                    }
                    // SAFETY: `cursor` stays within `plain_ends`'s allocation up to `cap_end`.
                    if unsafe { cap_end.offset_from_unsigned(cursor) } < 64 {
                        // SAFETY: all elements before `cursor` are initialized.
                        let (new_cursor, _) = unsafe { grow_plain_ends(plain_ends, cursor, 64) };
                        cursor = new_cursor;
                    }
                    // SAFETY: at least 64 slots remain before `cap_end`.
                    cursor = unsafe { emit_plain_separators_bmi1(delimiters & relevant, base, cursor) };
                    let rel = newlines.trailing_zeros() as usize;
                    let newline = base + rel;
                    let consumed = newline + 1 - record_start;
                    // SAFETY: `cursor` was incremented past the sentinel, so `cursor.sub(1)` is initialized.
                    let last_field_start = unsafe { (*cursor.sub(1)).wrapping_add(1) };
                    // SAFETY: `newline > last_field_start >= record_start`, so `newline - 1 < input_len`.
                    let field_end = if newline > last_field_start && unsafe { *input.get_unchecked(newline - 1) } == b'\r' {
                        newline - 1
                    } else {
                        newline
                    };
                    // SAFETY: the final field owns a reserved slot after the separators.
                    unsafe {
                        cursor.write(field_end);
                        plain_ends.set_len(cursor.add(1).offset_from_unsigned(plain_ends.as_ptr()));
                    }
                    if had_spans {
                        append_plain_ends_to_spans(plain_ends, spans);
                    }
                    if consumed > 64 {
                        cache.prefer_direct = true;
                        cache.invalidate();
                    }
                    return Ok(consumed);
                }
                if quotes != 0 {
                    plain_ends.clear();
                    return Err(PlainDecline::Quote);
                }
                if delimiters != 0 {
                    // SAFETY: `cursor` stays within `plain_ends`'s allocation up to `cap_end`.
                    if unsafe { cap_end.offset_from_unsigned(cursor) } < 64 {
                        // SAFETY: all elements before `cursor` are initialized.
                        let grown = unsafe { grow_plain_ends(plain_ends, cursor, 64) };
                        cursor = grown.0;
                        cap_end = grown.1;
                    }
                    // SAFETY: at least 64 slots remain before `cap_end`.
                    cursor = unsafe { emit_plain_separators_bmi1(delimiters, base, cursor) };
                }
                base += 64;
            }
            cache.prefer_direct = true;
            cache.invalidate();
        }
    }

    let v_delim = _mm256_set1_epi8(DELIMITER.cast_signed());
    let v_quote = _mm256_set1_epi8(b'"'.cast_signed());
    let v_nl = _mm256_set1_epi8(b'\n'.cast_signed());
    let v45 = _mm256_set1_epi8(45);
    let limit_128 = input_len.min(record_start.saturating_add(MAX_BATCHED_RECORD));

    loop {
        if base - record_start >= MAX_BATCHED_RECORD {
            plain_ends.clear();
            return Err(PlainDecline::Other);
        }
        let (v0, v1, block_end) = if base + 64 <= input_len {
            // SAFETY: `base + 64 <= input_len`.
            let (v0, v1) = unsafe {
                let p = input_ptr.add(base);
                (
                    _mm256_loadu_si256(p.cast::<__m256i>()),
                    _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
                )
            };
            (v0, v1, base + 64)
        } else if base + 32 <= input_len {
            let rem = input_len - base;
            let shift = 64 - rem;
            // SAFETY: `base + 32 <= input_len` so both `[base..base+32]` and
            // `[input_len-32..input_len]` are in bounds.
            let (v0, v1) = unsafe {
                (
                    _mm256_loadu_si256(input_ptr.add(base).cast::<__m256i>()),
                    _mm256_loadu_si256(input_ptr.add(input_len - 32).cast::<__m256i>()),
                )
            };
            let delimiters = u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v0, v_delim)).cast_unsigned())
                | ((u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v1, v_delim)).cast_unsigned()) >> shift) << 32);
            let quotes = u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v0, v_quote)).cast_unsigned())
                | ((u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v1, v_quote)).cast_unsigned()) >> shift) << 32);
            let newlines = u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v0, v_nl)).cast_unsigned())
                | ((u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v1, v_nl)).cast_unsigned()) >> shift) << 32);
            let relevant = newlines.wrapping_sub(1) & !newlines;
            if quotes & relevant != 0 {
                plain_ends.clear();
                return Err(PlainDecline::Quote);
            }
            if newlines == 0 {
                plain_ends.clear();
                return Err(PlainDecline::Other);
            }
            let separators = delimiters & relevant;
            let rel_end = newlines.trailing_zeros() as usize;
            let fields_needed = separators.count_ones() as usize + 1;
            // SAFETY: `cap_end >= cursor` within the same allocation.
            if unsafe { cap_end.offset_from_unsigned(cursor) } < fields_needed {
                // SAFETY: all elements before `cursor` are initialized.
                let grown = unsafe { grow_plain_ends(plain_ends, cursor, fields_needed) };
                cursor = grown.0;
            }
            // SAFETY: at least `fields_needed` slots remain.
            cursor = unsafe { emit_plain_separators_bmi1(separators, base, cursor) };
            let line_end = base + rel_end;
            let content_end = if line_end > record_start {
                // SAFETY: `line_end - 1 < input_len`.
                let has_cr = unsafe { *input_ptr.add(line_end - 1) } == b'\r';
                line_end - usize::from(has_cr)
            } else {
                line_end
            };
            // SAFETY: one slot remains for the final field end.
            unsafe {
                cursor.write(content_end);
                cursor = cursor.add(1);
                let len = cursor.offset_from_unsigned(plain_ends.as_ptr());
                plain_ends.set_len(len);
            }
            let shift_next = rel_end + 1;
            let next_pos = base + shift_next;
            let consumed = next_pos - record_start;
            cache.prefer_direct = consumed > 64;
            if !cache.prefer_direct && next_pos < input_len {
                let rem_nl = newlines >> shift_next;
                if rem_nl != 0 {
                    cache.store_single(
                        input,
                        next_pos,
                        input_len,
                        DELIMITER,
                        delimiters >> shift_next,
                        quotes >> shift_next,
                        rem_nl,
                    );
                }
            }
            if had_spans {
                append_plain_ends_to_spans(plain_ends, spans);
            }
            return Ok(consumed);
        } else if base < input_len {
            // SAFETY: `base < input_len` and `input_len - base < 32`.
            let (v0, v1) = unsafe { load_padded_block_64(input_ptr.add(base), input_len - base) };
            (v0, v1, input_len)
        } else {
            plain_ends.clear();
            return Err(PlainDecline::Other);
        };

        let delim_lo = _mm256_cmpeq_epi8(v0, v_delim);
        let quote_lo = _mm256_cmpeq_epi8(v0, v_quote);
        let nl_lo = _mm256_cmpeq_epi8(v0, v_nl);
        let delim_hi = _mm256_cmpeq_epi8(v1, v_delim);
        let quote_hi = _mm256_cmpeq_epi8(v1, v_quote);
        let nl_hi = _mm256_cmpeq_epi8(v1, v_nl);

        let qn = _mm256_or_si256(_mm256_or_si256(quote_lo, nl_lo), _mm256_or_si256(quote_hi, nl_hi));
        if _mm256_testz_si256(qn, qn) != 0 {
            let separators = u64::from(_mm256_movemask_epi8(delim_lo).cast_unsigned())
                | (u64::from(_mm256_movemask_epi8(delim_hi).cast_unsigned()) << 32);
            if separators == 0 {
                base += 64;
                if base - record_start >= 192 {
                    if DELIMITER <= b',' {
                        while base + 128 <= limit_128 {
                            // SAFETY: `base + 128 <= input_len`.
                            let (a0, a1, a2, a3) = unsafe {
                                let p = input_ptr.add(base);
                                (
                                    _mm256_loadu_si256(p.cast::<__m256i>()),
                                    _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
                                    _mm256_loadu_si256(p.add(64).cast::<__m256i>()),
                                    _mm256_loadu_si256(p.add(96).cast::<__m256i>()),
                                )
                            };
                            let low01 = _mm256_or_si256(_mm256_subs_epu8(v45, a0), _mm256_subs_epu8(v45, a1));
                            let low23 = _mm256_or_si256(_mm256_subs_epu8(v45, a2), _mm256_subs_epu8(v45, a3));
                            let low = _mm256_or_si256(low01, low23);
                            if _mm256_testz_si256(low, low) == 0 {
                                if _mm256_testz_si256(low01, low01) != 0 {
                                    base += 64;
                                }
                                break;
                            }
                            base += 128;
                        }
                    } else {
                        while base + 128 <= limit_128 {
                            // SAFETY: `base + 128 <= input_len`.
                            let hit = unsafe {
                                let p = input_ptr.add(base);
                                let a0 = _mm256_loadu_si256(p.cast::<__m256i>());
                                let a1 = _mm256_loadu_si256(p.add(32).cast::<__m256i>());
                                let a2 = _mm256_loadu_si256(p.add(64).cast::<__m256i>());
                                let a3 = _mm256_loadu_si256(p.add(96).cast::<__m256i>());
                                let s0 = _mm256_or_si256(
                                    _mm256_or_si256(_mm256_cmpeq_epi8(a0, v_delim), _mm256_cmpeq_epi8(a0, v_quote)),
                                    _mm256_cmpeq_epi8(a0, v_nl),
                                );
                                let s1 = _mm256_or_si256(
                                    _mm256_or_si256(_mm256_cmpeq_epi8(a1, v_delim), _mm256_cmpeq_epi8(a1, v_quote)),
                                    _mm256_cmpeq_epi8(a1, v_nl),
                                );
                                let s2 = _mm256_or_si256(
                                    _mm256_or_si256(_mm256_cmpeq_epi8(a2, v_delim), _mm256_cmpeq_epi8(a2, v_quote)),
                                    _mm256_cmpeq_epi8(a2, v_nl),
                                );
                                let s3 = _mm256_or_si256(
                                    _mm256_or_si256(_mm256_cmpeq_epi8(a3, v_delim), _mm256_cmpeq_epi8(a3, v_quote)),
                                    _mm256_cmpeq_epi8(a3, v_nl),
                                );
                                let any = _mm256_or_si256(_mm256_or_si256(s0, s1), _mm256_or_si256(s2, s3));
                                _mm256_testz_si256(any, any) == 0
                            };
                            if hit {
                                break;
                            }
                            base += 128;
                        }
                    }
                }
                continue;
            }
            // SAFETY: `cursor` stays within `plain_ends`'s allocation up to `cap_end`.
            if unsafe { cap_end.offset_from_unsigned(cursor) } < 64 {
                // Multi-block delimiter-heavy row: reserve 256 slots upfront so
                // wide rows (e.g. 200 columns) allocate once instead of 64->128->256.
                // SAFETY: all elements before `cursor` are initialized.
                let grown = unsafe { grow_plain_ends(plain_ends, cursor, 256) };
                cursor = grown.0;
                cap_end = grown.1;
            }
            // SAFETY: at least 64 slots remain before `cap_end`.
            cursor = unsafe { emit_plain_separators_bmi1(separators, base, cursor) };
            base += 64;
            continue;
        }

        let delimiters =
            u64::from(_mm256_movemask_epi8(delim_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(delim_hi).cast_unsigned()) << 32);
        let quotes =
            u64::from(_mm256_movemask_epi8(quote_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(quote_hi).cast_unsigned()) << 32);
        let newlines =
            u64::from(_mm256_movemask_epi8(nl_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(nl_hi).cast_unsigned()) << 32);

        let relevant = newlines.wrapping_sub(1) & !newlines;
        if quotes & relevant != 0 {
            plain_ends.clear();
            return Err(PlainDecline::Quote);
        }
        let separators = delimiters & relevant;
        // SAFETY: `cursor` stays within `plain_ends`'s allocation up to `cap_end`.
        if unsafe { cap_end.offset_from_unsigned(cursor) } < 64 {
            // SAFETY: all elements before `cursor` are initialized.
            let (new_cursor, _) = unsafe { grow_plain_ends(plain_ends, cursor, 64) };
            cursor = new_cursor;
        }
        // SAFETY: at least 64 slots remain before `cap_end`.
        cursor = unsafe { emit_plain_separators_bmi1(separators, base, cursor) };

        // `qn` was non-zero and `quotes & relevant == 0`, so `newlines != 0` holds here.
        debug_assert!(newlines != 0);
        let rel = newlines.trailing_zeros() as usize;
        let newline = base + rel;
        let consumed = newline + 1 - record_start;
        if consumed > MAX_BATCHED_RECORD {
            plain_ends.clear();
            return Err(PlainDecline::Other);
        }
        // SAFETY: `cursor` was incremented past the sentinel, so `cursor.sub(1)` is initialized.
        let last_field_start = unsafe { (*cursor.sub(1)).wrapping_add(1) };
        // SAFETY: `newline > last_field_start >= record_start`, so `newline - 1 < input_len`.
        let field_end = if newline > last_field_start && unsafe { *input.get_unchecked(newline - 1) } == b'\r' {
            newline - 1
        } else {
            newline
        };
        // SAFETY: the final field owns a reserved slot after the separators.
        unsafe {
            cursor.write(field_end);
            plain_ends.set_len(cursor.add(1).offset_from_unsigned(plain_ends.as_ptr()));
        }
        if had_spans {
            append_plain_ends_to_spans(plain_ends, spans);
        }
        if consumed > 64 {
            if !cache.prefer_direct {
                cache.prefer_direct = true;
                cache.invalidate();
            }
        } else {
            cache.prefer_direct = false;
            let shift = rel + 1;
            let next_pos = base + shift;
            if next_pos < block_end {
                let rem_nl = newlines >> shift;
                if rem_nl != 0 {
                    cache.store_single(input, next_pos, block_end, DELIMITER, delimiters >> shift, quotes >> shift, rem_nl);
                }
            }
        }
        return Ok(consumed);
    }
}

// gamma::skip(fn_value.ok, reason = "mutation causes non-termination or unbounded resource use")
/// # Safety
///
/// The CPU must support the enabled SIMD features, and `spans.accepts_input(input)` must
/// hold. `SpanStorage::begin` bounds the accepted length by
/// `Span::MAX_OFFSET`, so every offset into `input` can be packed into a span.
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "avx2,bmi1"))]
#[cfg_attr(
    target_arch = "aarch64",
    expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )
)]
unsafe fn try_parse_default_borrowed_plain_simd<const DELIMITER: u8>(
    input: &[u8],
    record_start: usize,
    storage: &mut SpanStorage,
) -> Result<usize, PlainDecline> {
    #[cfg(target_arch = "x86_64")]
    {
        let mut cache = PlainMaskCache::new();
        // SAFETY: caller guarantees AVX2/BMI1 and `storage.accepts_input(input)`.
        unsafe { try_parse_default_borrowed_plain_cached_x86::<DELIMITER>(input, record_start, storage, &mut cache) }
    }
    #[cfg(target_arch = "aarch64")]
    {
        let spans = storage.spans_mut();
        let original_len = spans.len();
        let mut len = original_len;
        let mut base = record_start;
        let mut field_start = record_start;
        let mut padded: Option<[u8; 64]> = None;
        loop {
            if base - record_start == MAX_BATCHED_RECORD {
                spans.truncate(original_len);
                // gamma::skip(result.err_to_ok, reason = "mutation causes non-termination or unbounded resource use")
                return Err(PlainDecline::Other);
            }
            let Some(block) = padded_block(input, base, &mut padded) else {
                spans.truncate(original_len);
                // gamma::skip(result.err_to_ok, reason = "mutation causes non-termination or unbounded resource use")
                return Err(PlainDecline::Other);
            };
            let [delimiters, quotes, newlines] = borrowed_masks::<DELIMITER>(block);
            let relevant = newlines.wrapping_sub(1) & !newlines;
            if quotes & relevant != 0 {
                spans.truncate(original_len);
                // gamma::skip(result.err_to_ok, reason = "mutation causes non-termination or unbounded resource use")
                return Err(PlainDecline::Quote);
            }
            let mut separators = delimiters & relevant;
            // #[gamma::skip(cond.always_true, relational.lt_to_le, literal.int_increment, tag = "equivalent", reason = "when at least 64 slots remain, reserve_block_spans only publishes already initialized spans and Vec::reserve(64) cannot allocate; successful publication and decline rollback are unchanged")]
            if spans.capacity() - len < 64 {
                // SAFETY: the `len` spans before it are initialized.
                // #[gamma::skip(call_result.default, reason = "default_after preserves this reservation and its unit result is already Default")]
                unsafe { reserve_block_spans(spans, len) };
            }
            #[cfg(test)]
            assert!(spans.capacity() - len >= 64, "a full delimiter block requires 64 writable spans");
            // SAFETY: at least 64 slots past `len` are reserved, one per separator
            // in the block plus the final field when the block holds the line
            // feed; each is written before `set_len` exposes it.
            let output = unsafe { spans.as_mut_ptr().add(len) };
            let mut cursor = output;
            while separators != 0 {
                let field_end = base + separators.trailing_zeros() as usize;
                separators &= separators - 1;
                // SAFETY: `cursor` stays within the reserved slots. Separators
                // arrive in increasing order, so `field_start <= field_end`, and
                // the caller's `spans.accepts_input(input)` keeps both within
                // `Span::MAX_OFFSET`.
                unsafe {
                    cursor.write(Span::from_range_unchecked(Source::Input, field_start..field_end, false));
                    cursor = cursor.add(1);
                }
                field_start = field_end + 1;
            }
            // SAFETY: `cursor` advanced from `output` within one allocation.
            len += unsafe { cursor.offset_from_unsigned(output) };

            if newlines != 0 {
                let newline = base + newlines.trailing_zeros() as usize;
                let field_end = if newline > field_start && input[newline - 1] == b'\r' {
                    newline - 1
                } else {
                    newline
                };
                // SAFETY: the final field owns a reserved slot after the
                // separators. Its range is ordered and within `Span::MAX_OFFSET`
                // for the same reasons as theirs, and `set_len` exposes only
                // initialized spans.
                unsafe {
                    cursor.write(Span::from_range_unchecked(Source::Input, field_start..field_end, false));
                    spans.set_len(len + 1);
                }
                // gamma::skip(arith.add_to_mul, reason = "mutation causes non-termination or unbounded resource use")
                // gamma::skip(arith.add_to_sub, reason = "mutation causes non-termination or unbounded resource use")
                // gamma::skip(expr.decrement, reason = "mutation causes non-termination or unbounded resource use")
                // gamma::skip(literal.int_decrement, reason = "mutation causes non-termination or unbounded resource use")
                return Ok(newline + 1 - record_start);
            }
            // gamma::skip(stmt.delete_assign, reason = "mutation causes non-termination or unbounded resource use")
            // gamma::skip(literal.int_to_zero, reason = "mutation causes non-termination or unbounded resource use")
            // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
            // #[gamma::skip(literal.int_to_zero, reason = "interrupted campaign: timeout or out of memory")]
            base += 64;
        }
    }
}

/// Grow `spans` so the 64 slots past `len` are allocated.
///
/// # Safety
///
/// The first `len` spans must be initialized and `len` must not exceed the
/// capacity.
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[cold]
#[inline(never)]
unsafe fn reserve_block_spans(spans: &mut Vec<Span>, len: usize) {
    // SAFETY: the caller guarantees the first `len` spans are initialized
    // and within capacity.
    unsafe { spans.set_len(len) };
    spans.reserve(64);
}

/// Parse one borrowed record that may hold quoted fields, with SIMD masks.
///
/// The record is classified 64 bytes at a time, with the quote parity carried
/// across blocks marking which delimiters and line feeds are structural.
/// Validation works on the quote transitions: an opening quote must follow
/// the record start, a delimiter, or a closing quote, and a closing quote
/// must precede a delimiter, an opening quote, or the line ending. That
/// leaves every quoted field quoted from its first byte to its last with each
/// inner quote doubled, and every other field free of quotes. Inside a quoted
/// field only quotes matter, so the kernel scans for the next one alone.
/// Fields that hold an escaped quote are unescaped into scratch.
///
/// Returns the bytes consumed through the line feed and whether the record
/// held a quote, or `None` with the storage unchanged when the record needs
/// the scalar parser: no SIMD support, no line feed before the end of
/// `input`, a record longer than the batched limit, or a quote in a place the
/// scalar parser would have to judge.
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
pub fn try_parse_default_borrowed_quoted<const DELIMITER: u8>(
    input: &[u8],
    record_start: usize,
    storage: &mut SpanStorage,
) -> Option<(usize, bool)> {
    try_parse_borrowed_quoted_counting::<DELIMITER, false>(input, record_start, storage).map(|(consumed, quoted, _)| (consumed, quoted))
}

/// Result of the borrowed quoted SIMD kernel on a window that may not end the
/// stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BorrowedQuotedOutcome {
    /// A complete record terminated by `\n` was parsed.
    Parsed {
        /// Bytes consumed through `\n`.
        consumed: usize,
        /// Whether the record contained at least one quote.
        quoted: bool,
        /// Physical newline count when line counting was requested.
        lines: u64,
    },
    /// Every byte up to `input.len()` was valid and within the batched limit,
    /// with no unquoted `\n` yet.
    NeedMore,
    /// The record needs the scalar parser (syntax check, batched limit, or no SIMD).
    Declined,
}

/// Parse a complete borrowed record and report its physical newline count.
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[inline]
pub fn try_parse_borrowed_quoted_counting<const DELIMITER: u8, const COUNT_LINES: bool>(
    input: &[u8],
    record_start: usize,
    storage: &mut SpanStorage,
) -> Option<(usize, bool, u64)> {
    match try_parse_borrowed_quoted_window::<DELIMITER, COUNT_LINES>(input, record_start, storage) {
        BorrowedQuotedOutcome::Parsed { consumed, quoted, lines } => Some((consumed, quoted, lines)),
        BorrowedQuotedOutcome::NeedMore | BorrowedQuotedOutcome::Declined => None,
    }
}

/// Parse a complete borrowed record, distinguishing a clean truncated window
/// (`NeedMore`) from a syntax/limit decline (`Declined`).
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[inline]
pub fn try_parse_borrowed_quoted_window<const DELIMITER: u8, const COUNT_LINES: bool>(
    input: &[u8],
    record_start: usize,
    storage: &mut SpanStorage,
) -> BorrowedQuotedOutcome {
    const {
        assert_kernel_delimiter(DELIMITER);
    }
    #[cfg(target_arch = "x86_64")]
    {
        if storage.accepts_input(input) {
            let feats = x86_features();
            if (feats & (X86_FEAT_AVX2 | X86_FEAT_BMI1 | X86_FEAT_POPCNT | X86_FEAT_PCLMULQDQ))
                == (X86_FEAT_AVX2 | X86_FEAT_BMI1 | X86_FEAT_POPCNT | X86_FEAT_PCLMULQDQ)
            {
                // SAFETY: runtime detection proved AVX2, BMI1, POPCNT, and PCLMULQDQ,
                // and `storage.accepts_input(input)` bounds every offset in `input`.
                return unsafe { try_parse_default_borrowed_quoted_x86_clmul::<DELIMITER, COUNT_LINES>(input, record_start, storage) };
            }
            if (feats & (X86_FEAT_AVX2 | X86_FEAT_POPCNT)) == (X86_FEAT_AVX2 | X86_FEAT_POPCNT) {
                // SAFETY: runtime detection proved AVX2 and POPCNT support, and
                // `storage.accepts_input(input)` bounds every offset in `input`.
                return match unsafe { try_parse_default_borrowed_quoted_simd::<DELIMITER, COUNT_LINES>(input, record_start, storage) } {
                    Some((consumed, quoted, lines)) => BorrowedQuotedOutcome::Parsed { consumed, quoted, lines },
                    None => BorrowedQuotedOutcome::Declined,
                };
            }
        }
        BorrowedQuotedOutcome::Declined
    }
    #[cfg(target_arch = "aarch64")]
    if storage.accepts_input(input) {
        // SAFETY: NEON is enabled and storage accepts every offset in `input`.
        match unsafe { try_parse_default_borrowed_quoted_simd::<DELIMITER, COUNT_LINES>(input, record_start, storage) } {
            Some((consumed, quoted, lines)) => BorrowedQuotedOutcome::Parsed { consumed, quoted, lines },
            None => BorrowedQuotedOutcome::Declined,
        }
    } else {
        BorrowedQuotedOutcome::Declined
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
#[expect(clippy::cast_ptr_alignment, reason = "unaligned loads and stores accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn fill_padded_block_64(ptr: *const u8, tail: usize, dst: *mut u8) {
    debug_assert!(tail > 0 && tail < 64);
    // SAFETY: `tail < 64`, `ptr` is valid for `tail` bytes, and `dst` is valid for 64 bytes.
    unsafe {
        let zero = _mm256_setzero_si256();
        _mm256_storeu_si256(dst.cast::<__m256i>(), zero);
        _mm256_storeu_si256(dst.add(32).cast::<__m256i>(), zero);
        let offset = if tail >= 32 {
            let chunk = _mm256_loadu_si256(ptr.cast::<__m256i>());
            _mm256_storeu_si256(dst.cast::<__m256i>(), chunk);
            32
        } else {
            0
        };
        let rem = tail - offset;
        let src = ptr.add(offset);
        let out = dst.add(offset);
        if rem >= 16 {
            let head = _mm_loadu_si128(src.cast::<__m128i>());
            _mm_storeu_si128(out.cast::<__m128i>(), head);
            let tail_vec = _mm_loadu_si128(src.add(rem - 16).cast::<__m128i>());
            _mm_storeu_si128(out.add(rem - 16).cast::<__m128i>(), tail_vec);
        } else if rem >= 8 {
            out.cast::<u64>().write_unaligned(src.cast::<u64>().read_unaligned());
            out.add(rem - 8)
                .cast::<u64>()
                .write_unaligned(src.add(rem - 8).cast::<u64>().read_unaligned());
        } else if rem >= 4 {
            out.cast::<u32>().write_unaligned(src.cast::<u32>().read_unaligned());
            out.add(rem - 4)
                .cast::<u32>()
                .write_unaligned(src.add(rem - 4).cast::<u32>().read_unaligned());
        } else if rem >= 2 {
            out.cast::<u16>().write_unaligned(src.cast::<u16>().read_unaligned());
            out.add(rem - 2)
                .cast::<u16>()
                .write_unaligned(src.add(rem - 2).cast::<u16>().read_unaligned());
        } else if rem == 1 {
            out.write(src.read());
        }
    }
}

/// # Safety
///
/// The CPU must support AVX2, `at < input_len`, `input_len - at < 64`, and
/// `input_ptr` must be valid for `input_len` bytes.
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
#[expect(
    clippy::cast_ptr_alignment,
    reason = "unaligned AVX2 loads and stores accept arbitrary byte pointers"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn load_tail_block_64(input_ptr: *const u8, input_len: usize, at: usize) -> (__m256i, __m256i) {
    let tail = input_len - at;
    if input_len >= 64 {
        let shift = 64 - tail;
        let mut buf = MaybeUninit::<[u8; 128]>::uninit();
        // SAFETY: `input_len >= 64` guarantees 64 readable bytes ending at `input_ptr + input_len`,
        // and `1 <= shift <= 63` keeps `buf[shift..shift + 64]` inside the 128-byte buffer.
        unsafe {
            let src = input_ptr.add(input_len - 64);
            let dst = buf.as_mut_ptr().cast::<u8>();
            let zero = _mm256_setzero_si256();
            _mm256_storeu_si256(dst.cast::<__m256i>(), _mm256_loadu_si256(src.cast::<__m256i>()));
            _mm256_storeu_si256(dst.add(32).cast::<__m256i>(), _mm256_loadu_si256(src.add(32).cast::<__m256i>()));
            _mm256_storeu_si256(dst.add(64).cast::<__m256i>(), zero);
            _mm256_storeu_si256(dst.add(96).cast::<__m256i>(), zero);
            let p = dst.add(shift);
            (
                _mm256_loadu_si256(p.cast::<__m256i>()),
                _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
            )
        }
    } else {
        // SAFETY: `0 < tail < 64` and `input_ptr.add(at)` is valid for `tail` bytes.
        unsafe { load_padded_block_64(input_ptr.add(at), tail) }
    }
}

#[cfg(target_arch = "x86_64")]
#[cold]
#[inline(never)]
#[target_feature(enable = "avx2")]
#[expect(clippy::cast_ptr_alignment, reason = "unaligned loads and stores accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn load_padded_block_64(ptr: *const u8, tail: usize) -> (__m256i, __m256i) {
    let mut padded = MaybeUninit::<[u8; 64]>::uninit();
    // SAFETY: caller guarantees `0 < tail < 64` and `ptr` is valid for `tail` bytes.
    unsafe {
        let padded = padded.as_mut_ptr().cast::<u8>();
        fill_padded_block_64(ptr, tail, padded);
        (
            _mm256_loadu_si256(padded.cast::<__m256i>()),
            _mm256_loadu_si256(padded.add(32).cast::<__m256i>()),
        )
    }
}

/// # Safety
///
/// The CPU must support AVX2, BMI1, POPCNT, and PCLMULQDQ, and
/// `storage.accepts_input(input)` must hold.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi1,popcnt,pclmulqdq")]
#[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
#[expect(
    clippy::too_many_lines,
    reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
)]
unsafe fn try_parse_default_borrowed_quoted_x86_clmul<const DELIMITER: u8, const COUNT_LINES: bool>(
    input: &[u8],
    record_start: usize,
    storage: &mut SpanStorage,
) -> BorrowedQuotedOutcome {
    let (spans, scratch) = storage.parts_mut();
    let original_len = spans.len();
    let original_scratch_len = scratch.len();
    macro_rules! decline {
        () => {{
            spans.truncate(original_len);
            scratch.truncate(original_scratch_len);
            return BorrowedQuotedOutcome::Declined;
        }};
    }
    macro_rules! need_more {
        () => {{
            spans.truncate(original_len);
            scratch.truncate(original_scratch_len);
            return BorrowedQuotedOutcome::NeedMore;
        }};
    }
    let v_delim = _mm256_set1_epi8(DELIMITER.cast_signed());
    let v_quote = _mm256_set1_epi8(b'"'.cast_signed());
    let v_nl = _mm256_set1_epi8(b'\n'.cast_signed());
    let input_len = input.len();
    let input_ptr = input.as_ptr();
    let max_base = record_start.saturating_add(MAX_BATCHED_RECORD);
    let limit_128 = input_len.min(max_base);

    let mut base = record_start;
    let mut field_start = record_start;
    let mut inside = 0_u64;
    let mut opening_allowed = 1_u64;
    let mut closing_pending = 0_u64;
    let mut field_escaped = false;
    let mut seen_quotes = 0_u64;
    let mut lines = 0_u64;
    let mut spans_len = original_len;

    macro_rules! load_block {
        ($at:expr) => {{
            if $at + 64 <= input_len {
                // SAFETY: `$at + 64 <= input_len`.
                unsafe {
                    let p = input_ptr.add($at);
                    (
                        _mm256_loadu_si256(p.cast::<__m256i>()),
                        _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
                    )
                }
            } else if $at < input_len {
                // SAFETY: `$at < input_len` and `input_len - $at < 64`.
                unsafe { load_padded_block_64(input_ptr.add($at), input_len - $at) }
            } else {
                need_more!();
            }
        }};
    }

    loop {
        if base >= max_base {
            decline!();
        }
        let (v0, v1, quote_lo, quote_hi) = 'loaded: {
            if inside != 0 {
                while base + 128 <= limit_128 {
                    // SAFETY: `base + 128 <= input_len`.
                    unsafe {
                        let p = input_ptr.add(base);
                        let a0 = _mm256_loadu_si256(p.cast::<__m256i>());
                        let a1 = _mm256_loadu_si256(p.add(32).cast::<__m256i>());
                        let a2 = _mm256_loadu_si256(p.add(64).cast::<__m256i>());
                        let a3 = _mm256_loadu_si256(p.add(96).cast::<__m256i>());
                        let q0 = _mm256_cmpeq_epi8(a0, v_quote);
                        let q1 = _mm256_cmpeq_epi8(a1, v_quote);
                        let q2 = _mm256_cmpeq_epi8(a2, v_quote);
                        let q3 = _mm256_cmpeq_epi8(a3, v_quote);
                        let q01 = _mm256_or_si256(q0, q1);
                        let q23 = _mm256_or_si256(q2, q3);
                        let q_any = _mm256_or_si256(q01, q23);
                        if _mm256_testz_si256(q_any, q_any) == 0 {
                            if _mm256_testz_si256(q01, q01) != 0 {
                                if COUNT_LINES {
                                    let n0 = _mm256_cmpeq_epi8(a0, v_nl);
                                    let n1 = _mm256_cmpeq_epi8(a1, v_nl);
                                    let n01 = _mm256_or_si256(n0, n1);
                                    if _mm256_testz_si256(n01, n01) == 0 {
                                        let m0 = u64::from(_mm256_movemask_epi8(n0).cast_unsigned())
                                            | (u64::from(_mm256_movemask_epi8(n1).cast_unsigned()) << 32);
                                        lines += u64::from(m0.count_ones());
                                    }
                                }
                                base += 64;
                                break 'loaded (a2, a3, q2, q3);
                            }
                            break 'loaded (a0, a1, q0, q1);
                        }
                        if COUNT_LINES {
                            let n0 = _mm256_cmpeq_epi8(a0, v_nl);
                            let n1 = _mm256_cmpeq_epi8(a1, v_nl);
                            let n2 = _mm256_cmpeq_epi8(a2, v_nl);
                            let n3 = _mm256_cmpeq_epi8(a3, v_nl);
                            let n_any = _mm256_or_si256(_mm256_or_si256(n0, n1), _mm256_or_si256(n2, n3));
                            if _mm256_testz_si256(n_any, n_any) == 0 {
                                let m0 = u64::from(_mm256_movemask_epi8(n0).cast_unsigned())
                                    | (u64::from(_mm256_movemask_epi8(n1).cast_unsigned()) << 32);
                                let m1 = u64::from(_mm256_movemask_epi8(n2).cast_unsigned())
                                    | (u64::from(_mm256_movemask_epi8(n3).cast_unsigned()) << 32);
                                lines += u64::from(m0.count_ones() + m1.count_ones());
                            }
                        }
                    }
                    base += 128;
                }
                if base >= max_base {
                    decline!();
                }
            }
            let (v0, v1) = load_block!(base);
            let quote_lo = _mm256_cmpeq_epi8(v0, v_quote);
            let quote_hi = _mm256_cmpeq_epi8(v1, v_quote);
            (v0, v1, quote_lo, quote_hi)
        };
        let eq_q = _mm256_or_si256(quote_lo, quote_hi);

        if inside != 0 && _mm256_testz_si256(eq_q, eq_q) != 0 {
            if base + 64 >= input_len {
                need_more!();
            }
            if COUNT_LINES {
                let newlines = u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v0, v_nl)).cast_unsigned())
                    | (u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v1, v_nl)).cast_unsigned()) << 32);
                lines += u64::from(newlines.count_ones());
            }
            base += 64;
            continue;
        }

        let delim_lo = _mm256_cmpeq_epi8(v0, v_delim);
        let delim_hi = _mm256_cmpeq_epi8(v1, v_delim);
        let nl_lo = _mm256_cmpeq_epi8(v0, v_nl);
        let nl_hi = _mm256_cmpeq_epi8(v1, v_nl);

        if inside == 0 && closing_pending == 0 && !field_escaped && _mm256_testz_si256(eq_q, eq_q) != 0 {
            let delimiters = u64::from(_mm256_movemask_epi8(delim_lo).cast_unsigned())
                | (u64::from(_mm256_movemask_epi8(delim_hi).cast_unsigned()) << 32);
            let newlines =
                u64::from(_mm256_movemask_epi8(nl_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(nl_hi).cast_unsigned()) << 32);
            if delimiters == 0 && newlines == 0 {
                if base + 64 >= input_len {
                    need_more!();
                }
                opening_allowed = 0;
                base += 64;
                if DELIMITER <= b',' {
                    let v45 = _mm256_set1_epi8(45);
                    while base + 128 <= limit_128 {
                        // SAFETY: `base + 128 <= input_len`.
                        let hit = unsafe {
                            let p = input_ptr.add(base);
                            let a0 = _mm256_loadu_si256(p.cast::<__m256i>());
                            let a1 = _mm256_loadu_si256(p.add(32).cast::<__m256i>());
                            let a2 = _mm256_loadu_si256(p.add(64).cast::<__m256i>());
                            let a3 = _mm256_loadu_si256(p.add(96).cast::<__m256i>());
                            let low = _mm256_or_si256(
                                _mm256_or_si256(_mm256_subs_epu8(v45, a0), _mm256_subs_epu8(v45, a1)),
                                _mm256_or_si256(_mm256_subs_epu8(v45, a2), _mm256_subs_epu8(v45, a3)),
                            );
                            if _mm256_testz_si256(low, low) != 0 {
                                false
                            } else {
                                let s0 = _mm256_or_si256(
                                    _mm256_or_si256(_mm256_cmpeq_epi8(a0, v_delim), _mm256_cmpeq_epi8(a0, v_quote)),
                                    _mm256_cmpeq_epi8(a0, v_nl),
                                );
                                let s1 = _mm256_or_si256(
                                    _mm256_or_si256(_mm256_cmpeq_epi8(a1, v_delim), _mm256_cmpeq_epi8(a1, v_quote)),
                                    _mm256_cmpeq_epi8(a1, v_nl),
                                );
                                let s2 = _mm256_or_si256(
                                    _mm256_or_si256(_mm256_cmpeq_epi8(a2, v_delim), _mm256_cmpeq_epi8(a2, v_quote)),
                                    _mm256_cmpeq_epi8(a2, v_nl),
                                );
                                let s3 = _mm256_or_si256(
                                    _mm256_or_si256(_mm256_cmpeq_epi8(a3, v_delim), _mm256_cmpeq_epi8(a3, v_quote)),
                                    _mm256_cmpeq_epi8(a3, v_nl),
                                );
                                let any = _mm256_or_si256(_mm256_or_si256(s0, s1), _mm256_or_si256(s2, s3));
                                _mm256_testz_si256(any, any) == 0
                            }
                        };
                        if hit {
                            break;
                        }
                        base += 128;
                    }
                }
                continue;
            }
            let end_bit = newlines & newlines.wrapping_neg();
            let live = end_bit.wrapping_sub(1);
            let separators = delimiters & live;
            let finish = end_bit != 0;
            if !finish && base + 64 >= input_len {
                need_more!();
            }
            if spans.capacity() - spans_len < 64 {
                let needed = separators.count_ones() as usize + usize::from(finish);
                if spans.capacity() - spans_len < needed {
                    // SAFETY: the `spans_len` spans before it are initialized.
                    unsafe { reserve_block_spans(spans, spans_len) };
                }
            }
            // SAFETY: enough spare slots past `spans_len` are reserved.
            let mut cursor = unsafe { spans.as_mut_ptr().add(spans_len) };
            let output = cursor;
            let mut remaining = separators;
            while remaining != 0 {
                let field_end = base + remaining.trailing_zeros() as usize;
                remaining &= remaining - 1;
                // SAFETY: one reserved slot is available; range is ordered and unquoted.
                unsafe {
                    cursor.write(Span::from_range_unchecked(Source::Input, field_start..field_end, false));
                    cursor = cursor.add(1);
                }
                field_start = field_end + 1;
            }
            // SAFETY: `cursor` advanced from `output` within one allocation.
            spans_len += unsafe { cursor.offset_from_unsigned(output) };
            if finish {
                let newline = base + end_bit.trailing_zeros() as usize;
                // SAFETY: when `newline > field_start`, `newline - 1 < input_len`.
                let carriage_return = newline > field_start && unsafe { *input_ptr.add(newline - 1) } == b'\r';
                let field_end = newline - usize::from(carriage_return);
                // SAFETY: final field owns a reserved slot after the separators.
                unsafe {
                    cursor.write(Span::from_range_unchecked(Source::Input, field_start..field_end, false));
                    spans.set_len(spans_len + 1);
                }
                if COUNT_LINES {
                    lines += 1;
                }
                return BorrowedQuotedOutcome::Parsed {
                    consumed: newline + 1 - record_start,
                    quoted: seen_quotes != 0,
                    lines,
                };
            }
            opening_allowed = separators >> 63;
            base += 64;
            continue;
        }

        let delimiters =
            u64::from(_mm256_movemask_epi8(delim_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(delim_hi).cast_unsigned()) << 32);
        let quotes =
            u64::from(_mm256_movemask_epi8(quote_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(quote_hi).cast_unsigned()) << 32);
        let newlines =
            u64::from(_mm256_movemask_epi8(nl_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(nl_hi).cast_unsigned()) << 32);

        // SAFETY: caller guarantees PCLMULQDQ support.
        let parity = unsafe { quote_parity_clmul(quotes) } ^ inside;
        inside = 0_u64.wrapping_sub(parity >> 63);
        let ends = newlines & !parity;
        let end_bit = ends & ends.wrapping_neg();
        let live = end_bit.wrapping_sub(1);
        let separators = delimiters & !parity & live;
        let opening = quotes & parity & live;
        let closing = quotes & !parity & live;
        let newline = base + end_bit.trailing_zeros() as usize;
        // SAFETY: when `end_bit != 0 && newline > field_start`, `newline - 1 < input_len`.
        let carriage_return = end_bit != 0 && newline > field_start && unsafe { *input_ptr.add(newline - 1) } == b'\r';
        let followers = separators | opening | end_bit | ((end_bit >> 1) * u64::from(carriage_return));
        let closing_err = closing & !(followers >> 1) & (u64::MAX >> 1);
        if opening & !((separators | closing) << 1 | opening_allowed) != 0 || closing_pending & !followers != 0 {
            decline!();
        }
        if closing_err != 0 {
            if base + 64 > input_len && closing_err == (1_u64 << (input_len - base - 1)) {
                need_more!();
            }
            decline!();
        }
        let finish = end_bit != 0;
        if !finish && base + 64 >= input_len {
            need_more!();
        }
        field_escaped |= closing_pending & opening != 0;
        let mut doubled_quotes = closing & (opening >> 1);
        let mut remaining = separators;
        if spans.capacity() - spans_len < 64 {
            let needed = separators.count_ones() as usize + usize::from(finish);
            if spans.capacity() - spans_len < needed {
                // SAFETY: the `spans_len` spans before it are initialized.
                unsafe { reserve_block_spans(spans, spans_len) };
            }
        }
        // SAFETY: enough spare slots past `spans_len` are reserved.
        let mut cursor = unsafe { spans.as_mut_ptr().add(spans_len) };
        let output = cursor;
        if doubled_quotes != 0 || field_escaped {
            while remaining != 0 {
                let separator_bit = remaining & remaining.wrapping_neg();
                remaining &= remaining - 1;
                let field_end = base + separator_bit.trailing_zeros() as usize;
                let field_dq = doubled_quotes & separator_bit.wrapping_sub(1);
                doubled_quotes &= separator_bit.wrapping_neg();
                let had_prior_escape = field_escaped;
                field_escaped = false;
                let span = if had_prior_escape {
                    // SAFETY: AVX2+BMI1 enabled by caller's target_feature and
                    // `field_start + 1 <= field_end - 1 <= input.len()`.
                    unsafe { unescape_borrowed_field_avx2(input.get_unchecked(field_start + 1..field_end - 1), scratch) }
                } else if field_dq != 0 {
                    // SAFETY: all `""` positions in this field lie in `field_dq` within `base..base+64`.
                    unsafe {
                        let cstart = field_start + 1;
                        let cend = field_end - 1;
                        let max_len = cend - cstart;
                        let scratch_start = scratch.len();
                        if scratch.capacity() - scratch_start < max_len + 16 {
                            scratch.reserve(max_len + 16);
                        }
                        let base_dst = scratch.as_mut_ptr();
                        let mut dst = base_dst.add(scratch_start);
                        let mut src_pos = cstart;
                        let mut dq = field_dq;
                        while dq != 0 {
                            let q_pos = base + dq.trailing_zeros() as usize;
                            dq &= dq - 1;
                            let seg_len = q_pos + 1 - src_pos;
                            let src = input_ptr.add(src_pos);
                            if seg_len <= 8 && input_len - src_pos >= 8 {
                                dst.cast::<u64>().write_unaligned(src.cast::<u64>().read_unaligned());
                            } else {
                                ptr::copy_nonoverlapping(src, dst, seg_len);
                            }
                            dst = dst.add(seg_len);
                            src_pos = q_pos + 2;
                        }
                        let tail_len = cend - src_pos;
                        if tail_len != 0 {
                            let src = input_ptr.add(src_pos);
                            if tail_len <= 8 && input_len - src_pos >= 8 {
                                dst.cast::<u64>().write_unaligned(src.cast::<u64>().read_unaligned());
                            } else {
                                ptr::copy_nonoverlapping(src, dst, tail_len);
                            }
                            dst = dst.add(tail_len);
                        }
                        let new_len = dst.offset_from_unsigned(base_dst);
                        scratch.set_len(new_len);
                        Span::from_valid_range(Source::Scratch, scratch_start..new_len, true)
                    }
                } else {
                    // SAFETY: `field_start <= field_end < input.len()`.
                    unsafe {
                        let is_quoted = *input_ptr.add(field_start) == b'"';
                        let trim = usize::from(is_quoted);
                        Span::from_range_unchecked(Source::Input, field_start + trim..field_end - trim, is_quoted)
                    }
                };
                // SAFETY: each separator owns a reserved slot.
                unsafe {
                    cursor.write(span);
                    cursor = cursor.add(1);
                }
                field_start = field_end + 1;
                if doubled_quotes == 0 {
                    break;
                }
            }
        }
        if remaining != 0 {
            if field_start >= base && (opening >> (field_start - base)) == 0 {
                while remaining != 0 {
                    let field_end = base + remaining.trailing_zeros() as usize;
                    remaining &= remaining - 1;
                    // SAFETY: no opening quote exists at or after `field_start` in this block.
                    unsafe {
                        cursor.write(Span::from_range_unchecked(Source::Input, field_start..field_end, false));
                        cursor = cursor.add(1);
                    }
                    field_start = field_end + 1;
                }
            } else {
                while remaining != 0 {
                    let field_end = base + remaining.trailing_zeros() as usize;
                    remaining &= remaining - 1;
                    // SAFETY: separators arrive in increasing order within `input`, and
                    // `field_start <= field_end < input_len`.
                    unsafe {
                        let is_quoted = *input_ptr.add(field_start) == b'"';
                        let trim = usize::from(is_quoted);
                        cursor.write(Span::from_range_unchecked(
                            Source::Input,
                            field_start + trim..field_end - trim,
                            is_quoted,
                        ));
                        cursor = cursor.add(1);
                    }
                    field_start = field_end + 1;
                }
            }
        }
        // SAFETY: `cursor` advanced from `output` within one allocation.
        spans_len += unsafe { cursor.offset_from_unsigned(output) };
        if finish {
            let field_end = newline - usize::from(carriage_return);
            // SAFETY: final field owns a reserved slot after the separators.
            unsafe {
                let span = if field_escaped || doubled_quotes != 0 {
                    unescape_borrowed_field_avx2(input.get_unchecked(field_start + 1..field_end - 1), scratch)
                } else {
                    let is_quoted = field_start < field_end && *input_ptr.add(field_start) == b'"';
                    let trim = usize::from(is_quoted);
                    Span::from_range_unchecked(Source::Input, field_start + trim..field_end - trim, is_quoted)
                };
                cursor.write(span);
                spans.set_len(spans_len + 1);
            }
            if COUNT_LINES {
                lines += u64::from((newlines & live).count_ones()) + 1;
            }
            return BorrowedQuotedOutcome::Parsed {
                consumed: newline + 1 - record_start,
                quoted: seen_quotes | quotes & live != 0,
                lines,
            };
        }
        field_escaped |= doubled_quotes != 0;
        opening_allowed = (separators | closing) >> 63;
        closing_pending = closing >> 63;
        seen_quotes |= quotes;
        if COUNT_LINES {
            lines += u64::from(newlines.count_ones());
        }
        base += 64;
    }
}

/// # Safety
///
/// The CPU must support the enabled SIMD features, and `storage.accepts_input(input)`
/// must hold, so every offset into `input` can be packed into a span.
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "avx2,popcnt"))]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
#[expect(
    clippy::too_many_lines,
    reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
)]
unsafe fn try_parse_default_borrowed_quoted_simd<const DELIMITER: u8, const COUNT_LINES: bool>(
    input: &[u8],
    record_start: usize,
    storage: &mut SpanStorage,
) -> Option<(usize, bool, u64)> {
    let (spans, scratch) = storage.parts_mut();
    let original_len = spans.len();
    let original_scratch_len = scratch.len();
    macro_rules! decline {
        () => {{
            spans.truncate(original_len);
            scratch.truncate(original_scratch_len);
            return None;
        }};
    }
    let mut base = record_start;
    let mut field_start = record_start;
    let mut inside = 0_u64;
    // Bit 0: the byte before `base` may precede an opening quote.
    let mut opening_allowed = 1_u64;
    // Bit 0: the byte before `base` is a closing quote awaiting its successor.
    let mut closing_pending = 0_u64;
    let mut field_escaped = false;
    let mut seen_quotes = 0_u64;
    let mut lines = 0;
    let mut padded: Option<[u8; 64]> = None;
    #[cfg(test)]
    let mut attempts = 0;
    loop {
        loop {
            #[cfg(test)]
            {
                attempts += 1;
                assert!(attempts <= 4 * (MAX_BATCHED_RECORD / 64 + 1));
            }
            if inside == 0 {
                break;
            }
            if base - record_start >= MAX_BATCHED_RECORD {
                decline!();
            }
            #[cfg(test)]
            assert!(base >= record_start && base - record_start < MAX_BATCHED_RECORD);
            let Some(block) = padded_block(input, base, &mut padded) else {
                decline!();
            };
            #[cfg(test)]
            BORROWED_QUOTED_MASK_WORK.with(|count| {
                let (full, run) = count.get();
                count.set((full, run + 1));
            });
            let (quotes, newlines) = borrowed_quote_run_masks(block, COUNT_LINES);
            let skipped = quotes.trailing_zeros();
            lines += quoted_prefix_lines(newlines, skipped, COUNT_LINES);
            if quotes != 0 {
                base += skipped as usize;
                break;
            }
            base += 64;
        }
        if base - record_start >= MAX_BATCHED_RECORD {
            decline!();
        }
        #[cfg(test)]
        assert!(base >= record_start && base - record_start < MAX_BATCHED_RECORD);
        let Some(block) = padded_block(input, base, &mut padded) else {
            decline!();
        };
        #[cfg(test)]
        BORROWED_QUOTED_MASK_WORK.with(|count| {
            let (full, run) = count.get();
            count.set((full + 1, run));
        });
        let [delimiters, quotes, newlines] = borrowed_masks::<DELIMITER>(block);
        let parity = quote_parity(quotes) ^ inside;
        inside = 0_u64.wrapping_sub(parity >> 63);
        let ends = newlines & !parity;
        let end_bit = ends & ends.wrapping_neg();
        let live = end_bit.wrapping_sub(1);
        let separators = delimiters & !parity & live;
        let opening = quotes & parity & live;
        let closing = quotes & !parity & live;
        let newline = base + end_bit.trailing_zeros() as usize;
        let carriage_return = end_bit != 0 && newline > field_start && input[newline - 1] == b'\r';
        let followers = separators | opening | end_bit | ((end_bit >> 1) * u64::from(carriage_return));
        if opening & !((separators | closing) << 1 | opening_allowed) != 0
            || closing & !(followers >> 1) & (u64::MAX >> 1) != 0
            || closing_pending & !followers != 0
        {
            decline!();
        }
        field_escaped |= closing_pending & opening != 0;
        let mut doubled_quotes = closing & (opening >> 1);
        let mut remaining = separators;
        let finish = end_bit != 0;
        let added = separators.count_ones() as usize + usize::from(finish);
        spans.reserve(added);
        let spans_len = spans.len();
        // SAFETY: `reserve` made room for `added` spans past `spans_len`.
        let output = unsafe { spans.as_mut_ptr().add(spans_len) };
        let mut written = 0;
        while remaining != 0 {
            let separator_bit = remaining & remaining.wrapping_neg();
            remaining &= remaining - 1;
            let field_end = base + separator_bit.trailing_zeros() as usize;
            let escaped = field_escaped || doubled_quotes & separator_bit.wrapping_sub(1) != 0;
            doubled_quotes &= separator_bit.wrapping_neg();
            // #[gamma::skip(assign_value.default, tag = "equivalent", reason = "the bool default is exactly the false value being assigned")]
            field_escaped = false;
            // SAFETY: the separators arrive in increasing order, so the range
            // is ordered, and the caller's `accepts_input` bounds both ends.
            let span = unsafe { borrowed_field_span(input, scratch, field_start..field_end, escaped) };
            #[cfg(test)]
            assert!(written < added, "quoted separators exceed their reserved span table");
            // SAFETY: each separator owns one of the `added` reserved slots.
            unsafe { output.add(written).write(span) };
            written += 1;
            field_start = field_end + 1;
        }
        if finish {
            let field_end = newline - usize::from(carriage_return);
            #[cfg(test)]
            assert!(written < added, "the quoted final field needs a reserved span slot");
            // SAFETY: the final field owns the last reserved slot, and its
            // range is ordered and bounded as for the separator fields.
            unsafe {
                let span = borrowed_field_span(input, scratch, field_start..field_end, field_escaped || doubled_quotes != 0);
                output.add(written).write(span);
                spans.set_len(spans_len + written + 1);
            }
            if COUNT_LINES {
                lines += u64::from((newlines & live).count_ones()) + 1;
            }
            return Some((newline + 1 - record_start, seen_quotes | quotes & live != 0, lines));
        }
        // SAFETY: the `written` slots past `spans_len` were initialized above.
        unsafe { spans.set_len(spans_len + written) };
        field_escaped |= doubled_quotes != 0;
        opening_allowed = (separators | closing) >> 63;
        closing_pending = closing >> 63;
        seen_quotes |= quotes;
        if COUNT_LINES {
            lines += u64::from(newlines.count_ones());
        }
        base += 64;
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
fn borrowed_masks<const DELIMITER: u8>(block: &[u8; 64]) -> [u64; 3] {
    let (halves, _) = block.as_chunks::<32>();
    let (d0, q0, n0) = csv_masks_avx2::<DELIMITER>(&halves[0]);
    let (d1, q1, n1) = csv_masks_avx2::<DELIMITER>(&halves[1]);
    [
        u64::from(d0) | (u64::from(d1) << 32),
        u64::from(q0) | (u64::from(q1) << 32),
        u64::from(n0) | (u64::from(n1) << 32),
    ]
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[inline(always)]
#[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
fn quoted_prefix_lines(newlines: u64, skipped: u32, count_lines: bool) -> u64 {
    if !count_lines {
        // #[gamma::skip(return_value.default, reason = "the explicit u64 zero is exactly Default::default()")]
        return 0;
    }
    let prefix = if skipped == 64 { u64::MAX } else { (1 << skipped) - 1 };
    u64::from((newlines & prefix).count_ones())
}

#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
fn borrowed_quote_run_masks(block: &[u8; 64], count_lines: bool) -> (u64, u64) {
    let (halves, _) = block.as_chunks::<32>();
    if count_lines {
        let (q0, n0) = byte_pair_masks_avx2::<b'"', b'\n'>(&halves[0]);
        let (q1, n1) = byte_pair_masks_avx2::<b'"', b'\n'>(&halves[1]);
        (u64::from(q0) | (u64::from(q1) << 32), u64::from(n0) | (u64::from(n1) << 32))
    } else {
        let quotes = u64::from(byte_mask_avx2::<b'"'>(&halves[0])) | (u64::from(byte_mask_avx2::<b'"'>(&halves[1])) << 32);
        (quotes, { 0 })
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
#[inline]
fn borrowed_masks<const DELIMITER: u8>(block: &[u8; 64]) -> [u64; 3] {
    crate::quote_scan::byte_masks_neon(block, [DELIMITER, b'"', b'\n'])
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
#[inline]
fn borrowed_quote_run_masks(block: &[u8; 64], count_lines: bool) -> (u64, u64) {
    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "the sole caller ignores newline masks when COUNT_LINES is false; computing the additional mask cannot affect output, allocations, or mask-call counts")]
    if count_lines {
        crate::quote_scan::byte_masks_neon(block, *b"\"\n").into()
    } else {
        (crate::quote_scan::byte_masks_neon(block, *b"\"")[0], {
            // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "the sole caller never consumes the newline mask when line counting is disabled")]
            0
        })
    }
}

/// The `N` bytes of `input` at `at`, zero-padded past its end.
///
/// The padding holds no delimiter, quote or line feed, so a record that ends
/// inside it still classifies exactly. Returns `None` when nothing is left.
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[inline]
fn padded_block<'a, const N: usize>(input: &'a [u8], at: usize, padded: &'a mut Option<[u8; N]>) -> Option<&'a [u8; N]> {
    let remaining = input.get(at..)?;
    if let Some(block) = remaining.first_chunk::<N>() {
        return Some(block);
    }
    if remaining.is_empty() {
        // #[gamma::skip(return_value.default, reason = "the explicit Option::None is exactly Default::default()")]
        return None;
    }
    Some(padded.insert(padded_tail(remaining)))
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[cold]
fn padded_tail<const N: usize>(remaining: &[u8]) -> [u8; N] {
    let mut block = [0; N];
    block[..remaining.len()].copy_from_slice(remaining);
    block
}

/// The span of one field of a borrowed record whose quotes are validated.
///
/// A field that opens with a quote is quoted from its first byte to its last;
/// its content stays in place unless it holds an escaped quote, in which case
/// it is unescaped into `scratch`.
///
/// # Safety
///
/// `field` must be ordered, end at most at `Span::MAX_OFFSET`, and start at an
/// index of `input`.
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "the quoted borrowed kernel calls this once per field; a call frame would dominate its cost"
)]
unsafe fn borrowed_field_span(input: &[u8], scratch: &mut Vec<u8>, field: Range<usize>, escaped: bool) -> Span {
    #[cfg(test)]
    assert!(
        field.start <= field.end && field.end <= input.len() && field.start < input.len(),
        "a borrowed field must lie within readable input"
    );
    if escaped {
        #[cfg(test)]
        assert!(
            field.end - field.start >= 2 && input[field.start] == b'"' && input[field.end - 1] == b'"',
            "an escaped borrowed field must include both quotes"
        );
        return unescape_borrowed_field(&input[field.start + 1..field.end - 1], scratch);
    }
    // SAFETY: caller guarantees `field.start < input.len()`.
    let quoted = unsafe { *input.get_unchecked(field.start) } == b'"';
    #[cfg(test)]
    assert!(!quoted || field.end - field.start >= 2);
    let trim = usize::from(quoted);
    // SAFETY: a quoted field opens and closes with a quote, so trimming one
    // byte from each end keeps the caller's ordered, bounded range ordered.
    unsafe { Span::from_range_unchecked(Source::Input, field.start + trim..field.end - trim, quoted) }
}

/// AVX2/SSE2 fast path for copying quoted content into `scratch` with every
/// doubled quote collapsed to a single quote.
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2,bmi1")]
#[expect(
    clippy::cast_ptr_alignment,
    reason = "AVX2/SSE2 unaligned loads and stores accept arbitrary byte pointers"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn unescape_into_vec_avx2(content: &[u8], out: &mut Vec<u8>) {
    use core::arch::x86_64::_mm_cvtsi64_si128;

    let out_start = out.len();
    let clen = content.len();
    if out.capacity() - out_start < clen {
        out.reserve(clen);
    }
    let src = content.as_ptr();
    // SAFETY: `out` has spare capacity for `clen` bytes, `dst - out_start <= pos`
    // holds at every step so an unconditional `k`-byte store when `pos + k <= clen` stays
    // within `out_start + clen`, and `content` does not alias `out`.
    unsafe {
        let mut dst = out.as_mut_ptr().add(out_start);
        let mut pos = 0usize;
        if clen >= 32 {
            let vq = _mm256_set1_epi8(b'"'.cast_signed());
            while pos + 32 <= clen {
                let v = _mm256_loadu_si256(src.add(pos).cast::<__m256i>());
                let mask = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, vq)).cast_unsigned();
                _mm256_storeu_si256(dst.cast::<__m256i>(), v);
                if mask == 0 {
                    dst = dst.add(32);
                    pos += 32;
                } else {
                    let rel = mask.trailing_zeros() as usize;
                    dst = dst.add(rel + 1);
                    pos += rel + 2;
                }
            }
        }
        if pos + 16 <= clen {
            let vq16 = _mm_set1_epi8(b'"'.cast_signed());
            while pos + 16 <= clen {
                let v = _mm_loadu_si128(src.add(pos).cast::<__m128i>());
                let mask = _mm_movemask_epi8(_mm_cmpeq_epi8(v, vq16)).cast_unsigned();
                _mm_storeu_si128(dst.cast::<__m128i>(), v);
                if mask == 0 {
                    dst = dst.add(16);
                    pos += 16;
                } else {
                    let rel = mask.trailing_zeros() as usize;
                    dst = dst.add(rel + 1);
                    pos += rel + 2;
                }
            }
        }
        if pos + 8 <= clen {
            let vq8 = _mm_set1_epi8(b'"'.cast_signed());
            while pos + 8 <= clen {
                let word = src.add(pos).cast::<u64>().read_unaligned();
                dst.cast::<u64>().write_unaligned(word);
                let v = _mm_cvtsi64_si128(word.cast_signed());
                let mask = (_mm_movemask_epi8(_mm_cmpeq_epi8(v, vq8)) & 0xff).cast_unsigned();
                if mask == 0 {
                    dst = dst.add(8);
                    pos += 8;
                } else {
                    let rel = mask.trailing_zeros() as usize;
                    dst = dst.add(rel + 1);
                    pos += rel + 2;
                }
            }
        }
        while pos < clen {
            let b = *src.add(pos);
            dst.write(b);
            dst = dst.add(1);
            pos += 1 + usize::from(b == b'"');
        }
        let new_len = dst.offset_from_unsigned(out.as_ptr());
        out.set_len(new_len);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi1")]
unsafe fn unescape_borrowed_field_avx2(content: &[u8], scratch: &mut Vec<u8>) -> Span {
    let scratch_start = scratch.len();
    // SAFETY: caller guarantees AVX2 and BMI1 support.
    unsafe { unescape_into_vec_avx2(content, scratch) };
    Span::from_valid_range(Source::Scratch, scratch_start..scratch.len(), true)
}

#[cfg(target_arch = "x86_64")]
#[cold]
#[inline(never)]
unsafe fn reserve_owned_bytes(bytes: &mut Vec<u8>, bytes_len: usize, needed: usize) -> (*mut u8, usize) {
    // SAFETY: caller guarantees `bytes_len <= bytes.capacity()` and `..bytes_len` are initialized.
    unsafe { bytes.set_len(bytes_len) };
    let grow = if bytes.capacity() == 0 { needed.max(64) } else { needed };
    bytes.reserve(grow);
    (bytes.as_mut_ptr(), bytes.capacity())
}

/// Quote state reported by [`try_parse_default_owned_quoted`] and
/// [`try_parse_default_owned_quoted_with_token`].
#[cfg(target_arch = "x86_64")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OwnedQuoteState {
    /// The record contained no quote bytes.
    Unquoted,
    /// The record contained quotes and started with a quote byte.
    LeadingQuoted,
    /// The record contained quotes and did not start with a quote byte.
    InteriorQuoted,
}

#[cfg(target_arch = "x86_64")]
impl OwnedQuoteState {
    /// Returns `true` when the record contained any quote byte.
    #[inline]
    #[must_use]
    pub const fn saw_quotes(self) -> bool {
        !matches!(self, Self::Unquoted)
    }

    /// Returns `true` when the record contained a quote byte and did not start
    /// with one.
    #[inline]
    #[must_use]
    pub const fn is_interior(self) -> bool {
        matches!(self, Self::InteriorQuoted)
    }
}

/// Zero-sized proof token that the current x86-64 CPU supports AVX2, BMI1,
/// BMI2, POPCNT, and PCLMULQDQ for [`try_parse_default_owned_quoted_with_token`].
#[cfg(target_arch = "x86_64")]
#[derive(Clone, Copy, Debug)]
pub struct OwnedQuotedClmulToken(());

/// Detect once whether the current CPU supports the AVX2 + PCLMULQDQ owned
/// quoted parser kernel.
#[cfg(target_arch = "x86_64")]
#[inline]
#[must_use]
pub fn owned_quoted_clmul_token() -> Option<OwnedQuotedClmulToken> {
    x86_has_all(X86_FEAT_AVX2 | X86_FEAT_BMI1 | X86_FEAT_BMI2 | X86_FEAT_POPCNT | X86_FEAT_PCLMULQDQ).then_some(OwnedQuotedClmulToken(()))
}

/// Parse one potentially quoted record under the default limits into owned
/// storage using AVX2 and PCLMULQDQ with a pre-verified CPU feature token.
///
/// See [`try_parse_default_owned_quoted`] for the return tuple and rollback
/// contract.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "calls the target-feature kernel directly without a per-row feature check or wrapper frame"
)]
pub fn try_parse_default_owned_quoted_with_token<const DELIMITER: u8, const CERTIFY_ASCII: bool, const COUNT_LINES: bool>(
    _token: OwnedQuotedClmulToken,
    input: &[u8],
    record_start: usize,
    output: &mut RecordStorage,
) -> Option<(usize, OwnedQuoteState, u64)> {
    const {
        assert_kernel_delimiter(DELIMITER);
    }
    // SAFETY: constructing `OwnedQuotedClmulToken` proved AVX2, BMI1, BMI2,
    // POPCNT, and PCLMULQDQ support.
    unsafe { try_parse_default_owned_quoted_x86_clmul::<DELIMITER, CERTIFY_ASCII, COUNT_LINES>(input, record_start, output) }
}

/// Parse one potentially quoted record under the default limits into owned
/// storage using AVX2 and PCLMULQDQ after detecting CPU features at runtime.
///
/// Returns `(bytes_consumed, quote_state, newlines_in_record)` on success.
/// On `None`, `output` is restored to its state prior to the call.
#[cfg(target_arch = "x86_64")]
#[inline]
pub fn try_parse_default_owned_quoted<const DELIMITER: u8, const CERTIFY_ASCII: bool, const COUNT_LINES: bool>(
    input: &[u8],
    record_start: usize,
    output: &mut RecordStorage,
) -> Option<(usize, OwnedQuoteState, u64)> {
    if let Some(token) = owned_quoted_clmul_token() {
        return try_parse_default_owned_quoted_with_token::<DELIMITER, CERTIFY_ASCII, COUNT_LINES>(token, input, record_start, output);
    }
    no_simd_option()
}

/// # Safety
///
/// The CPU must support AVX2, BMI1, BMI2, POPCNT, and PCLMULQDQ.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt,pclmulqdq")]
#[expect(
    clippy::cast_ptr_alignment,
    reason = "AVX2/SSE2 unaligned loads and stores accept arbitrary byte pointers"
)]
#[expect(
    clippy::too_many_lines,
    reason = "shares live output pointer/length/capacity, inline SIMD scan/emit state, and one rollback boundary; reconsider only if split helpers preserve codegen without spilling"
)]
#[expect(
    unused_assignments,
    reason = "field-emission macros refresh local buffer state for subsequent fields"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn try_parse_default_owned_quoted_x86_clmul<const DELIMITER: u8, const CERTIFY_ASCII: bool, const COUNT_LINES: bool>(
    input: &[u8],
    record_start: usize,
    output: &mut RecordStorage,
) -> Option<(usize, OwnedQuoteState, u64)> {
    let prefix_ascii = CERTIFY_ASCII && output.is_ascii_certified();
    let (bytes, ends) = output.parts_mut_preserve_ascii();
    let initial_bytes = bytes.len();
    let initial_fields = ends.len();
    let mut bytes_ptr = bytes.as_mut_ptr();
    let mut bytes_len = initial_bytes;
    let mut bytes_cap = bytes.capacity();
    macro_rules! decline {
        () => {{
            bytes.truncate(initial_bytes);
            ends.truncate(initial_fields);
            return None;
        }};
    }
    let v_delim = _mm256_set1_epi8(DELIMITER.cast_signed());
    let v_quote = _mm256_set1_epi8(b'"'.cast_signed());
    let v_nl = _mm256_set1_epi8(b'\n'.cast_signed());
    let input_len = input.len();
    let input_ptr = input.as_ptr();
    let max_base = record_start.saturating_add(MAX_BATCHED_RECORD);
    let limit_128 = input_len.min(max_base);

    let mut base = record_start;
    let mut field_start = record_start;
    let mut streamed_to = 0_usize;
    let mut inside = 0_u64;
    let mut opening_allowed = 1_u64;
    let mut closing_pending = 0_u64;
    let mut field_escaped = false;
    let mut seen_quotes = 0_u64;
    let mut lines = 0_u64;
    let mut ends_len = initial_fields;
    let mut ends_cap = ends.capacity();
    let mut ascii_high = _mm256_setzero_si256();

    macro_rules! emit_raw {
        ($start:expr, $end:expr, $cursor:expr) => {{
            let start = $start;
            let len = $end - start;
            if bytes_cap - bytes_len < len {
                let (p, c) = reserve_owned_bytes(bytes, bytes_len, len);
                bytes_ptr = p;
                bytes_cap = c;
            }
            let src = input_ptr.add(start);
            let dst = bytes_ptr.add(bytes_len);
            let dst_spare = bytes_cap - bytes_len;
            if len <= 16 && dst_spare >= 16 && input_len - start >= 16 {
                let v = _mm_loadu_si128(src.cast::<__m128i>());
                _mm_storeu_si128(dst.cast::<__m128i>(), v);
            } else if len <= 32 && dst_spare >= 32 && input_len - start >= 32 {
                let v = _mm256_loadu_si256(src.cast::<__m256i>());
                _mm256_storeu_si256(dst.cast::<__m256i>(), v);
            } else {
                ptr::copy_nonoverlapping(src, dst, len);
            }
            bytes_len += len;
            $cursor.write(bytes_len);
            $cursor = $cursor.add(1);
        }};
    }

    macro_rules! emit_raw_fast {
        ($start:expr, $end:expr, $cursor:expr) => {{
            let start = $start;
            let len = $end - start;
            let src = input_ptr.add(start);
            let dst = bytes_ptr.add(bytes_len);
            if len <= 16 {
                let v = _mm_loadu_si128(src.cast::<__m128i>());
                _mm_storeu_si128(dst.cast::<__m128i>(), v);
            } else if len <= 32 {
                let v = _mm256_loadu_si256(src.cast::<__m256i>());
                _mm256_storeu_si256(dst.cast::<__m256i>(), v);
            } else {
                ptr::copy_nonoverlapping(src, dst, len);
            }
            bytes_len += len;
            $cursor.write(bytes_len);
            $cursor = $cursor.add(1);
        }};
    }

    macro_rules! emit_escaped_mask {
        ($cstart:expr, $cend:expr, $dq:expr, $cursor:expr) => {{
            let cstart = $cstart;
            let cend = $cend;
            let max_len = cend - cstart;
            if bytes_cap - bytes_len < max_len {
                let (p, c) = reserve_owned_bytes(bytes, bytes_len, max_len);
                bytes_ptr = p;
                bytes_cap = c;
            }
            let mut dq = $dq;
            let dst_spare = bytes_cap - bytes_len;
            if dq & (dq - 1) == 0 {
                let q_pos = base + dq.trailing_zeros() as usize;
                let seg_len = q_pos + 1 - cstart;
                if max_len <= 16 && dst_spare >= 32 && input_len - cstart >= 32 {
                    let src = input_ptr.add(cstart);
                    let dst = bytes_ptr.add(bytes_len);
                    _mm_storeu_si128(dst.cast::<__m128i>(), _mm_loadu_si128(src.cast::<__m128i>()));
                    _mm_storeu_si128(
                        dst.add(seg_len).cast::<__m128i>(),
                        _mm_loadu_si128(src.add(seg_len + 1).cast::<__m128i>()),
                    );
                    bytes_len += max_len - 1;
                    $cursor.write(bytes_len);
                    $cursor = $cursor.add(1);
                } else if seg_len <= 8 && max_len - seg_len <= 9 && dst_spare >= 16 && input_len - cstart >= 17 {
                    let src = input_ptr.add(cstart);
                    let dst = bytes_ptr.add(bytes_len);
                    dst.cast::<u64>().write_unaligned(src.cast::<u64>().read_unaligned());
                    dst.add(seg_len)
                        .cast::<u64>()
                        .write_unaligned(src.add(seg_len + 1).cast::<u64>().read_unaligned());
                    bytes_len += max_len - 1;
                    $cursor.write(bytes_len);
                    $cursor = $cursor.add(1);
                } else if max_len <= 16 {
                    let src = input_ptr.add(cstart);
                    let dst = bytes_ptr.add(bytes_len);
                    let mut i = 0;
                    while i < seg_len {
                        *dst.add(i) = *src.add(i);
                        i += 1;
                    }
                    let tail_len = cend - (q_pos + 2);
                    let mut j = 0;
                    while j < tail_len {
                        *dst.add(seg_len + j) = *src.add(seg_len + 1 + j);
                        j += 1;
                    }
                    bytes_len += max_len - 1;
                    $cursor.write(bytes_len);
                    $cursor = $cursor.add(1);
                } else {
                    let mut dst = bytes_ptr.add(bytes_len);
                    ptr::copy_nonoverlapping(input_ptr.add(cstart), dst, seg_len);
                    dst = dst.add(seg_len);
                    let tail_len = cend - (q_pos + 2);
                    if tail_len != 0 {
                        ptr::copy_nonoverlapping(input_ptr.add(q_pos + 2), dst, tail_len);
                    }
                    bytes_len += max_len - 1;
                    $cursor.write(bytes_len);
                    $cursor = $cursor.add(1);
                }
            } else {
                let mut dst = bytes_ptr.add(bytes_len);
                let mut src_pos = cstart;
                while dq != 0 {
                    let q_pos = base + dq.trailing_zeros() as usize;
                    dq &= dq - 1;
                    let seg_len = q_pos + 1 - src_pos;
                    ptr::copy_nonoverlapping(input_ptr.add(src_pos), dst, seg_len);
                    dst = dst.add(seg_len);
                    src_pos = q_pos + 2;
                }
                let tail_len = cend - src_pos;
                if tail_len != 0 {
                    ptr::copy_nonoverlapping(input_ptr.add(src_pos), dst, tail_len);
                    dst = dst.add(tail_len);
                }
                bytes_len = dst.offset_from_unsigned(bytes_ptr);
                $cursor.write(bytes_len);
                $cursor = $cursor.add(1);
            }
        }};
    }

    macro_rules! emit_escaped_mask_fast {
        ($cstart:expr, $cend:expr, $dq:expr, $cursor:expr) => {{
            let cstart = $cstart;
            let cend = $cend;
            let max_len = cend - cstart;
            let mut dq = $dq;
            if dq & (dq - 1) == 0 && max_len <= 16 {
                let q_pos = base + dq.trailing_zeros() as usize;
                let seg_len = q_pos + 1 - cstart;
                let src = input_ptr.add(cstart);
                let dst = bytes_ptr.add(bytes_len);
                _mm_storeu_si128(dst.cast::<__m128i>(), _mm_loadu_si128(src.cast::<__m128i>()));
                _mm_storeu_si128(
                    dst.add(seg_len).cast::<__m128i>(),
                    _mm_loadu_si128(src.add(seg_len + 1).cast::<__m128i>()),
                );
                bytes_len += max_len - 1;
                $cursor.write(bytes_len);
                $cursor = $cursor.add(1);
            } else {
                let mut dst = bytes_ptr.add(bytes_len);
                let mut src_pos = cstart;
                while dq != 0 {
                    let q_pos = base + dq.trailing_zeros() as usize;
                    dq &= dq - 1;
                    let seg_len = q_pos + 1 - src_pos;
                    ptr::copy_nonoverlapping(input_ptr.add(src_pos), dst, seg_len);
                    dst = dst.add(seg_len);
                    src_pos = q_pos + 2;
                }
                let tail_len = cend - src_pos;
                if tail_len != 0 {
                    ptr::copy_nonoverlapping(input_ptr.add(src_pos), dst, tail_len);
                    dst = dst.add(tail_len);
                }
                bytes_len = dst.offset_from_unsigned(bytes_ptr);
                $cursor.write(bytes_len);
                $cursor = $cursor.add(1);
            }
        }};
    }

    macro_rules! emit_escaped_slow {
        ($cstart:expr, $cend:expr, $cursor:expr) => {{
            bytes.set_len(bytes_len);
            unescape_into_vec_avx2(input.get_unchecked($cstart..$cend), bytes);
            bytes_ptr = bytes.as_mut_ptr();
            bytes_len = bytes.len();
            bytes_cap = bytes.capacity();
            $cursor.write(bytes_len);
            $cursor = $cursor.add(1);
        }};
    }

    macro_rules! quote_flags {
        ($saw_quotes:expr) => {{
            if !$saw_quotes {
                OwnedQuoteState::Unquoted
            } else {
                // SAFETY: `$saw_quotes` is true only after scanning at least one byte from `record_start < input_len`.
                let interior = unsafe { *input_ptr.add(record_start) != b'"' };
                if interior {
                    OwnedQuoteState::InteriorQuoted
                } else {
                    OwnedQuoteState::LeadingQuoted
                }
            }
        }};
    }

    macro_rules! append_packed_block_quoted_64 {
        ($block_ptr:expr, $len:expr, $exact_bytes:expr, $removed:expr, $delimiters:expr, $finish_record:expr) => {{
            let block_ptr: *const u8 = $block_ptr;
            let len: usize = $len;
            let exact_bytes: usize = $exact_bytes;
            let removed: u64 = $removed;
            let mut delimiters: u64 = $delimiters;
            let base_out = bytes_len;
            if exact_bytes != 0 {
                let mut dst = bytes_ptr.add(base_out);
                let mut rem = if len < 64 { removed | (!0_u64 << len) } else { removed };
                let mut offset = 0usize;
                loop {
                    #[expect(clippy::cast_possible_truncation, reason = "extracts low 8-bit lane mask")]
                    let r = rem as u8;
                    let word = block_ptr.add(offset).cast::<u64>().read_unaligned();
                    let packed = pack_bytes_bmi2(word, r);
                    dst.cast::<u64>().write_unaligned(packed);
                    dst = dst.add((!r).count_ones() as usize);
                    rem >>= 8;
                    offset += 8;
                    if offset >= len {
                        break;
                    }
                }
            }
            bytes_len = base_out + exact_bytes;

            let mut ends_ptr = ends.as_mut_ptr().add(ends_len);
            let keep = !removed;
            while delimiters != 0 {
                let before_mask = _blsmsk_u64(delimiters);
                delimiters = _blsr_u64(delimiters);
                let kept_before = (keep & before_mask).count_ones() as usize;
                ends_ptr.write(base_out + kept_before);
                ends_ptr = ends_ptr.add(1);
            }
            if $finish_record {
                ends_ptr.write(bytes_len);
                ends_ptr = ends_ptr.add(1);
            }
            ends_len = ends_ptr.offset_from_unsigned(ends.as_mut_ptr());
        }};
    }

    macro_rules! load_block {
        ($at:expr) => {{
            if $at + 64 <= input_len {
                // SAFETY: `$at + 64 <= input_len`.
                unsafe {
                    let p = input_ptr.add($at);
                    (
                        _mm256_loadu_si256(p.cast::<__m256i>()),
                        _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
                    )
                }
            } else if $at < input_len {
                // SAFETY: `$at < input_len` and `input_len - $at < 64`.
                unsafe { load_tail_block_64(input_ptr, input_len, $at) }
            } else {
                decline!();
            }
        }};
    }

    let mut carry: Option<(__m256i, __m256i, __m256i, __m256i)> = None;

    loop {
        if base >= max_base {
            decline!();
        }
        if inside != 0 && carry.is_none() && base + 128 <= limit_128 {
            if field_escaped {
                while base + 128 <= limit_128 {
                    // SAFETY: `base + 128 <= input_len`.
                    let p = unsafe { input_ptr.add(base) };
                    // SAFETY: `p` points to 128 readable bytes (`base + 128 <= input_len`).
                    let (a0, a1, a2, a3) = unsafe {
                        (
                            _mm256_loadu_si256(p.cast::<__m256i>()),
                            _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
                            _mm256_loadu_si256(p.add(64).cast::<__m256i>()),
                            _mm256_loadu_si256(p.add(96).cast::<__m256i>()),
                        )
                    };
                    let q0 = _mm256_cmpeq_epi8(a0, v_quote);
                    let q1 = _mm256_cmpeq_epi8(a1, v_quote);
                    let q2 = _mm256_cmpeq_epi8(a2, v_quote);
                    let q3 = _mm256_cmpeq_epi8(a3, v_quote);
                    let q01 = _mm256_or_si256(q0, q1);
                    let q_any = _mm256_or_si256(q01, _mm256_or_si256(q2, q3));
                    if _mm256_testz_si256(q_any, q_any) == 0 {
                        if _mm256_testz_si256(q01, q01) != 0 {
                            if COUNT_LINES {
                                let n0 = _mm256_cmpeq_epi8(a0, v_nl);
                                let n1 = _mm256_cmpeq_epi8(a1, v_nl);
                                let n01 = _mm256_or_si256(n0, n1);
                                if _mm256_testz_si256(n01, n01) == 0 {
                                    let m0 = u64::from(_mm256_movemask_epi8(n0).cast_unsigned())
                                        | (u64::from(_mm256_movemask_epi8(n1).cast_unsigned()) << 32);
                                    lines += u64::from(m0.count_ones());
                                }
                            }
                            if CERTIFY_ASCII {
                                ascii_high = _mm256_or_si256(ascii_high, _mm256_or_si256(a0, a1));
                            }
                            base += 64;
                            carry = Some((a2, a3, q2, q3));
                        } else {
                            carry = Some((a0, a1, q0, q1));
                        }
                        break;
                    }
                    if COUNT_LINES {
                        let n0 = _mm256_cmpeq_epi8(a0, v_nl);
                        let n1 = _mm256_cmpeq_epi8(a1, v_nl);
                        let n2 = _mm256_cmpeq_epi8(a2, v_nl);
                        let n3 = _mm256_cmpeq_epi8(a3, v_nl);
                        let n_any = _mm256_or_si256(_mm256_or_si256(n0, n1), _mm256_or_si256(n2, n3));
                        if _mm256_testz_si256(n_any, n_any) == 0 {
                            let m0 = u64::from(_mm256_movemask_epi8(n0).cast_unsigned())
                                | (u64::from(_mm256_movemask_epi8(n1).cast_unsigned()) << 32);
                            let m1 = u64::from(_mm256_movemask_epi8(n2).cast_unsigned())
                                | (u64::from(_mm256_movemask_epi8(n3).cast_unsigned()) << 32);
                            lines += u64::from(m0.count_ones() + m1.count_ones());
                        }
                    }
                    if CERTIFY_ASCII {
                        ascii_high = _mm256_or_si256(ascii_high, _mm256_or_si256(_mm256_or_si256(a0, a1), _mm256_or_si256(a2, a3)));
                    }
                    base += 128;
                }
            } else {
                assert_eq!(
                    streamed_to, 0,
                    "an unescaped field enters the 128-byte drain only once before a quote or short tail"
                );
                // SAFETY: `field_start + 1 <= base` and `base + 128 <= input_len`.
                unsafe {
                    let prefix_start = field_start + 1;
                    let prefix_len = base - prefix_start;
                    debug_assert!(
                        prefix_len < 64,
                        "unescaped quoted prefix before the first 128-byte drain must lie within the opening 64-byte block"
                    );
                    if prefix_len != 0 {
                        if bytes_cap - bytes_len < 64 {
                            let (p, c) = reserve_owned_bytes(bytes, bytes_len, 192);
                            bytes_ptr = p;
                            bytes_cap = c;
                        }
                        let src = input_ptr.add(prefix_start);
                        let dst = bytes_ptr.add(bytes_len);
                        let p0 = _mm256_loadu_si256(src.cast::<__m256i>());
                        _mm256_storeu_si256(dst.cast::<__m256i>(), p0);
                        if prefix_len > 32 {
                            let p1 = _mm256_loadu_si256(src.add(32).cast::<__m256i>());
                            _mm256_storeu_si256(dst.add(32).cast::<__m256i>(), p1);
                        }
                        bytes_len += prefix_len;
                    }
                    streamed_to = base;
                }
                while base + 128 <= limit_128 {
                    // SAFETY: `base + 128 <= input_len`.
                    let p = unsafe { input_ptr.add(base) };
                    // SAFETY: `p` points to 128 readable bytes (`base + 128 <= input_len`).
                    let (a0, a1, a2, a3) = unsafe {
                        (
                            _mm256_loadu_si256(p.cast::<__m256i>()),
                            _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
                            _mm256_loadu_si256(p.add(64).cast::<__m256i>()),
                            _mm256_loadu_si256(p.add(96).cast::<__m256i>()),
                        )
                    };
                    let q0 = _mm256_cmpeq_epi8(a0, v_quote);
                    let q1 = _mm256_cmpeq_epi8(a1, v_quote);
                    let q2 = _mm256_cmpeq_epi8(a2, v_quote);
                    let q3 = _mm256_cmpeq_epi8(a3, v_quote);
                    let q01 = _mm256_or_si256(q0, q1);
                    let q_any = _mm256_or_si256(q01, _mm256_or_si256(q2, q3));
                    if _mm256_testz_si256(q_any, q_any) == 0 {
                        if _mm256_testz_si256(q01, q01) != 0 {
                            if COUNT_LINES {
                                let n0 = _mm256_cmpeq_epi8(a0, v_nl);
                                let n1 = _mm256_cmpeq_epi8(a1, v_nl);
                                let n01 = _mm256_or_si256(n0, n1);
                                if _mm256_testz_si256(n01, n01) == 0 {
                                    let m0 = u64::from(_mm256_movemask_epi8(n0).cast_unsigned())
                                        | (u64::from(_mm256_movemask_epi8(n1).cast_unsigned()) << 32);
                                    lines += u64::from(m0.count_ones());
                                }
                            }
                            if CERTIFY_ASCII {
                                ascii_high = _mm256_or_si256(ascii_high, _mm256_or_si256(a0, a1));
                            }
                            // SAFETY: 64 spare bytes are reserved before storing.
                            unsafe {
                                if bytes_cap - bytes_len < 64 {
                                    let (p, c) = reserve_owned_bytes(bytes, bytes_len, 128);
                                    bytes_ptr = p;
                                    bytes_cap = c;
                                }
                                let dst = bytes_ptr.add(bytes_len);
                                _mm256_storeu_si256(dst.cast::<__m256i>(), a0);
                                _mm256_storeu_si256(dst.add(32).cast::<__m256i>(), a1);
                                bytes_len += 64;
                            }
                            base += 64;
                            carry = Some((a2, a3, q2, q3));
                        } else {
                            carry = Some((a0, a1, q0, q1));
                        }
                        break;
                    }
                    if COUNT_LINES {
                        let n0 = _mm256_cmpeq_epi8(a0, v_nl);
                        let n1 = _mm256_cmpeq_epi8(a1, v_nl);
                        let n2 = _mm256_cmpeq_epi8(a2, v_nl);
                        let n3 = _mm256_cmpeq_epi8(a3, v_nl);
                        let n_any = _mm256_or_si256(_mm256_or_si256(n0, n1), _mm256_or_si256(n2, n3));
                        if _mm256_testz_si256(n_any, n_any) == 0 {
                            let m0 = u64::from(_mm256_movemask_epi8(n0).cast_unsigned())
                                | (u64::from(_mm256_movemask_epi8(n1).cast_unsigned()) << 32);
                            let m1 = u64::from(_mm256_movemask_epi8(n2).cast_unsigned())
                                | (u64::from(_mm256_movemask_epi8(n3).cast_unsigned()) << 32);
                            lines += u64::from(m0.count_ones() + m1.count_ones());
                        }
                    }
                    if CERTIFY_ASCII {
                        ascii_high = _mm256_or_si256(ascii_high, _mm256_or_si256(_mm256_or_si256(a0, a1), _mm256_or_si256(a2, a3)));
                    }
                    // SAFETY: 128 spare bytes are reserved before storing.
                    unsafe {
                        if bytes_cap - bytes_len < 128 {
                            let (p, c) = reserve_owned_bytes(bytes, bytes_len, 128);
                            bytes_ptr = p;
                            bytes_cap = c;
                        }
                        let dst = bytes_ptr.add(bytes_len);
                        _mm256_storeu_si256(dst.cast::<__m256i>(), a0);
                        _mm256_storeu_si256(dst.add(32).cast::<__m256i>(), a1);
                        _mm256_storeu_si256(dst.add(64).cast::<__m256i>(), a2);
                        _mm256_storeu_si256(dst.add(96).cast::<__m256i>(), a3);
                        bytes_len += 128;
                    }
                    base += 128;
                }
                streamed_to = base;
            }
            if base >= max_base {
                decline!();
            }
        }
        let (v0, v1, quote_lo, quote_hi) = if let Some((a0, a1, q0, q1)) = carry.take() {
            (a0, a1, q0, q1)
        } else {
            let (v0, v1) = load_block!(base);
            let quote_lo = _mm256_cmpeq_epi8(v0, v_quote);
            let quote_hi = _mm256_cmpeq_epi8(v1, v_quote);
            (v0, v1, quote_lo, quote_hi)
        };
        let eq_q = _mm256_or_si256(quote_lo, quote_hi);

        if inside != 0 && _mm256_testz_si256(eq_q, eq_q) != 0 {
            if base + 64 >= input_len {
                decline!();
            }
            if COUNT_LINES {
                let newlines = u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v0, v_nl)).cast_unsigned())
                    | (u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v1, v_nl)).cast_unsigned()) << 32);
                lines += u64::from(newlines.count_ones());
            }
            if CERTIFY_ASCII {
                ascii_high = _mm256_or_si256(ascii_high, _mm256_or_si256(v0, v1));
            }
            if !field_escaped {
                // SAFETY: `base + 64 < input_len`; `field_start + 1 <= base`.
                unsafe {
                    if streamed_to == 0 {
                        let prefix_start = field_start + 1;
                        let prefix_len = base - prefix_start;
                        debug_assert!(
                            prefix_len < 64,
                            "unescaped quoted prefix before the first streamed 64-byte block must lie within the opening block"
                        );
                        if bytes_cap - bytes_len < 128 {
                            let (p, c) = reserve_owned_bytes(bytes, bytes_len, 128);
                            bytes_ptr = p;
                            bytes_cap = c;
                        }
                        if prefix_len != 0 {
                            let src = input_ptr.add(prefix_start);
                            let dst = bytes_ptr.add(bytes_len);
                            let p0 = _mm256_loadu_si256(src.cast::<__m256i>());
                            _mm256_storeu_si256(dst.cast::<__m256i>(), p0);
                            if prefix_len > 32 {
                                let p1 = _mm256_loadu_si256(src.add(32).cast::<__m256i>());
                                _mm256_storeu_si256(dst.add(32).cast::<__m256i>(), p1);
                            }
                            bytes_len += prefix_len;
                        }
                    } else {
                        debug_assert_eq!(
                            streamed_to, base,
                            "streamed quoted blocks must advance contiguously with the current 64-byte block base"
                        );
                        if bytes_cap - bytes_len < 64 {
                            let (p, c) = reserve_owned_bytes(bytes, bytes_len, 128);
                            bytes_ptr = p;
                            bytes_cap = c;
                        }
                    }
                    let dst = bytes_ptr.add(bytes_len);
                    _mm256_storeu_si256(dst.cast::<__m256i>(), v0);
                    _mm256_storeu_si256(dst.add(32).cast::<__m256i>(), v1);
                    bytes_len += 64;
                    streamed_to = base + 64;
                }
            }
            base += 64;
            continue;
        }

        let delim_lo = _mm256_cmpeq_epi8(v0, v_delim);
        let delim_hi = _mm256_cmpeq_epi8(v1, v_delim);
        let nl_lo = _mm256_cmpeq_epi8(v0, v_nl);
        let nl_hi = _mm256_cmpeq_epi8(v1, v_nl);

        if inside == 0 && closing_pending == 0 && !field_escaped && _mm256_testz_si256(eq_q, eq_q) != 0 {
            let delimiters = u64::from(_mm256_movemask_epi8(delim_lo).cast_unsigned())
                | (u64::from(_mm256_movemask_epi8(delim_hi).cast_unsigned()) << 32);
            let newlines =
                u64::from(_mm256_movemask_epi8(nl_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(nl_hi).cast_unsigned()) << 32);
            if delimiters == 0 && newlines == 0 {
                if CERTIFY_ASCII {
                    ascii_high = _mm256_or_si256(ascii_high, _mm256_or_si256(v0, v1));
                }
                opening_allowed = 0;
                base += 64;
                continue;
            }
            let end_bit = newlines & newlines.wrapping_neg();
            let live = end_bit.wrapping_sub(1);
            let separators = delimiters & live;
            let finish = end_bit != 0;
            let needed = separators.count_ones() as usize + usize::from(finish);
            if ends_cap - ends_len < needed {
                // SAFETY: the `ends_len` entries before it are initialized.
                unsafe { reserve_packed_ends(ends, ends_len, needed) };
                ends_cap = ends.capacity();
            }
            let mut remaining = separators;
            if field_start < base && remaining != 0 {
                // Peel the single straddling field so the rest of this quote-free
                // block can be packed in one BMI2 `append_packed_block_64` pass.
                let first_sep = remaining.trailing_zeros() as usize;
                remaining &= remaining - 1;
                let field_end = base + first_sep;
                // SAFETY: `ends_len < ends.capacity()`; `field_start <= field_end <= input_len`.
                unsafe {
                    let mut cursor = ends.as_mut_ptr().add(ends_len);
                    emit_raw!(field_start, field_end, cursor);
                    let _ = cursor;
                }
                ends_len += 1;
                field_start = field_end + 1;
            }
            if field_start >= base && (remaining != 0 || finish) {
                let advance = field_start - base;
                let shifted_seps = remaining >> advance;
                if finish {
                    let newline = base + end_bit.trailing_zeros() as usize;
                    let rel_end = newline - field_start;
                    // SAFETY: when `newline > field_start`, `newline - 1 < input_len`.
                    let carriage_return = newline > field_start && unsafe { *input_ptr.add(newline - 1) } == b'\r';
                    let mut removed = shifted_seps;
                    if carriage_return {
                        removed |= 1_u64 << (rel_end - 1);
                    }
                    let exact_bytes = rel_end - removed.count_ones() as usize;
                    let bytes_needed = if removed == 0 {
                        rel_end.next_multiple_of(8)
                    } else {
                        exact_bytes + 8
                    };
                    if field_start + rel_end.next_multiple_of(8) <= input_len
                        && (removed != 0 || rel_end < 64 || field_start + 64 <= input_len)
                        && bytes_cap - bytes_len >= bytes_needed
                    {
                        // SAFETY: CPU features and capacities are verified above.
                        unsafe {
                            append_packed_block_64(
                                input_ptr.add(field_start),
                                rel_end,
                                removed,
                                shifted_seps,
                                true,
                                bytes,
                                &mut bytes_len,
                                ends,
                                &mut ends_len,
                            );
                            bytes.set_len(bytes_len);
                            ends.set_len(ends_len);
                        }
                        if COUNT_LINES {
                            lines += 1;
                        }
                        let all_ascii = if CERTIFY_ASCII && prefix_ascii {
                            let hi = u64::from(_mm256_movemask_epi8(v0).cast_unsigned())
                                | (u64::from(_mm256_movemask_epi8(v1).cast_unsigned()) << 32);
                            _mm256_movemask_epi8(ascii_high) == 0 && (hi & live) == 0
                        } else {
                            false
                        };
                        if !all_ascii {
                            ends.set_all_ascii(false);
                        }
                        return Some((newline + 1 - record_start, quote_flags!(seen_quotes != 0), lines));
                    }
                } else {
                    let last_sep = 63 - remaining.leading_zeros() as usize;
                    let rel_end = last_sep + 1 - advance;
                    let bytes_needed = rel_end - shifted_seps.count_ones() as usize + 8;
                    if field_start + rel_end.next_multiple_of(8) <= input_len {
                        if bytes_cap - bytes_len < bytes_needed {
                            // SAFETY: first `bytes_len` bytes are initialized.
                            let (p, c) = unsafe { reserve_owned_bytes(bytes, bytes_len, bytes_needed) };
                            bytes_ptr = p;
                            bytes_cap = c;
                        }
                        // SAFETY: CPU features and capacities are verified above.
                        unsafe {
                            append_packed_block_64(
                                input_ptr.add(field_start),
                                rel_end,
                                shifted_seps,
                                shifted_seps,
                                false,
                                bytes,
                                &mut bytes_len,
                                ends,
                                &mut ends_len,
                            );
                        }
                        field_start = base + last_sep + 1;
                        if CERTIFY_ASCII {
                            ascii_high = _mm256_or_si256(ascii_high, _mm256_or_si256(v0, v1));
                        }
                        opening_allowed = separators >> 63;
                        base += 64;
                        continue;
                    }
                }
            }
            // SAFETY: enough spare slots past `ends_len` are reserved.
            let mut cursor = unsafe { ends.as_mut_ptr().add(ends_len) };
            let out_start = cursor;
            while remaining != 0 {
                let field_end = base + remaining.trailing_zeros() as usize;
                remaining &= remaining - 1;
                // SAFETY: AVX2 enabled, `field_start <= field_end <= input_len`.
                unsafe {
                    emit_raw!(field_start, field_end, cursor);
                }
                field_start = field_end + 1;
            }
            // SAFETY: `cursor` advanced from `out_start` within one allocation.
            ends_len += unsafe { cursor.offset_from_unsigned(out_start) };
            if finish {
                let newline = base + end_bit.trailing_zeros() as usize;
                // SAFETY: when `newline > field_start`, `newline - 1 < input_len`.
                let carriage_return = newline > field_start && unsafe { *input_ptr.add(newline - 1) } == b'\r';
                let field_end = newline - usize::from(carriage_return);
                // SAFETY: final field owns a reserved slot after the separators.
                unsafe {
                    emit_raw!(field_start, field_end, cursor);
                    bytes.set_len(bytes_len);
                    ends.set_len(ends_len + 1);
                }
                if COUNT_LINES {
                    lines += 1;
                }
                let all_ascii = if CERTIFY_ASCII && prefix_ascii {
                    let hi =
                        u64::from(_mm256_movemask_epi8(v0).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(v1).cast_unsigned()) << 32);
                    _mm256_movemask_epi8(ascii_high) == 0 && (hi & live) == 0
                } else {
                    false
                };
                if !all_ascii {
                    ends.set_all_ascii(false);
                }
                return Some((newline + 1 - record_start, quote_flags!(seen_quotes != 0), lines));
            }
            if CERTIFY_ASCII {
                ascii_high = _mm256_or_si256(ascii_high, _mm256_or_si256(v0, v1));
            }
            opening_allowed = separators >> 63;
            base += 64;
            continue;
        }

        let delimiters =
            u64::from(_mm256_movemask_epi8(delim_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(delim_hi).cast_unsigned()) << 32);
        let quotes =
            u64::from(_mm256_movemask_epi8(quote_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(quote_hi).cast_unsigned()) << 32);
        let newlines =
            u64::from(_mm256_movemask_epi8(nl_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(nl_hi).cast_unsigned()) << 32);

        // SAFETY: caller guarantees PCLMULQDQ support.
        let parity = unsafe { quote_parity_clmul(quotes) } ^ inside;
        inside = 0_u64.wrapping_sub(parity >> 63);
        let ends_mask = newlines & !parity;
        let end_bit = ends_mask & ends_mask.wrapping_neg();
        let live = end_bit.wrapping_sub(1);
        let separators = delimiters & !parity & live;
        let opening = quotes & parity & live;
        let closing = quotes & !parity & live;
        let newline = base + end_bit.trailing_zeros() as usize;
        // SAFETY: when `end_bit != 0 && newline > field_start`, `newline - 1 < input_len`.
        let carriage_return = end_bit != 0 && newline > field_start && unsafe { *input_ptr.add(newline - 1) } == b'\r';
        let followers = separators | opening | end_bit | ((end_bit >> 1) * u64::from(carriage_return));
        if opening & !((separators | closing) << 1 | opening_allowed) != 0
            || closing & !(followers >> 1) & (u64::MAX >> 1) != 0
            || closing_pending & !followers != 0
        {
            decline!();
        }
        field_escaped |= closing_pending & opening != 0;
        let mut doubled_quotes = closing & (opening >> 1);
        let mut remaining = separators;
        let finish = end_bit != 0;
        let sep_count = separators.count_ones() as usize;
        let needed = sep_count + usize::from(finish);
        if ends_cap - ends_len < needed {
            // SAFETY: the `ends_len` entries before it are initialized.
            unsafe { reserve_packed_ends(ends, ends_len, needed) };
            ends_cap = ends.capacity();
        }
        // SAFETY: enough spare slots past `ends_len` are reserved.
        let mut cursor = unsafe { ends.as_mut_ptr().add(ends_len) };
        let out_start = cursor;
        let mut rem_count = sep_count;
        if field_start < base && streamed_to == 0 && !field_escaped && remaining != 0 {
            let separator_bit = remaining & remaining.wrapping_neg();
            if doubled_quotes & separator_bit.wrapping_sub(1) == 0 {
                remaining &= remaining - 1;
                rem_count -= 1;
                let field_end = base + separator_bit.trailing_zeros() as usize;
                // SAFETY: `field_start <= field_end <= input_len`; one slot reserved.
                unsafe {
                    let is_quoted = *input_ptr.add(field_start) == b'"';
                    let trim = usize::from(is_quoted);
                    emit_raw!(field_start + trim, field_end - trim, cursor);
                }
                field_start = field_end + 1;
            }
        }
        if field_start >= base && streamed_to == 0 && !field_escaped && rem_count >= 3 {
            let advance = field_start - base;
            // SAFETY: `cursor` advanced from `out_start` within one allocation.
            let prefix_ends = unsafe { cursor.offset_from_unsigned(out_start) };
            let removed_quotes = (opening | closing) & !(doubled_quotes << 1);
            if finish {
                let field_end = newline - usize::from(carriage_return);
                let rel_end = field_end - field_start;
                if field_start + rel_end.next_multiple_of(8) <= input_len {
                    ends_len += prefix_ends;
                    let shifted_seps = if advance < 64 { remaining >> advance } else { 0 };
                    let shifted_removed = if advance < 64 { (remaining | removed_quotes) >> advance } else { 0 };
                    let exact_bytes = rel_end - shifted_removed.count_ones() as usize;
                    if bytes_cap - bytes_len < exact_bytes + 8 {
                        // SAFETY: first `bytes_len` bytes are initialized.
                        let (p, c) = unsafe { reserve_owned_bytes(bytes, bytes_len, exact_bytes + 8) };
                        bytes_ptr = p;
                        bytes_cap = c;
                    }
                    // SAFETY: CPU features, readable input bytes, and output capacities
                    // (including 8 spare slack bytes) are verified above.
                    unsafe {
                        append_packed_block_quoted_64!(
                            input_ptr.add(field_start),
                            rel_end,
                            exact_bytes,
                            shifted_removed,
                            shifted_seps,
                            true
                        );
                        bytes.set_len(bytes_len);
                        ends.set_len(ends_len);
                    }
                    if COUNT_LINES {
                        lines += u64::from((newlines & live).count_ones()) + 1;
                    }
                    let saw_quotes = seen_quotes | quotes & live != 0;
                    let all_ascii = if CERTIFY_ASCII && prefix_ascii {
                        if _mm256_movemask_epi8(_mm256_or_si256(ascii_high, _mm256_or_si256(v0, v1))) == 0 {
                            true
                        } else if _mm256_movemask_epi8(ascii_high) == 0 {
                            let hi = u64::from(_mm256_movemask_epi8(v0).cast_unsigned())
                                | (u64::from(_mm256_movemask_epi8(v1).cast_unsigned()) << 32);
                            (hi & live) == 0
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if !all_ascii {
                        ends.set_all_ascii(false);
                    }
                    return Some((newline + 1 - record_start, quote_flags!(saw_quotes), lines));
                }
            } else {
                assert!(
                    remaining != 0 && advance < 64,
                    "three unconsumed separators keep the field start inside this block"
                );
                let last_sep = 63 - remaining.leading_zeros() as usize;
                let rel_end = last_sep + 1 - advance;
                if field_start + rel_end.next_multiple_of(8) <= input_len {
                    ends_len += prefix_ends;
                    let mask = if rel_end == 64 { u64::MAX } else { (1_u64 << rel_end) - 1 };
                    let shifted_seps = remaining >> advance;
                    let shifted_removed = ((remaining | removed_quotes) >> advance) & mask;
                    let exact_bytes = rel_end - shifted_removed.count_ones() as usize;
                    if bytes_cap - bytes_len < exact_bytes + 8 {
                        // SAFETY: first `bytes_len` bytes are initialized.
                        let (p, c) = unsafe { reserve_owned_bytes(bytes, bytes_len, exact_bytes + 8) };
                        bytes_ptr = p;
                        bytes_cap = c;
                    }
                    // SAFETY: CPU features, readable input bytes, and output capacities
                    // (including 8 spare slack bytes) are verified above.
                    unsafe {
                        append_packed_block_quoted_64!(
                            input_ptr.add(field_start),
                            rel_end,
                            exact_bytes,
                            shifted_removed,
                            shifted_seps,
                            false
                        );
                    }
                    field_start = base + last_sep + 1;
                    let tail_dq = if last_sep < 63 { doubled_quotes >> (last_sep + 1) } else { 0 };
                    field_escaped = tail_dq != 0;
                    if CERTIFY_ASCII {
                        ascii_high = _mm256_or_si256(ascii_high, _mm256_or_si256(v0, v1));
                    }
                    opening_allowed = (separators | closing) >> 63;
                    closing_pending = closing >> 63;
                    seen_quotes |= quotes;
                    if COUNT_LINES {
                        lines += u64::from(newlines.count_ones());
                    }
                    base += 64;
                    continue;
                }
            }
        }
        let fast_block = field_start >= base
            && if finish {
                let tail_need = (newline - field_start) + 32;
                bytes_cap - bytes_len >= tail_need && input_len - field_start >= tail_need
            } else {
                bytes_cap - bytes_len >= 96 && input_len - base >= 96
            };
        if fast_block && !field_escaped {
            if doubled_quotes != 0 {
                while remaining != 0 {
                    let separator_bit = remaining & remaining.wrapping_neg();
                    remaining &= remaining - 1;
                    let field_end = base + separator_bit.trailing_zeros() as usize;
                    let field_dq = doubled_quotes & separator_bit.wrapping_sub(1);
                    doubled_quotes &= separator_bit.wrapping_neg();
                    // SAFETY: `fast_block` guarantees >=32B spare in both `bytes` and `input`.
                    unsafe {
                        if field_dq != 0 {
                            emit_escaped_mask_fast!(field_start + 1, field_end - 1, field_dq, cursor);
                        } else {
                            let is_quoted = ((opening >> (field_start - base)) & 1) != 0;
                            let trim = usize::from(is_quoted);
                            emit_raw_fast!(field_start + trim, field_end - trim, cursor);
                        }
                    }
                    field_start = field_end + 1;
                    if doubled_quotes == 0 {
                        break;
                    }
                }
            }
            if remaining != 0 {
                if (opening >> (field_start - base)) == 0 {
                    while remaining != 0 {
                        let field_end = base + remaining.trailing_zeros() as usize;
                        remaining &= remaining - 1;
                        // SAFETY: `fast_block` guarantees >=32B spare; no opening quote ahead.
                        unsafe {
                            emit_raw_fast!(field_start, field_end, cursor);
                        }
                        field_start = field_end + 1;
                    }
                } else {
                    while remaining != 0 {
                        let field_end = base + remaining.trailing_zeros() as usize;
                        remaining &= remaining - 1;
                        // SAFETY: `fast_block` guarantees >=32B spare.
                        unsafe {
                            let is_quoted = ((opening >> (field_start - base)) & 1) != 0;
                            let trim = usize::from(is_quoted);
                            emit_raw_fast!(field_start + trim, field_end - trim, cursor);
                        }
                        field_start = field_end + 1;
                    }
                }
            }
            // SAFETY: `cursor` advanced from `out_start` within one allocation.
            ends_len += unsafe { cursor.offset_from_unsigned(out_start) };
            if finish {
                let field_end = newline - usize::from(carriage_return);
                // SAFETY: `fast_block` guarantees >=32B spare; final field owns a reserved slot.
                unsafe {
                    if doubled_quotes != 0 {
                        emit_escaped_mask_fast!(field_start + 1, field_end - 1, doubled_quotes, cursor);
                    } else {
                        let is_quoted = field_start < field_end && ((opening >> (field_start - base)) & 1) != 0;
                        let trim = usize::from(is_quoted);
                        emit_raw_fast!(field_start + trim, field_end - trim, cursor);
                    }
                    bytes.set_len(bytes_len);
                    ends.set_len(ends_len + 1);
                }
                if COUNT_LINES {
                    lines += u64::from((newlines & live).count_ones()) + 1;
                }
                let saw_quotes = seen_quotes | quotes & live != 0;
                let all_ascii = if CERTIFY_ASCII && prefix_ascii {
                    let hi =
                        u64::from(_mm256_movemask_epi8(v0).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(v1).cast_unsigned()) << 32);
                    _mm256_movemask_epi8(ascii_high) == 0 && (hi & live) == 0
                } else {
                    false
                };
                if !all_ascii {
                    ends.set_all_ascii(false);
                }
                return Some((newline + 1 - record_start, quote_flags!(saw_quotes), lines));
            }
        } else {
            if streamed_to != 0 {
                if field_escaped {
                    bytes_len -= streamed_to - (field_start + 1);
                    streamed_to = 0;
                } else if remaining != 0 {
                    let separator_bit = remaining & remaining.wrapping_neg();
                    let field_dq = doubled_quotes & separator_bit.wrapping_sub(1);
                    remaining &= remaining - 1;
                    let field_end = base + separator_bit.trailing_zeros() as usize;
                    if field_dq != 0 {
                        doubled_quotes &= separator_bit.wrapping_neg();
                        debug_assert!(streamed_to < field_end);
                        // SAFETY: `field_start + 1..streamed_to` had no quotes and is already in `bytes`.
                        unsafe {
                            emit_escaped_mask!(streamed_to, field_end - 1, field_dq, cursor);
                        }
                    } else {
                        debug_assert!(streamed_to < field_end);
                        // SAFETY: `field_start + 1 <= streamed_to <= field_end - 1 < input_len`.
                        unsafe {
                            emit_raw!(streamed_to, field_end - 1, cursor);
                        }
                    }
                    streamed_to = 0;
                    field_start = field_end + 1;
                } else if !finish && doubled_quotes != 0 {
                    bytes_len -= streamed_to - (field_start + 1);
                    streamed_to = 0;
                }
            }
            if doubled_quotes != 0 || field_escaped {
                while remaining != 0 {
                    let separator_bit = remaining & remaining.wrapping_neg();
                    remaining &= remaining - 1;
                    let field_end = base + separator_bit.trailing_zeros() as usize;
                    let field_dq = doubled_quotes & separator_bit.wrapping_sub(1);
                    doubled_quotes &= separator_bit.wrapping_neg();
                    let had_prior_escape = field_escaped;
                    field_escaped = false;
                    // SAFETY: AVX2+BMI1 enabled; `field_start <= field_end <= input_len`.
                    unsafe {
                        if had_prior_escape {
                            emit_escaped_slow!(field_start + 1, field_end - 1, cursor);
                        } else if field_dq != 0 {
                            emit_escaped_mask!(field_start + 1, field_end - 1, field_dq, cursor);
                        } else {
                            let is_quoted = *input_ptr.add(field_start) == b'"';
                            let trim = usize::from(is_quoted);
                            emit_raw!(field_start + trim, field_end - trim, cursor);
                        }
                    }
                    field_start = field_end + 1;
                    if doubled_quotes == 0 {
                        break;
                    }
                }
            }
            if remaining != 0 {
                if field_start >= base && (opening >> (field_start - base)) == 0 {
                    while remaining != 0 {
                        let field_end = base + remaining.trailing_zeros() as usize;
                        remaining &= remaining - 1;
                        // SAFETY: no opening quote exists at or after `field_start` in this block.
                        unsafe {
                            emit_raw!(field_start, field_end, cursor);
                        }
                        field_start = field_end + 1;
                    }
                } else {
                    while remaining != 0 {
                        let field_end = base + remaining.trailing_zeros() as usize;
                        remaining &= remaining - 1;
                        // SAFETY: separators arrive in increasing order within `input`.
                        unsafe {
                            let is_quoted = *input_ptr.add(field_start) == b'"';
                            let trim = usize::from(is_quoted);
                            emit_raw!(field_start + trim, field_end - trim, cursor);
                        }
                        field_start = field_end + 1;
                    }
                }
            }
            // SAFETY: `cursor` advanced from `out_start` within one allocation.
            ends_len += unsafe { cursor.offset_from_unsigned(out_start) };
            if finish {
                let field_end = newline - usize::from(carriage_return);
                // SAFETY: final field owns a reserved slot after the separators.
                unsafe {
                    if streamed_to != 0 {
                        debug_assert!(streamed_to < field_end);
                        if doubled_quotes != 0 {
                            emit_escaped_mask!(streamed_to, field_end - 1, doubled_quotes, cursor);
                        } else {
                            emit_raw!(streamed_to, field_end - 1, cursor);
                        }
                    } else if field_escaped {
                        emit_escaped_slow!(field_start + 1, field_end - 1, cursor);
                    } else if doubled_quotes != 0 {
                        emit_escaped_mask!(field_start + 1, field_end - 1, doubled_quotes, cursor);
                    } else {
                        let is_quoted = field_start < field_end && *input_ptr.add(field_start) == b'"';
                        let trim = usize::from(is_quoted);
                        emit_raw!(field_start + trim, field_end - trim, cursor);
                    }
                    bytes.set_len(bytes_len);
                    ends.set_len(ends_len + 1);
                }
                if COUNT_LINES {
                    lines += u64::from((newlines & live).count_ones()) + 1;
                }
                let saw_quotes = seen_quotes | quotes & live != 0;
                let all_ascii = if CERTIFY_ASCII && prefix_ascii {
                    let hi =
                        u64::from(_mm256_movemask_epi8(v0).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(v1).cast_unsigned()) << 32);
                    _mm256_movemask_epi8(ascii_high) == 0 && (hi & live) == 0
                } else {
                    false
                };
                if !all_ascii {
                    ends.set_all_ascii(false);
                }
                return Some((newline + 1 - record_start, quote_flags!(saw_quotes), lines));
            }
        }
        if CERTIFY_ASCII {
            ascii_high = _mm256_or_si256(ascii_high, _mm256_or_si256(v0, v1));
        }
        field_escaped |= doubled_quotes != 0;
        opening_allowed = (separators | closing) >> 63;
        closing_pending = closing >> 63;
        seen_quotes |= quotes;
        if COUNT_LINES {
            lines += u64::from(newlines.count_ones());
        }
        base += 64;
    }
}

/// Copy quoted content into `scratch` with every doubled quote made single.
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[inline(never)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn unescape_borrowed_field(content: &[u8], scratch: &mut Vec<u8>) -> Span {
    let scratch_start = scratch.len();
    let clen = content.len();
    // #[gamma::skip(cond.always_true, relational.lt_to_le, tag = "equivalent", reason = "Vec::reserve(clen) is a no-op whenever clen bytes already fit, including zero; scratch bytes, length, capacity, and allocation count are unchanged")]
    if scratch.capacity() - scratch_start < clen {
        scratch.reserve(clen);
    }
    let src = content.as_ptr();
    // SAFETY: `scratch` has spare capacity for `clen` bytes, and unescaping
    // produces strictly fewer than `clen` bytes. `content` does not alias `scratch`.
    unsafe {
        let mut dst = scratch.as_mut_ptr().add(scratch_start);
        let mut segment_start = 0usize;
        while let Some(relative) = find1_near(b'"', content.get_unchecked(segment_start..)) {
            let copy_len = relative + 1;
            dst.copy_from_nonoverlapping(src.add(segment_start), copy_len);
            dst = dst.add(copy_len);
            segment_start += relative + 2;
        }
        let rem = clen - segment_start;
        // #[gamma::skip(cond.always_true, relational.gt_to_ge, tag = "equivalent", reason = "at zero remaining bytes the copy is zero-length and advancing the valid destination pointer by zero changes nothing")]
        if rem > 0 {
            dst.copy_from_nonoverlapping(src.add(segment_start), rem);
            dst = dst.add(rem);
        }
        let new_len = dst.offset_from_unsigned(scratch.as_ptr());
        scratch.set_len(new_len);
        Span::from_valid_range(Source::Scratch, scratch_start..new_len, true)
    }
}

/// Parse one plain owned record, reusing cached 64-byte SIMD masks across
/// consecutive records in the same input slice.
///
/// On `None`, `output` is cleared when the kernel declines partway through, or
/// left untouched when SIMD is unavailable.
#[cfg(target_arch = "x86_64")]
#[inline]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
#[expect(
    clippy::too_many_lines,
    reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
)]
pub fn try_parse_default_plain_packed_cached<const DELIMITER: u8, const CERTIFY_ASCII: bool>(
    input: &[u8],
    record_start: usize,
    output: &mut RecordStorage,
    cache: &mut PlainMaskCache,
) -> Option<usize> {
    const {
        assert_kernel_delimiter(DELIMITER);
    }
    let prefix_ascii = CERTIFY_ASCII && output.is_ascii_certified();
    let (bytes, ends) = output.parts_mut_preserve_ascii();

    // Fast path: 256B cache hit with a complete record in the next 64 bytes.
    // Copies fields directly with scalar unaligned loads/stores, avoiding the
    // AVX2 call boundary, feature-flag check, and 8-byte PEXT compaction loop.
    if let Some((delimiters, quotes, newlines)) = cache.window(input, record_start, DELIMITER) {
        let relevant = newlines.wrapping_sub(1) & !newlines;
        if quotes & relevant != 0 {
            clear(bytes, ends);
            ends.set_all_ascii(true);
            return None;
        }
        let rel = newlines.trailing_zeros() as usize;
        let separators_init = delimiters & relevant;
        // SAFETY: `record_start + rel < input.len()`.
        // Also require bit `rel - 1` not to be marked as a separator so a stale
        // mask after in-place input mutation cannot leave `field_start > len`.
        let len = if rel != 0
            && unsafe { *input.get_unchecked(record_start + rel - 1) } == b'\r'
            && (separators_init & (1_u64 << (rel - 1))) == 0
        {
            rel - 1
        } else {
            rel
        };
        let bytes_len = bytes.len();
        let ends_len = ends.len();
        let spare_ends = ends.capacity() - ends_len;
        if bytes.capacity() - bytes_len >= len + 8
            && record_start + len + 8 <= input.len()
            && (spare_ends > len || spare_ends > separators_init.count_ones() as usize)
        {
            let mut separators = separators_init;
            let mut ascii_or = 0_u64;
            let mut copy_ascii = true;
            // SAFETY: `record_start + len + 8 <= input.len()`, `bytes_len + len + 8 <= bytes.capacity()`,
            // and `ends_len + separators_init.count_ones() + 1 <= ends.capacity()`.
            unsafe {
                let src_base = input.as_ptr().add(record_start);
                let mut dst = bytes.as_mut_ptr().add(bytes_len);
                let mut ends_ptr = ends.as_mut_ptr().add(ends_len);
                let mut out_len = bytes_len;
                let mut field_start = 0_usize;
                while separators != 0 {
                    let field_end = separators.trailing_zeros() as usize;
                    separators &= separators - 1;
                    let flen = field_end - field_start;
                    let src = src_base.add(field_start);
                    if flen <= 8 {
                        let word = src.cast::<u64>().read_unaligned();
                        dst.cast::<u64>().write_unaligned(word);
                        if CERTIFY_ASCII && flen != 0 {
                            ascii_or |= word & (u64::MAX >> ((8 - flen) << 3));
                        }
                    } else if flen <= 16 {
                        let first = src.cast::<u64>().read_unaligned();
                        let last = src.add(flen - 8).cast::<u64>().read_unaligned();
                        dst.cast::<u64>().write_unaligned(first);
                        dst.add(flen - 8).cast::<u64>().write_unaligned(last);
                        if CERTIFY_ASCII {
                            ascii_or |= first | last;
                        }
                    } else {
                        ptr::copy_nonoverlapping(src, dst, flen);
                        if CERTIFY_ASCII && copy_ascii {
                            copy_ascii = crate::bytes::is_ascii(slice::from_raw_parts(src, flen));
                        }
                    }
                    dst = dst.add(flen);
                    out_len += flen;
                    ends_ptr.write(out_len);
                    ends_ptr = ends_ptr.add(1);
                    field_start = field_end + 1;
                }
                let flen = len - field_start;
                let src = src_base.add(field_start);
                if flen <= 8 {
                    let word = src.cast::<u64>().read_unaligned();
                    dst.cast::<u64>().write_unaligned(word);
                    if CERTIFY_ASCII && flen != 0 {
                        ascii_or |= word & (u64::MAX >> ((8 - flen) << 3));
                    }
                } else if flen <= 16 {
                    let first = src.cast::<u64>().read_unaligned();
                    let last = src.add(flen - 8).cast::<u64>().read_unaligned();
                    dst.cast::<u64>().write_unaligned(first);
                    dst.add(flen - 8).cast::<u64>().write_unaligned(last);
                    if CERTIFY_ASCII {
                        ascii_or |= first | last;
                    }
                } else {
                    ptr::copy_nonoverlapping(src, dst, flen);
                    if CERTIFY_ASCII && copy_ascii {
                        copy_ascii = crate::bytes::is_ascii(slice::from_raw_parts(src, flen));
                    }
                }
                out_len += flen;
                ends_ptr.write(out_len);
                ends_ptr = ends_ptr.add(1);
                bytes.set_len(out_len);
                let new_ends_len = ends_ptr.offset_from_unsigned(ends.as_mut_ptr());
                ends.set_len(new_ends_len);
            }
            let copied_ascii = copy_ascii && (ascii_or & 0x8080_8080_8080_8080) == 0;
            if !CERTIFY_ASCII || !copied_ascii || !prefix_ascii {
                ends.set_all_ascii(false);
            }
            return Some(rel + 1);
        }

        // Exact-fit scalar fast path for freshly pre-sized owned records (e.g.
        // `ordered_collect` / `byte_records` where `presize_owned` allocated
        // exact field bytes without +8 slack): copies fields without overwriting
        // past `exact_bytes`, avoiding a `realloc(len -> 72)` + AVX2 fallback.
        let sep_count = separators_init.count_ones() as usize;
        let exact_bytes = len - sep_count;
        let field_count = sep_count + 1;
        if bytes.capacity() - bytes_len < exact_bytes {
            bytes.reserve(exact_bytes);
        }
        if ends.capacity() - ends_len < field_count {
            ends.reserve(field_count);
        }
        let mut separators = separators_init;
        let mut ascii_or = 0_u64;
        let mut copy_ascii = true;
        // SAFETY: `record_start + len <= input.len()`, `bytes` has room for
        // `exact_bytes`, and `ends` has room for `field_count`.
        unsafe {
            let src_base = input.as_ptr().add(record_start);
            let mut dst = bytes.as_mut_ptr().add(bytes_len);
            let mut ends_ptr = ends.as_mut_ptr().add(ends_len);
            let mut out_len = bytes_len;
            let mut field_start = 0_usize;
            while separators != 0 {
                let field_end = separators.trailing_zeros() as usize;
                separators &= separators - 1;
                let flen = field_end - field_start;
                let src = src_base.add(field_start);
                if flen <= 16 {
                    if flen >= 8 {
                        let first = src.cast::<u64>().read_unaligned();
                        let last = src.add(flen - 8).cast::<u64>().read_unaligned();
                        dst.cast::<u64>().write_unaligned(first);
                        dst.add(flen - 8).cast::<u64>().write_unaligned(last);
                        if CERTIFY_ASCII {
                            ascii_or |= first | last;
                        }
                    } else if flen >= 4 {
                        let first = src.cast::<u32>().read_unaligned();
                        let last = src.add(flen - 4).cast::<u32>().read_unaligned();
                        dst.cast::<u32>().write_unaligned(first);
                        dst.add(flen - 4).cast::<u32>().write_unaligned(last);
                        if CERTIFY_ASCII {
                            ascii_or |= u64::from(first | last);
                        }
                    } else if flen >= 2 {
                        let first = src.cast::<u16>().read_unaligned();
                        let last = src.add(flen - 2).cast::<u16>().read_unaligned();
                        dst.cast::<u16>().write_unaligned(first);
                        dst.add(flen - 2).cast::<u16>().write_unaligned(last);
                        if CERTIFY_ASCII {
                            ascii_or |= u64::from(first | last);
                        }
                    } else if flen == 1 {
                        let byte = *src;
                        *dst = byte;
                        if CERTIFY_ASCII {
                            ascii_or |= u64::from(byte);
                        }
                    }
                } else {
                    ptr::copy_nonoverlapping(src, dst, flen);
                    if CERTIFY_ASCII && copy_ascii {
                        copy_ascii = crate::bytes::is_ascii(slice::from_raw_parts(src, flen));
                    }
                }
                dst = dst.add(flen);
                out_len += flen;
                ends_ptr.write(out_len);
                ends_ptr = ends_ptr.add(1);
                field_start = field_end + 1;
            }
            let flen = len - field_start;
            let src = src_base.add(field_start);
            if flen <= 16 {
                if flen >= 8 {
                    let first = src.cast::<u64>().read_unaligned();
                    let last = src.add(flen - 8).cast::<u64>().read_unaligned();
                    dst.cast::<u64>().write_unaligned(first);
                    dst.add(flen - 8).cast::<u64>().write_unaligned(last);
                    if CERTIFY_ASCII {
                        ascii_or |= first | last;
                    }
                } else if flen >= 4 {
                    let first = src.cast::<u32>().read_unaligned();
                    let last = src.add(flen - 4).cast::<u32>().read_unaligned();
                    dst.cast::<u32>().write_unaligned(first);
                    dst.add(flen - 4).cast::<u32>().write_unaligned(last);
                    if CERTIFY_ASCII {
                        ascii_or |= u64::from(first | last);
                    }
                } else if flen >= 2 {
                    let first = src.cast::<u16>().read_unaligned();
                    let last = src.add(flen - 2).cast::<u16>().read_unaligned();
                    dst.cast::<u16>().write_unaligned(first);
                    dst.add(flen - 2).cast::<u16>().write_unaligned(last);
                    if CERTIFY_ASCII {
                        ascii_or |= u64::from(first | last);
                    }
                } else if flen == 1 {
                    let byte = *src;
                    *dst = byte;
                    if CERTIFY_ASCII {
                        ascii_or |= u64::from(byte);
                    }
                }
            } else {
                ptr::copy_nonoverlapping(src, dst, flen);
                if CERTIFY_ASCII && copy_ascii {
                    copy_ascii = crate::bytes::is_ascii(slice::from_raw_parts(src, flen));
                }
            }
            out_len += flen;
            ends_ptr.write(out_len);
            bytes.set_len(out_len);
            ends.set_len(ends_len + field_count);
        }
        let copied_ascii = copy_ascii && (ascii_or & 0x8080_8080_8080_8080) == 0;
        if !CERTIFY_ASCII || !copied_ascii || !prefix_ascii {
            ends.set_all_ascii(false);
        }
        return Some(rel + 1);
    }

    let feats = x86_features();
    let result = if (feats & (X86_FEAT_AVX2 | X86_FEAT_BMI1 | X86_FEAT_BMI2 | X86_FEAT_POPCNT))
        == (X86_FEAT_AVX2 | X86_FEAT_BMI1 | X86_FEAT_BMI2 | X86_FEAT_POPCNT)
    {
        // SAFETY: runtime detection proved AVX2, BMI1, BMI2, and POPCNT support.
        unsafe { try_parse_default_plain_packed_cached_x86::<DELIMITER, CERTIFY_ASCII>(input, record_start, bytes, ends, cache) }
    } else if (feats & (X86_FEAT_AVX2 | X86_FEAT_BMI2)) == (X86_FEAT_AVX2 | X86_FEAT_BMI2) {
        // SAFETY: runtime detection proved AVX2 and BMI2 support.
        unsafe { try_parse_default_plain_packed_mode_x86::<DELIMITER, CERTIFY_ASCII>(&input[record_start..], bytes, ends) }
    } else {
        no_simd_option()
    };
    if let Some((consumed, ascii)) = result {
        if !CERTIFY_ASCII || !ascii || !prefix_ascii {
            ends.set_all_ascii(false);
        }
        return Some(consumed);
    }
    if bytes.is_empty() {
        ends.set_all_ascii(true);
    }
    None
}

#[cold]
#[inline(never)]
unsafe fn reserve_packed_bytes(bytes: &mut Vec<u8>, len: usize, additional: usize) {
    // SAFETY: caller guarantees first `len` bytes are initialized.
    unsafe { bytes.set_len(len) };
    let req = if bytes.capacity() == 0 { additional.max(128) } else { additional };
    bytes.reserve(req);
}

#[cold]
#[inline(never)]
unsafe fn reserve_packed_ends(ends: &mut EndOffsets, len: usize, additional: usize) {
    // SAFETY: caller guarantees first `len` elements are initialized.
    unsafe { ends.set_len(len) };
    let req = if ends.capacity() == 0 { additional.max(16) } else { additional };
    ends.reserve(req);
}

/// Pack `len` (`0..=64`) input bytes from `block_ptr` (valid for 64 bytes),
/// dropping bytes marked by `removed_mask` (only bits `< len` matter), and
/// append decoded bytes and field endpoints to `(bytes, ends)`.
///
/// # Safety
///
/// - CPU supports AVX2, BMI1, BMI2, and POPCNT.
/// - `block_ptr` is valid for reading 64 bytes.
/// - `bytes` has initialized prefix `*bytes_len` and `capacity >= *bytes_len + 72`.
/// - `ends` has initialized prefix `*ends_len` and at least
///   `delimiters.count_ones() + usize::from(finish_record)` spare entries past
///   `*ends_len`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
#[inline]
#[expect(
    clippy::too_many_arguments,
    clippy::cast_ptr_alignment,
    reason = "internal hot-path SIMD block packer passes state directly and uses unaligned AVX2 loads/stores"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn append_packed_block_64(
    block_ptr: *const u8,
    len: usize,
    removed: u64,
    mut delimiters: u64,
    finish_record: bool,
    bytes: &mut Vec<u8>,
    bytes_len: &mut usize,
    ends: &mut EndOffsets,
    ends_len: &mut usize,
) {
    let base_out = *bytes_len;
    // SAFETY: caller guarantees at least 72 spare bytes past `base_out`.
    let mut dst = unsafe { bytes.as_mut_ptr().add(base_out) };

    if removed == 0 {
        if len == 64 {
            // SAFETY: `block_ptr` has 64 bytes and `dst` has >= 72 spare bytes.
            unsafe {
                let v0 = _mm256_loadu_si256(block_ptr.cast::<__m256i>());
                let v1 = _mm256_loadu_si256(block_ptr.add(32).cast::<__m256i>());
                _mm256_storeu_si256(dst.cast::<__m256i>(), v0);
                _mm256_storeu_si256(dst.add(32).cast::<__m256i>(), v1);
            }
            *bytes_len = base_out + 64;
        } else {
            let mut offset = 0usize;
            while offset < len {
                // SAFETY: `block_ptr` has 64 readable bytes and `dst` has >= `len + 8` spare.
                unsafe {
                    let word = block_ptr.add(offset).cast::<u64>().read_unaligned();
                    dst.add(offset).cast::<u64>().write_unaligned(word);
                }
                offset += 8;
            }
            *bytes_len = base_out + len;
        }
    } else {
        let mut rem = if len < 64 { removed | (!0_u64 << len) } else { removed };
        let mut offset = 0usize;
        while offset < len {
            #[expect(clippy::cast_possible_truncation, reason = "extracts low 8-bit lane mask")]
            let r = rem as u8;
            // SAFETY: `block_ptr` has 64 readable bytes; `dst` has >= 72 spare bytes.
            unsafe {
                let word = block_ptr.add(offset).cast::<u64>().read_unaligned();
                if r == 0 {
                    dst.cast::<u64>().write_unaligned(word);
                    dst = dst.add(8);
                } else {
                    let packed = pack_bytes_bmi2(word, r);
                    dst.cast::<u64>().write_unaligned(packed);
                    dst = dst.add(8 - r.count_ones() as usize);
                }
            }
            rem >>= 8;
            offset += 8;
        }
        // SAFETY: `dst` stays inside `bytes`'s allocation.
        *bytes_len = unsafe { dst.offset_from_unsigned(bytes.as_ptr()) };
    }

    // SAFETY: caller guarantees at least `delimiters.count_ones() +
    // usize::from(finish_record)` spare entries past `*ends_len`.
    let mut ends_ptr = unsafe { ends.as_mut_ptr().add(*ends_len) };
    let mut base_adj = base_out;
    while delimiters & delimiters.wrapping_sub(1) != 0 {
        let d0 = delimiters.trailing_zeros() as usize;
        delimiters &= delimiters - 1;
        let d1 = delimiters.trailing_zeros() as usize;
        delimiters &= delimiters - 1;
        // SAFETY: two delimiter bits remain, so two spare slots were reserved.
        unsafe {
            ends_ptr.write(base_adj.wrapping_add(d0));
            ends_ptr.add(1).write(base_adj.wrapping_sub(1).wrapping_add(d1));
            ends_ptr = ends_ptr.add(2);
        }
        base_adj = base_adj.wrapping_sub(2);
    }
    if delimiters != 0 {
        let d = delimiters.trailing_zeros() as usize;
        // SAFETY: one delimiter bit remains, so one spare slot was reserved.
        unsafe {
            ends_ptr.write(base_adj.wrapping_add(d));
            ends_ptr = ends_ptr.add(1);
        }
    }
    if finish_record {
        // SAFETY: final field owns the `+ usize::from(finish_record)` reserved slot.
        unsafe {
            ends_ptr.write(*bytes_len);
            ends_ptr = ends_ptr.add(1);
        }
    }
    // SAFETY: `ends_ptr` stays inside `ends`'s allocation.
    *ends_len = unsafe { ends_ptr.offset_from_unsigned(ends.as_mut_ptr()) };
}

/// Exact-capacity counterpart to [`append_packed_block_64`]: writes at most
/// `len - removed.count_ones()` bytes directly into `bytes` without needing
/// the eight-byte PEXT/word-store slop or a temporary stack buffer, avoiding a
/// `realloc` when a fresh `RecordStorage` buffer has just enough capacity for
/// the record.
///
/// # Safety
///
/// The CPU must support AVX2, BMI1, BMI2, and POPCNT; `block_ptr` must be
/// readable for `len.next_multiple_of(8)` bytes (up to 64); `bytes` must have
/// at least `len - removed.count_ones()` spare bytes past `*bytes_len`; and
/// `ends` must have at least `delimiters.count_ones() + usize::from(finish_record)`
/// spare entries past `*ends_len`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
#[inline]
#[expect(
    clippy::too_many_arguments,
    clippy::cast_possible_truncation,
    reason = "matches append_packed_block_64 and intentionally extracts low bytes of masks and packed u64 words"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn append_packed_block_exact_64(
    block_ptr: *const u8,
    len: usize,
    removed: u64,
    mut delimiters: u64,
    finish_record: bool,
    bytes: &mut Vec<u8>,
    bytes_len: &mut usize,
    ends: &mut EndOffsets,
    ends_len: &mut usize,
) {
    let base_out = *bytes_len;
    let exact_bytes = len - removed.count_ones() as usize;
    if removed == 0 {
        // SAFETY: caller guarantees `len <= 64` readable bytes and `exact_bytes` spare bytes.
        unsafe {
            ptr::copy_nonoverlapping(block_ptr, bytes.as_mut_ptr().add(base_out), exact_bytes);
        }
    } else {
        // SAFETY: `base_out <= bytes.capacity()` and total kept bytes == `exact_bytes <= spare`.
        let mut dst = unsafe { bytes.as_mut_ptr().add(base_out) };
        let mut spare = bytes.capacity() - base_out;
        let mut rem = if len < 64 { removed | (!0_u64 << len) } else { removed };
        let mut offset = 0usize;
        while offset < len {
            let r = rem as u8;
            if r != 0xFF {
                // SAFETY: `block_ptr` has `len.next_multiple_of(8)` readable bytes.
                let word = unsafe { block_ptr.add(offset).cast::<u64>().read_unaligned() };
                let (packed, kept) = if r == 0 {
                    (word, 8usize)
                } else {
                    (pack_bytes_bmi2(word, r), 8 - r.count_ones() as usize)
                };
                if spare >= 8 {
                    // SAFETY: `spare >= 8` guarantees an 8-byte store stays within `bytes`.
                    unsafe {
                        dst.cast::<u64>().write_unaligned(packed);
                        dst = dst.add(kept);
                    }
                } else {
                    // `kept <= spare < 8`: emit exact little-endian stores directly into `dst`.
                    let mut val = packed;
                    // SAFETY: `kept <= spare` keeps every conditional store within `bytes`.
                    unsafe {
                        if kept & 4 != 0 {
                            dst.cast::<u32>().write_unaligned(val as u32);
                            dst = dst.add(4);
                            val >>= 32;
                        }
                        if kept & 2 != 0 {
                            dst.cast::<u16>().write_unaligned(val as u16);
                            dst = dst.add(2);
                            val >>= 16;
                        }
                        if kept & 1 != 0 {
                            dst.write(val as u8);
                            dst = dst.add(1);
                        }
                    }
                }
                spare -= kept;
            }
            rem >>= 8;
            offset += 8;
        }
    }
    *bytes_len = base_out + exact_bytes;

    // SAFETY: caller guarantees enough spare slots past `*ends_len`.
    let mut ends_ptr = unsafe { ends.as_mut_ptr().add(*ends_len) };
    let mut base_adj = base_out;
    while delimiters & delimiters.wrapping_sub(1) != 0 {
        let d0 = delimiters.trailing_zeros() as usize;
        delimiters &= delimiters - 1;
        let d1 = delimiters.trailing_zeros() as usize;
        delimiters &= delimiters - 1;
        // SAFETY: two slots fit within reserved slots.
        unsafe {
            ends_ptr.write(base_adj.wrapping_add(d0));
            ends_ptr.add(1).write(base_adj.wrapping_sub(1).wrapping_add(d1));
            ends_ptr = ends_ptr.add(2);
        }
        base_adj = base_adj.wrapping_sub(2);
    }
    if delimiters != 0 {
        let d = delimiters.trailing_zeros() as usize;
        // SAFETY: one slot fits within reserved slots.
        unsafe {
            ends_ptr.write(base_adj.wrapping_add(d));
            ends_ptr = ends_ptr.add(1);
        }
    }
    if finish_record {
        // SAFETY: final field owns a reserved slot after the delimiters.
        unsafe {
            ends_ptr.write(*bytes_len);
            ends_ptr = ends_ptr.add(1);
        }
    }
    // SAFETY: `ends_ptr` stays inside `ends`'s allocation.
    *ends_len = unsafe { ends_ptr.offset_from_unsigned(ends.as_mut_ptr()) };
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn can_strip_prev_cr(bytes_len: usize, start_bytes_len: usize, ends: &mut EndOffsets, ends_len: usize, start_ends_len: usize) -> bool {
    let field_start = if ends_len > start_ends_len {
        // SAFETY: `ends_len > start_ends_len`, so `ends_len - 1` is an initialized slot within `ends`.
        unsafe { ends.as_mut_ptr().add(ends_len - 1).read() }
    } else {
        start_bytes_len
    };
    bytes_len > field_start
}

/// # Safety
///
/// The CPU must support AVX2, BMI1, BMI2, and POPCNT.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
#[expect(
    clippy::cast_ptr_alignment,
    reason = "AVX2 unaligned loads and stores accept arbitrary byte pointers"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
#[expect(
    clippy::too_many_lines,
    reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
)]
unsafe fn try_parse_default_plain_packed_cached_x86<const DELIMITER: u8, const CERTIFY_ASCII: bool>(
    input: &[u8],
    record_start: usize,
    bytes: &mut Vec<u8>,
    ends: &mut EndOffsets,
    cache: &mut PlainMaskCache,
) -> Option<(usize, bool)> {
    let input_len = input.len();
    let input_ptr = input.as_ptr();
    let start_bytes_len = bytes.len();
    let start_ends_len = ends.len();
    let mut bytes_len = start_bytes_len;
    let mut ends_len = start_ends_len;
    let mut base = record_start;
    let mut ascii = true;
    let mut padded = MaybeUninit::<[u8; 64]>::uninit();

    if !cache.prefer_direct {
        // The public wrapper already handled complete cached records.
        // Consume any remaining cached chunks starting at `record_start` so rows
        // wider than 64 bytes or crossing a 256-byte refill edge never re-scan
        // bytes already in the cache.
        if let Some((start_idx, start_bit, chunk_count)) = cache.cached_tail(input, base, DELIMITER) {
            let tail_bytes_start = bytes_len;
            let mut c = start_idx;
            let mut bit = start_bit;
            let buf_end = cache.buf_start + cache.buf_len;
            while c < chunk_count {
                // SAFETY: `c < chunk_count <= 4`, initialized by `fill_256` or `store_single`.
                let (mut delimiters, mut quotes, mut newlines) = unsafe {
                    (
                        cache.delims.get_unchecked(c).assume_init(),
                        if cache.has_quotes {
                            cache.quotes.get_unchecked(c).assume_init()
                        } else {
                            0
                        },
                        cache.newlines.get_unchecked(c).assume_init(),
                    )
                };
                let chunk_end = (cache.buf_start + ((c + 1) << 6)).min(buf_end);
                let avail = chunk_end - base;
                if bit != 0 {
                    delimiters >>= bit;
                    quotes >>= bit;
                    newlines >>= bit;
                    bit = 0;
                }
                let finish_record = newlines != 0;
                let (rel_end, relevant) = if finish_record {
                    (newlines.trailing_zeros() as usize, newlines.wrapping_sub(1) & !newlines)
                } else {
                    (avail, u64::MAX)
                };
                if quotes & relevant != 0 {
                    clear(bytes, ends);
                    return None;
                }
                let block_delims = delimiters & relevant;
                let mut removed = block_delims;
                if finish_record {
                    if rel_end > 0 {
                        // SAFETY: `base + rel_end - 1 < input_len`.
                        if unsafe { *input_ptr.add(base + rel_end - 1) } == b'\r' {
                            removed |= 1_u64 << (rel_end - 1);
                        }
                    } else if base > record_start {
                        // SAFETY: `base > record_start`, so `base - 1` lies within `input`.
                        let prev_cr = unsafe { *input_ptr.add(base - 1) } == b'\r';
                        if prev_cr && can_strip_prev_cr(bytes_len, start_bytes_len, ends, ends_len, start_ends_len) {
                            bytes_len -= 1;
                        }
                    }
                }
                if ends.capacity() - ends_len < 64 {
                    let fields_needed = block_delims.count_ones() as usize + usize::from(finish_record);
                    if ends.capacity() - ends_len < fields_needed {
                        // SAFETY: first `ends_len` ends are initialized.
                        unsafe { reserve_packed_ends(ends, ends_len, fields_needed) };
                    }
                }
                let block_ptr = if base + 64 <= input_len {
                    // SAFETY: `base + 64 <= input_len`.
                    unsafe { input_ptr.add(base) }
                } else {
                    let p = padded.as_mut_ptr().cast::<u8>();
                    // SAFETY: `base < input_len` and `input_len - base < 64`.
                    unsafe { fill_padded_block_64(input_ptr.add(base), input_len - base, p) };
                    p.cast_const()
                };
                let mut use_exact = false;
                if bytes.capacity() - bytes_len < 72 {
                    let exact_bytes = rel_end - removed.count_ones() as usize;
                    let bytes_needed = if removed == 0 {
                        rel_end.next_multiple_of(8)
                    } else {
                        exact_bytes + 8
                    };
                    if bytes.capacity() - bytes_len < bytes_needed {
                        if bytes.capacity() - bytes_len >= exact_bytes {
                            use_exact = true;
                        } else {
                            // SAFETY: first `bytes_len` bytes are initialized.
                            unsafe { reserve_packed_bytes(bytes, bytes_len, bytes_needed) };
                        }
                    }
                }
                // SAFETY: CPU features and capacities are verified above.
                unsafe {
                    if use_exact {
                        append_packed_block_exact_64(
                            block_ptr,
                            rel_end,
                            removed,
                            block_delims,
                            finish_record,
                            bytes,
                            &mut bytes_len,
                            ends,
                            &mut ends_len,
                        );
                    } else {
                        append_packed_block_64(
                            block_ptr,
                            rel_end,
                            removed,
                            block_delims,
                            finish_record,
                            bytes,
                            &mut bytes_len,
                            ends,
                            &mut ends_len,
                        );
                    }
                }
                if finish_record {
                    // SAFETY: `bytes_len` and `ends_len` bytes/elements were initialized.
                    unsafe {
                        bytes.set_len(bytes_len);
                        ends.set_len(ends_len);
                    }
                    if CERTIFY_ASCII && bytes_len > tail_bytes_start {
                        ascii &= crate::bytes::is_ascii(&bytes[tail_bytes_start..bytes_len]);
                    }
                    let consumed = base + rel_end + 1 - record_start;
                    if consumed > 64 {
                        cache.prefer_direct = true;
                        cache.invalidate();
                    }
                    return Some((consumed, ascii));
                }
                base += avail;
                c += 1;
            }
            if CERTIFY_ASCII && bytes_len > tail_bytes_start {
                // SAFETY: `bytes[tail_bytes_start..bytes_len]` was initialized by the loop above.
                let tail_slice = unsafe { slice::from_raw_parts(bytes.as_ptr().add(tail_bytes_start), bytes_len - tail_bytes_start) };
                ascii &= crate::bytes::is_ascii(tail_slice);
            }
        }

        // Refill 256B (or a 64..255B tail) into the cache when enough input remains,
        // then consume the freshly scanned chunks without rescanning any byte.
        let rem_after_tail = input_len.saturating_sub(base);
        if base - record_start < 64 && rem_after_tail >= 256 {
            // SAFETY: AVX2 is active and `input_len - base >= 256`.
            let ascii_chunks = unsafe { cache.fill_256::<DELIMITER, CERTIFY_ASCII>(input, base) };
            for c in 0..4 {
                // SAFETY: `fill_256` initialized slots `0..4`.
                let (delimiters, quotes, newlines) = unsafe {
                    (
                        cache.delims.get_unchecked(c).assume_init(),
                        if cache.has_quotes {
                            cache.quotes.get_unchecked(c).assume_init()
                        } else {
                            0
                        },
                        cache.newlines.get_unchecked(c).assume_init(),
                    )
                };
                if CERTIFY_ASCII {
                    ascii &= (ascii_chunks & (1_u8 << c)) != 0;
                }
                let finish_record = newlines != 0;
                let (rel_end, relevant) = if finish_record {
                    (newlines.trailing_zeros() as usize, newlines.wrapping_sub(1) & !newlines)
                } else {
                    (64, u64::MAX)
                };
                if quotes & relevant != 0 {
                    clear(bytes, ends);
                    return None;
                }
                let block_delims = delimiters & relevant;
                let mut removed = block_delims;
                if finish_record {
                    if rel_end > 0 {
                        // SAFETY: `base + rel_end - 1 < input_len`.
                        if unsafe { *input_ptr.add(base + rel_end - 1) } == b'\r' {
                            removed |= 1_u64 << (rel_end - 1);
                        }
                    } else if base > record_start {
                        // SAFETY: `base > record_start`, so `base - 1` lies within `input`.
                        let prev_cr = unsafe { *input_ptr.add(base - 1) } == b'\r';
                        if prev_cr && can_strip_prev_cr(bytes_len, start_bytes_len, ends, ends_len, start_ends_len) {
                            bytes_len -= 1;
                        }
                    }
                }
                if ends.capacity() - ends_len < 64 {
                    let fields_needed = block_delims.count_ones() as usize + usize::from(finish_record);
                    if ends.capacity() - ends_len < fields_needed {
                        // SAFETY: first `ends_len` ends are initialized.
                        unsafe { reserve_packed_ends(ends, ends_len, fields_needed) };
                    }
                }
                let mut use_exact = false;
                if bytes.capacity() - bytes_len < 72 {
                    let exact_bytes = rel_end - removed.count_ones() as usize;
                    let bytes_needed = if removed == 0 {
                        rel_end.next_multiple_of(8)
                    } else {
                        exact_bytes + 8
                    };
                    if bytes.capacity() - bytes_len < bytes_needed {
                        if bytes.capacity() - bytes_len >= exact_bytes {
                            use_exact = true;
                        } else {
                            // SAFETY: first `bytes_len` bytes are initialized.
                            unsafe { reserve_packed_bytes(bytes, bytes_len, bytes_needed) };
                        }
                    }
                }
                // SAFETY: `base + 64 <= buf_end <= input_len`.
                let block_ptr = unsafe { input_ptr.add(base) };
                // SAFETY: CPU features and capacities are verified above.
                unsafe {
                    if use_exact {
                        append_packed_block_exact_64(
                            block_ptr,
                            rel_end,
                            removed,
                            block_delims,
                            finish_record,
                            bytes,
                            &mut bytes_len,
                            ends,
                            &mut ends_len,
                        );
                    } else {
                        append_packed_block_64(
                            block_ptr,
                            rel_end,
                            removed,
                            block_delims,
                            finish_record,
                            bytes,
                            &mut bytes_len,
                            ends,
                            &mut ends_len,
                        );
                    }
                }
                if finish_record {
                    // SAFETY: `bytes_len` and `ends_len` bytes/elements were initialized.
                    unsafe {
                        bytes.set_len(bytes_len);
                        ends.set_len(ends_len);
                    }
                    let consumed = base + rel_end + 1 - record_start;
                    if consumed > 64 {
                        cache.prefer_direct = true;
                        cache.invalidate();
                    }
                    return Some((consumed, ascii));
                }
                base += 64;
            }
            cache.prefer_direct = true;
            cache.invalidate();
        } else if base - record_start < 64 && rem_after_tail >= 64 {
            // SAFETY: AVX2 is active and `64 <= input_len - base < 256`.
            let ascii_chunks = unsafe { cache.fill_tail::<DELIMITER, CERTIFY_ASCII>(input, base) };
            let chunk_count = rem_after_tail.div_ceil(64);
            let buf_end = cache.buf_start + cache.buf_len;
            for c in 0..chunk_count {
                // SAFETY: `fill_tail` initialized slots `0..chunk_count`.
                let (delimiters, quotes, newlines) = unsafe {
                    (
                        cache.delims.get_unchecked(c).assume_init(),
                        if cache.has_quotes {
                            cache.quotes.get_unchecked(c).assume_init()
                        } else {
                            0
                        },
                        cache.newlines.get_unchecked(c).assume_init(),
                    )
                };
                if CERTIFY_ASCII {
                    ascii &= (ascii_chunks & (1_u8 << c)) != 0;
                }
                let avail = (buf_end - base).min(64);
                let finish_record = newlines != 0;
                let (rel_end, relevant) = if finish_record {
                    (newlines.trailing_zeros() as usize, newlines.wrapping_sub(1) & !newlines)
                } else {
                    (avail, u64::MAX)
                };
                if quotes & relevant != 0 {
                    clear(bytes, ends);
                    return None;
                }
                let block_delims = delimiters & relevant;
                let mut removed = block_delims;
                if finish_record {
                    if rel_end > 0 {
                        // SAFETY: `base + rel_end - 1 < input_len`.
                        if unsafe { *input_ptr.add(base + rel_end - 1) } == b'\r' {
                            removed |= 1_u64 << (rel_end - 1);
                        }
                    } else if base > record_start {
                        // SAFETY: `base > record_start`, so `base - 1` lies within `input`.
                        let prev_cr = unsafe { *input_ptr.add(base - 1) } == b'\r';
                        if prev_cr && can_strip_prev_cr(bytes_len, start_bytes_len, ends, ends_len, start_ends_len) {
                            bytes_len -= 1;
                        }
                    }
                }
                if ends.capacity() - ends_len < 64 {
                    let fields_needed = block_delims.count_ones() as usize + usize::from(finish_record);
                    if ends.capacity() - ends_len < fields_needed {
                        // SAFETY: first `ends_len` ends are initialized.
                        unsafe { reserve_packed_ends(ends, ends_len, fields_needed) };
                    }
                }
                let block_ptr = if base + 64 <= input_len {
                    // SAFETY: `base + 64 <= input_len`.
                    unsafe { input_ptr.add(base) }
                } else {
                    let p = padded.as_mut_ptr().cast::<u8>();
                    // SAFETY: `base < input_len` and `input_len - base < 64`.
                    unsafe { fill_padded_block_64(input_ptr.add(base), input_len - base, p) };
                    p.cast_const()
                };
                let mut use_exact = false;
                if bytes.capacity() - bytes_len < 72 {
                    let exact_bytes = rel_end - removed.count_ones() as usize;
                    let bytes_needed = if removed == 0 {
                        rel_end.next_multiple_of(8)
                    } else {
                        exact_bytes + 8
                    };
                    if bytes.capacity() - bytes_len < bytes_needed {
                        if bytes.capacity() - bytes_len >= exact_bytes {
                            use_exact = true;
                        } else {
                            // SAFETY: first `bytes_len` bytes are initialized.
                            unsafe { reserve_packed_bytes(bytes, bytes_len, bytes_needed) };
                        }
                    }
                }
                // SAFETY: CPU features and capacities are verified above.
                unsafe {
                    if use_exact {
                        append_packed_block_exact_64(
                            block_ptr,
                            rel_end,
                            removed,
                            block_delims,
                            finish_record,
                            bytes,
                            &mut bytes_len,
                            ends,
                            &mut ends_len,
                        );
                    } else {
                        append_packed_block_64(
                            block_ptr,
                            rel_end,
                            removed,
                            block_delims,
                            finish_record,
                            bytes,
                            &mut bytes_len,
                            ends,
                            &mut ends_len,
                        );
                    }
                }
                if finish_record {
                    // SAFETY: `bytes_len` and `ends_len` bytes/elements were initialized.
                    unsafe {
                        bytes.set_len(bytes_len);
                        ends.set_len(ends_len);
                    }
                    let consumed = base + rel_end + 1 - record_start;
                    if consumed > 64 {
                        cache.prefer_direct = true;
                        cache.invalidate();
                    }
                    return Some((consumed, ascii));
                }
                base += avail;
            }
            cache.prefer_direct = true;
            cache.invalidate();
        }
    }

    let v_delim = _mm256_set1_epi8(DELIMITER.cast_signed());
    let v_quote = _mm256_set1_epi8(b'"'.cast_signed());
    let v_nl = _mm256_set1_epi8(b'\n'.cast_signed());
    let mut ascii_high = _mm256_set1_epi8(0);

    loop {
        if base - record_start >= MAX_BATCHED_RECORD {
            clear(bytes, ends);
            return None;
        }
        let (block_ptr, v0, v1, block_end) = if base + 64 <= input_len {
            // SAFETY: `base + 64 <= input_len`.
            unsafe {
                let p = input_ptr.add(base);
                (
                    p,
                    _mm256_loadu_si256(p.cast::<__m256i>()),
                    _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
                    base + 64,
                )
            }
        } else if base < input_len {
            let p = padded.as_mut_ptr().cast::<u8>();
            // SAFETY: `base < input_len` and `input_len - base < 64`.
            unsafe {
                fill_padded_block_64(input_ptr.add(base), input_len - base, p);
                (
                    p.cast_const(),
                    _mm256_loadu_si256(p.cast::<__m256i>()),
                    _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
                    input_len,
                )
            }
        } else {
            clear(bytes, ends);
            return None;
        };

        if CERTIFY_ASCII {
            ascii_high = _mm256_or_si256(ascii_high, _mm256_or_si256(v0, v1));
        }

        let delim_lo = _mm256_cmpeq_epi8(v0, v_delim);
        let quote_lo = _mm256_cmpeq_epi8(v0, v_quote);
        let nl_lo = _mm256_cmpeq_epi8(v0, v_nl);
        let delim_hi = _mm256_cmpeq_epi8(v1, v_delim);
        let quote_hi = _mm256_cmpeq_epi8(v1, v_quote);
        let nl_hi = _mm256_cmpeq_epi8(v1, v_nl);

        let qn = _mm256_or_si256(_mm256_or_si256(quote_lo, nl_lo), _mm256_or_si256(quote_hi, nl_hi));
        if _mm256_testz_si256(qn, qn) != 0 {
            let delimiters = u64::from(_mm256_movemask_epi8(delim_lo).cast_unsigned())
                | (u64::from(_mm256_movemask_epi8(delim_hi).cast_unsigned()) << 32);
            if delimiters == 0 {
                if bytes.capacity() - bytes_len < 64 {
                    // SAFETY: first `bytes_len` bytes are initialized.
                    unsafe { reserve_packed_bytes(bytes, bytes_len, 64) };
                }
                // SAFETY: `bytes` has >= 64 spare bytes past `bytes_len`.
                unsafe {
                    let dst = bytes.as_mut_ptr().add(bytes_len);
                    _mm256_storeu_si256(dst.cast::<__m256i>(), v0);
                    _mm256_storeu_si256(dst.add(32).cast::<__m256i>(), v1);
                }
                bytes_len += 64;
            } else {
                if ends.capacity() - ends_len < 64 {
                    let fields_needed = delimiters.count_ones() as usize;
                    if ends.capacity() - ends_len < fields_needed {
                        // SAFETY: first `ends_len` ends are initialized.
                        unsafe { reserve_packed_ends(ends, ends_len, fields_needed) };
                    }
                }
                let mut use_exact = false;
                if bytes.capacity() - bytes_len < 72 {
                    let exact_bytes = 64 - delimiters.count_ones() as usize;
                    let bytes_needed = exact_bytes + 8;
                    if bytes.capacity() - bytes_len < bytes_needed {
                        if bytes.capacity() - bytes_len >= exact_bytes {
                            use_exact = true;
                        } else {
                            // SAFETY: first `bytes_len` bytes are initialized.
                            unsafe { reserve_packed_bytes(bytes, bytes_len, bytes_needed) };
                        }
                    }
                }
                // SAFETY: CPU features and capacities are verified above.
                unsafe {
                    if use_exact {
                        append_packed_block_exact_64(
                            block_ptr,
                            64,
                            delimiters,
                            delimiters,
                            false,
                            bytes,
                            &mut bytes_len,
                            ends,
                            &mut ends_len,
                        );
                    } else {
                        append_packed_block_64(
                            block_ptr,
                            64,
                            delimiters,
                            delimiters,
                            false,
                            bytes,
                            &mut bytes_len,
                            ends,
                            &mut ends_len,
                        );
                    }
                }
            }
            base += 64;
            continue;
        }

        let delimiters =
            u64::from(_mm256_movemask_epi8(delim_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(delim_hi).cast_unsigned()) << 32);
        let quotes =
            u64::from(_mm256_movemask_epi8(quote_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(quote_hi).cast_unsigned()) << 32);
        let newlines =
            u64::from(_mm256_movemask_epi8(nl_lo).cast_unsigned()) | (u64::from(_mm256_movemask_epi8(nl_hi).cast_unsigned()) << 32);

        let relevant = newlines.wrapping_sub(1) & !newlines;
        if quotes & relevant != 0 {
            clear(bytes, ends);
            return None;
        }
        assert_ne!(
            newlines, 0,
            "quote-free blocks continued above and quotes before any newline declined"
        );
        let rel_end = newlines.trailing_zeros() as usize;
        if base + rel_end + 1 - record_start > MAX_BATCHED_RECORD {
            clear(bytes, ends);
            return None;
        }
        let block_delims = delimiters & relevant;
        let mut removed = block_delims;
        if rel_end != 0 {
            // SAFETY: `rel_end - 1 < 64` and `block_ptr` is valid for 64 bytes.
            if unsafe { *block_ptr.add(rel_end - 1) } == b'\r' {
                removed |= 1_u64 << (rel_end - 1);
            }
        } else if base > record_start {
            // SAFETY: `base > record_start`, so `base - 1` lies within `input`.
            let prev_cr = unsafe { *input_ptr.add(base - 1) } == b'\r';
            if prev_cr && can_strip_prev_cr(bytes_len, start_bytes_len, ends, ends_len, start_ends_len) {
                bytes_len -= 1;
            }
        }
        if ends.capacity() - ends_len < 64 {
            let fields_needed = block_delims.count_ones() as usize + 1;
            if ends.capacity() - ends_len < fields_needed {
                // SAFETY: first `ends_len` ends are initialized.
                unsafe { reserve_packed_ends(ends, ends_len, fields_needed) };
            }
        }
        let mut use_exact = false;
        if bytes.capacity() - bytes_len < 72 {
            let exact_bytes = rel_end - removed.count_ones() as usize;
            let bytes_needed = if removed == 0 {
                rel_end.next_multiple_of(8)
            } else {
                exact_bytes + 8
            };
            if bytes.capacity() - bytes_len < bytes_needed {
                if bytes.capacity() - bytes_len >= exact_bytes {
                    use_exact = true;
                } else {
                    // SAFETY: first `bytes_len` bytes are initialized.
                    unsafe { reserve_packed_bytes(bytes, bytes_len, bytes_needed) };
                }
            }
        }
        // SAFETY: CPU features and capacities are verified above.
        unsafe {
            if use_exact {
                append_packed_block_exact_64(
                    block_ptr,
                    rel_end,
                    removed,
                    block_delims,
                    true,
                    bytes,
                    &mut bytes_len,
                    ends,
                    &mut ends_len,
                );
            } else {
                append_packed_block_64(
                    block_ptr,
                    rel_end,
                    removed,
                    block_delims,
                    true,
                    bytes,
                    &mut bytes_len,
                    ends,
                    &mut ends_len,
                );
            }
        }
        // SAFETY: `bytes_len` and `ends_len` bytes/elements were initialized.
        unsafe {
            bytes.set_len(bytes_len);
            ends.set_len(ends_len);
        }
        let shift = rel_end + 1;
        let next_pos = base + shift;
        let consumed = next_pos - record_start;
        cache.prefer_direct = consumed > 64;
        if !cache.prefer_direct && next_pos < block_end {
            let rem_nl = newlines >> shift;
            if rem_nl != 0 {
                cache.store_single(input, next_pos, block_end, DELIMITER, delimiters >> shift, quotes >> shift, rem_nl);
            }
        }
        let final_ascii = if CERTIFY_ASCII {
            ascii && _mm256_movemask_epi8(ascii_high) == 0
        } else {
            true
        };
        return Some((consumed, final_ascii));
    }
}

/// Parse one plain owned record with AVX2 and BMI2.
///
/// Returns `None` in two distinct cases:
/// - When AVX2 and BMI2 are available (see [`default_plain_packed_available`])
///   and the kernel rejects the record, `output` is cleared, including any
///   contents stored before the call.
/// - When the CPU lacks AVX2 or BMI2, the kernel returns `None` immediately
///   and leaves `output` untouched.
#[cfg(target_arch = "x86_64")]
pub fn try_parse_default_plain_packed<const DELIMITER: u8>(input: &[u8], output: &mut RecordStorage) -> Option<usize> {
    let mut cache = PlainMaskCache::new();
    try_parse_default_plain_packed_cached::<DELIMITER, false>(input, 0, output, &mut cache)
}

/// Parse one plain owned record and certify ASCII while processing it.
///
/// Returns `None` in two distinct cases:
/// - When AVX2 and BMI2 are available (see [`default_plain_packed_available`])
///   and the kernel rejects the record, `output` is cleared, including any
///   contents stored before the call.
/// - When the CPU lacks AVX2 or BMI2, the kernel returns `None` immediately
///   and leaves `output` untouched.
#[cfg(target_arch = "x86_64")]
pub fn try_parse_default_plain_packed_ascii<const DELIMITER: u8>(input: &[u8], output: &mut RecordStorage) -> Option<usize> {
    let mut cache = PlainMaskCache::new();
    try_parse_default_plain_packed_cached::<DELIMITER, true>(input, 0, output, &mut cache)
}

/// # Safety
///
/// The CPU must support AVX2 and BMI2.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi2")]
unsafe fn try_parse_default_plain_packed_mode_x86<const DELIMITER: u8, const CERTIFY_ASCII: bool>(
    input: &[u8],
    bytes: &mut Vec<u8>,
    ends: &mut EndOffsets,
) -> Option<(usize, bool)> {
    let mut consumed = 0;
    let mut ascii = true;
    let mut padded = None;
    loop {
        if consumed == MAX_BATCHED_RECORD {
            clear(bytes, ends);
            return None;
        }
        let Some(block) = padded_block::<32>(input, consumed, &mut padded) else {
            clear(bytes, ends);
            return None;
        };
        let (delimiters, quotes, newlines, words) = csv_masks_words_avx2::<DELIMITER>(block);
        let block_ascii = (words[0] | words[1] | words[2] | words[3]) & 0x8080_8080_8080_8080 == 0;
        ascii &= !CERTIFY_ASCII || block_ascii;
        let record_end = newlines.trailing_zeros() as usize;
        let relevant = bits_before_first(newlines);
        if u64::from(quotes) & relevant != 0 {
            clear(bytes, ends);
            return None;
        }
        let delimiters = u64::from(delimiters) & relevant;
        let finish_record = record_end != 32;
        let mut removed = delimiters;
        if finish_record {
            if record_end != 0 {
                if block[record_end - 1] == b'\r' {
                    removed |= 1_u64 << (record_end - 1);
                }
            } else if consumed != 0 && input[consumed - 1] == b'\r' {
                // The previous block was copied whole, and a CR is never a
                // separator, so the CR is the last output byte.
                bytes.pop();
            }
            removed |= !lower_bits(record_end);
        }
        let removed_bytes = removed.to_le_bytes();
        let packed = [
            pack_bytes_bmi2(words[0], removed_bytes[0]),
            pack_bytes_bmi2(words[1], removed_bytes[1]),
            pack_bytes_bmi2(words[2], removed_bytes[2]),
            pack_bytes_bmi2(words[3], removed_bytes[3]),
        ];
        let removed = u32::try_from(removed & 0xffff_ffff).unwrap_or_default();
        let delimiters = u32::try_from(delimiters).unwrap_or_default();
        append_packed_plain(bytes, ends, packed, removed, delimiters, finish_record);
        // gamma::skip(stmt.delete_assign, reason = "mutation causes non-termination or unbounded resource use")
        // gamma::skip(literal.int_to_zero, reason = "mutation causes non-termination or unbounded resource use")
        consumed += if finish_record { record_end + 1 } else { 32 };
        if finish_record {
            return Some((consumed, ascii));
        }
    }
}

/// Append packed words and the field ends of one block.
///
/// Byte `i` of `removed` marks the bytes dropped from word `i` before it was
/// packed, so the word keeps eight bytes minus that byte's popcount.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "each delimiter's kernel is compiled in the crate that names it, where this body is only inlined on request"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn append_packed_plain(
    bytes: &mut Vec<u8>,
    ends: &mut EndOffsets,
    packed: [u64; 4],
    removed: u32,
    mut delimiters: u32,
    finish_record: bool,
) {
    let pairs = removed - ((removed >> 1) & 0x5555_5555);
    let nibbles = (pairs & 0x3333_3333) + ((pairs >> 2) & 0x3333_3333);
    let removed_counts = (nibbles + (nibbles >> 4)) & 0x0f0f_0f0f;
    // Each byte holds at most 8, so the running sums stay below 256.
    let [first, second, third, total] = (0x0808_0808 - removed_counts).wrapping_mul(0x0101_0101).to_le_bytes();
    let starts = [0, first, second, third];
    let decoded_len = usize::from(total);

    let base = bytes.len();
    bytes.reserve(decoded_len + 8);
    ends.reserve(delimiters.count_ones() as usize + usize::from(finish_record));
    for (word, start) in packed.into_iter().zip(starts) {
        // SAFETY: every start is at most `decoded_len`, and the eight spare
        // bytes reserved past it make each full-word store fit.
        unsafe {
            bytes
                .as_mut_ptr()
                .add(base + usize::from(start))
                .cast::<u64>()
                .write_unaligned(word);
        }
    }
    // SAFETY: each store starts at its word's running sum and covers eight
    // bytes, at least that word's kept count, so the stores initialize every
    // byte below the new length.
    unsafe { bytes.set_len(base + decoded_len) };

    let mut removed = 0;
    while delimiters != 0 {
        let delimiter = delimiters.trailing_zeros() as usize;
        delimiters &= delimiters - 1;
        // SAFETY: `ends` was reserved one slot for each delimiter.
        unsafe { ends.push_reserved(base + delimiter - removed) };
        removed += 1;
    }
    if finish_record {
        // SAFETY: the final end owns the slot reserved past the delimiters.
        unsafe { ends.push_reserved(base + decoded_len) };
    }
}

/// Parse one quote-heavy record from two AVX2 masks.
///
/// On `None`, `output` holds what it held before the call when the kernel
/// declines before it appends anything, and is empty when it declines partway
/// through the record.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub fn try_parse_default_quoted_record_structural<const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
    max_field_bytes: usize,
) -> Option<(usize, bool)> {
    try_parse_default_quoted_record_structural_mode::<b',', CHECK_FIELD_LIMIT, false, false>(input, output, max_field_bytes)
}

/// Parse one quote-heavy record while preserving a previously settled prefix
/// if the structural attempt cannot handle the remaining window.
///
/// On `None`, `output` holds exactly what it held before the call: the kernel
/// truncates it back to the prefix stored there.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub fn try_parse_default_quoted_record_structural_appending<const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
    max_field_bytes: usize,
) -> Option<(usize, bool)> {
    try_parse_quoted_record_structural_appending::<b',', CHECK_FIELD_LIMIT>(input, output, max_field_bytes)
}

/// [`try_parse_default_quoted_record_structural_appending`] for a dialect that
/// differs from the default one only in `DELIMITER`.
///
/// On `None`, `output` holds exactly what it held before the call: the kernel
/// truncates it back to the prefix stored there.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline]
pub fn try_parse_quoted_record_structural_appending<const DELIMITER: u8, const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
    max_field_bytes: usize,
) -> Option<(usize, bool)> {
    try_parse_default_quoted_record_structural_mode::<DELIMITER, CHECK_FIELD_LIMIT, true, false>(input, output, max_field_bytes)
}

/// Parse one complete quote-heavy record and certify ASCII from loaded blocks.
///
/// On `None`, `output` holds what it held before the call when the kernel
/// declines before it appends anything, and is empty when it declines partway
/// through the record.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub fn try_parse_default_quoted_record_structural_ascii<const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
    max_field_bytes: usize,
) -> Option<(usize, bool)> {
    try_parse_quoted_record_structural_ascii::<b',', CHECK_FIELD_LIMIT>(input, output, max_field_bytes)
}

/// [`try_parse_default_quoted_record_structural_ascii`] for a dialect that
/// differs from the default one only in `DELIMITER`.
///
/// On `None`, `output` holds what it held before the call when the kernel
/// declines before it appends anything, and is empty when it declines partway
/// through the record.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline]
pub fn try_parse_quoted_record_structural_ascii<const DELIMITER: u8, const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    output: &mut RecordStorage,
    max_field_bytes: usize,
) -> Option<(usize, bool)> {
    try_parse_default_quoted_record_structural_mode::<DELIMITER, CHECK_FIELD_LIMIT, false, true>(input, output, max_field_bytes)
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn try_parse_default_quoted_record_structural_mode<
    const DELIMITER: u8,
    const CHECK_FIELD_LIMIT: bool,
    const PRESERVE_PREFIX: bool,
    const CERTIFY_ASCII: bool,
>(
    input: &[u8],
    output: &mut RecordStorage,
    max_field_bytes: usize,
) -> Option<(usize, bool)> {
    const {
        assert_kernel_delimiter(DELIMITER);
    }
    if input.len() < 32 {
        return None;
    }
    #[cfg(target_arch = "x86_64")]
    {
        let feats = x86_features();
        if (feats & (X86_FEAT_AVX2 | X86_FEAT_BMI1 | X86_FEAT_POPCNT | X86_FEAT_PCLMULQDQ))
            == (X86_FEAT_AVX2 | X86_FEAT_BMI1 | X86_FEAT_POPCNT | X86_FEAT_PCLMULQDQ)
        {
            // SAFETY: runtime detection proved AVX2, BMI1, POPCNT, and PCLMULQDQ.
            return unsafe {
                try_parse_default_quoted_record_structural_avx2_clmul::<DELIMITER, CHECK_FIELD_LIMIT, PRESERVE_PREFIX, CERTIFY_ASCII>(
                    input,
                    output,
                    max_field_bytes,
                )
            };
        }
        if (feats & X86_FEAT_AVX2) != 0 {
            // SAFETY: runtime detection proved AVX2 support.
            return unsafe {
                try_parse_default_quoted_record_structural_avx2::<DELIMITER, CHECK_FIELD_LIMIT, PRESERVE_PREFIX, CERTIFY_ASCII>(
                    input,
                    output,
                    max_field_bytes,
                )
            };
        }
        no_simd_option()
    }
    #[cfg(not(target_arch = "x86_64"))]
    if avx2_available() {
        // SAFETY: runtime detection proved AVX2 support.
        unsafe {
            try_parse_default_quoted_record_structural_avx2::<DELIMITER, CHECK_FIELD_LIMIT, PRESERVE_PREFIX, CERTIFY_ASCII>(
                input,
                output,
                max_field_bytes,
            )
        }
    } else {
        no_simd_option()
    }
}

/// # Safety
///
/// The CPU must support AVX2, BMI1, POPCNT, and PCLMULQDQ.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi1,popcnt,pclmulqdq")]
#[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn try_parse_default_quoted_record_structural_avx2_clmul<
    const DELIMITER: u8,
    const CHECK_FIELD_LIMIT: bool,
    const PRESERVE_PREFIX: bool,
    const CERTIFY_ASCII: bool,
>(
    input: &[u8],
    output: &mut RecordStorage,
    max_field_bytes: usize,
) -> Option<(usize, bool)> {
    let prefix_ascii = CERTIFY_ASCII && output.is_ascii_certified();
    let (bytes, ends) = output.parts_mut();
    let initial_bytes = bytes.len();
    let initial_fields = ends.len();
    if input.len() < 64 {
        return None;
    }
    let ptr = input.as_ptr();
    // SAFETY: `input.len() >= 64`.
    let (v0, v1) = unsafe {
        (
            _mm256_loadu_si256(ptr.cast::<__m256i>()),
            _mm256_loadu_si256(ptr.add(32).cast::<__m256i>()),
        )
    };
    let v_delim = _mm256_set1_epi8(DELIMITER.cast_signed());
    let v_quote = _mm256_set1_epi8(b'"'.cast_signed());
    let v_nl = _mm256_set1_epi8(b'\n'.cast_signed());
    let quotes = u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v0, v_quote)).cast_unsigned())
        | (u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v1, v_quote)).cast_unsigned()) << 32);
    if CERTIFY_ASCII && quotes == 0 {
        return None;
    }
    let newlines = u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v0, v_nl)).cast_unsigned())
        | (u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v1, v_nl)).cast_unsigned()) << 32);
    // SAFETY: caller guarantees PCLMULQDQ support.
    let outside = !unsafe { quote_parity_clmul(quotes) };
    let record_end_mask = newlines & outside;
    if record_end_mask == 0 {
        return None;
    }
    let delimiters = u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v0, v_delim)).cast_unsigned())
        | (u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(v1, v_delim)).cast_unsigned()) << 32);
    let record_end_bit = record_end_mask & record_end_mask.wrapping_neg();
    let record_end = record_end_bit.trailing_zeros() as usize;
    let mut separators = delimiters & outside & record_end_bit.wrapping_sub(1);
    let field_count = separators.count_ones() as usize + 1;
    bytes.reserve(record_end);
    ends.reserve(field_count);
    // SAFETY: `ends` has `field_count` spare slots past `initial_fields`.
    let mut ends_ptr = unsafe { ends.as_mut_ptr().add(initial_fields) };
    let mut field_start = 0;
    let mut field_start_marker = 1_u64;
    while separators != 0 {
        let separator_bit = separators & separators.wrapping_neg();
        let separator = separators.trailing_zeros() as usize;
        separators &= separators - 1;
        let field_quotes = quotes & separator_bit.wrapping_sub(1) & !field_start_marker.wrapping_sub(1);
        // SAFETY: `bytes` was reserved `record_end` bytes past `initial_bytes`.
        let appended =
            unsafe { append_structural_field::<CHECK_FIELD_LIMIT>(input, bytes, field_start, separator, field_quotes, max_field_bytes) };
        if !appended {
            rollback_structural(bytes, ends, initial_bytes, initial_fields, PRESERVE_PREFIX);
            return None;
        }
        // SAFETY: one reserved slot per separator.
        unsafe {
            ends_ptr.write(bytes.len());
            ends_ptr = ends_ptr.add(1);
        }
        field_start = separator + 1;
        field_start_marker = separator_bit;
    }
    // SAFETY: `record_end > field_start` and `record_end < 64 <= input.len()`.
    let field_end = if record_end > field_start && unsafe { *ptr.add(record_end - 1) } == b'\r' {
        record_end - 1
    } else {
        record_end
    };
    let field_quotes = quotes & record_end_bit.wrapping_sub(1) & !field_start_marker.wrapping_sub(1);
    // SAFETY: `bytes` was reserved `record_end` bytes past `initial_bytes`.
    let appended =
        unsafe { append_structural_field::<CHECK_FIELD_LIMIT>(input, bytes, field_start, field_end, field_quotes, max_field_bytes) };
    if !appended {
        rollback_structural(bytes, ends, initial_bytes, initial_fields, PRESERVE_PREFIX);
        return None;
    }
    // SAFETY: final field owns the last reserved slot in `ends`.
    unsafe {
        ends_ptr.write(bytes.len());
        ends.set_len(initial_fields + field_count);
    }
    if prefix_ascii && _mm256_movemask_epi8(_mm256_or_si256(v0, v1)) == 0 {
        // SAFETY: the bytes stored before the call were ASCII, and both 32B
        // blocks had no high bit set.
        unsafe { output.certify_ascii() };
    }
    Some((record_end + 1, true))
}

/// # Safety
///
/// The CPU must support AVX2.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn try_parse_default_quoted_record_structural_avx2<
    const DELIMITER: u8,
    const CHECK_FIELD_LIMIT: bool,
    const PRESERVE_PREFIX: bool,
    const CERTIFY_ASCII: bool,
>(
    input: &[u8],
    output: &mut RecordStorage,
    max_field_bytes: usize,
) -> Option<(usize, bool)> {
    let prefix_ascii = CERTIFY_ASCII && output.is_ascii_certified();
    let (bytes, ends) = output.parts_mut();
    let initial_bytes = bytes.len();
    let initial_fields = ends.len();
    let (first, rest) = input.split_first_chunk::<32>()?;
    let (second, _) = rest.split_first_chunk::<32>()?;
    let (delimiters_low, quotes_low, newlines_low, ascii_low) = if CERTIFY_ASCII {
        csv_masks_ascii_avx2::<DELIMITER>(first)
    } else {
        let (d, q, n) = csv_masks_avx2::<DELIMITER>(first);
        (d, q, n, false)
    };
    let (delimiters_high, quotes_high, newlines_high, ascii_high) = if CERTIFY_ASCII {
        csv_masks_ascii_avx2::<DELIMITER>(second)
    } else {
        let (d, q, n) = csv_masks_avx2::<DELIMITER>(second);
        (d, q, n, false)
    };
    let delimiters = u64::from(delimiters_low) | (u64::from(delimiters_high) << 32);
    let quotes = u64::from(quotes_low) | (u64::from(quotes_high) << 32);
    let newlines = u64::from(newlines_low) | (u64::from(newlines_high) << 32);
    if CERTIFY_ASCII && quotes == 0 {
        return None;
    }
    let outside = !quote_parity(quotes);
    let record_end_mask = newlines & outside;
    if record_end_mask == 0 {
        return None;
    }
    let record_end_bit = record_end_mask & record_end_mask.wrapping_neg();
    let record_end = record_end_bit.trailing_zeros() as usize;
    let mut separators = delimiters & outside & record_end_bit.wrapping_sub(1);
    bytes.reserve(record_end);
    ends.reserve(separators.count_ones() as usize + 1);
    let mut field_start = 0;
    let mut field_start_marker = 1_u64;
    while separators != 0 {
        let separator_bit = separators & separators.wrapping_neg();
        let separator = separators.trailing_zeros() as usize;
        separators &= separators - 1;
        let field_quotes = quotes & separator_bit.wrapping_sub(1) & !field_start_marker.wrapping_sub(1);
        // SAFETY: `bytes` was reserved `record_end` bytes past `initial_bytes`,
        // the earlier fields appended at most `field_start` of them, and
        // `separator < record_end`.
        let appended =
            unsafe { append_structural_field::<CHECK_FIELD_LIMIT>(input, bytes, field_start, separator, field_quotes, max_field_bytes) };
        if !appended {
            rollback_structural(bytes, ends, initial_bytes, initial_fields, PRESERVE_PREFIX);
            return None;
        }
        // SAFETY: `ends` was reserved one slot per separator plus the final
        // field.
        unsafe { ends.push_reserved(bytes.len()) };
        field_start = separator + 1;
        field_start_marker = separator_bit;
    }
    let field_end = if record_end > field_start && input[record_end - 1] == b'\r' {
        record_end - 1
    } else {
        record_end
    };
    let field_quotes = quotes & record_end_bit.wrapping_sub(1) & !field_start_marker.wrapping_sub(1);
    // SAFETY: `bytes` was reserved `record_end` bytes past `initial_bytes`,
    // the earlier fields appended at most `field_start` of them, and
    // `field_end <= record_end`.
    let appended =
        unsafe { append_structural_field::<CHECK_FIELD_LIMIT>(input, bytes, field_start, field_end, field_quotes, max_field_bytes) };
    if !appended {
        rollback_structural(bytes, ends, initial_bytes, initial_fields, PRESERVE_PREFIX);
        return None;
    }
    // SAFETY: the final field owns the extra reserved slot in `ends`.
    unsafe { ends.push_reserved(bytes.len()) };
    if prefix_ascii && ascii_low && ascii_high {
        // SAFETY: the bytes stored before the call were ASCII, and every
        // appended byte comes from the two blocks that were checked ASCII.
        unsafe { output.certify_ascii() };
    }
    Some((record_end + 1, true))
}

/// Append the decoded bytes of `input[field_start..field_end]`.
///
/// # Safety
///
/// `bytes` must have spare capacity for `field_end - field_start` bytes.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
#[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
unsafe fn append_structural_field<const CHECK_FIELD_LIMIT: bool>(
    input: &[u8],
    bytes: &mut Vec<u8>,
    field_start: usize,
    field_end: usize,
    field_quotes: u64,
    max_field_bytes: usize,
) -> bool {
    if field_quotes != 0 {
        // SAFETY: the caller's capacity guarantee covers the same range.
        return unsafe {
            append_masked_quoted_field(
                input,
                bytes,
                field_start,
                field_end,
                field_quotes,
                max_field_bytes,
                CHECK_FIELD_LIMIT,
            )
        };
    }
    let field = &input[field_start..field_end];
    if CHECK_FIELD_LIMIT && field.len() > max_field_bytes {
        return false;
    }
    // SAFETY: the caller guarantees spare capacity for `field.len()` bytes.
    unsafe { append_reserved(bytes, field) };
    true
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
#[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
fn rollback_structural(bytes: &mut Vec<u8>, ends: &mut EndOffsets, initial_bytes: usize, initial_fields: usize, preserve_prefix: bool) {
    if preserve_prefix {
        bytes.truncate(initial_bytes);
        ends.truncate(initial_fields);
    } else {
        clear(bytes, ends);
    }
}

/// Append the unquoted, unescaped bytes of `input[field_start..field_end]`.
///
/// # Safety
///
/// `bytes` must have spare capacity for `field_end - field_start` bytes.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "quoted structural records call this once per field; folding mask bounds into the caller removes the dominant per-field call frame"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn append_masked_quoted_field(
    input: &[u8],
    bytes: &mut Vec<u8>,
    field_start: usize,
    field_end: usize,
    field_quotes: u64,
    max_field_bytes: usize,
    check_field_limit: bool,
) -> bool {
    let Some(closing) = field_end.checked_sub(1) else {
        return false;
    };
    let outer_quotes = (1_u64 << field_start) | (1_u64 << closing);
    if field_quotes == outer_quotes {
        let field = &input[field_start + 1..closing];
        if check_field_limit && field.len() > max_field_bytes {
            return false;
        }
        // SAFETY: the field is shorter than the range the caller reserved.
        unsafe { append_reserved(bytes, field) };
        return true;
    }
    if field_quotes & outer_quotes != outer_quotes {
        return false;
    }
    let field = &input[field_start + 1..closing];
    if check_field_limit && field.len() > max_field_bytes {
        return false;
    }
    let mut escaped = field_quotes & !outer_quotes;
    let mut segment_start = field_start + 1;
    while escaped != 0 {
        let first = escaped.trailing_zeros() as usize;
        let second = first + 1;
        let pair = (1_u64 << first) | (1_u64 << second);
        if escaped & pair != pair {
            return false;
        }
        // SAFETY: each segment and each unescaped quote replaces at least as
        // many input bytes of the reserved range, so the output never needs
        // more than the caller reserved.
        unsafe {
            append_reserved(bytes, &input[segment_start..first]);
            push_reserved(bytes, b'"');
        }
        segment_start = second + 1;
        escaped &= !pair;
    }
    // SAFETY: as for the segments above.
    unsafe { append_reserved(bytes, &input[segment_start..closing]) };
    true
}

/// Append `segment` without growing `bytes`.
///
/// # Safety
///
/// `bytes` must have spare capacity for `segment.len()` bytes.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
#[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn append_reserved(bytes: &mut Vec<u8>, segment: &[u8]) {
    let len = bytes.len();
    let n = segment.len();
    let new_len = len + n;
    debug_assert!(new_len <= bytes.capacity(), "the caller must reserve room for the whole segment");
    // SAFETY: the caller guarantees `new_len` is within capacity, so the
    // destination is allocated. `segment` is a shared borrow and `bytes` a
    // unique one, so they cannot overlap, and the copy initializes every
    // byte that `set_len` exposes.
    unsafe {
        crate::bytes::copy_short_nonoverlapping_scalar(segment.as_ptr(), bytes.as_mut_ptr().add(len), n);
        bytes.set_len(new_len);
    }
}

/// Push `value` without growing `values`.
///
/// # Safety
///
/// `values` must have spare capacity for one element.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
#[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn push_reserved<T>(values: &mut Vec<T>, value: T) {
    let len = values.len();
    debug_assert!(len < values.capacity(), "the caller must reserve a spare slot");
    // SAFETY: the caller guarantees a spare slot at `len`, and the write
    // initializes it before `set_len` exposes it.
    unsafe {
        values.as_mut_ptr().add(len).write(value);
        values.set_len(len + 1);
    }
}

#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "segment length specialization is part of the quoted parser hot loop"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn append_segment(bytes: &mut Vec<u8>, segment: &[u8]) {
    let len = bytes.len();
    let n = segment.len();
    // #[gamma::skip(cond.always_true, relational.lt_to_le, tag = "equivalent", reason = "when the segment already fits, extend_from_slice and the inline copy append the identical bytes and length without allocation, including an empty segment")]
    if bytes.capacity() - len < n {
        bytes.extend_from_slice(segment);
        return;
    }

    #[cfg(test)]
    assert!(n <= bytes.capacity() - len);
    // SAFETY: the capacity check proves the destination range is allocated,
    // and parser input cannot alias caller-owned output through the safe API.
    unsafe {
        // #[gamma::skip(call_result.default, reason = "default_after preserves this copy and its unit result is already Default")]
        crate::bytes::copy_short_nonoverlapping_scalar(segment.as_ptr(), bytes.as_mut_ptr().add(len), n);
        bytes.set_len(len + n);
    }
}

#[inline(always)]
#[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
fn consume_field_raw_bytes(field_bytes_left: &mut usize, added: usize, check_field_limit: bool) -> ControlFlow<()> {
    if !check_field_limit {
        return ControlFlow::Continue(());
    }
    let Some(remaining) = field_bytes_left.checked_sub(added) else {
        return ControlFlow::Break(());
    };
    *field_bytes_left = remaining;
    ControlFlow::Continue(())
}

#[inline]
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn clear(bytes: &mut Vec<u8>, ends: &mut EndOffsets) {
    bytes.clear();
    ends.clear();
}

#[inline]
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn lower_bits(bit: usize) -> u64 {
    if bit >= 64 { u64::MAX } else { (1_u64 << bit).wrapping_sub(1) }
}

#[inline]
#[cfg(target_arch = "x86_64")]
fn bits_before_first(mask: u32) -> u64 {
    u64::from((mask & mask.wrapping_neg()).wrapping_sub(1))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "pclmulqdq")]
#[inline]
unsafe fn quote_parity_clmul(quotes: u64) -> u64 {
    use core::arch::x86_64::{_mm_clmulepi64_si128, _mm_cvtsi128_si64, _mm_set_epi64x};
    let v = _mm_set_epi64x(0, quotes.cast_signed());
    let ones = _mm_set1_epi8(-1);
    _mm_cvtsi128_si64(_mm_clmulepi64_si128::<0x00>(v, ones)).cast_unsigned()
}

#[inline]
#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
fn quote_parity(mut quotes: u64) -> u64 {
    quotes ^= quotes << 1;
    quotes ^= quotes << 2;
    quotes ^= quotes << 4;
    quotes ^= quotes << 8;
    quotes ^= quotes << 16;
    quotes ^ (quotes << 32)
}

#[cfg(test)]
mod focused_tests;

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn plain_mask_cache_extends_strict_crlf_certification_into_tail_block() {
        if !(avx2_available() && popcnt_available()) {
            return;
        }
        let mut input = Vec::new();
        for _ in 0..30 {
            input.extend_from_slice(b"abcdef,1234\r\n");
        }
        let mut cache = PlainMaskCache::with_certification(PlainMaskCertification::StrictCrLf);
        // SAFETY: AVX2 availability was checked above and `0` is in bounds.
        let _ = unsafe { cache.fill_256_mode::<b',', false, b'\r', false>(&input, 0, 0) };
        let tail_start = cache.buf_start + cache.buf_len;
        assert!(tail_start < input.len());
        // SAFETY: AVX2 availability was checked above and `tail_start` is in bounds.
        let _ = unsafe { cache.fill_tail_mode::<b',', false, b'\r', false>(&input, tail_start, 0) };
        assert!(cache.certified_strict_crlf(&input, 0, input.len()));
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn disabled_vector_kernels_preserve_existing_output() {
        crate::search::test_support::without_avx2(|| {
            let input = b"\"value\",tail\npadding beyond the minimum structural probe";
            let mut spans = SpanStorage::with_capacity(2);
            assert!(spans.begin(input, Span::MAX_OFFSET));
            let mut output = RecordStorage::new();
            output.append_field(b"retained");
            assert_eq!(try_parse_borrowed_quoted_counting::<b',', false>(input, 0, &mut spans), None);
            assert_eq!(try_parse_default_plain_packed::<b','>(input, &mut output), None);
            assert_eq!(try_parse_default_plain_packed_ascii::<b','>(input, &mut output), None);
            assert_eq!(
                try_parse_default_quoted_record_structural_appending::<false>(input, &mut output, 100),
                None
            );
            assert_eq!(output.iter().collect::<Vec<_>>(), [b"retained"]);
            assert_eq!(spans.len(), 0);
        });
        if avx2_available() && popcnt_available() {
            let input = b"\"value\",tail\n";
            let mut spans = SpanStorage::with_capacity(2);
            assert!(spans.begin(input, Span::MAX_OFFSET));
            assert_eq!(
                try_parse_default_borrowed_quoted::<b','>(input, 0, &mut spans),
                Some((input.len(), true)),
            );
            assert_eq!(spans.resolved(input).get(0), Some(b"value".as_slice()));
            assert_eq!(spans.resolved(input).get(1), Some(b"tail".as_slice()));
        }
    }

    #[test]
    fn kernel_delimiter_validation_rejects_structural_aliases() {
        for delimiter in [b',', b'\t', b';', b'|', b':', u8::MAX] {
            assert_kernel_delimiter(delimiter);
        }
        for delimiter in [0, b'"', b'\n', b'\r'] {
            assert!(panic::catch_unwind(|| assert_kernel_delimiter(delimiter)).is_err());
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn unavailable_ascii_packed_parser_preserves_existing_fields_and_locations() {
        if default_plain_packed_available() {
            return;
        }
        let mut output = RecordStorage::new();
        output.append_field(b"retained");
        output.set_location(10..20, 7);
        let input = b"alpha,beta,gamma,delta,epsilon,zeta,eta,theta\n";
        assert_eq!(try_parse_default_plain_packed_ascii::<b','>(input, &mut output), None);
        assert_eq!(output.iter().collect::<Vec<_>>(), [b"retained"]);
        assert_eq!(output.byte_range(), 10..20);
        assert_eq!(output.index(), 7);
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn certified_parsers_only_mark_ascii_output() {
        if !default_plain_packed_available() {
            return;
        }

        let mut plain = RecordStorage::new();
        assert!(try_parse_default_plain_packed_ascii::<b','>(b"alpha,beta,gamma,delta,zeta\npadding", &mut plain,).is_some());
        assert_eq!(plain.text_validity(), crate::storage::TextValidity::Ascii);

        let mut non_ascii = RecordStorage::new();
        assert!(try_parse_default_plain_packed_ascii::<b','>(b"alpha,beta,gamma,delta,\xC3\xA9\npadding", &mut non_ascii,).is_some());
        assert_eq!(non_ascii.text_validity(), crate::storage::TextValidity::Unknown);

        let mut quoted = RecordStorage::new();
        assert!(
            try_parse_default_quoted_record_structural_ascii::<false>(
                b"alpha,beta,\"gamma\",delta,epsilon,zeta,eta,theta,iota,kappa\npadding",
                &mut quoted,
                64,
            )
            .is_some()
        );
        assert_eq!(quoted.text_validity(), crate::storage::TextValidity::Ascii);

        let mut plain_prefixed = RecordStorage::new();
        plain_prefixed.append_field("é".as_bytes());
        assert!(try_parse_default_plain_packed_ascii::<b','>(b"alpha,beta,gamma,delta,zeta\npadding", &mut plain_prefixed,).is_some());
        assert_eq!(plain_prefixed.text_validity(), crate::storage::TextValidity::Unknown);

        let mut quoted_prefixed = RecordStorage::new();
        quoted_prefixed.append_field("é".as_bytes());
        assert!(
            try_parse_default_quoted_record_structural_ascii::<false>(
                b"alpha,beta,\"gamma\",delta,epsilon,zeta,eta,theta,iota,kappa\npadding",
                &mut quoted_prefixed,
                64,
            )
            .is_some()
        );
        assert_eq!(quoted_prefixed.text_validity(), crate::storage::TextValidity::Unknown);
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "comprehensive multi-variant record parser test suite kept together"
    )]
    fn default_record_parsers_comprehensive() {
        fn check_scalar_fields<const CHECK_FIELD_LIMIT: bool>() {
            type QuotedCase<'a> = (&'a [u8], (usize, bool), &'a [&'a [u8]]);

            let records: &[(&[u8], &[&[u8]])] = &[
                (b"a,b,c\n", &[b"a", b"b", b"c"]),
                (b"\"a\",\"b\"\n", &[b"a", b"b"]),
                (b"\"a\"\"b\",c\n", &[b"a\"b", b"c"]),
                (b"\"a\"\r\n", &[b"a"]),
                (b"a,b\r\n", &[b"a", b"b"]),
                (b"\"a\",b\r\n", &[b"a", b"b"]),
            ];
            for &(input, expected) in records {
                let mut output = RecordStorage::new();
                assert_eq!(
                    try_parse_default_record::<CHECK_FIELD_LIMIT>(input, &mut output, 100, 10, 10),
                    Some(input.len())
                );
                assert_owned(&output, expected);
            }
            let quoted: &[QuotedCase<'_>] = &[
                (b"\"a\",\"b\"\n", (8, true), &[b"a", b"b"]),
                (b"\"a\"\"b\",c\n", (7, false), &[b"a\"b"]),
                (b"\"a\"\r\n", (5, true), &[b"a"]),
            ];
            for &(input, result, expected) in quoted {
                let mut output = RecordStorage::new();
                assert_eq!(
                    try_parse_default_quoted_prefix::<CHECK_FIELD_LIMIT>(input, &mut output, 100, 10, 10),
                    Some(result)
                );
                assert_owned(&output, expected);
            }
        }
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            assert_eq!(lower_bits(0), 0);
            assert_eq!(lower_bits(32), 0xFFFF_FFFF);
            assert_eq!(lower_bits(64), u64::MAX);
            assert_eq!(lower_bits(65), u64::MAX);
        }
        check_scalar_fields::<true>();
        check_scalar_fields::<false>();

        // try_parse_default_borrowed_record
        let mut spans = SpanStorage::with_capacity(10);
        let input = b"\"a\",\"b\"\"c\",d\n";
        assert!(spans.begin(input, input.len()));
        let borrowed_res = try_parse_default_borrowed_record(input, 0, &mut spans, 100, 10, 10);
        assert_eq!(
            borrowed_res,
            BorrowedQuoted::Parsed {
                consumed: 13,
                terminated: true
            }
        );
        assert_borrowed(&spans, input, &[b"a", b"b\"c", b"d"]);

        #[cfg(target_arch = "x86_64")]
        {
            type PackedCase<'a> = (&'a [u8], Option<&'a [&'a [u8]]>);

            let plain_input = b"field1,field2,field3,field4,field5,field6,field7\n";
            let mut plain_spans = SpanStorage::with_capacity(10);
            assert!(plain_spans.begin(plain_input, plain_input.len()));
            let result = try_parse_default_borrowed_plain::<b','>(plain_input, 0, &mut plain_spans);
            let available = avx2_available() && bmi1_available();
            assert_eq!(
                result,
                if available {
                    Ok(plain_input.len())
                } else {
                    Err(PlainDecline::Other)
                }
            );
            assert_borrowed(
                &plain_spans,
                plain_input,
                if available {
                    &[b"field1", b"field2", b"field3", b"field4", b"field5", b"field6", b"field7"]
                } else {
                    &[]
                },
            );
            assert_eq!(
                try_parse_default_borrowed_plain::<b','>(plain_input, 100, &mut plain_spans),
                Err(PlainDecline::Other)
            );

            // unaccepted input
            let mut short_spans = SpanStorage::with_capacity(10);
            assert!(short_spans.begin(b"a", 1));
            assert_eq!(
                try_parse_default_borrowed_plain::<b','>(plain_input, 0, &mut short_spans),
                Err(PlainDecline::Other)
            );

            // Only the AVX2 kernel sees the quote; the fallback declines first.
            let quote_plain = b"abc,\"def\",123456789012345678901234567890\n";
            let mut qspans = SpanStorage::with_capacity(10);
            assert!(qspans.begin(quote_plain, quote_plain.len()));
            let expected = if avx2_available() && bmi1_available() {
                PlainDecline::Quote
            } else {
                PlainDecline::Other
            };
            assert_eq!(try_parse_default_borrowed_plain::<b','>(quote_plain, 0, &mut qspans), Err(expected));

            // 4KB plain record without newline
            let huge = [b'a'; 4096];
            let mut huge_spans = SpanStorage::with_capacity(10);
            assert!(huge_spans.begin(&huge, huge.len()));
            assert_eq!(
                try_parse_default_borrowed_plain::<b','>(&huge, 0, &mut huge_spans),
                Err(PlainDecline::Other)
            );

            let packed: &[PackedCase<'_>] = &[
                (
                    plain_input,
                    Some(&[b"field1", b"field2", b"field3", b"field4", b"field5", b"field6", b"field7"]),
                ),
                (b"too,short", None),
                (b"\"quoted\",in,packed,mode,here,now,32bytes\n", None),
                (
                    b"field1,field2,field3,field4,field5,field6\r\n",
                    Some(&[b"field1", b"field2", b"field3", b"field4", b"field5", b"field6"]),
                ),
                (&huge, None),
            ];
            for &(input, expected) in packed {
                let expected = expected.filter(|_| default_plain_packed_available());
                let mut output = RecordStorage::new();
                assert_eq!(
                    try_parse_default_plain_packed::<b','>(input, &mut output),
                    expected.map(|_| input.len()),
                );
                assert_owned(&output, expected.unwrap_or_default());
            }
            for input in [
                b"\"a\",b,\"c\",d,\"e\",f,\"g\",h,\"i\",j,\"k\",l,\"m\",n,\"o\",p\n".as_slice(),
                b"short",
                b"\"unclosed,here,no,newline,at,all,keep,padding,12345678901234567890",
                b"\"escaped\"\"quote\",b,c,d,e,f,g,h,i,j,k,l,m,n,o,p,1234567890123456\n",
                b"\"a\",b,\"c\",d,\"e\",f,\"g\",h,\"i\",j,\"k\",l,\"m\",n,\"o\",p\r\n",
                &[b'a'; 64],
            ] {
                let mut padded = input.to_vec();
                padded.resize(input.len().max(64), b'x');
                let input = padded.as_slice();
                for limited in [false, true] {
                    let mut scalar = RecordStorage::new();
                    let consumed = if limited {
                        try_parse_default_record::<true>(input, &mut scalar, input.len(), 1, 100)
                    } else {
                        try_parse_default_record::<false>(input, &mut scalar, input.len(), 100, 100)
                    };
                    let expected = consumed.filter(|&len| avx2_available() && len <= 64);
                    let mut output = RecordStorage::new();
                    let result = if limited {
                        try_parse_default_quoted_record_structural::<true>(input, &mut output, 1)
                    } else {
                        try_parse_default_quoted_record_structural::<false>(input, &mut output, 100)
                    };
                    assert_eq!(result, expected.map(|len| (len, input.contains(&b'"'))), "{input:?}/{limited}");
                    if expected.is_some() {
                        let fields = scalar.iter().collect::<Vec<_>>();
                        assert_owned(&output, &fields);
                    } else {
                        assert_owned(&output, &[]);
                    }
                }
            }
            assert_eq!(lower_bits(64), u64::MAX);
        }

        // Limit failure paths
        let mut out = RecordStorage::new();
        assert!(try_parse_default_quoted_prefix::<true>(b"\"toolongfield\"\n", &mut out, 100, 2, 10).is_none());
        out.clear();
        assert!(try_parse_default_quoted_prefix::<true>(b"\"a\"\"b\"\n", &mut out, 100, 2, 10).is_none());
        out.clear();
        assert_eq!(
            try_parse_default_quoted_prefix::<true>(b"\"a\"\r\n", &mut out, 100, 10, 10),
            Some((5, true))
        );
        assert_owned(&out, &[b"a"]);
        out.clear();
        assert!(try_parse_default_quoted_prefix::<true>(b"\"a\"x", &mut out, 100, 10, 10).is_none());
        out.clear();
        assert_eq!(
            try_parse_default_quoted_prefix::<false>(b"\"a\"\r\n", &mut out, 100, 10, 10),
            Some((5, true))
        );
        assert_owned(&out, &[b"a"]);
        out.clear();
        assert!(try_parse_default_quoted_prefix::<false>(b"\"a\"x", &mut out, 100, 10, 10).is_none());
        out.clear();
        assert!(try_parse_default_quoted_prefix::<false>(b"\"a\",", &mut out, 100, 10, 0).is_none());
        out.clear();
        assert!(try_parse_default_quoted_prefix::<true>(b"\"a\",", &mut out, 100, 10, 0).is_none());
        out.clear();

        assert!(try_parse_default_record::<true>(b"toolong\n", &mut out, 100, 2, 10).is_none());
        out.clear();
        assert!(try_parse_default_record::<true>(b"\"toolong\"\n", &mut out, 100, 2, 10).is_none());
        out.clear();
        assert!(try_parse_default_record::<true>(b"\"a\"\"b\"\n", &mut out, 100, 2, 10).is_none());
        out.clear();
        assert!(try_parse_default_record::<true>(b"\"a\"x", &mut out, 100, 10, 10).is_none());
        out.clear();
        assert!(try_parse_default_record::<true>(b"a,b", &mut out, 100, 10, 1).is_none());
        out.clear();
        assert!(try_parse_default_record::<true>(b"\"a\",b", &mut out, 100, 10, 1).is_none());
        out.clear();
        assert!(try_parse_default_record::<false>(b"\"a\"x", &mut out, 100, 10, 10).is_none());
        out.clear();
        assert!(try_parse_default_record::<false>(b"a,b", &mut out, 100, 10, 1).is_none());
        out.clear();
        assert!(try_parse_default_record::<false>(b"\"a\",b", &mut out, 100, 10, 1).is_none());
        out.clear();

        // try_parse_default_borrowed_record edge cases
        let mut spans = SpanStorage::with_capacity(10);
        let input_eof = b"\"a\",b";
        assert!(spans.begin(input_eof, input_eof.len()));
        assert_eq!(
            try_parse_default_borrowed_record(input_eof, 0, &mut spans, 100, 10, 10),
            BorrowedQuoted::Parsed {
                consumed: 5,
                terminated: false
            }
        );
        assert_borrowed(&spans, input_eof, &[b"a", b"b"]);

        // storage doesn't accept input
        let mut short_storage = SpanStorage::with_capacity(10);
        assert!(short_storage.begin(b"a", 1));
        assert_eq!(
            try_parse_default_borrowed_record(b"longer", 0, &mut short_storage, 100, 10, 10),
            BorrowedQuoted::Unsupported
        );

        // field_start == scan.len() with scan_len < suffix.len() and scan_len == suffix.len()
        assert!(spans.begin(b"a,b", 3));
        assert_eq!(
            try_parse_default_borrowed_record(b"a,b", 2, &mut spans, 0, 10, 10),
            BorrowedQuoted::TooLong
        );
        assert!(spans.begin(b"a,", 2));
        assert_eq!(
            try_parse_default_borrowed_record(b"a,", 2, &mut spans, 10, 10, 10),
            BorrowedQuoted::Parsed {
                consumed: 0,
                terminated: false
            }
        );
        assert_borrowed(&spans, b"a,", &[b""]);

        // quoted field at EOF
        assert!(spans.begin(b"\"hello\"", 7));
        assert_eq!(
            try_parse_default_borrowed_record(b"\"hello\"", 0, &mut spans, 100, 10, 10),
            BorrowedQuoted::Parsed {
                consumed: 7,
                terminated: false
            }
        );
        assert_borrowed(&spans, b"\"hello\"", &[b"hello"]);

        let input_unterm = b"\"unclosed";
        assert!(spans.begin(input_unterm, input_unterm.len()));
        assert_eq!(
            try_parse_default_borrowed_record(input_unterm, 0, &mut spans, 100, 10, 10),
            BorrowedQuoted::Unsupported
        );
        assert_eq!(
            try_parse_default_borrowed_record(input_unterm, 0, &mut spans, 4, 10, 10),
            BorrowedQuoted::TooLong
        );

        let input_plain_eof = b"plain";
        assert!(spans.begin(input_plain_eof, input_plain_eof.len()));
        assert_eq!(
            try_parse_default_borrowed_record(input_plain_eof, 0, &mut spans, 100, 10, 10),
            BorrowedQuoted::Parsed {
                consumed: 5,
                terminated: false
            }
        );
        assert_borrowed(&spans, input_plain_eof, &[b"plain"]);
        assert_eq!(
            try_parse_default_borrowed_record(input_plain_eof, 0, &mut spans, 2, 10, 10),
            BorrowedQuoted::TooLong
        );

        let input_crlf = b"\"a\"\r\n";
        assert!(spans.begin(input_crlf, input_crlf.len()));
        assert_eq!(
            try_parse_default_borrowed_record(input_crlf, 0, &mut spans, 100, 10, 10),
            BorrowedQuoted::Parsed {
                consumed: 5,
                terminated: true
            }
        );
        assert_borrowed(&spans, input_crlf, &[b"a"]);

        let input_stray = b"\"a\"x";
        assert!(spans.begin(input_stray, input_stray.len()));
        assert_eq!(
            try_parse_default_borrowed_record(input_stray, 0, &mut spans, 100, 10, 10),
            BorrowedQuoted::Unsupported
        );

        // borrowed record quote followed by newline or crlf
        let input_q_nl = b"\"a\"\n";
        assert!(spans.begin(input_q_nl, input_q_nl.len()));
        assert_eq!(
            try_parse_default_borrowed_record(input_q_nl, 0, &mut spans, 100, 10, 10),
            BorrowedQuoted::Parsed {
                consumed: 4,
                terminated: true
            }
        );
        assert_borrowed(&spans, input_q_nl, &[b"a"]);

        let input_unquoted_crlf = b"plain\r\n";
        assert!(spans.begin(input_unquoted_crlf, input_unquoted_crlf.len()));
        assert_eq!(
            try_parse_default_borrowed_record(input_unquoted_crlf, 0, &mut spans, 100, 10, 10),
            BorrowedQuoted::Parsed {
                consumed: 7,
                terminated: true
            }
        );
        assert_borrowed(&spans, input_unquoted_crlf, &[b"plain"]);

        let input_stray_quote = b"a\"b\n";
        assert!(spans.begin(input_stray_quote, input_stray_quote.len()));
        assert_eq!(
            try_parse_default_borrowed_record(input_stray_quote, 0, &mut spans, 100, 10, 10),
            BorrowedQuoted::Unsupported
        );

        let mut out = RecordStorage::new();
        assert!(try_parse_default_quoted_prefix::<false>(b"", &mut out, 100, 10, 10).is_none());
        assert!(try_parse_default_quoted_prefix::<false>(b"\"unclosed", &mut out, 100, 10, 10).is_none());
        assert!(try_parse_default_quoted_prefix::<true>(b"", &mut out, 100, 10, 10).is_none());
        assert!(try_parse_default_quoted_prefix::<true>(b"\"unclosed", &mut out, 100, 10, 10).is_none());
        assert!(try_parse_default_record::<false>(b"", &mut out, 100, 10, 10).is_none());
        assert!(try_parse_default_record::<false>(b"\"unclosed", &mut out, 100, 10, 10).is_none());
        assert!(try_parse_default_record::<false>(b"unclosed", &mut out, 100, 10, 10).is_none());
        assert!(try_parse_default_record::<true>(b"", &mut out, 100, 10, 10).is_none());
        assert!(try_parse_default_record::<true>(b"\"unclosed", &mut out, 100, 10, 10).is_none());
        assert!(try_parse_default_record::<true>(b"unclosed", &mut out, 100, 10, 10).is_none());
        out.clear();
        assert_eq!(
            try_parse_default_quoted_prefix::<false>(b"a,b\n", &mut out, 100, 10, 10),
            Some((0, false))
        );
        assert_owned(&out, &[]);
        out.clear();
        assert_eq!(
            try_parse_default_quoted_prefix::<true>(b"a,b\n", &mut out, 100, 10, 10),
            Some((0, false))
        );
        assert_owned(&out, &[]);
        out.clear();
        assert_eq!(
            try_parse_default_quoted_prefix::<true>(b"\"escaped\"\"quote\"\n", &mut out, 100, 20, 10),
            Some((17, true))
        );
        assert_owned(&out, &[b"escaped\"quote"]);
        out.clear();
        assert_eq!(
            try_parse_default_quoted_prefix::<false>(b"\"escaped\"\"quote\"\n", &mut out, 100, 20, 10),
            Some((17, true))
        );
        assert_owned(&out, &[b"escaped\"quote"]);
        out.clear();
        assert!(try_parse_default_record::<false>(b"\"a\",\"b\"\n", &mut out, 100, 10, 1).is_none());
        out.clear();
        assert!(try_parse_default_record::<true>(b"\"a\",\"b\"\n", &mut out, 100, 10, 1).is_none());
        out.clear();
        assert_eq!(try_parse_default_record::<false>(b"\"a\"\r\n", &mut out, 100, 10, 10), Some(5));
        assert_owned(&out, &[b"a"]);
        out.clear();
        assert_eq!(try_parse_default_record::<true>(b"\"a\"\r\n", &mut out, 100, 10, 10), Some(5));
        assert_owned(&out, &[b"a"]);
        out.clear();
        assert!(try_parse_default_record::<false>(b"a\"quote,b\n", &mut out, 100, 10, 10).is_none());
        out.clear();
        assert!(try_parse_default_record::<true>(b"a\"quote,b\n", &mut out, 100, 10, 10).is_none());
        out.clear();
        assert!(try_parse_default_record::<false>(b"a,b\n", &mut out, 100, 10, 1).is_none());
        out.clear();
        assert!(try_parse_default_record::<true>(b"a,b\n", &mut out, 100, 10, 1).is_none());
        out.clear();

        let input_max_fields = b"a,b,c";
        assert!(spans.begin(input_max_fields, input_max_fields.len()));
        assert_eq!(
            try_parse_default_borrowed_record(input_max_fields, 0, &mut spans, 100, 10, 1),
            BorrowedQuoted::Unsupported
        );

        let input_field_limit = b"toolongfield,b";
        assert!(spans.begin(input_field_limit, input_field_limit.len()));
        assert_eq!(
            try_parse_default_borrowed_record(input_field_limit, 0, &mut spans, 100, 2, 10),
            BorrowedQuoted::Unsupported
        );
        let input_quoted_field_overflow = b"\"toolongfield\",b";
        assert!(spans.begin(input_quoted_field_overflow, input_quoted_field_overflow.len()));
        assert_eq!(
            try_parse_default_borrowed_record(input_quoted_field_overflow, 0, &mut spans, 100, 2, 10),
            BorrowedQuoted::Unsupported
        );

        let input_nl_limit = b"toolongfield\n";
        assert!(spans.begin(input_nl_limit, input_nl_limit.len()));
        assert_eq!(
            try_parse_default_borrowed_record(input_nl_limit, 0, &mut spans, 100, 2, 10),
            BorrowedQuoted::Unsupported
        );

        assert_eq!(
            try_parse_default_borrowed_record(b"a", 5, &mut spans, 10, 10, 10),
            BorrowedQuoted::Unsupported
        );

        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            let mut qout = RecordStorage::new();
            let mut padded_unquoted = b"toolongfield,b\n".to_vec();
            padded_unquoted.resize(64, b' ');
            assert!(try_parse_default_quoted_record_structural::<true>(&padded_unquoted, &mut qout, 2).is_none());

            let mut padded_simple_q = b"\"toolongfield\",b\n".to_vec();
            padded_simple_q.resize(64, b' ');
            assert!(try_parse_default_quoted_record_structural::<true>(&padded_simple_q, &mut qout, 2).is_none());

            let mut padded_odd_q = b"\"a\"c\"\",b\n".to_vec();
            padded_odd_q.resize(64, b' ');
            assert!(try_parse_default_quoted_record_structural::<false>(&padded_odd_q, &mut qout, 100).is_none());

            let mut empty_bytes = Vec::new();
            // SAFETY: the empty range needs no spare capacity.
            assert!(!unsafe { append_masked_quoted_field(b"a", &mut empty_bytes, 0, 0, 0, 10, false) });
        }
    }

    #[track_caller]
    fn assert_owned(storage: &RecordStorage, expected: &[&[u8]]) {
        let fields: Vec<&[u8]> = storage.iter().collect();
        assert_eq!(fields, expected);
        assert_eq!(
            storage.ends(),
            &expected
                .iter()
                .scan(0, |end, field| {
                    *end += field.len();
                    Some(*end)
                })
                .collect::<Vec<_>>()
        );
    }

    fn assert_borrowed(storage: &SpanStorage, input: &[u8], expected: &[&[u8]]) {
        let resolved = storage.resolved(input);
        let fields: Vec<&[u8]> = resolved.fields().collect();
        assert_eq!(fields, expected);
    }

    #[test]
    fn quoted_prefix_rejects_a_bare_cr_after_a_quote() {
        fn check<const CHECK_FIELD_LIMIT: bool>() {
            for input in [b"\"a\"\rX".as_slice(), b"\"a\"\r"] {
                let mut out = RecordStorage::new();
                assert_eq!(
                    try_parse_default_quoted_prefix::<CHECK_FIELD_LIMIT>(input, &mut out, 100, 10, 10),
                    None,
                    "input {}",
                    input.escape_ascii()
                );
            }
        }

        check::<true>();
        check::<false>();
    }

    #[test]
    fn scalar_parsers_honor_exact_record_field_and_count_boundaries() {
        let mut out = RecordStorage::new();

        assert_eq!(
            try_parse_default_quoted_prefix::<true>(b"\"a\"\n", &mut out, 4, 1, 1),
            Some((4, true))
        );
        assert_owned(&out, &[b"a"]);
        out.clear();
        assert_eq!(try_parse_default_quoted_prefix::<true>(b"\"a\"\n", &mut out, 3, 1, 1), None);
        out.clear();
        assert_eq!(
            try_parse_default_quoted_prefix::<false>(b"\"a\"\n", &mut out, 4, 0, 1),
            Some((4, true))
        );
        assert_owned(&out, &[b"a"]);
        out.clear();

        let escaped = b"\"ab\"\"cd\"\"ef\"\n";
        assert_eq!(
            try_parse_default_quoted_prefix::<true>(escaped, &mut out, escaped.len(), 10, 1),
            Some((escaped.len(), true))
        );
        assert_owned(&out, &[b"ab\"cd\"ef"]);
        out.clear();
        assert_eq!(
            try_parse_default_quoted_prefix::<true>(escaped, &mut out, escaped.len(), 9, 1),
            None
        );
        out.clear();

        assert_eq!(
            try_parse_default_quoted_prefix::<true>(b"\"a\",\"b\"\n", &mut out, 8, 1, 2),
            Some((8, true))
        );
        assert_owned(&out, &[b"a", b"b"]);
        out.clear();
        assert_eq!(try_parse_default_quoted_prefix::<true>(b"\"a\",\"b\"\n", &mut out, 8, 1, 1), None);
        out.clear();
        assert_eq!(
            try_parse_default_quoted_prefix::<true>(b"\"a\",plain\n", &mut out, 10, 1, 1),
            Some((4, false))
        );
        assert_owned(&out, &[b"a"]);
        out.clear();

        let complete = b"a,\"b\"\"c\",d\r\n";
        assert_eq!(
            try_parse_default_record::<true>(complete, &mut out, complete.len(), 4, 3),
            Some(complete.len())
        );
        assert_owned(&out, &[b"a", b"b\"c", b"d"]);
        out.clear();
        assert_eq!(try_parse_default_record::<true>(complete, &mut out, complete.len() - 1, 4, 3), None);
        out.clear();
        assert_eq!(try_parse_default_record::<true>(complete, &mut out, complete.len(), 3, 3), None);
        out.clear();
        assert_eq!(try_parse_default_record::<false>(b"abcd,\"ef\"\n", &mut out, 10, 0, 2), Some(10));
        assert_owned(&out, &[b"abcd", b"ef"]);
        out.clear();
        assert_eq!(try_parse_default_record::<true>(b"a,b\n", &mut out, 4, 1, 1), None);
        assert_owned(&out, &[b"a"]);
        out.clear();

        assert_eq!(try_parse_default_record::<true>(b"abc\n", &mut out, 4, 3, 1), Some(4));
        assert_owned(&out, &[b"abc"]);
        out.clear();

        assert_eq!(try_parse_default_record::<true>(b"\"a\"\rX", &mut out, 5, 3, 1), None);
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "comprehensive borrowed record parser and rollback test kept together"
    )]
    fn borrowed_record_reports_exact_spans_sources_and_rolls_back_failures() {
        let input = b"XX\"a\",\"b\"\"c\",d\r\nTAIL";
        let mut storage = SpanStorage::with_capacity(8);
        assert!(storage.begin(input, input.len()));
        assert_eq!(
            try_parse_default_borrowed_record(input, 2, &mut storage, 14, 6, 3),
            BorrowedQuoted::Parsed {
                consumed: 14,
                terminated: true
            }
        );
        assert_borrowed(&storage, input, &[b"a", b"b\"c", b"d"]);
        let spans: Vec<(Source, Range<usize>, bool)> = storage.iter().map(|span| (span.source(), span.range(), span.is_quoted())).collect();
        assert_eq!(
            spans,
            vec![
                (Source::Input, 3..4, true),
                (Source::Scratch, 0..3, true),
                (Source::Input, 13..14, false),
            ]
        );

        assert!(storage.begin(input, input.len()));
        assert_eq!(
            try_parse_default_borrowed_record(input, 2, &mut storage, 13, 6, 3),
            BorrowedQuoted::TooLong
        );
        assert_eq!(storage.len(), 0);
        assert_eq!(storage.scratch_len(), 0);

        let exact = b"\"a\"";
        assert!(storage.begin(exact, exact.len()));
        assert_eq!(
            try_parse_default_borrowed_record(exact, 0, &mut storage, 3, 3, 1),
            BorrowedQuoted::Parsed {
                consumed: 3,
                terminated: false
            }
        );
        assert_borrowed(&storage, exact, &[b"a"]);
        assert_eq!(storage.iter().next().map(Span::range), Some(1..2));
        assert!(storage.begin(exact, exact.len()));
        assert_eq!(
            try_parse_default_borrowed_record(exact, 0, &mut storage, 3, 2, 1),
            BorrowedQuoted::Unsupported
        );

        let end = b"a,";
        assert!(storage.begin(end, end.len()));
        assert_eq!(
            try_parse_default_borrowed_record(end, end.len(), &mut storage, 1, 0, 1),
            BorrowedQuoted::Parsed {
                consumed: 0,
                terminated: false
            }
        );
        assert_borrowed(&storage, end, &[b""]);
        assert_eq!(storage.iter().next().map(Span::range), Some(2..2));

        let malformed = b"p\"a\"x";
        assert!(storage.begin(malformed, malformed.len()));
        {
            let (spans, scratch) = storage.parts_mut();
            spans.push(Span::from_valid_range(Source::Input, 0..1, false));
            scratch.extend_from_slice(b"seed");
        }
        assert_eq!(
            try_parse_default_borrowed_record(malformed, 1, &mut storage, 4, 4, 2),
            BorrowedQuoted::Unsupported
        );
        assert_eq!(storage.len(), 1);
        assert_eq!(storage.scratch_len(), 4);
        assert_borrowed(&storage, malformed, &[b"p"]);

        let unquoted = b"prea,b\r\npost";
        assert!(storage.begin(unquoted, unquoted.len()));
        assert_eq!(
            try_parse_default_borrowed_record(unquoted, 3, &mut storage, 5, 1, 2),
            BorrowedQuoted::Parsed {
                consumed: 5,
                terminated: true
            }
        );
        assert_borrowed(&storage, unquoted, &[b"a", b"b"]);
        let ranges: Vec<_> = storage.iter().map(Span::range).collect();
        assert_eq!(ranges, vec![3..4, 5..6]);

        let trailing_empty = b"xxa,";
        assert!(storage.begin(trailing_empty, trailing_empty.len()));
        assert_eq!(
            try_parse_default_borrowed_record(trailing_empty, 2, &mut storage, 2, 1, 2),
            BorrowedQuoted::Parsed {
                consumed: 2,
                terminated: false
            }
        );
        assert_borrowed(&storage, trailing_empty, &[b"a", b""]);
        let trailing_spans: Vec<_> = storage.iter().map(|span| (span.range(), span.is_quoted())).collect();
        assert_eq!(trailing_spans, vec![(2..3, false), (4..4, false)]);

        let truncated_quote = b"xx\"a\"x";
        assert!(storage.begin(truncated_quote, truncated_quote.len()));
        assert_eq!(
            try_parse_default_borrowed_record(truncated_quote, 2, &mut storage, 3, 3, 1),
            BorrowedQuoted::Unsupported
        );
        assert_eq!(storage.len(), 0);

        let final_plain = b"xxa,bc";
        assert!(storage.begin(final_plain, final_plain.len()));
        assert_eq!(
            try_parse_default_borrowed_record(final_plain, 2, &mut storage, 4, 2, 2),
            BorrowedQuoted::Parsed {
                consumed: 4,
                terminated: false
            }
        );
        assert_borrowed(&storage, final_plain, &[b"a", b"bc"]);
        let final_spans: Vec<_> = storage.iter().map(|span| (span.range(), span.is_quoted())).collect();
        assert_eq!(final_spans, vec![(2..3, false), (4..6, false)]);

        let multiple_plain = b"xxa,bc,d\n";
        assert!(storage.begin(multiple_plain, multiple_plain.len()));
        assert_eq!(
            try_parse_default_borrowed_record(multiple_plain, 2, &mut storage, 7, 2, 3),
            BorrowedQuoted::Parsed {
                consumed: 7,
                terminated: true
            }
        );
        assert_borrowed(&storage, multiple_plain, &[b"a", b"bc", b"d"]);
        assert!(storage.iter().all(|span| !span.is_quoted()));

        let empty_line = b"xx\n";
        assert!(storage.begin(empty_line, empty_line.len()));
        assert_eq!(
            try_parse_default_borrowed_record(empty_line, 2, &mut storage, 1, 0, 1),
            BorrowedQuoted::Parsed {
                consumed: 1,
                terminated: true
            }
        );
        assert_borrowed(&storage, empty_line, &[b""]);
        assert_eq!(storage.iter().next().map(Span::range), Some(2..2));
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[test]
    fn bit_helpers_match_simple_reference_implementations() {
        for bit in 0..=70 {
            let expected = if bit >= 64 {
                u64::MAX
            } else if bit == 0 {
                0
            } else {
                u64::MAX >> (64 - bit)
            };
            assert_eq!(lower_bits(bit), expected, "bit={bit}");
        }

        #[cfg(target_arch = "x86_64")]
        {
            assert_eq!(bits_before_first(0), u64::from(u32::MAX));
            for bit in 0..32 {
                assert_eq!(bits_before_first(1_u32 << bit), lower_bits(bit));
            }
        }

        let mut masks = vec![0, 1, 1 << 31, 1 << 32, 1 << 63, u64::MAX, 0xAAAA_AAAA_5555_5555];
        let mut state = 0xC0DE_CAFE_F00D_BAAD_u64;
        for _ in 0..256 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            masks.push(state);
        }
        for quotes in masks {
            let mut inside = false;
            let mut expected = 0;
            for bit in 0..64 {
                if quotes & (1_u64 << bit) != 0 {
                    inside = !inside;
                }
                if inside {
                    expected |= 1_u64 << bit;
                }
            }
            assert_eq!(quote_parity(quotes), expected, "quotes={quotes:#018x}");
        }
    }

    #[test]
    fn small_materialization_helpers_preserve_all_bytes_and_exact_field_limit() {
        let mut bytes = b"prefix".to_vec();
        for len in 0..=8_u8 {
            let segment: Vec<u8> = (0..len).map(|index| b'a' + index).collect();
            let old_len = bytes.len();
            append_segment(&mut bytes, &segment);
            assert_eq!(&bytes[old_len..], segment);
        }
    }

    #[test]
    fn quoted_field_budget_is_exact_and_disabled_when_unchecked() {
        let mut remaining = 4;
        assert!(consume_field_raw_bytes(&mut remaining, 2, true).is_continue());
        assert_eq!(remaining, 2);
        assert!(consume_field_raw_bytes(&mut remaining, 2, true).is_continue());
        assert_eq!(remaining, 0);
        assert!(consume_field_raw_bytes(&mut remaining, 1, true).is_break());
        assert_eq!(remaining, 0);

        let mut unchecked = usize::MAX;
        assert!(consume_field_raw_bytes(&mut unchecked, usize::MAX, false).is_continue());
        assert_eq!(unchecked, usize::MAX);

        let mut exhausted = 0;
        assert!(consume_field_raw_bytes(&mut exhausted, 1, true).is_break());
        assert_eq!(exhausted, 0);
    }

    #[test]
    fn escaped_pair_limits_are_observed_at_each_scalar_call_site() {
        let quoted = b"\"ab\"\"\"\n";
        let mut output = RecordStorage::new();
        assert_eq!(
            try_parse_default_quoted_prefix::<true>(quoted, &mut output, quoted.len(), 4, 1),
            Some((quoted.len(), true))
        );
        assert_owned(&output, &[b"ab\""]);
        output.clear();
        assert_eq!(
            try_parse_default_quoted_prefix::<true>(quoted, &mut output, quoted.len(), 3, 1),
            None
        );

        let interior = b"a,\"ab\"\"\"\n";
        output.clear();
        assert_eq!(
            try_parse_default_record::<true>(interior, &mut output, interior.len(), 4, 2),
            Some(interior.len())
        );
        assert_owned(&output, &[b"a", b"ab\""]);
        output.clear();
        assert_eq!(try_parse_default_record::<true>(interior, &mut output, interior.len(), 3, 2), None);
    }

    #[test]
    fn borrowed_record_counts_quoted_fields_and_offsets_suffix_spans() {
        let mut storage = SpanStorage::with_capacity(4);

        let exact_count = b"\"a\",b";
        assert!(storage.begin(exact_count, exact_count.len()));
        assert_eq!(
            try_parse_default_borrowed_record(exact_count, 0, &mut storage, 5, 3, 2),
            BorrowedQuoted::Parsed {
                consumed: 5,
                terminated: false
            }
        );
        assert_borrowed(&storage, exact_count, &[b"a", b"b"]);

        let over_count = b"\"a\",\"b\",c";
        assert!(storage.begin(over_count, over_count.len()));
        assert_eq!(
            try_parse_default_borrowed_record(over_count, 0, &mut storage, 9, 3, 2),
            BorrowedQuoted::Unsupported
        );
        assert_eq!(storage.len(), 0);
        assert_eq!(storage.scratch_len(), 0);

        let offset_suffix = b"xxx\"a\",bc";
        assert!(storage.begin(offset_suffix, offset_suffix.len()));
        assert_eq!(
            try_parse_default_borrowed_record(offset_suffix, 3, &mut storage, 6, 3, 2),
            BorrowedQuoted::Parsed {
                consumed: 6,
                terminated: false
            }
        );
        assert_borrowed(&storage, offset_suffix, &[b"a", b"bc"]);
        let ranges: Vec<_> = storage.iter().map(Span::range).collect();
        assert_eq!(ranges, vec![4..5, 7..9]);
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    fn padded_plain_record(newline: usize, crlf: bool, delimiter: u8) -> Vec<u8> {
        let blocks = (newline + 32) / 32;
        let mut input = vec![b'a'; blocks * 32];
        if delimiter != b',' && newline > 5 {
            input[5] = b',';
        }
        for separator in [1, 15, 31, 32, 47, 63, 64, 79] {
            if separator < newline {
                input[separator] = delimiter;
            }
        }
        if crlf && newline > 0 {
            input[newline - 1] = b'\r';
        }
        input[newline] = b'\n';
        input
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    fn check_plain_layout<const DELIMITER: u8>() {
        for newline in 0..=96 {
            for crlf in [false, true] {
                let suffix = padded_plain_record(newline, crlf, DELIMITER);
                let mut input = b"xyz".to_vec();
                input.extend_from_slice(&suffix);
                let mut storage = SpanStorage::with_capacity(16);
                assert!(storage.begin(&input, input.len()));
                assert_eq!(
                    try_parse_default_borrowed_plain::<DELIMITER>(&input, 3, &mut storage),
                    Ok(newline + 1),
                    "delimiter={DELIMITER} newline={newline} crlf={crlf}"
                );

                let record_end = if crlf && newline > 0 { newline - 1 } else { newline };
                let expected: Vec<&[u8]> = suffix[..record_end].split(|&byte| byte == DELIMITER).collect();
                assert_borrowed(&storage, &input, &expected);
                let mut field_start = 3;
                for (span, field) in storage.iter().zip(&expected) {
                    assert_eq!(span.source(), Source::Input);
                    assert_eq!(span.range(), field_start..field_start + field.len());
                    assert!(!span.is_quoted());
                    field_start += field.len() + 1;
                }

                let tail = &input[..newline + 4];
                let mut tail_storage = SpanStorage::with_capacity(16);
                assert!(tail_storage.begin(tail, tail.len()));
                assert_eq!(
                    try_parse_default_borrowed_plain::<DELIMITER>(tail, 3, &mut tail_storage),
                    Ok(newline + 1),
                    "tail delimiter={DELIMITER} newline={newline} crlf={crlf}"
                );
                assert_borrowed(&tail_storage, tail, &expected);
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn borrowed_plain_simd_matches_delimiter_layout_at_every_block_boundary() {
        let boundary = vec![b'a'; 32];
        let mut boundary_storage = SpanStorage::with_capacity(1);
        assert!(boundary_storage.begin(&boundary, boundary.len()));
        boundary_storage
            .spans_mut()
            .push(Span::from_valid_range(Source::Input, 0..1, false));
        assert_eq!(
            try_parse_default_borrowed_plain::<b','>(&boundary, boundary.len(), &mut boundary_storage),
            Err(PlainDecline::Other)
        );
        assert_eq!(boundary_storage.len(), 1);

        if !avx2_available() {
            return;
        }
        check_plain_layout::<b','>();
        check_plain_layout::<b'\t'>();

        let short_quoted = b"ab,c\"d\n";
        let short_unterminated = b"ab,cd";
        for (input, decline) in [
            (&short_quoted[..], PlainDecline::Quote),
            (&short_unterminated[..], PlainDecline::Other),
        ] {
            let mut storage = SpanStorage::with_capacity(4);
            assert!(storage.begin(input, input.len()));
            assert_eq!(try_parse_default_borrowed_plain::<b','>(input, 0, &mut storage), Err(decline));
            assert_eq!(storage.len(), 0);
        }

        let mut quoted = vec![b'a'; 64];
        quoted[5] = b'"';
        quoted[20] = b'\n';
        let mut storage = SpanStorage::with_capacity(4);
        assert!(storage.begin(&quoted, quoted.len()));
        storage.spans_mut().push(Span::from_valid_range(Source::Input, 0..1, false));
        assert_eq!(
            try_parse_default_borrowed_plain::<b','>(&quoted, 0, &mut storage),
            Err(PlainDecline::Quote)
        );
        assert_eq!(storage.len(), 1);

        let no_newline = vec![b'a'; MAX_BATCHED_RECORD];
        assert!(storage.begin(&no_newline, no_newline.len()));
        assert_eq!(
            try_parse_default_borrowed_plain::<b','>(&no_newline, 0, &mut storage),
            Err(PlainDecline::Other)
        );
        assert_eq!(storage.len(), 0);

        let mut beyond_limit = vec![b'a'; MAX_BATCHED_RECORD + 32];
        beyond_limit[MAX_BATCHED_RECORD] = b'\n';
        assert!(storage.begin(&beyond_limit, beyond_limit.len()));
        assert_eq!(
            try_parse_default_borrowed_plain::<b','>(&beyond_limit, 0, &mut storage),
            Err(PlainDecline::Other)
        );
        assert_eq!(storage.len(), 0);
    }

    /// Each field's bytes and whether it was quoted.
    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    type ReferenceFields = Vec<(Vec<u8>, bool)>;

    /// A strict RFC 4180 record reader that shares no code with the kernels.
    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    fn reference_record(input: &[u8], start: usize, delimiter: u8) -> Option<(usize, ReferenceFields)> {
        let mut fields = Vec::new();
        let mut at = start;
        loop {
            let mut field = Vec::new();
            if *input.get(at)? == b'"' {
                at += 1;
                loop {
                    let byte = *input.get(at)?;
                    at += 1;
                    if byte != b'"' {
                        field.push(byte);
                    } else if input.get(at) == Some(&b'"') {
                        field.push(b'"');
                        at += 1;
                    } else {
                        break;
                    }
                }
                fields.push((field, true));
                match *input.get(at)? {
                    b'\n' => return Some((at + 1 - start, fields)),
                    b'\r' if input.get(at + 1) == Some(&b'\n') => {
                        return Some((at + 2 - start, fields));
                    }
                    byte if byte == delimiter => at += 1,
                    _ => return None,
                }
            } else {
                loop {
                    let byte = *input.get(at)?;
                    if byte == delimiter || byte == b'\n' {
                        break;
                    }
                    if byte == b'"' {
                        return None;
                    }
                    field.push(byte);
                    at += 1;
                }
                if input[at] == b'\n' {
                    if field.last() == Some(&b'\r') {
                        field.pop();
                    }
                    fields.push((field, false));
                    return Some((at + 1 - start, fields));
                }
                fields.push((field, false));
                at += 1;
            }
        }
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    fn generated_quoted_input<const DELIMITER: u8>(state: &mut u64) -> (Vec<u8>, usize) {
        let mut below = |limit: usize| {
            *state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (*state >> 33) as usize % limit
        };
        let mut input = vec![b'p'; below(70)];
        let record_start = input.len();
        let fields = 1 + below(8);
        for index in 0..fields {
            if index > 0 {
                input.push(DELIMITER);
            }
            match below(9) {
                0..=3 => {
                    for _ in 0..below(40) {
                        input.push(b"ab 1\r"[below(5)]);
                    }
                }
                4..=7 => {
                    input.push(b'"');
                    for _ in 0..below(120) {
                        let byte = [b'a', b' ', b',', b'\n', b'\r', b'"', DELIMITER][below(7)];
                        input.push(byte);
                        if byte == b'"' {
                            input.push(b'"');
                        }
                    }
                    input.push(b'"');
                }
                _ => {
                    let corrupt: [&[u8]; 6] = [b"a\"b", b"\"a\"b", b" \"a\"", b"\"a", b"\"a\"\r", b"\""];
                    input.extend_from_slice(corrupt[below(corrupt.len())]);
                }
            }
        }
        if below(2) == 0 {
            input.push(b'\r');
        }
        input.push(b'\n');
        for _ in 0..below(80) {
            input.push([b'q', DELIMITER, b'\n', b'"'][below(4)]);
        }
        if below(8) == 0 {
            input.truncate(record_start + below(input.len() - record_start + 1));
        }
        (input, record_start)
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    fn check_borrowed_quoted_kernel<const DELIMITER: u8>(seed: u64) -> usize {
        let mut state = seed;
        let mut accepted = 0;
        for case in 0..if cfg!(miri) { 256 } else { 20_000 } {
            let (input, record_start) = generated_quoted_input::<DELIMITER>(&mut state);
            let mut storage = SpanStorage::with_capacity(2);
            assert!(storage.begin(&input, input.len()));
            storage.spans_mut().push(Span::from_valid_range(Source::Input, 0..0, false));
            storage.scratch_extend_from_slice(b"kept");
            let expected = reference_record(&input, record_start, DELIMITER);
            let result = try_parse_borrowed_quoted_counting::<DELIMITER, true>(&input, record_start, &mut storage);
            let Some((consumed, quoted, lines)) = result else {
                assert_eq!(storage.len(), 1, "case {case}: {}", input.escape_ascii());
                assert_eq!(storage.scratch_len(), 4, "case {case}: {}", input.escape_ascii());
                let record = &input[record_start..];
                let fits = expected
                    .as_ref()
                    .is_some_and(|(consumed, _)| *consumed < MAX_BATCHED_RECORD && !record[..*consumed].contains(&b'\r'));
                assert!(!fits, "a clean record was declined in case {case}: {}", input.escape_ascii());
                continue;
            };
            accepted += 1;
            assert_eq!(
                Some(consumed),
                expected.as_ref().map(|(consumed, _)| *consumed),
                "case {case}: {}",
                input.escape_ascii()
            );
            assert_eq!(
                quoted,
                input[record_start..record_start + consumed].contains(&b'"'),
                "case {case}: {}",
                input.escape_ascii()
            );
            assert_eq!(
                lines,
                input[record_start..record_start + consumed]
                    .iter()
                    .map(|&byte| u64::from(byte == b'\n'))
                    .sum::<u64>(),
                "case {case}: {}",
                input.escape_ascii()
            );
            let fields: ReferenceFields = storage
                .resolved(&input)
                .fields()
                .zip(storage.iter())
                .skip(1)
                .map(|(field, span)| (field.to_vec(), span.is_quoted()))
                .collect();
            assert_eq!(
                Some(&fields),
                expected.as_ref().map(|(_, fields)| fields),
                "case {case}: {}",
                input.escape_ascii()
            );
        }
        accepted
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    #[test]
    fn borrowed_quoted_simd_matches_a_reference_parser() {
        let unsupported = b"\"a\"\n".repeat(20);
        let mut storage = SpanStorage::with_capacity(1);
        assert!(storage.begin(&unsupported, unsupported.len()));
        assert_eq!(try_parse_default_borrowed_quoted::<b','>(&unsupported, 1, &mut storage), None);
        #[cfg(target_arch = "x86_64")]
        if !(avx2_available() && popcnt_available()) {
            return;
        }

        for (index, accepted) in [
            check_borrowed_quoted_kernel::<b','>(0x51_7C_C1_B7_27_22_0A_95),
            check_borrowed_quoted_kernel::<b'\t'>(0x2F_93_4D_E1_68_0B_C5_17),
            check_borrowed_quoted_kernel::<b';'>(0x9E_37_79_B9_7F_4A_7C_15),
            check_borrowed_quoted_kernel::<b'|'>(0xC2_B2_AE_3D_27_D4_EB_4F),
        ]
        .into_iter()
        .enumerate()
        {
            let minimum = if cfg!(miri) { 64 } else { 5_000 };
            assert!(accepted > minimum, "delimiter {index} accepted only {accepted}");
        }

        let mut long = b"\"".to_vec();
        long.resize(MAX_BATCHED_RECORD + 10, b'a');
        long.extend_from_slice(b"\"\n");
        assert!(storage.begin(&long, long.len()));
        assert_eq!(try_parse_default_borrowed_quoted::<b','>(&long, 0, &mut storage), None);
    }

    #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
    #[test]
    fn borrowed_plain_neon_matches_at_block_boundaries() {
        check_plain_layout::<b','>();
        check_plain_layout::<b'\t'>();
        check_plain_layout::<b';'>();
        check_plain_layout::<b'|'>();
    }

    #[cfg(target_arch = "x86_64")]
    fn check_packed_layout<const DELIMITER: u8>() {
        for newline in 0..=96 {
            for crlf in [false, true] {
                let mut input = padded_plain_record(newline, crlf, DELIMITER);
                input.truncate(newline + 1);
                let mut scalar = RecordStorage::new();
                let expected = try_parse_record::<DELIMITER, false>(&input, &mut scalar, input.len(), 0, usize::MAX);
                assert_eq!(expected, Some(newline + 1));
                let mut packed = RecordStorage::new();
                let mut ascii = RecordStorage::new();
                assert_eq!(
                    try_parse_default_plain_packed::<DELIMITER>(&input, &mut packed),
                    expected,
                    "delimiter={DELIMITER} newline={newline} crlf={crlf}"
                );
                assert_eq!(
                    try_parse_default_plain_packed_ascii::<DELIMITER>(&input, &mut ascii),
                    expected,
                    "delimiter={DELIMITER} newline={newline} crlf={crlf}"
                );
                for output in [&packed, &ascii] {
                    assert_eq!(
                        output.bytes(),
                        scalar.bytes(),
                        "delimiter={DELIMITER} newline={newline} crlf={crlf}"
                    );
                    assert_eq!(output.ends(), scalar.ends(), "delimiter={DELIMITER} newline={newline} crlf={crlf}");
                }
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn packed_plain_strips_a_cr_that_ends_the_previous_block() {
        if !default_plain_packed_available() {
            return;
        }
        for newline in [32, 64, 96] {
            let input = padded_plain_record(newline, true, b',');
            let mut scalar = RecordStorage::new();
            let expected = try_parse_default_record::<false>(&input, &mut scalar, input.len(), 0, usize::MAX);
            assert_eq!(expected, Some(newline + 1));
            assert_ne!(scalar.bytes().last(), Some(&b'\r'));

            let mut packed = RecordStorage::new();
            let mut ascii = RecordStorage::new();
            assert_eq!(
                try_parse_default_plain_packed::<b','>(&input, &mut packed),
                expected,
                "newline={newline}"
            );
            assert_eq!(
                try_parse_default_plain_packed_ascii::<b','>(&input, &mut ascii),
                expected,
                "newline={newline}"
            );
            for output in [&packed, &ascii] {
                assert_eq!(output.bytes(), scalar.bytes(), "newline={newline}");
                assert_eq!(output.ends(), scalar.ends(), "newline={newline}");
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn packed_plain_simd_matches_the_scalar_parser_and_clears_failures() {
        for (avx2, bmi2, expected) in [
            (false, false, false),
            (false, true, false),
            (true, false, false),
            (true, true, true),
        ] {
            assert_eq!(packed_features_available(avx2, bmi2), expected);
        }
        assert_eq!(default_plain_packed_available(), avx2_available() && bmi2_available());
        if !default_plain_packed_available() {
            return;
        }
        check_packed_layout::<b','>();
        check_packed_layout::<b'\t'>();
        check_packed_layout::<b';'>();

        let mut output = RecordStorage::new();
        output.append_field(b"seed");
        let mut quoted = vec![b'a'; 32];
        quoted[3] = b'"';
        quoted[20] = b'\n';
        assert_eq!(try_parse_default_plain_packed::<b','>(&quoted, &mut output), None);
        assert_owned(&output, &[]);

        output.append_field(b"seed");
        assert_eq!(
            try_parse_default_plain_packed::<b','>(&vec![b'a'; MAX_BATCHED_RECORD], &mut output),
            None
        );
        assert_owned(&output, &[]);

        let mut beyond_limit = vec![b'a'; MAX_BATCHED_RECORD + 32];
        beyond_limit[MAX_BATCHED_RECORD] = b'\n';
        output.append_field(b"seed");
        assert_eq!(try_parse_default_plain_packed::<b','>(&beyond_limit, &mut output), None);
        assert_owned(&output, &[]);

        let second_block = padded_plain_record(40, false, b',');
        assert_eq!(try_parse_default_plain_packed::<b','>(&second_block, &mut output), Some(41));
        let mut scalar = RecordStorage::new();
        assert_eq!(
            try_parse_default_record::<false>(&second_block, &mut scalar, second_block.len(), 0, usize::MAX),
            Some(41)
        );
        assert_eq!(output.bytes(), scalar.bytes());
        assert_eq!(output.ends(), scalar.ends());

        let mut interior_cr = vec![b'a'; 64];
        interior_cr[31] = b'\r';
        interior_cr[40] = b'\n';
        let mut packed_output = RecordStorage::new();
        let mut scalar_output = RecordStorage::new();
        assert_eq!(try_parse_default_plain_packed::<b','>(&interior_cr, &mut packed_output), Some(41));
        assert_eq!(
            try_parse_default_record::<false>(&interior_cr, &mut scalar_output, interior_cr.len(), 0, usize::MAX),
            Some(41)
        );
        assert_eq!(packed_output.bytes(), scalar_output.bytes());
        assert_eq!(packed_output.ends(), scalar_output.ends());
        assert_eq!(packed_output.bytes().get(31), Some(&b'\r'));

        let packed = [
            u64::from_ne_bytes(*b"ignored!"),
            u64::from_ne_bytes(*b"abxxxxxx"),
            u64::from_ne_bytes(*b"ignored!"),
            u64::from_ne_bytes(*b"cdxxxxxx"),
        ];
        let removed = u32::from_le_bytes([0xff, 0xfc, 0xff, 0xfc]);
        let mut bytes = b"z".to_vec();
        let mut ends = EndOffsets::new();
        ends.push(1);
        append_packed_plain(&mut bytes, &mut ends, packed, removed, (1 << 2) | (1 << 4), true);
        assert_eq!(bytes, b"zabcd");
        assert_eq!(ends.as_slice(), [1, 3, 4, 5]);
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
    )]
    fn structural_quoted_simd_matches_scalar_layouts_and_rejects_malformed_masks() {
        if !avx2_available() {
            return;
        }

        let mut short_output = RecordStorage::new();
        short_output.append_field(b"seed");
        assert_eq!(
            try_parse_default_quoted_record_structural::<false>(&[b'a'; 63], &mut short_output, 64),
            None
        );
        assert_owned(&short_output, &[b"seed"]);

        for record in [
            b"left,right\n".as_slice(),
            b",\"\",x,\n",
            b"\"ab\"\"cd\",ef\r\n",
            b"0123456789012345678901234567890,\"x\"\"y\",z\n",
            b"\"a\",b,\"c\",d,\"e\",f\n",
        ] {
            let mut input = record.to_vec();
            input.resize(64, b' ');
            let mut scalar = RecordStorage::new();
            let mut structural = RecordStorage::new();
            let consumed = try_parse_default_record::<true>(&input, &mut scalar, record.len(), 64, usize::MAX);
            assert_eq!(
                try_parse_default_quoted_record_structural::<true>(&input, &mut structural, 64),
                consumed.map(|consumed| (consumed, true)),
                "{record:?}"
            );
            assert_eq!(structural.bytes(), scalar.bytes(), "{record:?}");
            assert_eq!(structural.ends(), scalar.ends(), "{record:?}");
        }

        let mut limited = b"\"abcd\",x\n".to_vec();
        limited.resize(64, b' ');
        let mut output = RecordStorage::new();
        assert_eq!(
            try_parse_default_quoted_record_structural::<true>(&limited, &mut output, 4),
            Some((9, true))
        );
        assert_owned(&output, &[b"abcd", b"x"]);
        output.clear();
        assert_eq!(try_parse_default_quoted_record_structural::<true>(&limited, &mut output, 3), None);
        assert_owned(&output, &[]);
        assert_eq!(
            try_parse_default_quoted_record_structural::<false>(&limited, &mut output, 0),
            Some((9, true))
        );

        let mut exact_unquoted = b"abcd\n".to_vec();
        exact_unquoted.resize(64, b' ');
        output.clear();
        assert_eq!(
            try_parse_default_quoted_record_structural::<true>(&exact_unquoted, &mut output, 4),
            Some((5, true))
        );
        assert_owned(&output, &[b"abcd"]);
        output.clear();
        output.append_field(b"seed");
        assert_eq!(
            try_parse_default_quoted_record_structural::<true>(&exact_unquoted, &mut output, 3),
            None
        );
        assert_owned(&output, &[]);

        let mut offset_quoted = b"x,\"ab\"\n".to_vec();
        offset_quoted.resize(64, b' ');
        output.clear();
        assert_eq!(
            try_parse_default_quoted_record_structural::<true>(&offset_quoted, &mut output, 4),
            Some((7, true))
        );
        assert_owned(&output, &[b"x", b"ab"]);

        let mut escaped_exact = b"\"a\"\"b\"\n".to_vec();
        escaped_exact.resize(64, b' ');
        output.clear();
        assert_eq!(
            try_parse_default_quoted_record_structural::<true>(&escaped_exact, &mut output, 4),
            Some((7, true))
        );
        assert_owned(&output, &[b"a\"b"]);
        output.clear();
        output.append_field(b"seed");
        assert_eq!(
            try_parse_default_quoted_record_structural::<true>(&escaped_exact, &mut output, 3),
            None
        );
        assert_owned(&output, &[]);

        let mut quoted_crlf_with_following_quote = b"\"a\"\"b\"\r\n\"ignored".to_vec();
        quoted_crlf_with_following_quote.resize(64, b' ');
        output.clear();
        assert_eq!(
            try_parse_default_quoted_record_structural::<true>(&quoted_crlf_with_following_quote, &mut output, 4),
            Some((8, true))
        );
        assert_owned(&output, &[b"a\"b"]);

        for malformed in [b"\"a\"x,b\n".as_slice(), b"ab\"c\",d\n"] {
            let mut input = malformed.to_vec();
            input.resize(64, b' ');
            output.clear();
            output.append_field(b"seed");
            assert_eq!(try_parse_default_quoted_record_structural::<false>(&input, &mut output, 64), None);
            assert_owned(&output, &[]);
            output.append_field(b"seed");
            assert_eq!(
                try_parse_default_quoted_record_structural_appending::<false>(&input, &mut output, 64),
                None
            );
            assert_owned(&output, &[b"seed"]);
        }

        let valid = b"\"a\"\"b\"";
        let valid_quotes = (1 << 0) | (1 << 2) | (1 << 3) | (1 << 5);
        let mut bytes = b"prefix".to_vec();
        bytes.reserve(valid.len());
        // SAFETY: `bytes` reserved the whole field.
        assert!(unsafe { append_masked_quoted_field(valid, &mut bytes, 0, valid.len(), valid_quotes, 4, true) });
        assert_eq!(bytes, b"prefixa\"b");

        for quotes in [valid_quotes & !(1 << 0), valid_quotes & !(1 << 5), valid_quotes & !(1 << 3)] {
            let mut bytes = Vec::with_capacity(valid.len());
            // SAFETY: `bytes` has capacity for the whole field.
            assert!(!unsafe { append_masked_quoted_field(valid, &mut bytes, 0, valid.len(), quotes, 0, false) });
        }
        let mut bytes = Vec::with_capacity(valid.len());
        // SAFETY: `bytes` has capacity for the whole field.
        assert!(!unsafe { append_masked_quoted_field(valid, &mut bytes, 0, valid.len(), valid_quotes, 3, true) });
    }
}
