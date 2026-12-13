// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use coseva_unsafe::record::{BorrowedQuoted, BorrowedQuotedOutcome};

use super::*;
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use crate::span::Span;

#[test]
fn named_and_dialect_parser_outputs_decode_every_escape_not_just_consume_the_record() {
    for (input, expected) in [
        (
            b"\"left\"\"right\";\"a\\b\"\r\n".as_slice(),
            vec![b"left\"right".as_slice(), b"a\\b"],
        ),
        (b"\"\"\"\"|x||\n".as_slice(), vec![b"\"".as_slice(), b"x", b"", b""]),
    ] {
        for checked in [false, true] {
            let mut output = RecordStorage::new();
            let consumed = match (input.contains(&b';'), checked) {
                (true, false) => try_parse_dialect_record::<b';', false>(input, &mut output),
                (true, true) => try_parse_dialect_record::<b';', true>(input, &mut output),
                (false, false) => try_parse_dialect_record::<b'|', false>(input, &mut output),
                (false, true) => try_parse_dialect_record::<b'|', true>(input, &mut output),
            };
            assert_eq!(consumed, Some(input.len()));
            assert_eq!(output.iter().collect::<Vec<_>>(), expected, "checked={checked}");
        }
    }

    for (delimiter, input, expected) in [
        (
            b',',
            b"\"left\\\"right\",\"a\\\\b\"\n".as_slice(),
            vec![b"left\"right".as_slice(), b"a\\b"],
        ),
        (
            b'\t',
            b"\"\\\\\\\"\"\t\"\"\tlast\r\n".as_slice(),
            vec![b"\\\"".as_slice(), b"", b"last"],
        ),
    ] {
        for checked in [false, true] {
            let mut output = RecordStorage::new();
            assert_eq!(
                try_parse_named_dialect_record_runtime(input, &mut output, delimiter, checked),
                Some(input.len())
            );
            assert_eq!(output.iter().collect::<Vec<_>>(), expected, "checked={checked}");
        }
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn borrowed_quoted_adapters_preserve_offsets_and_make_line_counting_an_explicit_choice() {
    #[cfg(target_arch = "x86_64")]
    if !crate::search::avx2_available() {
        return;
    }
    for (record, expected, quoted, lines) in [
        (
            b"left,\"a\nb\",tail\n".as_slice(),
            vec![b"left".as_slice(), b"a\nb", b"tail"],
            true,
            2,
        ),
        (b"left,right\n".as_slice(), vec![b"left".as_slice(), b"right"], false, 1),
    ] {
        let mut input = b"old\n".to_vec();
        input.extend_from_slice(record);
        input.resize(192, b'x');
        for counting in [false, true] {
            let mut spans = SpanStorage::with_capacity(4);
            assert!(spans.begin(&input, Span::MAX_OFFSET));
            assert_eq!(
                try_parse_default_borrowed_quoted::<b','>(&input, 4, &mut spans, counting),
                Some((record.len(), quoted, if counting { lines } else { 0 })),
            );
            assert_eq!(spans.resolved(&input).fields().collect::<Vec<_>>(), expected);
            spans.clear();
            assert!(spans.begin(&input, Span::MAX_OFFSET));
            let outcome = try_parse_default_borrowed_quoted_window::<b','>(&input, 4, &mut spans, counting);
            assert!(matches!(outcome,
                BorrowedQuotedOutcome::Parsed { consumed, quoted: actual_quoted, lines: actual_lines }
                if consumed == record.len() && actual_quoted == quoted && actual_lines == if counting { lines } else { 0 }
            ));
            assert_eq!(spans.resolved(&input).fields().collect::<Vec<_>>(), expected);
        }
    }
}

#[test]
fn borrowed_record_adapter_checks_each_limit_before_selecting_the_bounded_kernel() {
    for (record, limits, parsed) in [
        (b"\"ab\"\n".as_slice(), Limits::new(4, 8, 8), false),
        (b"\"ab\"\n".as_slice(), Limits::new(8, 1, 8), false),
        (b"a,\"b\"\n".as_slice(), Limits::new(8, 8, 1), false),
        (b",,,".as_slice(), Limits::new(8, 8, 3), false),
        (b"\"ab\"\n".as_slice(), Limits::new(5, 5, 6), true),
        (b"a,\"b\"".as_slice(), Limits::new(8, 8, 8), true),
        (b",,,".as_slice(), Limits::new(8, 8, 4), true),
    ] {
        for prefix in [b"".as_slice(), b"old\n"] {
            let mut input = prefix.to_vec();
            input.extend_from_slice(record);
            let mut spans = SpanStorage::with_capacity(8);
            assert!(spans.begin(&input, Span::MAX_OFFSET));
            let outcome = try_parse_default_borrowed_record(&input, prefix.len(), &mut spans, limits);
            assert_eq!(
                matches!(outcome, BorrowedQuoted::Parsed { .. }),
                parsed,
                "record={record:?}, limits={limits:?}, outcome={outcome:?}"
            );
            if let BorrowedQuoted::Parsed { consumed, terminated } = outcome {
                assert_eq!(consumed, record.len());
                assert_eq!(terminated, record.ends_with(b"\n"));
            }
        }
    }
}
