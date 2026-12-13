// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Record limits across long plain and quoted fields.

use coseva_unsafe::record::try_parse_quoted_record;
use coseva_unsafe::storage::RecordStorage;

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
    #[cfg(feature = "private-test-util")]
    {
        use coseva_unsafe::search::X86_FEAT_PCLMULQDQ;
        use coseva_unsafe::test_support::without_x86_features;

        without_x86_features(X86_FEAT_PCLMULQDQ, || run(X86_FEAT_PCLMULQDQ));
    }
}

#[test]
fn unterminated_quoted_prefixes_preserve_prior_fields_at_vector_tails() {
    use coseva_unsafe::record::try_parse_quoted_prefix;

    for length in [14, 15, 16, 17, 30, 31, 32, 33] {
        let input = [b"\"".as_slice(), &vec![b'x'; length]].concat();
        let mut storage = RecordStorage::new();
        storage.append_field(b"retained");
        assert_eq!(
            try_parse_quoted_prefix::<b',', true>(&input, &mut storage, input.len(), input.len(), 2),
            None
        );
        assert_eq!(storage.iter().collect::<Vec<_>>(), [b"retained".as_slice()]);
    }
}

#[test]
fn empty_records_stop_before_following_quoted_data() {
    for ending in [b"\n".as_slice(), b"\r\n"] {
        for following in [b"\"next\",row\n".as_slice(), b"next,row\n"] {
            let input = [ending, following, &[b'x'; 128]].concat();
            let mut storage = RecordStorage::new();
            storage.append_field(b"retained");
            assert_eq!(
                try_parse_quoted_record::<b',', false>(&input, &mut storage, input.len(), 0, 2),
                Some((ending.len(), true))
            );
            assert_eq!(storage.iter().collect::<Vec<_>>(), [b"retained".as_slice(), b""]);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn unterminated_multi_field_windows_roll_back_partially_written_owned_fields() {
    use coseva_unsafe::record::try_parse_default_owned_quoted;

    for record in [b"\"a\",b,cc,d".as_slice(), b"\"a\",b,ccc,d", b"\"a\",b,cccc,d"] {
        let input = [b"prior".as_slice(), record].concat();
        let mut storage = RecordStorage::new();
        storage.append_field(b"retained");
        assert_eq!(try_parse_default_owned_quoted::<b',', true, true>(&input, 5, &mut storage), None);
        assert_eq!(storage.iter().collect::<Vec<_>>(), [b"retained".as_slice()]);
    }
}

#[test]
fn long_record_limits_preserve_prior_fields_and_count_raw_escaped_bytes() {
    for length in [63, 64, 65, 127, 128, 129, 255, 256, 257, 385] {
        let plain = vec![b'x'; length];
        for quoted in [false, true] {
            for escaped in [false, true] {
                if escaped && !quoted {
                    continue;
                }
                let mut input = Vec::new();
                if quoted {
                    input.push(b'"');
                }
                input.extend_from_slice(&plain);
                let mut decoded = plain.clone();
                if escaped {
                    input.extend_from_slice(b"\"\"");
                    decoded.push(b'"');
                }
                if quoted {
                    input.push(b'"');
                }
                let raw_length = length + usize::from(escaped) * 2;
                input.extend_from_slice(b",tail\r\n");
                for record_limit in [input.len() - 1, input.len()] {
                    for field_limit in [raw_length / 2, raw_length - 1, raw_length] {
                        for field_count in [2, 3] {
                            let mut storage = RecordStorage::new();
                            storage.append_field(b"retained");
                            let success = record_limit == input.len() && field_limit == raw_length && field_count == 3;
                            assert_eq!(
                                try_parse_quoted_record::<b',', true>(&input, &mut storage, record_limit, field_limit, field_count),
                                success.then_some((input.len(), true)),
                                "length={length} quoted={quoted} escaped={escaped} record={record_limit} field={field_limit} count={field_count}"
                            );
                            assert_eq!(storage.get(0), Some(b"retained".as_slice()));
                            if success {
                                assert_eq!(storage.iter().collect::<Vec<_>>(), [b"retained".as_slice(), &decoded, b"tail"]);
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn quoted_lookahead_does_not_change_plain_tail_bytes_or_exact_field_limits() {
    for length in [119, 120, 121, 183, 184, 185, 247, 248, 249, 375, 376, 377, 385] {
        let field = vec![b'x'; length];
        for first in [b"first,".as_slice(), b"\"first\","] {
            for ending in [b"\n".as_slice(), b"\r\n"] {
                for trailing in [0, 8] {
                    let mut input = first.to_vec();
                    input.extend_from_slice(&field);
                    for _ in 0..trailing {
                        input.extend_from_slice(b",tail");
                    }
                    input.extend_from_slice(ending);
                    let consumed = input.len();
                    input.extend_from_slice(b"\"next\",value\n");
                    input.extend_from_slice(&[b'x'; 96]);
                    for limit in [length - 1, length] {
                        let mut storage = RecordStorage::new();
                        storage.append_field(b"retained");
                        let result = try_parse_quoted_record::<b',', true>(&input, &mut storage, consumed, limit, 3 + trailing);
                        assert_eq!(result, (limit == length).then_some((consumed, true)));
                        assert_eq!(storage.get(0), Some(b"retained".as_slice()));
                        if result.is_some() {
                            let mut expected = vec![b"retained".as_slice()];
                            expected.extend([b"first".as_slice(), field.as_slice()]);
                            expected.extend(core::iter::repeat_n(b"tail".as_slice(), trailing));
                            assert_eq!(
                                storage.iter().collect::<Vec<_>>(),
                                expected,
                                "length={length} first={first:?} ending={ending:?}"
                            );
                        } else {
                            storage.clear_fields();
                            let next = b"later,record\n";
                            assert_eq!(
                                try_parse_quoted_record::<b',', true>(next, &mut storage, next.len(), 16, 2),
                                Some((next.len(), true))
                            );
                            assert_eq!(storage.iter().collect::<Vec<_>>(), [b"later".as_slice(), b"record".as_slice()]);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn cached_borrowed_plain_records_append_to_existing_spans_across_blocks() {
    use coseva_unsafe::record::{PlainDecline, PlainMaskCache, try_parse_default_borrowed_plain_cached};
    use coseva_unsafe::search::{X86_FEAT_AVX2, X86_FEAT_BMI1, X86_FEAT_POPCNT, x86_has_all};
    use coseva_unsafe::span::SpanStorage;

    for (fields, field) in [32usize, 63, 64, 65, 96, 128, 129, 257, 1025]
        .into_iter()
        .flat_map(|fields| [b"".as_slice(), b"x"].map(move |field| (fields, field)))
    {
        let mut input = b"prior".to_vec();
        for _ in 0..fields {
            input.extend_from_slice(field);
            input.push(b',');
        }
        input.extend_from_slice(b"end\r\n");
        let mut storage = SpanStorage::with_capacity(0);
        assert!(storage.begin(&input, usize::MAX));
        assert!(storage.try_push_input_bounded(0..5, false, usize::MAX, usize::MAX));
        let result = try_parse_default_borrowed_plain_cached::<b','>(&input, 5, &mut storage, &mut PlainMaskCache::new());
        if x86_has_all(X86_FEAT_AVX2 | X86_FEAT_BMI1 | X86_FEAT_POPCNT) {
            assert_eq!(result, Ok(input.len() - 5));
            assert_eq!(storage.len(), fields + 2);
            for index in 1..=fields {
                assert_eq!(storage.get(&input, index), Some(field));
            }
            assert_eq!(storage.get(&input, fields + 1), Some(b"end".as_slice()));
        } else {
            assert_eq!(result, Err(PlainDecline::Other));
            assert_eq!(storage.len(), 1);
        }
        assert_eq!(storage.get(&input, 0), Some(b"prior".as_slice()));
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn cached_borrowed_plain_long_fields_preserve_offsets_for_pipe_delimiters() {
    use coseva_unsafe::record::{PlainDecline, PlainMaskCache, try_parse_default_borrowed_plain_cached};
    use coseva_unsafe::search::{X86_FEAT_AVX2, X86_FEAT_BMI1, X86_FEAT_POPCNT, x86_has_all};
    use coseva_unsafe::span::SpanStorage;

    for length in [319, 320, 383, 384, 385, 511, 512, 513, 1025] {
        let field = vec![b'x'; length];
        let mut input = b"prior".to_vec();
        input.extend_from_slice(&field);
        input.extend_from_slice(b"|tail\r\n");
        let end = input.len();
        input.extend_from_slice(&[b'x'; 128]);
        let mut storage = SpanStorage::with_capacity(0);
        assert!(storage.begin(&input, usize::MAX));
        assert!(storage.try_push_input_bounded(0..5, false, usize::MAX, usize::MAX));
        let result = try_parse_default_borrowed_plain_cached::<b'|'>(&input, 5, &mut storage, &mut PlainMaskCache::new());
        if x86_has_all(X86_FEAT_AVX2 | X86_FEAT_BMI1 | X86_FEAT_POPCNT) {
            assert_eq!(result, Ok(end - 5), "length={length}");
            assert_eq!(storage.len(), 3);
            assert_eq!(storage.get(&input, 1), Some(field.as_slice()));
            assert_eq!(storage.get(&input, 2), Some(b"tail".as_slice()));
        } else {
            assert_eq!(result, Err(PlainDecline::Other));
            assert_eq!(storage.len(), 1);
        }
        assert_eq!(storage.get(&input, 0), Some(b"prior".as_slice()));
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn cached_materializers_append_rows_and_stop_at_cached_crlf_boundaries() {
    use coseva_unsafe::record::{PlainMaskCache, try_parse_default_borrowed_plain_cached, try_parse_default_plain_packed_cached};
    use coseva_unsafe::search::{X86_FEAT_AVX2, X86_FEAT_BMI1, X86_FEAT_BMI2, X86_FEAT_POPCNT, x86_has_all};
    use coseva_unsafe::span::SpanStorage;

    if !x86_has_all(X86_FEAT_AVX2 | X86_FEAT_BMI1 | X86_FEAT_BMI2 | X86_FEAT_POPCNT) {
        return;
    }
    for (length, capacity, padding) in [1, 63, 64, 70, 128, 255, 319, 383, 449, 511, 639, 767, 1025]
        .into_iter()
        .flat_map(|length| {
            [0, 256]
                .into_iter()
                .flat_map(move |capacity| [0, 300].map(move |padding| (length, capacity, padding)))
        })
    {
        let field = vec![b'x'; length];
        let padding = vec![b'x'; padding];
        let first = b"first,last\r\n";
        let second = [field.as_slice(), b",end\r\n"].concat();
        let input = [b"prior".as_slice(), first, &second, &padding].concat();
        let mut borrowed = SpanStorage::with_capacity(0);
        assert!(borrowed.begin(&input, usize::MAX));
        assert!(borrowed.try_push_input_bounded(0..5, false, usize::MAX, usize::MAX));
        let mut owned = RecordStorage::with_capacity(capacity, 0);
        owned.append_field(b"prior");
        let mut borrowed_cache = PlainMaskCache::new();
        let mut owned_cache = PlainMaskCache::new();
        let mut start = 5;
        let mut expected = vec![b"prior".as_slice()];
        for (record, fields) in [
            (first.as_slice(), [b"first".as_slice(), b"last".as_slice()]),
            (second.as_slice(), [field.as_slice(), b"end".as_slice()]),
        ] {
            assert_eq!(
                try_parse_default_borrowed_plain_cached::<b','>(&input, start, &mut borrowed, &mut borrowed_cache),
                Ok(record.len())
            );
            assert_eq!(
                try_parse_default_plain_packed_cached::<b',', true>(&input, start, &mut owned, &mut owned_cache),
                Some(record.len())
            );
            expected.extend(fields);
            assert_eq!(borrowed.resolved(&input).fields().collect::<Vec<_>>(), expected);
            assert_eq!(owned.iter().collect::<Vec<_>>(), expected);
            start += record.len();
        }
        assert_eq!(&input[start..], padding);
    }
}

#[cfg(all(target_arch = "x86_64", feature = "private-test-util"))]
#[test]
fn structural_quoted_records_preserve_fields_and_roll_back_without_carryless_multiplication() {
    use coseva_unsafe::record::{
        try_parse_default_quoted_record_structural, try_parse_default_quoted_record_structural_appending,
        try_parse_default_quoted_record_structural_ascii,
    };
    use coseva_unsafe::search::{X86_FEAT_AVX2, X86_FEAT_PCLMULQDQ, x86_has_all};
    use coseva_unsafe::test_support::without_x86_features;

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

#[cfg(all(target_arch = "x86_64", feature = "private-test-util"))]
#[test]
fn owned_quoted_dispatch_preserves_prior_fields_and_counts_interior_newlines() {
    use coseva_unsafe::record::{OWNED_QUOTED_INTERIOR, OWNED_QUOTED_SEEN, owned_quoted_clmul_token, try_parse_default_owned_quoted};
    use coseva_unsafe::test_support::without_avx2;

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
                let flags = OWNED_QUOTED_SEEN | if interior { OWNED_QUOTED_INTERIOR } else { 0 };
                let lines = if COUNT_LINES {
                    decoded.split(|&byte| byte == b'\n').count() as u64
                } else {
                    0
                };
                assert_eq!(result, Some((consumed, flags, lines)));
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

#[cfg(all(target_arch = "x86_64", feature = "private-test-util"))]
#[test]
fn packed_plain_fallback_preserves_crlf_fields_and_clears_unterminated_windows() {
    use coseva_unsafe::record::{default_plain_packed_available, try_parse_default_plain_packed, try_parse_default_plain_packed_ascii};
    use coseva_unsafe::search::{X86_FEAT_BMI1, X86_FEAT_POPCNT};
    use coseva_unsafe::test_support::without_x86_features;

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
