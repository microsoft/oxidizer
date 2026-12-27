// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Bounded raw-byte operations.

use alloc::vec::Vec;
#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::{
    __m256i, _mm256_and_si256, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8, _mm256_or_si256, _mm256_set1_epi8,
    _mm256_setzero_si256, _mm256_storeu_si256, _mm256_subs_epu8, _mm256_testz_si256, _mm256_xor_si256,
};
#[cfg(test)]
use core::cell::Cell;
#[cfg(target_arch = "x86_64")]
use core::mem;
#[cfg(target_arch = "x86_64")]
use core::ptr;
#[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
use core::slice;
use core::str::{self, Utf8Error};

#[cfg(test)]
std::thread_local! {
    static CSV_FIELD_PASSES: Cell<usize> = const {
        Cell::new(0)
    };
}

/// Copy `len` non-overlapping bytes with an inline scalar fast path for lengths
/// up to 16 bytes, avoiding dynamic `memcpy` calls on short CSV fields.
///
/// # Safety
///
/// `src` must be valid for `len` byte reads, `dst` must be valid for `len`
/// byte writes, and the two ranges must not overlap.
#[inline(always)]
#[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
pub(crate) unsafe fn copy_short_nonoverlapping_scalar(src: *const u8, dst: *mut u8, len: usize) {
    // SAFETY: caller guarantees valid non-overlapping `src` and `dst` of `len` bytes.
    unsafe {
        if
        // #[gamma::skip(cond.always_true, relational.gt_to_ge, literal.int_decrement, literal.int_to_one, literal.int_to_zero, tag = "equivalent", reason = "these changes only route additional short lengths to memcpy, which copies the same initialized bytes without allocating")]
        len > 16 {
            dst.copy_from_nonoverlapping(src, len);
        } else if
        // #[gamma::skip(relational.ge_to_gt, literal.int_increment, tag = "equivalent", reason = "at length 8 the following two 4-byte endpoint copies cover exactly the same bytes")]
        len >= 8 {
            let head = src.cast::<u64>().read_unaligned();
            let tail = src.add(len - 8).cast::<u64>().read_unaligned();
            dst.cast::<u64>().write_unaligned(head);
            dst.add(len - 8).cast::<u64>().write_unaligned(tail);
        } else if
        // #[gamma::skip(relational.ge_to_gt, literal.int_increment, tag = "equivalent", reason = "at length 4 the following two 2-byte endpoint copies cover exactly the same bytes")]
        len >= 4 {
            let head = src.cast::<u32>().read_unaligned();
            let tail = src.add(len - 4).cast::<u32>().read_unaligned();
            dst.cast::<u32>().write_unaligned(head);
            dst.add(len - 4).cast::<u32>().write_unaligned(tail);
        } else if len >= 2 {
            let head = src.cast::<u16>().read_unaligned();
            let tail = src.add(len - 2).cast::<u16>().read_unaligned();
            dst.cast::<u16>().write_unaligned(head);
            dst.add(len - 2).cast::<u16>().write_unaligned(tail);
        } else if len == 1 {
            dst.write(src.read());
        }
    }
}

/// Copy `len` non-overlapping bytes with inline fast paths for short fields
/// (SSE2 for 17..=32 bytes on x86-64, scalar for 0..=16 bytes).
///
/// # Safety
///
/// `src` must be valid for `len` byte reads, `dst` must be valid for `len`
/// byte writes, and the two ranges must not overlap.
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "inline short-field copy avoids libc memcpy call overhead on narrow CSV fields"
)]
#[cfg_attr(
    all(target_arch = "x86_64", target_feature = "sse2"),
    expect(
        clippy::cast_ptr_alignment,
        reason = "SSE2 unaligned loads and stores accept arbitrary byte pointers"
    )
)]
#[cfg_attr(
    all(target_arch = "x86_64", target_feature = "sse2"),
    expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )
)]
pub(crate) unsafe fn copy_short_nonoverlapping(src: *const u8, dst: *mut u8, len: usize) {
    // SAFETY: caller guarantees valid non-overlapping `src` and `dst` of `len` bytes.
    unsafe {
        #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
        if (17..=32).contains(&len) {
            use core::arch::x86_64::{__m128i, _mm_loadu_si128, _mm_storeu_si128};
            let head = _mm_loadu_si128(src.cast::<__m128i>());
            let tail = _mm_loadu_si128(src.add(len - 16).cast::<__m128i>());
            _mm_storeu_si128(dst.cast::<__m128i>(), head);
            _mm_storeu_si128(dst.add(len - 16).cast::<__m128i>(), tail);
            return;
        }
        copy_short_nonoverlapping_scalar(src, dst, len);
    }
}

/// Append a field to the byte buffer.
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "callers specialize the checked short-write adapter by field length"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
pub fn append_short(bytes: &mut Vec<u8>, field: &[u8]) {
    let end = bytes.len();
    let flen = field.len();
    // #[gamma::skip(cond.always_true, relational.lt_to_le, reason = "reserve(flen) is a no-op whenever the existing spare capacity already covers flen")]
    if bytes.capacity() - end < flen {
        bytes.reserve(flen);
    }
    // SAFETY: the reservation covers `flen` bytes past `end`, `field` cannot
    // alias `bytes`, and every byte in `end..end + flen` is initialized.
    unsafe {
        copy_short_nonoverlapping(field.as_ptr(), bytes.as_mut_ptr().add(end), flen);
        bytes.set_len(end + flen);
    }
}

/// Append a prefix byte followed by a field with one capacity check.
#[inline]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
pub fn append_prefixed(bytes: &mut Vec<u8>, prefix: u8, field: &[u8]) {
    let end = bytes.len();
    let flen = field.len();
    let needed = flen + 1;
    // #[gamma::skip(cond.always_true, relational.lt_to_le, tag = "equivalent", reason = "reserve(needed) is a no-op when the existing spare capacity already covers needed")]
    if bytes.capacity() - end < needed {
        bytes.reserve(needed);
    }
    // SAFETY: the reservation covers `flen + 1` bytes past `end`, `field`
    // cannot alias `bytes`, and the entire newly exposed range is initialized.
    unsafe {
        let destination = bytes.as_mut_ptr().add(end);
        destination.write(prefix);
        copy_short_nonoverlapping(field.as_ptr(), destination.add(1), flen);
        bytes.set_len(end + needed);
    }
}

/// Append a field and its following separator with one capacity check.
#[cfg(test)]
#[inline]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
pub(crate) fn append_terminated(bytes: &mut Vec<u8>, field: &[u8], terminator: u8) {
    let end = bytes.len();
    let flen = field.len();
    let needed = flen + 1;
    // #[gamma::skip(cond.always_true, relational.lt_to_le, reason = "reserve(needed) is a no-op when the existing spare capacity already covers needed")]
    if bytes.capacity() - end < needed {
        bytes.reserve(needed);
    }
    #[cfg(test)]
    assert!(
        bytes.capacity() - end >= needed,
        "the terminated field and separator must fit before raw writes"
    );
    // SAFETY: the reservation provides both writes past `end`, `field` cannot
    // alias `bytes`, and the entire newly exposed range is initialized.
    unsafe {
        let destination = bytes.as_mut_ptr().add(end);
        copy_short_nonoverlapping(field.as_ptr(), destination, flen);
        destination.add(flen).write(terminator);
        bytes.set_len(end + needed);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn append_csv_field_long_avx2(bytes: &mut Vec<u8>, has_prefix: bool, prefix: u8, field: &[u8]) {
    let flen = field.len();
    let end = bytes.len();
    let extra = usize::from(has_prefix);
    let needed = flen + extra + 2;
    if bytes.capacity() - end < needed {
        bytes.reserve(needed);
    }
    // SAFETY: `bytes` has capacity for `end + flen + extra + 2`, `flen > 32`, and AVX2 is active.
    unsafe {
        let mut dst = bytes.as_mut_ptr().add(end);
        if has_prefix {
            dst.write(prefix);
            dst = dst.add(1);
        }
        #[cfg(test)]
        CSV_FIELD_PASSES.with(|count| count.set(count.get() + 1));
        if try_copy_unquoted_csv_avx2(field.as_ptr(), dst, flen) {
            bytes.set_len(end + extra + flen);
            return;
        }
        bytes.set_len(end + extra);
        append_quoted_double_avx2_inner(bytes, b'"', field);
    }
}

/// Append a single default-CSV field without a prefix.
///
/// Quotes the field when `is_first` is `true` and `field` starts with a UTF-8
/// BOM (`EF BB BF`) so a reader does not consume it as a stream-level BOM, or
/// when `field` contains `,`, `"`, `\n`, or `\r`. Use
/// [`append_csv_field_prefixed`] when a leading separator byte is needed.
///
/// Short fields and AVX2-accelerated long fields use a fused single-pass
/// scan-and-copy fast path; the portable long-field path scans and copies
/// separately.
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "eliminates per-field call overhead for short and long CSV encoding"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
pub fn append_csv_field(bytes: &mut Vec<u8>, field: &[u8], is_first: bool) {
    if is_first && field.len() >= 3 && field[0] == 0xEF && field[1] == 0xBB && field[2] == 0xBF {
        append_quoted_double(bytes, b'"', field);
        return;
    }
    let flen = field.len();
    let end = bytes.len();
    if flen <= 32 {
        // #[gamma::skip(cond.always_true, relational.lt_to_le, reason = "reserve(flen) is a no-op when the existing spare capacity already covers flen")]
        if bytes.capacity() - end < flen {
            bytes.reserve(flen);
        }
        // SAFETY: `bytes` has capacity for `end + flen` bytes and `field` does not alias `bytes`.
        unsafe {
            if try_copy_unquoted_csv_short(field.as_ptr(), bytes.as_mut_ptr().add(end), flen) {
                bytes.set_len(end + flen);
                return;
            }
        }
        append_quoted_double(bytes, b'"', field);
        return;
    }
    #[cfg(target_arch = "x86_64")]
    if crate::search::avx2_available() {
        // SAFETY: AVX2 is supported and `flen > 32`.
        unsafe { append_csv_field_long_avx2(bytes, false, 0, field) };
        return;
    }
    #[cfg(test)]
    CSV_FIELD_PASSES.with(|count| count.set(count.get() + usize::from(flen != 0)));
    if crate::search::contains_any4(b',', b'"', b'\n', b'\r', field) {
        append_quoted_double(bytes, b'"', field);
    } else {
        #[cfg(test)]
        CSV_FIELD_PASSES.with(|count| count.set(count.get() + usize::from(flen != 0)));
        bytes.extend_from_slice(field);
    }
}

/// Append `prefix` followed by a default-CSV field.
///
/// Intended for non-first fields in a record, so a leading UTF-8 BOM is not
/// quoted unless the field contains `,`, `"`, `\n`, or `\r`. Short fields and
/// AVX2-accelerated long fields use a fused single-pass scan-and-copy fast
/// path; the portable long-field path scans and copies separately.
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "eliminates per-field call overhead for short and long CSV encoding"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
pub fn append_csv_field_prefixed(bytes: &mut Vec<u8>, prefix: u8, field: &[u8]) {
    let flen = field.len();
    let end = bytes.len();
    let needed = flen + 1;
    if flen <= 32 {
        // #[gamma::skip(cond.always_true, relational.lt_to_le, reason = "reserve(needed) is a no-op when the existing spare capacity already covers needed")]
        if bytes.capacity() - end < needed {
            bytes.reserve(needed);
        }
        // SAFETY: `bytes` has capacity for `end + flen + 1` bytes and `field` does not alias `bytes`.
        unsafe {
            let dst = bytes.as_mut_ptr().add(end);
            dst.write(prefix);
            if try_copy_unquoted_csv_short(field.as_ptr(), dst.add(1), flen) {
                bytes.set_len(end + needed);
                return;
            }
            bytes.set_len(end + 1);
        }
        append_quoted_double(bytes, b'"', field);
        return;
    }
    #[cfg(target_arch = "x86_64")]
    if crate::search::avx2_available() {
        // SAFETY: AVX2 is supported and `flen > 32`.
        unsafe { append_csv_field_long_avx2(bytes, true, prefix, field) };
        return;
    }
    #[cfg(test)]
    CSV_FIELD_PASSES.with(|count| count.set(count.get() + usize::from(flen != 0)));
    if crate::search::contains_any4(b',', b'"', b'\n', b'\r', field) {
        bytes.push(prefix);
        append_quoted_double(bytes, b'"', field);
    } else {
        #[cfg(test)]
        CSV_FIELD_PASSES.with(|count| count.set(count.get() + usize::from(flen != 0)));
        append_prefixed(bytes, prefix, field);
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn avx2_vec_has_csv_special(v: __m256i) -> bool {
    let vc = _mm256_set1_epi8(b','.cast_signed());
    let vq = _mm256_set1_epi8(b'"'.cast_signed());
    let vl = _mm256_set1_epi8(b'\n'.cast_signed());
    let vr = _mm256_set1_epi8(b'\r'.cast_signed());
    let m = _mm256_or_si256(
        _mm256_or_si256(_mm256_cmpeq_epi8(v, vc), _mm256_cmpeq_epi8(v, vq)),
        _mm256_or_si256(_mm256_cmpeq_epi8(v, vl), _mm256_cmpeq_epi8(v, vr)),
    );
    _mm256_testz_si256(m, m) == 0
}

#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn avx2_quad_has_csv_special(v0: __m256i, v1: __m256i, v2: __m256i, v3: __m256i) -> bool {
    let vc = _mm256_set1_epi8(b','.cast_signed());
    let vq = _mm256_set1_epi8(b'"'.cast_signed());
    let vl = _mm256_set1_epi8(b'\n'.cast_signed());
    let vr = _mm256_set1_epi8(b'\r'.cast_signed());
    let check = |v: __m256i| {
        _mm256_or_si256(
            _mm256_or_si256(_mm256_cmpeq_epi8(v, vc), _mm256_cmpeq_epi8(v, vq)),
            _mm256_or_si256(_mm256_cmpeq_epi8(v, vl), _mm256_cmpeq_epi8(v, vr)),
        )
    };
    let m = _mm256_or_si256(_mm256_or_si256(check(v0), check(v1)), _mm256_or_si256(check(v2), check(v3)));
    _mm256_testz_si256(m, m) == 0
}

/// Fused AVX2 single-pass scan-and-copy for a default-CSV field of length `>= 32`.
///
/// Uses a single saturating subtraction against byte 45 (`'-'`) per 32-byte
/// vector to reject special bytes (`,`, `"`, `\n`, `\r` are all `< 45`),
/// copying each vector directly to `dst` without a second memory pass.
///
/// # Safety
///
/// `len >= 32`, `src` must be readable for `len` bytes, `dst` must be writable
/// for `len` bytes, the ranges must not overlap, and AVX2 must be available.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[expect(
    clippy::cast_ptr_alignment,
    reason = "AVX2 unaligned loads and stores accept arbitrary byte pointers"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn try_copy_unquoted_csv_avx2(src: *const u8, dst: *mut u8, len: usize) -> bool {
    let v45 = _mm256_set1_epi8(45);
    let mut i = 0usize;

    while i + 128 <= len {
        // SAFETY: `i + 128 <= len` and `src`/`dst` do not overlap.
        unsafe {
            let s = src.add(i);
            let d = dst.add(i);
            let v0 = _mm256_loadu_si256(s.cast::<__m256i>());
            let v1 = _mm256_loadu_si256(s.add(32).cast::<__m256i>());
            let v2 = _mm256_loadu_si256(s.add(64).cast::<__m256i>());
            let v3 = _mm256_loadu_si256(s.add(96).cast::<__m256i>());
            let low = _mm256_or_si256(
                _mm256_or_si256(_mm256_subs_epu8(v45, v0), _mm256_subs_epu8(v45, v1)),
                _mm256_or_si256(_mm256_subs_epu8(v45, v2), _mm256_subs_epu8(v45, v3)),
            );
            if _mm256_testz_si256(low, low) == 0 && avx2_quad_has_csv_special(v0, v1, v2, v3) {
                return false;
            }
            _mm256_storeu_si256(d.cast::<__m256i>(), v0);
            _mm256_storeu_si256(d.add(32).cast::<__m256i>(), v1);
            _mm256_storeu_si256(d.add(64).cast::<__m256i>(), v2);
            _mm256_storeu_si256(d.add(96).cast::<__m256i>(), v3);
        }
        i += 128;
    }

    while i + 32 <= len {
        // SAFETY: `i + 32 <= len` and `src`/`dst` do not overlap.
        unsafe {
            let v = _mm256_loadu_si256(src.add(i).cast::<__m256i>());
            let low = _mm256_subs_epu8(v45, v);
            if _mm256_testz_si256(low, low) == 0 && avx2_vec_has_csv_special(v) {
                return false;
            }
            _mm256_storeu_si256(dst.add(i).cast::<__m256i>(), v);
        }
        i += 32;
    }

    if i < len {
        let tail = len - 32;
        // SAFETY: `len >= 32`, so overlapping final 32B load/store is in bounds.
        unsafe {
            let v = _mm256_loadu_si256(src.add(tail).cast::<__m256i>());
            let low = _mm256_subs_epu8(v45, v);
            if _mm256_testz_si256(low, low) == 0 && avx2_vec_has_csv_special(v) {
                return false;
            }
            _mm256_storeu_si256(dst.add(tail).cast::<__m256i>(), v);
        }
    }
    true
}

/// Fast AVX2 check whether `slice` contains any of `,`, `"`, `\n`, `\r`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn slice_has_csv_special_avx2(slice: &[u8]) -> bool {
    let len = slice.len();
    let ptr = slice.as_ptr();
    let v45 = _mm256_set1_epi8(45);
    let mut i = 0usize;

    while i + 128 <= len {
        // SAFETY: `i + 128 <= len`.
        unsafe {
            let s = ptr.add(i);
            let v0 = _mm256_loadu_si256(s.cast::<__m256i>());
            let v1 = _mm256_loadu_si256(s.add(32).cast::<__m256i>());
            let v2 = _mm256_loadu_si256(s.add(64).cast::<__m256i>());
            let v3 = _mm256_loadu_si256(s.add(96).cast::<__m256i>());
            let low = _mm256_or_si256(
                _mm256_or_si256(_mm256_subs_epu8(v45, v0), _mm256_subs_epu8(v45, v1)),
                _mm256_or_si256(_mm256_subs_epu8(v45, v2), _mm256_subs_epu8(v45, v3)),
            );
            if _mm256_testz_si256(low, low) == 0 && avx2_quad_has_csv_special(v0, v1, v2, v3) {
                return true;
            }
        }
        i += 128;
    }

    while i + 32 <= len {
        // SAFETY: `i + 32 <= len`.
        unsafe {
            let v = _mm256_loadu_si256(ptr.add(i).cast::<__m256i>());
            let low = _mm256_subs_epu8(v45, v);
            if _mm256_testz_si256(low, low) == 0 && avx2_vec_has_csv_special(v) {
                return true;
            }
        }
        i += 32;
    }

    if i < len {
        // SAFETY: `len >= 32`.
        unsafe {
            let v = _mm256_loadu_si256(ptr.add(len - 32).cast::<__m256i>());
            let low = _mm256_subs_epu8(v45, v);
            if _mm256_testz_si256(low, low) == 0 && avx2_vec_has_csv_special(v) {
                return true;
            }
        }
    }
    false
}

/// Append a non-null-aware [`crate::storage::RecordStorage`] as one default-CSV record.
///
/// Formats fields comma-separated and LF-terminated, scanning all packed bytes
/// once before copying every field with raw pointers when no field needs quoting.
#[inline]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
pub fn append_csv_storage(bytes: &mut Vec<u8>, storage: &crate::storage::RecordStorage) {
    let ends = storage.ends();
    let count = ends.len();
    if count == 0 {
        bytes.push(b'\n');
        return;
    }
    let src_slice = storage.bytes();
    let first_end = ends[0];
    if count == 1 && first_end == 0 {
        bytes.extend_from_slice(b"\"\"\n");
        return;
    }
    let has_bom = first_end >= 3 && src_slice[0] == 0xEF && src_slice[1] == 0xBB && src_slice[2] == 0xBF;
    // #[gamma::skip(cond.always_true, reason = "true selects the per-field serializer, which independently checks every field including its leading BOM")]
    let has_special = if has_bom {
        true
    } else {
        #[cfg(target_arch = "x86_64")]
        {
            if src_slice.len() >= 32 && crate::search::avx2_available() {
                // SAFETY: `src_slice.len() >= 32` and AVX2 is supported.
                unsafe { slice_has_csv_special_avx2(src_slice) }
            } else {
                crate::search::contains_any4(b',', b'"', b'\n', b'\r', src_slice)
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            crate::search::contains_any4(b',', b'"', b'\n', b'\r', src_slice)
        }
    };

    // #[gamma::skip(cond.always_false, reason = "the per-field serializer below handles every valid storage record, not only records containing special bytes")]
    if !has_special {
        let total = src_slice.len() + count;
        let start = bytes.len();
        // #[gamma::skip(cond.always_true, relational.lt_to_le, reason = "reserve(total) is a no-op when the existing spare capacity already covers total")]
        if bytes.capacity() - start < total {
            bytes.reserve(total);
        }
        // SAFETY: `storage` is non-null-aware so `ends` are ordered offsets
        // within `src_slice`, `bytes` has spare capacity for `total` bytes, and
        // `src_slice` cannot alias `bytes`.
        unsafe {
            let src = src_slice.as_ptr();
            let base = bytes.as_mut_ptr();
            let mut dst = base.add(start);
            let mut ep = ends.as_ptr();
            let end_ep = ep.add(count);
            let mut prev = 0usize;
            while ep < end_ep {
                let end = *ep;
                let flen = end - prev;
                copy_short_nonoverlapping(src.add(prev), dst, flen);
                dst.add(flen).write(b',');
                dst = dst.add(flen + 1);
                prev = end;
                ep = ep.add(1);
            }
            dst.sub(1).write(b'\n');
            bytes.set_len(start + total);
        }
        return;
    }

    append_csv_storage_quoted(bytes, src_slice, ends);
}

#[cold]
#[inline(never)]
fn append_csv_storage_quoted(bytes: &mut Vec<u8>, src_slice: &[u8], ends: &[usize]) {
    let mut prev = 0usize;
    for (i, &end) in ends.iter().enumerate() {
        let field = &src_slice[prev..end];
        if i == 0 {
            append_csv_field(bytes, field, true);
        } else {
            append_csv_field_prefixed(bytes, b',', field);
        }
        prev = end;
    }
    bytes.push(b'\n');
}

#[inline(always)]
fn word_has_csv_special(word: u64) -> bool {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGHS: u64 = 0x8080_8080_8080_8080;
    let comma = word ^ (ONES * u64::from(b','));
    let quote = word ^ (ONES * u64::from(b'"'));
    let lf = word ^ (ONES * u64::from(b'\n'));
    let cr = word ^ (ONES * u64::from(b'\r'));
    let mask = (comma.wrapping_sub(ONES) & !comma)
        | (quote.wrapping_sub(ONES) & !quote)
        | (lf.wrapping_sub(ONES) & !lf)
        | (cr.wrapping_sub(ONES) & !cr);
    (mask & HIGHS) != 0
}

/// Fused scan-and-copy for a default-CSV field of length `<= 32`.
///
/// Returns `true` after writing all `len` bytes to `dst` if the field contains
/// none of `,`, `"`, `\n`, `\r`. Returns `false` (leaving `dst` scratch-only)
/// when quoting is required.
///
/// # Safety
///
/// `len <= 32`, `src` must be readable for `len` bytes, `dst` must be writable
/// for `len` bytes, and the ranges must not overlap.
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "inlining eliminates per-field call overhead and hoists constants out of CSV loops"
)]
#[cfg_attr(
    all(target_arch = "x86_64", target_feature = "sse2"),
    expect(
        clippy::cast_ptr_alignment,
        reason = "SSE2 unaligned loads and stores accept arbitrary byte pointers"
    )
)]
#[expect(
    clippy::too_many_lines,
    reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn try_copy_unquoted_csv_short(src: *const u8, dst: *mut u8, len: usize) -> bool {
    const LOW45_64: u64 = 0x2D2D_2D2D_2D2D_2D2D;
    const HIGHS_64: u64 = 0x8080_8080_8080_8080;
    const LOW45_32: u32 = 0x2D2D_2D2D;
    const HIGHS_32: u32 = 0x8080_8080;

    #[inline(always)]
    fn byte_is_csv_special(b: u8) -> bool {
        b == b',' || b == b'"' || b == b'\n' || b == b'\r'
    }

    debug_assert!(len <= 32);
    #[cfg(test)]
    assert!(len <= 32);
    // SAFETY: caller guarantees `src` and `dst` are valid, non-overlapping, and `len <= 32`.
    unsafe {
        #[expect(
            clippy::blocks_in_conditions,
            reason = "isolates the eight-byte equivalence proof from the nested raw-copy bounds"
        )]
        if {
            // #[gamma::skip(relational.lt_to_le, literal.int_increment, tag = "equivalent", reason = "only length eight changes: both word paths classify every immutable byte exactly, copy the same complete range, and perform one input pass without allocation or intermediate commits")]
            len < 8
        } {
            #[cfg(test)]
            CSV_FIELD_PASSES.with(|count| count.set(count.get() + usize::from(len != 0)));
            if len >= 4 {
                #[cfg(test)]
                assert!(len >= 4);
                let head = src.cast::<u32>().read_unaligned();
                let tail = src.add(len - 4).cast::<u32>().read_unaligned();
                #[cfg(target_endian = "little")]
                // #[gamma::skip(bitwise.and_to_or, tag = "equivalent", reason = "OR only broadens the prefilter while retaining every original special-byte flag; exact classification uses the unchanged already-loaded words")]
                let tail_low = tail.wrapping_sub(
                    // #[gamma::skip(expr.increment, expr.decrement, tag = "equivalent", reason = "raising the least-byte threshold only broadens classification; lowering it can miss only a comma in the tail's first byte, which lies in the unchanged four-byte head for lengths four through seven")]
                    LOW45_32,
                ) & !tail;
                #[cfg(target_endian = "big")]
                let tail_low = tail.wrapping_sub(LOW45_32) & !tail;
                // #[gamma::skip(bitwise.and_to_or, tag = "equivalent", reason = "OR only broadens the prefilter while retaining every original special-byte flag; exact classification uses the unchanged already-loaded words")]
                let low = (head.wrapping_sub(
                    // #[gamma::skip(expr.increment, tag = "equivalent", reason = "raising the least-byte threshold from 45 to 46 cannot remove a high-bit flag for any CSV special byte below 45; extra candidates receive complete exact classification")]
                    LOW45_32,
                ) & !head)
                    | tail_low;
                // #[gamma::skip(logical.and_remove_left, reason = "the low-byte filter is only a prefilter; the right operand performs complete exact classification")]
                if {
                    // #[gamma::skip(bitwise.and_to_or, bitwise.and_to_xor, tag = "equivalent", reason = "OR retains every special-byte flag; XOR leaves nonzero low bits for each special byte's subtraction (with or without borrow), so neither replacement can bypass the exact predicate on a special-containing word")]
                    low & HIGHS_32
                } != {
                    // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "the masked value is zero or a nonzero multiple of 128, never one; the newly unconditional exact predicate changes no output, memory reads, allocation, or input-pass count")]
                    0
                } && word_has_csv_special(u64::from(head) | (u64::from(tail) << 32))
                {
                    return false;
                }
                dst.cast::<u32>().write_unaligned(head);
                dst.add(len - 4).cast::<u32>().write_unaligned(tail);
                return true;
            }
            if len == 0 {
                return true;
            }
            #[cfg(test)]
            assert!(len > 0);
            let b0 = *src;
            // #[gamma::skip(logical.and_remove_left, relational.lt_to_le, reason = "every CSV special byte is below 45; byte_is_csv_special is the complete predicate")]
            if b0 < {
                // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "all CSV special bytes are below 45; admitting byte 45 to the exact predicate cannot change its classification")]
                45
            } && byte_is_csv_special(b0)
            {
                return false;
            }
            if len == 1 {
                *dst = b0;
                return true;
            }
            #[cfg(test)]
            assert!(len >= 2);
            let b1 = *src.add(1);
            // #[gamma::skip(logical.and_remove_left, relational.lt_to_le, literal.int_increment, reason = "every CSV special byte is below 45; broadening or removing this prefilter cannot change the exact predicate")]
            if b1 < 45 && byte_is_csv_special(b1) {
                return false;
            }
            if len == 2 {
                *dst = b0;
                *dst.add(1) = b1;
                return true;
            }
            #[cfg(test)]
            assert!(len >= 3);
            let b2 = *src.add(2);
            // #[gamma::skip(logical.and_remove_left, relational.lt_to_le, literal.int_increment, reason = "every CSV special byte is below 45; broadening or removing this prefilter cannot change the exact predicate")]
            if b2 < 45 && byte_is_csv_special(b2) {
                return false;
            }
            *dst = b0;
            *dst.add(1) = b1;
            *dst.add(2) = b2;
            return true;
        }
        if len < 16 {
            #[cfg(test)]
            CSV_FIELD_PASSES.with(|count| count.set(count.get() + 1));
            #[cfg(test)]
            assert!(len >= 8);
            let head = src.cast::<u64>().read_unaligned();
            let tail = src.add(len - 8).cast::<u64>().read_unaligned();
            let low = {
                // #[gamma::skip(bitwise.and_to_or, tag = "equivalent", reason = "OR only adds prefilter candidates; exact classification uses the same loaded words")]
                head.wrapping_sub(LOW45_64) & !head
            } | {
                // #[gamma::skip(bitwise.and_to_or, tag = "equivalent", reason = "OR only adds prefilter candidates; exact classification uses the same loaded words")]
                tail.wrapping_sub(LOW45_64) & !tail
            };
            // #[gamma::skip(logical.and_remove_left, reason = "the low-byte filter is only a prefilter; the right operand performs complete exact classification")]
            if {
                // #[gamma::skip(bitwise.and_to_or, bitwise.and_to_xor, tag = "equivalent", reason = "OR retains special-byte flags; XOR retains nonzero low subtraction bits for every special byte, so neither replacement bypasses exact classification or changes loaded bytes or passes")]
                low & HIGHS_64
            } != {
                // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "the masked result is zero or a multiple of 128, never one; an extra exact predicate uses only the already-loaded words")]
                0
            } && (word_has_csv_special(head) || word_has_csv_special(tail))
            {
                return false;
            }
            dst.cast::<u64>().write_unaligned(head);
            dst.add(len - 8).cast::<u64>().write_unaligned(tail);
            return true;
        }
        #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
        {
            use core::arch::x86_64::{
                __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128, _mm_set1_epi8, _mm_setzero_si128,
                _mm_storeu_si128, _mm_subs_epu8,
            };
            #[cfg(test)]
            CSV_FIELD_PASSES.with(|count| count.set(count.get() + 1));
            #[cfg(test)]
            assert!(len >= 16);
            let head = _mm_loadu_si128(src.cast::<__m128i>());
            let tail = _mm_loadu_si128(src.add(len - 16).cast::<__m128i>());
            let v45 = _mm_set1_epi8(45);
            let low = _mm_or_si128(_mm_subs_epu8(v45, head), _mm_subs_epu8(v45, tail));
            if _mm_movemask_epi8(_mm_cmpeq_epi8(low, _mm_setzero_si128())) != 0xFFFF {
                let v_comma = _mm_set1_epi8(b','.cast_signed());
                let v_quote = _mm_set1_epi8(b'"'.cast_signed());
                let v_lf = _mm_set1_epi8(b'\n'.cast_signed());
                let v_cr = _mm_set1_epi8(b'\r'.cast_signed());
                let mh = _mm_or_si128(
                    _mm_or_si128(_mm_cmpeq_epi8(head, v_comma), _mm_cmpeq_epi8(head, v_quote)),
                    _mm_or_si128(_mm_cmpeq_epi8(head, v_lf), _mm_cmpeq_epi8(head, v_cr)),
                );
                let mt = _mm_or_si128(
                    _mm_or_si128(_mm_cmpeq_epi8(tail, v_comma), _mm_cmpeq_epi8(tail, v_quote)),
                    _mm_or_si128(_mm_cmpeq_epi8(tail, v_lf), _mm_cmpeq_epi8(tail, v_cr)),
                );
                if _mm_movemask_epi8(_mm_or_si128(mh, mt)) != 0 {
                    return false;
                }
            }
            _mm_storeu_si128(dst.cast::<__m128i>(), head);
            _mm_storeu_si128(dst.add(len - 16).cast::<__m128i>(), tail);
            true
        }
        #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
        {
            #[cfg(test)]
            CSV_FIELD_PASSES.with(|count| count.set(count.get() + usize::from(len != 0)));
            let slice = slice::from_raw_parts(src, len);
            if crate::search::contains_any4(b',', b'"', b'\n', b'\r', slice) {
                return false;
            }
            #[cfg(test)]
            CSV_FIELD_PASSES.with(|count| count.set(count.get() + usize::from(len != 0)));
            dst.copy_from_nonoverlapping(src, len);
            true
        }
    }
}

/// Fast inline default-CSV quoting check, delegating to `contains_any4` so
/// baseline SSE2 needle vectors hoist out of per-field emission loops.
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "inlining hoists SIMD needle vectors out of per-field CSV emission loops"
)]
#[must_use]
pub fn needs_csv_quotes_fast(field: &[u8], is_first: bool) -> bool {
    if is_first && field.len() >= 3 && field[0] == 0xEF && field[1] == 0xBB && field[2] == 0xBF {
        return true;
    }
    crate::search::contains_any4(b',', b'"', b'\n', b'\r', field)
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[inline(always)]
#[expect(clippy::cast_ptr_alignment, reason = "SSE2 unaligned loads accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn short_has_byte1_sse2(ptr: *const u8, len: usize, needle: u8) -> bool {
    use core::arch::x86_64::{
        __m128i, _mm_cmpeq_epi8, _mm_cvtsi64_si128, _mm_loadl_epi64, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8, _mm_unpacklo_epi64,
    };
    debug_assert!(len <= 16);
    if len < 4 {
        // SAFETY: caller guarantees `ptr` is valid for `len` bytes.
        return unsafe {
            match len {
                0 => false,
                1 => *ptr == needle,
                2 => *ptr == needle || *ptr.add(1) == needle,
                _ => *ptr == needle || *ptr.add(1) == needle || *ptr.add(2) == needle,
            }
        };
    }
    // SAFETY: `target_feature = "sse2"` is statically enabled on x86_64 and
    // caller guarantees `ptr` is valid for `len` bytes.
    unsafe {
        let vn = _mm_set1_epi8(needle.cast_signed());
        if len == 16 {
            let v = _mm_loadu_si128(ptr.cast::<__m128i>());
            return _mm_movemask_epi8(_mm_cmpeq_epi8(v, vn)) != 0;
        }
        if len >= 8 {
            let lo = _mm_loadl_epi64(ptr.cast::<__m128i>());
            let hi = _mm_loadl_epi64(ptr.add(len - 8).cast::<__m128i>());
            let v = _mm_unpacklo_epi64(lo, hi);
            return _mm_movemask_epi8(_mm_cmpeq_epi8(v, vn)) != 0;
        }
        let lo = u64::from(ptr.cast::<u32>().read_unaligned());
        let hi = u64::from(ptr.add(len - 4).cast::<u32>().read_unaligned());
        let v = _mm_cvtsi64_si128((lo | (hi << 32)).cast_signed());
        (_mm_movemask_epi8(_mm_cmpeq_epi8(v, vn)) & 0xff) != 0
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[inline(always)]
#[expect(clippy::cast_ptr_alignment, reason = "SSE2 unaligned loads accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn short_has_byte2_sse2(ptr: *const u8, len: usize, first: u8, second: u8) -> bool {
    use core::arch::x86_64::{
        __m128i, _mm_cmpeq_epi8, _mm_cvtsi64_si128, _mm_loadl_epi64, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128, _mm_set1_epi8,
        _mm_unpacklo_epi64,
    };
    debug_assert!(len <= 16);
    if len < 4 {
        // SAFETY: caller guarantees `ptr` is valid for `len` bytes.
        return unsafe {
            match len {
                0 => false,
                1 => {
                    let b0 = *ptr;
                    b0 == first || b0 == second
                }
                2 => {
                    let b0 = *ptr;
                    let b1 = *ptr.add(1);
                    b0 == first || b0 == second || b1 == first || b1 == second
                }
                _ => {
                    let b0 = *ptr;
                    let b1 = *ptr.add(1);
                    let b2 = *ptr.add(2);
                    b0 == first || b0 == second || b1 == first || b1 == second || b2 == first || b2 == second
                }
            }
        };
    }
    // SAFETY: `target_feature = "sse2"` is statically enabled on x86_64 and
    // caller guarantees `ptr` is valid for `len` bytes.
    unsafe {
        let v_first = _mm_set1_epi8(first.cast_signed());
        let v_second = _mm_set1_epi8(second.cast_signed());
        if len == 16 {
            let v = _mm_loadu_si128(ptr.cast::<__m128i>());
            return _mm_movemask_epi8(_mm_or_si128(_mm_cmpeq_epi8(v, v_first), _mm_cmpeq_epi8(v, v_second))) != 0;
        }
        if len >= 8 {
            let lo = _mm_loadl_epi64(ptr.cast::<__m128i>());
            let hi = _mm_loadl_epi64(ptr.add(len - 8).cast::<__m128i>());
            let v = _mm_unpacklo_epi64(lo, hi);
            return _mm_movemask_epi8(_mm_or_si128(_mm_cmpeq_epi8(v, v_first), _mm_cmpeq_epi8(v, v_second))) != 0;
        }
        let lo = u64::from(ptr.cast::<u32>().read_unaligned());
        let hi = u64::from(ptr.add(len - 4).cast::<u32>().read_unaligned());
        let v = _mm_cvtsi64_si128((lo | (hi << 32)).cast_signed());
        (_mm_movemask_epi8(_mm_or_si128(_mm_cmpeq_epi8(v, v_first), _mm_cmpeq_epi8(v, v_second))) & 0xff) != 0
    }
}

/// Append `field` enclosed in `quote`, doubling any embedded `quote` bytes.
#[inline(always)]
#[expect(clippy::inline_always, reason = "inlining avoids out-of-line call overhead on short quoted fields")]
#[cfg_attr(
    target_arch = "x86_64",
    expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )
)]
pub fn append_quoted_double(bytes: &mut Vec<u8>, quote: u8, field: &[u8]) {
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    {
        let flen = field.len();
        if flen <= 16 {
            let start = bytes.len();
            let src = field.as_ptr();
            // SAFETY: `flen <= 16` and SSE2 is guaranteed on x86_64.
            if !unsafe { short_has_byte1_sse2(src, flen, quote) } {
                let needed = flen + 2;
                if bytes.capacity() - start < needed {
                    bytes.reserve(needed);
                }
                // SAFETY: capacity >= `start + flen + 2`, non-overlapping `src` and `dst`.
                unsafe {
                    let dst = bytes.as_mut_ptr().add(start);
                    dst.write(quote);
                    copy_short_nonoverlapping(src, dst.add(1), flen);
                    dst.add(1 + flen).write(quote);
                    bytes.set_len(start + needed);
                }
                return;
            }
            let max_needed = flen * 2 + 2;
            if bytes.capacity() - start < max_needed {
                bytes.reserve(max_needed);
            }
            // SAFETY: capacity >= `start + flen * 2 + 2`, worst-case every byte is doubled.
            unsafe {
                let base = bytes.as_mut_ptr();
                let mut dst = base.add(start);
                dst.write(quote);
                dst = dst.add(1);
                let mut i = 0;
                while i < flen {
                    let b = *src.add(i);
                    dst.write(b);
                    dst = dst.add(1);
                    if b == quote {
                        dst.write(quote);
                        dst = dst.add(1);
                    }
                    i += 1;
                }
                dst.write(quote);
                bytes.set_len(dst.add(1).offset_from(base).cast_unsigned());
            }
            return;
        }
    }
    append_quoted_double_wide(bytes, quote, field);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn append_quoted_double_avx2(bytes: &mut Vec<u8>, quote: u8, field: &[u8]) {
    // SAFETY: AVX2 is enabled by this function's target_feature and caller
    // reserved `field.len() + 2` spare bytes.
    unsafe { append_quoted_double_avx2_inner(bytes, quote, field) };
}

#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
#[expect(
    clippy::cast_ptr_alignment,
    reason = "AVX2/SSE2 unaligned loads and stores accept arbitrary byte pointers"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
#[expect(
    clippy::too_many_lines,
    reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
)]
unsafe fn append_quoted_double_avx2_inner(bytes: &mut Vec<u8>, quote: u8, field: &[u8]) {
    use core::arch::x86_64::{__m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8, _mm_storeu_si128};
    let flen = field.len();
    let start = bytes.len();
    let vq = _mm256_set1_epi8(quote.cast_signed());
    let src = field.as_ptr();
    // SAFETY: Caller reserved at least `flen + 2` spare bytes past `start`, which
    // covers the opening and closing quotes plus one-to-one copies of quote-free
    // blocks. Loop-boundary invariant: `dst` points to the next writable byte,
    // `cap_end` matches `bytes.as_mut_ptr().add(bytes.capacity())`, and every
    // write before the next growth fits within `cap_end - dst`. Whenever a
    // quote-containing block or the tail can expand beyond the one-to-one
    // reservation, the kernel commits the initialized prefix via `set_len`,
    // calls `reserve` for the worst-case remaining expansion, and refreshes
    // `dst` (and `cap_end` inside the vector loops) before continuing.
    unsafe {
        let mut dst = bytes.as_mut_ptr().add(start);
        let mut cap_end = bytes.as_mut_ptr().add(bytes.capacity());
        dst.write(quote);
        dst = dst.add(1);
        let mut i = 0usize;

        while i + 256 <= flen {
            let v0 = _mm256_loadu_si256(src.add(i).cast::<__m256i>());
            let v1 = _mm256_loadu_si256(src.add(i + 32).cast::<__m256i>());
            let v2 = _mm256_loadu_si256(src.add(i + 64).cast::<__m256i>());
            let v3 = _mm256_loadu_si256(src.add(i + 96).cast::<__m256i>());
            let v4 = _mm256_loadu_si256(src.add(i + 128).cast::<__m256i>());
            let v5 = _mm256_loadu_si256(src.add(i + 160).cast::<__m256i>());
            let v6 = _mm256_loadu_si256(src.add(i + 192).cast::<__m256i>());
            let v7 = _mm256_loadu_si256(src.add(i + 224).cast::<__m256i>());
            let a0 = _mm256_or_si256(
                _mm256_or_si256(_mm256_cmpeq_epi8(v0, vq), _mm256_cmpeq_epi8(v1, vq)),
                _mm256_or_si256(_mm256_cmpeq_epi8(v2, vq), _mm256_cmpeq_epi8(v3, vq)),
            );
            let a1 = _mm256_or_si256(
                _mm256_or_si256(_mm256_cmpeq_epi8(v4, vq), _mm256_cmpeq_epi8(v5, vq)),
                _mm256_or_si256(_mm256_cmpeq_epi8(v6, vq), _mm256_cmpeq_epi8(v7, vq)),
            );
            let any = _mm256_or_si256(a0, a1);
            if _mm256_testz_si256(any, any) == 0 {
                if _mm256_testz_si256(a0, a0) != 0 {
                    _mm256_storeu_si256(dst.cast::<__m256i>(), v0);
                    _mm256_storeu_si256(dst.add(32).cast::<__m256i>(), v1);
                    _mm256_storeu_si256(dst.add(64).cast::<__m256i>(), v2);
                    _mm256_storeu_si256(dst.add(96).cast::<__m256i>(), v3);
                    dst = dst.add(128);
                    i += 128;
                }
                break;
            }
            _mm256_storeu_si256(dst.cast::<__m256i>(), v0);
            _mm256_storeu_si256(dst.add(32).cast::<__m256i>(), v1);
            _mm256_storeu_si256(dst.add(64).cast::<__m256i>(), v2);
            _mm256_storeu_si256(dst.add(96).cast::<__m256i>(), v3);
            _mm256_storeu_si256(dst.add(128).cast::<__m256i>(), v4);
            _mm256_storeu_si256(dst.add(160).cast::<__m256i>(), v5);
            _mm256_storeu_si256(dst.add(192).cast::<__m256i>(), v6);
            _mm256_storeu_si256(dst.add(224).cast::<__m256i>(), v7);
            dst = dst.add(256);
            i += 256;
        }

        while i + 128 <= flen {
            let v0 = _mm256_loadu_si256(src.add(i).cast::<__m256i>());
            let v1 = _mm256_loadu_si256(src.add(i + 32).cast::<__m256i>());
            let v2 = _mm256_loadu_si256(src.add(i + 64).cast::<__m256i>());
            let v3 = _mm256_loadu_si256(src.add(i + 96).cast::<__m256i>());
            let q0 = _mm256_cmpeq_epi8(v0, vq);
            let q1 = _mm256_cmpeq_epi8(v1, vq);
            let q2 = _mm256_cmpeq_epi8(v2, vq);
            let q3 = _mm256_cmpeq_epi8(v3, vq);
            let any = _mm256_or_si256(_mm256_or_si256(q0, q1), _mm256_or_si256(q2, q3));
            if _mm256_testz_si256(any, any) == 0 {
                break;
            }
            _mm256_storeu_si256(dst.cast::<__m256i>(), v0);
            _mm256_storeu_si256(dst.add(32).cast::<__m256i>(), v1);
            _mm256_storeu_si256(dst.add(64).cast::<__m256i>(), v2);
            _mm256_storeu_si256(dst.add(96).cast::<__m256i>(), v3);
            dst = dst.add(128);
            i += 128;
        }

        while i + 32 <= flen {
            let v = _mm256_loadu_si256(src.add(i).cast::<__m256i>());
            let mut mask = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, vq)).cast_unsigned();
            if mask == 0 {
                _mm256_storeu_si256(dst.cast::<__m256i>(), v);
                dst = dst.add(32);
            } else if mask.is_power_of_two() {
                let req = (flen - i) + 2;
                if cap_end.offset_from_unsigned(dst) < req {
                    let written = dst.offset_from_unsigned(bytes.as_ptr());
                    bytes.set_len(written);
                    bytes.reserve(req);
                    dst = bytes.as_mut_ptr().add(written);
                    cap_end = bytes.as_mut_ptr().add(bytes.capacity());
                }
                _mm256_storeu_si256(dst.cast::<__m256i>(), v);
                let bit = mask.trailing_zeros() as usize;
                if bit == 31 {
                    dst.add(32).write(quote);
                } else {
                    copy_short_nonoverlapping(src.add(i + bit), dst.add(bit + 1), 32 - bit);
                }
                dst = dst.add(33);
            } else {
                let extras = mask.count_ones() as usize;
                let req = (flen - i) + extras + 1;
                if cap_end.offset_from_unsigned(dst) < req {
                    let written = dst.offset_from_unsigned(bytes.as_ptr());
                    bytes.set_len(written);
                    bytes.reserve(req);
                    dst = bytes.as_mut_ptr().add(written);
                    cap_end = bytes.as_mut_ptr().add(bytes.capacity());
                }
                let mut pos = 0usize;
                while mask != 0 {
                    let bit = mask.trailing_zeros() as usize;
                    let span = bit - pos;
                    if span > 0 {
                        copy_short_nonoverlapping(src.add(i + pos), dst, span);
                        dst = dst.add(span);
                    }
                    dst.write(quote);
                    dst.add(1).write(quote);
                    dst = dst.add(2);
                    pos = bit + 1;
                    mask &= mask - 1;
                }
                let rem = 32 - pos;
                if rem > 0 {
                    copy_short_nonoverlapping(src.add(i + pos), dst, rem);
                    dst = dst.add(rem);
                }
            }
            i += 32;
        }

        let tail = flen - i;
        if tail > 0 {
            let req = tail * 2 + 1;
            if cap_end.offset_from_unsigned(dst) < req {
                let written = dst.offset_from_unsigned(bytes.as_ptr());
                bytes.set_len(written);
                bytes.reserve(req);
                dst = bytes.as_mut_ptr().add(written);
            }
            let vq16 = _mm_set1_epi8(quote.cast_signed());
            let mut j = 0usize;
            while j + 16 <= tail {
                let v = _mm_loadu_si128(src.add(i + j).cast::<__m128i>());
                let mut mask = _mm_movemask_epi8(_mm_cmpeq_epi8(v, vq16)).cast_unsigned();
                if mask == 0 {
                    _mm_storeu_si128(dst.cast::<__m128i>(), v);
                    dst = dst.add(16);
                } else {
                    let mut pos = 0usize;
                    while mask != 0 {
                        let bit = mask.trailing_zeros() as usize;
                        let span = bit - pos;
                        copy_short_nonoverlapping(src.add(i + j + pos), dst, span);
                        dst = dst.add(span);
                        dst.write(quote);
                        dst.add(1).write(quote);
                        dst = dst.add(2);
                        pos = bit + 1;
                        mask &= mask - 1;
                    }
                    let rem = 16 - pos;
                    if rem > 0 {
                        copy_short_nonoverlapping(src.add(i + j + pos), dst, rem);
                        dst = dst.add(rem);
                    }
                }
                j += 16;
            }
            let rem = tail - j;
            if rem > 0 {
                if short_has_byte1_sse2(src.add(i + j), rem, quote) {
                    let mut k = 0usize;
                    while k < rem {
                        let b = *src.add(i + j + k);
                        dst.write(b);
                        dst = dst.add(1);
                        if b == quote {
                            dst.write(quote);
                            dst = dst.add(1);
                        }
                        k += 1;
                    }
                } else {
                    copy_short_nonoverlapping(src.add(i + j), dst, rem);
                    dst = dst.add(rem);
                }
            }
        }
        dst.write(quote);
        bytes.set_len(dst.add(1).offset_from_unsigned(bytes.as_ptr()));
    }
}

#[inline(never)]
#[cfg_attr(
    all(target_arch = "x86_64", target_feature = "sse2"),
    expect(
        clippy::cast_ptr_alignment,
        reason = "SSE2 unaligned loads and stores accept arbitrary byte pointers"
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
fn append_quoted_double_wide(bytes: &mut Vec<u8>, quote: u8, field: &[u8]) {
    let flen = field.len();
    let start = bytes.len();
    let needed = flen + 2;
    // #[gamma::skip(cond.always_true, relational.lt_to_le, reason = "reserve(needed) is a no-op when the existing spare capacity already covers needed")]
    if bytes.capacity() - start < needed {
        bytes.reserve(needed);
    }
    #[cfg(target_arch = "x86_64")]
    if flen >= 32 && crate::search::x86_has_all(crate::search::X86_FEAT_AVX2) {
        // SAFETY: AVX2 proved above, and `bytes` has >= `flen + 2` spare bytes.
        unsafe { append_quoted_double_avx2(bytes, quote, field) };
        return;
    }
    // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, relational.gt_to_ge, relational.gt_to_lt, literal.int_decrement, literal.int_increment, literal.int_to_one, literal.int_to_zero, reason = "both branches accept every field length: find1-based escaping and the capacity-checked block/tail loop emit the same quoted bytes")]
    if flen > 64 {
        if let Some(first_at) = crate::search::find1(quote, field) {
            // SAFETY: capacity >= `start + flen + 2`; reserve before writing extra quotes.
            unsafe {
                let dst = bytes.as_mut_ptr().add(start);
                dst.write(quote);
                dst.add(1).copy_from_nonoverlapping(field.as_ptr(), first_at);
                bytes.set_len(start + 1 + first_at);
            }
            bytes.extend_from_slice(&[quote, quote]);
            let mut remaining = &field[first_at + 1..];
            while let Some(at) = crate::search::find1(quote, remaining) {
                bytes.extend_from_slice(&remaining[..at]);
                bytes.extend_from_slice(&[quote, quote]);
                // #[gamma::skip(arith.add_to_mul, arith.add_to_sub, literal.int_decrement, stmt.delete_assign, tag = "outofmem", reason = "written by cargo gamma suppress 2026-12-11")]
                remaining = &remaining[at + 1..];
            }
            bytes.extend_from_slice(remaining);
            bytes.push(quote);
            return;
        }
        // SAFETY: `bytes` has capacity for `start + flen + 2`.
        unsafe {
            let dst = bytes.as_mut_ptr().add(start);
            dst.write(quote);
            dst.add(1).copy_from_nonoverlapping(field.as_ptr(), flen);
            dst.add(1 + flen).write(quote);
            bytes.set_len(start + needed);
        }
        return;
    }
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    {
        use core::arch::x86_64::{__m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8, _mm_storeu_si128};
        // SAFETY: SSE2 is guaranteed on x86_64; capacity is checked before every write.
        unsafe {
            let vq = _mm_set1_epi8(quote.cast_signed());
            let src = field.as_ptr();
            let mut dst = bytes.as_mut_ptr().add(start);
            let mut cap_end = bytes.as_mut_ptr().add(bytes.capacity());
            dst.write(quote);
            dst = dst.add(1);
            let mut i = 0usize;
            while i + 16 <= flen {
                let v = _mm_loadu_si128(src.add(i).cast::<__m128i>());
                let mut mask = _mm_movemask_epi8(_mm_cmpeq_epi8(v, vq)).cast_unsigned();
                if mask == 0 {
                    assert!(
                        cap_end.offset_from(dst).cast_unsigned() > flen - i,
                        "quoted blocks reserve the raw suffix and closing quote"
                    );
                    _mm_storeu_si128(dst.cast::<__m128i>(), v);
                    dst = dst.add(16);
                } else {
                    let extras = mask.count_ones() as usize;
                    let req = (flen - i) + extras + 1;
                    if cap_end.offset_from(dst).cast_unsigned() < req {
                        let written = dst.offset_from(bytes.as_ptr()).cast_unsigned();
                        bytes.set_len(written);
                        bytes.reserve(req);
                        dst = bytes.as_mut_ptr().add(written);
                        cap_end = bytes.as_mut_ptr().add(bytes.capacity());
                    }
                    let mut pos = 0usize;
                    while mask != 0 {
                        let bit = mask.trailing_zeros() as usize;
                        let span = bit - pos;
                        copy_short_nonoverlapping(src.add(i + pos), dst, span);
                        dst = dst.add(span);
                        dst.write(quote);
                        dst.add(1).write(quote);
                        dst = dst.add(2);
                        pos = bit + 1;
                        mask &= mask - 1;
                    }
                    let rem = 16 - pos;
                    if rem > 0 {
                        copy_short_nonoverlapping(src.add(i + pos), dst, rem);
                        dst = dst.add(rem);
                    }
                }
                i += 16;
            }
            let tail = flen - i;
            if tail > 0 {
                let req = tail * 2 + 1;
                if cap_end.offset_from(dst).cast_unsigned() < req {
                    let written = dst.offset_from(bytes.as_ptr()).cast_unsigned();
                    bytes.set_len(written);
                    bytes.reserve(req);
                    dst = bytes.as_mut_ptr().add(written);
                }
                if short_has_byte1_sse2(src.add(i), tail, quote) {
                    let mut j = 0;
                    while j < tail {
                        let b = *src.add(i + j);
                        dst.write(b);
                        dst = dst.add(1);
                        if b == quote {
                            dst.write(quote);
                            dst = dst.add(1);
                        }
                        j += 1;
                    }
                } else {
                    copy_short_nonoverlapping(src.add(i), dst, tail);
                    dst = dst.add(tail);
                }
            }
            dst.write(quote);
            bytes.set_len(dst.add(1).offset_from(bytes.as_ptr()).cast_unsigned());
        }
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
    {
        if let Some(first_at) = crate::search::find1(quote, field) {
            bytes.push(quote);
            bytes.extend_from_slice(&field[..first_at]);
            bytes.extend_from_slice(&[quote, quote]);
            let mut remaining = &field[first_at + 1..];
            while let Some(at) = crate::search::find1(quote, remaining) {
                bytes.extend_from_slice(&remaining[..at]);
                bytes.extend_from_slice(&[quote, quote]);
                // #[gamma::skip(arith.add_to_mul, literal.int_decrement, stmt.delete_assign, tag = "outofmem", reason = "written by cargo gamma suppress 2026-12-11")]
                remaining = &remaining[at + 1..];
            }
            bytes.extend_from_slice(remaining);
            bytes.push(quote);
            return;
        }
        // SAFETY: `bytes` has capacity for `start + flen + 2`.
        unsafe {
            let dst = bytes.as_mut_ptr().add(start);
            dst.write(quote);
            copy_short_nonoverlapping(field.as_ptr(), dst.add(1), flen);
            dst.add(1 + flen).write(quote);
            bytes.set_len(start + needed);
        }
    }
}

/// Append `field` enclosed in `quote`, escaping embedded `quote` and `escape`
/// bytes by prefixing `escape`.
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "inlining avoids out-of-line call overhead on short escaped fields"
)]
#[cfg_attr(
    target_arch = "x86_64",
    expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )
)]
pub fn append_quoted_escape(bytes: &mut Vec<u8>, quote: u8, escape: u8, field: &[u8]) {
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    {
        let flen = field.len();
        if flen <= 16 {
            let start = bytes.len();
            let src = field.as_ptr();
            // SAFETY: `flen <= 16` and SSE2 is guaranteed on x86_64.
            if !unsafe { short_has_byte2_sse2(src, flen, quote, escape) } {
                let needed = flen + 2;
                if bytes.capacity() - start < needed {
                    bytes.reserve(needed);
                }
                // SAFETY: capacity >= `start + flen + 2`.
                unsafe {
                    let dst = bytes.as_mut_ptr().add(start);
                    dst.write(quote);
                    copy_short_nonoverlapping(src, dst.add(1), flen);
                    dst.add(1 + flen).write(quote);
                    bytes.set_len(start + needed);
                }
                return;
            }
            let max_needed = flen * 2 + 2;
            if bytes.capacity() - start < max_needed {
                bytes.reserve(max_needed);
            }
            // SAFETY: capacity >= `start + flen * 2 + 2`.
            unsafe {
                let base = bytes.as_mut_ptr();
                let mut dst = base.add(start);
                dst.write(quote);
                dst = dst.add(1);
                let mut i = 0;
                while i < flen {
                    let b = *src.add(i);
                    if b == quote || b == escape {
                        dst.write(escape);
                        dst = dst.add(1);
                    }
                    dst.write(b);
                    dst = dst.add(1);
                    i += 1;
                }
                dst.write(quote);
                bytes.set_len(dst.add(1).offset_from(base).cast_unsigned());
            }
            return;
        }
    }
    append_quoted_escape_wide(bytes, quote, escape, field);
}

#[inline(never)]
#[cfg_attr(
    all(target_arch = "x86_64", target_feature = "sse2"),
    expect(
        clippy::cast_ptr_alignment,
        reason = "SSE2 unaligned loads and stores accept arbitrary byte pointers"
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
fn append_quoted_escape_wide(bytes: &mut Vec<u8>, quote: u8, escape: u8, field: &[u8]) {
    let flen = field.len();
    let start = bytes.len();
    let needed = flen + 2;
    // #[gamma::skip(cond.always_true, relational.lt_to_le, reason = "reserve(needed) is a no-op when the existing spare capacity already covers needed")]
    if bytes.capacity() - start < needed {
        bytes.reserve(needed);
    }
    // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, relational.gt_to_ge, relational.gt_to_lt, literal.int_decrement, literal.int_increment, literal.int_to_one, literal.int_to_zero, reason = "both branches accept every field length: find2-based escaping and the capacity-checked block/tail loop emit the same escaped bytes")]
    if flen > 64 {
        if let Some(first_at) = crate::search::find2(quote, escape, field) {
            // SAFETY: capacity >= `start + flen + 2`.
            unsafe {
                let dst = bytes.as_mut_ptr().add(start);
                dst.write(quote);
                dst.add(1).copy_from_nonoverlapping(field.as_ptr(), first_at);
                bytes.set_len(start + 1 + first_at);
            }
            bytes.extend_from_slice(&[escape, field[first_at]]);
            let mut remaining = &field[first_at + 1..];
            while let Some(at) = crate::search::find2(quote, escape, remaining) {
                bytes.extend_from_slice(&remaining[..at]);
                bytes.extend_from_slice(&[escape, remaining[at]]);
                // #[gamma::skip(arith.add_to_mul, literal.int_decrement, stmt.delete_assign, tag = "outofmem", reason = "written by cargo gamma suppress 2026-12-11")]
                remaining = &remaining[at + 1..];
            }
            bytes.extend_from_slice(remaining);
            bytes.push(quote);
            return;
        }
        // SAFETY: `bytes` has capacity for `start + flen + 2`.
        unsafe {
            let dst = bytes.as_mut_ptr().add(start);
            dst.write(quote);
            dst.add(1).copy_from_nonoverlapping(field.as_ptr(), flen);
            dst.add(1 + flen).write(quote);
            bytes.set_len(start + needed);
        }
        return;
    }
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    {
        use core::arch::x86_64::{
            __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128, _mm_set1_epi8, _mm_storeu_si128,
        };
        // SAFETY: SSE2 is guaranteed on x86_64; capacity is checked before every write.
        unsafe {
            let vq = _mm_set1_epi8(quote.cast_signed());
            let ve = _mm_set1_epi8(escape.cast_signed());
            let src = field.as_ptr();
            let mut dst = bytes.as_mut_ptr().add(start);
            let mut cap_end = bytes.as_mut_ptr().add(bytes.capacity());
            dst.write(quote);
            dst = dst.add(1);
            let mut i = 0usize;
            while i + 16 <= flen {
                let v = _mm_loadu_si128(src.add(i).cast::<__m128i>());
                let eq = _mm_or_si128(_mm_cmpeq_epi8(v, vq), _mm_cmpeq_epi8(v, ve));
                let mut mask = _mm_movemask_epi8(eq).cast_unsigned();
                if mask == 0 {
                    assert!(
                        cap_end.offset_from(dst).cast_unsigned() > flen - i,
                        "quoted blocks reserve the raw suffix and closing quote"
                    );
                    _mm_storeu_si128(dst.cast::<__m128i>(), v);
                    dst = dst.add(16);
                } else {
                    let extras = mask.count_ones() as usize;
                    let req = (flen - i) + extras + 1;
                    if cap_end.offset_from(dst).cast_unsigned() < req {
                        let written = dst.offset_from(bytes.as_ptr()).cast_unsigned();
                        bytes.set_len(written);
                        bytes.reserve(req);
                        dst = bytes.as_mut_ptr().add(written);
                        cap_end = bytes.as_mut_ptr().add(bytes.capacity());
                    }
                    let mut pos = 0usize;
                    while mask != 0 {
                        let bit = mask.trailing_zeros() as usize;
                        let span = bit - pos;
                        copy_short_nonoverlapping(src.add(i + pos), dst, span);
                        dst = dst.add(span);
                        dst.write(escape);
                        dst.add(1).write(*src.add(i + bit));
                        dst = dst.add(2);
                        pos = bit + 1;
                        mask &= mask - 1;
                    }
                    let rem = 16 - pos;
                    if rem > 0 {
                        copy_short_nonoverlapping(src.add(i + pos), dst, rem);
                        dst = dst.add(rem);
                    }
                }
                i += 16;
            }
            let tail = flen - i;
            if tail > 0 {
                let req = tail * 2 + 1;
                if cap_end.offset_from(dst).cast_unsigned() < req {
                    let written = dst.offset_from(bytes.as_ptr()).cast_unsigned();
                    bytes.set_len(written);
                    bytes.reserve(req);
                    dst = bytes.as_mut_ptr().add(written);
                }
                if short_has_byte2_sse2(src.add(i), tail, quote, escape) {
                    let mut j = 0;
                    while j < tail {
                        let b = *src.add(i + j);
                        if b == quote || b == escape {
                            dst.write(escape);
                            dst = dst.add(1);
                        }
                        dst.write(b);
                        dst = dst.add(1);
                        j += 1;
                    }
                } else {
                    copy_short_nonoverlapping(src.add(i), dst, tail);
                    dst = dst.add(tail);
                }
            }
            dst.write(quote);
            bytes.set_len(dst.add(1).offset_from(bytes.as_ptr()).cast_unsigned());
        }
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
    {
        if let Some(first_at) = crate::search::find2(quote, escape, field) {
            bytes.push(quote);
            bytes.extend_from_slice(&field[..first_at]);
            bytes.extend_from_slice(&[escape, field[first_at]]);
            let mut remaining = &field[first_at + 1..];
            while let Some(at) = crate::search::find2(quote, escape, remaining) {
                bytes.extend_from_slice(&remaining[..at]);
                bytes.extend_from_slice(&[escape, remaining[at]]);
                // #[gamma::skip(arith.add_to_mul, literal.int_decrement, stmt.delete_assign, tag = "outofmem", reason = "written by cargo gamma suppress 2026-12-11")]
                remaining = &remaining[at + 1..];
            }
            bytes.extend_from_slice(remaining);
            bytes.push(quote);
            return;
        }
        // SAFETY: `bytes` has capacity for `start + flen + 2`.
        unsafe {
            let dst = bytes.as_mut_ptr().add(start);
            dst.write(quote);
            copy_short_nonoverlapping(field.as_ptr(), dst.add(1), flen);
            dst.add(1 + flen).write(quote);
            bytes.set_len(start + needed);
        }
    }
}

/// Map one byte to its escaped replacement under unquoted escaping, or `None`
/// when it is written verbatim.
#[inline(always)]
#[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
const fn unquoted_escaped_byte(byte: u8, delimiter: u8, quote: u8, ending: u8, escape_cr: bool, escape: u8, mysql: bool) -> Option<u8> {
    if mysql {
        match byte {
            0 => return Some(b'0'),
            b'\x08' => return Some(b'b'),
            b'\n' => return Some(b'n'),
            b'\r' => return Some(b'r'),
            b'\t' => return Some(b't'),
            b'\x1A' => return Some(b'Z'),
            _ => {}
        }
    }
    if byte == escape || byte == delimiter || byte == ending || byte == quote || (escape_cr && byte == b'\r') {
        Some(byte)
    } else {
        None
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi1")]
#[expect(
    clippy::cast_ptr_alignment,
    reason = "AVX2 unaligned loads and stores accept arbitrary byte pointers"
)]
#[expect(
    clippy::too_many_arguments,
    reason = "hot-path escaping parameters are passed directly in registers"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
#[expect(
    clippy::too_many_lines,
    reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
)]
unsafe fn append_unquoted_escaped_avx2(
    bytes: &mut Vec<u8>,
    delimiter: u8,
    quote: u8,
    ending: u8,
    escape_cr: bool,
    escape: u8,
    mysql: bool,
    field: &[u8],
) {
    use core::arch::x86_64::_mm256_min_epu8;

    let flen = field.len();
    let start = bytes.len();
    let src = field.as_ptr();
    let v_esc = _mm256_set1_epi8(escape.cast_signed());
    let v_del = _mm256_set1_epi8(delimiter.cast_signed());
    let v_end = _mm256_set1_epi8(ending.cast_signed());
    let v_quo = _mm256_set1_epi8(quote.cast_signed());
    let v_cr = _mm256_set1_epi8(if escape_cr { b'\r' } else { escape }.cast_signed());
    let v_ctrl_max = _mm256_set1_epi8(0x1Ai8);

    if bytes.capacity() - start < flen {
        bytes.reserve(flen);
    }
    // SAFETY: AVX2 and BMI1 are verified by the caller; capacity >= `start + flen`
    // and every block or tail write checks remaining capacity before storing.
    unsafe {
        let mut dst = bytes.as_mut_ptr().add(start);
        let mut cap_end = bytes.as_mut_ptr().add(bytes.capacity());
        let mut i = 0usize;
        while i + 32 <= flen {
            let v = _mm256_loadu_si256(src.add(i).cast::<__m256i>());
            let eq0 = _mm256_or_si256(_mm256_cmpeq_epi8(v, v_esc), _mm256_cmpeq_epi8(v, v_del));
            let eq1 = _mm256_or_si256(_mm256_cmpeq_epi8(v, v_end), _mm256_cmpeq_epi8(v, v_quo));
            let mut eq = _mm256_or_si256(eq0, eq1);
            if mysql {
                let ctrl = _mm256_cmpeq_epi8(_mm256_min_epu8(v, v_ctrl_max), v);
                eq = _mm256_or_si256(eq, ctrl);
            } else if escape_cr {
                eq = _mm256_or_si256(eq, _mm256_cmpeq_epi8(v, v_cr));
            }
            let mut mask = _mm256_movemask_epi8(eq).cast_unsigned();
            if mask == 0 {
                if cap_end.offset_from(dst).cast_unsigned() < 32 {
                    let written = dst.offset_from(bytes.as_ptr()).cast_unsigned();
                    bytes.set_len(written);
                    bytes.reserve((flen - i).max(64));
                    dst = bytes.as_mut_ptr().add(written);
                    cap_end = bytes.as_mut_ptr().add(bytes.capacity());
                }
                _mm256_storeu_si256(dst.cast::<__m256i>(), v);
                dst = dst.add(32);
            } else {
                if cap_end.offset_from(dst).cast_unsigned() < 64 {
                    let written = dst.offset_from(bytes.as_ptr()).cast_unsigned();
                    bytes.set_len(written);
                    bytes.reserve(((flen - i) + 64).max(64));
                    dst = bytes.as_mut_ptr().add(written);
                    cap_end = bytes.as_mut_ptr().add(bytes.capacity());
                }
                let chunk_src = src.add(i);
                let mut pos = 0usize;
                if mysql {
                    while mask != 0 {
                        let bit = mask.trailing_zeros() as usize;
                        let b = *chunk_src.add(bit);
                        if let Some(mapped) = unquoted_escaped_byte(b, delimiter, quote, ending, escape_cr, escape, true) {
                            let run = bit - pos;
                            copy_short_nonoverlapping(chunk_src.add(pos), dst, run);
                            dst = dst.add(run);
                            dst.write(escape);
                            dst.add(1).write(mapped);
                            dst = dst.add(2);
                            pos = bit + 1;
                        }
                        mask &= mask - 1;
                    }
                } else {
                    while mask != 0 {
                        let bit = mask.trailing_zeros() as usize;
                        let run = bit - pos;
                        copy_short_nonoverlapping(chunk_src.add(pos), dst, run);
                        dst = dst.add(run);
                        dst.write(escape);
                        dst.add(1).write(*chunk_src.add(bit));
                        dst = dst.add(2);
                        pos = bit + 1;
                        mask &= mask - 1;
                    }
                }
                let rem = 32 - pos;
                if rem > 0 {
                    copy_short_nonoverlapping(chunk_src.add(pos), dst, rem);
                    dst = dst.add(rem);
                }
            }
            i += 32;
        }
        let tail = flen - i;
        if tail > 0 {
            if cap_end.offset_from(dst).cast_unsigned() < tail * 2 {
                let written = dst.offset_from(bytes.as_ptr()).cast_unsigned();
                bytes.set_len(written);
                bytes.reserve(tail * 2);
                dst = bytes.as_mut_ptr().add(written);
            }
            let mut j = i;
            while j < flen {
                let b = *src.add(j);
                if let Some(mapped) = unquoted_escaped_byte(b, delimiter, quote, ending, escape_cr, escape, mysql) {
                    dst.write(escape);
                    dst.add(1).write(mapped);
                    dst = dst.add(2);
                } else {
                    dst.write(b);
                    dst = dst.add(1);
                }
                j += 1;
            }
        }
        bytes.set_len(dst.offset_from(bytes.as_ptr()).cast_unsigned());
    }
}

/// Append `field` with unquoted standard or `MySQL` escaping.
///
/// Uses SIMD bulk copying for plain runs and direct raw-pointer writes for
/// escaped bytes on supported targets.
#[inline]
#[expect(
    clippy::too_many_arguments,
    reason = "hot-path escaping parameters are passed directly in registers"
)]
#[cfg_attr(
    all(target_arch = "x86_64", target_feature = "sse2"),
    expect(
        clippy::cast_ptr_alignment,
        reason = "SSE2 unaligned loads and stores accept arbitrary byte pointers"
    )
)]
#[cfg_attr(
    all(target_arch = "x86_64", target_feature = "sse2"),
    expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )
)]
#[expect(
    clippy::too_many_lines,
    reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
)]
pub fn append_unquoted_escaped(
    bytes: &mut Vec<u8>,
    delimiter: u8,
    quote: u8,
    ending: u8,
    escape_cr: bool,
    escape: u8,
    mysql: bool,
    field: &[u8],
) {
    let flen = field.len();
    // #[gamma::skip(cond.always_false, reason = "an empty field executes zero scalar/vector iterations and a zero-byte tail append, leaving the output unchanged")]
    if flen == 0 {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    if flen >= 64 && crate::search::x86_has_all(crate::search::X86_FEAT_AVX2 | crate::search::X86_FEAT_BMI1) {
        // SAFETY: `x86_has_all` verified AVX2 and BMI1 support.
        unsafe {
            append_unquoted_escaped_avx2(bytes, delimiter, quote, ending, escape_cr, escape, mysql, field);
        }
        return;
    }
    let start = bytes.len();
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    {
        use core::arch::x86_64::{
            __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_min_epu8, _mm_movemask_epi8, _mm_or_si128, _mm_set1_epi8, _mm_storeu_si128,
        };
        let src = field.as_ptr();
        if flen < 16 {
            let max_needed = flen * 2;
            if bytes.capacity() - start < max_needed {
                bytes.reserve(max_needed);
            }
            // SAFETY: capacity >= `start + flen * 2`.
            unsafe {
                let mut dst = bytes.as_mut_ptr().add(start);
                let mut j = 0usize;
                while j < flen {
                    let b = *src.add(j);
                    if let Some(mapped) = unquoted_escaped_byte(b, delimiter, quote, ending, escape_cr, escape, mysql) {
                        dst.write(escape);
                        dst.add(1).write(mapped);
                        dst = dst.add(2);
                    } else {
                        dst.write(b);
                        dst = dst.add(1);
                    }
                    j += 1;
                }
                bytes.set_len(dst.offset_from(bytes.as_ptr()).cast_unsigned());
            }
            return;
        }
        if bytes.capacity() - start < flen {
            bytes.reserve(flen);
        }
        // SAFETY: SSE2 is guaranteed on x86_64; capacity >= `start + flen` and
        // every block or tail write checks remaining capacity before storing.
        unsafe {
            let v_esc = _mm_set1_epi8(escape.cast_signed());
            let v_del = _mm_set1_epi8(delimiter.cast_signed());
            let v_end = _mm_set1_epi8(ending.cast_signed());
            let v_quo = _mm_set1_epi8(quote.cast_signed());
            let v_cr = _mm_set1_epi8(if escape_cr { b'\r' } else { escape }.cast_signed());
            let v_ctrl_max = _mm_set1_epi8(0x1Ai8);
            let mut dst = bytes.as_mut_ptr().add(start);
            let mut cap_end = bytes.as_mut_ptr().add(bytes.capacity());
            let mut i = 0usize;
            while i + 16 <= flen {
                let v = _mm_loadu_si128(src.add(i).cast::<__m128i>());
                let eq0 = _mm_or_si128(_mm_cmpeq_epi8(v, v_esc), _mm_cmpeq_epi8(v, v_del));
                let eq1 = _mm_or_si128(_mm_cmpeq_epi8(v, v_end), _mm_cmpeq_epi8(v, v_quo));
                let mut eq = _mm_or_si128(eq0, eq1);
                if mysql {
                    let ctrl = _mm_cmpeq_epi8(_mm_min_epu8(v, v_ctrl_max), v);
                    eq = _mm_or_si128(eq, ctrl);
                } else if escape_cr {
                    eq = _mm_or_si128(eq, _mm_cmpeq_epi8(v, v_cr));
                }
                let mut mask = _mm_movemask_epi8(eq).cast_unsigned();
                if mask == 0 {
                    if cap_end.offset_from(dst).cast_unsigned() < 16 {
                        let written = dst.offset_from(bytes.as_ptr()).cast_unsigned();
                        bytes.set_len(written);
                        bytes.reserve((flen - i).max(32));
                        dst = bytes.as_mut_ptr().add(written);
                        cap_end = bytes.as_mut_ptr().add(bytes.capacity());
                    }
                    _mm_storeu_si128(dst.cast::<__m128i>(), v);
                    dst = dst.add(16);
                } else {
                    if cap_end.offset_from(dst).cast_unsigned() < 32 {
                        let written = dst.offset_from(bytes.as_ptr()).cast_unsigned();
                        bytes.set_len(written);
                        bytes.reserve(((flen - i) + 32).max(32));
                        dst = bytes.as_mut_ptr().add(written);
                        cap_end = bytes.as_mut_ptr().add(bytes.capacity());
                    }
                    let chunk_src = src.add(i);
                    let mut pos = 0usize;
                    if mysql {
                        while mask != 0 {
                            let bit = mask.trailing_zeros() as usize;
                            let b = *chunk_src.add(bit);
                            if let Some(mapped) = unquoted_escaped_byte(b, delimiter, quote, ending, escape_cr, escape, true) {
                                let run = bit - pos;
                                copy_short_nonoverlapping(chunk_src.add(pos), dst, run);
                                dst = dst.add(run);
                                dst.write(escape);
                                dst.add(1).write(mapped);
                                dst = dst.add(2);
                                pos = bit + 1;
                            }
                            mask &= mask - 1;
                        }
                    } else {
                        while mask != 0 {
                            let bit = mask.trailing_zeros() as usize;
                            let run = bit - pos;
                            copy_short_nonoverlapping(chunk_src.add(pos), dst, run);
                            dst = dst.add(run);
                            dst.write(escape);
                            dst.add(1).write(*chunk_src.add(bit));
                            dst = dst.add(2);
                            pos = bit + 1;
                            mask &= mask - 1;
                        }
                    }
                    let rem = 16 - pos;
                    if rem > 0 {
                        copy_short_nonoverlapping(chunk_src.add(pos), dst, rem);
                        dst = dst.add(rem);
                    }
                }
                i += 16;
            }
            let tail = flen - i;
            if tail > 0 {
                if cap_end.offset_from(dst).cast_unsigned() < tail * 2 {
                    let written = dst.offset_from(bytes.as_ptr()).cast_unsigned();
                    bytes.set_len(written);
                    bytes.reserve(tail * 2);
                    dst = bytes.as_mut_ptr().add(written);
                }
                let mut j = i;
                while j < flen {
                    let b = *src.add(j);
                    if let Some(mapped) = unquoted_escaped_byte(b, delimiter, quote, ending, escape_cr, escape, mysql) {
                        dst.write(escape);
                        dst.add(1).write(mapped);
                        dst = dst.add(2);
                    } else {
                        dst.write(b);
                        dst = dst.add(1);
                    }
                    j += 1;
                }
            }
            bytes.set_len(dst.offset_from(bytes.as_ptr()).cast_unsigned());
        }
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
    {
        // #[gamma::skip(cond.always_true, relational.lt_to_le, tag = "equivalent", reason = "Vec::reserve(flen) does not allocate or change capacity when the existing spare bytes already cover flen")]
        if bytes.capacity() - start < flen {
            bytes.reserve(flen);
        }
        let mut run_start = 0usize;
        for (idx, &b) in field.iter().enumerate() {
            if let Some(mapped) = unquoted_escaped_byte(b, delimiter, quote, ending, escape_cr, escape, mysql) {
                bytes.extend_from_slice(&field[run_start..idx]);
                bytes.push(escape);
                bytes.push(mapped);
                run_start = idx + 1;
            }
        }
        bytes.extend_from_slice(&field[run_start..]);
    }
}

/// Error returned when [`append_csv_record`] cannot reserve enough capacity
/// for the formatted CSV record without overflowing `usize` or exhausting the
/// allocator.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CsvRecordCapacityError;

/// Append a non-empty default-CSV record (`fields` separated by `,`, terminated by `\n`).
///
/// Uses a single pass whenever the buffer already holds spare capacity for short
/// unquoted fields, and exact reservation otherwise.
///
/// # Errors
///
/// Returns [`CsvRecordCapacityError`] without leaving partial record bytes in
/// `bytes` if computing the required capacity overflows `usize` or reservation
/// fails.
#[inline]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
pub fn append_csv_record(bytes: &mut Vec<u8>, fields: &[&[u8]]) -> Result<(), CsvRecordCapacityError> {
    let count = fields.len();
    if count == 0 {
        bytes.try_reserve(1).ok().ok_or(CsvRecordCapacityError)?;
        bytes.push(b'\n');
        return Ok(());
    }
    let start = bytes.len();
    // #[gamma::skip(literal.int_increment, reason = "checked multiplication by 34 only makes the capacity precondition stricter; the general serializer handles every rejected record")]
    if let Some(fast_need) = count.checked_mul(33)
        // #[gamma::skip(relational.ge_to_gt, reason = "at exact spare capacity the general serializer writes the same fields without needing to reserve")]
        && bytes.capacity() - start >= fast_need
    {
        let first = fields[0];
        // #[gamma::skip(logical.and_remove_right, tag = "equivalent", reason = "dropping any byte comparison only creates false-positive BOM candidates; fallback rechecks the full BOM and serializes the same complete fields with identical reservation targets and input-pass counts")]
        let has_bom = first.len() >= 3 && first[0] == 0xEF && first[1] == 0xBB && first[2] == 0xBF;
        // #[gamma::skip(cond.always_false, reason = "skipping this fast path delegates all fields, including BOM handling, to the general serializer")]
        if !has_bom {
            // SAFETY: `bytes` has capacity for at least `start + count * 33`,
            // which covers every field of length `<= 32` plus its delimiter/newline.
            unsafe {
                let base = bytes.as_mut_ptr();
                let mut dst = base.add(start);
                let mut fp = fields.as_ptr();
                let end_fp = fp.add(count);
                while fp < end_fp {
                    let field = *fp;
                    let flen = field.len();
                    #[cfg(test)]
                    if flen <= 32 {
                        let written = dst.offset_from_unsigned(base);
                        assert!(
                            bytes.capacity().saturating_sub(written) > flen,
                            "CSV candidate and separator exceed writable capacity"
                        );
                    }
                    // #[gamma::skip(cond.always_false, relational.le_to_lt, literal.int_decrement, literal.int_to_one, literal.int_to_zero, call.replace_with_default, call_result.default, reason = "rejecting additional fast-path candidates delegates the same complete remaining fields to append_csv_record_from, which overwrites all uncommitted scratch bytes")]
                    if flen <= 32 && try_copy_unquoted_csv_short(field.as_ptr(), dst, flen) {
                        dst.add(flen).write(b',');
                        dst = dst.add(flen + 1);
                        fp = fp.add(1);
                    } else {
                        let done = fp.offset_from_unsigned(fields.as_ptr());
                        bytes.set_len(dst.offset_from_unsigned(base));
                        return append_csv_record_from(bytes, &fields[done..], false, start);
                    }
                }
                dst.sub(1).write(b'\n');
                bytes.set_len(dst.offset_from_unsigned(base));
            }
            return Ok(());
        }
    }
    append_csv_record_from(bytes, fields, true, start)
}

#[inline]
#[cfg_attr(coverage_nightly, coverage(off))]
fn checked_add_or_rollback(lhs: usize, rhs: usize, bytes: &mut Vec<u8>, rollback_len: usize) -> Result<usize, CsvRecordCapacityError> {
    lhs.checked_add(rhs).ok_or_else(|| {
        bytes.truncate(rollback_len);
        CsvRecordCapacityError
    })
}

#[inline]
#[cfg_attr(coverage_nightly, coverage(off))]
fn checked_quoted_upper_or_rollback(flen: usize, bytes: &mut Vec<u8>, rollback_len: usize) -> Result<usize, CsvRecordCapacityError> {
    flen.checked_mul(2).and_then(|n| n.checked_add(3)).ok_or_else(|| {
        bytes.truncate(rollback_len);
        CsvRecordCapacityError
    })
}

#[inline]
#[cfg_attr(coverage_nightly, coverage(off))]
fn try_reserve_or_rollback(bytes: &mut Vec<u8>, additional: usize, rollback_len: usize) -> Result<(), CsvRecordCapacityError> {
    if bytes.try_reserve(additional).is_err() {
        bytes.truncate(rollback_len);
        return Err(CsvRecordCapacityError);
    }
    Ok(())
}

#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn append_csv_record_from(
    bytes: &mut Vec<u8>,
    fields: &[&[u8]],
    check_first_bom: bool,
    rollback_len: usize,
) -> Result<(), CsvRecordCapacityError> {
    let count = fields.len();
    let mut total = count;
    for &field in fields {
        total = checked_add_or_rollback(total, field.len(), bytes, rollback_len)?;
    }
    let start = bytes.len();
    // #[gamma::skip(cond.always_true, relational.lt_to_le, reason = "reserve(total) is a no-op when the existing spare capacity already covers total")]
    if bytes.capacity() - start < total {
        try_reserve_or_rollback(bytes, total, rollback_len)?;
    }
    // SAFETY: `bytes` has capacity for at least `start + total` bytes, which
    // covers every unquoted field plus its separator. On the rare quoted path
    // `set_len` commits all bytes written so far before appending the quoted
    // field, then re-reserves the remaining unquoted length before resuming.
    unsafe {
        let mut dst = bytes.as_mut_ptr().add(start);
        let last_index = count - 1;
        let mut remaining_bytes = total;
        for (i, &field) in fields.iter().enumerate() {
            let flen = field.len();
            remaining_bytes -= flen + 1;
            #[cfg(test)]
            assert!(
                bytes.capacity().saturating_sub(dst.offset_from_unsigned(bytes.as_ptr())) > flen,
                "the raw CSV field and its separator must fit before copying"
            );
            let sep = if i == last_index { b'\n' } else { b',' };
            let bom = check_first_bom && i == 0 && flen >= 3 && field[0] == 0xEF && field[1] == 0xBB && field[2] == 0xBF;
            if !bom {
                #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
                let fused_limit = 32;
                #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
                // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "length sixteen uses the identical scalar contains_any4 plus full-length copy in either branch, with identical capacity, errors, and actual input-pass counts")]
                let fused_limit = 15;
                if flen <= fused_limit {
                    if try_copy_unquoted_csv_short(field.as_ptr(), dst, flen) {
                        dst.add(flen).write(sep);
                        dst = dst.add(flen + 1);
                        continue;
                    }
                } else {
                    #[cfg(test)]
                    CSV_FIELD_PASSES.with(|count| count.set(count.get() + usize::from(flen != 0)));
                    if !crate::search::contains_any4(b',', b'"', b'\n', b'\r', field) {
                        #[cfg(test)]
                        CSV_FIELD_PASSES.with(|count| count.set(count.get() + usize::from(flen != 0)));
                        dst.copy_from_nonoverlapping(field.as_ptr(), flen);
                        dst.add(flen).write(sep);
                        dst = dst.add(flen + 1);
                        continue;
                    }
                }
            }
            bytes.set_len(dst.offset_from_unsigned(bytes.as_ptr()));
            let quoted_upper = checked_quoted_upper_or_rollback(flen, bytes, rollback_len)?;
            try_reserve_or_rollback(bytes, quoted_upper, rollback_len)?;
            append_quoted_double(bytes, b'"', field);
            bytes.push(sep);
            // #[gamma::skip(cond.always_true, relational.lt_to_le, reason = "on the last field remaining_bytes is zero and no reserve occurs")]
            if i < last_index {
                // #[gamma::skip(cond.always_true, relational.lt_to_le, reason = "reserve(remaining_bytes) is a no-op when enough spare capacity is already present")]
                if bytes.capacity() - bytes.len() < remaining_bytes {
                    try_reserve_or_rollback(bytes, remaining_bytes, rollback_len)?;
                }
            }
            dst = bytes.as_mut_ptr().add(bytes.len());
        }
        bytes.set_len(dst.offset_from_unsigned(bytes.as_ptr()));
    }
    Ok(())
}

/// Byte width of a little-endian truncated delta column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeltaWidth {
    /// 1-byte (`u8`) delta.
    One = 1,
    /// 2-byte (`u16`) delta.
    Two = 2,
    /// 4-byte (`u32`) delta.
    Four = 4,
    /// 8-byte (`u64`) delta.
    Eight = 8,
}

impl DeltaWidth {
    /// Returns the width in bytes (`1`, `2`, `4`, or `8`).
    #[inline]
    #[must_use]
    pub const fn bytes(self) -> usize {
        self as usize
    }
}

/// Append truncated little-endian wrapping differences, optionally interleaved
/// with a second column.
///
/// When `second` is `Some((values, base, width))`, `values.len()` must equal
/// `first.len()`.
#[inline]
pub fn append_le_delta_pairs(
    bytes: &mut Vec<u8>,
    first: &[u64],
    first_base: u64,
    first_width: DeltaWidth,
    second: Option<(&[u64], u64, DeltaWidth)>,
) {
    let Some((second, second_base, second_width)) = second else {
        match first_width {
            DeltaWidth::One => append_le_delta_pairs_const::<1, 0>(bytes, first, first_base, &[], 0),
            DeltaWidth::Two => append_le_delta_pairs_const::<2, 0>(bytes, first, first_base, &[], 0),
            DeltaWidth::Four => append_le_delta_pairs_const::<4, 0>(bytes, first, first_base, &[], 0),
            DeltaWidth::Eight => append_le_delta_pairs_const::<8, 0>(bytes, first, first_base, &[], 0),
        }
        return;
    };
    assert_eq!(first.len(), second.len(), "delta column lengths must match");
    match (first_width, second_width) {
        (DeltaWidth::One, DeltaWidth::One) => append_le_delta_pairs_const::<1, 1>(bytes, first, first_base, second, second_base),
        (DeltaWidth::One, DeltaWidth::Two) => append_le_delta_pairs_const::<1, 2>(bytes, first, first_base, second, second_base),
        (DeltaWidth::One, DeltaWidth::Four) => append_le_delta_pairs_const::<1, 4>(bytes, first, first_base, second, second_base),
        (DeltaWidth::One, DeltaWidth::Eight) => append_le_delta_pairs_const::<1, 8>(bytes, first, first_base, second, second_base),
        (DeltaWidth::Two, DeltaWidth::One) => append_le_delta_pairs_const::<2, 1>(bytes, first, first_base, second, second_base),
        (DeltaWidth::Two, DeltaWidth::Two) => append_le_delta_pairs_const::<2, 2>(bytes, first, first_base, second, second_base),
        (DeltaWidth::Two, DeltaWidth::Four) => append_le_delta_pairs_const::<2, 4>(bytes, first, first_base, second, second_base),
        (DeltaWidth::Two, DeltaWidth::Eight) => append_le_delta_pairs_const::<2, 8>(bytes, first, first_base, second, second_base),
        (DeltaWidth::Four, DeltaWidth::One) => append_le_delta_pairs_const::<4, 1>(bytes, first, first_base, second, second_base),
        (DeltaWidth::Four, DeltaWidth::Two) => append_le_delta_pairs_const::<4, 2>(bytes, first, first_base, second, second_base),
        (DeltaWidth::Four, DeltaWidth::Four) => append_le_delta_pairs_const::<4, 4>(bytes, first, first_base, second, second_base),
        (DeltaWidth::Four, DeltaWidth::Eight) => append_le_delta_pairs_const::<4, 8>(bytes, first, first_base, second, second_base),
        (DeltaWidth::Eight, DeltaWidth::One) => append_le_delta_pairs_const::<8, 1>(bytes, first, first_base, second, second_base),
        (DeltaWidth::Eight, DeltaWidth::Two) => append_le_delta_pairs_const::<8, 2>(bytes, first, first_base, second, second_base),
        (DeltaWidth::Eight, DeltaWidth::Four) => append_le_delta_pairs_const::<8, 4>(bytes, first, first_base, second, second_base),
        (DeltaWidth::Eight, DeltaWidth::Eight) => append_le_delta_pairs_const::<8, 8>(bytes, first, first_base, second, second_base),
    }
}

#[inline]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn append_le_delta_pairs_const<const W1: usize, const W2: usize>(
    bytes: &mut Vec<u8>,
    first: &[u64],
    first_base: u64,
    second: &[u64],
    second_base: u64,
) {
    let width = W1 + W2;
    let additional = first.len().checked_mul(width).expect("capacity overflow");
    let start = bytes.len();
    bytes.reserve(additional);
    // SAFETY: the reservation covers exactly `first.len()` complete entries.
    // `W1` and `W2` are compile-time constants in {0, 1, 2, 4, 8}. The caller
    // asserted `W2 == 0 || first.len() == second.len()`, and every appended
    // byte is initialized before `set_len`.
    unsafe {
        let mut destination = bytes.as_mut_ptr().add(start);
        if W2 == 0 {
            for &value in first {
                let value = value.wrapping_sub(first_base).to_le_bytes();
                destination.copy_from_nonoverlapping(value.as_ptr(), W1);
                destination = destination.add(W1);
            }
        } else {
            for (&a, &b) in first.iter().zip(second) {
                let va = a.wrapping_sub(first_base).to_le_bytes();
                destination.copy_from_nonoverlapping(va.as_ptr(), W1);
                let vb = b.wrapping_sub(second_base).to_le_bytes();
                destination.add(W1).copy_from_nonoverlapping(vb.as_ptr(), W2);
                destination = destination.add(width);
            }
        }
        bytes.set_len(start + additional);
    }
}

/// Append bytes and count line feeds while copying them.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
pub fn append_counted(bytes: &mut Vec<u8>, field: &[u8]) -> u64 {
    let start = bytes.len();
    bytes.reserve(field.len());
    // SAFETY: the reservation covers every byte copied, and the borrowed
    // input cannot alias the vector. All bytes are initialized before set_len.
    unsafe {
        let destination = bytes.as_mut_ptr().add(start);
        #[cfg(target_arch = "x86_64")]
        let (mut copied, mut lines) = if field.len() >= 32 && crate::search::avx2_available() {
            append_counted_avx2(destination, field)
        } else {
            (0, 0)
        };
        #[cfg(not(target_arch = "x86_64"))]
        let (mut copied, mut lines) = (0, 0);
        while copied < field.len() {
            let byte = *field.get_unchecked(copied);
            destination.add(copied).write(byte);
            lines += u64::from(byte == b'\n');
            // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
            // #[gamma::skip(literal.int_decrement, reason = "interrupted campaign: timeout or out of memory")]
            copied += 1;
        }
        bytes.set_len(start + field.len());
        lines
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[expect(clippy::cast_ptr_alignment, reason = "the SIMD loads and stores accept unaligned pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn append_counted_avx2(destination: *mut u8, field: &[u8]) -> (usize, u64) {
    use core::arch::x86_64::{_mm256_add_epi64, _mm256_sad_epu8, _mm256_sub_epi8};
    let newline = _mm256_set1_epi8(b'\n'.cast_signed());
    let zero = _mm256_setzero_si256();
    let mut totals = zero;
    let mut copied = 0;
    let src = field.as_ptr();

    while field.len() - copied >= 128 {
        let mut acc = zero;
        let batch_end = field.len().min(copied + 60 * 128);
        while batch_end - copied >= 128 {
            // SAFETY: `copied + 128 <= field.len()` bounds all four loads/stores.
            unsafe {
                let b0 = _mm256_loadu_si256(src.add(copied).cast::<__m256i>());
                let b1 = _mm256_loadu_si256(src.add(copied + 32).cast::<__m256i>());
                let b2 = _mm256_loadu_si256(src.add(copied + 64).cast::<__m256i>());
                let b3 = _mm256_loadu_si256(src.add(copied + 96).cast::<__m256i>());
                _mm256_storeu_si256(destination.add(copied).cast::<__m256i>(), b0);
                _mm256_storeu_si256(destination.add(copied + 32).cast::<__m256i>(), b1);
                _mm256_storeu_si256(destination.add(copied + 64).cast::<__m256i>(), b2);
                _mm256_storeu_si256(destination.add(copied + 96).cast::<__m256i>(), b3);
                acc = _mm256_sub_epi8(acc, _mm256_cmpeq_epi8(b0, newline));
                acc = _mm256_sub_epi8(acc, _mm256_cmpeq_epi8(b1, newline));
                acc = _mm256_sub_epi8(acc, _mm256_cmpeq_epi8(b2, newline));
                acc = _mm256_sub_epi8(acc, _mm256_cmpeq_epi8(b3, newline));
            }
            copied += 128;
        }
        totals = _mm256_add_epi64(totals, _mm256_sad_epu8(acc, zero));
    }

    if field.len() - copied >= 32 {
        let mut acc = zero;
        while field.len() - copied >= 32 {
            // SAFETY: `copied + 32 <= field.len()` bounds both load and store.
            unsafe {
                let block = _mm256_loadu_si256(src.add(copied).cast::<__m256i>());
                _mm256_storeu_si256(destination.add(copied).cast::<__m256i>(), block);
                acc = _mm256_sub_epi8(acc, _mm256_cmpeq_epi8(block, newline));
            }
            copied += 32;
        }
        totals = _mm256_add_epi64(totals, _mm256_sad_epu8(acc, zero));
    }

    // SAFETY: `__m256i` and `[u64; 4]` are both 256 bits and every bit pattern is valid.
    let lanes = unsafe { mem::transmute::<__m256i, [u64; 4]>(totals) };
    (copied, lanes[0] + lanes[1] + lanes[2] + lanes[3])
}

/// Borrow validated UTF-8.
#[inline]
pub fn borrow_utf8(bytes: &[u8]) -> Result<&str, Utf8Error> {
    // #[gamma::skip(cond.always_false, logical.and_remove_left, relational.lt_to_gt, relational.lt_to_le, literal.int_increment, literal.int_decrement, literal.int_to_one, literal.int_to_zero, call.replace_with_default, call_result.default, tag = "equivalent", reason = "is_ascii validates every length; changing this shortcut's length range only chooses between complete ASCII/UTF-8 validators, with the same borrowed str or exact Utf8Error and no allocation")]
    if bytes.len() < 32 && is_ascii(bytes) {
        // SAFETY: ASCII bytes are valid UTF-8.
        return Ok(unsafe { str::from_utf8_unchecked(bytes) });
    }
    borrow_utf8_slow(bytes)
}

/// Checks whether `bytes` contains valid UTF-8.
///
/// Pure-ASCII inputs return early. For non-ASCII inputs, an optional AVX2
/// Keiser-Lemire path is used on `x86_64` when runtime detection reports AVX2
/// support; otherwise portable scalar or standard-library validation runs.
#[cfg(test)]
#[inline]
#[must_use]
pub(crate) fn is_valid_utf8(bytes: &[u8]) -> bool {
    // #[gamma::skip(cond.always_false, call.replace_with_default, call_result.default, reason = "ASCII is valid UTF-8; bypassing this positive shortcut runs the complete validator below")]
    if is_ascii(bytes) {
        return true;
    }
    is_valid_utf8_non_ascii(bytes)
}

/// Fast RFC 3629 UTF-8 validator for short slices (`< 16` bytes) that contain
/// at least one non-ASCII byte, avoiding stdlib's generic chunked ASCII loop
/// and error-position bookkeeping on the common valid path.
#[inline]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn validate_utf8_short(bytes: &[u8]) -> bool {
    let len = bytes.len();
    let ptr = bytes.as_ptr();
    let mut i = 0;
    while i < len {
        // SAFETY: `i < len`.
        let b0 = unsafe { *ptr.add(i) };
        if b0 < 0x80 {
            // #[gamma::skip(literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            i += 1;
        } else if b0 < 0xE0 {
            // 2-byte sequence: C2..=DF, 80..=BF
            if b0 < 0xC2 || i + 2 > len {
                return false;
            }
            // SAFETY: `i + 2 <= len`.
            let b1 = unsafe { *ptr.add(i + 1) };
            if (b1 & 0xC0) != 0x80 {
                return false;
            }
            // #[gamma::skip(literal.int_to_zero, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            i += 2;
        } else if b0 < 0xF0 {
            // 3-byte sequence:
            // E0: A0..=BF, 80..=BF
            // E1..=EC, EE..=EF: 80..=BF, 80..=BF
            // ED: 80..=9F, 80..=BF
            if i + 3 > len {
                return false;
            }
            // SAFETY: `i + 3 <= len`.
            let (b1, b2) = unsafe { (*ptr.add(i + 1), *ptr.add(i + 2)) };
            if ((b1 & 0xC0) != 0x80) || ((b2 & 0xC0) != 0x80) || (b0 == 0xE0 && b1 < 0xA0) || (b0 == 0xED && b1 >= 0xA0) {
                return false;
            }
            // #[gamma::skip(assign.add_to_mul, literal.int_to_zero, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            i += 3;
        } else {
            // 4-byte sequence:
            // F0: 90..=BF, 80..=BF, 80..=BF
            // F1..=F3: 80..=BF, 80..=BF, 80..=BF
            // F4: 80..=8F, 80..=BF, 80..=BF
            if b0 > 0xF4 || i + 4 > len {
                return false;
            }
            // SAFETY: `i + 4 <= len`.
            let (b1, b2, b3) = unsafe { (*ptr.add(i + 1), *ptr.add(i + 2), *ptr.add(i + 3)) };
            if ((b1 & 0xC0) != 0x80)
                || ((b2 & 0xC0) != 0x80)
                || ((b3 & 0xC0) != 0x80)
                || (b0 == 0xF0 && b1 < 0x90)
                || (b0 == 0xF4 && b1 >= 0x90)
            {
                return false;
            }
            // #[gamma::skip(assign.add_to_mul, literal.int_to_zero, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            i += 4;
        }
    }
    true
}

// Shared Keiser-Lemire RFC 3629 nibble lookup tables for the 128-bit and
// 256-bit AVX2 validators.
//
// Each byte position combines three nibble lookups with bitwise AND:
// `t1[prev1 >> 4] & t2[prev1 & 0xF] & t3[cur >> 4]`. Bits 0..=6 are
// unconditional UTF-8 error flags that remain set iff the (prev1, cur) pair
// violates that rule. Bit 7 (`UTF8_TWO_CONTS`) is not an unconditional error:
// it marks positions where both `prev1` and `cur` are continuation bytes, and
// the validator XORs it with `must23` (set iff `prev2` is a 3- or 4-byte lead
// or `prev3` is a 4-byte lead). The high bit therefore survives iff the
// observed two-continuation state disagrees with the expected lead-byte state.
#[cfg(target_arch = "x86_64")]
const UTF8_TOO_SHORT: i8 = 0x01;
#[cfg(target_arch = "x86_64")]
const UTF8_TOO_LONG: i8 = 0x02;
#[cfg(target_arch = "x86_64")]
const UTF8_OVERLONG_3: i8 = 0x04;
#[cfg(target_arch = "x86_64")]
const UTF8_SURROGATE: i8 = 0x08;
#[cfg(target_arch = "x86_64")]
const UTF8_OVERLONG_2: i8 = 0x10;
#[cfg(target_arch = "x86_64")]
const UTF8_OVERLONG_4: i8 = 0x20;
#[cfg(target_arch = "x86_64")]
const UTF8_TOO_LARGE_1000: i8 = 0x40;
#[cfg(target_arch = "x86_64")]
const UTF8_TWO_CONTS: i8 = 0x80_u8.cast_signed();

#[cfg(target_arch = "x86_64")]
const UTF8_T1: [i8; 16] = [
    UTF8_TOO_LONG,
    UTF8_TOO_LONG,
    UTF8_TOO_LONG,
    UTF8_TOO_LONG,
    UTF8_TOO_LONG,
    UTF8_TOO_LONG,
    UTF8_TOO_LONG,
    UTF8_TOO_LONG,
    UTF8_TWO_CONTS,
    UTF8_TWO_CONTS,
    UTF8_TWO_CONTS,
    UTF8_TWO_CONTS,
    UTF8_TOO_SHORT | UTF8_OVERLONG_2,
    UTF8_TOO_SHORT,
    UTF8_TOO_SHORT | UTF8_OVERLONG_3 | UTF8_SURROGATE,
    UTF8_TOO_SHORT | UTF8_OVERLONG_4 | UTF8_TOO_LARGE_1000,
];

#[cfg(target_arch = "x86_64")]
const UTF8_T2: [i8; 16] = {
    let base = UTF8_TOO_SHORT | UTF8_TOO_LONG | UTF8_TWO_CONTS;
    [
        base | UTF8_OVERLONG_2 | UTF8_OVERLONG_3 | UTF8_OVERLONG_4,
        base | UTF8_OVERLONG_2,
        base,
        base,
        base | UTF8_TOO_LARGE_1000,
        base | UTF8_OVERLONG_4 | UTF8_TOO_LARGE_1000,
        base | UTF8_OVERLONG_4 | UTF8_TOO_LARGE_1000,
        base | UTF8_OVERLONG_4 | UTF8_TOO_LARGE_1000,
        base | UTF8_OVERLONG_4 | UTF8_TOO_LARGE_1000,
        base | UTF8_OVERLONG_4 | UTF8_TOO_LARGE_1000,
        base | UTF8_OVERLONG_4 | UTF8_TOO_LARGE_1000,
        base | UTF8_OVERLONG_4 | UTF8_TOO_LARGE_1000,
        base | UTF8_OVERLONG_4 | UTF8_TOO_LARGE_1000,
        base | UTF8_SURROGATE | UTF8_OVERLONG_4 | UTF8_TOO_LARGE_1000,
        base | UTF8_OVERLONG_4 | UTF8_TOO_LARGE_1000,
        base | UTF8_OVERLONG_4 | UTF8_TOO_LARGE_1000,
    ]
};

#[cfg(target_arch = "x86_64")]
const UTF8_T3: [i8; 16] = {
    let cont = UTF8_TOO_LONG | UTF8_OVERLONG_2 | UTF8_TWO_CONTS;
    [
        UTF8_TOO_SHORT,
        UTF8_TOO_SHORT,
        UTF8_TOO_SHORT,
        UTF8_TOO_SHORT,
        UTF8_TOO_SHORT,
        UTF8_TOO_SHORT,
        UTF8_TOO_SHORT,
        UTF8_TOO_SHORT,
        cont | UTF8_OVERLONG_3 | UTF8_OVERLONG_4,
        cont | UTF8_OVERLONG_3 | UTF8_TOO_LARGE_1000,
        cont | UTF8_SURROGATE | UTF8_TOO_LARGE_1000,
        cont | UTF8_SURROGATE | UTF8_TOO_LARGE_1000,
        UTF8_TOO_SHORT,
        UTF8_TOO_SHORT,
        UTF8_TOO_SHORT,
        UTF8_TOO_SHORT,
    ]
};

#[cfg(target_arch = "x86_64")]
const fn dup_utf8_table(table: [i8; 16]) -> [i8; 32] {
    let mut out = [0; 32];
    let mut i = 0;
    while i < 16 {
        out[i] = table[i];
        out[i + 16] = table[i];
        i += 1;
    }
    out
}

#[cfg(target_arch = "x86_64")]
const UTF8_T1_256: [i8; 32] = dup_utf8_table(UTF8_T1);
#[cfg(target_arch = "x86_64")]
const UTF8_T2_256: [i8; 32] = dup_utf8_table(UTF8_T2);
#[cfg(target_arch = "x86_64")]
const UTF8_T3_256: [i8; 32] = dup_utf8_table(UTF8_T3);

/// Branchless 128-bit Keiser-Lemire RFC 3629 UTF-8 validation for `< 16`-byte
/// slices containing at least one non-ASCII byte.
///
/// Zero-padding `len..16` with `0x00` (valid ASCII) guarantees byte 15 is ASCII,
/// so any truncated 2-, 3-, or 4-byte sequence at EOF immediately triggers an
/// error inside the single 16-byte step with no tail-incomplete check needed.
///
/// # Safety
///
/// The CPU must support AVX2 (which includes SSSE3 and SSE4.1 `ptest`).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[expect(
    clippy::cast_ptr_alignment,
    reason = "unaligned integer and SSE loads accept arbitrary byte pointers"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn validate_utf8_short_avx2(bytes: &[u8]) -> bool {
    use core::arch::x86_64::{
        __m128i, _mm_and_si128, _mm_cmpgt_epi8, _mm_loadu_si128, _mm_or_si128, _mm_set1_epi8, _mm_setzero_si128, _mm_shuffle_epi8,
        _mm_slli_si128, _mm_srli_epi16, _mm_subs_epu8, _mm_testz_si128, _mm_xor_si128,
    };

    let len = bytes.len();
    debug_assert!(len < 16);
    let ptr = bytes.as_ptr();
    let mut buf = [0_u8; 16];
    // SAFETY: `len < 16`, so `0..len` lies in both `ptr` and `buf`, and
    // bytes `len..16` remain zero-initialized (valid ASCII).
    unsafe {
        if len >= 8 {
            let lo = ptr.cast::<u64>().read_unaligned();
            let hi = ptr.add(len - 8).cast::<u64>().read_unaligned();
            buf.as_mut_ptr().cast::<u64>().write_unaligned(lo);
            buf.as_mut_ptr().add(len - 8).cast::<u64>().write_unaligned(hi);
        } else if len >= 4 {
            let lo = ptr.cast::<u32>().read_unaligned();
            let hi = ptr.add(len - 4).cast::<u32>().read_unaligned();
            buf.as_mut_ptr().cast::<u32>().write_unaligned(lo);
            buf.as_mut_ptr().add(len - 4).cast::<u32>().write_unaligned(hi);
        } else {
            let mut i = 0;
            while i < len {
                *buf.as_mut_ptr().add(i) = *ptr.add(i);
                i += 1;
            }
        }
    }

    // SAFETY: `UTF8_T1..T3` and `buf` are each 16 readable bytes; see the
    // table comment above for the three-lookup AND and `UTF8_TWO_CONTS` XOR invariant.
    let (t1, t2, t3, cur) = unsafe {
        (
            _mm_loadu_si128(UTF8_T1.as_ptr().cast::<__m128i>()),
            _mm_loadu_si128(UTF8_T2.as_ptr().cast::<__m128i>()),
            _mm_loadu_si128(UTF8_T3.as_ptr().cast::<__m128i>()),
            _mm_loadu_si128(buf.as_ptr().cast::<__m128i>()),
        )
    };
    let zero = _mm_setzero_si128();
    let low_nibble = _mm_set1_epi8(0x0F);
    let sign_bit = _mm_set1_epi8(UTF8_TWO_CONTS);
    let lead3_thresh = _mm_set1_epi8(0xDF_u8.cast_signed());
    let lead4_thresh = _mm_set1_epi8(0xEF_u8.cast_signed());

    let prev1 = _mm_slli_si128::<1>(cur);
    let prev2 = _mm_slli_si128::<2>(cur);
    let prev3 = _mm_slli_si128::<3>(cur);

    let prev1_hi = _mm_and_si128(_mm_srli_epi16(prev1, 4), low_nibble);
    let prev1_lo = _mm_and_si128(prev1, low_nibble);
    let cur_hi = _mm_and_si128(_mm_srli_epi16(cur, 4), low_nibble);

    let err = _mm_and_si128(
        _mm_and_si128(_mm_shuffle_epi8(t1, prev1_hi), _mm_shuffle_epi8(t2, prev1_lo)),
        _mm_shuffle_epi8(t3, cur_hi),
    );
    let is_3 = _mm_subs_epu8(prev2, lead3_thresh);
    let is_4 = _mm_subs_epu8(prev3, lead4_thresh);
    let must23 = _mm_and_si128(_mm_cmpgt_epi8(_mm_or_si128(is_3, is_4), zero), sign_bit);
    let error = _mm_xor_si128(err, must23);
    _mm_testz_si128(error, error) != 0
}

/// Validates a byte slice already known to contain at least one non-ASCII byte.
#[inline]
#[must_use]
pub fn is_valid_utf8_non_ascii(bytes: &[u8]) -> bool {
    #[cfg(target_arch = "x86_64")]
    if crate::search::avx2_available() {
        if bytes.len() < 16 {
            // SAFETY: runtime detection established AVX2 support.
            return unsafe { validate_utf8_short_avx2(bytes) };
        }
        // SAFETY: runtime detection established AVX2 support.
        return unsafe { validate_utf8_avx2(bytes) };
    }
    // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, relational.lt_to_gt, relational.lt_to_le, literal.int_increment, literal.int_decrement, literal.int_to_one, literal.int_to_zero, tag = "equivalent", reason = "the scalar RFC 3629 validator loops over the entire slice at every length; it and str::from_utf8 return the same validity without allocation, and this branch cannot select the fixed-size AVX2 helper")]
    if bytes.len() < 16 {
        return validate_utf8_short(bytes);
    }
    str::from_utf8(bytes).is_ok()
}

#[inline(never)]
fn borrow_utf8_slow(bytes: &[u8]) -> Result<&str, Utf8Error> {
    #[cfg(target_arch = "x86_64")]
    if crate::search::avx2_available() {
        let valid = if bytes.len() < 16 {
            // SAFETY: runtime detection established AVX2 support.
            unsafe { validate_utf8_short_avx2(bytes) }
        } else {
            // SAFETY: runtime detection established AVX2 support.
            unsafe { validate_utf8_avx2(bytes) }
        };
        if valid {
            // SAFETY: the selected AVX2 validator verified every byte.
            return Ok(unsafe { str::from_utf8_unchecked(bytes) });
        }
        return str::from_utf8(bytes);
    }
    // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, relational.lt_to_gt, relational.lt_to_le, literal.int_increment, literal.int_decrement, literal.int_to_one, literal.int_to_zero, tag = "equivalent", reason = "the scalar validator accepts arbitrary lengths; successes borrow the same string, failures obtain the exact std Utf8Error, and neither path allocates or calls the fixed-size AVX2 helper")]
    if bytes.len() < 16 {
        // #[gamma::skip(call.replace_with_default, call_result.default, reason = "false falls through to str::from_utf8, which returns the same validated string or Utf8Error")]
        let valid = validate_utf8_short(bytes);
        // #[gamma::skip(cond.always_false, reason = "the fallback str::from_utf8 returns the same string for a successfully validated input")]
        if valid {
            // SAFETY: the short validator verified all UTF-8 invariants.
            return Ok(unsafe { str::from_utf8_unchecked(bytes) });
        }
        return str::from_utf8(bytes);
    }
    str::from_utf8(bytes)
}

#[inline]
#[must_use]
pub fn is_ascii(bytes: &[u8]) -> bool {
    let len = bytes.len();
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    if len < 32 {
        return is_ascii_short(bytes);
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
    // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, relational.lt_to_gt, relational.lt_to_le, literal.int_increment, literal.int_decrement, literal.int_to_one, literal.int_to_zero, tag = "equivalent", reason = "the non-SSE2 short helper scans every interior word at all lengths; it and slice::is_ascii test every byte's high bit without allocation or observable side effects")]
    if len < 32 {
        return is_ascii_short(bytes);
    }
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    if len <= 64 {
        // SAFETY: `sse2` is statically enabled on x86_64 and `32 <= len <= 64`.
        return unsafe { is_ascii_sse2_32_64(bytes) };
    }
    #[cfg(target_arch = "x86_64")]
    if crate::search::avx2_available() {
        // SAFETY: runtime detection established AVX2 support.
        return unsafe { is_ascii_avx2(bytes) };
    }
    bytes.is_ascii()
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[target_feature(enable = "sse2")]
#[inline]
#[expect(clippy::cast_ptr_alignment, reason = "the SSE2 unaligned loads accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn is_ascii_sse2_32_64(bytes: &[u8]) -> bool {
    use core::arch::x86_64::{__m128i, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128};

    let ptr = bytes.as_ptr();
    let len = bytes.len();
    // SAFETY: `32 <= len <= 64`, so offsets `0`, `16`, `len - 32`, and `len - 16`
    // each have at least 16 readable bytes within `bytes`.
    let combined = unsafe {
        let a = _mm_loadu_si128(ptr.cast::<__m128i>());
        let b = _mm_loadu_si128(ptr.add(16).cast::<__m128i>());
        let c = _mm_loadu_si128(ptr.add(len - 32).cast::<__m128i>());
        let d = _mm_loadu_si128(ptr.add(len - 16).cast::<__m128i>());
        _mm_or_si128(_mm_or_si128(a, b), _mm_or_si128(c, d))
    };
    _mm_movemask_epi8(combined) == 0
}

#[inline]
fn is_ascii_short(bytes: &[u8]) -> bool {
    let len = bytes.len();
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    if len >= 16 {
        // SAFETY: `sse2` is statically enabled on x86_64 and `len >= 16`.
        return unsafe { is_ascii_sse2_16_31(bytes) };
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
    // #[gamma::skip(relational.ge_to_gt, literal.int_decrement, literal.int_increment, reason = "15-byte input is covered by overlapping 8-byte endpoints, and 16-byte input is also covered by the next branch")]
    if len >= 16 {
        let mut acc = u64::from_le_bytes(bytes[..8].try_into().expect("eight-byte prefix"))
            | u64::from_le_bytes(bytes[len - 8..].try_into().expect("eight-byte suffix"));
        // #[gamma::skip(literal.int_decrement, literal.int_to_one, literal.int_to_zero, reason = "starting the interior scan earlier only overlaps the already checked eight-byte prefix; it never omits a byte")]
        let mut offset = 8;
        // #[gamma::skip(relational.lt_to_le, literal.int_decrement, reason = "the additional iteration reads exactly the final eight-byte word already checked above")]
        while offset + 8 < len {
            acc |= u64::from_le_bytes(bytes[offset..offset + 8].try_into().expect("eight-byte word"));
            // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
            // #[gamma::skip(literal.int_to_zero, reason = "interrupted campaign: timeout or out of memory")]
            // #[gamma::skip(literal.int_decrement, literal.int_to_one, reason = "positive strides 7 and 1 still cover every interior byte; they only add overlapping reads")]
            offset += 8;
        }
        return (acc & 0x8080_8080_8080_8080) == 0;
    }
    // #[gamma::skip(relational.ge_to_gt, literal.int_increment, reason = "at exactly eight bytes the following two four-byte endpoints cover the whole input")]
    if len >= 8 {
        let first = u64::from_le_bytes(bytes[..8].try_into().expect("eight-byte prefix"));
        let last = u64::from_le_bytes(bytes[len - 8..].try_into().expect("eight-byte suffix"));
        return ((first | last) & 0x8080_8080_8080_8080) == 0;
    }
    // #[gamma::skip(cond.always_false, relational.ge_to_gt, literal.int_increment, reason = "the byte-wise OR fallback accepts every length and tests exactly the same high bits")]
    if len >= 4 {
        let first = u32::from_le_bytes(bytes[..4].try_into().expect("four-byte prefix"));
        let last = u32::from_le_bytes(bytes[len - 4..].try_into().expect("four-byte suffix"));
        return ((first | last) & 0x8080_8080) == 0;
    }
    // #[gamma::skip(literal.int_increment, reason = "the accumulator is tested only with 0x80, so an initial low bit cannot affect the result")]
    let mut acc = 0_u8;
    for &byte in bytes {
        acc |= byte;
    }
    (acc & 0x80) == 0
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[target_feature(enable = "sse2")]
#[inline]
#[expect(clippy::cast_ptr_alignment, reason = "the SSE2 unaligned loads accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn is_ascii_sse2_16_31(bytes: &[u8]) -> bool {
    use core::arch::x86_64::{__m128i, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128};
    let ptr = bytes.as_ptr();
    let len = bytes.len();
    // SAFETY: caller ensures `len >= 16`.
    let first = unsafe { _mm_loadu_si128(ptr.cast::<__m128i>()) };
    // SAFETY: `len >= 16` implies `ptr.add(len - 16)` has 16 readable bytes.
    let last = unsafe { _mm_loadu_si128(ptr.add(len - 16).cast::<__m128i>()) };
    _mm_movemask_epi8(_mm_or_si128(first, last)) == 0
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[expect(clippy::cast_ptr_alignment, reason = "the SIMD loads accept unaligned pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn is_ascii_avx2(bytes: &[u8]) -> bool {
    let ptr = bytes.as_ptr();
    let len = bytes.len();
    let mut pos = 0;
    while len - pos >= 128 {
        // SAFETY: `pos + 128 <= len` bounds all four 32-byte loads.
        let combined = unsafe {
            let b0 = _mm256_loadu_si256(ptr.add(pos).cast::<__m256i>());
            let b1 = _mm256_loadu_si256(ptr.add(pos + 32).cast::<__m256i>());
            let b2 = _mm256_loadu_si256(ptr.add(pos + 64).cast::<__m256i>());
            let b3 = _mm256_loadu_si256(ptr.add(pos + 96).cast::<__m256i>());
            _mm256_or_si256(_mm256_or_si256(b0, b1), _mm256_or_si256(b2, b3))
        };
        if _mm256_movemask_epi8(combined) != 0 {
            return false;
        }
        pos += 128;
    }
    while len - pos >= 32 {
        // SAFETY: `pos + 32 <= len` bounds the 32-byte load.
        let block = unsafe { _mm256_loadu_si256(ptr.add(pos).cast::<__m256i>()) };
        if _mm256_movemask_epi8(block) != 0 {
            return false;
        }
        pos += 32;
    }
    if pos < len {
        // SAFETY: `len >= 32` bounds the overlapping tail load.
        let last = unsafe { _mm256_loadu_si256(ptr.add(len - 32).cast::<__m256i>()) };
        if _mm256_movemask_epi8(last) != 0 {
            return false;
        }
    }
    true
}

/// Validates UTF-8 using an AVX2 ASCII fast path and Keiser-Lemire SIMD lookup
/// validation for non-ASCII blocks. Returns `false` on any UTF-8 error so the
/// caller can invoke `core::str::from_utf8` for exact error offsets.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[expect(clippy::cast_ptr_alignment, reason = "the SIMD loads accept unaligned pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
#[expect(
    clippy::too_many_lines,
    reason = "SIMD/hot-path state machine kept in one function to avoid register spills and call overhead"
)]
unsafe fn validate_utf8_avx2(bytes: &[u8]) -> bool {
    use core::arch::x86_64::{
        _mm256_alignr_epi8, _mm256_cmpgt_epi8, _mm256_permute2x128_si256, _mm256_setr_epi8, _mm256_shuffle_epi8, _mm256_srli_epi16,
    };

    let ptr = bytes.as_ptr();
    let len = bytes.len();
    let mut pos = 0;

    // Fast 128-byte ASCII scan.
    while len - pos >= 128 {
        // SAFETY: `pos + 128 <= len` bounds all four loads.
        let combined = unsafe {
            let b0 = _mm256_loadu_si256(ptr.add(pos).cast::<__m256i>());
            let b1 = _mm256_loadu_si256(ptr.add(pos + 32).cast::<__m256i>());
            let b2 = _mm256_loadu_si256(ptr.add(pos + 64).cast::<__m256i>());
            let b3 = _mm256_loadu_si256(ptr.add(pos + 96).cast::<__m256i>());
            _mm256_or_si256(_mm256_or_si256(b0, b1), _mm256_or_si256(b2, b3))
        };
        if _mm256_movemask_epi8(combined) != 0 {
            break;
        }
        pos += 128;
    }

    // Advance 32 bytes at a time while ASCII.
    while len - pos >= 32 {
        // SAFETY: `pos + 32 <= len` bounds the load.
        let block = unsafe { _mm256_loadu_si256(ptr.add(pos).cast::<__m256i>()) };
        if _mm256_movemask_epi8(block) != 0 {
            break;
        }
        pos += 32;
    }

    // All full 32-byte blocks were pure ASCII; check the remaining < 32 bytes.
    if len - pos < 32 {
        if pos == len {
            return true;
        }
        if len >= 32 {
            // SAFETY: `len >= 32` bounds the overlapping final 32-byte ASCII check.
            let last = unsafe { _mm256_loadu_si256(ptr.add(len - 32).cast::<__m256i>()) };
            if _mm256_movemask_epi8(last) == 0 {
                return true;
            }
        }
    }

    // SAFETY: `UTF8_T1_256..T3_256` are each 32 readable bytes repeating the
    // 16-entry nibble tables in both 128-bit lanes for lane-local `vpshufb`.
    let (t1, t2, t3) = unsafe {
        (
            _mm256_loadu_si256(UTF8_T1_256.as_ptr().cast::<__m256i>()),
            _mm256_loadu_si256(UTF8_T2_256.as_ptr().cast::<__m256i>()),
            _mm256_loadu_si256(UTF8_T3_256.as_ptr().cast::<__m256i>()),
        )
    };
    let zero = _mm256_setzero_si256();
    let low_nibble = _mm256_set1_epi8(0x0F);
    let sign_bit = _mm256_set1_epi8(UTF8_TWO_CONTS);
    let lead3_thresh = _mm256_set1_epi8(0xDF_u8.cast_signed());
    let lead4_thresh = _mm256_set1_epi8(0xEF_u8.cast_signed());
    let incomplete_mask = _mm256_setr_epi8(
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        -1,
        0xEF_u8.cast_signed(),
        0xDF_u8.cast_signed(),
        0xBF_u8.cast_signed(),
    );

    let mut prev = zero;
    let mut prev_incomplete = zero;
    let mut error = zero;

    while pos < len {
        let cur = if len - pos >= 32 {
            // SAFETY: `pos + 32 <= len` bounds the unaligned load.
            let block = unsafe { _mm256_loadu_si256(ptr.add(pos).cast::<__m256i>()) };
            pos += 32;
            block
        } else {
            // Zero-pad the remaining 1..31 bytes: 0x00 is valid 1-byte ASCII,
            // so any truncated sequence at EOF immediately triggers TOO_SHORT.
            let mut tail = [0_u8; 32];
            let rem = len - pos;
            // SAFETY: `rem < 32` and `pos + rem == len`.
            unsafe {
                ptr::copy_nonoverlapping(ptr.add(pos), tail.as_mut_ptr(), rem);
            }
            pos = len;
            // SAFETY: `tail` is 32 readable bytes.
            unsafe { _mm256_loadu_si256(tail.as_ptr().cast::<__m256i>()) }
        };
        if _mm256_movemask_epi8(cur) == 0 {
            error = _mm256_or_si256(error, prev_incomplete);
            prev = zero;
            prev_incomplete = zero;
        } else {
            let prev_hi_cur_lo = _mm256_permute2x128_si256(prev, cur, 0x21);
            let prev1 = _mm256_alignr_epi8(cur, prev_hi_cur_lo, 15);
            let prev2 = _mm256_alignr_epi8(cur, prev_hi_cur_lo, 14);
            let prev3 = _mm256_alignr_epi8(cur, prev_hi_cur_lo, 13);

            let prev1_hi = _mm256_and_si256(_mm256_srli_epi16(prev1, 4), low_nibble);
            let prev1_lo = _mm256_and_si256(prev1, low_nibble);
            let cur_hi = _mm256_and_si256(_mm256_srli_epi16(cur, 4), low_nibble);

            let err = _mm256_and_si256(
                _mm256_and_si256(_mm256_shuffle_epi8(t1, prev1_hi), _mm256_shuffle_epi8(t2, prev1_lo)),
                _mm256_shuffle_epi8(t3, cur_hi),
            );

            let is_3 = _mm256_subs_epu8(prev2, lead3_thresh);
            let is_4 = _mm256_subs_epu8(prev3, lead4_thresh);
            let must23 = _mm256_and_si256(_mm256_cmpgt_epi8(_mm256_or_si256(is_3, is_4), zero), sign_bit);
            error = _mm256_or_si256(error, _mm256_xor_si256(err, must23));
            prev = cur;
            prev_incomplete = _mm256_subs_epu8(cur, incomplete_mask);
        }
    }

    _mm256_testz_si256(_mm256_or_si256(error, prev_incomplete), _mm256_or_si256(error, prev_incomplete)) != 0
}

/// Check strictly increasing little-endian unsigned integers of `WIDTH` bytes.
///
/// The byte length must be a multiple of the width, which must be 1, 2, 4 or 8.
#[must_use]
pub fn increasing_le<const WIDTH: usize>(bytes: &[u8]) -> bool {
    const { assert!(matches!(WIDTH, 1 | 2 | 4 | 8)) };
    assert!(
        bytes.len().is_multiple_of(WIDTH),
        "packed byte length {} is not a multiple of width {WIDTH}",
        bytes.len()
    );
    #[cfg(target_arch = "x86_64")]
    if bytes.len() >= 32 + WIDTH && crate::search::avx2_available() {
        // SAFETY: runtime detection established AVX2 support.
        return unsafe { increasing_le_avx2::<WIDTH>(bytes) };
    }
    increasing_le_scalar::<WIDTH>(bytes)
}

fn increasing_le_scalar<const WIDTH: usize>(bytes: &[u8]) -> bool {
    bytes
        .as_chunks::<WIDTH>()
        .0
        .iter()
        .zip(bytes.get(WIDTH..).unwrap_or_default().as_chunks::<WIDTH>().0)
        .all(|(previous, next)| previous.iter().rev().cmp(next.iter().rev()).is_lt())
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[expect(clippy::cast_ptr_alignment, reason = "the SIMD loads accept unaligned pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn increasing_le_avx2<const WIDTH: usize>(bytes: &[u8]) -> bool {
    let last = bytes.len() - (32 + WIDTH);
    // SAFETY: this kernel runs only after detecting AVX2.
    let bias = unsafe { unsigned_lane_bias(WIDTH) };
    let ptr = bytes.as_ptr();
    let mut at = 0;

    while last - at >= 128 {
        // SAFETY: `at + 128 <= last` bounds all eight loads within `bytes`.
        let all = unsafe {
            let p0 = _mm256_xor_si256(_mm256_loadu_si256(ptr.add(at).cast::<__m256i>()), bias);
            let n0 = _mm256_xor_si256(_mm256_loadu_si256(ptr.add(at + WIDTH).cast::<__m256i>()), bias);
            let p1 = _mm256_xor_si256(_mm256_loadu_si256(ptr.add(at + 32).cast::<__m256i>()), bias);
            let n1 = _mm256_xor_si256(_mm256_loadu_si256(ptr.add(at + 32 + WIDTH).cast::<__m256i>()), bias);
            let p2 = _mm256_xor_si256(_mm256_loadu_si256(ptr.add(at + 64).cast::<__m256i>()), bias);
            let n2 = _mm256_xor_si256(_mm256_loadu_si256(ptr.add(at + 64 + WIDTH).cast::<__m256i>()), bias);
            let p3 = _mm256_xor_si256(_mm256_loadu_si256(ptr.add(at + 96).cast::<__m256i>()), bias);
            let n3 = _mm256_xor_si256(_mm256_loadu_si256(ptr.add(at + 96 + WIDTH).cast::<__m256i>()), bias);
            let c0 = increasing_lanes(WIDTH, p0, n0);
            let c1 = increasing_lanes(WIDTH, p1, n1);
            let c2 = increasing_lanes(WIDTH, p2, n2);
            let c3 = increasing_lanes(WIDTH, p3, n3);
            _mm256_and_si256(_mm256_and_si256(c0, c1), _mm256_and_si256(c2, c3))
        };
        if _mm256_movemask_epi8(all) != -1 {
            return false;
        }
        at += 128;
    }

    loop {
        // SAFETY: `at <= last` bounds both unaligned loads within `bytes`.
        let (previous, next) = unsafe {
            (
                _mm256_loadu_si256(ptr.add(at).cast::<__m256i>()),
                _mm256_loadu_si256(ptr.add(at + WIDTH).cast::<__m256i>()),
            )
        };
        let previous = _mm256_xor_si256(previous, bias);
        let next = _mm256_xor_si256(next, bias);
        // SAFETY: this kernel runs only after detecting AVX2.
        let increasing = unsafe { increasing_lanes(WIDTH, previous, next) };
        if _mm256_movemask_epi8(increasing) != -1 {
            return false;
        }
        if at == last {
            return true;
        }
        at = (at + 32).min(last);
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn unsigned_lane_bias(width: usize) -> __m256i {
    use core::arch::x86_64::{_mm256_set1_epi16, _mm256_set1_epi32, _mm256_set1_epi64x};

    // SAFETY: the caller enables AVX2.
    unsafe {
        match width {
            1 => _mm256_set1_epi8(i8::MIN),
            2 => _mm256_set1_epi16(i16::MIN),
            4 => _mm256_set1_epi32(i32::MIN),
            _ => _mm256_set1_epi64x(i64::MIN),
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn increasing_lanes(width: usize, previous: __m256i, next: __m256i) -> __m256i {
    use core::arch::x86_64::{_mm256_cmpgt_epi8, _mm256_cmpgt_epi16, _mm256_cmpgt_epi32, _mm256_cmpgt_epi64};

    // SAFETY: the caller enables AVX2.
    unsafe {
        match width {
            1 => _mm256_cmpgt_epi8(next, previous),
            2 => _mm256_cmpgt_epi16(next, previous),
            4 => _mm256_cmpgt_epi32(next, previous),
            _ => _mm256_cmpgt_epi64(next, previous),
        }
    }
}

#[cfg(test)]
mod focused_tests;

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;
    use core::{iter, str};

    use super::{append_short, borrow_utf8, is_ascii};

    #[test]
    fn short_utf8_validation_preserves_error_offsets() {
        for len in 0..=17 {
            let mut bytes = vec![b'x'; len];
            assert_eq!(borrow_utf8(&bytes), str::from_utf8(&bytes));
            for position in 0..len {
                for byte in [0x80, 0xc3, 0xff] {
                    bytes[position] = byte;
                    assert_eq!(borrow_utf8(&bytes), str::from_utf8(&bytes));
                }
                bytes[position] = b'x';
            }
        }
    }

    #[test]
    fn simd_utf8_validation_matches_stdlib_across_boundaries() {
        let valid_samples: &[&[u8]] = &[
            b"",
            b"a",
            b"\xC2\x80",
            b"\xDF\xBF",
            b"\xE0\xA0\x80",
            b"\xED\x9F\xBF",
            b"\xEE\x80\x80",
            b"\xEF\xBF\xBF",
            b"\xF0\x90\x80\x80",
            b"\xF4\x8F\xBF\xBF",
            "na\u{ef}ve caf\u{e9} \u{20ac} \u{1F600}".as_bytes(),
        ];
        let invalid_samples: &[&[u8]] = &[
            b"\x80",
            b"\xBF",
            b"\xC0\x80",
            b"\xC1\xBF",
            b"\xC2",
            b"\xC2\x41",
            b"\xC2\x80\x80",
            b"\xE0\x80\x80",
            b"\xE0\x9F\xBF",
            b"\xE0\xA0",
            b"\xE0\xA0\x41",
            b"\xE1\x80\x80\x80",
            b"\xED\xA0\x80",
            b"\xED\xBF\xBF",
            b"\xF0\x80\x80\x80",
            b"\xF0\x8F\xBF\xBF",
            b"\xF0\x90\x80",
            b"\xF0\x90\x80\x41",
            b"\xF4\x90\x80\x80",
            b"\xF5\x80\x80\x80",
            b"\xFF",
            b"\xFE\x80\x80\x80",
        ];
        for prefix_len in [0, 1, 15, 16, 28, 29, 30, 31, 32, 33, 63, 64, 127, 128, 129] {
            for suffix_len in [0, 1, 2, 3, 4, 31, 32, 33] {
                for &sample in valid_samples {
                    let mut buf = vec![b'a'; prefix_len];
                    buf.extend_from_slice(sample);
                    buf.extend(iter::repeat_n(b'z', suffix_len));
                    assert_eq!(borrow_utf8(&buf), str::from_utf8(&buf));
                    assert_eq!(is_ascii(&buf), buf.is_ascii());
                }
                for &sample in invalid_samples {
                    let mut buf = vec![b'a'; prefix_len];
                    buf.extend_from_slice(sample);
                    buf.extend(iter::repeat_n(b'z', suffix_len));
                    assert_eq!(
                        borrow_utf8(&buf),
                        str::from_utf8(&buf),
                        "mismatch for prefix={prefix_len}, suffix={suffix_len}, sample={sample:x?}"
                    );
                }
            }
        }
    }

    #[test]
    fn packed_delta_append_matches_scalar_bytes_for_all_widths_and_prefixes() {
        let first = [u64::MAX, 0, 1, 127, 128, 255, 256, 65_536];
        let second = [0, u64::MAX, 128, 256, 65_536, 1 << 31, 1 << 32, 1 << 63];
        let widths = [
            super::DeltaWidth::One,
            super::DeltaWidth::Two,
            super::DeltaWidth::Four,
            super::DeltaWidth::Eight,
        ];
        for first_width in widths {
            for second_width in [
                None,
                Some(super::DeltaWidth::One),
                Some(super::DeltaWidth::Two),
                Some(super::DeltaWidth::Four),
                Some(super::DeltaWidth::Eight),
            ] {
                for len in 0..=first.len() {
                    let mut expected = b"prefix".to_vec();
                    for (&first, &second) in first[..len].iter().zip(&second[..len]) {
                        expected.extend_from_slice(&first.wrapping_sub(128).to_le_bytes()[..first_width.bytes()]);
                        if let Some(second_width) = second_width {
                            expected.extend_from_slice(&second.wrapping_sub(255).to_le_bytes()[..second_width.bytes()]);
                        }
                    }
                    let mut actual = b"prefix".to_vec();
                    super::append_le_delta_pairs(
                        &mut actual,
                        &first[..len],
                        128,
                        first_width,
                        second_width.map(|width| (&second[..len], 255, width)),
                    );
                    assert_eq!(actual, expected);
                }
            }
        }
    }

    #[test]
    #[expect(clippy::naive_bytecount, reason = "the scalar count is the test oracle")]
    fn counted_append_preserves_bytes_and_counts_only_appended_newlines() {
        for len in 0..=129 {
            let field: Vec<u8> = (0..len).map(|index| if index % 7 == 0 { b'\n' } else { b'x' }).collect();
            let mut output = b"prefix\n".to_vec();
            let lines = super::append_counted(&mut output, &field);
            assert_eq!(lines, field.iter().filter(|&&byte| byte == b'\n').count() as u64);
            assert_eq!(&output[..7], b"prefix\n");
            assert_eq!(&output[7..], field);
        }
    }

    #[test]
    fn packed_order_matches_scalar_across_blocks_and_unsigned_boundaries() {
        fn check<const WIDTH: usize>() {
            let maximum = u64::MAX >> (64 - WIDTH * 8);
            for len in 0..=96 {
                let values: Vec<u64> = (0..len).map(|index| (maximum / 96) * index as u64).collect();
                let mut bytes: Vec<u8> = values
                    .iter()
                    .flat_map(|value| value.to_le_bytes().into_iter().take(WIDTH))
                    .collect();
                assert!(super::increasing_le::<WIDTH>(&bytes));
                for index in 1..len {
                    bytes[index * WIDTH..(index + 1) * WIDTH].copy_from_slice(&values[index - 1].to_le_bytes()[..WIDTH]);
                    assert!(!super::increasing_le::<WIDTH>(&bytes));
                    bytes[index * WIDTH..(index + 1) * WIDTH].copy_from_slice(&values[index].to_le_bytes()[..WIDTH]);
                }
            }
        }
        check::<1>();
        check::<2>();
        check::<4>();
        check::<8>();
    }

    #[test]
    fn repeated_short_appends_concatenate_into_one_buffer() {
        let mut v = Vec::new();
        append_short(&mut v, b"");
        append_short(&mut v, b"a");
        append_short(&mut v, b"ab");
        append_short(&mut v, b"abc");
        append_short(&mut v, b"longfield");
        assert_eq!(&v, b"aababclongfield");
    }

    #[test]
    fn short_append_preserves_every_length_boundary_and_prefix() {
        for len in 0..=8_u8 {
            let field: Vec<u8> = (0..len).map(|index| b'a' + index).collect();
            let mut actual = b"prefix".to_vec();
            let mut expected = actual.clone();
            expected.extend_from_slice(&field);
            append_short(&mut actual, &field);
            assert_eq!(actual, expected, "field length {len}");
        }
    }

    #[test]
    fn utf8_borrowing_matches_checked_validation() {
        for bytes in [
            b"".as_slice(),
            b"plain ascii",
            "é".as_bytes(),
            "héllo".as_bytes(),
            "a😀z".as_bytes(),
            b"\x80",
            b"\xc2",
            b"\xe2\x82",
            b"\xf4\x90\x80\x80",
            b"\xff\xff",
        ] {
            assert_eq!(borrow_utf8(bytes), str::from_utf8(bytes), "{bytes:?}");
        }
    }

    #[test]
    fn ascii_scan_matches_the_standard_library_at_word_boundaries() {
        for len in 0..=65 {
            for fill in [0, b'a'] {
                let bytes = vec![fill; len];
                assert_eq!(is_ascii(&bytes), bytes.is_ascii(), "len={len}, fill={fill}");

                for position in 0..len {
                    let mut bytes = bytes.clone();
                    bytes[position] = 0x80;
                    assert_eq!(is_ascii(&bytes), bytes.is_ascii(), "len={len}, fill={fill}, non_ascii={position}");
                }
            }
        }
    }
}
