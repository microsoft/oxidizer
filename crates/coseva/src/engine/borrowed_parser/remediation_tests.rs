// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use core::iter;

use super::*;
use crate::config::{Dialect, ParserSettings, Syntax};
use crate::engine::PHYSICAL_LINE_SCAN_BYTES;

#[test]
fn general_null_parsing_does_not_repeat_the_whole_span_classification_kernel() {
    let input = b"\"q\",\\N,\\\\N\n";
    let mut dialect = Dialect::CSV;
    dialect.escape = Escape::Mysql;
    let mut settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
    settings.nulls = Nulls::Mysql;
    let mut engine = Engine::from_config(input, settings);
    engine.begin_spans(input).unwrap();
    BORROWED_NULL_KERNEL_PASSES.with(|count| count.set(0));
    engine.parse_record::<Dynamic>(input, 0, false).unwrap();
    let fields = engine.spans.resolved(input);
    assert_eq!(fields.get(0), Some(b"q".as_slice()));
    assert_eq!(fields.is_null(1), Some(true));
    assert_eq!(fields.is_null(2), Some(false));
    assert_eq!(BORROWED_NULL_KERNEL_PASSES.with(Cell::get), 0);
}

#[test]
fn generic_plain_records_fold_their_line_counts_without_rescanning() {
    let input = b"p\nleft,right\n";
    let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::new(64, 64, 8)));
    for start in [0, 2] {
        engine.begin_spans(input).unwrap();
        BORROWED_STRUCTURAL_BLOCKS.with(|count| count.set(0));
        assert!(engine.try_parse_borrowed_plain::<Dynamic>(input, start).unwrap());
        assert!(BORROWED_STRUCTURAL_BLOCKS.with(Cell::get) > 0);
    }
    assert_eq!(engine.folded_upto, input.len());
    assert_eq!(engine.folded_lines, 2);
    PHYSICAL_LINE_SCAN_BYTES.with(|count| count.set(0));
    engine.shift_window(input, input.len());
    assert_eq!(engine.location(b"").line, 3);
    assert_eq!(PHYSICAL_LINE_SCAN_BYTES.with(Cell::get), 0);
}

#[test]
fn generic_plain_scans_keep_leading_empty_fields_and_reject_oversized_tails_before_commit() {
    let dialect = Dialect::new(b'^', b'#', RecordEnding::Newline, Escape::DoubleQuote).unwrap();
    for (input, limit) in [(b"p\n^tail\n".as_slice(), 16), (b"p\nabcde", 3)] {
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(dialect, Limits::new(limit, 16, 8)));
        engine.begin_spans(input).unwrap();
        engine.parse_record::<Dynamic>(input, 0, false).unwrap();
        assert_eq!(engine.location, 2);
        engine.begin_spans(input).unwrap();
        let result = engine.try_parse_borrowed_plain::<Dynamic>(input, 2);
        if limit == 3 {
            let error = result.unwrap_err();
            assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 3 });
            assert_eq!(error.location().byte, 6);
            assert_eq!(engine.location, 2);
            assert_eq!(engine.spans.len(), 0);
        } else {
            assert!(result.unwrap());
            assert_eq!(engine.spans.resolved(input).fields().collect::<Vec<_>>(), [b"".as_slice(), b"tail"],);
        }
    }
}

#[test]
fn disabled_quote_syntax_does_not_search_for_quotes_in_runtime_unquoted_fields() {
    let input = b"literal#quote^tail\n";
    let dialect = Dialect::new(b'^', b'#', RecordEnding::Newline, Escape::DoubleQuote).unwrap();
    let mut settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
    settings.syntax = Syntax::Compatible(crate::config::Recovery::NONE);
    let mut engine = Engine::from_config(input, settings);
    engine.begin_spans(input).unwrap();
    engine.parse_record_fields::<Dynamic>(input, 0, false).unwrap();
    assert_eq!(
        engine.spans.resolved(input).fields().collect::<Vec<_>>(),
        [b"literal#quote".as_slice(), b"tail"],
    );
}

#[test]
fn custom_ending_crlf_content_cannot_extend_the_general_field_scan_limit() {
    for ending in [RecordEnding::Byte(b';'), RecordEnding::Byte(b'|')] {
        let input = b"abc\r\n";
        let dialect = Dialect::new(b'^', b'"', ending, Escape::Mysql).unwrap();
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(dialect, Limits::new(64, 3, 8)));
        engine.begin_spans(input).unwrap();
        let error = engine.parse_record_fields::<Dynamic>(input, 0, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 3 });
        assert_eq!(error.location().byte, 4);
        assert_eq!(engine.spans.len(), 0);
    }
}

#[test]
fn quoted_delimiters_crossing_the_record_limit_fail_before_the_next_field_is_read() {
    let input = b"p\n\"x\",tail\n";
    let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::new(3, 64, 8)));
    engine.begin_spans(input).unwrap();
    engine.parse_record::<Dynamic>(input, 0, false).unwrap();
    engine.begin_spans(input).unwrap();
    let error = engine.parse_quoted_field::<Dynamic>(input, 2).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 3 });
    assert_eq!(error.location().byte, 6);
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
#[test]
fn incomplete_non_csv_plain_blocks_decline_without_claiming_a_scalar_parse() {
    let input = [b'p'; 64];
    let mut engine = Engine::from_config(&input, ParserSettings::unheaded(Dialect::TSV, Limits::DEFAULT));
    engine.begin_spans(&input).unwrap();
    assert_eq!(engine.try_parse_batched_borrowed::<b'\t'>(&input, 0), None);
    assert_eq!(engine.spans.len(), 0);
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
#[test]
fn incomplete_plain_blocks_do_not_dispatch_the_quoted_kernel() {
    let input = [b'p'; 64];
    let mut engine = Engine::from_config(&input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    engine.begin_spans(&input).unwrap();
    BORROWED_QUOTED_KERNEL_CALLS.with(|count| count.set(0));
    assert_eq!(engine.try_parse_batched_borrowed::<b','>(&input, 0), None);
    assert_eq!(BORROWED_QUOTED_KERNEL_CALLS.with(Cell::get), 0);

    let input = [b"\"q\"\n".as_slice(), &[b'p'; 64]].concat();
    let mut engine = Engine::from_config(&input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    engine.begin_spans(&input).unwrap();
    BORROWED_QUOTED_KERNEL_CALLS.with(|count| count.set(0));
    assert_eq!(engine.try_parse_batched_borrowed::<b','>(&input, 0), Some(true));
    assert_eq!(BORROWED_QUOTED_KERNEL_CALLS.with(Cell::get), 1);
    assert_eq!(engine.spans.resolved(&input).get(0), Some(b"q".as_slice()));
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
#[test]
fn whole_record_field_width_bounds_avoid_all_per_field_limit_probes() {
    let input = b"ab,cd\n".repeat(16);
    for (field_limit, probes) in [(2, 2), (6, 0), (7, 0)] {
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(Dialect::CSV, Limits::new(64, field_limit, 8)));
        engine.begin_spans(&input).unwrap();
        BORROWED_LIMIT_FIELD_CHECKS.with(|count| count.set(0));
        assert_eq!(engine.try_parse_batched_borrowed::<b','>(&input, 0), Some(true));
        assert_eq!(engine.spans.resolved(&input).fields().collect::<Vec<_>>(), [b"ab", b"cd"]);
        assert_eq!(BORROWED_LIMIT_FIELD_CHECKS.with(Cell::get), probes);
    }
}

#[test]
fn named_leading_quotes_skip_structural_work_but_custom_literal_quotes_do_not_decline() {
    for dialect in [Dialect::CSV, Dialect::TSV, Dialect::SEMICOLON, Dialect::PIPE] {
        let settings = ParserSettings::unheaded(dialect, Limits::new(64, 64, 8));
        let input = b"\"q\"\n";
        let mut engine = Engine::from_config(input, settings);
        engine.begin_spans(input).unwrap();
        BORROWED_STRUCTURAL_BLOCKS.with(|count| count.set(0));
        assert!(!engine.try_parse_borrowed_plain::<Dynamic>(input, 0).unwrap());
        assert_eq!(BORROWED_STRUCTURAL_BLOCKS.with(Cell::get), 0);
    }
    let dialect = Dialect::new(b'^', b'#', RecordEnding::Newline, Escape::DoubleQuote).unwrap();
    for (input, expected) in [
        (b"\"literal\"^tail\n".as_slice(), vec![b"\"literal\"".as_slice(), b"tail"]),
        (b"^left^right\n".as_slice(), vec![b"".as_slice(), b"left", b"right"]),
    ] {
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
        engine.begin_spans(input).unwrap();
        assert!(engine.try_parse_borrowed_plain::<Dynamic>(input, 0).unwrap());
        assert_eq!(engine.spans.resolved(input).fields().collect::<Vec<_>>(), expected);
    }
}

#[test]
fn escaped_fields_reserve_once_for_multiple_escapes_but_not_for_a_single_escape() {
    for multiple in [false, true] {
        let mut input = b"old\n\\n".to_vec();
        input.extend_from_slice(&[b'p'; 68]);
        if multiple {
            input.extend_from_slice(b"\\t");
        }
        input.push(b'\n');
        let dialect = Dialect::new(b',', b'"', RecordEnding::Newline, Escape::Mysql).unwrap();
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
        engine.begin_spans(&input).unwrap();
        engine.parse_record::<Dynamic>(&input, 0, false).unwrap();
        engine.begin_spans(&input).unwrap();
        engine.parse_record_fields::<Dynamic>(&input, 4, false).unwrap();
        let mut expected = b"\n".to_vec();
        expected.extend_from_slice(&[b'p'; 68]);
        if multiple {
            expected.push(b'\t');
        }
        assert_eq!(engine.spans.resolved(&input).get(0), Some(expected.as_slice()));
        assert_eq!(engine.spans.scratch_len(), expected.len());
        assert_eq!(engine.spans.scratch_capacity(), if multiple { 72 } else { 69 });
    }
}

#[test]
fn scalar_quoted_fields_without_escapes_never_copy_into_scratch() {
    let input = b"\"unchanged\"\n";
    let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    engine.begin_spans(input).unwrap();
    engine.parse_record_fields::<Dynamic>(input, 0, false).unwrap();
    assert_eq!(engine.spans.resolved(input).get(0), Some(b"unchanged".as_slice()));
    assert_eq!(engine.spans.scratch_len(), 0);
    assert_eq!(engine.spans.scratch_capacity(), 0);
}

#[test]
fn a_closing_quote_at_eof_counts_against_the_original_record_start() {
    let input = b"old\n\"abc\"";
    for limit in [4, 5] {
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::new(limit, 64, 8)));
        engine.begin_spans(input).unwrap();
        engine.parse_record::<Dynamic>(input, 0, false).unwrap();
        engine.begin_spans(input).unwrap();
        let result = engine.parse_record_fields::<Dynamic>(input, 4, false);
        if limit == 4 {
            assert_eq!(result.unwrap_err().kind(), ErrorKind::RecordTooLarge { limit: 4 });
        } else {
            result.unwrap();
            assert_eq!(engine.location, input.len());
            assert_eq!(engine.spans.resolved(input).get(0), Some(b"abc".as_slice()));
        }
    }
}

#[test]
fn general_custom_endings_preserve_literal_cr_and_reject_crlf_after_quotes() {
    for ending in *b";|" {
        let dialect = Dialect::new(b',', b'"', RecordEnding::Byte(ending), Escape::Mysql).unwrap();
        let input = [b'a', b'\r', ending];
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
        engine.begin_spans(&input).unwrap();
        engine.parse_record_fields::<Dynamic>(&input, 0, false).unwrap();
        assert_eq!(engine.spans.resolved(&input).get(0), Some(b"a\r".as_slice()));
        assert_eq!(engine.location, input.len());
        let input = [b'"', b'a', b'"', b'\r', b'\n', ending];
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
        engine.begin_spans(&input).unwrap();
        let error = engine.parse_record_fields::<Dynamic>(&input, 0, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnexpectedByteAfterQuote(b'\r'));
        assert_eq!(error.location().byte, 3);
    }
}

#[test]
fn general_field_limits_do_not_treat_literal_custom_ending_crlf_as_a_newline_boundary() {
    for ending in [RecordEnding::Newline, RecordEnding::Byte(b';'), RecordEnding::Byte(b'|')] {
        let mut input = b"old".to_vec();
        input.push(ending.byte());
        input.extend_from_slice(b"x,aaa\r\n");
        input.push(ending.byte());
        let dialect = Dialect::new(b',', b'"', ending, Escape::DoubleQuote).unwrap();
        let mut settings = ParserSettings::unheaded(dialect, Limits::new(64, 3, 1));
        settings.skip_initial_space = true;
        let mut engine = Engine::from_config(&input, settings);
        engine.begin_spans(&input).unwrap();
        engine.parse_record::<Dynamic>(&input, 0, false).unwrap();
        engine.begin_spans(&input).unwrap();
        let error = engine.parse_record_fields::<Dynamic>(&input, 4, false).unwrap_err();
        assert_eq!(
            error.kind(),
            if ending == RecordEnding::Newline {
                ErrorKind::TooManyFields { limit: 1 }
            } else {
                ErrorKind::FieldTooLarge { limit: 3 }
            }
        );
        assert_eq!((error.location().byte, error.location().field), (10, 1));
    }
}

#[test]
fn general_mysql_null_spans_retain_the_start_of_the_raw_sentinel() {
    let input = b"old\n\\N\tvalue\n";
    let mut settings = ParserSettings::unheaded(Dialect::MYSQL, Limits::DEFAULT);
    settings.nulls = Nulls::Mysql;
    let mut engine = Engine::from_config(input, settings);
    engine.begin_spans(input).unwrap();
    engine.parse_record::<Dynamic>(input, 0, false).unwrap();
    engine.begin_spans(input).unwrap();
    engine.parse_record_fields::<Dynamic>(input, 4, false).unwrap();
    assert_eq!(
        engine.spans.resolved(input).fields().collect::<Vec<_>>(),
        [b"".as_slice(), b"value"]
    );
    let null = engine.spans.iter().next().unwrap();
    assert!(null.is_null());
    assert_eq!(null.range(), 4..4);
    assert_eq!(engine.spans.scratch_len(), 0);
}

#[test]
fn literal_and_permitted_interior_quotes_remain_successful_plain_records() {
    for (recovery, field) in [
        (crate::config::Recovery::NONE, b"\"literal\"".as_slice()),
        (
            crate::config::Recovery::QUOTING | crate::config::Recovery::UNQUOTED_QUOTES,
            b"in\"terior".as_slice(),
        ),
    ] {
        let mut input = b"old\nhead,".to_vec();
        input.extend_from_slice(field);
        input.extend_from_slice(b",tail\n");
        let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        settings.syntax = Syntax::Compatible(recovery);
        let mut engine = Engine::from_config(&input, settings);
        engine.begin_spans(&input).unwrap();
        engine.parse_record::<Dynamic>(&input, 0, false).unwrap();
        engine.begin_spans(&input).unwrap();
        assert!(engine.try_parse_borrowed_plain::<Dynamic>(&input, 4).unwrap());
        assert_eq!(engine.location, input.len());
        assert_eq!(
            engine.spans.resolved(&input).fields().collect::<Vec<_>>(),
            [b"head".as_slice(), field, b"tail"]
        );
    }
}

#[test]
fn carriage_return_delimiters_do_not_require_crlf_in_general_parsing() {
    let input = b"a\rb;";
    let dialect = Dialect::new(b'\r', b'"', RecordEnding::Byte(b';'), Escape::Mysql).unwrap();
    let mut engine = Engine::from_config(input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
    engine.begin_spans(input).unwrap();
    assert_eq!(
        engine.general_unquoted_field::<true>(input, 0, false).unwrap(),
        ControlFlow::Continue(())
    );
    assert_eq!(engine.location, 2);
    assert_eq!(
        engine.general_unquoted_field::<true>(input, 0, false).unwrap(),
        ControlFlow::Break(())
    );
    assert_eq!(engine.location, input.len());
    assert_eq!(engine.spans.resolved(input).fields().collect::<Vec<_>>(), [b"a".as_slice(), b"b"]);
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn plain_batched_dispatch_has_an_exact_thirty_two_byte_remainder_boundary() {
    #[cfg(target_arch = "x86_64")]
    if !crate::search::avx2_available() || !crate::search::bmi1_available() {
        return;
    }
    for (length, quoted) in [31, 32, 33]
        .into_iter()
        .flat_map(|length| [false, true].map(|quoted| (length, quoted)))
    {
        let mut input = b"old\n".to_vec();
        if quoted {
            input.push(b'"');
        }
        input.extend(iter::repeat_n(b'x', length - 3));
        input.extend_from_slice(if quoted { b"\"\n" } else { b",y\n" });
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.begin_spans(&input).unwrap();
        engine.parse_record::<Dynamic>(&input, 0, false).unwrap();
        engine.begin_spans(&input).unwrap();
        #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
        NATIVE_INITIAL_KERNEL_WORK.with(|count| count.set((0, 0)));
        assert_eq!(
            engine.try_parse_batched_borrowed::<b','>(&input, 4),
            Some(true),
            "length={length}, quoted={quoted}"
        );
        assert_eq!(engine.location, input.len());
        let mut expected = vec![vec![b'x'; length - 3]];
        if !quoted {
            expected.push(b"y".to_vec());
        }
        assert_eq!(
            engine.spans.resolved(&input).fields().map(<[u8]>::to_vec).collect::<Vec<_>>(),
            expected
        );
        #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
        assert_eq!(
            NATIVE_INITIAL_KERNEL_WORK.with(Cell::get),
            (usize::from(length >= 32), usize::from(quoted || length < 32)),
            "length={length}, quoted={quoted}"
        );
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn quoted_fallback_publishes_eof_and_newline_termination_after_a_real_prefix() {
    #[cfg(target_arch = "x86_64")]
    if !crate::search::avx2_available() || !crate::search::bmi1_available() {
        return;
    }
    for terminated in [false, true] {
        let mut input = b"old\n\"".to_vec();
        input.extend_from_slice(&[b'q'; 300]);
        input.push(b'"');
        if terminated {
            input.push(b'\n');
        }
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.begin_spans(&input).unwrap();
        engine.parse_record::<Dynamic>(&input, 0, false).unwrap();
        engine.begin_spans(&input).unwrap();
        assert_eq!(engine.try_parse_default_borrowed_fallback(&input, 4), Some(true));
        assert_eq!(engine.location, input.len());
        assert_eq!(engine.terminated, terminated);
        assert_eq!(engine.spans.resolved(&input).get(0), Some([b'q'; 300].as_slice()));
        assert_eq!(engine.spans.len(), 1);
    }
}

#[test]
fn literal_crlf_at_a_custom_ending_limit_keeps_field_error_precedence() {
    for ending in [RecordEnding::Newline, RecordEnding::Byte(b';'), RecordEnding::Byte(b'|')] {
        let mut input = b"old".to_vec();
        input.push(ending.byte());
        input.extend_from_slice(b"x,aaa\r\n");
        input.push(ending.byte());
        let dialect = Dialect::new(b',', b'"', ending, Escape::DoubleQuote).unwrap();
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(dialect, Limits::new(64, 3, 1)));
        engine.begin_spans(&input).unwrap();
        engine.parse_record::<Dynamic>(&input, 0, false).unwrap();
        assert_eq!(engine.location, 4);
        engine.begin_spans(&input).unwrap();
        let strips_cr = ending == RecordEnding::Newline;
        assert_eq!(
            engine
                .parse_unquoted_field_runtime(&input, 4, b',', b'"', ending.byte(), true, false, strips_cr)
                .unwrap(),
            ControlFlow::Continue(())
        );
        let error = engine
            .parse_unquoted_field_runtime(&input, 4, b',', b'"', ending.byte(), true, false, strips_cr)
            .unwrap_err();
        assert_eq!(
            error.kind(),
            if strips_cr {
                ErrorKind::TooManyFields { limit: 1 }
            } else {
                ErrorKind::FieldTooLarge { limit: 3 }
            },
            "{ending:?}"
        );
        assert_eq!((error.location().byte, error.location().field), (10, 1));
        assert_eq!(engine.location, 6);
        assert_eq!(engine.spans.resolved(&input).get(0), Some(b"x".as_slice()));
        assert_eq!(engine.spans.len(), 1);
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn quoted_batched_runs_keep_parsing_when_the_previous_record_armed_quote_prediction() {
    #[cfg(target_arch = "x86_64")]
    if !crate::search::avx2_available() || !crate::search::bmi1_available() {
        return;
    }
    let field = format!("inside,{}", "x".repeat(192));
    let record = format!("\"{field}\",tail\n");
    let plain_field = "p".repeat(64);
    let plain_record = format!("{plain_field},tail\n");
    let mut input = b"old\n".to_vec();
    input.extend_from_slice(record.as_bytes());
    input.extend_from_slice(record.as_bytes());
    input.extend_from_slice(plain_record.as_bytes());
    input.extend_from_slice(&[b'x'; 256]);
    for windowed in [false, true] {
        for nulls in [Nulls::None, Nulls::PostgresCsv] {
            let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
            settings.nulls = nulls;
            let mut engine = if windowed {
                Engine::from_config_windowed(&input, settings)
            } else {
                Engine::from_config(&input, settings)
            };
            assert!(engine.owned_parser.is_some() || engine.borrowed_fast_nulls);
            engine.begin_spans(&input).unwrap();
            engine.parse_record::<Dynamic>(&input, 0, false).unwrap();
            let mut start = 4;
            for (row, expected, prediction) in [
                (record.as_str(), field.as_bytes(), BORROWED_QUOTE_RUN),
                (record.as_str(), field.as_bytes(), BORROWED_QUOTE_RUN),
                (plain_record.as_str(), plain_field.as_bytes(), BORROWED_QUOTE_RUN - 1),
            ] {
                assert_eq!(engine.location, start);
                engine.begin_spans(&input).unwrap();
                assert_eq!(
                    engine.try_parse_batched_borrowed::<b','>(&input, start),
                    Some(true),
                    "windowed={windowed}, nulls={nulls:?}, start={start}"
                );
                assert_eq!(engine.location, start + row.len());
                assert_eq!(engine.spans.resolved(&input).fields().collect::<Vec<_>>(), [expected, b"tail"]);
                assert_eq!(engine.borrowed_quotes, prediction);
                start += row.len();
            }
            if windowed {
                assert_eq!((engine.folded_upto, engine.folded_lines), (start, 4));
            }
        }
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn disabled_quote_kernels_back_off_at_the_exact_relative_probe_boundary() {
    #[cfg(target_arch = "x86_64")]
    if !crate::search::avx2_available() || !crate::search::bmi1_available() {
        return;
    }
    for dialect in [
        Dialect::CSV,
        Dialect::new(b',', b'"', RecordEnding::Newline, Escape::Mysql).unwrap(),
    ] {
        for length in [DEFAULT_BORROWED_PROBE - 1, DEFAULT_BORROWED_PROBE, DEFAULT_BORROWED_PROBE + 1] {
            let mut input = b"old\n\"".to_vec();
            input.extend(iter::repeat_n(b'x', length - 3));
            input.extend_from_slice(b"\"\n");
            let mut settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
            settings.nulls = Nulls::Mysql;
            let mut engine = Engine::from_config(&input, settings);
            assert!(engine.owned_parser.is_none() && !engine.borrowed_fast_nulls);
            engine.begin_spans(&input).unwrap();
            engine.parse_record::<Dynamic>(&input, 0, false).unwrap();
            assert_eq!(engine.location, 4);
            engine.begin_spans(&input).unwrap();
            assert_eq!(
                engine.try_parse_batched_borrowed::<b','>(&input, 4),
                (length >= DEFAULT_BORROWED_PROBE).then_some(false),
                "{dialect:?}, length={length}"
            );
            assert_eq!(engine.location, 4);
            assert_eq!(engine.spans.len(), 0);
            assert_eq!(
                engine.borrowed_quotes,
                if length >= DEFAULT_BORROWED_PROBE && dialect.escape.unquoted_byte().is_some() {
                    BORROWED_QUOTE_RUN
                } else {
                    0
                }
            );
        }
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
fn check_batched_delimiter<const DELIMITER: u8>(dialect: Dialect) {
    let mut record = vec![b'x'; 40];
    record.extend_from_slice(&[DELIMITER, b'y', b'\n']);
    for windowed in [false, true] {
        for at_end in [false, true] {
            let mut input = b"old\n".to_vec();
            input.extend_from_slice(&record);
            let end = input.len();
            if !at_end {
                input.extend_from_slice(b"following\n");
            }
            let settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
            let mut engine = if windowed {
                Engine::from_config_windowed(&input, settings)
            } else {
                Engine::from_config(&input, settings)
            };
            engine.location = 4;
            engine.folded_upto = 4;
            engine.folded_lines = 2;
            engine.clear_terminated();
            engine.begin_spans(&input).unwrap();
            assert_eq!(engine.try_parse_named_batched_borrowed::<Dynamic>(&input, 4), Some(true));
            assert_eq!(engine.spans.resolved(&input).fields().collect::<Vec<_>>(), [&[b'x'; 40][..], b"y"]);
            assert_eq!(engine.location, end);
            assert_eq!((engine.folded_upto, engine.folded_lines), (end, 3));
            assert_eq!(engine.terminated, at_end);
        }
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn named_batched_parsers_publish_only_the_first_row_and_its_termination_metadata() {
    #[cfg(target_arch = "x86_64")]
    if !crate::search::avx2_available() || !crate::search::bmi1_available() {
        return;
    }
    check_batched_delimiter::<b','>(Dialect::CSV);
    check_batched_delimiter::<b'\t'>(Dialect::TSV);
    check_batched_delimiter::<b';'>(Dialect::SEMICOLON);
    check_batched_delimiter::<b'|'>(Dialect::PIPE);
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn batched_limit_rejections_clear_speculative_spans_and_back_off_without_consuming() {
    #[cfg(target_arch = "x86_64")]
    if !crate::search::avx2_available() || !crate::search::bmi1_available() {
        return;
    }
    let input = [b"old\n".to_vec(), vec![b'x'; 40], b",y\n".to_vec()].concat();
    for (limits, expected) in [
        (Limits::new(43, 40, 2), true),
        (Limits::new(42, 40, 2), false),
        (Limits::new(43, 39, 2), false),
        (Limits::new(43, 40, 1), false),
    ] {
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(Dialect::CSV, limits));
        engine.location = 4;
        engine.owned_parser = None;
        engine.borrowed_fast_nulls = false;
        engine.batched_plain_unchecked = false;
        engine.begin_spans(&input).unwrap();
        assert_eq!(engine.try_parse_batched_borrowed::<b','>(&input, 4), Some(expected), "{limits:?}");
        assert_eq!(engine.location, if expected { input.len() } else { 4 });
        if expected {
            assert_eq!(engine.spans.len(), 2);
        } else {
            assert_eq!(engine.spans.len(), 0);
            assert_eq!(engine.borrowed_quotes, BORROWED_QUOTE_RUN);
        }
    }
}

#[test]
fn named_quoted_record_candidates_require_the_matching_kernel_and_quote_policy() {
    for dialect in [Dialect::CSV, Dialect::TSV, Dialect::SEMICOLON, Dialect::PIPE] {
        let engine = Engine::from_config(b"", ParserSettings::unheaded(dialect, Limits::DEFAULT));
        assert!(engine.plain_record_candidate::<Dynamic>(b'"'), "{dialect:?}");
        assert!(engine.plain_record_candidate::<Dynamic>(b'a'), "{dialect:?}");
    }
    let mut dialect = Dialect::CSV;
    dialect.delimiter = b'^';
    let mut engine = Engine::from_config(b"", ParserSettings::unheaded(dialect, Limits::DEFAULT));
    assert!(!engine.plain_record_candidate::<Dynamic>(b'"'));
    assert!(engine.plain_record_candidate::<Dynamic>(b'a'));
    engine.syntax = Syntax::Compatible(crate::config::Recovery::NONE);
    assert!(engine.plain_record_candidate::<Dynamic>(b'"'));
    engine.plain_kernel = false;
    assert!(!engine.plain_record_candidate::<Dynamic>(b'a'));
}

#[test]
fn batched_plain_validation_checks_raw_escapes_record_width_field_count_and_each_field_width() {
    let input = b"old\nab,cd\n";
    for (limits, valid) in [
        (Limits::DEFAULT, true),
        (Limits::new(6, 2, 2), true),
        (Limits::new(5, 2, 2), false),
        (Limits::new(6, 1, 2), false),
        (Limits::new(6, 2, 1), false),
        (Limits::new(6, 6, 2), true),
    ] {
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, limits));
        engine.begin_spans(input).unwrap();
        assert!(engine.spans.try_push_input_bounded(4..6, false, usize::MAX, usize::MAX));
        assert!(engine.spans.try_push_input_bounded(7..9, false, usize::MAX, usize::MAX));
        assert_eq!(engine.batched_plain_valid(input, 4, 6), valid, "{limits:?}");
    }
    for escape in [Escape::Unquoted(b'!'), Escape::Mysql, Escape::DoubleQuote] {
        let dialect = Dialect { escape, ..Dialect::CSV };
        let engine = Engine::from_config(input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
        for (raw, expected) in [
            (&b"!\\prefixab,cd\n"[..], true),
            (&b"prefixab!cd\n"[..], escape != Escape::Unquoted(b'!')),
            (&b"prefixab\\cd\n"[..], escape != Escape::Mysql),
        ] {
            let start = if raw.starts_with(b"!\\") { 8 } else { 6 };
            assert_eq!(
                engine.batched_plain_valid(raw, start, raw.len() - start),
                expected,
                "{escape:?}: {raw:?}"
            );
        }
    }
}

#[test]
fn general_unquoted_null_detection_precedes_decoding_but_never_applies_to_headers() {
    for policy in [Nulls::None, Nulls::Mysql, Nulls::PostgresCsv] {
        for header in [false, true] {
            for (raw, escape, decoded) in [
                (&b"\\N"[..], Some(0), &b"N"[..]),
                (&b""[..], None, &b""[..]),
                (&b"x\\N"[..], Some(1), &b"xN"[..]),
                (&b"\\\\N"[..], Some(0), &b"\\N"[..]),
                (&b"ab"[..], None, &b"ab"[..]),
            ] {
                let mut settings = ParserSettings::unheaded(
                    Dialect {
                        escape: Escape::Mysql,
                        ..Dialect::CSV
                    },
                    Limits::DEFAULT,
                );
                settings.nulls = policy;
                let mut input = b"old\n".to_vec();
                input.extend_from_slice(raw);
                input.push(b',');
                let mut engine = Engine::from_config(&input, settings);
                engine.begin_spans(&input).unwrap();
                engine
                    .push_general_unquoted_span(
                        &input,
                        4,
                        4 + raw.len(),
                        input.len() - 1,
                        header,
                        escape.map(|offset| offset + 4),
                        false,
                    )
                    .unwrap();
                let null = !header && ((policy == Nulls::Mysql && raw == b"\\N") || (policy == Nulls::PostgresCsv && raw.is_empty()));
                let fields = engine.spans.resolved(&input);
                assert_eq!(fields.is_null(0), Some(null), "{policy:?}, header={header}, {raw:?}");
                assert_eq!(fields.get(0), Some(if null { b"".as_slice() } else { decoded }));
            }
        }
    }
}

#[test]
fn escape_decoding_joins_scratch_prefixes_and_keeps_a_lone_escape_for_both_algorithms() {
    for (escape, raw, expected, first) in [
        (Escape::Mysql, b"ab\\tcd".as_slice(), b"ab\tcd".as_slice(), 2),
        (Escape::Unquoted(b'!'), b"ab!tcd".as_slice(), b"abtcd".as_slice(), 2),
        (Escape::Mysql, b"ab\\".as_slice(), b"ab\\".as_slice(), 2),
        (Escape::Unquoted(b'!'), b"ab!".as_slice(), b"ab!".as_slice(), 2),
    ] {
        for multi in [false, true] {
            let mut input = b"\"previous\",".to_vec();
            let field_start = input.len();
            input.extend_from_slice(raw);
            let mut engine = Engine::from_config(
                &input,
                ParserSettings::unheaded(Dialect { escape, ..Dialect::CSV }, Limits::DEFAULT),
            );
            engine.begin_spans(&input).unwrap();
            engine.spans.scratch_extend_from_slice(b"previous");
            assert!(engine.spans.try_push_scratch_bounded(0..8, true, usize::MAX, usize::MAX));
            engine
                .push_unescaped_span(
                    &input,
                    escape.unquoted_byte().unwrap(),
                    field_start,
                    input.len(),
                    field_start + first,
                    multi,
                    input.len(),
                )
                .unwrap();
            assert_eq!(engine.spans.resolved(&input).get(1), Some(expected), "{escape:?}, multi={multi}");
            assert_eq!(engine.spans.resolved(&input).get(0), Some(b"previous".as_slice()));
            assert_eq!(engine.spans.scratch_len(), 8 + expected.len());
        }
    }
}

#[test]
fn disabled_batched_paths_and_quote_backoff_do_not_touch_existing_spans_or_position() {
    let input = b"old\nplain,record\n";
    for batched in [false, true] {
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::new(64, 32, 8)));
        engine.location = 4;
        engine.batched_plain = batched;
        engine.borrowed_quotes = 3;
        engine.begin_spans(input).unwrap();
        assert!(engine.spans.try_push_input_bounded(4..9, false, usize::MAX, usize::MAX));
        assert_eq!(engine.try_parse_batched_borrowed::<b','>(input, 4), batched.then_some(false));
        assert_eq!(engine.borrowed_quotes, if batched { 2 } else { 3 });
        assert_eq!(engine.location, 4);
        assert_eq!(engine.spans.resolved(input).get(0), Some(b"plain".as_slice()));
    }
}
