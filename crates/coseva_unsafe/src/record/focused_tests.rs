// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::vec;
use core::iter::repeat_n;

use super::*;
#[cfg(target_arch = "x86_64")]
use crate::storage::Utf8RecordStorage;
#[cfg(target_arch = "x86_64")]
use crate::test_support::{without_avx2, without_x86_features};

#[test]
fn quoted_prefixes_reject_junk_before_a_line_feed() {
    for ending in [b"\n".as_slice(), b"\r\n", b"x\n", b" \n"] {
        let input = [b"\"value\"".as_slice(), ending].concat();
        let mut output = RecordStorage::new();
        let result = try_parse_quoted_prefix::<b',', true>(&input, &mut output, 64, 64, 8);
        assert_eq!(result, matches!(ending, b"\n" | b"\r\n").then_some((input.len(), true)),);
    }
}

#[test]
fn empty_quoted_prefix_windows_decline_without_allocating_output_fields_or_bytes() {
    for (input, limit) in [(b"".as_slice(), 16), (b"\"a\",b\n".as_slice(), 0)] {
        let mut output = RecordStorage::new();
        assert_eq!(try_parse_quoted_prefix::<b',', true>(input, &mut output, limit, 8, 2), None);
        assert_eq!((output.field_capacity(), output.byte_capacity()), (0, 0));
        assert!(output.is_empty());
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn borrowed_kernels_decline_an_input_window_that_has_not_been_prepared() {
    let input = b"a,b\n";
    for len in [0, input.len() - 1] {
        let mut storage = SpanStorage::with_capacity(0);
        assert!(storage.begin(&input[..len], input.len()));
        assert_eq!(
            try_parse_default_borrowed_plain::<b','>(input, 0, &mut storage),
            Err(PlainDecline::Other)
        );
        assert_eq!(
            try_parse_default_borrowed_plain_cached::<b','>(input, 0, &mut storage, &mut PlainMaskCache::new()),
            Err(PlainDecline::Other)
        );
        assert_eq!(storage.len(), 0);
        assert_eq!(
            try_parse_borrowed_quoted_window::<b',', true>(input, 0, &mut storage),
            BorrowedQuotedOutcome::Declined
        );
        assert_eq!((storage.len(), storage.scratch_len()), (0, 0));
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
#[test]
fn dense_plain_blocks_reserve_every_slot_and_declines_restore_published_partial_fields() {
    let mut input = vec![b','; 64];
    input.push(b'\n');
    for (capacity, expected) in [(0, 128), (63, 252), (64, 128), (65, 130)] {
        let mut storage = SpanStorage::with_capacity(capacity);
        assert!(storage.begin(&input, input.len()));
        assert_eq!(try_parse_default_borrowed_plain::<b','>(&input, 0, &mut storage), Ok(input.len()));
        assert_eq!(storage.len(), 65);
        assert!(storage.resolved(&input).fields().all(<[u8]>::is_empty));
        assert_eq!(storage.spans_mut().capacity(), expected);
    }
    let mut input = b"p\n".to_vec();
    input.resize(2 + MAX_BATCHED_RECORD + 1, b',');
    let mut storage = SpanStorage::with_capacity(0);
    assert!(storage.begin(&input, input.len()));
    assert!(storage.try_push_input_bounded(0..1, false, 1, 1));
    assert_eq!(
        try_parse_default_borrowed_plain::<b','>(&input, 2, &mut storage),
        Err(PlainDecline::Other)
    );
    assert_eq!(storage.len(), 1);
    assert_eq!(storage.get(&input, 0), Some(b"p".as_slice()));
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn quoted_simd_preserves_opening_and_closing_permissions_across_block_boundaries() {
    #[cfg(target_arch = "x86_64")]
    if !std::is_x86_feature_detected!("avx2") || !std::is_x86_feature_detected!("popcnt") {
        return;
    }
    for escaped in [false, true] {
        let mut input = vec![b'"'];
        input.extend_from_slice(&[b'x'; 62]);
        input.extend_from_slice(if escaped { b"\"\"\"\n" } else { b"\"\n" });
        let mut storage = SpanStorage::with_capacity(0);
        assert!(storage.begin(&input, input.len()));
        // SAFETY: native SIMD is available and the input bounds were prepared.
        let result = unsafe { try_parse_default_borrowed_quoted_simd::<b',', true>(&input, 0, &mut storage) };
        assert_eq!(result, Some((input.len(), true, 1)));
        let mut expected = vec![b'x'; 62];
        if escaped {
            expected.push(b'"');
        }
        assert_eq!(storage.get(&input, 0), Some(expected.as_slice()));
    }
    let mut input = vec![b','; 64];
    input.extend_from_slice(b"\"x\"\n");
    let mut storage = SpanStorage::with_capacity(0);
    assert!(storage.begin(&input, input.len()));
    // SAFETY: native SIMD is available and the input bounds were prepared.
    let result = unsafe { try_parse_default_borrowed_quoted_simd::<b',', true>(&input, 0, &mut storage) };
    assert_eq!(result, Some((input.len(), true, 1)));
    assert_eq!(storage.len(), 65);
    assert_eq!(storage.get(&input, 64), Some(b"x".as_slice()));
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn quoted_simd_scan_budgets_are_relative_to_the_record_start_for_plain_and_quoted_records() {
    #[cfg(target_arch = "x86_64")]
    if !std::is_x86_feature_detected!("avx2") || !std::is_x86_feature_detected!("popcnt") {
        return;
    }
    for prefix in [0, 1, 63] {
        for quoted in [false, true] {
            for len in [
                MAX_BATCHED_RECORD - 1,
                MAX_BATCHED_RECORD,
                MAX_BATCHED_RECORD + 1,
                MAX_BATCHED_RECORD + 2,
            ] {
                let mut input = vec![b'p'; prefix];
                input.resize(prefix + len, b'x');
                input[prefix + len - 1] = b'\n';
                if quoted {
                    input[prefix] = b'"';
                    input[prefix + len - 2] = b'"';
                }
                let mut storage = SpanStorage::with_capacity(0);
                assert!(storage.begin(&input, input.len()));
                // SAFETY: native SIMD is available and the input bounds were prepared.
                let result = unsafe { try_parse_default_borrowed_quoted_simd::<b',', true>(&input, prefix, &mut storage) };
                let accepted = len <= MAX_BATCHED_RECORD + usize::from(quoted);
                assert_eq!(
                    result,
                    accepted.then_some((len, quoted, 1)),
                    "prefix={prefix}, quoted={quoted}, len={len}"
                );
                assert_eq!(storage.len(), usize::from(accepted));
            }
        }
    }
}

#[test]
fn quoted_crlf_lookahead_stays_inside_the_record_limit_and_prefixes_need_a_following_field() {
    let input = b"\"x\"\r\n";
    for limit in [input.len() - 1, input.len(), input.len() + 1] {
        let mut output = RecordStorage::new();
        assert_eq!(
            try_parse_quoted_record_portable::<b',', true>(input, &mut output, limit, 1, 1),
            (limit >= input.len()).then_some((input.len(), true)),
        );
    }
    for input in [b"\"x\",".as_slice(), b"\"x\""] {
        let mut output = RecordStorage::new();
        assert_eq!(try_parse_quoted_prefix::<b',', true>(input, &mut output, input.len(), 1, 2), None,);
    }
}

#[test]
fn portable_quoted_parser_keeps_cr_data_separate_from_crlf_record_endings() {
    for (input, expected) in [
        (b"\n".as_slice(), vec![b"".as_slice()]),
        (b"\r\n", vec![b"".as_slice()]),
        (b"a\r\n", vec![b"a".as_slice()]),
        (b"a\rb\n", vec![b"a\rb".as_slice()]),
        (b"a\r,b\n", vec![b"a\r".as_slice(), b"b"]),
        (b"\"q\",\r\n", vec![b"q".as_slice(), b""]),
        (b"\"q\",a\rb\n", vec![b"q".as_slice(), b"a\rb"]),
        (b"\"q\",a\r,b\n", vec![b"q".as_slice(), b"a\r", b"b"]),
        (b"\"q\",tail\r\n", vec![b"q".as_slice(), b"tail"]),
        (b"tail,\"q\"\n", vec![b"tail".as_slice(), b"q"]),
    ] {
        let mut output = RecordStorage::new();
        assert_eq!(
            try_parse_quoted_record_portable::<b',', true>(input, &mut output, input.len(), input.len(), expected.len(),),
            Some((input.len(), true)),
            "input={input:?}"
        );
        assert_eq!(output.iter().collect::<Vec<_>>(), expected);
        let mut output = RecordStorage::new();
        assert_eq!(
            try_parse_record::<b',', true>(input, &mut output, input.len(), input.len(), expected.len()),
            Some(input.len())
        );
        assert_eq!(output.iter().collect::<Vec<_>>(), expected);
    }
}

#[test]
fn portable_quoted_parser_enforces_limits_on_a_later_unquoted_field_and_escaped_pair() {
    for (input, raw_field_length) in [(b"\"q\",plain\n".as_slice(), 5), (b"\"\"\"\"\n".as_slice(), 2)] {
        for limit in [raw_field_length - 1, raw_field_length, raw_field_length + 1] {
            let mut output = RecordStorage::new();
            assert_eq!(
                try_parse_quoted_record_portable::<b',', true>(input, &mut output, input.len(), limit, 2,),
                (limit >= raw_field_length).then_some((input.len(), true)),
                "input={input:?}, limit={limit}",
            );
        }
    }
}

#[test]
fn portable_quoted_parser_applies_the_same_growth_budget_to_unquoted_fields() {
    for payload in [1, 21, 124, 125, 126, 127, 128, 192, 193] {
        let mut input = vec![b'a'; payload];
        input.push(b'\n');
        let mut output = RecordStorage::new();
        assert_eq!(
            try_parse_quoted_record_portable::<b',', true>(&input, &mut output, input.len(), payload, 1,),
            Some((input.len(), true)),
        );
        assert_eq!(output.get(0), Some(&input[..payload]));
        // Bound byte growth to linear amortized overhead without freezing exact
        // allocator/reservation constants.
        let max_bytes = if payload <= 128 { 128 } else { (payload * 2).max(256) };
        assert!(
            output.byte_capacity() >= payload && output.byte_capacity() <= max_bytes,
            "payload={payload}, byte_capacity={}",
            output.byte_capacity()
        );
    }
    for count in [1, 8, 9, 24, 25, 49] {
        let mut input = b"x,".repeat(count);
        *input.last_mut().unwrap() = b'\n';
        let mut output = RecordStorage::new();
        assert_eq!(
            try_parse_quoted_record_portable::<b',', true>(&input, &mut output, input.len(), 1, count,),
            Some((input.len(), true)),
        );
        assert_eq!(output.len(), count);
        let max_fields = count.max(8) * 3;
        assert!(
            output.field_capacity() >= count && output.field_capacity() <= max_fields,
            "count={count}, field_capacity={}",
            output.field_capacity()
        );
        assert!(output.iter().all(|field| field == b"x"));
    }
}

#[test]
fn quoted_kernels_enforce_the_field_limit_before_appending_a_final_quoted_field() {
    let input = b"\"x\"\n";
    for existing in 0..=1 {
        for additional in 0..=2 {
            for prefix in [false, true] {
                let mut output = RecordStorage::new();
                if existing != 0 {
                    output.append_empty_fields(existing);
                }
                let result = if prefix {
                    try_parse_quoted_prefix::<b',', true>(input, &mut output, input.len(), 1, existing + additional)
                } else {
                    try_parse_quoted_record_portable::<b',', true>(input, &mut output, input.len(), 1, existing + additional)
                };
                assert_eq!(result, (additional > 0).then_some((input.len(), true)));
                if additional > 0 {
                    assert_eq!(output.len(), existing + 1);
                    assert_eq!(output.get(existing), Some(b"x".as_slice()));
                }
            }
        }
    }
}

#[test]
fn quoted_parser_reservations_bound_small_records_and_large_single_field_growth() {
    for payload in [0, 1, 5, 7, 21, 124, 125, 126, 127, 128, 192, 193] {
        let mut input = vec![b'"'];
        input.extend(repeat_n(b'a', payload));
        input.extend_from_slice(b"\"\n");
        for prefix in [false, true] {
            let mut output = RecordStorage::new();
            let result = if prefix {
                try_parse_quoted_prefix::<b',', true>(&input, &mut output, input.len(), payload, 1)
            } else {
                try_parse_quoted_record_portable::<b',', true>(&input, &mut output, input.len(), payload, 1)
            };
            assert_eq!(result, Some((input.len(), true)));
            assert_eq!(output.get(0), Some(&input[1..=payload]));
            let max_bytes = if payload < 128 && !prefix { 128 } else { (payload + 64).max(256) };
            assert!(
                output.byte_capacity() >= payload && output.byte_capacity() <= max_bytes,
                "payload={payload}, prefix={prefix}, byte_capacity={}",
                output.byte_capacity()
            );
        }
    }
}

#[test]
fn quoted_kernels_reuse_an_exact_byte_reservation_without_speculative_growth() {
    for prefix in [false, true] {
        let mut output = RecordStorage::with_capacity(1, 2);
        let input = b"\"x\"\n";
        let result = if prefix {
            try_parse_quoted_prefix::<b',', true>(input, &mut output, input.len(), 1, 1)
        } else {
            try_parse_quoted_record_portable::<b',', true>(input, &mut output, input.len(), 1, 1)
        };
        assert_eq!(result, Some((input.len(), true)));
        assert_eq!(output.get(0), Some(b"x".as_slice()));
        assert_eq!(output.byte_capacity(), 2);
        assert_eq!(output.field_capacity(), 1);
    }
    let mut output = RecordStorage::with_capacity(1, 1);
    assert_eq!(
        try_parse_quoted_record_portable::<b',', true>(b"x\n", &mut output, 2, 1, 1),
        Some((2, true)),
    );
    assert_eq!(output.get(0), Some(b"x".as_slice()));
    assert_eq!(output.byte_capacity(), 1);
    assert_eq!(output.field_capacity(), 1);
}

#[test]
fn quoted_field_batches_grow_offsets_amortized_and_zero_byte_windows_allocate_nothing() {
    for count in [1, 8, 9, 24, 25, 49] {
        let mut input = b"\"a\",".repeat(count);
        *input.last_mut().unwrap() = b'\n';
        for prefix in [false, true] {
            let mut output = RecordStorage::new();
            let result = if prefix {
                try_parse_quoted_prefix::<b',', true>(&input, &mut output, input.len(), 1, count)
            } else {
                try_parse_quoted_record_portable::<b',', true>(&input, &mut output, input.len(), 1, count)
            };
            assert_eq!(result, Some((input.len(), true)));
            assert_eq!(output.len(), count);
            assert!(output.iter().all(|field| field == b"a"));
            let max_fields = count.max(8) * 3;
            assert!(
                output.field_capacity() >= count && output.field_capacity() <= max_fields,
                "count={count}, prefix={prefix}, field_capacity={}",
                output.field_capacity()
            );
        }
    }
    for input in [b"".as_slice(), b"\"x\"\n"] {
        let mut output = RecordStorage::new();
        assert_eq!(try_parse_quoted_record_portable::<b',', true>(input, &mut output, 0, 1, 1), None,);
        assert_eq!(output.byte_capacity(), 0);
        assert_eq!(output.field_capacity(), 0);
    }
}

fn certified_cache(input: &[u8], byte: u8) -> PlainMaskCache {
    PlainMaskCache {
        input_ptr: input.as_ptr() as usize,
        input_len: input.len(),
        buf_start: 7,
        buf_len: input.len() - 7,
        delimiter: b',',
        extra_cert_start: if byte == 0 { usize::MAX } else { 7 },
        no_empty_cert_start: if byte == 0 { 7 } else { usize::MAX },
        extra_byte: if byte == b'\r' { 0 } else { byte },
        strict_crlf: byte == b'\r',
        no_empty_fields: byte == 0,
        delims: [MaybeUninit::new(0); 5],
        quotes: [MaybeUninit::new(0); 5],
        newlines: [MaybeUninit::new(0); 5],
        ..PlainMaskCache::with_certification(if byte == 0 {
            PlainMaskCertification::NoEmptyFields
        } else {
            PlainMaskCertification::AbsentByte(byte)
        })
    }
}

#[test]
fn certificate_range_checks_do_not_depend_on_the_simd_backend() {
    let input = [b'a'; 128];
    let cache = certified_cache(&input, b'|');
    let nonempty = certified_cache(&input, 0);
    for (start, end, expected) in [(7, 128, true), (8, 127, true), (7, 7, true), (6, 128, false), (7, 129, false)] {
        assert_eq!(cache.certified_extra_byte_end(b'|', start, end), expected, "{start}..{end}");
        assert_eq!(nonempty.certified_no_empty_fields_end(start, end), expected, "{start}..{end}");
    }
    assert!(!cache.certified_extra_byte_end(b'!', 7, 128));
    let mut allows_empty = nonempty;
    allows_empty.no_empty_fields = false;
    assert!(!allows_empty.certified_no_empty_fields_end(7, 128));
}

#[test]
fn certificate_input_identity_and_length_are_independent_requirements() {
    let input = [b'a'; 128];
    let other = input.to_vec();
    let cache = certified_cache(&input, b'|');
    for (bytes, start, end, byte, expected) in [
        (input.as_slice(), 7, 128, b'|', true),
        (input.as_slice(), 8, 127, b'|', true),
        (other.as_slice(), 7, 128, b'|', false),
        (&input[..127], 7, 128, b'|', false),
        (input.as_slice(), 6, 128, b'|', false),
        (input.as_slice(), 7, 129, b'|', false),
        (input.as_slice(), 7, 128, b'!', false),
    ] {
        assert_eq!(
            cache.certified_no_byte(bytes, start, end, byte),
            expected,
            "{start}..{end}, byte={byte}, len={}",
            bytes.len()
        );
    }
    let mut invalidated = cache;
    invalidated.invalidate();
    for (start, end) in [(0, 0), (usize::MAX, 0), (usize::MAX, usize::MAX)] {
        assert!(!invalidated.certified_no_byte(&input, start, end, 0));
    }
}

#[test]
fn strict_crlf_certificates_require_both_ending_bytes_and_the_original_input() {
    let input = [b'a'; 128];
    let other = input.to_vec();
    let cache = certified_cache(&input, b'\r');
    for (start, end, expected) in [
        (7, 128, true),
        (8, 127, true),
        (7, 9, true),
        (7, 10, true),
        (7, 7, false),
        (7, 8, false),
        (6, 128, false),
        (7, 129, false),
    ] {
        assert_eq!(cache.certified_strict_crlf(&input, start, end), expected, "{start}..{end}");
        assert_eq!(cache.certified_strict_crlf_end(start, end), expected, "{start}..{end}");
    }
    assert!(!cache.certified_strict_crlf(&other, 7, 128));
    assert!(!cache.certified_strict_crlf(&input[..127], 7, 128));
    // Strict-CRLF certification must not be mistaken for "zero CR bytes".
    assert!(!cache.certified_no_byte(&input, 7, 128, b'\r'));
    assert!(!cache.certified_extra_byte_end(b'\r', 7, 128));
    assert!(!cache.certified_no_byte(&input, 7, 128, 0));
    assert!(!cache.certified_extra_byte_end(0, 7, 128));
    let wrong_byte = certified_cache(&input, b'|');
    assert!(!wrong_byte.certified_strict_crlf(&input, 7, 128));
    assert!(!wrong_byte.certified_strict_crlf_end(7, 128));
}

#[test]
fn quoted_prefix_limits_count_existing_fields_and_raw_escape_bytes_at_exact_boundaries() {
    let input = b"\"a\"\"b\"\r\n";
    for record_limit in [input.len() - 1, input.len()] {
        for field_limit in [3, 4] {
            for fields_limit in [1, 2] {
                let mut output = RecordStorage::new();
                output.append_field(b"old");
                let success = record_limit == input.len() && field_limit == 4 && fields_limit == 2;
                assert_eq!(
                    try_parse_quoted_prefix::<b',', true>(input, &mut output, record_limit, field_limit, fields_limit),
                    success.then_some((input.len(), true)),
                    "record={record_limit} field={field_limit} fields={fields_limit}"
                );
                assert_eq!(output.get(0), Some(b"old".as_slice()));
                if success {
                    assert_eq!(output.get(1), Some(b"a\"b".as_slice()));
                }
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn plain_borrowed_kernel_rolls_back_earlier_separators_when_a_later_block_contains_a_quote() {
    if !std::is_x86_feature_detected!("avx2") || !std::is_x86_feature_detected!("bmi1") {
        return;
    }
    let mut input = b"old".to_vec();
    input.extend_from_slice(&b"a,b,c,d,".repeat(32));
    input.extend_from_slice(b"\"quoted\",tail\n");
    let mut storage = SpanStorage::with_capacity(1);
    assert!(storage.begin(&input, input.len()));
    assert!(storage.try_push_input_bounded(0..3, false, 1, 3));
    assert_eq!(
        try_parse_default_borrowed_plain::<b','>(&input, 3, &mut storage),
        Err(PlainDecline::Quote)
    );
    assert_eq!(storage.len(), 1);
    assert_eq!(storage.get(&input, 0), Some(b"old".as_slice()));
}

#[test]
fn default_owned_wrapper_forwards_unbounded_and_exact_limits_without_adjustment() {
    let input = b"\"a\"\"b\",tail\n";
    for field_limit in [3, 4, usize::MAX] {
        for max_fields in [1, 2, usize::MAX] {
            let mut output = RecordStorage::new();
            let success = field_limit >= 4 && max_fields >= 2;
            assert_eq!(
                try_parse_default_quoted_record::<true>(input, &mut output, usize::MAX, field_limit, max_fields),
                success.then_some((input.len(), true)),
                "field_limit={field_limit} max_fields={max_fields}"
            );
            if success {
                assert_eq!(output.iter().collect::<Vec<_>>(), [b"a\"b".as_slice(), b"tail"]);
            }
        }
    }
    let mut output = RecordStorage::new();
    assert_eq!(
        try_parse_default_quoted_record::<false>(input, &mut output, input.len(), 0, 2),
        Some((input.len(), true))
    );
}

#[test]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn short_parser_copies_preserve_guards() {
    let source: Vec<_> = (0_u8..=127).map(|byte| byte.wrapping_mul(37)).collect();
    for len in 0..=96 {
        let mut output = [0xa5; 128];
        // SAFETY: disjoint allocations provide `len` readable/writable bytes.
        unsafe { crate::bytes::copy_short_nonoverlapping_scalar(source.as_ptr(), output.as_mut_ptr().add(7), len) };
        assert_eq!(&output[..7], &[0xa5; 7]);
        assert_eq!(&output[7..7 + len], &source[..len]);
        assert!(output[7 + len..].iter().all(|&byte| byte == 0xa5), "len={len}");
    }
}

#[test]
fn raw_byte_limits_are_transactional() {
    for checked in [false, true] {
        for remaining in 0..=5 {
            for added in 0..=6 {
                let mut budget = remaining;
                let accepted = consume_field_raw_bytes(&mut budget, added, checked).is_continue();
                assert_eq!(accepted, !checked || added <= remaining);
                assert_eq!(budget, if checked && accepted { remaining - added } else { remaining });
            }
        }
    }
}

#[test]
fn record_kernels_reject_oversized_extra_field_without_growing_byte_capacity() {
    for quoted in [false, true] {
        let mut input = b"\"a\",".to_vec();
        if quoted {
            input.push(b'"');
        }
        input.extend(repeat_n(b'x', 8_192));
        if quoted {
            input.push(b'"');
        }
        input.push(b'\n');

        let mut output = RecordStorage::with_capacity(4, 32);
        let initial_cap = output.byte_capacity();
        assert!(try_parse_record::<b',', false>(&input, &mut output, 16_384, 16_384, 1).is_none());
        assert_eq!(output.byte_capacity(), initial_cap);
        assert_eq!(output.bytes_len(), 1);
        assert_eq!(output.len(), 1);

        let mut quoted_out = RecordStorage::with_capacity(4, 128);
        let quoted_cap = quoted_out.byte_capacity();
        assert!(try_parse_quoted_record::<b',', false>(&input, &mut quoted_out, 16_384, 16_384, 1).is_none());
        assert_eq!(quoted_out.byte_capacity(), quoted_cap);

        if quoted {
            let mut prefix_out = RecordStorage::with_capacity(4, 32);
            let prefix_cap = prefix_out.byte_capacity();
            assert!(try_parse_quoted_prefix::<b',', false>(&input, &mut prefix_out, 16_384, 16_384, 1).is_none());
            assert_eq!(prefix_out.byte_capacity(), prefix_cap);
            assert_eq!(prefix_out.bytes_len(), 1);

            let mut portable_out = RecordStorage::with_capacity(4, 32);
            let portable_cap = portable_out.byte_capacity();
            assert!(try_parse_quoted_record_portable::<b',', false>(&input, &mut portable_out, 16_384, 16_384, 1).is_none());
            assert_eq!(portable_out.byte_capacity(), portable_cap);
            assert_eq!(portable_out.bytes_len(), 1);
        }
    }

    // Exercise a plain-only 64-byte block reaching `max_fields` before an oversized trailing field.
    let mut plain_input = vec![b','; 64];
    plain_input.extend(repeat_n(b'x', 8_192));
    plain_input.push(b'\n');
    let mut plain_out = RecordStorage::with_capacity(64, 128);
    let plain_cap = plain_out.byte_capacity();
    assert!(try_parse_quoted_record::<b',', false>(&plain_input, &mut plain_out, 16_384, 16_384, 64).is_none());
    assert_eq!(plain_out.byte_capacity(), plain_cap);

    let mut plain_portable_out = RecordStorage::with_capacity(64, 128);
    let plain_portable_cap = plain_portable_out.byte_capacity();
    let plain_portable_ends_cap = plain_portable_out.field_capacity();
    assert!(try_parse_quoted_record_portable::<b',', false>(&plain_input, &mut plain_portable_out, 16_384, 16_384, 64).is_none());
    assert_eq!(plain_portable_out.byte_capacity(), plain_portable_cap);
    assert_eq!(plain_portable_out.field_capacity(), plain_portable_ends_cap);
}

fn check_prefix<const DELIMITER: u8>() {
    for len in [0, 1, 2, 3, 4, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65] {
        for escaped in [false, true] {
            let mut input = vec![b'"'];
            input.extend(repeat_n(b'a', len));
            let mut expected = vec![b'a'; len];
            if escaped {
                input.extend_from_slice(b"\"\"tail");
                expected.extend_from_slice(b"\"tail");
            }
            input.push(b'"');
            let raw_len = input.len();
            for ending in [b"\n".as_slice(), b"\r\n", &[DELIMITER, b'x', b'\n']] {
                let mut record = input.clone();
                record.extend_from_slice(ending);
                let mut output = RecordStorage::new();
                output.append_field(b"retained");
                let consumed = if ending[0] == DELIMITER {
                    (raw_len + 1, false)
                } else {
                    (record.len(), true)
                };
                assert_eq!(
                    try_parse_quoted_prefix::<DELIMITER, true>(&record, &mut output, record.len(), raw_len, 2,),
                    Some(consumed),
                    "len={len} escaped={escaped} ending={ending:?}"
                );
                assert_eq!(output.iter().collect::<Vec<_>>(), [b"retained".as_slice(), &expected]);
                output.clear();
                assert_eq!(
                    try_parse_quoted_prefix::<DELIMITER, false>(&record, &mut output, record.len(), 0, 1),
                    Some(consumed)
                );
                assert_eq!(output.get(0), Some(expected.as_slice()));
            }
        }
    }
}

#[test]
fn quoted_prefix_acceptance_is_distinct_from_the_general_parser_fallback() {
    check_prefix::<b','>();
    check_prefix::<b';'>();
    for input in [
        b"".as_slice(),
        b"\"no closing",
        b"\"closed\"",
        b"\"x\"\r",
        b"\"x\"\rz",
        b"\"x\"junk\n",
    ] {
        let mut output = RecordStorage::new();
        assert_eq!(
            try_parse_quoted_prefix::<b',', true>(input, &mut output, input.len(), 100, 4),
            None,
            "{input:?}"
        );
    }
    let mut output = RecordStorage::new();
    output.append_field(b"retained");
    assert_eq!(
        try_parse_quoted_prefix::<b',', true>(b"plain\n", &mut output, 100, 100, 4),
        Some((0, false))
    );
    assert_eq!(output.iter().collect::<Vec<_>>(), [b"retained"]);
}

#[test]
fn bounded_borrowed_parser_resolves_nonzero_record_offsets_and_strict_crlf() {
    for prefix in [1, 3, 31, 32, 63, 64] {
        for (record, expected, terminated) in [
            (b"\"a\",bc\r\n".as_slice(), [b"a".as_slice(), b"bc"], true),
            (b"\"a\"\"b\",tail", [b"a\"b".as_slice(), b"tail"], false),
            (b"abc,", [b"abc".as_slice(), b""], false),
        ] {
            let mut input = vec![b'p'; prefix];
            input.extend_from_slice(record);
            let mut storage = SpanStorage::with_capacity(2);
            assert!(storage.begin(&input, Span::MAX_OFFSET));
            assert_eq!(
                try_parse_default_borrowed_record_bounded(&input, prefix, &mut storage),
                BorrowedQuoted::Parsed {
                    consumed: record.len(),
                    terminated
                }
            );
            assert_eq!(storage.resolved(&input).fields().collect::<Vec<_>>(), expected);
        }
        for record in [b"\"a\"\rx".as_slice(), b"\"a\"\r", b"\"a\"oops\n"] {
            let mut input = vec![b'p'; prefix];
            input.extend_from_slice(record);
            let mut storage = SpanStorage::with_capacity(2);
            assert!(storage.begin(&input, Span::MAX_OFFSET));
            assert_eq!(
                try_parse_default_borrowed_record_bounded(&input, prefix, &mut storage),
                BorrowedQuoted::Unsupported
            );
            assert_eq!(storage.len(), 0);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn cached_certifications_require_the_original_input_and_exact_certified_window() {
    if !avx2_available() {
        return;
    }
    for start in [1, 5, 64] {
        let input = vec![b'x'; start + 300];
        let clone = input.clone();
        let mut cache = PlainMaskCache::with_certification(PlainMaskCertification::AbsentByte(b'\\'));
        let mut empty_cache = PlainMaskCache::with_certification(PlainMaskCertification::NoEmptyFields);
        assert!(!cache.certified_no_byte(&input, start, start + 256, b'\\'));
        // SAFETY: AVX2 was detected and 300 readable bytes follow `start`.
        unsafe {
            cache.fill_256::<b',', false>(&input, start);
            empty_cache.fill_256::<b',', false>(&input, start);
        }
        assert!(cache.certified_no_byte(&input, start, start + 256, b'\\'));
        assert!(cache.certified_extra_byte_end(b'\\', start, start + 256));
        assert!(empty_cache.certified_no_empty_fields_end(start, start + 256));
        for (from, to) in [(start - 1, start + 256), (start, start + 257)] {
            assert!(!cache.certified_no_byte(&input, from, to, b'\\'));
            assert!(!cache.certified_extra_byte_end(b'\\', from, to));
            assert!(!empty_cache.certified_no_empty_fields_end(from, to));
        }
        assert!(!cache.certified_no_byte(&clone, start, start + 256, b'\\'));
        assert!(!cache.certified_no_byte(&input[..input.len() - 1], start, start + 256, b'\\'));
        assert!(!cache.certified_no_byte(&input, start, start + 256, b'!'));
        assert!(!cache.certified_extra_byte_end(b'!', start, start + 256));
        assert!(!cache.certified_strict_crlf(&input, start, start + 256));
        cache.invalidate();
        empty_cache.invalidate();
        assert!(!cache.certified_no_byte(&input, start, start + 256, b'\\'));
        assert!(!cache.certified_extra_byte_end(b'\\', start, start + 256));
        assert!(!empty_cache.certified_no_empty_fields_end(start, start + 256));
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn contiguous_cache_refills_extend_certificates_but_gaps_restart_them() {
    if !avx2_available() {
        return;
    }
    let input = vec![b'x'; 704];
    let mut cache = PlainMaskCache::with_certification(PlainMaskCertification::AbsentByte(b'\\'));
    let mut empty_cache = PlainMaskCache::with_certification(PlainMaskCertification::NoEmptyFields);
    for start in [0, 256, 512] {
        // SAFETY: AVX2 was detected. Full fills have 256 bytes and the tail has 192.
        unsafe {
            if start < 512 {
                cache.fill_256::<b',', false>(&input, start);
                empty_cache.fill_256::<b',', false>(&input, start);
            } else {
                cache.fill_tail::<b',', false>(&input, start);
                empty_cache.fill_tail::<b',', false>(&input, start);
            }
        }
        let end = (start + 256).min(input.len());
        assert!(cache.certified_no_byte(&input, 0, end, b'\\'));
        assert!(empty_cache.certified_no_empty_fields_end(0, end));
        assert!(!cache.certified_no_byte(&input, 0, end + 1, b'\\'));
        assert!(!empty_cache.certified_no_empty_fields_end(0, end + 1));
    }
    // SAFETY: AVX2 was detected and 128 readable bytes remain at this noncontiguous start.
    unsafe {
        cache.fill_tail::<b',', false>(&input, 576);
        empty_cache.fill_tail::<b',', false>(&input, 576);
    }
    assert!(cache.certified_no_byte(&input, 576, input.len(), b'\\'));
    assert!(empty_cache.certified_no_empty_fields_end(576, input.len()));
    assert!(!cache.certified_no_byte(&input, 0, input.len(), b'\\'));
    assert!(!empty_cache.certified_no_empty_fields_end(0, input.len()));
}

#[cfg(target_arch = "x86_64")]
#[test]
fn structural_fallback_declines_incomplete_windows_without_consuming_the_prefix() {
    if !avx2_available() {
        return;
    }
    for len in [0, 1, 31, 32, 33, 63, 64, 65] {
        let input = vec![b'x'; len];
        let mut output = RecordStorage::new();
        output.append_field(b"retained");
        assert_eq!(
            // SAFETY: AVX2 was detected. The backend checks both 32-byte input chunks before loading.
            unsafe { try_parse_default_quoted_record_structural_avx2::<b',', true, true, false>(&input, &mut output, 64) },
            None
        );
        assert_eq!(output.iter().collect::<Vec<_>>(), [b"retained".as_slice()]);
    }
}

#[test]
fn portable_plain_batches_check_field_limits_before_delimiters_and_record_endings() {
    for ending in [b"\n".as_slice(), b"\r\n"] {
        let record = [b"a,b,c".as_slice(), ending].concat();
        let input = [record.as_slice(), b"following,padding\n"].concat();
        for maximum in 1..=4 {
            let mut output = RecordStorage::new();
            output.append_field(b"retained");
            let result = try_parse_quoted_record_portable::<b',', false>(&input, &mut output, input.len(), 0, maximum);
            assert_eq!(result, (maximum == 4).then_some((record.len(), true)));
            assert_eq!(output.get(0), Some(b"retained".as_slice()));
            if result.is_some() {
                assert_eq!(output.iter().collect::<Vec<_>>(), [b"retained".as_slice(), b"a", b"b", b"c"]);
            }
        }
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn borrowed_simd_declines_malformed_and_exhausted_windows_without_losing_prior_spans() {
    #[cfg(target_arch = "x86_64")]
    if !avx2_available() || !popcnt_available() {
        return;
    }
    for record in [
        b"".as_slice(),
        b"\"unterminated",
        b"unfinished",
        b"\"closed\"junk\n",
        b"bad\"quote\n",
    ] {
        let input = [b"prior".as_slice(), record].concat();
        for counting in [false, true] {
            let mut storage = SpanStorage::with_capacity(0);
            assert!(storage.begin(&input, Span::MAX_OFFSET));
            assert!(storage.try_push_input_bounded(0..5, false, usize::MAX, usize::MAX));
            // SAFETY: native SIMD is available and begin accepted this input and its record offset.
            let result = unsafe {
                if counting {
                    try_parse_default_borrowed_quoted_simd::<b',', true>(&input, 5, &mut storage)
                } else {
                    try_parse_default_borrowed_quoted_simd::<b',', false>(&input, 5, &mut storage)
                }
            };
            assert_eq!(result, None, "{record:?}");
            assert_eq!(storage.resolved(&input).fields().collect::<Vec<_>>(), [b"prior".as_slice()]);
            let check_dispatch = |storage: &mut SpanStorage| {
                let result = try_parse_borrowed_quoted_window::<b',', true>(&input, 5, storage);
                assert_eq!(result, BorrowedQuotedOutcome::Declined, "{record:?}");
                assert_eq!(storage.resolved(&input).fields().collect::<Vec<_>>(), [b"prior".as_slice()]);
            };
            #[cfg(target_arch = "x86_64")]
            crate::test_support::without_x86_features(crate::search::X86_FEAT_PCLMULQDQ, || check_dispatch(&mut storage));
            #[cfg(target_arch = "aarch64")]
            check_dispatch(&mut storage);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn cached_owned_scans_count_partial_cache_chunks_against_the_record_budget() {
    if !default_plain_packed_available() || !bmi1_available() || !popcnt_available() || MAX_BATCHED_RECORD < 256 {
        return;
    }
    for prefix in [1, 4, 31, 63] {
        for length in [
            0,
            1,
            31,
            32,
            63,
            64,
            65,
            MAX_BATCHED_RECORD - 1,
            MAX_BATCHED_RECORD,
            MAX_BATCHED_RECORD + 1,
        ] {
            for ending in [b"\n".as_slice(), b"\r\n"] {
                let field = vec![b'x'; length];
                let input = [&vec![b'p'; prefix], field.as_slice(), ending, &[b'x'; 300]].concat();
                let mut cache = PlainMaskCache::new();
                // SAFETY: AVX2 was detected and the input includes at least 300 padding bytes.
                unsafe { cache.fill_256::<b',', true>(&input, 0) };
                let mut output = RecordStorage::new();
                output.append_field(b"retained");
                let (bytes, ends) = output.parts_mut();
                // SAFETY: all required CPU features were detected and the cache describes this exact input.
                let result = unsafe { try_parse_default_plain_packed_cached_x86::<b',', true>(&input, prefix, bytes, ends, &mut cache) };
                let consumed = field.len() + ending.len();
                assert_eq!(result.map(|(bytes, _)| bytes), (consumed <= MAX_BATCHED_RECORD).then_some(consumed));
                if result.is_some() {
                    assert_eq!(output.iter().collect::<Vec<_>>(), [b"retained".as_slice(), field.as_slice()]);
                } else {
                    assert!(output.is_empty());
                }
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn quote_run_budget_declines_restore_borrowed_and_owned_prefixes() {
    if owned_quoted_clmul_token().is_none() {
        return;
    }
    for head_length in [0, 63, 64, 65] {
        let mut input = b"prior".to_vec();
        input.extend(repeat_n(b'h', head_length));
        if head_length != 0 {
            input.push(b',');
        }
        input.push(b'"');
        input.extend(repeat_n(b'x', MAX_BATCHED_RECORD + 256));
        input.extend_from_slice(b"\"\n");
        let mut borrowed = SpanStorage::with_capacity(0);
        assert!(borrowed.begin(&input, Span::MAX_OFFSET));
        assert!(borrowed.try_push_input_bounded(0..5, false, usize::MAX, usize::MAX));
        assert_eq!(
            try_parse_borrowed_quoted_window::<b',', true>(&input, 5, &mut borrowed),
            BorrowedQuotedOutcome::Declined
        );
        assert_eq!(borrowed.resolved(&input).fields().collect::<Vec<_>>(), [b"prior".as_slice()]);
        let mut owned = RecordStorage::new();
        owned.append_field(b"retained");
        assert_eq!(try_parse_default_owned_quoted::<b',', true, true>(&input, 5, &mut owned), None);
        assert_eq!(owned.iter().collect::<Vec<_>>(), [b"retained".as_slice()]);
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn strict_crlf_certification_checks_bounds_identity_and_minimum_ending_length() {
    if !avx2_available() {
        return;
    }

    for start in [1, 5, 64] {
        let mut input = vec![b'x'; start + 300];
        input[start + 254] = b'\r';
        input[start + 255] = b'\n';
        let clone = input.clone();
        let mut cache = PlainMaskCache::with_certification(PlainMaskCertification::StrictCrLf);
        // SAFETY: AVX2 was detected and 300 readable bytes follow `start`.
        unsafe { cache.fill_256::<b',', false>(&input, start) };
        for from in [start, start + 254] {
            assert!(cache.certified_strict_crlf(&input, from, start + 256));
            assert!(cache.certified_strict_crlf_end(from, start + 256));
        }
        for (from, to) in [
            (start - 1, start + 256),
            (start, start + 257),
            (start + 255, start + 256),
            (start + 256, start + 256),
        ] {
            assert!(!cache.certified_strict_crlf(&input, from, to));
            assert!(!cache.certified_strict_crlf_end(from, to));
        }
        assert!(!cache.certified_strict_crlf(&clone, start, start + 256));
        assert!(!cache.certified_strict_crlf(&input[..input.len() - 1], start, start + 256));
        cache.invalidate();
        assert!(!cache.certified_strict_crlf(&input, start, start + 256));
        assert!(!cache.certified_strict_crlf_end(start, start + 256));
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn plain_mask_cache_never_certifies_invalid_utf8_after_in_place_mutation() {
    // Covers short (1..=8), medium (9..=16), and long (>16) fields in both the
    // +8-slack and exact-fit `cache.window` fast paths.
    let templates: &[&[u8]] = &[
        b"a,bb,cccc,12345678,123456789012,abcdefghijklmnopqrs\n",
        b"x\n",
        b"ab,cde\n",
        b"12345678901234567890\n",
    ];
    for template in templates {
        let mut buf = Vec::with_capacity(320);
        let first_record = b"first,row\n";
        buf.extend_from_slice(first_record);
        let second_start = buf.len();
        buf.extend_from_slice(template);
        buf.resize(320, b'z');
        let last = buf.len() - 1;
        buf[last] = b'\n';

        for exact_fit in [false, true] {
            for mutate_offset in 0..(template.len() - 1) {
                if template[mutate_offset] == b',' {
                    continue;
                }
                buf[second_start..second_start + template.len()].copy_from_slice(template);

                let mut cache = PlainMaskCache::new();
                let mut warmup = RecordStorage::new();
                let _ = try_parse_default_plain_packed_cached::<b',', true>(&buf, 0, &mut warmup, &mut cache);

                // Mutate the cached buffer in place at the exact same address and length.
                buf[second_start + mutate_offset] = 0xFF;

                let mut storage = if exact_fit {
                    let field_bytes = template.iter().filter(|&&b| b != b',' && b != b'\n').count();
                    let field_count = crate::search::count1(b',', template) + 1;
                    RecordStorage::with_capacity(field_count, field_bytes)
                } else {
                    RecordStorage::with_capacity(16, 128)
                };
                if try_parse_default_plain_packed_cached::<b',', true>(&buf, second_start, &mut storage, &mut cache).is_some() {
                    assert!(
                        !storage.is_ascii_certified(),
                        "stale cache certified non-ASCII byte at offset {mutate_offset} (exact_fit={exact_fit})"
                    );
                    let _ = Utf8RecordStorage::try_from_storage(storage).unwrap_err();
                }
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn plain_mask_cache_tail_path_never_certifies_invalid_utf8_after_in_place_mutation() {
    // Second record is >64 bytes so it misses `cache.window` and drains `cache.cached_tail`,
    // both finishing inside the cached 256B span and spanning across the 256B refill edge.
    for (prefix_len, second_len) in [(10_usize, 80_usize), (200_usize, 90_usize)] {
        let mut buf = vec![b'a'; 512];
        buf[prefix_len - 1] = b'\n';
        let second_start = prefix_len;
        buf[second_start + second_len - 1] = b'\n';

        let mut cache = PlainMaskCache::new();
        let mut warmup = RecordStorage::new();
        let _ = try_parse_default_plain_packed_cached::<b',', true>(&buf, 0, &mut warmup, &mut cache);

        // Mutate a byte inside the cached tail portion of the second record.
        buf[second_start + 5] = 0xFF;

        let mut storage = RecordStorage::with_capacity(8, 256);
        if try_parse_default_plain_packed_cached::<b',', true>(&buf, second_start, &mut storage, &mut cache).is_some() {
            assert!(
                !storage.is_ascii_certified(),
                "stale tail cache certified non-ASCII byte (prefix_len={prefix_len}, second_len={second_len})"
            );
            let _ = Utf8RecordStorage::try_from_storage(storage).unwrap_err();
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn plain_mask_cache_handles_in_place_cr_mutation_at_cached_delimiter_without_ub() {
    // Case 1: `cache.window` hit where a cached delimiter immediately precedes `\n`
    // and is mutated in place to `\r`.
    for exact_fit in [false, true] {
        let mut buf = vec![b'a'; 320];
        buf[5] = b'\n';
        // Second record at offset 6: `,\n` (delimiter at rel - 1 = 0, newline at rel = 1).
        buf[6] = b',';
        buf[7] = b'\n';
        let mut cache = PlainMaskCache::new();
        let mut warmup = RecordStorage::new();
        let _ = try_parse_default_plain_packed_cached::<b',', true>(&buf, 0, &mut warmup, &mut cache);

        buf[6] = b'\r';

        let mut storage = if exact_fit {
            RecordStorage::with_capacity(2, 0)
        } else {
            RecordStorage::with_capacity(8, 64)
        };
        if try_parse_default_plain_packed_cached::<b',', true>(&buf, 6, &mut storage, &mut cache).is_some() {
            assert!(storage.iter().next().is_some());
        }
    }

    // Case 2: `cached_tail` / chunk boundary where byte `record_start + 63` was a
    // cached delimiter and byte `record_start + 64` is `\n`, then byte 63 is mutated to `\r`.
    let mut buf = vec![b'a'; 320];
    buf[7] = b'\n';
    let second_start = 8;
    buf[second_start + 63] = b',';
    buf[second_start + 64] = b'\n';
    let mut cache = PlainMaskCache::new();
    let mut warmup = RecordStorage::new();
    let _ = try_parse_default_plain_packed_cached::<b',', true>(&buf, 0, &mut warmup, &mut cache);

    buf[second_start + 63] = b'\r';

    let mut storage = RecordStorage::with_capacity(8, 128);
    if try_parse_default_plain_packed_cached::<b',', true>(&buf, second_start, &mut storage, &mut cache).is_some() {
        assert!(storage.iter().next().is_some());
    }
}

fn check_owned_record<const DELIMITER: u8, const CHECK: bool>(input: &[u8], expected: &[&[u8]]) {
    let mut output = RecordStorage::new();
    output.append_field(b"retained");
    let mut full = input.to_vec();
    full.extend_from_slice(b"next record\n");
    assert_eq!(
        try_parse_quoted_record::<DELIMITER, CHECK>(&full, &mut output, input.len(), input.len(), expected.len() + 1),
        Some((input.len(), true)),
        "{input:?}"
    );
    assert_eq!(output.get(0), Some(b"retained".as_slice()));
    assert_eq!(output.iter().skip(1).collect::<Vec<_>>(), expected);
    output.truncate(1);
    assert_eq!(
        try_parse_record::<DELIMITER, CHECK>(&full, &mut output, input.len(), input.len(), expected.len() + 1),
        Some(input.len()),
        "{input:?}"
    );
    assert_eq!(output.get(0), Some(b"retained".as_slice()));
    assert_eq!(output.iter().skip(1).collect::<Vec<_>>(), expected);
}

#[test]
fn owned_quoted_records_copy_short_segments_escape_runs_and_plain_fields() {
    for len in [0, 1, 2, 3, 4, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 129] {
        let payload: Vec<_> = (0..len).map(|i| b'a' + (i % 26)).collect();
        let mut escaped = payload.clone();
        escaped.extend_from_slice(b"\"\nend");
        for delimiter in *b",;" {
            for ending in [b"\n".as_slice(), b"\r\n"] {
                let mut input = vec![b'"'];
                input.extend_from_slice(&payload);
                input.extend_from_slice(b"\"\"\nend\"");
                input.push(delimiter);
                input.extend_from_slice(&payload);
                input.push(delimiter);
                input.push(delimiter);
                input.extend_from_slice(b"\"\"");
                input.extend_from_slice(ending);
                let expected = [escaped.as_slice(), payload.as_slice(), b"", b""];
                if delimiter == b',' {
                    check_owned_record::<b',', true>(&input, &expected);
                    check_owned_record::<b',', false>(&input, &expected);
                } else {
                    check_owned_record::<b';', true>(&input, &expected);
                    check_owned_record::<b';', false>(&input, &expected);
                }
            }
        }
    }
}

#[test]
fn owned_quoted_record_limits_count_raw_escaped_bytes_and_existing_fields() {
    let input = b"\"a\"\"b\",tail\r\n";
    for record_limit in [input.len() - 1, input.len()] {
        for field_limit in [3, 4] {
            for fields_limit in [2, 3] {
                let mut output = RecordStorage::new();
                output.append_field(b"kept");
                let expected = record_limit == input.len() && field_limit == 4 && fields_limit == 3;
                let result = try_parse_quoted_record::<b',', true>(input, &mut output, record_limit, field_limit, fields_limit);
                assert_eq!(result, expected.then_some((input.len(), true)));
                assert_eq!(output.get(0), Some(b"kept".as_slice()));
                if expected {
                    assert_eq!(output.iter().collect::<Vec<_>>(), [b"kept".as_slice(), b"a\"b", b"tail"]);
                }
            }
        }
    }
    let mut output = RecordStorage::new();
    assert_eq!(
        try_parse_quoted_record::<b',', false>(input, &mut output, input.len(), 0, 2),
        Some((input.len(), true))
    );
    assert_eq!(output.iter().collect::<Vec<_>>(), [b"a\"b".as_slice(), b"tail"]);
}

#[test]
fn owned_record_kernels_decline_malformed_quoting_and_missing_terminators() {
    for input in [
        b"".as_slice(),
        b"\"unterminated\n",
        b"\"closed\"",
        b"\"x\"junk\n",
        b"\"x\"\r",
        b"\"x\"\rx",
        b"ab\"cd\n",
        b"\"x\",unterminated",
        b"\"x\",",
    ] {
        let mut output = RecordStorage::new();
        assert_eq!(
            try_parse_quoted_record::<b',', true>(input, &mut output, input.len(), 100, 10),
            None,
            "{input:?}"
        );
        output.clear();
        assert_eq!(
            try_parse_record::<b',', true>(input, &mut output, input.len(), 100, 10),
            None,
            "{input:?}"
        );
    }
}

#[test]
fn cache_debug_and_invalidation_preserve_configuration_but_erase_all_certifications() {
    let mut cache = PlainMaskCache::with_certification(PlainMaskCertification::AbsentByte(b'\\'));
    cache.buf_start = 19;
    cache.buf_len = 128;
    cache.delimiter = b';';
    cache.has_quotes = true;
    cache.extra_cert_start = 20;
    cache.no_empty_cert_start = 21;
    cache.extra_byte = b'\\';
    cache.no_empty_fields = true;
    let debug = alloc::format!("{cache:?}");
    assert!(debug.starts_with("PlainMaskCache {"), "unexpected Debug header: {debug}");
    assert!(debug.contains("buf_start: 19"), "missing buf_start: {debug}");
    assert!(debug.contains("buf_len: 128"), "missing buf_len: {debug}");
    assert!(debug.contains("delimiter: 59"), "missing delimiter: {debug}");
    assert!(debug.contains("has_quotes: true"), "missing has_quotes: {debug}");
    assert!(debug.ends_with(".. }"), "expected non-exhaustive marker: {debug}");
    cache.invalidate();
    assert_eq!(cache.buf_len, 0);
    assert_eq!(cache.extra_cert_start, usize::MAX);
    assert_eq!(cache.no_empty_cert_start, usize::MAX);
    assert_eq!(cache.extra_byte, 0);
    assert!(!cache.no_empty_fields);
    assert_eq!(cache.certification, PlainMaskCertification::AbsentByte(b'\\'));
    for (start, end) in [(0, 0), (19, 19), (20, 22)] {
        assert!(!cache.certified_extra_byte_end(b'\\', start, end));
        assert!(!cache.certified_no_empty_fields_end(start, end));
        assert!(!cache.certified_strict_crlf_end(start, end));
    }
}

#[test]
fn borrowed_record_field_limits_are_independent_and_declines_restore_scratch_and_spans() {
    for (input, field_lengths, expected) in [
        (b"\"a\"\"b\",tail\n".as_slice(), [6, 4], [b"a\"b".as_slice(), b"tail"]),
        (b"\"a\",tail\r\n", [3, 4], [b"a".as_slice(), b"tail"]),
        (b"abc,tail", [3, 4], [b"abc".as_slice(), b"tail"]),
        (b"abc,\n", [3, 0], [b"abc".as_slice(), b""]),
    ] {
        let longest = field_lengths.into_iter().max().expect("two fields");
        for field_limit in [longest - 1, longest] {
            for fields_limit in [1, 2] {
                let mut storage = SpanStorage::with_capacity(0);
                assert!(storage.begin(input, input.len()));
                storage.scratch_extend_from_slice(b"old");
                assert!(storage.try_push_scratch_bounded(0..3, true, 1, 3));
                let result = try_parse_default_borrowed_record(input, 0, &mut storage, input.len(), field_limit, fields_limit);
                let success = field_limit == longest && fields_limit == 2;
                if success {
                    assert_eq!(
                        result,
                        BorrowedQuoted::Parsed {
                            consumed: input.len(),
                            terminated: input.ends_with(b"\n"),
                        },
                        "{input:?}"
                    );
                    assert_eq!(
                        storage.resolved(input).fields().collect::<Vec<_>>(),
                        [b"old".as_slice(), expected[0], expected[1]]
                    );
                } else {
                    assert!(matches!(result, BorrowedQuoted::Unsupported | BorrowedQuoted::TooLong));
                    assert_eq!(storage.len(), 1);
                    assert_eq!(storage.scratch_len(), 3);
                    assert_eq!(storage.get(input, 0), Some(b"old".as_slice()));
                }
            }
        }
    }
}

#[test]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn packed_reservations_commit_initialized_prefixes_before_growing() {
    for old_capacity in [0, 1, 17] {
        for additional in [1, 15, 16, 17, 127, 128, 129] {
            let mut bytes = Vec::with_capacity(old_capacity);
            let initialized = bytes.capacity().min(7);
            bytes.extend_from_slice(&b"prefix!"[..initialized]);
            let mut ends = EndOffsets::with_capacity(old_capacity);
            for i in 0..initialized.min(old_capacity) {
                ends.push(i);
            }
            let ends_len = ends.len();
            let previous_ends = ends.as_slice().to_vec();
            // SAFETY: both prefixes are initialized; resetting the visible lengths
            // models the uncommitted raw writes in the parser kernels.
            unsafe {
                bytes.set_len(0);
                ends.set_len(0);
                reserve_packed_bytes(&mut bytes, initialized, additional);
                reserve_packed_ends(&mut ends, ends_len, additional);
            }
            assert_eq!(bytes, &b"prefix!"[..initialized]);
            assert_eq!(ends.as_slice(), previous_ends);
            assert!(bytes.capacity() >= initialized + additional);
            assert!(ends.capacity() >= ends_len + additional);
            if old_capacity == 0 {
                assert_eq!(bytes.capacity(), additional.max(128));
                assert_eq!(ends.capacity(), additional.max(16));
            } else if additional == 1 {
                assert_eq!(bytes.capacity(), if old_capacity == 1 { 8 } else { old_capacity });
                assert_eq!(ends.capacity(), if old_capacity == 1 { 2 } else { old_capacity });
            }
        }
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn borrowed_fallback_simd_kernel_handles_cross_block_quotes_and_exact_line_counts() {
    #[cfg(target_arch = "x86_64")]
    if !std::is_x86_feature_detected!("avx2") || !std::is_x86_feature_detected!("popcnt") {
        return;
    }
    for prefix in [0, 1, 31, 63, 64, 65, 127, 129, 257] {
        let mut input = b"old".to_vec();
        let start = input.len();
        input.push(b'"');
        input.extend(repeat_n(b'x', prefix));
        input.extend_from_slice(b"\n\"\"tail\",plain,\"end\"\r\nnext\n");
        let consumed = prefix + b"\"\n\"\"tail\",plain,\"end\"\r\n".len();
        let mut escaped = vec![b'x'; prefix];
        escaped.extend_from_slice(b"\n\"tail");
        for counting in [false, true] {
            let mut storage = SpanStorage::with_capacity(0);
            assert!(storage.begin(&input, input.len()));
            // SAFETY: runtime detection proved AVX2/POPCNT, and begin accepts input.
            let result = unsafe {
                if counting {
                    try_parse_default_borrowed_quoted_simd::<b',', true>(&input, start, &mut storage)
                } else {
                    try_parse_default_borrowed_quoted_simd::<b',', false>(&input, start, &mut storage)
                }
            };
            assert_eq!(result, Some((consumed, true, if counting { 2 } else { 0 })));
            assert_eq!(
                storage.resolved(&input).fields().collect::<Vec<_>>(),
                [escaped.as_slice(), b"plain", b"end"]
            );
            storage.clear();
            assert!(storage.begin(&input, input.len()));
            assert_eq!(
                try_parse_default_borrowed_quoted::<b','>(&input, start, &mut storage),
                Some((consumed, true))
            );
        }
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn padded_blocks_have_exact_boundary_contracts() {
    let input = *b"abcdefghij";
    for start in 0..=input.len() + 1 {
        let mut padded = None;
        let block = padded_block::<8>(&input, start, &mut padded).copied();
        let expected = if start >= input.len() {
            None
        } else {
            let mut expected = [0; 8];
            let taken = (input.len() - start).min(8);
            expected[..taken].copy_from_slice(&input[start..start + taken]);
            Some(expected)
        };
        assert_eq!(block, expected);
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn quote_prefix_counts_match_exact_mask_boundaries() {
    for mask in [0, 1, 1 << 63, 0xaaaa_5555_aaaa_5555, u64::MAX] {
        for skipped in 0..=64 {
            assert_eq!(quoted_prefix_lines(mask, skipped, false), 0);
            let expected = (0..skipped).filter(|&bit| mask & (1_u64 << bit) != 0).count() as u64;
            assert_eq!(quoted_prefix_lines(mask, skipped, true), expected);
        }
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn borrowed_quote_runs_skip_delimiter_masks_and_stop_at_the_scan_budget() {
    #[cfg(target_arch = "x86_64")]
    if !std::is_x86_feature_detected!("avx2") || !std::is_x86_feature_detected!("popcnt") {
        return;
    }
    if MAX_BATCHED_RECORD >= 320 {
        let mut content = vec![b'x'; 256];
        for index in (7..content.len()).step_by(8) {
            content[index] = b',';
        }
        for index in (31..content.len()).step_by(32) {
            content[index] = b'\n';
        }
        let mut input = vec![b'"'];
        input.extend_from_slice(&content);
        input.extend_from_slice(b"\"\n");
        for counting in [false, true] {
            let mut storage = SpanStorage::with_capacity(0);
            assert!(storage.begin(&input, input.len()));
            BORROWED_QUOTED_MASK_WORK.with(|count| count.set((0, 0)));
            // SAFETY: native SIMD is available and begin accepted the input.
            let result = unsafe {
                if counting {
                    try_parse_default_borrowed_quoted_simd::<b',', true>(&input, 0, &mut storage)
                } else {
                    try_parse_default_borrowed_quoted_simd::<b',', false>(&input, 0, &mut storage)
                }
            };
            assert_eq!(result, Some((input.len(), true, if counting { 9 } else { 0 })));
            assert_eq!(storage.resolved(&input).fields().collect::<Vec<_>>(), [content.as_slice()]);
            let (full, runs) = BORROWED_QUOTED_MASK_WORK.with(Cell::get);
            assert!(runs > 0);
            assert!(full <= 2, "quoted interiors must not rescan delimiters");
        }
    }
    for prefix in [0, 1, 63] {
        let mut input = vec![b'p'; prefix];
        input.push(b'"');
        input.resize(prefix + MAX_BATCHED_RECORD + 1, b'x');
        input.extend_from_slice(b"\"\n");
        let mut storage = SpanStorage::with_capacity(0);
        assert!(storage.begin(&input, input.len()));
        assert_eq!(
            // SAFETY: native SIMD is available and begin accepted the input.
            unsafe { try_parse_default_borrowed_quoted_simd::<b',', true>(&input, prefix, &mut storage) },
            None
        );
        assert!(storage.iter().next().is_none());
    }
    let input = b"lead,\"value\",last\n";
    let mut storage = SpanStorage::with_capacity(0);
    assert!(storage.begin(input, input.len()));
    assert_eq!(
        // SAFETY: native SIMD is available and begin accepted the input.
        unsafe { try_parse_default_borrowed_quoted_simd::<b',', true>(input, 0, &mut storage) },
        Some((input.len(), true, 1))
    );
    assert_eq!(
        storage.resolved(input).fields().collect::<Vec<_>>(),
        [b"lead".as_slice(), b"value", b"last"]
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn quoted_records_preserve_fields_across_backend_and_storage_boundaries() {
    let run = |disabled: u8| {
        for length in [
            0, 1, 14, 15, 16, 17, 29, 30, 31, 32, 33, 59, 60, 61, 62, 63, 64, 65, 124, 125, 126, 127, 128, 129, 191, 192, 193, 255, 256,
            257,
        ] {
            for count in [2, 17, 65] {
                for last in [false, true] {
                    for escaped in [false, true] {
                        for ending in [b"\n".as_slice(), b"\r\n"] {
                            let mut value = vec![b'x'; length];
                            if escaped {
                                value.insert(length / 2, b'"');
                            }
                            let special = if last { count - 1 } else { 0 };
                            let mut expected = vec![b"z".to_vec(); count];
                            expected[special] = value;
                            let mut input = Vec::new();
                            for (index, field) in expected.iter().enumerate() {
                                if index != 0 {
                                    input.push(b',');
                                }
                                if index == special {
                                    input.push(b'"');
                                }
                                for &byte in field {
                                    input.push(byte);
                                    if byte == b'"' {
                                        input.push(byte);
                                    }
                                }
                                if index == special {
                                    input.push(b'"');
                                }
                            }
                            input.extend_from_slice(ending);
                            let consumed = input.len();
                            input.extend_from_slice(b"\"lookahead\",row\n");
                            input.extend_from_slice(&[b'x'; 96]);
                            for (checked, bounded) in [(false, false), (false, true), (true, false), (true, true)] {
                                let mut storage = RecordStorage::new();
                                storage.append_field(b"retained");
                                let limit = if bounded { consumed } else { input.len() };
                                let result = if checked {
                                    try_parse_quoted_record::<b',', true>(&input, &mut storage, limit, length + 3, count + 1)
                                } else {
                                    try_parse_quoted_record::<b',', false>(&input, &mut storage, limit, usize::MAX, count + 1)
                                };
                                assert_eq!(
                                    result,
                                    Some((consumed, true)),
                                    "length={length} count={count} last={last} escaped={escaped} checked={checked} disabled={disabled}"
                                );
                                assert_eq!(storage.get(0), Some(b"retained".as_slice()));
                                assert_eq!(
                                    storage.iter().skip(1).collect::<Vec<_>>(),
                                    expected.iter().map(Vec::as_slice).collect::<Vec<_>>()
                                );
                            }
                        }
                    }
                }
            }
        }
    };
    run(0);
    without_x86_features(X86_FEAT_PCLMULQDQ, || run(X86_FEAT_PCLMULQDQ));
}

#[cfg(target_arch = "x86_64")]
#[test]
fn structural_quoted_records_preserve_fields_and_roll_back_without_carryless_multiplication() {
    fn check<const CHECK_LIMIT: bool>(record: &[u8], fields: &[&[u8]], quoted: bool) {
        let input = [record, &[b'x'; 128]].concat();
        let available = x86_has_all(X86_FEAT_AVX2);
        for preserve in [false, true] {
            let parse = if preserve {
                try_parse_default_quoted_record_structural_appending::<CHECK_LIMIT>
            } else {
                try_parse_default_quoted_record_structural::<CHECK_LIMIT>
            };
            let mut storage = RecordStorage::new();
            storage.append_field(b"retained");
            assert_eq!(parse(&input, &mut storage, 64), available.then_some((record.len(), true)));
            let mut expected = vec![b"retained".as_slice()];
            if available {
                expected.extend_from_slice(fields);
            }
            assert_eq!(storage.iter().collect::<Vec<_>>(), expected);
            if CHECK_LIMIT {
                for limit in [0, fields[0].len()] {
                    if limit != 0 && fields[1].len() <= limit {
                        continue;
                    }
                    let mut storage = RecordStorage::new();
                    storage.append_field(b"retained");
                    assert_eq!(parse(&input, &mut storage, limit), None);
                    let expected = if preserve || !available {
                        vec![b"retained".as_slice()]
                    } else {
                        Vec::new()
                    };
                    assert_eq!(storage.iter().collect::<Vec<_>>(), expected);
                }
            }
        }
        let mut storage = RecordStorage::new();
        let result = try_parse_default_quoted_record_structural_ascii::<CHECK_LIMIT>(&input, &mut storage, 64);
        assert_eq!(result, (available && quoted).then_some((record.len(), true)));
        if result.is_some() {
            assert_eq!(storage.iter().collect::<Vec<_>>(), fields);
            assert_eq!(storage.is_ascii_certified(), fields.iter().all(|field| field.is_ascii()));
        } else {
            assert!(storage.is_empty());
        }
    }

    let run = || {
        let cases = [
            (b"\"first\",value\r\n".as_slice(), [b"first".as_slice(), b"value".as_slice()], true),
            (b"first,\"value\"\n".as_slice(), [b"first".as_slice(), b"value".as_slice()], true),
            (b"\"a\"\"b\",end\n".as_slice(), [b"a\"b".as_slice(), b"end".as_slice()], true),
            (b"first,value\n".as_slice(), [b"first".as_slice(), b"value".as_slice()], false),
            (b"\"a\nb\",end\n".as_slice(), [b"a\nb".as_slice(), b"end".as_slice()], true),
            (
                b"\"caf\xc3\xa9\",end\n".as_slice(),
                [b"caf\xc3\xa9".as_slice(), b"end".as_slice()],
                true,
            ),
            (b"\"a\",longvalue\n".as_slice(), [b"a".as_slice(), b"longvalue".as_slice()], true),
        ];
        for (record, fields, quoted) in cases {
            check::<false>(record, &fields, quoted);
            check::<true>(record, &fields, quoted);
        }
    };
    run();
    without_x86_features(X86_FEAT_PCLMULQDQ, run);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn owned_quoted_dispatch_preserves_prior_fields_and_counts_interior_newlines() {
    fn check<const CERTIFY_ASCII: bool, const COUNT_LINES: bool>(input: &[u8], decoded: &[u8], head: &[u8]) {
        let consumed = input.len() - 6;
        for padding in [0, 128] {
            let input = [input, &[b'x'; 128][..padding]].concat();
            let interior = !head.is_empty();
            let available = owned_quoted_clmul_token().is_some();
            let mut storage = RecordStorage::new();
            storage.append_field(b"retained");
            let result = try_parse_default_owned_quoted::<b',', CERTIFY_ASCII, COUNT_LINES>(&input, 6, &mut storage);
            if available {
                let state = if interior {
                    OwnedQuoteState::InteriorQuoted
                } else {
                    OwnedQuoteState::LeadingQuoted
                };
                let lines = if COUNT_LINES {
                    decoded.split(|&byte| byte == b'\n').count() as u64
                } else {
                    0
                };
                assert_eq!(result, Some((consumed, state, lines)));
                let expected = if interior {
                    vec![b"retained".as_slice(), head, decoded, b"tail"]
                } else {
                    vec![b"retained".as_slice(), decoded, b"tail"]
                };
                assert_eq!(storage.iter().collect::<Vec<_>>(), expected);
            } else {
                assert_eq!(result, None);
                assert_eq!(storage.iter().collect::<Vec<_>>(), [b"retained".as_slice()]);
            }
        }
    }

    for (length, escape_at, multiline) in [65, 66, 95, 96, 97, 125, 126, 127, 193, 257, 385, 513, 769, 1025]
        .into_iter()
        .flat_map(|length| [None, Some(2), Some(63), Some(126), Some(191)].map(|escape_at| (length, escape_at)))
        .filter(|&(length, escape_at)| escape_at.is_none_or(|at| at < length))
        .flat_map(|(length, escape_at)| [false, true].map(move |multiline| (length, escape_at, multiline)))
    {
        let mut decoded = vec![b'x'; length];
        if multiline {
            for at in [
                17, 37, 63, 83, 101, 127, 149, 173, 190, 211, 233, 255, 277, 299, 318, 341, 359, 383, 447, 511, 639, 767,
            ] {
                if at < length {
                    decoded[at] = b'\n';
                }
            }
        }
        if let Some(at) = escape_at {
            decoded[at] = b'"';
        }
        for head_length in [0, 62, 63, 64, 65, 191, 192, 193, 385, 513, 769] {
            let head = vec![b'h'; head_length];
            let mut input = b"before".to_vec();
            if !head.is_empty() {
                input.extend_from_slice(&head);
                input.push(b',');
            }
            input.push(b'"');
            for &byte in &decoded {
                input.push(byte);
                if byte == b'"' {
                    input.push(byte);
                }
            }
            input.extend_from_slice(b"\",tail\n");
            for disabled in [false, true] {
                let run = || {
                    check::<false, false>(&input, &decoded, &head);
                    check::<false, true>(&input, &decoded, &head);
                    check::<true, false>(&input, &decoded, &head);
                    check::<true, true>(&input, &decoded, &head);
                };
                if disabled {
                    without_avx2(run);
                } else {
                    run();
                }
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn packed_plain_fallback_preserves_crlf_fields_and_clears_unterminated_windows() {
    without_x86_features(X86_FEAT_BMI1 | X86_FEAT_POPCNT, || {
        let available = default_plain_packed_available();
        for (length, ending) in [0, 1, 29, 30, 31, 32, 61, 62, 63, 64, 127, 128, 255, 256]
            .into_iter()
            .flat_map(|length| [b"\n".as_slice(), b"\r\n"].map(|ending| (length, ending)))
        {
            let field = vec![b'x'; length];
            let mut input = field.clone();
            input.extend_from_slice(ending);
            input.extend_from_slice(b"\"following\"\n");
            let consumed = length + ending.len();
            for certify in [false, true] {
                let mut storage = RecordStorage::new();
                storage.append_field(b"retained");
                let result = if certify {
                    try_parse_default_plain_packed_ascii::<b','>(&input, &mut storage)
                } else {
                    try_parse_default_plain_packed::<b','>(&input, &mut storage)
                };
                assert_eq!(result, available.then_some(consumed));
                let mut expected = vec![b"retained".as_slice()];
                if available {
                    expected.push(&field);
                }
                assert_eq!(storage.iter().collect::<Vec<_>>(), expected);
            }
        }
        for length in [0, 1, 31, 32, 33, 63, 64, 65, 8192] {
            let mut storage = RecordStorage::new();
            storage.append_field(b"retained");
            assert_eq!(try_parse_default_plain_packed::<b','>(&vec![b'x'; length], &mut storage), None);
            let expected = if available { Vec::new() } else { vec![b"retained".as_slice()] };
            assert_eq!(storage.iter().collect::<Vec<_>>(), expected);
        }
    });
}
