// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! x86 SSE2, SSSE3, and SSE4.2 implementations of shared byte scanners.

#[cfg(target_arch = "x86")]
use core::arch::x86::*;
#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::*;

use crate::list;
use crate::list::{EmptyMembers, ListScan, TokenListScan};
use crate::range::{RangeMasks, WINDOW};

/// Baseline x86 backends process one 128-bit vector at a time.
const WIDTH: usize = 16;

/// AVX2 backends process one 256-bit vector at a time.
pub(super) const WIDTH_AVX2: usize = 32;

/// The same width counted in mask lanes.
const WIDTH_LANES: u32 = 16;

/// # Safety
///
/// The processor must support SSE2.
#[target_feature(enable = "sse2")]
pub(super) unsafe fn is_token(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        // #[gamma::skip(return_value.default, tag = "equivalent", reason = "This return value is already false, exactly bool::default()")]
        return false;
    }
    let mut offset = 0;
    while
    // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "The existing scalar or overlapping-window tail path classifies the final full vector if this loop stops one block earlier")]
    offset + WIDTH <= bytes.len() {
        #[cfg(test)]
        assert!(offset.checked_add(WIDTH).is_some_and(|end| end <= bytes.len()));
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH <= bytes.len()` permits this unaligned 16-byte load.
        let value = unsafe { _mm_loadu_si128(pointer) };
        if token_mask(value) != 0xffff {
            // #[gamma::skip(return_value.default, tag = "equivalent", reason = "This return value is already false, exactly bool::default()")]
            return false;
        }
        // #[gamma::skip(assign.add_to_mul, stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        offset += WIDTH;
    }
    if
    // #[gamma::skip(cond.always_true, logical.or_remove_right, arith.sub_to_add, arith.sub_to_div, relational.lt_to_gt, relational.lt_to_le, literal.int_decrement, literal.int_increment, literal.int_to_zero, literal.int_to_one, tag = "equivalent", reason = "Both tail paths validate every remaining token byte; a final overlapping vector only repeats already validated bytes, and offset == 0 short-circuits before division")]
    offset == 0 || bytes.len() - offset < 8 {
        return crate::scalar::all_token_bytes(&bytes[offset..]);
    }
    let pointer = bytes.as_ptr().wrapping_add(bytes.len() - WIDTH).cast();
    // SAFETY: at least one full vector was consumed and this load ends at the slice end.
    token_mask(unsafe { _mm_loadu_si128(pointer) }) == 0xffff
}

/// # Safety
///
/// The processor must support SSE2.
#[target_feature(enable = "sse2")]
pub(super) unsafe fn is_token68_sse2(bytes: &[u8]) -> bool {
    let mut offset = 0;
    while
    // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "The following single-vector loop and scalar tail classify both vectors when this loop stops one pair earlier")]
    offset +
    // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "A larger pair-loop minimum only defers data to the complete one-vector loop and scalar tail")]
    2 * WIDTH
        <= bytes.len()
    {
        #[cfg(test)]
        assert!(offset.checked_add(2 * WIDTH).is_some_and(|end| end <= bytes.len()));
        let first_pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + 2 * WIDTH <= bytes.len()` bounds this unaligned load.
        let first = unsafe { _mm_loadu_si128(first_pointer) };
        let second_offset = offset + WIDTH;
        #[cfg(test)]
        assert!(second_offset.checked_add(WIDTH).is_some_and(|end| end <= bytes.len()));
        let second_pointer = bytes.as_ptr().wrapping_add(second_offset).cast();
        // SAFETY: `offset + 2 * WIDTH <= bytes.len()` bounds this unaligned load.
        let second = unsafe { _mm_loadu_si128(second_pointer) };
        if
        // #[gamma::skip(call.replace_with_default, call_result.default, cond.always_true, literal.int_increment, tag = "equivalent", reason = "A default zero mask or comparison with 65536 declines this all-data shortcut and validates the same remaining suffix with token68_tail")]
        token68_data_mask(first) != 0xffff || token68_data_mask(second) != 0xffff {
            return crate::scalar::token68_tail(&bytes[offset..], offset != 0);
        }
        // #[gamma::skip(assign.add_to_mul, stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        offset +=
        // #[gamma::skip(arith.mul_to_div, literal.int_to_zero, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        // #[gamma::skip(arith.mul_to_add, literal.int_decrement, tag = "equivalent", reason = "Strides eighteen and sixteen are positive and smaller than this validated thirty-two-byte pair, so they overlap rather than skip bytes; the following vector loop and scalar tail finish the same suffix")]
        2 * WIDTH;
    }
    while
    // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "The existing scalar or overlapping-window tail path classifies the final full vector if this loop stops one block earlier")]
    offset + WIDTH <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH <= bytes.len()` permits this unaligned 16-byte load.
        let value = unsafe { _mm_loadu_si128(pointer) };
        if
        // #[gamma::skip(call.replace_with_default, call_result.default, cond.always_true, literal.int_increment, tag = "equivalent", reason = "A default zero mask or comparison with 65536 declines the all-data shortcut and token68_tail validates the same remaining suffix")]
        token68_data_mask(value) != 0xffff {
            return crate::scalar::token68_tail(&bytes[offset..], offset != 0);
        }
        // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        offset += WIDTH;
    }
    if offset == 0 {
        return crate::scalar::is_token68(bytes);
    }
    if offset == bytes.len() {
        return true;
    }
    let final_offset = bytes.len() - WIDTH;
    let pointer = bytes.as_ptr().wrapping_add(final_offset).cast();
    // SAFETY: `offset >= WIDTH` guarantees `bytes.len() >= WIDTH` and this load ends at the slice end.
    let value = unsafe { _mm_loadu_si128(pointer) };
    let valid = token68_data_mask(value);
    if valid == 0xffff {
        return true;
    }
    let equals = _mm_movemask_epi8(_mm_cmpeq_epi8(value, _mm_set1_epi8(b'='.cast_signed())));
    if equals == 0 {
        return false;
    }
    let first = equals.trailing_zeros() as usize;
    let expected = (0xffff_i32 << first) & 0xffff;
    valid | equals == 0xffff && equals == expected
}

/// # Safety
///
/// The processor must support SSE4.2.
#[target_feature(enable = "sse4.2")]
pub(super) unsafe fn is_token68_sse42(bytes: &[u8]) -> bool {
    if
    // #[gamma::skip(cond.always_true, relational.lt_to_le, tag = "equivalent", reason = "The scalar token68 validator accepts the same byte grammar at every length, including one complete vector")]
    bytes.len() < WIDTH {
        return crate::scalar::is_token68(bytes);
    }
    let mut offset = 0;
    while
    // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "The following single-vector loop and overlapping tail classify both vectors when this loop stops one pair earlier")]
    offset +
    // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "A larger pair-loop minimum only defers data to the complete one-vector loop and scalar tail")]
    2 * WIDTH
        <= bytes.len()
    {
        #[cfg(test)]
        assert!(offset.checked_add(2 * WIDTH).is_some_and(|end| end <= bytes.len()));
        let first_pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + 2 * WIDTH <= bytes.len()` bounds this unaligned load.
        let first = unsafe { _mm_loadu_si128(first_pointer) };
        let second_pointer = bytes.as_ptr().wrapping_add(offset + WIDTH).cast();
        // SAFETY: `offset + 2 * WIDTH <= bytes.len()` bounds this unaligned load.
        let second = unsafe { _mm_loadu_si128(second_pointer) };
        if
        // #[gamma::skip(call.replace_with_default, call_result.default, cond.always_true, literal.int_increment, tag = "equivalent", reason = "A default zero mask or comparison with 65536 declines the all-data shortcut and token68_tail validates the same remaining suffix")]
        token68_valid_mask_sse42(first) != 0xffff || token68_valid_mask_sse42(second) != 0xffff {
            return crate::scalar::token68_tail(&bytes[offset..], offset != 0);
        }
        // #[gamma::skip(assign.add_to_mul, stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        offset +=
        // #[gamma::skip(arith.mul_to_div, literal.int_to_zero, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        // #[gamma::skip(arith.mul_to_add, literal.int_decrement, tag = "equivalent", reason = "Strides eighteen and sixteen are positive and smaller than this validated thirty-two-byte pair, so they overlap rather than skip bytes; the following vector loop and overlapping tail finish the same suffix")]
        2 * WIDTH;
    }
    while
    // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "The existing scalar or overlapping-window tail path classifies the final full vector if this loop stops one block earlier")]
    offset + WIDTH <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH <= bytes.len()` permits this unaligned 16-byte load.
        let value = unsafe { _mm_loadu_si128(pointer) };
        if
        // #[gamma::skip(call.replace_with_default, call_result.default, cond.always_true, literal.int_increment, tag = "equivalent", reason = "A default zero mask or comparison with 65536 declines the all-data shortcut and token68_tail validates the same remaining suffix")]
        token68_valid_mask_sse42(value) != 0xffff {
            return crate::scalar::token68_tail(&bytes[offset..], offset != 0);
        }
        // #[gamma::skip(assign.add_to_mul, stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        offset += WIDTH;
    }
    if
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "An exact vector boundary means every byte already passed the data mask; rechecking its final full vector returns the same true result")]
    offset == bytes.len() {
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "The short-input branch returned already; offset is a positive multiple of WIDTH, so it is neither zero nor one")]
        return offset != 0;
    }
    let final_offset = bytes.len() - WIDTH;
    let pointer = bytes.as_ptr().wrapping_add(final_offset).cast();
    // SAFETY: `bytes.len() >= WIDTH` and this load ends exactly at the slice end.
    let value = unsafe { _mm_loadu_si128(pointer) };
    let valid = token68_valid_mask_sse42(value);
    if valid == 0xffff {
        return true;
    }
    let equals = _mm_movemask_epi8(_mm_cmpeq_epi8(value, _mm_set1_epi8(b'='.cast_signed())));
    if equals == 0 {
        // #[gamma::skip(return_value.default, tag = "equivalent", reason = "This return value is already false, exactly bool::default()")]
        return false;
    }
    let first = equals.trailing_zeros() as usize;
    let expected = (0xffff_i32 << first)
        // #[gamma::skip(literal.int_decrement, tag = "equivalent", reason = "The preceding complete vector passed the data mask, so padding starts after bit zero in this overlapping tail; the shifted mask already clears bit zero")]
        & 0xffff;
    let padding_suffix = valid | equals == 0xffff && equals == expected;
    // #[gamma::skip(logical.and_remove_right, tag = "equivalent", reason = "A complete all-data vector precedes this tail, so the first padding position final_offset plus first is at least WIDTH and cannot be zero")]
    padding_suffix
        &&
        // #[gamma::skip(arith.add_to_mul, literal.int_increment, tag = "equivalent", reason = "A complete all-data vector precedes this tail; final_offset and first are positive and the first padding position is at least WIDTH, so both sum and product are nonzero and the sum cannot be one")]
        final_offset + first != 0
}

/// # Safety
///
/// The processor must support SSE2.
#[target_feature(enable = "sse2")]
pub(super) unsafe fn is_field_value(bytes: &[u8]) -> bool {
    let mut offset = 0;
    while
    // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "The existing scalar or overlapping-window tail path classifies the final full vector if this loop stops one block earlier")]
    offset + WIDTH <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH <= bytes.len()` permits this unaligned 16-byte load.
        let value = unsafe { _mm_loadu_si128(pointer) };
        let ascii = _mm_cmpgt_epi8(value, _mm_set1_epi8(-1));
        let control = _mm_and_si128(ascii, _mm_cmpgt_epi8(_mm_set1_epi8(0x20), value));
        let invalid_control = _mm_andnot_si128(_mm_cmpeq_epi8(value, _mm_set1_epi8(9)), control);
        let del = _mm_cmpeq_epi8(value, _mm_set1_epi8(0x7f));
        if _mm_movemask_epi8(_mm_or_si128(invalid_control, del)) != 0 {
            // #[gamma::skip(return_value.default, tag = "equivalent", reason = "This return value is already false, exactly bool::default()")]
            return false;
        }
        // #[gamma::skip(assign.add_to_mul, stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        offset += WIDTH;
    }
    if
    // #[gamma::skip(cond.always_true, logical.or_remove_right, arith.sub_to_add, arith.sub_to_div, relational.eq_to_ne, literal.int_decrement, literal.int_increment, tag = "equivalent", reason = "Both tail paths check the same field-value byte classes; an overlapping vector only repeats validated bytes, and offset == 0 prevents division by zero")]
    offset == 0 || bytes.len() - offset == 1 {
        return crate::scalar::is_field_value(&bytes[offset..]);
    }
    let pointer = bytes.as_ptr().wrapping_add(bytes.len() - WIDTH).cast();
    // SAFETY: at least one full vector was consumed and this load ends at the slice end.
    let value = unsafe { _mm_loadu_si128(pointer) };
    let ascii = _mm_cmpgt_epi8(value, _mm_set1_epi8(-1));
    let control = _mm_and_si128(ascii, _mm_cmpgt_epi8(_mm_set1_epi8(0x20), value));
    let invalid_control = _mm_andnot_si128(_mm_cmpeq_epi8(value, _mm_set1_epi8(9)), control);
    let del = _mm_cmpeq_epi8(value, _mm_set1_epi8(0x7f));
    _mm_movemask_epi8(_mm_or_si128(invalid_control, del)) == 0
}

/// # Safety
///
/// The processor must support SSE2, and `right.len()` must equal `left.len()`
/// because vector loads from both slices are bounded using `left.len()`.
#[target_feature(enable = "sse2")]
pub(super) unsafe fn eq_ignore_ascii_case(left: &[u8], right: &[u8]) -> bool {
    let mut offset = 0;
    while
    // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "The scalar slice comparison after the loop compares the final full vector when this loop stops one block earlier")]
    offset + WIDTH <= left.len() {
        let left_pointer = left.as_ptr().wrapping_add(offset).cast();
        // SAFETY: the dispatcher supplies equal-length slices and the loop bounds this load.
        let left_value = unsafe { _mm_loadu_si128(left_pointer) };
        let right_pointer = right.as_ptr().wrapping_add(offset).cast();
        // SAFETY: the dispatcher supplies equal-length slices and the loop bounds this load.
        let right_value = unsafe { _mm_loadu_si128(right_pointer) };
        if _mm_movemask_epi8(_mm_cmpeq_epi8(lower(left_value), lower(right_value))) != 0xffff {
            // #[gamma::skip(return_value.default, tag = "equivalent", reason = "This return value is already false, exactly bool::default()")]
            return false;
        }
        // #[gamma::skip(assign.add_to_mul, stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        offset += WIDTH;
    }
    if offset == 0 || offset == left.len() {
        return crate::scalar::eq_ignore_ascii_case(&left[offset..], &right[offset..]);
    }
    let tail = left.len() - WIDTH;
    // SAFETY: `offset >= WIDTH` guarantees `left.len() == right.len() >= WIDTH`.
    let left_value = unsafe { _mm_loadu_si128(left.as_ptr().wrapping_add(tail).cast()) };
    // SAFETY: `right.len() == left.len() >= WIDTH`.
    let right_value = unsafe { _mm_loadu_si128(right.as_ptr().wrapping_add(tail).cast()) };
    _mm_movemask_epi8(_mm_cmpeq_epi8(lower(left_value), lower(right_value))) == 0xffff
}

/// # Safety
///
/// The processor must support SSE2.
#[target_feature(enable = "sse2")]
pub(super) unsafe fn find_interesting(bytes: &[u8]) -> Option<usize> {
    let mut offset = 0;
    while
    // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "The existing scalar or overlapping-window tail path classifies the final full vector if this loop stops one block earlier")]
    offset + WIDTH <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH <= bytes.len()` permits this unaligned 16-byte load.
        let value = unsafe { _mm_loadu_si128(pointer) };
        let matches = b",;\"\\ \t".iter().fold(_mm_setzero_si128(), |mask, byte| {
            _mm_or_si128(mask, _mm_cmpeq_epi8(value, _mm_set1_epi8(byte.cast_signed())))
        });
        let found = _mm_movemask_epi8(matches);
        if found != 0 {
            return Some(offset + found.trailing_zeros() as usize);
        }
        // #[gamma::skip(assign.add_to_mul, stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        offset += WIDTH;
    }
    if offset == 0 || offset == bytes.len() {
        return crate::scalar::find_interesting(&bytes[offset..]).map(|index| offset + index);
    }
    let tail = bytes.len() - WIDTH;
    // SAFETY: `offset >= WIDTH` guarantees `bytes.len() >= WIDTH`; bytes in `tail..offset` matched nothing.
    let value = unsafe { _mm_loadu_si128(bytes.as_ptr().wrapping_add(tail).cast()) };
    let matches = b",;\"\\ \t".iter().fold(_mm_setzero_si128(), |mask, byte| {
        _mm_or_si128(mask, _mm_cmpeq_epi8(value, _mm_set1_epi8(byte.cast_signed())))
    });
    let found = _mm_movemask_epi8(matches);
    (found != 0).then(|| tail + found.trailing_zeros() as usize)
}

/// # Safety
///
/// The processor must support SSE2.
#[target_feature(enable = "sse2")]
pub(super) unsafe fn find_either(bytes: &[u8], first: u8, second: u8) -> Option<usize> {
    let mut offset = 0;
    while
    // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "The existing scalar or overlapping-window tail path classifies the final full vector if this loop stops one block earlier")]
    offset + WIDTH <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH <= bytes.len()` permits this unaligned 16-byte load.
        let value = unsafe { _mm_loadu_si128(pointer) };
        let matches = _mm_or_si128(
            _mm_cmpeq_epi8(value, _mm_set1_epi8(first.cast_signed())),
            _mm_cmpeq_epi8(value, _mm_set1_epi8(second.cast_signed())),
        );
        let found = _mm_movemask_epi8(matches);
        if found != 0 {
            return Some(offset + found.trailing_zeros() as usize);
        }
        // #[gamma::skip(assign.add_to_mul, stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        offset += WIDTH;
    }
    if offset == 0 || offset == bytes.len() {
        return crate::scalar::find_either(&bytes[offset..], first, second).map(|index| offset + index);
    }
    let tail = bytes.len() - WIDTH;
    // SAFETY: `offset >= WIDTH` guarantees `bytes.len() >= WIDTH`; bytes in `tail..offset` matched nothing.
    let value = unsafe { _mm_loadu_si128(bytes.as_ptr().wrapping_add(tail).cast()) };
    let matches = _mm_or_si128(
        _mm_cmpeq_epi8(value, _mm_set1_epi8(first.cast_signed())),
        _mm_cmpeq_epi8(value, _mm_set1_epi8(second.cast_signed())),
    );
    let found = _mm_movemask_epi8(matches);
    (found != 0).then(|| tail + found.trailing_zeros() as usize)
}

/// Scans a reference with one nibble-table lookup per lane.
///
/// # Safety
///
/// The processor must support SSSE3, and `bytes.len()` must be at least
/// `WIDTH` because every block is loaded relative to a full vector of input.
#[target_feature(enable = "ssse3")]
pub(super) unsafe fn is_simple_uri_tail_ssse3(bytes: &[u8]) -> bool {
    if
    // #[gamma::skip(cond.always_false, relational.le_to_lt, arith.mul_to_add, arith.mul_to_div, literal.int_decrement, literal.int_to_zero, tag = "equivalent", reason = "These smaller cutoffs only select the complete loop-and-overlap implementation instead of the two-vector shortcut")]
    bytes.len() <= 2 * WIDTH {
        let head_pointer = bytes.as_ptr().cast();
        // SAFETY: the caller guarantees at least `WIDTH` bytes.
        let head = unsafe { _mm_loadu_si128(head_pointer) };
        let final_offset = bytes.len() - WIDTH;
        let tail_pointer = bytes.as_ptr().wrapping_add(final_offset).cast();
        // SAFETY: this load ends exactly at the end of the slice.
        let tail = unsafe { _mm_loadu_si128(tail_pointer) };
        let head_rejects = simple_uri_reject_mask_ssse3(head);
        let tail_rejects = simple_uri_reject_mask_ssse3(tail);
        // Lanes shared by both blocks are rejected in `head` too, so the overlap only has to
        // be masked off once a rejected lane forces the fragment count to be exact.
        if
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "For zero reject masks the following fragment_count calls both return Some(0), so declining this shortcut still returns true")]
        head_rejects | tail_rejects == 0 {
            return true;
        }
        let repeated = (1_u32 << (2 * WIDTH - bytes.len())) - 1;
        let (Some(head_hashes), Some(tail_hashes)) = (fragment_count(head, head_rejects), fragment_count(tail, tail_rejects & !repeated))
        else {
            // #[gamma::skip(return_value.default, tag = "equivalent", reason = "This return value is already false, exactly bool::default()")]
            return false;
        };
        return head_hashes + tail_hashes <= 1;
    }
    let mut offset = 0;
    let mut hashes = 0_u32;
    while
    // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "The existing scalar or overlapping-window tail path classifies the final full vector if this loop stops one block earlier")]
    offset + WIDTH <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH <= bytes.len()` permits this unaligned 16-byte load.
        let value = unsafe { _mm_loadu_si128(pointer) };
        let rejects = simple_uri_reject_mask_ssse3(value);
        if
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Processing an all-zero reject mask adds zero fragments and cannot fail; hashes was already checked to be at most one")]
        rejects != 0 {
            let Some(count) = fragment_count(value, rejects) else {
                // #[gamma::skip(return_value.default, tag = "equivalent", reason = "This return value is already false, exactly bool::default()")]
                return false;
            };
            hashes += count;
            if hashes > 1 {
                // #[gamma::skip(return_value.default, tag = "equivalent", reason = "This return value is already false, exactly bool::default()")]
                return false;
            }
        }
        // #[gamma::skip(assign.add_to_mul, stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        offset += WIDTH;
    }
    if
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "At an exact boundary the overlap mask removes all lanes of the already validated final vector, leaving zero rejects and the same true result")]
    offset == bytes.len() {
        return true;
    }
    let final_offset = bytes.len() - WIDTH;
    let pointer = bytes.as_ptr().wrapping_add(final_offset).cast();
    // SAFETY: the caller guarantees `bytes.len() >= WIDTH`, so this load ends at the slice end.
    let value = unsafe { _mm_loadu_si128(pointer) };
    let repeated = (1_u32 << (offset - final_offset)) - 1;
    let rejects = simple_uri_reject_mask_ssse3(value) & !repeated;
    if
    // #[gamma::skip(cond.always_false, literal.int_increment, tag = "equivalent", reason = "With no rejects fragment_count returns Some(0) and hashes is already at most one; bit zero is masked as overlap, so a reject mask of one is unreachable")]
    rejects == 0 {
        return true;
    }
    let Some(count) = fragment_count(value, rejects) else {
        // #[gamma::skip(return_value.default, tag = "equivalent", reason = "This return value is already false, exactly bool::default()")]
        return false;
    };
    hashes + count <= 1
}

/// Checks that every byte is a base64 alphabet character.
///
/// # Safety
///
/// The processor must support SSE4.2, and `bytes.len()` must be at least `WIDTH`
/// because every block is loaded relative to a full vector of input.
#[target_feature(enable = "sse4.2")]
pub(super) unsafe fn all_base64_alphabet_sse42(bytes: &[u8]) -> bool {
    if
    // #[gamma::skip(cond.always_false, relational.le_to_lt, arith.mul_to_add, arith.mul_to_div, literal.int_decrement, literal.int_to_zero, tag = "equivalent", reason = "These smaller cutoffs only select the complete loop-and-overlap implementation instead of the two-vector shortcut")]
    bytes.len() <= 2 * WIDTH {
        let head_pointer = bytes.as_ptr().cast();
        // SAFETY: the caller guarantees at least `WIDTH` bytes.
        let head = unsafe { _mm_loadu_si128(head_pointer) };
        let tail_pointer = bytes.as_ptr().wrapping_add(bytes.len() - WIDTH).cast();
        // SAFETY: this load ends exactly at the end of the slice.
        let tail = unsafe { _mm_loadu_si128(tail_pointer) };
        return base64_reject_mask_sse42(head) | base64_reject_mask_sse42(tail) == 0;
    }
    let mut offset = 0;
    while
    // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "The existing scalar or overlapping-window tail path classifies the final full vector if this loop stops one block earlier")]
    offset + WIDTH <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH <= bytes.len()` permits this unaligned 16-byte load.
        let value = unsafe { _mm_loadu_si128(pointer) };
        if base64_reject_mask_sse42(value) != 0 {
            // #[gamma::skip(return_value.default, tag = "equivalent", reason = "This return value is already false, exactly bool::default()")]
            return false;
        }
        // #[gamma::skip(assign.add_to_mul, stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        offset += WIDTH;
    }
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "At an exact vector boundary the fallback only reloads and revalidates the final vector that the loop already accepted")]
    if offset == bytes.len() {
        return true;
    }
    let pointer = bytes.as_ptr().wrapping_add(bytes.len() - WIDTH).cast();
    // SAFETY: the caller guarantees `bytes.len() >= WIDTH`, so this load ends at the slice end.
    let value = unsafe { _mm_loadu_si128(pointer) };
    base64_reject_mask_sse42(value) == 0
}

/// Checks that every byte is a base64 alphabet character using range compares.
///
/// # Safety
///
/// The processor must support SSE2, and `bytes.len()` must be at least `WIDTH`
/// because every block is loaded relative to a full vector of input.
#[target_feature(enable = "sse2")]
pub(super) unsafe fn all_base64_alphabet_sse2(bytes: &[u8]) -> bool {
    if
    // #[gamma::skip(cond.always_false, relational.le_to_lt, arith.mul_to_add, arith.mul_to_div, literal.int_decrement, literal.int_to_zero, tag = "equivalent", reason = "These smaller cutoffs only select the complete loop-and-overlap implementation instead of the two-vector shortcut")]
    bytes.len() <= 2 * WIDTH {
        let head_pointer = bytes.as_ptr().cast();
        // SAFETY: the caller guarantees at least `WIDTH` bytes.
        let head = unsafe { _mm_loadu_si128(head_pointer) };
        let tail_pointer = bytes.as_ptr().wrapping_add(bytes.len() - WIDTH).cast();
        // SAFETY: this load ends exactly at the end of the slice.
        let tail = unsafe { _mm_loadu_si128(tail_pointer) };
        return base64_reject_mask(head) | base64_reject_mask(tail) == 0;
    }
    let mut offset = 0;
    while
    // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "The existing scalar or overlapping-window tail path classifies the final full vector if this loop stops one block earlier")]
    offset + WIDTH <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH <= bytes.len()` permits this unaligned 16-byte load.
        let value = unsafe { _mm_loadu_si128(pointer) };
        if base64_reject_mask(value) != 0 {
            // #[gamma::skip(return_value.default, tag = "equivalent", reason = "This return value is already false, exactly bool::default()")]
            return false;
        }
        // #[gamma::skip(assign.add_to_mul, stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        offset += WIDTH;
    }
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "At an exact vector boundary the fallback only reloads and revalidates the final vector that the loop already accepted")]
    if offset == bytes.len() {
        return true;
    }
    let pointer = bytes.as_ptr().wrapping_add(bytes.len() - WIDTH).cast();
    // SAFETY: the caller guarantees `bytes.len() >= WIDTH`, so this load ends at the slice end.
    let value = unsafe { _mm_loadu_si128(pointer) };
    base64_reject_mask(value) == 0
}

/// Scans a reference with one packed range comparison per block.
///
/// # Safety
///
/// The processor must support SSE4.2, and `bytes.len()` must be at least `WIDTH`
/// because every block is loaded relative to a full vector of input.
#[target_feature(enable = "sse4.2")]
pub(super) unsafe fn is_simple_uri_tail_sse42(bytes: &[u8]) -> bool {
    if
    // #[gamma::skip(cond.always_false, relational.le_to_lt, arith.mul_to_add, arith.mul_to_div, literal.int_decrement, literal.int_to_zero, tag = "equivalent", reason = "These smaller cutoffs only select the complete loop-and-overlap implementation instead of the two-vector shortcut")]
    bytes.len() <= 2 * WIDTH {
        let head_pointer = bytes.as_ptr().cast();
        // SAFETY: the caller guarantees at least `WIDTH` bytes.
        let head = unsafe { _mm_loadu_si128(head_pointer) };
        let final_offset = bytes.len() - WIDTH;
        let tail_pointer = bytes.as_ptr().wrapping_add(final_offset).cast();
        // SAFETY: this load ends exactly at the end of the slice.
        let tail = unsafe { _mm_loadu_si128(tail_pointer) };
        let head_rejects = simple_uri_reject_mask_sse42(head);
        let tail_rejects = simple_uri_reject_mask_sse42(tail);
        // Lanes shared by both blocks are rejected in `head` too, so the overlap only has to
        // be masked off once a rejected lane forces the fragment count to be exact.
        if
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "For zero reject masks the following fragment_count calls both return Some(0), so declining this shortcut still returns true")]
        head_rejects | tail_rejects == 0 {
            return true;
        }
        let repeated = (1_u32 << (2 * WIDTH - bytes.len())) - 1;
        let (Some(head_hashes), Some(tail_hashes)) = (fragment_count(head, head_rejects), fragment_count(tail, tail_rejects & !repeated))
        else {
            // #[gamma::skip(return_value.default, tag = "equivalent", reason = "This return value is already false, exactly bool::default()")]
            return false;
        };
        return head_hashes + tail_hashes <= 1;
    }
    let mut offset = 0;
    let mut hashes = 0_u32;
    while
    // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "The existing scalar or overlapping-window tail path classifies the final full vector if this loop stops one block earlier")]
    offset + WIDTH <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH <= bytes.len()` permits this unaligned 16-byte load.
        let value = unsafe { _mm_loadu_si128(pointer) };
        let rejects = simple_uri_reject_mask_sse42(value);
        if
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Processing an all-zero reject mask adds zero fragments and cannot fail; hashes was already checked to be at most one")]
        rejects != 0 {
            let Some(count) = fragment_count(value, rejects) else {
                // #[gamma::skip(return_value.default, tag = "equivalent", reason = "This return value is already false, exactly bool::default()")]
                return false;
            };
            hashes += count;
            if hashes > 1 {
                // #[gamma::skip(return_value.default, tag = "equivalent", reason = "This return value is already false, exactly bool::default()")]
                return false;
            }
        }
        // #[gamma::skip(assign.add_to_mul, stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        offset += WIDTH;
    }
    if
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "At an exact boundary the overlap mask removes all lanes of the already validated final vector, leaving zero rejects and the same true result")]
    offset == bytes.len() {
        return true;
    }
    let final_offset = bytes.len() - WIDTH;
    let pointer = bytes.as_ptr().wrapping_add(final_offset).cast();
    // SAFETY: the caller guarantees `bytes.len() >= WIDTH`, so this load ends at the slice end.
    let value = unsafe { _mm_loadu_si128(pointer) };
    let repeated = (1_u32 << (offset - final_offset)) - 1;
    let rejects = simple_uri_reject_mask_sse42(value) & !repeated;
    if
    // #[gamma::skip(cond.always_false, literal.int_increment, tag = "equivalent", reason = "With no rejects fragment_count returns Some(0) and hashes is already at most one; bit zero is masked as overlap, so a reject mask of one is unreachable")]
    rejects == 0 {
        return true;
    }
    let Some(count) = fragment_count(value, rejects) else {
        // #[gamma::skip(return_value.default, tag = "equivalent", reason = "This return value is already false, exactly bool::default()")]
        return false;
    };
    hashes + count <= 1
}

/// Scans a reference with range compares instead of a nibble table.
///
/// # Safety
///
/// The processor must support SSE2, and `bytes.len()` must be at least `WIDTH`
/// because every block is loaded relative to a full vector of input.
#[target_feature(enable = "sse2")]
pub(super) unsafe fn is_simple_uri_tail_sse2(bytes: &[u8]) -> bool {
    if
    // #[gamma::skip(cond.always_false, relational.le_to_lt, arith.mul_to_add, arith.mul_to_div, literal.int_decrement, literal.int_to_zero, tag = "equivalent", reason = "These smaller cutoffs only select the complete loop-and-overlap implementation instead of the two-vector shortcut")]
    bytes.len() <= 2 * WIDTH {
        let head_pointer = bytes.as_ptr().cast();
        // SAFETY: the caller guarantees at least `WIDTH` bytes.
        let head = unsafe { _mm_loadu_si128(head_pointer) };
        let final_offset = bytes.len() - WIDTH;
        let tail_pointer = bytes.as_ptr().wrapping_add(final_offset).cast();
        // SAFETY: this load ends exactly at the end of the slice.
        let tail = unsafe { _mm_loadu_si128(tail_pointer) };
        let head_rejects = simple_uri_reject_mask(head);
        let tail_rejects = simple_uri_reject_mask(tail);
        // Lanes shared by both blocks are rejected in `head` too, so the overlap only has to
        // be masked off once a rejected lane forces the fragment count to be exact.
        if
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "For zero reject masks the following fragment_count calls both return Some(0), so declining this shortcut still returns true")]
        head_rejects | tail_rejects == 0 {
            return true;
        }
        let repeated = (1_u32 << (2 * WIDTH - bytes.len())) - 1;
        let (Some(head_hashes), Some(tail_hashes)) = (fragment_count(head, head_rejects), fragment_count(tail, tail_rejects & !repeated))
        else {
            // #[gamma::skip(return_value.default, tag = "equivalent", reason = "This return value is already false, exactly bool::default()")]
            return false;
        };
        return head_hashes + tail_hashes <= 1;
    }
    let mut offset = 0;
    let mut hashes = 0_u32;
    while
    // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "The existing scalar or overlapping-window tail path classifies the final full vector if this loop stops one block earlier")]
    offset + WIDTH <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH <= bytes.len()` permits this unaligned 16-byte load.
        let value = unsafe { _mm_loadu_si128(pointer) };
        let rejects = simple_uri_reject_mask(value);
        if
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Processing an all-zero reject mask adds zero fragments and cannot fail; hashes was already checked to be at most one")]
        rejects != 0 {
            let Some(count) = fragment_count(value, rejects) else {
                // #[gamma::skip(return_value.default, tag = "equivalent", reason = "This return value is already false, exactly bool::default()")]
                return false;
            };
            hashes += count;
            if hashes > 1 {
                // #[gamma::skip(return_value.default, tag = "equivalent", reason = "This return value is already false, exactly bool::default()")]
                return false;
            }
        }
        // #[gamma::skip(assign.add_to_mul, stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        offset += WIDTH;
    }
    if
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "At an exact boundary the overlap mask removes all lanes of the already validated final vector, leaving zero rejects and the same true result")]
    offset == bytes.len() {
        return true;
    }
    let final_offset = bytes.len() - WIDTH;
    let pointer = bytes.as_ptr().wrapping_add(final_offset).cast();
    // SAFETY: the caller guarantees `bytes.len() >= WIDTH`, so this load ends at the slice end.
    let value = unsafe { _mm_loadu_si128(pointer) };
    let repeated = (1_u32 << (offset - final_offset)) - 1;
    let rejects = simple_uri_reject_mask(value) & !repeated;
    if
    // #[gamma::skip(cond.always_false, literal.int_increment, tag = "equivalent", reason = "With no rejects fragment_count returns Some(0) and hashes is already at most one; bit zero is masked as overlap, so a reject mask of one is unreachable")]
    rejects == 0 {
        return true;
    }
    let Some(count) = fragment_count(value, rejects) else {
        // #[gamma::skip(return_value.default, tag = "equivalent", reason = "This return value is already false, exactly bool::default()")]
        return false;
    };
    hashes + count <= 1
}

/// Scans a comma-separated token list with one packed range comparison per block.
///
/// # Safety
///
/// The processor must support SSE4.2, and `bytes.len()` must be at least
/// `WIDTH` because the trailing run is folded from a full vector of input.
#[target_feature(enable = "sse4.2")]
pub(super) unsafe fn scan_token_list_sse42(bytes: &[u8], empty: EmptyMembers) -> TokenListScan {
    let mut state = ListScan::new();
    let mut offset = 0;
    while
    // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "The existing scalar or overlapping-window tail path classifies the final full vector if this loop stops one block earlier")]
    offset + WIDTH <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH <= bytes.len()` permits this unaligned 16-byte load.
        let value = unsafe { _mm_loadu_si128(pointer) };
        if !state.push_block(token_mask_sse42(value), ows_mask(value), comma_mask(value)) {
            return TokenListScan::Rejected;
        }
        offset += WIDTH;
    }
    if offset == bytes.len() {
        return state.finish(&[], empty);
    }
    let final_offset = bytes.len() - WIDTH;
    let pointer = bytes.as_ptr().wrapping_add(final_offset).cast();
    // SAFETY: the caller guarantees `bytes.len() >= WIDTH`, so this load ends at the slice end.
    let value = unsafe { _mm_loadu_si128(pointer) };
    let shift = shift_of(offset, final_offset);
    if !state.push_partial_block(
        token_mask_sse42(value) >> shift,
        ows_mask(value) >> shift,
        comma_mask(value) >> shift,
        WIDTH_LANES - shift,
    ) {
        return TokenListScan::Rejected;
    }
    state.finish(&[], empty)
}

/// Scans a token list of one to two vectors as a single fold.
///
/// # Safety
///
/// The processor must support SSE4.2, `bytes.len()` must be at least `WIDTH`
/// and at most twice it, and `two` must say whether the line runs past the
/// first vector, because both vectors are loaded whole.
#[target_feature(enable = "sse4.2")]
#[inline]
pub(super) unsafe fn scan_short_token_list_sse42(bytes: &[u8], empty: EmptyMembers, two: bool) -> TokenListScan {
    let last = bytes.len() - WIDTH;
    // SAFETY: the caller guarantees at least `WIDTH` bytes from either end.
    let (first, final_value) = unsafe { short_windows(bytes, last) };
    let mut state = ListScan::new();
    let folded = if
    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "two can be false only for a WIDTH-byte input; then last is zero, the duplicate high mask is shifted away entirely, and push_line folds exactly the same WIDTH lanes as push_block")]
    two {
        let shift = WIDTH_LANES - lanes_of(last);
        state.push_line(
            list::join_lanes(token_mask_sse42(first), token_mask_sse42(final_value), shift),
            list::join_lanes(ows_mask(first), ows_mask(final_value), shift),
            list::join_lanes(comma_mask(first), comma_mask(final_value), shift),
            WIDTH_LANES + lanes_of(last),
        )
    } else {
        state.push_block(token_mask_sse42(first), ows_mask(first), comma_mask(first))
    };
    if
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "A failed fold sets ListScan to STATE_REJECTED; finish independently returns Rejected for that absorbing state")]
    !folded {
        return TokenListScan::Rejected;
    }
    state.finish(&[], empty)
}

/// Scans a token list of one to two vectors as a single fold.
///
/// # Safety
///
/// The processor must support SSE2, `bytes.len()` must be at least `WIDTH`
/// and at most twice it, and `two` must say whether the line runs past the
/// first vector, because both vectors are loaded whole.
#[target_feature(enable = "sse2")]
#[inline]
pub(super) unsafe fn scan_short_token_list_sse2(bytes: &[u8], empty: EmptyMembers, two: bool) -> TokenListScan {
    let last = bytes.len() - WIDTH;
    // SAFETY: the caller guarantees at least `WIDTH` bytes from either end.
    let (first, final_value) = unsafe { short_windows(bytes, last) };
    let mut state = ListScan::new();
    let folded = if
    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "two can be false only for a WIDTH-byte input; then last is zero, the duplicate high mask is shifted away entirely, and push_line folds exactly the same WIDTH lanes as push_block")]
    two {
        let shift = WIDTH_LANES - lanes_of(last);
        state.push_line(
            list::join_lanes(token_mask(first).cast_unsigned(), token_mask(final_value).cast_unsigned(), shift),
            list::join_lanes(ows_mask(first), ows_mask(final_value), shift),
            list::join_lanes(comma_mask(first), comma_mask(final_value), shift),
            WIDTH_LANES + lanes_of(last),
        )
    } else {
        state.push_block(token_mask(first).cast_unsigned(), ows_mask(first), comma_mask(first))
    };
    if
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "A failed fold sets ListScan to STATE_REJECTED; finish independently returns Rejected for that absorbing state")]
    !folded {
        return TokenListScan::Rejected;
    }
    state.finish(&[], empty)
}

/// Loads the vector a line opens with and the vector it ends with.
///
/// # Safety
///
/// The processor must support SSE2, and `bytes` must hold at least `WIDTH`
/// bytes from offset zero and at least `WIDTH` bytes from `last`.
#[target_feature(enable = "sse2")]
unsafe fn short_windows(bytes: &[u8], last: usize) -> (__m128i, __m128i) {
    let head = bytes.as_ptr().cast();
    let tail = bytes.as_ptr().wrapping_add(last).cast();
    // SAFETY: the caller guarantees a whole vector at offset zero.
    let first = unsafe { _mm_loadu_si128(head) };
    // SAFETY: the caller guarantees a whole vector at `last`.
    let final_value = unsafe { _mm_loadu_si128(tail) };
    (first, final_value)
}

/// The lane count an offset within one vector stands for.
fn lanes_of(offset: usize) -> u32 {
    u32::try_from(offset).unwrap_or(WIDTH_LANES)
}

/// The number of lanes an overlapping final block repeats.
///
/// Both offsets index the same line and the reload starts no later than the
/// bytes still owed, so the difference is smaller than one vector and the
/// masks keep every lane the scan has not folded yet.
fn shift_of(offset: usize, final_offset: usize) -> u32 {
    u32::try_from(offset - final_offset).unwrap_or(WIDTH_LANES)
}

/// Scans a comma-separated token list with range compares instead of a nibble table.
///
/// # Safety
///
/// The processor must support SSE2, and `bytes.len()` must be at least `WIDTH`
/// because the trailing run is folded from a full vector of input.
#[target_feature(enable = "sse2")]
pub(super) unsafe fn scan_token_list_sse2(bytes: &[u8], empty: EmptyMembers) -> TokenListScan {
    let mut state = ListScan::new();
    let mut offset = 0;
    while
    // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "The existing scalar or overlapping-window tail path classifies the final full vector if this loop stops one block earlier")]
    offset + WIDTH <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH <= bytes.len()` permits this unaligned 16-byte load.
        let value = unsafe { _mm_loadu_si128(pointer) };
        let tokens = token_mask(value).cast_unsigned();
        if !state.push_block(tokens, ows_mask(value), comma_mask(value)) {
            return TokenListScan::Rejected;
        }
        offset += WIDTH;
    }
    if offset == bytes.len() {
        return state.finish(&[], empty);
    }
    let final_offset = bytes.len() - WIDTH;
    let pointer = bytes.as_ptr().wrapping_add(final_offset).cast();
    // SAFETY: the caller guarantees `bytes.len() >= WIDTH`, so this load ends at the slice end.
    let value = unsafe { _mm_loadu_si128(pointer) };
    let shift = shift_of(offset, final_offset);
    if !state.push_partial_block(
        token_mask(value).cast_unsigned() >> shift,
        ows_mask(value) >> shift,
        comma_mask(value) >> shift,
        WIDTH_LANES - shift,
    ) {
        return TokenListScan::Rejected;
    }
    state.finish(&[], empty)
}

/// Classifies one window for the byte-range grammar.
///
/// Digits fall out of one biased unsigned clamp, and the three delimiters and
/// the leading-zero marker are plain equality comparisons, so the whole
/// classification is five compares and five movemasks.
///
/// # Safety
///
/// The processor must support SSE2.
#[inline]
#[target_feature(enable = "sse2")]
pub(super) unsafe fn range_masks(window: &[u8; WINDOW]) -> RangeMasks {
    let pointer = window.as_ptr().cast();
    // SAFETY: the window is exactly 16 bytes, so this unaligned load stays in bounds.
    let value = unsafe { _mm_loadu_si128(pointer) };
    let biased = _mm_sub_epi8(value, _mm_set1_epi8(b'0'.cast_signed()));
    let clamped = _mm_min_epu8(biased, _mm_set1_epi8(9));
    let digits = _mm_cmpeq_epi8(clamped, biased);
    let zeros = _mm_cmpeq_epi8(value, _mm_set1_epi8(b'0'.cast_signed()));
    let dashes = _mm_cmpeq_epi8(value, _mm_set1_epi8(b'-'.cast_signed()));
    let commas = _mm_cmpeq_epi8(value, _mm_set1_epi8(b','.cast_signed()));
    let spaces = _mm_or_si128(
        _mm_cmpeq_epi8(value, _mm_set1_epi8(b' '.cast_signed())),
        _mm_cmpeq_epi8(value, _mm_set1_epi8(b'\t'.cast_signed())),
    );
    RangeMasks {
        digits: _mm_movemask_epi8(digits).cast_unsigned(),
        dashes: _mm_movemask_epi8(dashes).cast_unsigned(),
        commas: _mm_movemask_epi8(commas).cast_unsigned(),
        spaces: _mm_movemask_epi8(spaces).cast_unsigned(),
        zeros: _mm_movemask_epi8(zeros).cast_unsigned(),
    }
}

/// Marks the `tchar` lanes with one packed range comparison and one compare.
///
/// The eight ranges hold every `tchar` except `|` and `~`, which are the only
/// two bytes that survive forcing bit one on and comparing against `~`. A `NUL`
/// lane truncates the implicit string, so lanes after it report no token; that
/// only ever removes token lanes, and a `NUL` is outside every list class, so
/// the block is rejected before the classification is consulted.
#[target_feature(enable = "sse4.2")]
fn token_mask_sse42(value: __m128i) -> u32 {
    const RANGES: &[u8; 16] = b"!!#'*+-.09AZ^`az";

    let ranges_pointer = RANGES.as_ptr().cast();
    // SAFETY: `RANGES` is exactly 16 bytes, so this unaligned load stays in bounds.
    let ranges = unsafe { _mm_loadu_si128(ranges_pointer) };
    let in_ranges = _mm_cmpistrm::<{ _SIDD_UBYTE_OPS | _SIDD_CMP_RANGES | _SIDD_UNIT_MASK | _SIDD_POSITIVE_POLARITY }>(ranges, value);
    let raised = _mm_or_si128(value, _mm_set1_epi8(2));
    let bar_or_tilde = _mm_cmpeq_epi8(raised, _mm_set1_epi8(b'~'.cast_signed()));
    _mm_movemask_epi8(_mm_or_si128(in_ranges, bar_or_tilde)).cast_unsigned()
}

/// Marks the optional-whitespace lanes.
#[target_feature(enable = "sse2")]
fn ows_mask(value: __m128i) -> u32 {
    let space = _mm_cmpeq_epi8(value, _mm_set1_epi8(b' '.cast_signed()));
    let tab = _mm_cmpeq_epi8(value, _mm_set1_epi8(b'\t'.cast_signed()));
    _mm_movemask_epi8(_mm_or_si128(space, tab)).cast_unsigned()
}

/// Marks the comma lanes.
#[target_feature(enable = "sse2")]
fn comma_mask(value: __m128i) -> u32 {
    _mm_movemask_epi8(_mm_cmpeq_epi8(value, _mm_set1_epi8(b','.cast_signed()))).cast_unsigned()
}

#[target_feature(enable = "sse2")]
fn token_mask(value: __m128i) -> i32 {
    let mut mask = _mm_or_si128(in_range(value, b'0', b'9'), in_range(value, b'A', b'Z'));
    mask = _mm_or_si128(mask, in_range(value, b'a', b'z'));
    let mask = b"!#$%&'*+-.^_`|~".iter().fold(mask, |mask, byte| {
        _mm_or_si128(mask, _mm_cmpeq_epi8(value, _mm_set1_epi8(byte.cast_signed())))
    });
    _mm_movemask_epi8(mask)
}

#[target_feature(enable = "sse2")]
fn token68_data_mask(value: __m128i) -> i32 {
    let digit = in_range(value, b'0', b'9');
    let folded = _mm_or_si128(value, _mm_set1_epi8(0x20));
    let alpha = in_range(folded, b'a', b'z');
    let plus_to_slash = in_range(value, b'+', b'/');
    let symbols = _mm_andnot_si128(_mm_cmpeq_epi8(value, _mm_set1_epi8(b','.cast_signed())), plus_to_slash);
    let underscore = _mm_cmpeq_epi8(value, _mm_set1_epi8(b'_'.cast_signed()));
    let tilde = _mm_cmpeq_epi8(value, _mm_set1_epi8(b'~'.cast_signed()));
    _mm_movemask_epi8(_mm_or_si128(
        _mm_or_si128(digit, alpha),
        _mm_or_si128(symbols, _mm_or_si128(underscore, tilde)),
    ))
}

/// Marks the token68 data lanes with a single packed range comparison.
///
/// The `=` padding is deliberately excluded so callers can locate it themselves.
#[target_feature(enable = "sse4.2")]
fn token68_valid_mask_sse42(value: __m128i) -> i32 {
    const RANGES: [u8; 16] = [
        b'0', b'9', b'A', b'Z', b'a', b'z', b'+', b'+', b'-', b'/', b'_', b'_', b'~', b'~', 0, 0,
    ];

    let ranges_pointer = RANGES.as_ptr().cast();
    // SAFETY: `RANGES` is exactly 16 bytes, so this unaligned load stays in bounds.
    let ranges = unsafe { _mm_loadu_si128(ranges_pointer) };
    // Use `_SIDD_UNIT_MASK` + `_mm_movemask_epi8` rather than `_SIDD_BIT_MASK` (`imm8 = 0x04`),
    // which Valgrind's VEX decoder does not support.
    let matched = _mm_cmpistrm::<{ _SIDD_UBYTE_OPS | _SIDD_CMP_RANGES | _SIDD_UNIT_MASK | _SIDD_POSITIVE_POLARITY }>(ranges, value);
    _mm_movemask_epi8(matched)
}

/// Counts the `#` lanes among the rejected ones, or reports a lane that cannot start a fragment.
///
/// Returns `None` when any rejected lane holds something other than `#`, which means the
/// reference is outside the guaranteed-valid subset and needs the full parser.
#[target_feature(enable = "sse2")]
fn fragment_count(value: __m128i, rejects: u32) -> Option<u32> {
    let hashes = hash_mask(value) & rejects;
    (rejects & !hashes == 0).then(|| hashes.count_ones())
}

/// Marks the lanes outside the base64 alphabet with one packed range comparison.
///
/// `/` and the digits are contiguous, so the alphabet needs only four ranges. A `NUL` lane ends
/// the implicit string and forces every later lane to be reported as rejected, which is the
/// right answer because `NUL` is outside the alphabet and already rejects the whole input.
#[target_feature(enable = "sse4.2")]
fn base64_reject_mask_sse42(value: __m128i) -> u32 {
    const RANGES: [u8; 16] = [b'+', b'+', b'/', b'9', b'A', b'Z', b'a', b'z', 0, 0, 0, 0, 0, 0, 0, 0];

    let ranges_pointer = RANGES.as_ptr().cast();
    // SAFETY: `RANGES` is exactly 16 bytes, so this unaligned load stays in bounds.
    let ranges = unsafe { _mm_loadu_si128(ranges_pointer) };
    let rejected = _mm_cmpistrm::<{ _SIDD_UBYTE_OPS | _SIDD_CMP_RANGES | _SIDD_BIT_MASK | _SIDD_NEGATIVE_POLARITY }>(ranges, value);
    _mm_cvtsi128_si32(rejected).cast_unsigned()
}

/// Marks the lanes outside the base64 alphabet with range compares.
#[target_feature(enable = "sse2")]
fn base64_reject_mask(value: __m128i) -> u32 {
    let digit_or_slash = in_range(value, b'/', b'9');
    let letter = in_range(_mm_or_si128(value, _mm_set1_epi8(0x20)), b'a', b'z');
    let plus = _mm_cmpeq_epi8(value, _mm_set1_epi8(b'+'.cast_signed()));
    let accepted = _mm_or_si128(_mm_or_si128(digit_or_slash, letter), plus);
    !_mm_movemask_epi8(accepted).cast_unsigned() & 0xffff
}

/// Marks the lanes outside the separator-free URI subset with one packed range comparison.
///
/// The subset is exactly eight ranges, which is the widest set `pcmpistrm` can hold, so a single
/// instruction classifies a whole block. `#` is excluded because callers count fragments
/// separately. A `NUL` lane ends the implicit string, and every lane past it is reported as
/// rejected, which only ever sends the caller to the full parser.
#[target_feature(enable = "sse4.2")]
fn simple_uri_reject_mask_sse42(value: __m128i) -> u32 {
    const RANGES: &[u8; 16] = b"!!$$&;==?Z__az~~";

    let ranges_pointer = RANGES.as_ptr().cast();
    // SAFETY: `RANGES` is exactly 16 bytes, so this unaligned load stays in bounds.
    let ranges = unsafe { _mm_loadu_si128(ranges_pointer) };
    let rejected = _mm_cmpistrm::<{ _SIDD_UBYTE_OPS | _SIDD_CMP_RANGES | _SIDD_BIT_MASK | _SIDD_NEGATIVE_POLARITY }>(ranges, value);
    _mm_cvtsi128_si32(rejected).cast_unsigned()
}

/// Const-derives the SSSE3 `pshufb` low-nibble lookup table for the separator-free
/// RFC 3986 URI subset (excluding `#`, which is counted separately).
///
/// Entry `low` (`0..16`) holds a bitmask of high nibbles `h` (`0..8`) for which
/// `(h << 4) | low` belongs to `unreserved / sub-delims / ":" / "@" / "/" / "?"`.
const fn simple_uri_ssse3_low_nibble_words() -> (i64, i64) {
    let mut table = [0_u8; 16];
    let mut high = 0_u8;
    while high < 8 {
        let mut low = 0_u8;
        while low < 16 {
            let byte = (high << 4) | low;
            let accepted = byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'-' | b'.'
                        | b'_'
                        | b'~'
                        | b'!'
                        | b'$'
                        | b'&'
                        | b'\''
                        | b'('
                        | b')'
                        | b'*'
                        | b'+'
                        | b','
                        | b';'
                        | b'='
                        | b':'
                        | b'@'
                        | b'/'
                        | b'?'
                );
            if accepted {
                table[low as usize] |= 1_u8 << high;
            }
            low += 1;
        }
        high += 1;
    }
    pack_nibble_table(table)
}

/// Marks the lanes outside the separator-free URI subset with one nibble-table lookup.
#[target_feature(enable = "ssse3")]
fn simple_uri_reject_mask_ssse3(value: __m128i) -> u32 {
    const LOW_NIBBLE_WORDS: (i64, i64) = simple_uri_ssse3_low_nibble_words();

    let low_nibble = _mm_set_epi64x(LOW_NIBBLE_WORDS.0, LOW_NIBBLE_WORDS.1);
    let high_nibble = _mm_set_epi64x(
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "Changing this zero to one sets only bit zero of lookup entry eight; every low_nibble table byte has bit zero clear, so the subsequent AND still rejects these lanes")]
        0,
        HIGH_NIBBLE_ASCII_WORD,
    );
    let low = _mm_and_si128(value, _mm_set1_epi8(0x0f));
    let high = _mm_and_si128(_mm_srli_epi16::<4>(value), _mm_set1_epi8(0x0f));
    let accepted = _mm_and_si128(_mm_shuffle_epi8(low_nibble, low), _mm_shuffle_epi8(high_nibble, high));
    _mm_movemask_epi8(_mm_cmpeq_epi8(accepted, _mm_setzero_si128())).cast_unsigned() & 0xffff
}

/// Marks the lanes outside the separator-free URI subset.
///
/// The `&`..`?` range covers sub-delims, digits, `:`, and `;` after excluding
/// `<` and `>`. Case folding merges the letter ranges; isolated bytes use
/// equality comparisons. `#` is excluded for separate fragment counting.
#[target_feature(enable = "sse2")]
fn simple_uri_reject_mask(value: __m128i) -> u32 {
    let raised = _mm_or_si128(value, _mm_set1_epi8(2));
    let punctuation = _mm_andnot_si128(_mm_cmpeq_epi8(raised, _mm_set1_epi8(0x3e)), in_range(value, b'&', b'?'));
    let bang = _mm_cmpeq_epi8(value, _mm_set1_epi8(b'!'.cast_signed()));
    let dollar = _mm_cmpeq_epi8(value, _mm_set1_epi8(b'$'.cast_signed()));
    let letter = in_range(_mm_or_si128(value, _mm_set1_epi8(0x20)), b'a', b'z');
    let at = _mm_cmpeq_epi8(value, _mm_set1_epi8(b'@'.cast_signed()));
    let underscore = _mm_cmpeq_epi8(value, _mm_set1_epi8(b'_'.cast_signed()));
    let tilde = _mm_cmpeq_epi8(value, _mm_set1_epi8(b'~'.cast_signed()));
    let accepted = _mm_or_si128(
        _mm_or_si128(punctuation, _mm_or_si128(bang, dollar)),
        _mm_or_si128(letter, _mm_or_si128(at, _mm_or_si128(underscore, tilde))),
    );
    !_mm_movemask_epi8(accepted).cast_unsigned() & 0xffff
}

#[target_feature(enable = "sse2")]
fn hash_mask(value: __m128i) -> u32 {
    _mm_movemask_epi8(_mm_cmpeq_epi8(value, _mm_set1_epi8(b'#'.cast_signed()))).cast_unsigned()
}

#[target_feature(enable = "sse2")]
fn lower(value: __m128i) -> __m128i {
    _mm_or_si128(value, _mm_and_si128(in_range(value, b'A', b'Z'), _mm_set1_epi8(0x20)))
}

#[target_feature(enable = "sse2")]
fn in_range(value: __m128i, start: u8, end: u8) -> __m128i {
    let above_start = _mm_cmpgt_epi8(value, _mm_set1_epi8(start.wrapping_sub(1).cast_signed()));
    let below_end = _mm_cmpgt_epi8(_mm_set1_epi8(end.wrapping_add(1).cast_signed()), value);
    _mm_and_si128(above_start, below_end)
}

/// High-nibble selector shared by SSSE3 and AVX2 ASCII nibble-LUT scanners:
/// maps high nibbles `0..8` to bit `1 << h`, and non-ASCII `8..16` to `0`.
const HIGH_NIBBLE_ASCII_WORD: i64 = 0x8040_2010_0804_0201_u64.cast_signed();

/// Packs a 16-byte low-nibble lookup table into `(hi, lo)` `i64` words for `_mm_set_epi64x`.
const fn pack_nibble_table(table: [u8; 16]) -> (i64, i64) {
    let lo = u64::from_le_bytes([table[0], table[1], table[2], table[3], table[4], table[5], table[6], table[7]]);
    let hi = u64::from_le_bytes([table[8], table[9], table[10], table[11], table[12], table[13], table[14], table[15]]);
    (hi.cast_signed(), lo.cast_signed())
}

/// Const-derives the low-nibble lookup table for RFC 9110 `tchar` (`token`) bytes.
const fn token_nibble_lut_words() -> (i64, i64) {
    let mut table = [0_u8; 16];
    let mut high = 0_u8;
    while high < 8 {
        let mut low = 0_u8;
        while low < 16 {
            let byte = (high << 4) | low;
            let accepted = byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~'
                );
            if accepted {
                table[low as usize] |= 1_u8 << high;
            }
            low += 1;
        }
        high += 1;
    }
    pack_nibble_table(table)
}

/// Const-derives the low-nibble lookup table for `,;"\ \t`.
const fn interesting_nibble_lut_words() -> (i64, i64) {
    let mut table = [0_u8; 16];
    let mut high = 0_u8;
    while high < 8 {
        let mut low = 0_u8;
        while low < 16 {
            let byte = (high << 4) | low;
            if matches!(byte, b',' | b';' | b'"' | b'\\' | b' ' | b'\t') {
                table[low as usize] |= 1_u8 << high;
            }
            low += 1;
        }
        high += 1;
    }
    pack_nibble_table(table)
}

/// Const-derives the low-nibble lookup table for standard base64 alphabet bytes.
const fn base64_nibble_lut_words() -> (i64, i64) {
    let mut table = [0_u8; 16];
    let mut high = 0_u8;
    while high < 8 {
        let mut low = 0_u8;
        while low < 16 {
            let byte = (high << 4) | low;
            if byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/') {
                table[low as usize] |= 1_u8 << high;
            }
            low += 1;
        }
        high += 1;
    }
    pack_nibble_table(table)
}

/// Classifies 16 lanes against an ASCII nibble LUT; returns a 16-bit reject mask.
#[target_feature(enable = "ssse3")]
fn nibble_reject_mask_ssse3(value: __m128i, low_lut: __m128i, high_lut: __m128i) -> u32 {
    let low = _mm_and_si128(value, _mm_set1_epi8(0x0f));
    let high = _mm_and_si128(_mm_srli_epi16::<4>(value), _mm_set1_epi8(0x0f));
    let accepted = _mm_and_si128(_mm_shuffle_epi8(low_lut, low), _mm_shuffle_epi8(high_lut, high));
    _mm_movemask_epi8(_mm_cmpeq_epi8(accepted, _mm_setzero_si128())).cast_unsigned() & 0xffff
}

/// Classifies 32 lanes against an ASCII nibble LUT; returns a 32-bit reject mask.
#[target_feature(enable = "avx2")]
fn nibble_reject_mask_avx2(value: __m256i, low_lut: __m256i, high_lut: __m256i) -> u32 {
    let low = _mm256_and_si256(value, _mm256_set1_epi8(0x0f));
    let high = _mm256_and_si256(_mm256_srli_epi16::<4>(value), _mm256_set1_epi8(0x0f));
    let accepted = _mm256_and_si256(_mm256_shuffle_epi8(low_lut, low), _mm256_shuffle_epi8(high_lut, high));
    _mm256_movemask_epi8(_mm256_cmpeq_epi8(accepted, _mm256_setzero_si256())).cast_unsigned()
}

/// # Safety
///
/// The processor must support SSSE3.
#[target_feature(enable = "ssse3")]
pub(super) unsafe fn is_token_ssse3(bytes: &[u8]) -> bool {
    const LOW_WORDS: (i64, i64) = token_nibble_lut_words();

    if bytes.is_empty() {
        return false;
    }
    let low_lut = _mm_set_epi64x(LOW_WORDS.0, LOW_WORDS.1);
    let high_lut = _mm_set_epi64x(0, HIGH_NIBBLE_ASCII_WORD);
    let mut offset = 0;
    while offset + WIDTH <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH <= bytes.len()` permits this unaligned 16-byte load.
        let value = unsafe { _mm_loadu_si128(pointer) };
        if nibble_reject_mask_ssse3(value, low_lut, high_lut) != 0 {
            return false;
        }
        offset += WIDTH;
    }
    if offset == 0 || offset == bytes.len() {
        return crate::scalar::all_token_bytes(&bytes[offset..]);
    }
    let pointer = bytes.as_ptr().wrapping_add(bytes.len() - WIDTH).cast();
    // SAFETY: `offset >= WIDTH` guarantees `bytes.len() >= WIDTH`.
    nibble_reject_mask_ssse3(unsafe { _mm_loadu_si128(pointer) }, low_lut, high_lut) == 0
}

/// # Safety
///
/// The processor must support SSSE3.
#[target_feature(enable = "ssse3")]
pub(super) unsafe fn find_interesting_ssse3(bytes: &[u8]) -> Option<usize> {
    const LOW_WORDS: (i64, i64) = interesting_nibble_lut_words();

    let low_lut = _mm_set_epi64x(LOW_WORDS.0, LOW_WORDS.1);
    let high_lut = _mm_set_epi64x(0, HIGH_NIBBLE_ASCII_WORD);
    let mut offset = 0;
    while offset + WIDTH <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH <= bytes.len()` permits this unaligned 16-byte load.
        let value = unsafe { _mm_loadu_si128(pointer) };
        let found = !nibble_reject_mask_ssse3(value, low_lut, high_lut) & 0xffff;
        if found != 0 {
            return Some(offset + found.trailing_zeros() as usize);
        }
        offset += WIDTH;
    }
    if offset == 0 || offset == bytes.len() {
        return crate::scalar::find_interesting(&bytes[offset..]).map(|index| offset + index);
    }
    let tail = bytes.len() - WIDTH;
    // SAFETY: `offset >= WIDTH` guarantees `bytes.len() >= WIDTH`; bytes in `tail..offset` matched nothing.
    let value = unsafe { _mm_loadu_si128(bytes.as_ptr().wrapping_add(tail).cast()) };
    let found = !nibble_reject_mask_ssse3(value, low_lut, high_lut) & 0xffff;
    (found != 0).then(|| tail + found.trailing_zeros() as usize)
}

/// # Safety
///
/// The processor must support AVX2, and `bytes.len()` must be at least `WIDTH_AVX2`.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn is_token_avx2(bytes: &[u8]) -> bool {
    const LOW_WORDS: (i64, i64) = token_nibble_lut_words();

    let low_lut = _mm256_broadcastsi128_si256(_mm_set_epi64x(LOW_WORDS.0, LOW_WORDS.1));
    let high_lut = _mm256_broadcastsi128_si256(_mm_set_epi64x(0, HIGH_NIBBLE_ASCII_WORD));
    let mut offset = 0;
    while offset + WIDTH_AVX2 <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH_AVX2 <= bytes.len()` permits this unaligned 32-byte load.
        let value = unsafe { _mm256_loadu_si256(pointer) };
        if nibble_reject_mask_avx2(value, low_lut, high_lut) != 0 {
            return false;
        }
        offset += WIDTH_AVX2;
    }
    if offset == bytes.len() {
        return true;
    }
    let pointer = bytes.as_ptr().wrapping_add(bytes.len() - WIDTH_AVX2).cast();
    // SAFETY: caller guarantees `bytes.len() >= WIDTH_AVX2`.
    nibble_reject_mask_avx2(unsafe { _mm256_loadu_si256(pointer) }, low_lut, high_lut) == 0
}

#[target_feature(enable = "avx2")]
fn field_value_valid_avx2(value: __m256i) -> bool {
    let ascii = _mm256_cmpgt_epi8(value, _mm256_set1_epi8(-1));
    let control = _mm256_and_si256(ascii, _mm256_cmpgt_epi8(_mm256_set1_epi8(0x20), value));
    let invalid_control = _mm256_andnot_si256(_mm256_cmpeq_epi8(value, _mm256_set1_epi8(9)), control);
    let del = _mm256_cmpeq_epi8(value, _mm256_set1_epi8(0x7f));
    _mm256_movemask_epi8(_mm256_or_si256(invalid_control, del)) == 0
}

/// # Safety
///
/// The processor must support AVX2, and `bytes.len()` must be at least `WIDTH_AVX2`.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn is_field_value_avx2(bytes: &[u8]) -> bool {
    let mut offset = 0;
    while offset + WIDTH_AVX2 <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH_AVX2 <= bytes.len()` permits this unaligned 32-byte load.
        let value = unsafe { _mm256_loadu_si256(pointer) };
        if !field_value_valid_avx2(value) {
            return false;
        }
        offset += WIDTH_AVX2;
    }
    if offset == bytes.len() {
        return true;
    }
    let pointer = bytes.as_ptr().wrapping_add(bytes.len() - WIDTH_AVX2).cast();
    // SAFETY: caller guarantees `bytes.len() >= WIDTH_AVX2`.
    field_value_valid_avx2(unsafe { _mm256_loadu_si256(pointer) })
}

#[target_feature(enable = "avx2")]
fn lower_avx2(value: __m256i) -> __m256i {
    let above_start = _mm256_cmpgt_epi8(value, _mm256_set1_epi8((b'A' - 1).cast_signed()));
    let below_end = _mm256_cmpgt_epi8(_mm256_set1_epi8((b'Z' + 1).cast_signed()), value);
    let upper = _mm256_and_si256(above_start, below_end);
    _mm256_or_si256(value, _mm256_and_si256(upper, _mm256_set1_epi8(0x20)))
}

/// # Safety
///
/// The processor must support AVX2, `right.len()` must equal `left.len()`, and
/// `left.len()` must be at least `WIDTH_AVX2`.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn eq_ignore_ascii_case_avx2(left: &[u8], right: &[u8]) -> bool {
    let mut offset = 0;
    while offset + WIDTH_AVX2 <= left.len() {
        // SAFETY: equal lengths and loop bound guarantee 32 readable bytes at `offset`.
        let left_value = unsafe { _mm256_loadu_si256(left.as_ptr().wrapping_add(offset).cast()) };
        // SAFETY: equal lengths and loop bound guarantee 32 readable bytes at `offset`.
        let right_value = unsafe { _mm256_loadu_si256(right.as_ptr().wrapping_add(offset).cast()) };
        if _mm256_movemask_epi8(_mm256_cmpeq_epi8(lower_avx2(left_value), lower_avx2(right_value))) != -1 {
            return false;
        }
        offset += WIDTH_AVX2;
    }
    if offset == left.len() {
        return true;
    }
    let tail = left.len() - WIDTH_AVX2;
    // SAFETY: caller guarantees `left.len() == right.len() >= WIDTH_AVX2`.
    let left_value = unsafe { _mm256_loadu_si256(left.as_ptr().wrapping_add(tail).cast()) };
    // SAFETY: caller guarantees `right.len() == left.len() >= WIDTH_AVX2`.
    let right_value = unsafe { _mm256_loadu_si256(right.as_ptr().wrapping_add(tail).cast()) };
    _mm256_movemask_epi8(_mm256_cmpeq_epi8(lower_avx2(left_value), lower_avx2(right_value))) == -1
}

/// # Safety
///
/// The processor must support AVX2, and `bytes.len()` must be at least `WIDTH_AVX2`.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn find_either_avx2(bytes: &[u8], first: u8, second: u8) -> Option<usize> {
    let first_vec = _mm256_set1_epi8(first.cast_signed());
    let second_vec = _mm256_set1_epi8(second.cast_signed());
    let mut offset = 0;
    while offset + WIDTH_AVX2 <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH_AVX2 <= bytes.len()` permits this unaligned 32-byte load.
        let value = unsafe { _mm256_loadu_si256(pointer) };
        let matches = _mm256_or_si256(_mm256_cmpeq_epi8(value, first_vec), _mm256_cmpeq_epi8(value, second_vec));
        let found = _mm256_movemask_epi8(matches).cast_unsigned();
        if found != 0 {
            return Some(offset + found.trailing_zeros() as usize);
        }
        offset += WIDTH_AVX2;
    }
    if offset == bytes.len() {
        return None;
    }
    let tail = bytes.len() - WIDTH_AVX2;
    // SAFETY: caller guarantees `bytes.len() >= WIDTH_AVX2`; bytes in `tail..offset` matched nothing.
    let value = unsafe { _mm256_loadu_si256(bytes.as_ptr().wrapping_add(tail).cast()) };
    let matches = _mm256_or_si256(_mm256_cmpeq_epi8(value, first_vec), _mm256_cmpeq_epi8(value, second_vec));
    let found = _mm256_movemask_epi8(matches).cast_unsigned();
    (found != 0).then(|| tail + found.trailing_zeros() as usize)
}

/// # Safety
///
/// The processor must support AVX2, and `bytes.len()` must be at least `WIDTH_AVX2`.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn find_interesting_avx2(bytes: &[u8]) -> Option<usize> {
    const LOW_WORDS: (i64, i64) = interesting_nibble_lut_words();

    let low_lut = _mm256_broadcastsi128_si256(_mm_set_epi64x(LOW_WORDS.0, LOW_WORDS.1));
    let high_lut = _mm256_broadcastsi128_si256(_mm_set_epi64x(0, HIGH_NIBBLE_ASCII_WORD));
    let mut offset = 0;
    while offset + WIDTH_AVX2 <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH_AVX2 <= bytes.len()` permits this unaligned 32-byte load.
        let value = unsafe { _mm256_loadu_si256(pointer) };
        let found = !nibble_reject_mask_avx2(value, low_lut, high_lut);
        if found != 0 {
            return Some(offset + found.trailing_zeros() as usize);
        }
        offset += WIDTH_AVX2;
    }
    if offset == bytes.len() {
        return None;
    }
    let tail = bytes.len() - WIDTH_AVX2;
    // SAFETY: caller guarantees `bytes.len() >= WIDTH_AVX2`; bytes in `tail..offset` matched nothing.
    let value = unsafe { _mm256_loadu_si256(bytes.as_ptr().wrapping_add(tail).cast()) };
    let found = !nibble_reject_mask_avx2(value, low_lut, high_lut);
    (found != 0).then(|| tail + found.trailing_zeros() as usize)
}

/// # Safety
///
/// The processor must support AVX2, and `bytes.len()` must be at least `WIDTH_AVX2`.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn all_base64_alphabet_avx2(bytes: &[u8]) -> bool {
    const LOW_WORDS: (i64, i64) = base64_nibble_lut_words();

    let low_lut = _mm256_broadcastsi128_si256(_mm_set_epi64x(LOW_WORDS.0, LOW_WORDS.1));
    let high_lut = _mm256_broadcastsi128_si256(_mm_set_epi64x(0, HIGH_NIBBLE_ASCII_WORD));
    let mut offset = 0;
    while offset + WIDTH_AVX2 <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH_AVX2 <= bytes.len()` permits this unaligned 32-byte load.
        let value = unsafe { _mm256_loadu_si256(pointer) };
        if nibble_reject_mask_avx2(value, low_lut, high_lut) != 0 {
            return false;
        }
        offset += WIDTH_AVX2;
    }
    if offset == bytes.len() {
        return true;
    }
    let pointer = bytes.as_ptr().wrapping_add(bytes.len() - WIDTH_AVX2).cast();
    // SAFETY: caller guarantees `bytes.len() >= WIDTH_AVX2`.
    nibble_reject_mask_avx2(unsafe { _mm256_loadu_si256(pointer) }, low_lut, high_lut) == 0
}

#[target_feature(enable = "avx2")]
fn fragment_count_avx2(value: __m256i, rejects: u32) -> Option<u32> {
    let hashes = _mm256_movemask_epi8(_mm256_cmpeq_epi8(value, _mm256_set1_epi8(b'#'.cast_signed()))).cast_unsigned() & rejects;
    (rejects & !hashes == 0).then(|| hashes.count_ones())
}

/// # Safety
///
/// The processor must support AVX2, and `bytes.len()` must be at least `WIDTH_AVX2`.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn is_simple_uri_tail_avx2(bytes: &[u8]) -> bool {
    const LOW_WORDS: (i64, i64) = simple_uri_ssse3_low_nibble_words();

    let low_lut = _mm256_broadcastsi128_si256(_mm_set_epi64x(LOW_WORDS.0, LOW_WORDS.1));
    let high_lut = _mm256_broadcastsi128_si256(_mm_set_epi64x(0, HIGH_NIBBLE_ASCII_WORD));
    let mut offset = 0;
    let mut hashes = 0_u32;
    while offset + WIDTH_AVX2 <= bytes.len() {
        let pointer = bytes.as_ptr().wrapping_add(offset).cast();
        // SAFETY: `offset + WIDTH_AVX2 <= bytes.len()` permits this unaligned 32-byte load.
        let value = unsafe { _mm256_loadu_si256(pointer) };
        let rejects = nibble_reject_mask_avx2(value, low_lut, high_lut);
        if rejects != 0 {
            let Some(count) = fragment_count_avx2(value, rejects) else {
                return false;
            };
            hashes += count;
            if hashes > 1 {
                return false;
            }
        }
        offset += WIDTH_AVX2;
    }
    if offset == bytes.len() {
        return true;
    }
    let final_offset = bytes.len() - WIDTH_AVX2;
    let pointer = bytes.as_ptr().wrapping_add(final_offset).cast();
    // SAFETY: caller guarantees `bytes.len() >= WIDTH_AVX2`.
    let value = unsafe { _mm256_loadu_si256(pointer) };
    // The low `offset - final_offset` lanes overlap bytes already validated and
    // counted by the loop above and must not contribute a second `#` count. The
    // `offset == bytes.len()` early return guarantees a partial 1..32 lane overlap.
    let repeated = (1_u32 << (offset - final_offset)) - 1;
    let rejects = nibble_reject_mask_avx2(value, low_lut, high_lut) & !repeated;
    if rejects == 0 {
        return true;
    }
    let Some(count) = fragment_count_avx2(value, rejects) else {
        return false;
    };
    hashes + count <= 1
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    #[test]
    fn nibble_lut_builders_match_scalar_predicates() {
        fn unpack((hi, lo): (i64, i64)) -> [u8; 16] {
            let mut table = [0_u8; 16];
            table[..8].copy_from_slice(&lo.cast_unsigned().to_le_bytes());
            table[8..].copy_from_slice(&hi.cast_unsigned().to_le_bytes());
            table
        }
        fn accepts(table: &[u8; 16], byte: u8) -> bool {
            let high = byte >> 4;
            high < 8 && (table[(byte & 0x0f) as usize] & (1_u8 << high)) != 0
        }

        let uri = unpack(super::simple_uri_ssse3_low_nibble_words());
        let token = unpack(super::token_nibble_lut_words());
        let interesting = unpack(super::interesting_nibble_lut_words());
        let base64 = unpack(super::base64_nibble_lut_words());

        for byte in 0..=u8::MAX {
            assert_eq!(
                accepts(&uri, byte),
                byte != b'#' && crate::uri::simple_uri_tail(&[byte], 0),
                "uri {byte:#04x}"
            );
            assert_eq!(accepts(&token, byte), crate::scalar::is_token(&[byte]), "token {byte:#04x}");
            assert_eq!(
                accepts(&interesting, byte),
                crate::scalar::find_interesting(&[byte]).is_some(),
                "interesting {byte:#04x}"
            );
            assert_eq!(
                accepts(&base64, byte),
                crate::base64::all_base64_alphabet(&[byte]),
                "base64 {byte:#04x}"
            );
        }
    }

    fn sample_bytes() -> std::vec::Vec<u8> {
        if cfg!(miri) {
            std::vec![
                0, b'\t', b'\n', b' ', b'!', b'"', b'#', b'+', b',', b'/', b'0', b':', b';', b'=', b'A', b'\\', b'a', b'~', 0x7f, 0x80,
                0xff,
            ]
        } else {
            (0..=u8::MAX).collect()
        }
    }

    const fn ssse3_lens() -> &'static [usize] {
        if cfg!(miri) { &[16, 17, 33] } else { &[16, 17, 31, 32, 33] }
    }

    const fn avx2_lens() -> &'static [usize] {
        if cfg!(miri) { &[32, 33, 65] } else { &[32, 33, 47, 63, 64, 65] }
    }

    #[test]
    fn ssse3_token_matches_scalar_for_all_bytes_and_tails() {
        if !std::is_x86_feature_detected!("ssse3") {
            return;
        }
        let samples = sample_bytes();
        // SAFETY: SSSE3 support was checked above.
        assert!(!unsafe { super::is_token_ssse3(b"") });
        // SAFETY: SSSE3 support was checked above.
        assert!(unsafe { super::is_token_ssse3(b"token") });
        for &len in ssse3_lens() {
            let mut buf = std::vec![b'a'; len];
            // SAFETY: SSSE3 support was checked above.
            assert!(unsafe { super::is_token_ssse3(&buf) });
            for &byte in &samples {
                buf[len - 1] = byte;
                // SAFETY: SSSE3 support was checked above.
                let actual = unsafe { super::is_token_ssse3(&buf) };
                assert_eq!(actual, crate::scalar::is_token(&buf), "token {len}/{byte}");
            }
        }
    }

    #[test]
    fn ssse3_find_interesting_matches_scalar_for_all_bytes_and_tails() {
        if !std::is_x86_feature_detected!("ssse3") {
            return;
        }
        let samples = sample_bytes();
        for &len in ssse3_lens() {
            let mut buf = std::vec![b'a'; len];
            // SAFETY: SSSE3 support was checked above.
            assert_eq!(unsafe { super::find_interesting_ssse3(&buf) }, None);
            for &byte in &samples {
                buf[len - 1] = byte;
                // SAFETY: SSSE3 support was checked above.
                let actual = unsafe { super::find_interesting_ssse3(&buf) };
                assert_eq!(actual, crate::scalar::find_interesting(&buf), "interesting {len}/{byte}");
            }
        }
    }

    #[test]
    fn avx2_token_matches_scalar_for_all_bytes_and_tails() {
        if !std::is_x86_feature_detected!("avx2") {
            return;
        }
        let samples = sample_bytes();
        for &len in avx2_lens() {
            let mut buf = std::vec![b'a'; len];
            // SAFETY: AVX2 support was checked above and `len >= WIDTH_AVX2`.
            assert!(unsafe { super::is_token_avx2(&buf) });
            for &byte in &samples {
                buf[len - 1] = byte;
                // SAFETY: AVX2 support was checked above and `len >= WIDTH_AVX2`.
                let actual = unsafe { super::is_token_avx2(&buf) };
                assert_eq!(actual, crate::scalar::is_token(&buf), "avx2 token {len}/{byte}");
            }
        }
    }

    #[test]
    fn avx2_field_value_matches_scalar_for_all_bytes_and_tails() {
        if !std::is_x86_feature_detected!("avx2") {
            return;
        }
        let samples = sample_bytes();
        for &len in avx2_lens() {
            let mut buf = std::vec![b'a'; len];
            // SAFETY: AVX2 support was checked above and `len >= WIDTH_AVX2`.
            assert!(unsafe { super::is_field_value_avx2(&buf) });
            for &byte in &samples {
                buf[len - 1] = byte;
                // SAFETY: AVX2 support was checked above and `len >= WIDTH_AVX2`.
                let actual = unsafe { super::is_field_value_avx2(&buf) };
                assert_eq!(actual, crate::scalar::is_field_value(&buf), "avx2 fv {len}/{byte}");
            }
        }
    }

    #[test]
    fn avx2_eq_ignore_ascii_case_matches_scalar_for_all_bytes_and_tails() {
        if !std::is_x86_feature_detected!("avx2") {
            return;
        }
        let samples = sample_bytes();
        for &len in avx2_lens() {
            let mut buf = std::vec![b'a'; len];
            let mut upper = std::vec![b'A'; len];
            // SAFETY: AVX2 support was checked above, `len >= WIDTH_AVX2`, and
            // `buf` and `upper` are both constructed with length `len` and only mutated in place.
            assert!(unsafe { super::eq_ignore_ascii_case_avx2(&buf, &upper) });
            for &byte in &samples {
                buf[len - 1] = byte;
                upper[len - 1] = byte.to_ascii_uppercase();
                // SAFETY: AVX2 support was checked above, `len >= WIDTH_AVX2`, and
                // `buf` and `upper` are both constructed with length `len` and only mutated in place.
                let actual = unsafe { super::eq_ignore_ascii_case_avx2(&buf, &upper) };
                assert_eq!(actual, crate::scalar::eq_ignore_ascii_case(&buf, &upper), "avx2 eq {len}/{byte}");
            }
        }
    }

    #[test]
    fn avx2_find_either_matches_scalar_for_all_bytes_and_tails() {
        if !std::is_x86_feature_detected!("avx2") {
            return;
        }
        let samples = sample_bytes();
        for &len in avx2_lens() {
            let mut buf = std::vec![b'a'; len];
            // SAFETY: AVX2 support was checked above and `len >= WIDTH_AVX2`.
            assert_eq!(unsafe { super::find_either_avx2(&buf, b':', b';') }, None);
            for &byte in &samples {
                buf[len - 1] = byte;
                // SAFETY: AVX2 support was checked above and `len >= WIDTH_AVX2`.
                let actual = unsafe { super::find_either_avx2(&buf, b':', b';') };
                assert_eq!(actual, crate::scalar::find_either(&buf, b':', b';'), "avx2 either {len}/{byte}");
            }
        }
    }

    #[test]
    fn avx2_find_interesting_matches_scalar_for_all_bytes_and_tails() {
        if !std::is_x86_feature_detected!("avx2") {
            return;
        }
        let samples = sample_bytes();
        for &len in avx2_lens() {
            let mut buf = std::vec![b'a'; len];
            // SAFETY: AVX2 support was checked above and `len >= WIDTH_AVX2`.
            assert_eq!(unsafe { super::find_interesting_avx2(&buf) }, None);
            for &byte in &samples {
                buf[len - 1] = byte;
                // SAFETY: AVX2 support was checked above and `len >= WIDTH_AVX2`.
                let actual = unsafe { super::find_interesting_avx2(&buf) };
                assert_eq!(actual, crate::scalar::find_interesting(&buf), "avx2 interesting {len}/{byte}");
            }
        }
    }

    #[test]
    fn avx2_base64_matches_scalar_for_all_bytes_and_tails() {
        if !std::is_x86_feature_detected!("avx2") {
            return;
        }
        let samples = sample_bytes();
        for &len in avx2_lens() {
            let mut buf = std::vec![b'a'; len];
            // SAFETY: AVX2 support was checked above and `len >= WIDTH_AVX2`.
            assert!(unsafe { super::all_base64_alphabet_avx2(&buf) });
            for &byte in &samples {
                buf[len - 1] = byte;
                // SAFETY: AVX2 support was checked above and `len >= WIDTH_AVX2`.
                let actual = unsafe { super::all_base64_alphabet_avx2(&buf) };
                assert_eq!(actual, crate::base64::all_base64_alphabet(&buf), "avx2 base64 {len}/{byte}");
            }
        }
    }

    #[test]
    fn avx2_simple_uri_tail_matches_scalar_and_fragment_boundaries() {
        if !std::is_x86_feature_detected!("avx2") {
            return;
        }
        let samples = sample_bytes();
        for &len in avx2_lens() {
            let mut buf = std::vec![b'a'; len];
            // SAFETY: AVX2 support was checked above and `len >= WIDTH_AVX2`.
            assert!(unsafe { super::is_simple_uri_tail_avx2(&buf) });
            for &byte in &samples {
                buf[len - 1] = byte;
                // SAFETY: AVX2 support was checked above and `len >= WIDTH_AVX2`.
                let actual = unsafe { super::is_simple_uri_tail_avx2(&buf) };
                assert_eq!(actual, crate::uri::simple_uri_tail(&buf, 0), "avx2 uri {len}/{byte}");
            }
            // Verify two `#` fragments across block and overlap boundaries reject.
            buf.fill(b'a');
            buf[0] = b'#';
            buf[len - 1] = b'#';
            // SAFETY: AVX2 support was checked above and `len >= WIDTH_AVX2`.
            assert!(!unsafe { super::is_simple_uri_tail_avx2(&buf) });
            buf[0] = b'a';
            // SAFETY: AVX2 support was checked above and `len >= WIDTH_AVX2`.
            assert!(unsafe { super::is_simple_uri_tail_avx2(&buf) });
        }
    }

    #[test]
    fn sse2_short_token68_tail_stays_inside_its_slice() {
        #[cfg(target_arch = "x86")]
        if !std::arch::is_x86_feature_detected!("sse2") {
            return;
        }
        // SAFETY: SSE2 is mandatory on x86_64 and detected above on x86.
        assert!(unsafe { super::is_token68_sse2(b"a") });
        // SAFETY: SSE2 is mandatory on x86_64 and detected above on x86.
        assert!(!unsafe { super::is_token68_sse2(b"") });
    }

    #[test]
    fn token68_rejects_entire_invalid_vectors() {
        if !std::is_x86_feature_detected!("sse2") {
            return;
        }
        for len in [32, 48, 64, 80] {
            for block in 0..len / 16 {
                for bad in [b'!', b'=', 0, 0x80, 0xff] {
                    let mut bytes = vec![b'a'; len];
                    bytes[block * 16..(block + 1) * 16].fill(bad);
                    let expected = bad == b'=' && block != 0 && (block + 1) * 16 == len;
                    // SAFETY: SSE2 was detected above.
                    assert_eq!(unsafe { super::is_token68_sse2(&bytes) }, expected, "{len}/{block}/{bad}");
                    if std::is_x86_feature_detected!("sse4.2") {
                        // SAFETY: SSE4.2 was detected immediately above.
                        assert_eq!(unsafe { super::is_token68_sse42(&bytes) }, expected, "{len}/{block}/{bad}");
                    }
                    if bad == b'!' {
                        bytes[block * 16] = b'a';
                        // SAFETY: SSE2 was detected above.
                        assert!(!unsafe { super::is_token68_sse2(&bytes) }, "{len}/{block}/single-data-lane");
                    }
                }
            }
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "exhaustive O(n^2) token68 padding sweep; x86 unit differential tests cover SSE2/SSE4.2 token68 lanes under Miri"
    )]
    fn token68_padding_and_second_vectors() {
        if !std::is_x86_feature_detected!("sse2") {
            return;
        }
        let packed = std::is_x86_feature_detected!("sse4.2");
        for len in [16, 17, 18, 31, 32, 33, 47, 48, 49, 63, 64, 65, 79, 80, 81] {
            for first_padding in 0..=len {
                let mut bytes = vec![b'a'; len];
                bytes[first_padding..].fill(b'=');
                let expected = first_padding != 0;
                // SAFETY: detection above establishes SSE2; these scanners accept every length.
                assert_eq!(unsafe { super::is_token68_sse2(&bytes) }, expected, "{len}/{first_padding}");
                if packed {
                    // SAFETY: `packed` establishes SSE4.2.
                    assert_eq!(unsafe { super::is_token68_sse42(&bytes) }, expected, "{len}/{first_padding}");
                }
                for lane in 0..len {
                    let old = bytes[lane];
                    bytes[lane] = b'!';
                    // SAFETY: SSE2 was detected above.
                    assert!(!unsafe { super::is_token68_sse2(&bytes) }, "{len}/{first_padding}/{lane}");
                    if packed {
                        // SAFETY: `packed` establishes SSE4.2.
                        assert!(!unsafe { super::is_token68_sse42(&bytes) }, "{len}/{first_padding}/{lane}");
                    }
                    bytes[lane] = old;
                }
            }
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "exhaustive O(n^2) URI fragment-pair sweep; x86 unit differential tests cover SSE2/SSSE3/SSE4.2 URI kernels under Miri"
    )]
    fn uri_fragment_overlap_and_exact_vectors() {
        let mut scanners: Vec<unsafe fn(&[u8]) -> bool> = Vec::new();
        if std::is_x86_feature_detected!("sse2") {
            scanners.push(super::is_simple_uri_tail_sse2);
        }
        if std::is_x86_feature_detected!("ssse3") {
            scanners.push(super::is_simple_uri_tail_ssse3);
        }
        if std::is_x86_feature_detected!("sse4.2") {
            scanners.push(super::is_simple_uri_tail_sse42);
        }
        for scan in scanners {
            for len in [16, 17, 18, 19, 31, 32, 33, 47, 48, 49, 63, 64, 65, 79, 80, 81] {
                let mut bytes = vec![b'a'; len];
                bytes[0] = b'/';
                // SAFETY: each scanner was feature-detected and every input has at least 16 bytes.
                assert!(unsafe { scan(&bytes) });
                for first in 1..len {
                    bytes[first] = b'#';
                    // SAFETY: as above; changing bytes preserves length.
                    assert!(unsafe { scan(&bytes) }, "{len}/{first}");
                    for second in first + 1..len {
                        bytes[second] = b'#';
                        // SAFETY: as above.
                        assert!(!unsafe { scan(&bytes) }, "{len}/{first}/{second}");
                        bytes[second] = b'a';
                    }
                    bytes[first] = b'a';
                }
            }
        }
    }

    #[test]
    fn search_first_match_after_multiple_vectors() {
        if !std::is_x86_feature_detected!("sse2") {
            return;
        }
        for len in [0, 1, 15, 16, 17, 31, 32, 33, 48, 49, 64, 65] {
            let mut bytes = vec![b'a'; len];
            // SAFETY: SSE2 was detected and these scanners accept arbitrary slice lengths.
            assert_eq!(unsafe { super::find_either(&bytes, b'x', b'y') }, None);
            // SAFETY: SSE2 was detected and the scanner accepts arbitrary slice lengths.
            assert_eq!(unsafe { super::find_interesting(&bytes) }, None);
            for lane in 0..len {
                bytes[lane] = b',';
                // SAFETY: SSE2 was detected.
                assert_eq!(unsafe { super::find_either(&bytes, b',', b';') }, Some(lane));
                // SAFETY: SSE2 was detected.
                assert_eq!(unsafe { super::find_interesting(&bytes) }, Some(lane));
                bytes[lane] = b'a';
            }
        }
    }

    #[test]
    fn token68_masks_are_exact_classifications() {
        if !std::is_x86_feature_detected!("sse2") {
            return;
        }
        let sse42 = std::is_x86_feature_detected!("sse4.2");
        for byte in 0..=u8::MAX {
            let bytes = [byte; 16];
            let expected = if byte.is_ascii_alphanumeric() || b"-._~+/".contains(&byte) {
                0xffff
            } else {
                0
            };
            // SAFETY: SSE2 was detected and the load covers the sixteen-byte array.
            let value = unsafe { _mm_loadu_si128(bytes.as_ptr().cast()) };
            // SAFETY: SSE2 was detected above.
            assert_eq!(unsafe { token68_data_mask(value) }, expected, "{byte}");
            let mut folded = [0; 16];
            // SAFETY: SSE2 was detected above.
            let lowered = unsafe { lower(value) };
            // SAFETY: SSE2 was detected and the store covers the sixteen-byte array.
            unsafe { _mm_storeu_si128(folded.as_mut_ptr().cast(), lowered) };
            assert_eq!(folded, [byte.to_ascii_lowercase(); 16], "{byte}");
            if sse42 {
                // SAFETY: SSE4.2 was detected above.
                assert_eq!(unsafe { token68_valid_mask_sse42(value) }, expected, "{byte}");
            }
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "exhaustive lane-by-byte lower-tier sweep; x86 unit differential tests cover every SSE2/SSE4.2 kernel under Miri"
    )]
    fn lower_tiers_classify_every_tail_lane() {
        if !std::is_x86_feature_detected!("sse2") {
            return;
        }
        let sse42 = std::is_x86_feature_detected!("sse4.2");
        let ssse3 = std::is_x86_feature_detected!("ssse3");
        for length in [16, 17, 31, 32, 33, 47, 48, 49, 65] {
            for padding_start in [0, 1, 15, 16, 32, length - 1].into_iter().filter(|start| *start < length) {
                let mut input = vec![b'a'; length];
                input[padding_start..].fill(b'=');
                // SAFETY: SSE2 was detected and the input contains a full vector.
                assert_eq!(unsafe { is_token68_sse2(&input) }, padding_start != 0);
                if sse42 {
                    // SAFETY: SSE4.2 was detected and the input contains a full vector.
                    assert_eq!(unsafe { is_token68_sse42(&input) }, padding_start != 0);
                }
                let mut invalid_padding = vec![b'='; length];
                invalid_padding[0] = b'!';
                invalid_padding[1] = b'a';
                // SAFETY: SSE2 was detected and the input contains a full vector.
                assert!(!unsafe { is_token68_sse2(&invalid_padding) });
                if sse42 {
                    // SAFETY: SSE4.2 was detected and the input contains a full vector.
                    assert!(!unsafe { is_token68_sse42(&invalid_padding) });
                }
            }
            let mut hashes = vec![b'a'; length];
            hashes[0] = b'#';
            hashes[length - 1] = b'#';
            // SAFETY: SSE2 was detected and the input contains a full vector.
            assert!(!unsafe { is_simple_uri_tail_sse2(&hashes) });
            if sse42 {
                // SAFETY: SSE4.2 was detected and the input contains a full vector.
                assert!(!unsafe { is_simple_uri_tail_sse42(&hashes) });
            }
            if ssse3 {
                // SAFETY: SSSE3 was detected and the input contains a full vector.
                assert!(!unsafe { is_simple_uri_tail_ssse3(&hashes) });
            }
            for lane in 0..length {
                for byte in [
                    0, 8, 9, 10, 31, 32, 33, 34, 43, 44, 47, 48, 57, 58, 59, 61, 64, 65, 90, 91, 92, 96, 97, 122, 123, 126, 127, 128, 255,
                ] {
                    let mut input = vec![b'a'; length];
                    input[lane] = byte;
                    // SAFETY: SSE2 was detected and the input contains a full vector.
                    assert_eq!(unsafe { is_token(&input) }, crate::scalar::is_token(&input));
                    // SAFETY: SSE2 was detected and the input contains a full vector.
                    assert_eq!(unsafe { is_token68_sse2(&input) }, crate::scalar::is_token68(&input));
                    // SAFETY: SSE2 was detected and the input contains a full vector.
                    assert_eq!(unsafe { is_field_value(&input) }, crate::scalar::is_field_value(&input));
                    // SAFETY: SSE2 was detected and the input contains a full vector.
                    assert_eq!(unsafe { find_interesting(&input) }, crate::scalar::find_interesting(&input));
                    assert_eq!(
                        // SAFETY: SSE2 was detected and the input contains a full vector.
                        unsafe { find_either(&input, byte, b'z') },
                        crate::scalar::find_either(&input, byte, b'z')
                    );
                    assert_eq!(
                        // SAFETY: SSE2 was detected and the input contains a full vector.
                        unsafe { all_base64_alphabet_sse2(&input) },
                        crate::base64::all_base64_alphabet(&input)
                    );
                    // SAFETY: SSE2 was detected and the input contains a full vector.
                    assert_eq!(unsafe { is_simple_uri_tail_sse2(&input) }, crate::uri::simple_uri_tail(&input, 0));
                    for policy in [EmptyMembers::Skip, EmptyMembers::Reject] {
                        let expected = crate::list::scan_token_list(&input, policy);
                        // SAFETY: SSE2 was detected and the input contains a full vector.
                        assert_eq!(unsafe { scan_token_list_sse2(&input, policy) }, expected);
                        if length <= 32 {
                            // SAFETY: SSE2 was detected and the input spans sixteen to thirty-two bytes.
                            assert_eq!(unsafe { scan_short_token_list_sse2(&input, policy, length != 16) }, expected);
                        }
                        if sse42 {
                            // SAFETY: SSE4.2 was detected and the input contains a full vector.
                            assert_eq!(unsafe { scan_token_list_sse42(&input, policy) }, expected);
                            if length <= 32 {
                                // SAFETY: SSE4.2 was detected and the input spans sixteen to thirty-two bytes.
                                assert_eq!(unsafe { scan_short_token_list_sse42(&input, policy, length != 16) }, expected);
                            }
                        }
                    }
                    if sse42 {
                        // SAFETY: SSE4.2 was detected and the input contains a full vector.
                        assert_eq!(unsafe { is_token68_sse42(&input) }, crate::scalar::is_token68(&input));
                        assert_eq!(
                            // SAFETY: SSE4.2 was detected and the input contains a full vector.
                            unsafe { all_base64_alphabet_sse42(&input) },
                            crate::base64::all_base64_alphabet(&input)
                        );
                        // SAFETY: SSE4.2 was detected and the input contains a full vector.
                        assert_eq!(unsafe { is_simple_uri_tail_sse42(&input) }, crate::uri::simple_uri_tail(&input, 0));
                    }
                    if ssse3 {
                        // SAFETY: SSSE3 was detected and the input contains a full vector.
                        assert_eq!(unsafe { is_simple_uri_tail_ssse3(&input) }, crate::uri::simple_uri_tail(&input, 0));
                    }
                }
            }
        }
    }

    use std::arch;
    use std::time::Duration;
    #[cfg(not(feature = "std"))]
    use std::vec;
    #[cfg(not(feature = "std"))]
    use std::vec::Vec;

    use super::*;
    use crate::test_support::lane_bytes;

    #[test]
    #[cfg_attr(miri, ignore = "Bolero corpus replay requires filesystem access unavailable under Miri isolation")]
    fn sse2_matches_scalar() {
        #[cfg(target_arch = "x86")]
        if !arch::is_x86_feature_detected!("sse2") {
            return;
        }
        let sse42 = arch::is_x86_feature_detected!("sse4.2");
        let ssse3 = arch::is_x86_feature_detected!("ssse3");
        bolero::check!()
            .with_iterations(4_096)
            .with_test_time(Duration::from_millis(400))
            .with_type::<(Vec<u8>, Vec<u8>)>()
            .for_each(|(left, right)| {
                // SAFETY: runtime detection above establishes SSE2 support.
                let token = unsafe { is_token(left) };
                assert_eq!(token, crate::scalar::is_token(left));
                // SAFETY: runtime detection above establishes SSE2 support.
                let token68 = unsafe { is_token68_sse2(left) };
                assert_eq!(token68, crate::scalar::is_token68(left));
                assert_eq!(
                    sse42.then(|| {
                        // SAFETY: runtime detection above establishes SSE4.2 support.
                        unsafe { is_token68_sse42(left) }
                    }),
                    sse42.then(|| crate::scalar::is_token68(left))
                );
                // SAFETY: runtime detection above establishes SSE2 support.
                let field_value = unsafe { is_field_value(left) };
                assert_eq!(field_value, crate::scalar::is_field_value(left));
                if left.len() == right.len() {
                    // SAFETY: runtime detection establishes SSE2 support; lengths are equal.
                    let equal = unsafe { eq_ignore_ascii_case(left, right) };
                    assert_eq!(equal, crate::scalar::eq_ignore_ascii_case(left, right));
                }
                // SAFETY: runtime detection above establishes SSE2 support.
                let interesting = unsafe { find_interesting(left) };
                assert_eq!(interesting, crate::scalar::find_interesting(left));
                let first = right.first().copied().unwrap_or(b',');
                let second = right.get(1).copied().unwrap_or(b';');
                // SAFETY: runtime detection above establishes SSE2 support.
                let found_either = unsafe { find_either(left, first, second) };
                assert_eq!(found_either, crate::scalar::find_either(left, first, second));
                if let Some(window) = left.get(..crate::range::WINDOW).and_then(|slice| slice.try_into().ok()) {
                    // SAFETY: runtime detection above establishes SSE2 support.
                    let masks = unsafe { range_masks(window) };
                    assert_eq!(masks, crate::range::RangeMasks::scalar(window));
                }
                if left.len() >= WIDTH {
                    let expected = crate::base64::all_base64_alphabet(left);
                    assert_eq!(
                        sse42.then(|| {
                            // SAFETY: runtime detection establishes SSE4.2 support.
                            unsafe { all_base64_alphabet_sse42(left) }
                        }),
                        sse42.then_some(expected)
                    );
                    // SAFETY: runtime detection establishes SSE2 support; the length is checked.
                    let base64 = unsafe { all_base64_alphabet_sse2(left) };
                    assert_eq!(base64, expected);
                    // SAFETY: runtime detection establishes SSE2 support; the length is checked.
                    let simple = unsafe { is_simple_uri_tail_sse2(left) };
                    assert_eq!(simple, crate::uri::simple_uri_tail(left, 0));
                    let expected = crate::uri::simple_uri_tail(left, 0);
                    assert_eq!(
                        sse42.then(|| {
                            // SAFETY: runtime detection establishes SSE4.2 support.
                            unsafe { is_simple_uri_tail_sse42(left) }
                        }),
                        sse42.then_some(expected)
                    );
                    assert_eq!(
                        ssse3.then(|| {
                            // SAFETY: runtime detection establishes SSSE3 support.
                            unsafe { is_simple_uri_tail_ssse3(left) }
                        }),
                        ssse3.then_some(expected)
                    );
                }
                if left.len() >= WIDTH {
                    for empty in [EmptyMembers::Skip, EmptyMembers::Reject] {
                        let expected = crate::list::scan_token_list(left, empty);
                        // SAFETY: runtime detection establishes SSE2 support; the length is checked.
                        let list = unsafe { scan_token_list_sse2(left, empty) };
                        assert_eq!(list, expected);
                        assert_eq!(
                            sse42.then(|| {
                                // SAFETY: runtime detection establishes SSE4.2 support.
                                unsafe { scan_token_list_sse42(left, empty) }
                            }),
                            sse42.then_some(expected)
                        );
                        if left.len() == WIDTH {
                            // SAFETY: detection above, and the line is exactly one vector.
                            let short = unsafe { scan_short_token_list_sse2(left, empty, false) };
                            assert_eq!(short, expected);
                            assert_eq!(
                                sse42.then(|| {
                                    // SAFETY: detection above, and the line is exactly one vector.
                                    unsafe { scan_short_token_list_sse42(left, empty, false) }
                                }),
                                sse42.then_some(expected)
                            );
                        } else if left.len() <= 2 * WIDTH {
                            // SAFETY: detection above, and the line spans two vectors.
                            let short = unsafe { scan_short_token_list_sse2(left, empty, true) };
                            assert_eq!(short, expected);
                            assert_eq!(
                                sse42.then(|| {
                                    // SAFETY: detection above, and the line spans two vectors.
                                    unsafe { scan_short_token_list_sse42(left, empty, true) }
                                }),
                                sse42.then_some(expected)
                            );
                        }
                    }
                }
            });
    }

    /// Puts every byte value in every lane natively; Miri separates the axes.
    ///
    /// Each kernel classifies a lane into one of four roles, so a single
    /// misplaced range or compare shows up as one byte in one lane disagreeing
    /// with the scalar state machine, which no random search reliably finds.
    #[test]
    #[cfg_attr(
        miri,
        ignore = "exhaustive byte-by-lane Cartesian sweep; native and cargo careful cover every byte while long_sse2_scanners_cover_full_blocks_and_overlapping_tails and short_sse2_list_folds_and_lane_fallbacks_are_explicit exercise the unsafe SSE2/SSE4.2 kernels under Miri"
    )]
    fn token_list_lanes_match_scalar_for_every_byte() {
        #[cfg(target_arch = "x86")]
        if !arch::is_x86_feature_detected!("sse2") {
            return;
        }
        let sse42 = arch::is_x86_feature_detected!("sse4.2");
        let mut block = [b'a'; 2 * WIDTH];
        for lane in 0..2 * WIDTH {
            for byte in lane_bytes(block.len(), lane) {
                block[lane] = byte;
                for empty in [EmptyMembers::Skip, EmptyMembers::Reject] {
                    let expected = crate::list::scan_token_list(&block, empty);
                    // SAFETY: runtime detection above establishes SSE2 support.
                    let list = unsafe { scan_token_list_sse2(&block, empty) };
                    assert_eq!(list, expected, "byte {byte:#04x} lane {lane}");
                    assert_eq!(
                        sse42.then(|| {
                            // SAFETY: runtime detection establishes SSE4.2 support.
                            unsafe { scan_token_list_sse42(&block, empty) }
                        }),
                        sse42.then_some(expected),
                        "byte {byte:#04x} lane {lane}"
                    );
                }
            }
            block[lane] = b'a';
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "exhaustive byte-by-lane Cartesian sweep; native and cargo careful cover every byte while range_scan_matches_scalar_for_every_short_payload exercises range_masks under Miri"
    )]
    fn range_lanes_match_scalar_for_every_byte() {
        #[cfg(target_arch = "x86")]
        if !arch::is_x86_feature_detected!("sse2") {
            return;
        }
        let mut window = [b'0'; WINDOW];
        for lane in 0..WINDOW {
            for byte in lane_bytes(window.len(), lane) {
                window[lane] = byte;
                // SAFETY: runtime detection above establishes SSE2 support.
                let masks = unsafe { range_masks(&window) };
                assert_eq!(masks, RangeMasks::scalar(&window), "byte {byte:#04x} lane {lane}");
            }
            window[lane] = b'0';
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "exhaustive byte-by-lane Cartesian sweep; native and cargo careful cover every byte while long_sse2_scanners_cover_full_blocks_and_overlapping_tails and long_uri_paths_cover_every_available_x86_backend exercise base64 and URI kernels under Miri"
    )]
    fn base64_and_uri_lanes_match_every_x86_backend() {
        #[cfg(target_arch = "x86")]
        if !arch::is_x86_feature_detected!("sse2") {
            return;
        }
        let sse42 = arch::is_x86_feature_detected!("sse4.2");
        let ssse3 = arch::is_x86_feature_detected!("ssse3");
        let mut base64_block = [b'A'; 2 * WIDTH];
        let mut uri_block = [b'a'; 2 * WIDTH];
        for lane in 0..2 * WIDTH {
            for byte in lane_bytes(base64_block.len(), lane) {
                base64_block[lane] = byte;
                let expected_base64 = crate::base64::all_base64_alphabet(&base64_block);
                assert_eq!(
                    // SAFETY: runtime detection above establishes SSE2 support.
                    unsafe { all_base64_alphabet_sse2(&base64_block) },
                    expected_base64,
                    "base64 byte {byte:#04x} lane {lane}"
                );
                assert_eq!(
                    sse42.then(|| {
                        // SAFETY: runtime detection establishes SSE4.2 support.
                        unsafe { all_base64_alphabet_sse42(&base64_block) }
                    }),
                    sse42.then_some(expected_base64),
                    "SSE4.2 base64 byte {byte:#04x} lane {lane}"
                );

                uri_block[lane] = byte;
                let expected_uri = crate::uri::simple_uri_tail(&uri_block, 0);
                assert_eq!(
                    // SAFETY: runtime detection above establishes SSE2 support.
                    unsafe { is_simple_uri_tail_sse2(&uri_block) },
                    expected_uri,
                    "URI byte {byte:#04x} lane {lane}"
                );
                assert_eq!(
                    ssse3.then(|| {
                        // SAFETY: runtime detection establishes SSSE3 support.
                        unsafe { is_simple_uri_tail_ssse3(&uri_block) }
                    }),
                    ssse3.then_some(expected_uri),
                    "SSSE3 URI byte {byte:#04x} lane {lane}"
                );
                assert_eq!(
                    sse42.then(|| {
                        // SAFETY: runtime detection establishes SSE4.2 support.
                        unsafe { is_simple_uri_tail_sse42(&uri_block) }
                    }),
                    sse42.then_some(expected_uri),
                    "SSE4.2 URI byte {byte:#04x} lane {lane}"
                );
            }
            base64_block[lane] = b'A';
            uri_block[lane] = b'a';
        }
    }

    #[test]
    fn long_sse2_scanners_cover_full_blocks_and_overlapping_tails() {
        #[cfg(target_arch = "x86")]
        if !arch::is_x86_feature_detected!("sse2") {
            return;
        }

        let valid_token68 = [b'a'; 64];
        // SAFETY: runtime detection above establishes SSE2 support.
        assert!(unsafe { is_token68_sse2(&valid_token68) });
        let mut invalid_token68 = valid_token68;
        invalid_token68[20] = b':';
        // SAFETY: runtime detection above establishes SSE2 support.
        assert!(!unsafe { is_token68_sse2(&invalid_token68) });
        let mut padded_token68 = valid_token68;
        padded_token68[48..].fill(b'=');
        // SAFETY: runtime detection above establishes SSE2 support.
        assert!(unsafe { is_token68_sse2(&padded_token68) });
        let valid_token68_tail = [b'a'; 48];
        // SAFETY: runtime detection above establishes SSE2 support.
        assert!(unsafe { is_token68_sse2(&valid_token68_tail) });
        let mut invalid_token68_tail = valid_token68_tail;
        invalid_token68_tail[40] = b':';
        // SAFETY: runtime detection above establishes SSE2 support.
        assert!(!unsafe { is_token68_sse2(&invalid_token68_tail) });

        for length in [48, 49] {
            let valid_base64 = vec![b'A'; length];
            // SAFETY: runtime detection above establishes SSE2 support.
            assert!(unsafe { all_base64_alphabet_sse2(&valid_base64) });
            let mut invalid_base64 = valid_base64;
            invalid_base64[length - 1] = b'=';
            // SAFETY: runtime detection above establishes SSE2 support.
            assert!(!unsafe { all_base64_alphabet_sse2(&invalid_base64) });
        }

        let exact_list = [b'a'; 48];
        assert_eq!(
            // SAFETY: runtime detection above establishes SSE2 support.
            unsafe { scan_token_list_sse2(&exact_list, EmptyMembers::Skip) },
            TokenListScan::Members
        );
        let mut tailed_list = [b'a'; 49];
        tailed_list[47] = b',';
        assert_eq!(
            // SAFETY: runtime detection above establishes SSE2 support.
            unsafe { scan_token_list_sse2(&tailed_list, EmptyMembers::Skip) },
            TokenListScan::Members
        );
        tailed_list[48] = b' ';
        assert_eq!(
            // SAFETY: runtime detection above establishes SSE2 support.
            unsafe { scan_token_list_sse2(&tailed_list, EmptyMembers::Reject) },
            TokenListScan::Rejected
        );
        tailed_list[48] = b'(';
        assert_eq!(
            // SAFETY: runtime detection above establishes SSE2 support.
            unsafe { scan_token_list_sse2(&tailed_list, EmptyMembers::Skip) },
            TokenListScan::Rejected
        );
    }

    #[test]
    fn long_uri_paths_cover_every_available_x86_backend() {
        #[cfg(target_arch = "x86")]
        if !arch::is_x86_feature_detected!("sse2") {
            return;
        }

        fn exercise(scan: unsafe fn(&[u8]) -> bool) {
            let valid_exact = [b'a'; 48];
            // SAFETY: the caller supplies a scanner whose feature was detected.
            assert!(unsafe { scan(&valid_exact) });

            let valid_tail = [b'a'; 49];
            // SAFETY: the caller supplies a scanner whose feature was detected.
            assert!(unsafe { scan(&valid_tail) });

            let mut invalid_block = valid_exact;
            invalid_block[17] = b'%';
            // SAFETY: the caller supplies a scanner whose feature was detected.
            assert!(!unsafe { scan(&invalid_block) });

            let mut repeated_fragment = valid_exact;
            repeated_fragment[1] = b'#';
            repeated_fragment[33] = b'#';
            // SAFETY: the caller supplies a scanner whose feature was detected.
            assert!(!unsafe { scan(&repeated_fragment) });

            let mut invalid_tail = valid_tail;
            invalid_tail[48] = b'%';
            // SAFETY: the caller supplies a scanner whose feature was detected.
            assert!(!unsafe { scan(&invalid_tail) });

            let mut fragment_tail = valid_tail;
            fragment_tail[1] = b'#';
            fragment_tail[48] = b'#';
            // SAFETY: the caller supplies a scanner whose feature was detected.
            assert!(!unsafe { scan(&fragment_tail) });
        }

        exercise(is_simple_uri_tail_sse2);
        let _ = arch::is_x86_feature_detected!("ssse3").then(|| {
            exercise(is_simple_uri_tail_ssse3);
        });
        let _ = arch::is_x86_feature_detected!("sse4.2").then(|| {
            exercise(is_simple_uri_tail_sse42);
        });
    }

    #[test]
    fn short_sse2_list_folds_and_lane_fallbacks_are_explicit() {
        #[cfg(target_arch = "x86")]
        if !arch::is_x86_feature_detected!("sse2") {
            return;
        }
        let one = [b'a'; WIDTH];
        assert_eq!(
            // SAFETY: runtime detection above establishes SSE2 support.
            unsafe { scan_short_token_list_sse2(&one, EmptyMembers::Skip, false) },
            TokenListScan::Members
        );
        let two = [b'a'; 2 * WIDTH];
        assert_eq!(
            // SAFETY: runtime detection above establishes SSE2 support.
            unsafe { scan_short_token_list_sse2(&two, EmptyMembers::Skip, true) },
            TokenListScan::Members
        );
        #[cfg(target_pointer_width = "32")]
        assert_eq!(lanes_of(usize::MAX), u32::MAX);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(lanes_of(usize::MAX), WIDTH_LANES);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(
            shift_of(usize::try_from(u64::from(u32::MAX) + 1).expect("value fits a 64-bit usize"), 0),
            WIDTH_LANES
        );
    }
}
