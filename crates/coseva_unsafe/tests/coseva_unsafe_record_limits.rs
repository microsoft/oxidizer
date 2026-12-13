// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Record limits across long plain and quoted fields.

use coseva_unsafe::record::try_parse_quoted_record;
#[cfg(target_arch = "x86_64")]
use coseva_unsafe::record::{PlainDecline, PlainMaskCache, try_parse_default_borrowed_plain_cached, try_parse_default_owned_quoted};
#[cfg(target_arch = "x86_64")]
use coseva_unsafe::search::{X86_FEAT_AVX2, X86_FEAT_BMI1, X86_FEAT_POPCNT, x86_has_all};
#[cfg(target_arch = "x86_64")]
use coseva_unsafe::span::SpanStorage;
use coseva_unsafe::storage::RecordStorage;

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
    use coseva_unsafe::record::try_parse_default_plain_packed_cached;
    use coseva_unsafe::search::X86_FEAT_BMI2;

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
