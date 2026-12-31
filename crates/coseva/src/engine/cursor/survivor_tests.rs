// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;
use crate::config::{Dialect, Limits, ParserSettings, Recovery, Whitespace};

#[cfg(target_arch = "x86_64")]
fn has_batched_x86_features() -> bool {
    crate::search::avx2_available() && crate::search::bmi1_available() && crate::search::popcnt_available()
}

#[test]
fn simple_window_scan_resumes_at_quote_pairs_and_moves_to_the_following_field() {
    let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    engine.location = 4;
    engine.resume = ResumeState::fresh(4);
    for (input, scanned_to, field_start, in_quotes) in [
        (&b"old\nleft,\"a"[..], 11, 9, true),
        (&b"old\nleft,\"a\""[..], 11, 9, true),
        (&b"old\nleft,\"a\"\""[..], 13, 9, true),
        (&b"old\nleft,\"a\"\"b\",tail"[..], 20, 16, false),
    ] {
        assert!(engine.window_lacks_record_simple(input, b',', b'"', b'\n'));
        assert_eq!(engine.resume.record_start, 4);
        assert_eq!(engine.resume.scanned_to, scanned_to);
        assert_eq!(engine.resume.field_start, field_start);
        assert_eq!(engine.resume.in_quotes, in_quotes);
        assert!(engine.resume.retry_scan);
        assert!(!engine.resume.ignored);
    }
    assert!(!engine.window_lacks_record_simple(b"old\nleft,\"a\"\"b\",tail\n", b',', b'"', b'\n'));
}

#[test]
fn simple_to_bounded_scan_recovers_the_last_delimiter_before_checking_field_limits() {
    let settings = ParserSettings::unheaded(Dialect::CSV, Limits::new(64, 3, 8));
    let mut engine = Engine::from_config_windowed(b"", settings);
    engine.location = 4;
    engine.resume = ResumeState::fresh(4);
    assert!(engine.window_lacks_record::<Dynamic>(b"old\naa,"));
    assert_eq!(engine.resume.field_start, 4);
    assert_eq!(engine.resume.scanned_to, 7);
    assert!(engine.window_lacks_record::<Dynamic>(b"old\naa,bbb"));
    assert_eq!(engine.resume.field_start, 7);
    assert_eq!(engine.resume.scanned_to, 10);
    assert!(!engine.window_lacks_record::<Dynamic>(b"old\naa,bbb\n"));

    let settings = ParserSettings::unheaded(Dialect::CSV, Limits::new(64, 3, 8));
    let mut overflow = Engine::from_config_windowed(b"", settings);
    overflow.location = 4;
    overflow.resume = ResumeState::fresh(4);
    assert!(overflow.window_lacks_record::<Dynamic>(b"old\naa,"));
    // Two bytes beyond the error offset settle its one-byte separator lookahead.
    let oversized = b"old\naa,bbbbxx";
    assert!(!overflow.window_lacks_record::<Dynamic>(oversized));
    let mut output = ByteRecord::new();
    let error = overflow
        .read_window_owned::<Dynamic>(oversized, false, &mut output)
        .expect_err("a settled field overflow must not wait for another window");
    assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 3 });
    assert_eq!(error.location().byte, 11);
    assert_eq!(error.location().field, 1);
}

#[test]
fn text_windows_retry_split_utf8_but_report_a_settled_invalid_field() {
    let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
    settings.field_count = FieldCount::Exact(2);
    let mut engine = Engine::from_config_windowed(b"", settings.clone());
    let mut output = TextRecord::new();
    for input in [&b"value,\xe2"[..], &b"value,\xe2\x82"[..], &b"value,\xe2\x82\xac"[..]] {
        assert_eq!(
            engine.read_window_text::<Dynamic>(input, false, &mut output).unwrap(),
            Advance::NeedMore,
        );
        assert!(!engine.failed);
        assert_eq!(engine.location, 0);
        assert_eq!(engine.record_index, 0);
    }
    let complete = b"value,\xe2\x82\xac\n";
    assert_eq!(
        engine.read_window_text::<Dynamic>(complete, false, &mut output).unwrap(),
        Advance::Record,
    );
    assert_eq!(output.get(0), Some("value"));
    assert_eq!(output.get(1), Some("€"));
    assert_eq!(output.byte_range(), 0..complete.len());
    assert_eq!(output.index(), 0);
    assert_eq!(engine.record_index, 1);
    assert_eq!(
        engine.read_window_text::<Dynamic>(complete, true, &mut output).unwrap(),
        Advance::Done,
    );

    let invalid = b"value,\xff\n";
    let mut engine = Engine::from_config_windowed(invalid, settings);
    let error = engine.read_window_text::<Dynamic>(invalid, false, &mut output).unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::InvalidUtf8(_)));
    assert!(!engine.failed);
    assert_eq!(error.location().byte, 0);
    assert_eq!(error.location().field, 1);
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn long_plain_filter_candidates_commit_only_matches_and_fold_only_windowed_records() {
    #[cfg(target_arch = "x86_64")]
    if !crate::search::avx2_available()
        || !crate::search::bmi1_available()
        || !crate::search::bmi2_available()
        || !crate::search::popcnt_available()
    {
        return;
    }
    for windowed in [false, true] {
        for at_edge in [false, true] {
            for matching in [false, true] {
                let mut input = b"old\n".to_vec();
                let first = vec![b'x'; borrowed_parser::DEFAULT_BORROWED_PROBE + 3];
                input.extend_from_slice(&first);
                input.extend_from_slice(if matching { b",yes,tail\n" } else { b",no!,tail\n" });
                let end = input.len();
                if !at_edge {
                    input.extend_from_slice(b"following\n");
                }
                let settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
                let mut engine = if windowed {
                    Engine::from_config_windowed(&input, settings)
                } else {
                    Engine::from_config(&input, settings)
                };
                assert!(engine.advance::<Dynamic>(&input).unwrap());
                assert_eq!(engine.materialize_full::<Dynamic>(&input).unwrap().0, 0..4);
                engine.rewind_to_current();
                assert!(engine.position(&input));
                assert_eq!(engine.stage_owned::<Dynamic>(&input).unwrap(), 4);
                assert!(engine.staged_valid);
                assert!(!engine.terminated);
                assert!(engine.can_filter_plain_candidate::<Dynamic>(&input));
                let before_cursor = (engine.cursor_start, engine.cursor_index, engine.cursor_end);
                let before_fold = (engine.folded_upto, engine.folded_lines);
                let before_terminated = engine.terminated;
                assert_eq!(
                    engine
                        .filter_candidate_matches::<Dynamic>(&input, &Predicate::equals(1, "yes"), 1,)
                        .unwrap(),
                    matching,
                );
                assert_eq!((engine.location, engine.record_index), (end, 2));
                assert_eq!(
                    engine.spans.resolved(&input).fields().collect::<Vec<_>>(),
                    [first.as_slice(), if matching { b"yes" } else { b"no!" }, b"tail"],
                );
                assert_eq!(
                    (engine.cursor_start, engine.cursor_index, engine.cursor_end),
                    if matching { (4, 1, end) } else { before_cursor },
                );
                assert_eq!(engine.staged_valid, !matching);
                assert_eq!(
                    (engine.folded_upto, engine.folded_lines),
                    if windowed { (end, before_fold.1 + 1) } else { before_fold },
                );
                assert_eq!(engine.terminated, before_terminated || (windowed && at_edge),);
            }
        }
    }
}

#[test]
fn long_non_csv_filter_candidates_respect_the_configured_separator_and_null_policy() {
    for (dialect, nulls) in [(Dialect::TSV, Nulls::None), (Dialect::CSV, Nulls::PostgresCsv)] {
        let mut input = vec![b'x'; borrowed_parser::DEFAULT_BORROWED_PROBE + 3];
        input.push(dialect.delimiter);
        input.extend_from_slice(b"yes");
        input.push(dialect.delimiter);
        input.push(b'\n');
        let mut settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
        settings.nulls = nulls;
        let mut engine = Engine::from_config(&input, settings);
        assert!(engine.advance_with_filter::<Dynamic>(&input, &Predicate::equals(1, "yes")).unwrap());
        assert_eq!(engine.field::<Dynamic>(&input, 1).unwrap(), Some(&b"yes"[..]));
        assert_eq!(engine.spans.resolved(&input).is_null(2), Some(nulls == Nulls::PostgresCsv),);
        assert_eq!((engine.cursor_start, engine.cursor_end), (0, input.len()));
        assert_eq!((engine.cursor_index, engine.record_index), (0, 1));
    }
}

#[test]
fn skipping_complete_plain_records_folds_lines_only_from_an_aligned_newline_origin() {
    for (input, dialect, start, skipped, folded) in [
        (&b"a\nb\nc\n"[..], Dialect::CSV, 0, 4, true),
        (&b"\xef\xbb\xbfa\nb\nc\n"[..], Dialect::CSV, 3, 4, false),
        (
            &b"a|b|c|"[..],
            Dialect {
                record_ending: RecordEnding::Byte(b'|'),
                ..Dialect::CSV
            },
            0,
            4,
            false,
        ),
    ] {
        let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
        assert_eq!(engine.location, start);
        let initial_fold = (engine.folded_upto, engine.folded_lines);
        engine.skip_records::<Dynamic>(skipped, 2);
        assert_eq!((engine.location, engine.record_index), (start + skipped, 2));
        assert_eq!(
            (engine.folded_upto, engine.folded_lines),
            if folded { (4, 2) } else { initial_fold },
        );
        assert_eq!((engine.cursor_start, engine.cursor_end), (NO_OFFSET, NO_OFFSET));
        assert_eq!(engine.resume.record_start, NO_OFFSET);
        let mut output = ByteRecord::new();
        assert_eq!(
            engine.read_window_owned::<Dynamic>(input, true, &mut output).unwrap(),
            Advance::Record,
        );
        assert_eq!(output.get(0), Some(&b"c"[..]));
        assert_eq!(output.index(), 2);
        assert_eq!(output.byte_range(), start + skipped..input.len());
    }
}

#[test]
fn text_window_errors_distinguish_extendable_sequences_from_definite_invalid_fields() {
    for (input, field, error_len) in [
        (&b"value,\xff"[..], 1, Some(1)),
        (&b"\xe2,next"[..], 0, None),
        (&b"\"\xe2\""[..], 0, None),
        (&b"value,\xe2\n"[..], 1, None),
    ] {
        let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        let mut output = TextRecord::new();
        let error = engine
            .read_window_text::<Dynamic>(input, false, &mut output)
            .expect_err("a separator, closing quote, or invalid byte settles the UTF-8 error");
        let ErrorKind::InvalidUtf8(source) = error.kind() else {
            panic!("wrong error: {error:?}");
        };
        assert_eq!(source.error_len(), error_len);
        assert_eq!(error.location().byte, 0);
        assert_eq!(error.location().field, field);
        assert!(!engine.failed);
    }

    let malformed = b"unquoted\"bad\n";
    let mut engine = Engine::from_config_windowed(malformed, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    assert!(engine.advance::<Dynamic>(malformed).unwrap());
    let error = engine
        .try_read_window_text::<Dynamic>(malformed, &mut TextRecord::new())
        .expect_err("settling an untouched malformed record propagates its parse error");
    assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
    assert_eq!(error.location().byte, 8);
    assert_eq!(error.location().record, 0);
    assert!(engine.failed);
}

#[test]
fn text_windows_clear_prior_termination_and_bound_reparsing_across_growing_records() {
    let mut input = b"old\n\"".to_vec();
    input.extend_from_slice(&[b'x'; 48]);
    input.extend_from_slice(b"\"\"quoted\",");
    input.extend_from_slice(&[b'y'; 48]);
    input.extend_from_slice(b"\xe2\x82\xac\n");
    let mut engine = Engine::from_config_windowed(&input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    let mut output = TextRecord::new();
    assert_eq!(
        engine.read_window_text::<Dynamic>(&input[..4], false, &mut output).unwrap(),
        Advance::Record,
    );
    assert!(engine.terminated);
    let prior_attempts = engine.streaming_work.parse_attempts;
    let prior_bytes = engine.streaming_work.parse_bytes;
    for end in 5..input.len() {
        assert_eq!(
            engine.read_window_text::<Dynamic>(&input[..end], false, &mut output).unwrap(),
            Advance::NeedMore,
            "prefix {end}",
        );
        assert_eq!((engine.location, engine.record_index), (4, 1));
        assert!(!engine.failed);
    }
    let record_bytes = input.len() - 4;
    assert!(engine.streaming_work.parse_attempts - prior_attempts <= 2);
    assert!(engine.streaming_work.parse_bytes - prior_bytes <= 2 * record_bytes);
    assert!(engine.streaming_work.resume_bytes <= 2 * record_bytes);
    assert_eq!(
        engine.read_window_text::<Dynamic>(&input, false, &mut output).unwrap(),
        Advance::Record,
    );
    assert_eq!(output.index(), 1);
    assert_eq!(output.byte_range(), 4..input.len());
    assert_eq!(output.get(0), Some(format!("{}\"quoted", "x".repeat(48)).as_str()));
    assert_eq!(output.get(1), Some(format!("{}€", "y".repeat(48)).as_str()));
    assert_eq!((engine.location, engine.record_index), (input.len(), 2));
}

#[test]
fn text_reads_invalidate_staging_and_do_not_reuse_a_previous_records_terminator() {
    let input = b"old\npending\xe2";
    let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    assert!(engine.advance::<Dynamic>(input).unwrap());
    assert_eq!(engine.stage_owned::<Dynamic>(&input[..4]).unwrap(), 4);
    assert!(engine.terminated);
    assert!(engine.staged_valid);
    let mut output = TextRecord::new();
    assert_eq!(engine.try_read_window_text::<Dynamic>(input, &mut output).unwrap(), None,);
    assert!(!engine.staged_valid);
    assert!(!engine.terminated);
    assert_eq!(engine.resume.record_start, 4);
    assert!(!engine.failed);

    for at_eof in [false, true] {
        let complete = b"value,tail\n";
        let mut engine = Engine::from_config_windowed(complete, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        assert_eq!(
            engine.read_window_text::<Dynamic>(complete, at_eof, &mut output).unwrap(),
            Advance::Record,
        );
        assert_eq!((engine.cursor_start, engine.cursor_end), (NO_OFFSET, NO_OFFSET));
        assert!(!engine.staged_valid);
        assert_eq!(output.get(0), Some("value"));
        assert_eq!(output.byte_range(), 0..complete.len());
        assert_eq!(output.index(), 0);
    }
}

#[test]
fn escaped_newlines_at_the_window_edge_do_not_override_the_general_parsers_verdict() {
    for escape in [Escape::Unquoted(b'\\'), Escape::Mysql] {
        let dialect = Dialect { escape, ..Dialect::CSV };
        let input = b"value\\\n";
        let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
        assert!(engine.fmt_general_parsing::<Dynamic>());
        let mut output = ByteRecord::new();
        assert_eq!(
            engine.read_window_owned::<Dynamic>(input, false, &mut output).unwrap(),
            Advance::NeedMore,
        );
        assert!(!engine.terminated);
        assert_eq!((engine.location, engine.record_index), (0, 0));
        assert_eq!(
            engine.read_window_owned::<Dynamic>(input, true, &mut output).unwrap(),
            Advance::Record,
        );
        assert_eq!(output.get(0), Some(&b"value\n"[..]));
        assert_eq!(output.byte_range(), 0..input.len());
        assert_eq!(output.index(), 0);
    }
}

#[test]
fn terminator_recovery_rejects_only_ambiguous_whitespace_not_unrelated_dialect_flags() {
    for (terminator, skip_space, trailing_ws, expected) in [
        (b'\n', true, false, true),
        (b'\n', false, true, true),
        (b' ', false, false, true),
        (b'\t', false, false, true),
        (b' ', true, false, false),
        (b' ', false, true, false),
        (b'\t', false, true, false),
    ] {
        let input = [b'a', terminator];
        let dialect = Dialect {
            record_ending: RecordEnding::Byte(terminator),
            ..Dialect::CSV
        };
        let mut settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
        settings.skip_initial_space = skip_space;
        if trailing_ws {
            settings.syntax = Syntax::Compatible(Recovery::QUOTING.union(Recovery::TRAILING_WHITESPACE_AFTER_QUOTE));
        }
        let mut engine = Engine::from_config_windowed(&input, settings);
        assert!(engine.advance::<Dynamic>(&input).unwrap());
        engine.stage_owned::<Dynamic>(&input).unwrap();
        assert_eq!(engine.location, input.len());
        assert_eq!(engine.ended_on_terminator::<Dynamic>(&input), expected);
    }
}

#[test]
fn eof_text_reads_return_exact_utf8_and_parse_errors_without_panicking() {
    for input in [&b"value,\xff\n"[..], &b"bad\"syntax\n"[..]] {
        let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        let mut output = TextRecord::new();
        let error = engine.read_window_text::<Dynamic>(input, true, &mut output).unwrap_err();
        if input[0] == b'v' {
            let ErrorKind::InvalidUtf8(source) = error.kind() else {
                panic!("wrong error: {error:?}");
            };
            assert_eq!(source.error_len(), Some(1));
            assert_eq!(error.location().byte, 0);
            assert_eq!(error.location().field, 1);
            assert!(!engine.failed);
        } else {
            assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
            assert_eq!(error.location().byte, 3);
            assert_eq!(error.location().field, 0);
            assert!(engine.failed);
            output.push_field("retained");
            let error = engine.read_window_text::<Dynamic>(input, true, &mut output).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::ParserFailed);
            assert_eq!(output.get(0), Some("retained"));
        }
        assert_eq!(error.location().record, 0);
    }
}

#[test]
fn every_window_advance_propagates_settled_header_errors_and_retries_incomplete_headers() {
    for mode in 0..3 {
        let advance = |engine: &mut Engine, input: &[u8]| match mode {
            0 => engine.advance_window::<Dynamic>(input, false),
            1 => engine.advance_window_lazily::<Dynamic>(input, false),
            _ => engine.advance_window_eagerly::<Dynamic>(input, false),
        };
        let malformed = b"a\"bad\nvalue\n";
        let mut engine = Engine::from_config_windowed(malformed, ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
        let error = advance(&mut engine, malformed).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
        assert_eq!(error.location().byte, 1);
        assert_eq!(error.location().record, 0);
        assert!(!engine.headers_initialized);
        let error = advance(&mut engine, malformed).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::ParserFailed);

        let complete = b"left,right\nvalue,tail\n";
        let mut engine = Engine::from_config_windowed(b"", ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
        assert_eq!(advance(&mut engine, &complete[..3]).unwrap(), Advance::NeedMore);
        assert!(!engine.headers_initialized);
        assert_eq!((engine.location, engine.record_index), (0, 0));
        // A confirmed terminator at the window edge settles headers immediately
        // while still waiting for the first data record.
        assert_eq!(advance(&mut engine, &complete[..11]).unwrap(), Advance::NeedMore);
        assert!(engine.headers_initialized);
        assert_eq!((engine.location, engine.record_index), (11, 1));
        assert_eq!(advance(&mut engine, complete).unwrap(), Advance::Record);
        assert!(engine.headers_initialized);
        assert_eq!(engine.header_record.as_ref().unwrap().get(1), Some(&b"right"[..]));
        assert_eq!(engine.field::<Dynamic>(complete, 0).unwrap(), Some(&b"value"[..]));
        assert_eq!((engine.cursor_start, engine.cursor_index), (11, 1));
    }
}

#[cfg(all(any(test, feature = "std"), any(test, feature = "index")))]
#[test]
fn seeking_within_a_window_discards_reachable_staged_failed_and_checkpointed_states() {
    let input = b"\"old\nrow\"\nvalue,tail\nbad\"syntax\n";
    let target = 10;
    for state in ["staged", "checkpointed", "failed"] {
        let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        assert!(engine.advance::<Dynamic>(input).unwrap());
        assert_eq!(engine.materialize_full::<Dynamic>(input).unwrap().0, 0..target);
        engine.rewind_to_current();
        assert!(engine.position(input));
        assert_eq!(engine.stage_owned::<Dynamic>(&input[..target]).unwrap(), target);
        assert!(engine.terminated);
        assert_eq!(engine.location(input).line, 3);
        match state {
            "staged" => {
                assert!(engine.staged_valid);
                let mut pending = None;
                engine.skip_toward_literal(input, &Literal::new(*b"value"), &mut pending);
                assert!(engine.filter_backoff > 0);
            }
            "checkpointed" => {
                assert_eq!(
                    engine
                        .read_window_owned::<Dynamic>(&input[..target + 3], false, &mut ByteRecord::new(),)
                        .unwrap(),
                    Advance::NeedMore,
                );
                assert_eq!(engine.resume.record_start, target);
            }
            _ => {
                assert_eq!(
                    engine.read_window_owned::<Dynamic>(input, true, &mut ByteRecord::new()).unwrap(),
                    Advance::Record,
                );
                let error = engine
                    .read_window_owned::<Dynamic>(input, true, &mut ByteRecord::new())
                    .unwrap_err();
                assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
                assert!(engine.failed);
            }
        }

        engine.seek_within_window(target, 0, 9);
        assert_eq!((engine.line_origin, engine.line_base), (target, 1));
        assert_eq!((engine.folded_upto, engine.folded_lines), (target, 0));
        assert_eq!(engine.location(input).line, 1);
        assert_eq!((engine.cursor_start, engine.cursor_end), (NO_OFFSET, NO_OFFSET));
        assert_eq!(engine.cursor_index, 0);
        assert_eq!(engine.resume.record_start, NO_OFFSET);
        assert!(!engine.failed);
        assert_eq!(engine.filter_backoff, 0);
        assert!(!engine.terminated);
        assert!(!engine.staged_valid);
        let mut output = ByteRecord::new();
        assert_eq!(
            engine.read_window_owned::<Dynamic>(input, true, &mut output).unwrap(),
            Advance::Record,
        );
        assert_eq!(output.get(0), Some(&b"value"[..]));
        assert_eq!(output.get(1), Some(&b"tail"[..]));
        assert_eq!(output.index(), 9);
        assert_eq!(output.byte_range(), target..21);
    }
}

fn runtime_scan_config(engine: &Engine) -> WindowScanConfig {
    engine.window_scan_config::<Dynamic>()
}

#[test]
fn scanner_dispatch_preserves_disabled_quotes_crlf_and_recovery_boundaries() {
    for (record, ending, syntax, skip_space, lacks, in_quotes) in [
        (
            &b"\"literal\n"[..],
            RecordEnding::Newline,
            Syntax::Compatible(Recovery::NONE),
            false,
            false,
            false,
        ),
        (&b"abc\rx"[..], RecordEnding::CrLf, Syntax::Strict, false, false, false),
        (
            &b"a\"b"[..],
            RecordEnding::Newline,
            Syntax::Compatible(Recovery::PERMISSIVE),
            false,
            true,
            false,
        ),
        (
            &b"a\"\nrest"[..],
            RecordEnding::Newline,
            Syntax::Compatible(Recovery::PERMISSIVE),
            false,
            false,
            false,
        ),
        (
            &b"\"a\"  ,tail"[..],
            RecordEnding::Newline,
            Syntax::Compatible(Recovery::PERMISSIVE),
            false,
            true,
            false,
        ),
        (&b"a, \"b\nc"[..], RecordEnding::Newline, Syntax::Strict, true, true, true),
    ] {
        let mut input = b"old\n".to_vec();
        input.extend_from_slice(record);
        let dialect = Dialect {
            record_ending: ending,
            ..Dialect::CSV
        };
        dialect.validate().unwrap();
        let mut settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
        settings.syntax = syntax;
        settings.skip_initial_space = skip_space;
        let mut engine = Engine::from_config_windowed(&input, settings);
        engine.skip_records::<Dynamic>(4, 1);
        engine.seed_resume(4);
        assert_eq!(engine.window_lacks_record::<Dynamic>(&input), lacks, "{record:?}");
        assert_eq!((engine.location, engine.record_index), (4, 1));
        assert!(!engine.failed);
        if lacks {
            assert_eq!(engine.resume.scanned_to, input.len());
            assert_eq!(engine.resume.in_quotes, in_quotes);
            assert_eq!(engine.resume.record_start, 4);
            assert!(engine.resume.retry_scan);
        }
    }
}

#[test]
fn bounded_scanner_handoff_does_not_reinterpret_a_delimiter_inside_an_open_quote() {
    let settings = ParserSettings::unheaded(Dialect::CSV, Limits::new(64, 4, 8));
    let mut engine = Engine::from_config_windowed(b"old\n", settings);
    engine.skip_records::<Dynamic>(4, 1);
    engine.seed_resume(4);
    assert!(engine.window_lacks_record::<Dynamic>(b"old\n\"a,b"));
    assert_eq!((engine.resume.field_start, engine.resume.scanned_to), (4, 8));
    assert!(engine.resume.in_quotes);
    let oversized = b"old\n\"a,bxxxxx";
    assert!(!engine.window_lacks_record::<Dynamic>(oversized));
    assert_eq!(engine.resume.field_start, 4);
    let error = engine
        .read_window_owned::<Dynamic>(oversized, false, &mut ByteRecord::new())
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 4 });
    assert_eq!(error.location().record, 1);
    assert_eq!(error.location().field, 0);
    assert_eq!(error.location().byte, 10);
    assert!(engine.failed);

    let mut at_origin = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::new(64, 4, 8)));
    at_origin.seed_resume(0);
    assert!(at_origin.window_lacks_record::<Dynamic>(b"aa,"));
    assert!(at_origin.window_lacks_record::<Dynamic>(b"aa,bbb"));
    assert_eq!((at_origin.resume.field_start, at_origin.resume.scanned_to), (3, 6),);
    assert!(!at_origin.window_lacks_record::<Dynamic>(b"aa,bbb\n"));
}

#[test]
fn scanner_dispatch_respects_backslash_recovery_without_swallowing_settled_errors() {
    let input = b"old\n\"a~qx";
    for syntax in [Syntax::Strict, Syntax::Compatible(Recovery::PERMISSIVE)] {
        let dialect = Dialect {
            escape: Escape::Backslash(b'~'),
            ..Dialect::CSV
        };
        let mut settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
        settings.syntax = syntax;
        let mut engine = Engine::from_config_windowed(input, settings);
        engine.skip_records::<Dynamic>(4, 1);
        engine.seed_resume(4);
        let compatible = matches!(syntax, Syntax::Compatible(_));
        assert_eq!(engine.window_lacks_record::<Dynamic>(input), compatible);
        assert_eq!((engine.location, engine.record_index), (4, 1));
        if compatible {
            assert_eq!((engine.resume.field_start, engine.resume.scanned_to), (4, 9));
            assert!(engine.resume.in_quotes);
            assert!(!engine.failed);
        } else {
            let error = engine
                .read_window_owned::<Dynamic>(input, false, &mut ByteRecord::new())
                .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidEscape(b'q'));
            assert_eq!(error.location().byte, 7);
            assert_eq!(error.location().record, 1);
            assert_eq!(error.location().field, 0);
            assert!(engine.failed);
        }
    }
}

#[test]
fn runtime_scanner_tracks_escape_targets_and_rejects_non_doubled_quote_pairs() {
    for (escape, record, lacks, field_start, in_quotes) in [
        (Escape::DoubleQuote, &b"\"a\"\"b"[..], true, 4, true),
        (Escape::DoubleQuote, &b"\"a\"\"\"tail"[..], false, 4, false),
        (Escape::DoubleQuote, &b"\"\"tail"[..], false, 4, false),
        (Escape::Backslash(b'~'), &b"\"a\"\"b"[..], false, 4, false),
        (Escape::Backslash(b'~'), &b"\"a~\"b"[..], true, 4, true),
        (Escape::Mysql, &b"\"a\\\"b"[..], true, 4, true),
        (Escape::Mysql, &b"ab\\,cd"[..], true, 4, false),
        (Escape::Unquoted(b'~'), &b"ab~,cd"[..], true, 4, false),
        (Escape::DoubleQuote, &b"a,  \"b\nc"[..], false, 4, false),
    ] {
        let mut input = b"old\n".to_vec();
        input.extend_from_slice(record);
        let dialect = Dialect { escape, ..Dialect::CSV };
        dialect.validate().unwrap();
        let mut engine = Engine::from_config_windowed(&input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
        engine.skip_records::<Dynamic>(4, 1);
        engine.seed_resume(4);
        let config = runtime_scan_config(&engine);
        assert_eq!(engine.window_lacks_record_runtime(&input, config), lacks, "{escape:?}: {record:?}");
        assert_eq!((engine.location, engine.record_index), (4, 1));
        if lacks {
            assert_eq!(engine.resume.scanned_to, input.len());
            assert_eq!(engine.resume.field_start, field_start);
            assert_eq!(engine.resume.in_quotes, in_quotes);
        } else if record.starts_with(b"\"") {
            let error = engine
                .read_window_owned::<Dynamic>(&input, false, &mut ByteRecord::new())
                .unwrap_err();
            let expected = if record == b"\"a\"\"b" { b'"' } else { b't' };
            assert_eq!(error.kind(), ErrorKind::UnexpectedByteAfterQuote(expected));
            assert_eq!(error.location().record, 1);
            assert_eq!(error.location().field, 0);
            assert_eq!(
                error.location().byte,
                match record {
                    b"\"a\"\"b" => 7,
                    b"\"a\"\"\"tail" => 9,
                    _ => 6,
                },
            );
        }
    }
}

#[test]
fn simple_scanner_retains_a_new_lone_closing_quote_and_recognizes_empty_records() {
    let mut engine = Engine::from_config_windowed(b"old\n", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    engine.skip_records::<Dynamic>(4, 1);
    engine.seed_resume(4);
    assert!(engine.window_lacks_record_simple(b"old\n\"abc", b',', b'"', b'\n'));
    assert_eq!(engine.resume.scanned_to, 8);
    assert!(engine.window_lacks_record_simple(b"old\n\"abcdef\"", b',', b'"', b'\n'));
    assert_eq!(engine.resume.scanned_to, 11);
    assert_eq!(engine.resume.field_start, 4);
    assert!(engine.resume.in_quotes);
    assert!(!engine.window_lacks_record_simple(b"old\n\"abcdef\"\n", b',', b'"', b'\n'));

    engine.resume = ResumeState::fresh(4);
    for record in [b"old\n\n".as_slice(), b"old\nplain\n"] {
        assert!(!engine.window_lacks_record_simple(record, b',', b'"', b'\n'));
        assert_eq!((engine.location, engine.record_index), (4, 1));
    }
}

#[cfg(any(test, feature = "multibyte"))]
#[test]
fn scanner_dispatch_resumes_unconfirmed_multibyte_ending_leads_without_losing_fields() {
    let dialect = Dialect {
        record_ending: RecordEnding::Byte(b'!'),
        ..Dialect::CSV
    }
    .tails(Tail::EMPTY, Tail::of(b"!!"))
    .unwrap();
    let mut engine = Engine::from_config_windowed(b"old\n", ParserSettings::unheaded(dialect, Limits::DEFAULT));
    engine.skip_records::<Dynamic>(4, 1);
    engine.seed_resume(4);
    for input in [b"old\na!".as_slice(), b"old\na!x,b", b"old\na!x,b!"] {
        assert!(engine.window_lacks_record::<Dynamic>(input));
        assert_eq!(engine.resume.record_start, 4);
        assert!(!engine.resume.in_quotes);
    }
    assert_eq!((engine.resume.scanned_to, engine.resume.field_start), (9, 8));
    let complete = b"old\na!x,b!!";
    assert!(!engine.window_lacks_record::<Dynamic>(complete));
    let mut output = ByteRecord::new();
    assert_eq!(
        engine.read_window_owned::<Dynamic>(complete, false, &mut output).unwrap(),
        Advance::Record,
    );
    assert_eq!(output.get(0), Some(&b"a!x"[..]));
    assert_eq!(output.get(1), Some(&b"b"[..]));
    assert_eq!(output.byte_range(), 4..complete.len());
    assert_eq!(output.index(), 1);
}

#[test]
fn positioned_window_dispatch_stages_only_when_the_reader_selected_an_eligible_format() {
    for (selected, syntax, trim, expected_staged) in [
        (false, Syntax::Strict, Whitespace::NONE, false),
        (true, Syntax::Strict, Whitespace::NONE, true),
        (true, Syntax::Compatible(Recovery::PERMISSIVE), Whitespace::NONE, false),
        (true, Syntax::Strict, Whitespace::FIELDS, false),
    ] {
        let input = b"first\n second \n";
        let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        settings.syntax = syntax;
        settings.trim = trim;
        let mut engine = Engine::from_config_windowed(input, settings);
        assert_eq!(engine.try_advance_window::<Dynamic>(input).unwrap(), Some(6));
        assert!(!engine.staged_valid);
        if selected {
            let mut output = ByteRecord::new();
            engine.read_byte_record_into::<Dynamic>(input, &mut output).unwrap();
            assert_eq!(output.get(0), Some(&b"first"[..]));
            assert!(engine.staged_form_owned);
        }
        assert_eq!(engine.try_advance_window::<Dynamic>(input).unwrap(), Some(input.len()),);
        assert_eq!(engine.staged_valid, expected_staged);
        assert_eq!((engine.cursor_start, engine.cursor_index), (6, 1));
        assert_eq!((engine.location, engine.record_index), (input.len(), 2));
        let expected = if trim == Whitespace::FIELDS {
            &b"second"[..]
        } else {
            &b" second "[..]
        };
        if expected_staged {
            assert_eq!(engine.staged_record.as_ref().unwrap().get(0), Some(expected));
        } else {
            assert_eq!(engine.spans.resolved(input).get(0), Some(expected));
        }
    }

    let malformed = b"bad\"header\nvalue\n";
    let mut engine = Engine::from_config_windowed(malformed, ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
    let error = engine.try_advance_window::<Dynamic>(malformed).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
    assert_eq!(error.location().byte, 3);
    assert_eq!(error.location().record, 0);
    assert!(!engine.headers_initialized);

    let complete = b"header\nvalue\n";
    let mut engine = Engine::from_config_windowed(complete, ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
    assert_eq!(engine.try_advance_window::<Dynamic>(complete).unwrap(), Some(complete.len()),);
    assert!(engine.headers_initialized);
    assert_eq!(engine.header_record.as_ref().unwrap().get(0), Some(&b"header"[..]),);
    assert_eq!((engine.cursor_start, engine.cursor_index), (7, 1));
    assert_eq!(engine.spans.resolved(complete).get(0), Some(&b"value"[..]));
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn batched_window_dispatch_preserves_real_quote_backoff_lines_and_clean_eof() {
    #[cfg(target_arch = "x86_64")]
    if !has_batched_x86_features() {
        return;
    }
    for windowed in [false, true] {
        let input = b"\"old\nrow\",x\nplain,,tail\n";
        let settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        let mut engine = if windowed {
            Engine::from_config_windowed(input, settings)
        } else {
            Engine::from_config(input, settings)
        };
        let first_end = 12;
        assert!(matches!(
            engine.try_advance_window_batched_delim::<Dynamic, b','>(input),
            WindowFastOutcome::Record,
        ));
        assert!(engine.borrowed_quotes > 0);
        assert!(engine.terminated);
        assert_eq!(engine.spans.resolved(input).get(0), Some(&b"old\nrow"[..]));
        assert_eq!((engine.cursor_start, engine.cursor_end), (0, first_end));
        assert_eq!(
            (engine.folded_upto, engine.folded_lines),
            if windowed { (first_end, 2) } else { (0, 0) },
        );
        if !windowed {
            engine.seek_to(first_end, 3, 1);
        }
        let quote_backoff = engine.borrowed_quotes;
        let before_fold = (engine.folded_upto, engine.folded_lines);
        assert!(matches!(
            engine.try_advance_window_batched_delim::<Dynamic, b','>(input),
            WindowFastOutcome::Record,
        ));
        assert_eq!(
            engine.spans.resolved(input).fields().collect::<Vec<_>>(),
            [b"plain".as_slice(), b"", b"tail"],
        );
        assert_eq!(engine.borrowed_quotes, quote_backoff - 1);
        assert_eq!((engine.cursor_start, engine.cursor_end), (first_end, input.len()));
        assert_eq!((engine.cursor_index, engine.record_index), (1, 2));
        assert_eq!((engine.folded_upto, engine.folded_lines), (input.len(), before_fold.1 + 1),);
        assert!(engine.terminated);
        let cursor = (engine.cursor_start, engine.cursor_end, engine.record_index);
        assert!(matches!(
            engine.try_advance_window_batched_delim::<Dynamic, b','>(input),
            WindowFastOutcome::Fallback,
        ));
        assert_eq!((engine.cursor_start, engine.cursor_end, engine.record_index), cursor);
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn batched_dispatch_distinguishes_a_short_unterminated_tail_from_a_kernel_decline() {
    #[cfg(target_arch = "x86_64")]
    if !has_batched_x86_features() {
        return;
    }
    let prefix = b"previous,long,record\n";
    for (record, short) in [(b"left,right".to_vec(), true), (vec![b'x'; 80], false)] {
        let mut input = prefix.to_vec();
        input.extend_from_slice(&record);
        let mut engine = Engine::from_config_windowed(&input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.skip_records::<Dynamic>(prefix.len(), 1);
        assert!(engine.position(&input));
        let cursor = (engine.cursor_start, engine.cursor_end, engine.cursor_index);
        let outcome = engine.try_advance_window_batched_delim::<Dynamic, b','>(&input);
        assert_eq!(matches!(outcome, WindowFastOutcome::NeedMore), short);
        assert_eq!(matches!(outcome, WindowFastOutcome::Fallback), !short);
        assert_eq!((engine.location, engine.record_index), (prefix.len(), 1));
        assert_eq!((engine.cursor_start, engine.cursor_end, engine.cursor_index), cursor);
        assert!(!engine.failed);
        assert!(!engine.terminated);
        assert_eq!(engine.resume.record_start, if short { prefix.len() } else { NO_OFFSET },);
        input.push(b'\n');
        assert!(matches!(
            engine.try_advance_window_batched_delim::<Dynamic, b','>(&input),
            WindowFastOutcome::Record,
        ));
        assert_eq!((engine.location, engine.record_index), (input.len(), 2));
        assert_eq!((engine.cursor_start, engine.cursor_end), (prefix.len(), input.len()));
        assert_eq!(
            engine.spans.resolved(&input).fields().collect::<Vec<_>>(),
            if short {
                vec![&b"left"[..], &b"right"[..]]
            } else {
                vec![record.as_slice()]
            },
        );
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn batched_plain_windows_distinguish_interior_termination_from_the_clean_edge() {
    #[cfg(target_arch = "x86_64")]
    if !has_batched_x86_features() {
        return;
    }
    let mut input = vec![b'x'; 80];
    input.extend_from_slice(b",tail\n");
    let first_end = input.len();
    input.extend_from_slice(&[b'y'; 80]);
    input.extend_from_slice(b",last\n");
    let mut engine = Engine::from_config_windowed(&input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    for (end, second) in [(first_end, false), (input.len(), true)] {
        assert!(matches!(
            engine.try_advance_window_batched_delim::<Dynamic, b','>(&input),
            WindowFastOutcome::Record,
        ));
        assert_eq!(engine.terminated, second);
        assert_eq!(engine.borrowed_quotes, 0);
        assert_eq!((engine.location, engine.record_index), (end, 1 + u64::from(second)));
        assert_eq!((engine.folded_upto, engine.folded_lines), (end, 1 + u64::from(second)));
        assert_eq!(
            engine.spans.resolved(&input).get(1),
            Some(if second { &b"last"[..] } else { &b"tail"[..] }),
        );
    }
}

#[test]
fn fast_advance_distinguishes_retained_newlines_from_skipped_blanks_in_real_dialects() {
    for (input, ending, blanks, fast, start, field) in [
        (
            &b"old!\nvalue!"[..],
            RecordEnding::Byte(b'!'),
            BlankRecords::Skip,
            false,
            4,
            &b"\nvalue"[..],
        ),
        (
            &b"old!\nvalue!"[..],
            RecordEnding::Byte(b'!'),
            BlankRecords::Preserve,
            true,
            4,
            &b"\nvalue"[..],
        ),
        (
            &b"old\n\nvalue\n"[..],
            RecordEnding::Newline,
            BlankRecords::Preserve,
            true,
            4,
            &b""[..],
        ),
        (
            &b"old!value!"[..],
            RecordEnding::Byte(b'!'),
            BlankRecords::Skip,
            true,
            4,
            &b"value"[..],
        ),
    ] {
        let dialect = Dialect {
            record_ending: ending,
            comment: Some(b'#'),
            ..Dialect::CSV
        };
        dialect.validate().unwrap();
        let mut settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
        settings.blank_records = blanks;
        let mut engine = Engine::from_config(input, settings);
        assert!(engine.advance::<Dynamic>(input).unwrap());
        assert_eq!(engine.materialize_full::<Dynamic>(input).unwrap().0, 0..4);
        assert_eq!((engine.location, engine.record_index), (4, 1));
        assert!(engine.skips_records);
        assert_eq!(engine.resume.record_start, NO_OFFSET);
        let cursor = (engine.cursor_start, engine.cursor_end, engine.cursor_index);
        assert_eq!(engine.try_advance_fast(input), fast, "{input:?}: {blanks:?}");
        if fast {
            assert_eq!((engine.cursor_start, engine.cursor_end, engine.cursor_index), (4, NO_OFFSET, 1));
        } else {
            assert_eq!((engine.cursor_start, engine.cursor_end, engine.cursor_index), cursor);
            assert!(engine.advance::<Dynamic>(input).unwrap());
        }
        assert_eq!(engine.cursor_start, start);
        assert_eq!(engine.cursor_index, 1);
        assert_eq!(engine.field::<Dynamic>(input, 0).unwrap(), Some(field));
        assert!(!engine.failed);
    }
}

#[test]
fn fast_advance_without_ignored_records_can_position_a_real_refill_checkpoint() {
    let input = b"old\nincomplete\n";
    let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    let mut output = ByteRecord::new();
    assert_eq!(
        engine.read_window_owned::<Dynamic>(&input[..4], false, &mut output).unwrap(),
        Advance::Record,
    );
    assert_eq!(
        engine.read_window_owned::<Dynamic>(&input[..6], false, &mut output).unwrap(),
        Advance::NeedMore,
    );
    assert!(!engine.skips_records);
    assert_eq!((engine.location, engine.record_index), (4, 1));
    assert_eq!(engine.resume.record_start, 4);
    assert!(engine.try_advance_fast(input));
    assert_eq!((engine.cursor_start, engine.cursor_end, engine.cursor_index), (4, NO_OFFSET, 1));
    assert_eq!((engine.location, engine.record_index), (4, 1));
    assert_eq!(engine.resume.record_start, 4);
    assert_eq!(engine.field::<Dynamic>(input, 0).unwrap(), Some(&b"incomplete"[..]));
    assert_eq!((engine.location, engine.record_index), (input.len(), 2));
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn batched_probe_boundary_preserves_the_checkpoint_and_bounds_speculative_work() {
    #[cfg(target_arch = "x86_64")]
    if !has_batched_x86_features() {
        return;
    }
    // Probe one byte below, at, and above the 32-byte short-plain dispatch cutoff.
    for len in [31, 32, 33] {
        let mut input = b"previous\n".to_vec();
        input.extend_from_slice(&vec![b'x'; len]);
        let mut engine = Engine::from_config_windowed(&input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.skip_records::<Dynamic>(9, 1);
        assert_eq!(engine.advance_window::<Dynamic>(&input, false).unwrap(), Advance::NeedMore);
        assert_eq!((engine.location, engine.record_index), (9, 1));
        assert_eq!((engine.cursor_start, engine.cursor_end), (NO_OFFSET, NO_OFFSET));
        assert!(engine.streaming_work.parse_bytes <= len);
        assert!(!engine.terminated);
        assert!(!engine.failed);
        input.push(b'\n');
        let mut output = ByteRecord::new();
        assert_eq!(
            engine.read_window_owned::<Dynamic>(&input, false, &mut output).unwrap(),
            Advance::Record,
        );
        assert_eq!(output.get(0), Some(&input[9..9 + len]));
        assert_eq!((engine.location, engine.record_index), (input.len(), 2));
    }

    let mut empty = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    assert_eq!(empty.advance_window::<Dynamic>(b"", false).unwrap(), Advance::NeedMore);
    assert_eq!((empty.location, empty.record_index), (0, 0));
    assert_eq!(empty.streaming_work.parse_attempts, 0);
}
#[test]
fn scanning_filter_checks_the_selected_column_eof_and_parse_errors() {
    let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
    settings.field_count = FieldCount::Exact(2);
    let predicate = Predicate::equals(1usize, b"yes".to_vec());
    let input = b"x,no\nx,yes\n";
    let mut engine = Engine::from_config(input, settings.clone());
    assert!(engine.skip_literal_for::<Dynamic>(&predicate).is_none());
    assert!(engine.advance_with_filter::<Dynamic>(input, &predicate).unwrap());
    assert_eq!(engine.cursor_start, 5);
    assert_eq!(engine.cursor_index, 1);
    assert_eq!(engine.field::<Dynamic>(input, 1).unwrap(), Some(b"yes".as_slice()));
    assert!(!engine.advance_with_filter::<Dynamic>(input, &predicate).unwrap());
    assert_eq!(engine.location, input.len());
    assert_eq!(engine.record_index, 2);
    assert!(!engine.failed);

    let mut empty = Engine::from_config(b"", settings.clone());
    assert!(!empty.advance_with_filter::<Dynamic>(b"", &predicate).unwrap());
    assert_eq!(empty.cursor_start, NO_OFFSET);
    assert!(!empty.failed);

    let malformed = b"x,no\nx,\"unterminated";
    let mut failed = Engine::from_config(malformed, settings);
    let error = failed.advance_with_filter::<Dynamic>(malformed, &predicate).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnterminatedQuotedField);
    assert_eq!(error.location().byte, malformed.len());
    assert_eq!(error.location().record, 1);
    assert_eq!(error.location().field, 1);
    assert!(failed.failed);
}

#[test]
fn lazy_field_preserves_a_malformed_record_error_after_a_good_record() {
    let input = b"old\nbad\"syntax\n";
    let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    assert!(engine.advance::<Dynamic>(input).unwrap());
    assert_eq!(engine.field::<Dynamic>(input, 0).unwrap(), Some(b"old".as_slice()));
    assert!(engine.advance::<Dynamic>(input).unwrap());
    assert_eq!(engine.cursor_start, 4);

    let error = engine.field::<Dynamic>(input, 0).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
    assert_eq!(error.location().byte, 7);
    assert_eq!(error.location().record, 1);
    assert_eq!(error.location().field, 0);
    assert!(engine.failed);
}

#[test]
fn literal_skip_leaves_an_unresolved_bom_header_at_its_actual_offset() {
    let input = b"\xef\xbb\xbfheader\nvalue\n";
    let mut engine = Engine::from_config(input, ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
    assert_eq!(engine.location, 3);
    assert!(!engine.headers_initialized);
    let predicate = Predicate::equals(0usize, b"value".to_vec());
    let literal = engine.skip_literal_for::<Dynamic>(&predicate).unwrap();
    let mut pending = None;
    assert_eq!(engine.skip_toward_literal(input, literal, &mut pending), 3);
    assert_eq!(engine.location, 3);
    assert_eq!(pending, None);
    assert!(!engine.headers_initialized);
    assert!(engine.advance::<Dynamic>(input).unwrap());
    assert_eq!(engine.field::<Dynamic>(input, 0).unwrap(), Some(b"value".as_slice()));
    assert_eq!(engine.cursor_index, 1);
}

#[test]
fn successive_incomplete_windows_enable_only_the_matching_resume_record() {
    let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    let mut output = ByteRecord::new();
    assert_eq!(
        engine.read_window_owned::<Dynamic>(b"abc", false, &mut output).unwrap(),
        Advance::NeedMore
    );
    assert_eq!(engine.resume.record_start, 0);
    assert!(!engine.resume.retry_scan);
    assert!(!engine.should_scan_resume(0));
    assert_eq!(
        engine.read_window_owned::<Dynamic>(b"abcd", false, &mut output).unwrap(),
        Advance::NeedMore
    );
    assert_eq!(engine.resume.record_start, 0);
    assert!(engine.resume.retry_scan);
    assert!(engine.should_scan_resume(0));

    let complete = b"abcde\nnext\n";
    assert_eq!(
        engine.read_window_owned::<Dynamic>(complete, false, &mut output).unwrap(),
        Advance::Record
    );
    assert_eq!(output.get(0), Some(b"abcde".as_slice()));
    assert_eq!(engine.location, 6);
    assert!(!engine.should_scan_resume(engine.location));
    assert_eq!(
        engine.read_window_owned::<Dynamic>(complete, false, &mut output).unwrap(),
        Advance::Record
    );
    assert_eq!(output.get(0), Some(b"next".as_slice()));
    assert_eq!(output.index(), 1);
}

#[test]
fn eager_incomplete_plain_record_rolls_back_width_and_position() {
    let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
    settings.field_count = FieldCount::MatchFirst;
    let mut engine = Engine::from_config_windowed(b"", settings);
    assert!(engine.needs_first_record_width());
    assert_eq!(
        engine.advance_window_eagerly::<Dynamic>(b"pending", false).unwrap(),
        Advance::NeedMore
    );
    assert_eq!(engine.location, 0);
    assert_eq!(engine.cursor_start, NO_OFFSET);
    assert_eq!(engine.cursor_end, NO_OFFSET);
    assert_eq!(engine.record_index, 0);
    assert_eq!(engine.expected_fields, None);
    assert!(!engine.failed);

    let complete = b"pending\nnext\n";
    assert_eq!(engine.advance_window_eagerly::<Dynamic>(complete, false).unwrap(), Advance::Record);
    assert_eq!(engine.field::<Dynamic>(complete, 0).unwrap(), Some(b"pending".as_slice()));
    assert_eq!(engine.expected_fields, Some(1));
    assert!(!engine.needs_first_record_width());
}

#[test]
fn eager_window_rewinds_edge_errors_but_propagates_settled_and_eof_errors() {
    let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    let initial = b"old\n";
    assert_eq!(engine.advance_window_eagerly::<Dynamic>(initial, false).unwrap(), Advance::Record);
    let saved = engine.cursor_state();
    assert_eq!(
        engine.advance_window_eagerly::<Dynamic>(b"old\n\"bad\"\r", false).unwrap(),
        Advance::NeedMore
    );
    assert_eq!(engine.location, saved.location);
    assert_eq!(engine.record_index, saved.record_index);
    assert_eq!(engine.cursor_start, saved.cursor_start);
    assert_eq!(engine.cursor_index, saved.cursor_index);
    assert_eq!(engine.cursor_end, saved.cursor_end);
    assert_eq!(engine.folded_upto, saved.folded_upto);
    assert_eq!(engine.folded_lines, saved.folded_lines);
    assert!(!engine.failed);

    let settled = b"old\nbad\"syntax\n";
    let error = engine.advance_window_eagerly::<Dynamic>(settled, false).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
    assert_eq!(error.location().byte, 7);
    assert_eq!(error.location().record, 1);
    assert_eq!(error.location().field, 0);
    assert!(engine.failed);

    let mut eof = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    let error = eof.advance_window_eagerly::<Dynamic>(b"bad\"syntax", true).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
    assert_eq!(error.location().byte, 3);
    assert_eq!(error.location().record, 0);
    assert_eq!(error.location().field, 0);
    assert!(eof.failed);
}

#[test]
fn window_header_readiness_distinguishes_incomplete_cached_and_failed_headers() {
    let settings = ParserSettings::headed(
        Dialect {
            comment: Some(b'#'),
            ..Dialect::CSV
        },
        Limits::DEFAULT,
    );
    let mut incomplete = Engine::from_config_windowed(b"", settings.clone());
    assert!(!incomplete.window_headers_ready(b"head").unwrap());
    assert!(!incomplete.headers_initialized);
    assert_eq!(incomplete.location, 0);
    assert_eq!(incomplete.cursor_start, NO_OFFSET);
    assert_eq!(incomplete.expected_fields, None);
    assert!(!incomplete.failed);

    let complete = b"head\nvalue\n";
    assert!(incomplete.window_headers_ready(complete).unwrap());
    assert!(incomplete.headers_initialized);
    let saved = incomplete.cursor_state();
    let work = incomplete.streaming_work;
    assert!(incomplete.window_headers_ready(complete).unwrap());
    assert_eq!(incomplete.location, saved.location);
    assert_eq!(incomplete.record_index, saved.record_index);
    assert_eq!(incomplete.cursor_start, saved.cursor_start);
    assert_eq!(incomplete.expected_fields, saved.expected_fields);
    assert_eq!(incomplete.streaming_work.parse_attempts, work.parse_attempts);
    assert_eq!(incomplete.streaming_work.parse_bytes, work.parse_bytes);

    let input = b"#x\n\"";
    let mut poisoned = Engine::from_config_windowed(input, settings.clone());
    let error = poisoned.advance_window_eagerly::<Dynamic>(input, true).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnterminatedQuotedField);
    assert!(poisoned.failed);
    assert!(!poisoned.headers_initialized);
    assert_eq!(poisoned.location, 3);
    let work = poisoned.streaming_work;
    assert!(poisoned.window_headers_ready(input).unwrap());
    assert!(poisoned.failed);
    assert_eq!(poisoned.location, 3);
    assert!(!poisoned.headers_initialized);
    assert_eq!(poisoned.streaming_work.parse_attempts, work.parse_attempts);

    let mut malformed = Engine::from_config_windowed(b"", settings);
    let error = malformed.window_headers_ready(b"bad\"syntax\nvalue\n").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
    assert_eq!(error.location().byte, 3);
    assert_eq!(error.location().record, 0);
    assert_eq!(error.location().field, 0);
    assert!(malformed.failed);
}

#[test]
fn resetting_real_staged_storage_clears_validity_and_ending_but_keeps_reader_form() {
    let input = b"old\n";
    for owned_form in [false, true] {
        let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        let mut output = ByteRecord::new();
        assert!(engine.advance::<Dynamic>(input).unwrap());
        if owned_form {
            assert_eq!(engine.materialize_full::<Dynamic>(input).unwrap().0, 0..4);
            engine.read_byte_record_into::<Dynamic>(input, &mut output).unwrap();
            assert_eq!(output.get(0), Some(b"old".as_slice()));
            assert!(engine.staged_form_owned);
        } else {
            assert_eq!(engine.stage_owned::<Dynamic>(input).unwrap(), 4);
            assert!(engine.staged_valid);
        }
        assert!(engine.terminated);

        engine.reset_position(9, 8);
        assert!(!engine.staged_valid);
        assert!(!engine.terminated);
        assert_eq!(engine.staged_form_owned, owned_form);
        assert_eq!(engine.location, 0);
        assert_eq!(engine.cursor_start, NO_OFFSET);
        assert_eq!(engine.record_index, 8);
        assert_eq!(
            engine.read_window_owned::<Dynamic>(b"new\n", false, &mut output).unwrap(),
            Advance::Record
        );
        assert_eq!(output.get(0), Some(b"new".as_slice()));
        assert_eq!(output.index(), 8);
    }
}

#[test]
fn staging_an_unterminated_next_record_clears_the_previous_ending() {
    let input = b"old\nnew";
    let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    assert!(engine.advance::<Dynamic>(input).unwrap());
    assert_eq!(engine.stage_owned::<Dynamic>(&input[..4]).unwrap(), 4);
    assert!(engine.terminated);
    assert!(engine.advance::<Dynamic>(input).unwrap());
    assert_eq!(engine.cursor_start, 4);
    assert_eq!(engine.stage_owned::<Dynamic>(input).unwrap(), 7);
    assert!(!engine.terminated);
    assert!(!engine.window_settled(input, 7));
    assert_eq!(engine.staged_record.as_ref().unwrap().get(0), Some(b"new".as_slice()));
}

#[cfg(all(any(test, feature = "std"), any(test, feature = "index")))]
#[test]
fn seeking_to_an_earlier_boundary_reanchors_a_nonzero_plain_fold() {
    let input = b"first\nsecond\nthird\n";
    let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    assert_eq!(engine.try_advance_window::<Dynamic>(input).unwrap(), Some(6));
    assert_eq!(engine.try_advance_window::<Dynamic>(input).unwrap(), Some(13));
    assert_eq!(engine.folded_upto, 13);
    assert_eq!(engine.folded_lines, 2);
    engine.seek_within_window(0, 1, 0);
    assert_eq!(engine.folded_upto, 0);
    assert_eq!(engine.folded_lines, 0);
    assert_eq!(engine.line_base, 1);
    assert_eq!(engine.try_advance_window::<Dynamic>(input).unwrap(), Some(6));
    assert_eq!(engine.folded_upto, 6);
    assert_eq!(engine.folded_lines, 1);
    assert_eq!(engine.cursor_index, 0);
    assert_eq!(engine.field::<Dynamic>(input, 0).unwrap(), Some(b"first".as_slice()));
}

#[test]
fn compatible_tsv_window_scan_treats_tab_after_quote_as_delimiter() {
    let mut settings = ParserSettings::unheaded(Dialect::TSV, Limits::DEFAULT);
    settings.syntax = Syntax::Compatible(Recovery::PERMISSIVE);
    let mut engine = Engine::from_config_windowed(b"", settings);
    engine.resume = ResumeState::fresh(0);
    let input = b"\"a\" \tb";
    assert!(engine.window_lacks_record::<Dynamic>(input));
    assert_eq!(engine.resume.scanned_to, input.len());
    assert_eq!(engine.resume.field_start, 5);
    assert!(!engine.resume.in_quotes);
}

#[test]
fn bom_detection_never_rewinds_a_reader_after_a_materialized_record() {
    let input = b"\xef\xbb\xbffirst\nnext\n";
    let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    assert_eq!(engine.location, 3);
    assert!(engine.advance::<Dynamic>(input).unwrap());
    assert_eq!(engine.field::<Dynamic>(input, 0).unwrap(), Some(b"first".as_slice()));
    assert_eq!(engine.location, 9);
    engine.skip_detected_bom(input);
    assert_eq!(engine.location, 9);
    assert!(engine.advance::<Dynamic>(input).unwrap());
    assert_eq!(engine.field::<Dynamic>(input, 0).unwrap(), Some(b"next".as_slice()));
    assert_eq!(engine.cursor_index, 1);
}

#[test]
fn window_advances_commit_complete_headers_before_retrying_incomplete_data() {
    for mode in 0..3 {
        let advance = |engine: &mut Engine, input: &[u8]| match mode {
            0 => engine.advance_window::<Dynamic>(input, false),
            1 => engine.advance_window_lazily::<Dynamic>(input, false),
            _ => engine.advance_window_eagerly::<Dynamic>(input, false),
        };
        let mut settings = ParserSettings::headed(Dialect::CSV, Limits::DEFAULT);
        settings.field_count = FieldCount::MatchFirst;
        if mode == 2 {
            settings.blank_records = BlankRecords::Skip;
        }
        let mut engine = Engine::from_config_windowed(b"", settings);
        assert_eq!(advance(&mut engine, b"head").unwrap(), Advance::NeedMore);
        assert!(!engine.headers_initialized);
        assert_eq!(engine.location, 0);
        assert_eq!(advance(&mut engine, b"head\npending").unwrap(), Advance::NeedMore);
        assert!(engine.headers_initialized);
        assert_eq!(engine.header_record.as_ref().unwrap().get(0), Some(b"head".as_slice()));
        assert_eq!(engine.location, 5);
        assert_eq!(engine.record_index, 1);
        assert_eq!(engine.cursor_start, NO_OFFSET);
        assert_eq!(engine.expected_fields, Some(1));
        assert!(!engine.failed);

        let complete = b"head\npending\nnext\n";
        assert_eq!(advance(&mut engine, complete).unwrap(), Advance::Record);
        assert_eq!(engine.cursor_start, 5);
        assert_eq!(engine.cursor_index, 1);
        assert_eq!(engine.field::<Dynamic>(complete, 0).unwrap(), Some(b"pending".as_slice()));
        assert_eq!(advance(&mut engine, complete).unwrap(), Advance::Record);
        assert_eq!(engine.field::<Dynamic>(complete, 0).unwrap(), Some(b"next".as_slice()));
        assert_eq!(engine.cursor_index, 2);
    }
}

#[test]
fn short_window_views_never_include_the_record_ending_in_the_last_field() {
    for (input, expected) in [
        (b"left,right\n".as_slice(), b"right".as_slice()),
        (b"left,right\r\n".as_slice(), b"right".as_slice()),
        (b"left,\n".as_slice(), b"".as_slice()),
    ] {
        for lazy in [false, true] {
            let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
            let outcome = if lazy {
                engine.advance_window_lazily::<Dynamic>(input, false)
            } else {
                engine.advance_window::<Dynamic>(input, false)
            };
            assert_eq!(outcome.unwrap(), Advance::Record);
            assert_eq!(engine.field::<Dynamic>(input, 0).unwrap(), Some(b"left".as_slice()));
            assert_eq!(engine.field::<Dynamic>(input, 1).unwrap(), Some(expected));
            assert_eq!(engine.field::<Dynamic>(input, 2).unwrap(), None);
            assert_eq!(engine.cursor_end, input.len());
            assert_eq!(engine.location, input.len());
            assert_eq!(engine.record_index, 1);
        }
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn owned_reader_form_declines_unavailable_fast_staging_without_parsing_spans() {
    let input = b"first\nsecond\n";
    let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    assert_eq!(engine.try_advance_window::<Dynamic>(input).unwrap(), Some(6));
    let mut output = ByteRecord::new();
    engine.read_byte_record_into::<Dynamic>(input, &mut output).unwrap();
    assert_eq!(output.get(0), Some(b"first".as_slice()));
    assert!(engine.staged_form_owned);
    assert!(engine.staged_record.is_none());
    let saved = engine.cursor_state();
    let work = engine.streaming_work;
    assert!(matches!(
        engine.try_advance_window_fast::<Dynamic>(input),
        WindowFastOutcome::Fallback
    ));
    assert_eq!(engine.location, saved.location);
    assert_eq!(engine.record_index, saved.record_index);
    assert_eq!(engine.cursor_start, saved.cursor_start);
    assert_eq!(engine.cursor_end, saved.cursor_end);
    assert_eq!(engine.cursor_index, saved.cursor_index);
    assert_eq!(engine.streaming_work.parse_attempts, work.parse_attempts);
    assert_eq!(engine.streaming_work.parse_bytes, work.parse_bytes);
    assert!(engine.staged_record.is_none());
    assert!(!engine.staged_valid);

    assert_eq!(engine.advance_window::<Dynamic>(input, false).unwrap(), Advance::Record);
    assert!(engine.staged_valid);
    assert_eq!(engine.staged_record.as_ref().unwrap().get(0), Some(b"second".as_slice()));
    assert_eq!(engine.cursor_start, 6);
    assert_eq!(engine.cursor_index, 1);
    assert_eq!(engine.cursor_end, input.len());
}

#[test]
fn text_window_settles_an_error_one_byte_beyond_the_retry_boundary() {
    let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    let mut output = TextRecord::new();
    assert_eq!(
        engine.read_window_text::<Dynamic>(b"\"a\"\r", false, &mut output).unwrap(),
        Advance::NeedMore
    );
    assert_eq!(engine.location, 0);
    assert_eq!(engine.record_index, 0);
    assert_eq!(engine.cursor_start, NO_OFFSET);
    assert!(!engine.failed);

    let settled = b"\"a\"\rx";
    let error = engine.read_window_text::<Dynamic>(settled, false, &mut output).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnexpectedByteAfterQuote(b'\r'));
    assert_eq!(error.location().byte, 3);
    assert_eq!(error.location().record, 0);
    assert_eq!(error.location().field, 0);
    assert!(engine.failed);
    let error = engine.read_window_text::<Dynamic>(settled, true, &mut output).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ParserFailed);
}

#[test]
fn non_eof_owned_reads_at_the_window_end_do_not_parse_an_unpositioned_record() {
    for input in [b"".as_slice(), b"first\n".as_slice()] {
        let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        let mut output = ByteRecord::new();
        if !input.is_empty() {
            assert_eq!(
                engine.read_window_owned::<Dynamic>(input, false, &mut output).unwrap(),
                Advance::Record
            );
            assert_eq!(output.get(0), Some(b"first".as_slice()));
        }
        let index = engine.record_index;
        let work = engine.streaming_work;
        assert_eq!(
            engine.read_window_owned::<Dynamic>(input, false, &mut output).unwrap(),
            Advance::NeedMore
        );
        assert_eq!(engine.location, input.len());
        assert_eq!(engine.record_index, index);
        assert_eq!(engine.cursor_start, NO_OFFSET);
        assert_eq!(engine.cursor_end, NO_OFFSET);
        assert_eq!(engine.streaming_work.parse_attempts, work.parse_attempts);
        assert_eq!(engine.streaming_work.parse_bytes, work.parse_bytes);
        assert!(!engine.failed);
        assert_eq!(
            engine.read_window_owned::<Dynamic>(input, true, &mut output).unwrap(),
            Advance::Done
        );
    }
}

#[test]
fn chunk_window_errors_use_the_actual_separator_lookahead_boundary() {
    let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    assert_eq!(engine.advance_window::<Dynamic>(b"\"a\"\r", false).unwrap(), Advance::NeedMore);
    assert_eq!(engine.location, 0);
    assert_eq!(engine.record_index, 0);
    assert_eq!(engine.cursor_start, NO_OFFSET);
    assert!(!engine.failed);

    let error = engine.advance_window::<Dynamic>(b"\"a\"\rx", false).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnexpectedByteAfterQuote(b'\r'));
    assert_eq!(error.location().byte, 3);
    assert_eq!(error.location().record, 0);
    assert_eq!(error.location().field, 0);
    assert!(engine.failed);
}

#[test]
fn cor12_settled_width_error_at_window_edge_fails_immediately() {
    let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
    settings.field_count = FieldCount::Exact(2);
    let mut engine = Engine::from_config_windowed(b"", settings);
    let mut output = ByteRecord::new();
    let error = engine
        .read_window_owned::<Dynamic>(b"only_one\n", false, &mut output)
        .expect_err("terminated width error at window edge must settle immediately");
    assert_eq!(error.kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 1 });
    assert!(engine.failed);
}

#[test]
fn cor21_unexpected_quote_at_window_edge_fails_immediately() {
    let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    let error = engine
        .advance_window::<Dynamic>(b"a\"", false)
        .expect_err("strict UnexpectedQuote at window edge must settle immediately");
    assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
    assert_eq!(error.location().byte, 1);
    assert!(engine.failed);
}

#[test]
fn text_windows_report_irreparable_or_record_terminated_utf8_errors() {
    for input in [b"\xff".as_slice(), b"\xe2\n".as_slice(), b"\xe2\nnext\n".as_slice()] {
        let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        let mut output = TextRecord::new();
        let error = engine.read_window_text::<Dynamic>(input, false, &mut output).unwrap_err();
        let ErrorKind::InvalidUtf8(utf8) = error.kind() else {
            panic!("expected the original field UTF-8 error");
        };
        assert_eq!(utf8.error_len().is_none(), input[0] == b'\xe2');
        assert_eq!(error.location().byte, 0);
        assert_eq!(error.location().record, 0);
        assert_eq!(error.location().field, 0);
        assert!(!engine.failed);
        if input.ends_with(b"next\n") {
            assert_eq!(
                engine.read_window_text::<Dynamic>(input, false, &mut output).unwrap(),
                Advance::Record
            );
            assert_eq!(output.get(0), Some("next"));
            assert_eq!(output.index(), 1);
            assert_eq!(output.byte_range(), 2..input.len());
        }
    }
}

#[test]
fn resumed_scanners_honor_unquoted_quote_and_post_quote_whitespace_recovery() {
    for (recovery, first, retry, partial, complete, field, tail, field_start) in [
        (
            Recovery::UNQUOTED_QUOTES,
            b"ab".as_slice(),
            b"abc".as_slice(),
            b"abc\"tail".as_slice(),
            b"abc\"tail\n".as_slice(),
            b"abc\"tail".as_slice(),
            None,
            0,
        ),
        (
            Recovery::TRAILING_WHITESPACE_AFTER_QUOTE,
            b"\"v".as_slice(),
            b"\"va".as_slice(),
            b"\"value\"  ,tail".as_slice(),
            b"\"value\"  ,tail\n".as_slice(),
            b"value".as_slice(),
            Some(b"tail".as_slice()),
            10,
        ),
    ] {
        let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        settings.syntax = Syntax::Compatible(Recovery::QUOTING.union(recovery));
        let mut engine = Engine::from_config_windowed(b"", settings);
        let mut output = ByteRecord::new();
        for input in [first, retry] {
            assert_eq!(
                engine.read_window_owned::<Dynamic>(input, false, &mut output).unwrap(),
                Advance::NeedMore
            );
            assert_eq!(engine.location, 0);
            assert!(!engine.failed);
        }
        assert_eq!(engine.resume.record_start, 0);
        assert!(engine.resume.retry_scan);
        assert!(engine.window_lacks_record::<Dynamic>(partial));
        assert_eq!(engine.resume.scanned_to, partial.len());
        assert_eq!(engine.resume.field_start, field_start);
        assert!(!engine.resume.in_quotes);
        assert_eq!(engine.location, 0);
        assert_eq!(engine.record_index, 0);
        assert!(!engine.failed);

        assert_eq!(
            engine.read_window_owned::<Dynamic>(complete, false, &mut output).unwrap(),
            Advance::Record
        );
        assert_eq!(output.get(0), Some(field));
        assert_eq!(output.get(1), tail);
        assert_eq!(output.byte_range(), 0..complete.len());
        assert_eq!(output.index(), 0);
        assert_eq!(engine.record_index, 1);
        assert!(!engine.failed);
    }
}

#[test]
fn consumed_data_checkpoint_is_discarded_when_compaction_drops_its_record_start() {
    let input = b"left,right\nnext,row\n";
    let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
    settings.syntax = Syntax::Compatible(Recovery::QUOTING.union(Recovery::UNQUOTED_QUOTES));
    let mut engine = Engine::from_config_windowed(b"", settings);
    let mut output = ByteRecord::new();
    for end in [4, 5, 10] {
        assert_eq!(
            engine.read_window_owned::<Dynamic>(&input[..end], false, &mut output).unwrap(),
            Advance::NeedMore
        );
    }
    assert_eq!(engine.resume.record_start, 0);
    assert_eq!(engine.resume.scanned_to, 10);
    assert_eq!(engine.resume.field_start, 5);
    assert_eq!(
        engine.read_window_owned::<Dynamic>(input, false, &mut output).unwrap(),
        Advance::Record
    );
    assert_eq!(output.get(0), Some(b"left".as_slice()));
    assert_eq!(output.get(1), Some(b"right".as_slice()));
    assert_eq!(engine.location, 11);
    assert_eq!(engine.cursor_start, NO_OFFSET);
    assert!(!engine.resume.ignored);
    assert_eq!(engine.resume.record_start, 0);
    assert_eq!(engine.resume.scanned_to, 10);
    assert_eq!(engine.resume.field_start, 5);
    assert!(engine.window_anchor() >= 3);

    engine.shift_window(input, 3);
    assert_eq!(engine.location, 8);
    assert_eq!(engine.resume.record_start, NO_OFFSET);
    assert!(!engine.resume.ignored);
    assert_eq!(
        engine.read_window_owned::<Dynamic>(&input[3..], false, &mut output).unwrap(),
        Advance::Record
    );
    assert_eq!(output.get(0), Some(b"next".as_slice()));
    assert_eq!(output.get(1), Some(b"row".as_slice()));
    assert_eq!(output.index(), 1);
    assert_eq!(output.byte_range(), 8..input.len() - 3);
    assert!(!engine.failed);
}

#[test]
fn window_headers_apply_header_only_trimming_without_trimming_data() {
    let input = b" left , right \n value , tail \n";
    let mut settings = ParserSettings::headed(Dialect::CSV, Limits::DEFAULT);
    settings.trim = Whitespace::HEADERS;
    let mut engine = Engine::from_config_windowed(input, settings);
    assert_eq!(engine.advance_window::<Dynamic>(input, false).unwrap(), Advance::Record);
    let headers = engine.header_record.as_ref().unwrap();
    assert_eq!(headers.get(0), Some(b"left".as_slice()));
    assert_eq!(headers.get(1), Some(b"right".as_slice()));
    assert_eq!(headers.len(), 2);
    assert!(engine.headers_initialized);
    assert_eq!(engine.field::<Dynamic>(input, 0).unwrap(), Some(b" value ".as_slice()));
    assert_eq!(engine.field::<Dynamic>(input, 1).unwrap(), Some(b" tail ".as_slice()));
    assert_eq!(engine.cursor_start, 15);
    assert_eq!(engine.cursor_index, 1);
    assert!(!engine.failed);
}

#[test]
fn bounded_resume_does_not_rescan_a_field_after_runtime_located_its_start() {
    let input = b"abcdefghijklmno,abcd\nnext,row\n";
    let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::new(64, 16, 8)));
    let mut output = ByteRecord::new();
    for end in [3, 15, 16] {
        assert_eq!(
            engine.read_window_owned::<Dynamic>(&input[..end], false, &mut output).unwrap(),
            Advance::NeedMore
        );
    }

    assert_eq!(engine.resume.record_start, 0);
    assert_eq!(engine.resume.scanned_to, 16);
    assert_eq!(engine.resume.field_start, 0);
    let work = engine.streaming_work.resume_bytes;
    assert_eq!(
        engine.read_window_owned::<Dynamic>(&input[..18], false, &mut output).unwrap(),
        Advance::NeedMore
    );
    assert_eq!(engine.streaming_work.resume_bytes - work, (18 - 16) + 1);
    assert_eq!(engine.resume.scanned_to, 18);
    assert_eq!(engine.resume.field_start, 16);
    let work = engine.streaming_work.resume_bytes;
    assert_eq!(
        engine.read_window_owned::<Dynamic>(&input[..19], false, &mut output).unwrap(),
        Advance::NeedMore
    );
    assert_eq!(engine.streaming_work.resume_bytes - work, 19 - 18);
    assert_eq!(engine.resume.scanned_to, 19);
    assert_eq!(engine.resume.field_start, 16);
    assert_eq!(engine.location, 0);
    assert!(!engine.failed);

    assert_eq!(
        engine.read_window_owned::<Dynamic>(input, false, &mut output).unwrap(),
        Advance::Record
    );
    assert_eq!(output.get(0), Some(b"abcdefghijklmno".as_slice()));
    assert_eq!(output.get(1), Some(b"abcd".as_slice()));
    assert_eq!(output.index(), 0);
    assert_eq!(
        engine.read_window_owned::<Dynamic>(input, false, &mut output).unwrap(),
        Advance::Record
    );
    assert_eq!(output.get(0), Some(b"next".as_slice()));
    assert_eq!(output.get(1), Some(b"row".as_slice()));
    assert_eq!(output.index(), 1);
    assert!(!engine.failed);
}

#[test]
fn literal_filter_skips_wide_nonmatching_records_without_retaining_their_spans() {
    let target = b"TARGET\n";
    let predicate = Predicate::equals(0usize, b"TARGET".to_vec());
    let settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
    let mut control = Engine::from_config(target, settings.clone());
    assert!(control.advance_with_filter::<Dynamic>(target, &predicate).unwrap());
    assert_eq!(control.field::<Dynamic>(target, 0).unwrap(), Some(b"TARGET".as_slice()));
    let target_capacity = control.spans.capacity();

    let mut input = b"x,".repeat(256);
    input.extend_from_slice(b"x\n");
    let target_start = input.len();
    input.extend_from_slice(target);
    let mut engine = Engine::from_config(&input, settings);
    assert!(engine.advance_with_filter::<Dynamic>(&input, &predicate).unwrap());
    assert_eq!(engine.cursor_start, target_start);
    assert_eq!(engine.cursor_index, 1);
    assert_eq!(engine.field::<Dynamic>(&input, 0).unwrap(), Some(b"TARGET".as_slice()));
    assert!(
        engine.spans.capacity() <= target_capacity,
        "literal filtering must not allocate spans for a skipped wide record"
    );
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn window_quoted_probes_are_reserved_for_quote_declines() {
    for (input, complete, expected_probes) in [(&[b'a'; 32][..], false, 0), (b"\"a\"\n".as_slice(), true, 1)] {
        let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        assert_eq!(
            engine.advance_window::<Dynamic>(input, false).unwrap(),
            if complete { Advance::Record } else { Advance::NeedMore }
        );
        assert_eq!(engine.streaming_work.quoted_probes, expected_probes);
        if complete {
            assert_eq!(engine.field::<Dynamic>(input, 0).unwrap(), Some(b"a".as_slice()));
        } else {
            assert_eq!(engine.location, 0);
            assert_eq!(engine.record_index, 0);
        }
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn deferred_plain_windows_seed_progress_shared_with_quoted_deferrals() {
    let input = b"abcd\n";
    let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    for len in [1, 2] {
        assert_eq!(engine.advance_window::<Dynamic>(&input[..len], false).unwrap(), Advance::NeedMore);
    }
    assert_eq!(engine.resume.record_start, 0);
    assert!(engine.resume.retry_scan);
    let attempts = engine.streaming_work.parse_attempts;
    for len in [3, 4] {
        let scanned = engine.streaming_work.resume_bytes;
        let previous_end = engine.resume.scanned_to;
        assert_eq!(engine.advance_window::<Dynamic>(&input[..len], false).unwrap(), Advance::NeedMore);
        assert_eq!(engine.resume.scanned_to, len);
        assert_eq!(engine.streaming_work.parse_attempts, attempts);
        assert_eq!(engine.streaming_work.resume_bytes - scanned, len - previous_end);
    }
    assert_eq!(engine.advance_window::<Dynamic>(input, false).unwrap(), Advance::Record);
    assert_eq!(engine.field::<Dynamic>(input, 0).unwrap(), Some(b"abcd".as_slice()));
    assert_eq!(engine.cursor_index, 0);
    assert_eq!(engine.location, input.len());
}

#[test]
fn non_ascii_record_ending_settles_an_incomplete_utf8_field() {
    let input = b"\xe2\xffok\xff";
    let dialect = Dialect {
        record_ending: RecordEnding::Byte(0xff),
        ..Dialect::CSV
    };
    let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(dialect, Limits::DEFAULT));
    let mut output = TextRecord::new();
    let error = engine.read_window_text::<Dynamic>(input, false, &mut output).unwrap_err();
    let ErrorKind::InvalidUtf8(utf8) = error.kind() else {
        panic!("expected the original incomplete field UTF-8 error");
    };
    assert!(utf8.error_len().is_none());
    assert_eq!(error.location().byte, 0);
    assert_eq!(error.location().record, 0);
    assert_eq!(error.location().field, 0);
    assert_eq!(engine.location, 2);
    assert!(!engine.failed);
    assert_eq!(
        engine.read_window_text::<Dynamic>(input, false, &mut output).unwrap(),
        Advance::Record
    );
    assert_eq!(output.get(0), Some("ok"));
    assert_eq!(output.index(), 1);
    assert_eq!(output.byte_range(), 2..input.len());
}

#[cfg(target_arch = "x86_64")]
#[test]
fn coordinate_changes_invalidate_naturally_populated_plain_mask_certifications() {
    if !has_batched_x86_features() {
        return;
    }
    let input = b"a,b\n".repeat(128);
    for change in ["chunk_restore", "restore", "seek", "reset", "shift"] {
        let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        settings.nulls = Nulls::PostgresCsv;
        let mut engine = Engine::from_config_windowed(&input, settings);
        assert_eq!(engine.advance_window::<Dynamic>(&input, false).unwrap(), Advance::Record);
        assert!(engine.plain_mask_cache.certified_no_empty_fields_end(0, 4));
        match change {
            "chunk_restore" => {
                let saved = engine.chunk_cursor_state();
                assert_eq!(engine.advance_window::<Dynamic>(&input, false).unwrap(), Advance::Record);
                engine.restore_chunk_cursor(saved);
            }
            "restore" => {
                let saved = engine.cursor_state();
                assert_eq!(engine.advance_window::<Dynamic>(&input, false).unwrap(), Advance::Record);
                engine.restore_cursor(saved);
            }
            "seek" => engine.seek_to_exact(0, 1, 0),
            "reset" => engine.reset_position(1, 0),
            "shift" => {
                engine.release_positioned_record();
                assert_eq!(engine.window_anchor(), 4);
                engine.shift_window(&input, 4);
            }
            _ => unreachable!(),
        }
        assert!(
            !engine.plain_mask_cache.certified_no_empty_fields_end(0, 4),
            "{change} must discard certifications from the prior coordinate epoch"
        );
    }
}
