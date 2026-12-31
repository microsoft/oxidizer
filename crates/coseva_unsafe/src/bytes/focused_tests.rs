// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::vec;
use core::str::from_utf8;

use super::*;
#[cfg(target_arch = "x86_64")]
use crate::search::X86_FEAT_AVX2;
use crate::storage::RecordStorage;
use crate::test_support::without_x86_features;

#[test]
fn rollback_helpers_truncate_partial_writes_on_overflow_and_oom() {
    let mut output = b"prefix:partial".to_vec();
    let rollback_len = 7;

    assert_eq!(checked_add_or_rollback(10, 5, &mut output, rollback_len), Ok(15));
    assert_eq!(output, b"prefix:partial");

    assert_eq!(
        checked_add_or_rollback(usize::MAX, 1, &mut output, rollback_len),
        Err(CsvRecordCapacityError)
    );
    assert_eq!(output, b"prefix:");

    output.extend_from_slice(b"partial");
    assert_eq!(checked_quoted_upper_or_rollback(4, &mut output, rollback_len), Ok(11));
    assert_eq!(output, b"prefix:partial");

    assert_eq!(
        checked_quoted_upper_or_rollback(usize::MAX, &mut output, rollback_len),
        Err(CsvRecordCapacityError)
    );
    assert_eq!(output, b"prefix:");

    output.extend_from_slice(b"partial");
    assert_eq!(
        checked_quoted_upper_or_rollback(usize::MAX / 2, &mut output, rollback_len),
        Err(CsvRecordCapacityError)
    );
    assert_eq!(output, b"prefix:");

    output.extend_from_slice(b"partial");
    assert_eq!(try_reserve_or_rollback(&mut output, 16, rollback_len), Ok(()));
    assert_eq!(output, b"prefix:partial");

    assert_eq!(
        try_reserve_or_rollback(&mut output, usize::MAX, rollback_len),
        Err(CsvRecordCapacityError)
    );
    assert_eq!(output, b"prefix:");
}

#[test]
fn terminated_appends_reserve_the_separator_when_only_the_field_fits() {
    for len in [1, 2, 7, 8, 15, 16, 31, 32] {
        let field = vec![b'x'; len];
        let mut output = Vec::with_capacity(len + 1);
        // Fill until exactly `len` spare bytes remain so `append_terminated`'s
        // in-function test assertion exercises reserving the extra separator byte
        // before either raw write.
        let prefix_len = output.capacity() - len;
        output.resize(prefix_len, b'p');
        assert_eq!(output.capacity() - output.len(), len);
        append_terminated(&mut output, &field, b'\n');
        let mut expected = vec![b'p'; prefix_len];
        expected.extend_from_slice(&field);
        expected.push(b'\n');
        assert_eq!(output, expected);
    }
}

#[test]
fn a_cold_quoted_middle_field_reserves_only_the_remaining_fields_and_separators() {
    for len in [31, 32, 33] {
        let field = vec![b'"'; len];
        for capacity in [0, 2 * len + 4] {
            let mut output = Vec::with_capacity(capacity);
            append_csv_record(&mut output, &[b"", &field, b""]).expect("csv record fits");
            let mut expected = vec![b','];
            expected.extend(quoted(&field, b'"', b'"'));
            expected.extend_from_slice(b",\n");
            assert_eq!(output, expected);
            assert_eq!(output.capacity(), if capacity == 0 { 2 * (len + 3) } else { 2 * capacity });
        }
    }
}

#[test]
fn a_long_bom_in_a_nonfirst_field_stays_unquoted_after_a_fast_to_cold_handoff() {
    let mut field = b"\xef\xbb\xbf".to_vec();
    field.resize(33, b'x');
    let mut output = Vec::with_capacity(66);
    append_csv_record(&mut output, &[b"prefix", &field]).expect("csv record fits");
    let mut expected = b"prefix,".to_vec();
    expected.extend_from_slice(&field);
    expected.push(b'\n');
    assert_eq!(output, expected);
}

#[test]
fn plain_csv_fields_use_fused_passes_only_where_the_kernel_reuses_loaded_bytes() {
    for len in [7, 8, 15, 16, 31, 32, 33] {
        let field = vec![b'x'; len];
        let fused = len < 16 || (len <= 32 && cfg!(all(target_arch = "x86_64", target_feature = "sse2")));
        #[cfg(target_arch = "x86_64")]
        let fused = fused || (len > 32 && crate::search::avx2_available());
        for prefixed in [false, true] {
            let mut output = Vec::with_capacity(128);
            output.extend_from_slice(b"prefix");
            CSV_FIELD_PASSES.with(|count| count.set(0));
            if prefixed {
                append_csv_field_prefixed(&mut output, b',', &field);
            } else {
                append_csv_field(&mut output, &field, false);
            }
            assert_eq!(&output[..6], b"prefix");
            assert_eq!(&output[6 + usize::from(prefixed)..], field);
            if prefixed {
                assert_eq!(output[6], b',');
            }
            assert_eq!(CSV_FIELD_PASSES.with(Cell::get), if fused { 1 } else { 2 });
        }
    }
}

#[test]
fn rejected_short_csv_candidates_preserve_their_raw_field_reservation() {
    for len in [31, 32, 33] {
        let mut field = vec![b'x'; len];
        field[0] = b',';
        for prefixed in [false, true] {
            let mut output = Vec::new();
            if prefixed {
                append_csv_field_prefixed(&mut output, b',', &field);
            } else {
                append_csv_field(&mut output, &field, false);
            }
            let mut expected = if prefixed { vec![b','] } else { vec![] };
            expected.extend(quoted(&field, b'"', b'"'));
            assert_eq!(output, expected);
            if len <= 32 {
                assert_eq!(output.capacity(), 2 * (len + usize::from(prefixed)));
            }
        }
    }
}

#[test]
fn cold_csv_records_still_reuse_loaded_bytes_for_plain_trailing_fields() {
    for len in [7, 8, 15, 16, 31, 32, 33] {
        let field = vec![b'x'; len];
        let mut output = Vec::new();
        CSV_FIELD_PASSES.with(|count| count.set(0));
        append_csv_record(&mut output, &[b"\xef\xbb\xbfhead".as_slice(), &field]).expect("csv record fits");
        let mut expected = b"\"\xef\xbb\xbfhead\",".to_vec();
        expected.extend_from_slice(&field);
        expected.push(b'\n');
        assert_eq!(output, expected);
        let fused = len < 16 || (len <= 32 && cfg!(all(target_arch = "x86_64", target_feature = "sse2")));
        assert_eq!(CSV_FIELD_PASSES.with(Cell::get), if fused { 1 } else { 2 });
    }
}

#[test]
fn plain_storage_records_reserve_the_terminator_without_false_bom_fallback() {
    for prefix in [b"xyz".as_slice(), b"\xefxy", b"\xef\xbbx", b"x\xbb\xbf", b"\xefx\xbf"] {
        let mut field = prefix.to_vec();
        field.resize(33, b'x');
        let mut storage = crate::storage::RecordStorage::new();
        storage.append_field(&field);
        let mut output = Vec::new();
        append_csv_storage(&mut output, &storage);
        field.push(b'\n');
        assert_eq!(output, field);
        assert!(output.capacity() <= output.len());
    }
    for field in [b"\xef".as_slice(), b"\xef\xbb"] {
        let mut storage = crate::storage::RecordStorage::new();
        storage.append_field(field);
        let mut output = Vec::new();
        append_csv_storage(&mut output, &storage);
        let mut expected = field.to_vec();
        expected.push(b'\n');
        assert_eq!(output, expected);
    }
}

#[test]
fn csv_records_leave_room_for_a_separator_after_every_maximum_short_field() {
    let field = [b'x'; 32];
    for count in [1, 2, 3] {
        for prefix in [0, 1, 8] {
            let mut output = Vec::with_capacity(prefix + count * field.len());
            output.resize(prefix, b'p');
            let fields = vec![field.as_slice(); count];
            let mut expected = output.clone();
            for index in 0..count {
                expected.extend_from_slice(&field);
                expected.push(if index + 1 == count { b'\n' } else { b',' });
            }
            append_csv_record(&mut output, &fields).expect("csv record fits");
            assert!(output.len() <= output.capacity());
            assert_eq!(output, expected);
        }
    }
}

#[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
#[test]
fn escaped_scalar_appends_reserve_the_unescaped_tail_before_incremental_growth() {
    for len in [127, 128, 129] {
        let mut output = Vec::with_capacity(64);
        output.resize(64, b'p');
        let field = vec![b','; len];
        append_unquoted_escaped(&mut output, b',', b'"', b'\n', false, b'\\', false, &field);
        assert_eq!(&output[..64], &[b'p'; 64]);
        assert_eq!(&output[64..], b"\\,".repeat(len));
        assert!(
            output.capacity() <= 2 * (64 + len),
            "pre-reserving the field should avoid a third buffer doubling"
        );
    }
}

#[test]
fn csv_word_classification_matches_scalar_membership_for_every_byte_and_lane() {
    for fill in [0, 1, b'!', b'-', 0x80, 0xff] {
        for lane in 0..8 {
            for byte in 0..=u8::MAX {
                let mut bytes = [fill; 8];
                bytes[lane] = byte;
                assert_eq!(
                    word_has_csv_special(u64::from_le_bytes(bytes)),
                    bytes.iter().any(|b| b",\"\n\r".contains(b)),
                    "{bytes:?}"
                );
            }
        }
    }
}

#[test]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn fused_short_csv_copy_does_not_classify_the_byte_after_the_field() {
    for len in 16..=32 {
        for following in b",\"\r\n" {
            let mut input = [b'a'; 33];
            input[len] = *following;
            let mut output = [0xa5; 34];
            // SAFETY: disjoint arrays provide every readable and writable byte.
            let accepted = unsafe { try_copy_unquoted_csv_short(input.as_ptr(), output.as_mut_ptr().add(1), len) };
            assert!(accepted, "len={len}, following={following}");
            assert_eq!(&output[1..=len], &input[..len]);
            assert_eq!(output[0], 0xa5);
            assert_eq!(output[len + 1], 0xa5);
        }
    }
}

#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn assert_short_csv_copy_case<const BUF_LEN: usize>(field: &[u8], offset: usize, context: core::fmt::Arguments<'_>) {
    let expected = !field.iter().any(|b| b",\"\n\r".contains(b));
    let mut output = [0xa5; BUF_LEN];
    // SAFETY: disjoint buffers provide `field.len() <= 32` readable/writable bytes at `offset`.
    let accepted = unsafe { try_copy_unquoted_csv_short(field.as_ptr(), output.as_mut_ptr().add(offset), field.len()) };
    assert_eq!(accepted, expected, "{context}");
    assert_eq!(&output[..offset], &[0xa5; BUF_LEN][..offset]);
    assert_eq!(&output[offset + field.len()..], &[0xa5; BUF_LEN][offset + field.len()..]);
    if accepted {
        assert_eq!(&output[offset..offset + field.len()], field);
    }
}

#[test]
fn fused_short_csv_copy_reports_fallback_instead_of_hiding_it_behind_the_encoder() {
    for fill in [b'x', 0x80, 0xff] {
        for len in [0, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 24, 31, 32] {
            for lane in 0..len.max(1) {
                for byte in 0..=u8::MAX {
                    if cfg!(miri) && lane != 0 && lane + 1 < len && !matches!(byte, 0 | b'x' | b',' | b'"' | b'\n' | b'\r' | 0x80 | 0xff) {
                        continue;
                    }
                    let mut input = [fill; 32];
                    input[lane] = byte;
                    assert_short_csv_copy_case::<48>(&input[..len], 7, format_args!("len={len}, lane={lane}, byte={byte}"));
                }
            }
        }
    }
}

#[test]
fn single_column_delta_encoding_omits_second_lane() {
    for width in [DeltaWidth::One, DeltaWidth::Two, DeltaWidth::Four, DeltaWidth::Eight] {
        let mut output = b"old".to_vec();
        append_le_delta_pairs(&mut output, &[1, 5], 0, width, None);
        let mut expected = b"old".to_vec();
        for value in [1_u64, 5] {
            expected.extend_from_slice(&value.to_le_bytes()[..width.bytes()]);
        }
        assert_eq!(output, expected);
    }
}

#[test]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn raw_short_copies_write_exactly_the_requested_range_even_for_zero_length() {
    let source: Vec<_> = (0_u8..=127).map(|byte| byte.wrapping_mul(37)).collect();
    for len in 0..=96 {
        for copy in [copy_short_nonoverlapping, copy_short_nonoverlapping_scalar] {
            let mut output = [0xa5; 128];
            // SAFETY: disjoint buffers contain at least `len` initialized/readable bytes.
            unsafe { copy(source.as_ptr(), output.as_mut_ptr().add(7), len) };
            assert_eq!(&output[..7], &[0xa5; 7]);
            assert_eq!(&output[7..7 + len], &source[..len]);
            assert!(output[7 + len..].iter().all(|&byte| byte == 0xa5), "len={len}");
        }
    }
}

fn quoted(field: &[u8], quote: u8, escape: u8) -> Vec<u8> {
    let mut output = vec![quote];
    for &byte in field {
        if byte == quote || (escape != quote && byte == escape) {
            output.push(escape);
        }
        output.push(byte);
    }
    output.push(quote);
    output
}

fn csv_field(field: &[u8], first: bool) -> Vec<u8> {
    if field.iter().any(|b| b",\"\n\r".contains(b)) || (first && field.starts_with(b"\xef\xbb\xbf")) {
        quoted(field, b'"', b'"')
    } else {
        field.to_vec()
    }
}

#[test]
fn appends_preserve_prefix_and_all_short_copy_boundaries() {
    for len in 0..=65_u8 {
        let field: Vec<_> = (0..len).map(|i| i.wrapping_mul(37)).collect();
        for spare in [0, 128] {
            for operation in 0..3 {
                let mut output = Vec::with_capacity(spare);
                output.extend_from_slice(b"old");
                let mut expected = output.clone();
                match operation {
                    0 => {
                        append_short(&mut output, &field);
                        expected.extend_from_slice(&field);
                    }
                    1 => {
                        append_prefixed(&mut output, b':', &field);
                        expected.push(b':');
                        expected.extend_from_slice(&field);
                    }
                    _ => {
                        append_terminated(&mut output, &field, b'!');
                        expected.extend_from_slice(&field);
                        expected.push(b'!');
                    }
                }
                assert_eq!(output, expected, "len={len} operation={operation}");
            }
        }
    }
}

#[test]
fn csv_field_encoding_detects_every_special_byte_in_every_lane() {
    for len in [1, 2, 3, 4, 7, 8, 9, 15, 16, 17, 24, 31, 32, 33, 63, 64, 65, 129] {
        for position in 0..len {
            if cfg!(miri) && !matches!(position, 0 | 7 | 8 | 15 | 16 | 31 | 32 | 63 | 64 | 127 | 128) && position + 1 < len {
                continue;
            }
            for special in [b'a', b',', b'"', b'\n', b'\r', 0, 0xff] {
                let mut field = vec![b'x'; len];
                field[position] = special;
                let expected = csv_field(&field, false);
                assert_eq!(needs_csv_quotes_fast(&field, false), expected != field);
                let mut output = b"old:".to_vec();
                append_csv_field(&mut output, &field, false);
                assert_eq!(&output[..4], b"old:");
                assert_eq!(&output[4..], expected);
                let mut output = b"old".to_vec();
                append_csv_field_prefixed(&mut output, b';', &field);
                assert_eq!(&output[..4], b"old;");
                assert_eq!(&output[4..], expected);
            }
        }
    }
}

#[test]
fn csv_records_preserve_empty_fields_and_only_quote_a_leading_bom() {
    for fields in [
        vec![],
        vec![b"".as_slice()],
        vec![b"a".as_slice()],
        vec![b"a,b".as_slice()],
        vec![b"\xef\xbb\xbfhead".as_slice()],
        vec![b"", b"", b""],
        vec![b"\xef\xbb\xbfhead", b"\xef\xbb\xbftail", b"x\"y", b""],
        vec![b"\xef\xbb", b"a,b", b"\r\n"],
    ] {
        let mut expected = b"existing\n".to_vec();
        for (index, field) in fields.iter().enumerate() {
            if index != 0 {
                expected.push(b',');
            }
            expected.extend(csv_field(field, index == 0));
            let mut single = Vec::new();
            append_csv_field(&mut single, field, index == 0);
            assert_eq!(single, csv_field(field, index == 0));
        }
        expected.push(b'\n');
        let mut output = b"existing\n".to_vec();
        append_csv_record(&mut output, &fields).expect("csv record fits");
        assert_eq!(output, expected);
        let mut storage = crate::storage::RecordStorage::new();
        for field in &fields {
            storage.append_field(field);
        }
        let mut output = b"existing\n".to_vec();
        append_csv_storage(&mut output, &storage);
        if fields.len() == 1 && fields[0].is_empty() {
            assert_eq!(output, b"existing\n\"\"\n");
        } else {
            assert_eq!(output, expected);
        }
    }
}

#[test]
fn quoted_writers_escape_dense_runs_and_vector_tails() {
    for len in [0, 1, 3, 7, 15, 16, 17, 31, 32, 33, 63, 64, 65, 129, 257] {
        for pattern in [b"x'\\\0".as_slice(), b"''''", b"\\\\", b"plain"] {
            let field: Vec<_> = pattern.iter().copied().cycle().take(len).collect();
            let mut output = b"prefix".to_vec();
            append_quoted_double(&mut output, b'\'', &field);
            assert_eq!(&output[..6], b"prefix");
            assert_eq!(&output[6..], quoted(&field, b'\'', b'\''));
            let mut output = b"prefix".to_vec();
            append_quoted_escape(&mut output, b'\'', b'\\', &field);
            assert_eq!(&output[..6], b"prefix");
            assert_eq!(&output[6..], quoted(&field, b'\'', b'\\'));
        }
    }
}

#[test]
fn unquoted_escaping_preserves_binary_bytes_and_mysql_control_mappings() {
    let input: Vec<_> = (0_u8..=255).cycle().take(513).collect();
    for len in [0, 1, 15, 16, 17, 31, 32, 33, 63, 64, 65, 255, 256, 257, 513] {
        for mysql in [false, true] {
            for escape_cr in [false, true] {
                let mut expected = b"old".to_vec();
                for &byte in &input[..len] {
                    let control = if mysql {
                        match byte {
                            0 => Some(b'0'),
                            8 => Some(b'b'),
                            b'\n' => Some(b'n'),
                            b'\r' => Some(b'r'),
                            b'\t' => Some(b't'),
                            26 => Some(b'Z'),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    if let Some(mapped) = control {
                        expected.extend_from_slice(&[b'\\', mapped]);
                    } else {
                        if b",\"|".contains(&byte) || byte == b'\\' || (escape_cr && byte == b'\r') {
                            expected.push(b'\\');
                        }
                        expected.push(byte);
                    }
                }
                let mut output = b"old".to_vec();
                append_unquoted_escaped(&mut output, b',', b'"', b'|', escape_cr, b'\\', mysql, &input[..len]);
                assert_eq!(output, expected, "len={len} mysql={mysql} cr={escape_cr}");
            }
        }
    }
}

#[test]
fn csv_record_fast_path_and_quoted_fallback_preserve_all_short_fields() {
    for len in 0..=33 {
        if cfg!(miri) && !matches!(len, 0 | 1 | 3 | 7..=9 | 15..=17 | 31..=33) {
            continue;
        }
        for special in [None, Some(b','), Some(b'"'), Some(b'\r'), Some(b'\n')] {
            let mut field: Vec<_> = (0..len).map(|i| b'a' + (i % 26)).collect();
            if let Some(byte) = special {
                field.insert(usize::from(len / 2), byte);
            }
            for position in 0..3 {
                let mut fields = [b"first".as_slice(), b"middle", b"last"];
                fields[position] = &field;
                let mut expected = b"prefix:".to_vec();
                for (i, bytes) in fields.iter().enumerate() {
                    if i != 0 {
                        expected.push(b',');
                    }
                    expected.extend(csv_field(bytes, i == 0));
                }
                expected.push(b'\n');
                for spare in [0, 3 * 33, 4096] {
                    if cfg!(miri) && spare == 3 * 33 {
                        continue;
                    }
                    let mut output = Vec::with_capacity(7 + spare);
                    output.extend_from_slice(b"prefix:");
                    append_csv_record(&mut output, &fields).expect("csv record fits");
                    assert_eq!(output, expected, "len={len} position={position}");
                    let mut storage = crate::storage::RecordStorage::new();
                    for bytes in fields {
                        storage.append_field(bytes);
                    }
                    let mut output = Vec::with_capacity(7 + spare);
                    output.extend_from_slice(b"prefix:");
                    append_csv_storage(&mut output, &storage);
                    assert_eq!(output, expected);
                }
            }
        }
    }
}

#[test]
fn utf8_validation_accepts_scalar_boundaries_and_rejects_overlong_surrogate_and_truncated_forms() {
    let sequences = [
        b"\x7f".as_slice(),
        b"\x80",
        b"\xc0\x80",
        b"\xc1\xbf",
        b"\xc2\x80",
        b"\xdf\xbf",
        b"\xe0\x9f\xbf",
        b"\xe0\xa0\x80",
        b"\xed\x9f\xbf",
        b"\xed\xa0\x80",
        b"\xee\x80\x80",
        b"\xef\xbf\xbf",
        b"\xf0\x8f\xbf\xbf",
        b"\xf0\x90\x80\x80",
        b"\xf4\x8f\xbf\xbf",
        b"\xf4\x90\x80\x80",
        b"\xf5\x80\x80\x80",
        b"\xff",
        b"\xe2A\xac",
        b"\xe2\x82A",
        b"\xf0A\x80\x80",
        b"\xf0\x90A\x80",
        b"\xf0\x90\x80A",
    ];
    for prefix in [0, 1, 7, 15, 16, 28, 29, 30, 31, 32, 63, 64, 65] {
        for sequence in sequences {
            for taken in 1..=sequence.len() {
                let mut bytes = vec![b'a'; prefix];
                bytes.extend_from_slice(&sequence[..taken]);
                let expected = from_utf8(&bytes);
                assert_eq!(borrow_utf8(&bytes), expected, "{bytes:?}");
                assert_eq!(is_valid_utf8(&bytes), expected.is_ok(), "{bytes:?}");
                assert_eq!(validate_utf8_short(&bytes), expected.is_ok(), "{bytes:?}");
                assert_eq!(is_valid_utf8_non_ascii(&bytes), expected.is_ok(), "{bytes:?}");
            }
        }
    }
}

#[test]
fn ascii_and_utf8_checks_inspect_every_lane_of_unaligned_slices() {
    for len in 0..=129 {
        if cfg!(miri) && !matches!(len, 0 | 1 | 7..=9 | 15..=17 | 31..=33 | 63..=65 | 127..=129) {
            continue;
        }
        let mut backing = vec![b'x'; len + 7];
        for alignment in [0, 1, 3, 7] {
            let bytes = &mut backing[alignment..alignment + len];
            assert!(is_ascii(bytes));
            assert_eq!(borrow_utf8(bytes), from_utf8(bytes));
            for i in 0..len {
                if cfg!(miri) && !matches!(i, 0 | 1 | 7..=9 | 15..=17 | 31..=33 | 63..=65 | 127..=128) && i + 1 != len {
                    continue;
                }
                bytes[i] = 0xff;
                assert!(!is_ascii(bytes), "len={len} alignment={alignment} index={i}");
                assert!(!is_valid_utf8(bytes));
                assert_eq!(borrow_utf8(bytes), from_utf8(bytes));
                bytes[i] = b'x';
            }
        }
    }
}

#[test]
fn delta_pair_encoding_wraps_and_interleaves_each_supported_width() {
    let first = [0, 1, 0x1234, u64::MAX, 0x1234_5678_9abc_def0];
    let second = [u64::MAX, 0, 0x8765_4321, 17, 0xffff_ffff];
    let widths = [DeltaWidth::One, DeltaWidth::Two, DeltaWidth::Four, DeltaWidth::Eight];
    for first_width in widths {
        for second_width in [
            None,
            Some(DeltaWidth::One),
            Some(DeltaWidth::Two),
            Some(DeltaWidth::Four),
            Some(DeltaWidth::Eight),
        ] {
            let mut expected = b"prefix".to_vec();
            for (&a, &b) in first.iter().zip(&second) {
                expected.extend_from_slice(&a.wrapping_sub(19).to_le_bytes()[..first_width.bytes()]);
                if let Some(w2) = second_width {
                    expected.extend_from_slice(&b.wrapping_sub(u64::MAX - 2).to_le_bytes()[..w2.bytes()]);
                }
            }

            let mut output = b"prefix".to_vec();
            append_le_delta_pairs(
                &mut output,
                &first,
                19,
                first_width,
                second_width.map(|w2| (second.as_slice(), u64::MAX - 2, w2)),
            );
            assert_eq!(output, expected);
        }
    }
}

#[test]
fn bom_detection_requires_all_three_bytes_within_the_first_field() {
    for first in [
        b"".as_slice(),
        b"\xef",
        b"\xef\xbb",
        b"\xef\xbb\xbf",
        b"\xef\xbb\xbfrest",
        b"\xee\xbb\xbf",
        b"\xef\xba\xbf",
        b"\xef\xbb\xbe",
        b"x\xef\xbb\xbf",
    ] {
        for capacity in [0, 256] {
            let fields = [first, b"\xef\xbb\xbfsecond", b"tail"];
            let mut expected = b"old:".to_vec();
            for (i, field) in fields.iter().enumerate() {
                if i != 0 {
                    expected.push(b',');
                }
                expected.extend(csv_field(field, i == 0));
                assert_eq!(needs_csv_quotes_fast(field, i == 0), csv_field(field, i == 0) != *field);
            }
            expected.push(b'\n');
            let mut record = Vec::with_capacity(capacity);
            record.extend_from_slice(b"old:");
            append_csv_record(&mut record, &fields).expect("csv record fits");
            assert_eq!(record, expected, "first={first:?} capacity={capacity}");
            let mut storage = crate::storage::RecordStorage::new();
            for field in fields {
                storage.append_field(field);
            }
            let mut record = Vec::with_capacity(capacity);
            record.extend_from_slice(b"old:");
            append_csv_storage(&mut record, &storage);
            assert_eq!(record, expected);
            for first_field in [false, true] {
                let mut output = b"old".to_vec();
                append_csv_field(&mut output, first, first_field);
                assert_eq!(&output[3..], csv_field(first, first_field));
            }
        }
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "the short-copy fallback matrix covers unsafe buffer boundaries; native and careful suites retain this exhaustive matrix"
)]
fn fused_short_copy_returns_its_acceptance_decision_and_preserves_surrounding_bytes() {
    for len in 0..=32 {
        for value in 0..=255_u8 {
            for position in 0..len.max(1) {
                let mut field = vec![b'x'; len];
                if len != 0 {
                    field[position] = value;
                }
                assert_short_csv_copy_case::<34>(&field, 1, format_args!("len={len} value={value} position={position}"));
            }
        }
    }
}

#[test]
fn utf8_short_validator_checks_later_codepoints_after_a_four_byte_character() {
    for lead in ["😀".as_bytes(), "😀😀".as_bytes()] {
        for suffix in [b"\xff".as_slice(), b"\xc3", b"\xc2A", b"\xc0\x80", b"\xed\xa0\x80", b"a\xff"] {
            let mut input = lead.to_vec();
            input.extend_from_slice(suffix);
            assert!(!validate_utf8_short(&input), "{input:?}");
            assert_eq!(borrow_utf8_slow(&input), from_utf8(&input));
        }
    }
    for second in 0..=255_u8 {
        let input = [0xf1, second, 0x80, 0x80];
        assert_eq!(validate_utf8_short(&input), from_utf8(&input).is_ok(), "{input:?}");
    }
    #[cfg(target_arch = "x86_64")]
    {
        assert_eq!(dup_utf8_table(UTF8_T1), UTF8_T1_256);
        assert_eq!(dup_utf8_table(UTF8_T2), UTF8_T2_256);
        assert_eq!(dup_utf8_table(UTF8_T3), UTF8_T3_256);
    }
}

#[test]
fn long_records_encode_special_bytes_at_vector_and_tail_boundaries() {
    let check = || {
        for length in [15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129, 256, 257] {
            let mut cases = vec![
                vec![b'x'; length],
                vec![b'"'; length],
                (0..length).map(|position| if position % 3 == 0 { b'"' } else { b'x' }).collect(),
            ];
            for position in [0, 31, 32, 63, 64, 95, 96, 127, 128, 255, 256] {
                if position < length {
                    for byte in *b",\"\r\n" {
                        let mut field = vec![b'x'; length];
                        field[position] = byte;
                        cases.push(field);
                    }
                }
            }
            for field in cases {
                let encoded = csv_field(&field, false);
                let fields = [b"first".as_slice(), field.as_slice(), b""];
                let mut storage = RecordStorage::new();
                for value in fields {
                    storage.append_field(value);
                }
                for spare in [0, 2 * length + 64] {
                    let mut expected = b"prefix:first,".to_vec();
                    expected.extend_from_slice(&encoded);
                    expected.extend_from_slice(b",\n");
                    let mut output = Vec::with_capacity(7 + spare);
                    output.extend_from_slice(b"prefix:");
                    append_csv_record(&mut output, &fields).expect("csv record fits");
                    assert_eq!(output, expected, "length={length} spare={spare}");
                    let mut output = Vec::with_capacity(7 + spare);
                    output.extend_from_slice(b"prefix:");
                    append_csv_storage(&mut output, &storage);
                    assert_eq!(output, expected, "length={length} spare={spare}");
                }
                let mut output = b"prefix:".to_vec();
                append_csv_field(&mut output, &field, false);
                assert_eq!(&output[7..], encoded);
                let mut output = b"prefix:".to_vec();
                append_csv_field_prefixed(&mut output, b';', &field);
                assert_eq!(&output[..8], b"prefix:;");
                assert_eq!(&output[8..], encoded);
            }
        }
    };
    check();
    without_x86_features(u8::MAX, check);
}

#[test]
fn scalar_utf8_validation_matches_standard_errors_across_block_boundaries() {
    without_x86_features(u8::MAX, || {
        for length in [0, 1, 7, 14, 15, 16, 31, 32, 33, 63, 64, 65] {
            for suffix in [
                b"\xc2\xa2".as_slice(),
                b"\xe2\x82\xac",
                b"\xf0\x9f\x98\x80",
                b"\xc0\x80",
                b"\xed\xa0\x80",
                b"\xf4\x90\x80\x80",
                b"\xe2\x82",
                b"\xff",
            ] {
                let mut bytes = vec![b'x'; length];
                bytes.extend_from_slice(suffix);
                let expected = from_utf8(&bytes);
                assert_eq!(borrow_utf8(&bytes), expected);
                assert_eq!(is_valid_utf8(&bytes), expected.is_ok());
                assert_eq!(is_valid_utf8_non_ascii(&bytes), expected.is_ok());
                assert!(!is_ascii(&bytes));
            }
        }
        let ascii = [b'x'; 129];
        assert!(is_ascii(&ascii));
        assert_eq!(borrow_utf8(&ascii), from_utf8(&ascii));
    });
}

#[cfg(target_arch = "x86_64")]
#[test]
fn escaped_prefixes_preserve_plain_suffixes_when_output_grows() {
    for width in [16usize, 32] {
        let mut plain_suffix = vec![b'"'; 4 * width];
        plain_suffix.resize(6 * width, b'x');
        let mut partial_tail = vec![b'x'; 4 * width + 2];
        partial_tail[..width + 2].fill(b'"');
        partial_tail[3 * width..4 * width].fill(b'"');
        for field in [plain_suffix, partial_tail] {
            let mut expected = b"prefix:".to_vec();
            for &byte in &field {
                if byte == b'"' {
                    expected.push(b'\\');
                }
                expected.push(byte);
            }
            for disabled in [0, X86_FEAT_AVX2] {
                without_x86_features(disabled, || {
                    let mut output = Vec::with_capacity(7 + field.len() + 2 * width);
                    output.extend_from_slice(b"prefix:");
                    append_unquoted_escaped(&mut output, b',', b'"', b'\n', false, b'\\', false, &field);
                    assert_eq!(output, expected, "width={width} disabled={disabled}");
                });
            }
        }
    }
}

#[test]
fn plain_unquoted_escaped_fields_do_not_grow_exact_capacity_buffer() {
    for len in [16usize, 32, 64, 96] {
        let field = vec![b'x'; len];
        let mut output = Vec::with_capacity(len + 8);
        let initial_capacity = output.capacity();
        let prefix_len = initial_capacity - len;
        output.resize(prefix_len, b'p');
        append_unquoted_escaped(&mut output, b',', b'"', b'\n', false, b'\\', false, &field);
        assert_eq!(output.capacity(), initial_capacity, "len={len}");
        assert_eq!(&output[prefix_len..], field.as_slice());
    }
}
