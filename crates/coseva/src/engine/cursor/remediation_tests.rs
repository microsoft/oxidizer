// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;
use crate::config::{Dialect, Limits, ParserSettings, Recovery};
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use crate::format::FormatKind;

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn plain_candidate_filter_requires_each_kernel_safety_precondition_and_a_complete_probe() {
    #[cfg(target_arch = "x86_64")]
    if !crate::search::avx2_available()
        || !crate::search::bmi1_available()
        || !crate::search::bmi2_available()
        || !crate::search::popcnt_available()
    {
        return;
    }
    let probe = borrowed_parser::DEFAULT_BORROWED_PROBE;
    let input = vec![b'x'; probe + 4];
    for (case, expected) in [
        ("ready", true),
        ("poisoned", false),
        ("general", false),
        ("delimiter", false),
        ("quote_backoff", false),
        ("eof", false),
        ("past_eof", false),
        ("short_probe", false),
        ("exact_probe", true),
        ("long_probe", true),
    ] {
        let dialect = if case == "delimiter" { Dialect::TSV } else { Dialect::CSV };
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
        match case {
            "poisoned" => engine.failed = true,
            "general" => engine.owned_parser = None,
            "quote_backoff" => engine.borrowed_quotes = 1,
            "eof" => engine.location = input.len(),
            "past_eof" => engine.location = input.len() + 1,
            "short_probe" => engine.location = input.len() - probe + 1,
            "exact_probe" => engine.location = input.len() - probe,
            "long_probe" => engine.location = input.len() - probe - 1,
            _ => {}
        }
        assert_eq!(engine.can_filter_plain_candidate::<Dynamic>(&input), expected, "{case}");
    }
}

fn check_growing_window(dialect: Dialect, syntax: Syntax, record: &[u8], skip_space: bool) {
    let mut input = b"old\n".to_vec();
    input.extend_from_slice(record);
    for incremental in [false, true] {
        let mut settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
        settings.syntax = syntax;
        settings.skip_initial_space = skip_space;
        let mut scan = Engine::from_config_windowed(&input, settings);
        scan.location = 4;
        scan.resume = ResumeState::fresh(4);
        for len in 1..=record.len() {
            if !incremental {
                scan.resume = ResumeState::fresh(4);
            }
            assert_eq!(
                scan.window_lacks_record::<Dynamic>(&input[..4 + len]),
                len < record.len(),
                "record={record:?}, prefix={len}, incremental={incremental}"
            );
            assert_eq!(scan.location, 4);
            assert_eq!(scan.resume.record_start, 4);
            assert!(scan.resume.scanned_to <= 4 + len);
        }
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn window_dispatch_commits_long_plain_and_quoted_rows_with_each_null_policy() {
    #[cfg(target_arch = "x86_64")]
    if !crate::search::avx2_available() || !crate::search::bmi1_available() || !crate::search::popcnt_available() {
        return;
    }
    let plain = [vec![b'x'; 40], b",,\\N,tail\n".to_vec()].concat();
    let quoted = [b"\"x\n".to_vec(), vec![b'x'; 40], b"\",,\\N,tail\n".to_vec()].concat();
    for (record, quoted_record) in [(&plain, false), (&quoted, true)] {
        for nulls in [Nulls::None, Nulls::PostgresCsv, Nulls::Mysql] {
            for quoted_prefix in [false, true] {
                let mut input = if quoted_prefix { b"\"old\"\n".to_vec() } else { b"old\n".to_vec() };
                let start = input.len();
                input.extend_from_slice(record);
                let end = input.len();
                input.extend_from_slice(b"following\n");
                let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
                settings.nulls = nulls;
                let mut scan = Engine::from_config_windowed(&input, settings);
                if nulls == Nulls::Mysql {
                    assert!(scan.owned_parser.is_none());
                    assert!(!scan.borrowed_fast_nulls);
                    assert!(matches!(
                        scan.try_advance_window_fast::<Dynamic>(&input),
                        WindowFastOutcome::Fallback
                    ));
                }
                assert_eq!(scan.advance_window::<Dynamic>(&input, false).unwrap(), Advance::Record);
                assert_eq!(scan.field::<Dynamic>(&input, 0).unwrap(), Some(b"old".as_slice()));
                assert_eq!(scan.advance_window::<Dynamic>(&input, false).unwrap(), Advance::Record);
                let fields = scan.spans.resolved(&input);
                let expected_first = if quoted_record {
                    [&b"x\n"[..], &[b'x'; 40]].concat()
                } else {
                    vec![b'x'; 40]
                };
                assert_eq!(
                    fields.fields().collect::<Vec<_>>(),
                    [
                        expected_first.as_slice(),
                        b"",
                        if nulls == Nulls::Mysql { b"" } else { b"\\N" },
                        b"tail",
                    ]
                );
                assert_eq!(fields.is_null(1), Some(nulls == Nulls::PostgresCsv));
                assert_eq!(fields.is_null(2), Some(nulls == Nulls::Mysql));
                assert_eq!((scan.cursor_start, scan.cursor_end), (start, end));
                assert_eq!((scan.location, scan.record_index), (end, 2));
                assert_eq!(scan.cursor_index, 1);
                assert_eq!(scan.location(&input).line, 3 + u64::from(quoted_record));
                assert!(!scan.staged_valid);
            }
        }
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn batched_windows_distinguish_incomplete_quotes_from_invalid_quote_tails() {
    #[cfg(target_arch = "x86_64")]
    if !crate::search::avx2_available() || !crate::search::popcnt_available() {
        return;
    }
    for (record, needs_more) in [(b"\"unterminated".as_slice(), true), (b"\"closed\"junk\n", false)] {
        #[cfg(target_arch = "x86_64")]
        let needs_more = needs_more && crate::search::pclmulqdq_available();
        #[cfg(not(target_arch = "x86_64"))]
        let needs_more = {
            let _ = needs_more;
            false
        };
        let mut input = b"old\n".to_vec();
        input.extend_from_slice(record);
        let mut scan = engine(&input);
        scan.cursor_start = 0;
        scan.cursor_end = 4;
        let outcome = scan.try_advance_window_batched_delim::<Dynamic, b','>(&input);
        assert_eq!(matches!(outcome, WindowFastOutcome::NeedMore), needs_more);
        assert_eq!(matches!(outcome, WindowFastOutcome::Fallback), !needs_more);
        assert_eq!((scan.location, scan.record_index), (4, 9));
        assert_eq!((scan.cursor_start, scan.cursor_end), (0, 4));
        if needs_more {
            assert_eq!(scan.resume.record_start, 4);
            assert!(!scan.should_scan_resume(4));
            assert!(matches!(
                scan.try_advance_window_batched_delim::<Dynamic, b','>(&input),
                WindowFastOutcome::NeedMore
            ));
            assert!(scan.should_scan_resume(4));
        }
    }
}

#[test]
fn completeness_scans_resume_across_every_quote_escape_and_field_boundary() {
    for record in [
        b"a,b\n".as_slice(),
        b"\"a\",\"b\"\n",
        b"\"a\"\"b\",tail\n",
        b"\"a\nb\",tail\n",
        b"a,\"b\"\"c\"\n",
        b"\"\",,\"\"\n",
    ] {
        check_growing_window(Dialect::CSV, Syntax::Strict, record, false);
    }
    let mut backslash = Dialect::CSV;
    backslash.escape = Escape::Backslash(b'\\');
    for record in [b"\"a\\\"b\",tail\n".as_slice(), b"\"a\\\\b\",\"c\nx\"\n"] {
        check_growing_window(backslash, Syntax::Strict, record, false);
    }
    check_growing_window(Dialect::CSV, Syntax::Strict, b"a,  \"b\nc\",tail\n", true);
}

#[test]
fn completeness_scans_handoff_errors_and_over_limit_windows_to_the_parser() {
    for (record, syntax) in [
        (b"unquoted\"bad".as_slice(), Syntax::Strict),
        (b"\"closed\"bad", Syntax::Strict),
        (b"\"closed\"  ", Syntax::Compatible(Recovery::default())),
        (b"\"closed\"  x", Syntax::Compatible(Recovery::default())),
    ] {
        let mut input = b"old\n".to_vec();
        input.extend_from_slice(record);
        let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        settings.syntax = syntax;
        let mut scan = Engine::from_config_windowed(&input, settings);
        scan.location = 4;
        scan.resume = ResumeState::fresh(4);
        assert!(!scan.window_lacks_record::<Dynamic>(&input), "{record:?}");
    }
    let input = b"old\nabcdefgh";
    for limits in [Limits::new(4, 100, 10), Limits::new(100, 4, 10)] {
        let mut scan = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, limits));
        scan.location = 4;
        scan.resume = ResumeState::fresh(4);
        assert!(scan.window_lacks_record::<Dynamic>(&input[..8]));
        assert!(!scan.window_lacks_record::<Dynamic>(input));
        assert_eq!(scan.location, 4);
    }
}

fn engine(input: &[u8]) -> Engine {
    let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    engine.location = 4;
    engine.record_index = 9;
    engine
}

#[test]
fn advance_fast_rejects_each_unsettled_state_without_touching_the_cursor() {
    let input = b"old\nvalue\n";
    for case in 0..10 {
        let mut engine = engine(input);
        engine.cursor_index = 27;
        engine.cursor_end = 3;
        match case {
            0 => engine.failed = true,
            1 => engine.headers_initialized = false,
            2 => engine.cursor_start = 4,
            3 => engine.location = input.len(),
            4 => {
                engine.skips_records = true;
                engine.resume = ResumeState::ignored(4, 5);
            }
            5 => {
                engine.skips_records = true;
                engine.resume = ResumeState::fresh(input.len());
            }
            6 => {
                engine.skips_records = true;
                engine.blank_records = BlankRecords::Skip;
                engine.location = 3;
            }
            7 => {
                engine.skips_records = true;
                engine.dialect.comment = Some(b'v');
            }
            8 => {
                engine.skips_records = true;
                engine.blank_records = BlankRecords::Skip;
                engine.dialect.record_ending = RecordEnding::Byte(b'v');
            }
            _ => {
                engine.skips_records = true;
                engine.blank_records = BlankRecords::Skip;
                engine.dialect.record_ending = RecordEnding::Byte(b'x');
                // A CR needs the slow path even with a non-newline ending.
                engine.location = 0;
            }
        }
        let input = if case == 9 { &b"\rold\nvalue\n"[..] } else { input };
        let before = (engine.cursor_start, engine.cursor_index, engine.cursor_end);
        assert!(!engine.try_advance_fast(input), "case {case}");
        assert_eq!((engine.cursor_start, engine.cursor_index, engine.cursor_end), before, "case {case}");
    }

    for skips in [false, true] {
        let mut engine = engine(input);
        engine.skips_records = skips;
        assert!(engine.try_advance_fast(input));
        assert_eq!((engine.cursor_start, engine.cursor_index, engine.cursor_end), (4, 9, NO_OFFSET));
        assert_eq!((engine.location, engine.record_index), (4, 9));
    }
}

#[test]
fn poisoned_advance_cannot_be_revived_by_unheaded_header_initialization() {
    let input = b"old\nvalue\n";
    let mut engine = engine(input);
    engine.failed = true;
    let error = engine.prepare_advance(input).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ParserFailed);
    assert_eq!(error.location().byte, 4);
    assert_eq!(error.location().record, 9);
    assert_eq!(engine.location, 4);
}

#[test]
fn fast_eof_never_discards_a_live_cursor_or_masks_uninitialized_and_failed_states() {
    let input = b"old\nvalue\n";
    for case in 0..5 {
        let mut engine = engine(input);
        engine.location = input.len();
        engine.cursor_start = 4;
        match case {
            1 => engine.failed = true,
            2 => engine.headers_initialized = false,
            3 => engine.cursor_start = input.len(),
            4 => engine.location -= 1,
            _ => {}
        }
        let before = engine.cursor_start;
        assert_eq!(engine.try_eof_fast(input), case == 0, "case {case}");
        assert_eq!(engine.cursor_start, if case == 0 { NO_OFFSET } else { before });
        assert_eq!(engine.record_index, 9);
    }
}

#[test]
fn speculative_parse_observes_its_mode_and_resets_it_on_success_and_error() {
    let mut engine = engine(b"old\nvalue\n");
    let result = engine.speculate(|engine| {
        assert!(engine.speculative_window);
        engine.location = 6;
        Ok::<_, ErrorKind>(engine.record_index)
    });
    assert_eq!(result, Ok(9));
    assert!(!engine.speculative_window);
    assert_eq!(engine.location, 6);
    let result = engine.speculate(|engine| {
        assert!(engine.speculative_window);
        Err::<(), _>(ErrorKind::UnexpectedQuote)
    });
    assert_eq!(result, Err(ErrorKind::UnexpectedQuote));
    assert!(!engine.speculative_window);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn owned_fast_eligibility_requires_every_position_and_storage_invariant() {
    let input = b"old\nvalue\n";
    let allocated = RecordStorage::with_capacity(8, 64);
    let empty = RecordStorage::new();
    for case in 0..7 {
        let mut engine = engine(input);
        engine.cursor_start = 4;
        let storage = if case == 6 { &empty } else { &allocated };
        match case {
            1 => engine.failed = true,
            2 => engine.cursor_start = NO_OFFSET,
            3 => engine.cursor_end = input.len(),
            4 => engine.positioned_owned_fast = false,
            5 => engine.plain_kernel = false,
            _ => {}
        }
        assert_eq!(engine.can_read_positioned_owned_fast::<Dynamic>(storage), case == 0, "case {case}");
    }
    for case in 0..10 {
        let mut engine = engine(input);
        let storage = if case == 8 { &empty } else { &allocated };
        match case {
            1 => engine.failed = true,
            2 => engine.headers_initialized = false,
            3 => engine.owned_parser = None,
            4 => engine.batched_plain_unchecked = false,
            5 => engine.plain_kernel = false,
            6 => engine.cursor_start = 4,
            7 => {
                engine.resume = ResumeState::fresh(4);
                engine.resume.retry_scan = true;
            }
            9 => engine.location = input.len(),
            _ => {}
        }
        assert_eq!(
            engine.can_read_window_owned_fast::<Dynamic>(input, storage),
            case == 0,
            "case {case}"
        );
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn short_plain_window_commits_empty_fields_crlf_nulls_and_only_the_current_record() {
    for (tail, expected, nulls) in [
        (&b"\n"[..], vec![&b""[..]], false),
        (&b"\r\n"[..], vec![&b""[..]], false),
        (&b"a,,b,\n"[..], vec![&b"a"[..], &b""[..], &b"b"[..], &b""[..]], true),
        (&b"a\rb\n"[..], vec![&b"a\rb"[..]], false),
    ] {
        for at_edge in [false, true] {
            let mut input = b"old\n".to_vec();
            input.extend_from_slice(tail);
            let end = input.len();
            if !at_edge {
                input.extend_from_slice(b"following\n");
            }

            let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
            settings.nulls = Nulls::PostgresCsv;
            let mut engine = Engine::from_config_windowed(&input, settings);
            engine.seek_to_exact(4, 1, 9);
            engine.folded_upto = 4;
            engine.folded_lines = 2;
            engine.record_pass = true;
            engine.staged_valid = true;
            engine.begin_spans(&input).unwrap();
            assert!(matches!(
                engine.try_advance_window_short_plain::<Dynamic, b','>(&input, 4),
                Some(WindowFastOutcome::Record)
            ));
            assert_eq!(engine.spans.resolved(&input).fields().collect::<Vec<_>>(), expected);
            assert_eq!(engine.spans.resolved(&input).is_null(0), Some(tail == b"\n" || tail == b"\r\n"));
            if nulls {
                assert_eq!(engine.spans.resolved(&input).is_null(1), Some(true));
                assert_eq!(engine.spans.resolved(&input).is_null(3), Some(true));
            }
            assert_eq!((engine.cursor_start, engine.cursor_end, engine.cursor_index), (4, end, 9));
            assert_eq!((engine.location, engine.record_index), (end, 10));
            assert_eq!((engine.folded_upto, engine.folded_lines), (end, 3));
            assert_eq!(engine.terminated, at_edge);
            assert!(!engine.staged_valid);
        }
    }
    for (tail, need_more) in [(&b"a,b"[..], true), (&b"a,\"b"[..], false)] {
        let mut input = b"old\n".to_vec();
        input.extend_from_slice(tail);
        let mut engine = engine(&input);
        let outcome = engine.try_advance_window_short_plain::<Dynamic, b','>(&input, 4);
        assert_eq!(outcome.is_some(), need_more);
        if need_more {
            assert!(matches!(outcome, Some(WindowFastOutcome::NeedMore)));
            assert_eq!(engine.resume.record_start, 4);
        }
        assert_eq!((engine.location, engine.record_index), (4, 9));
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn window_fast_dispatch_checks_each_guard_and_materializes_every_supported_delimiter() {
    let input = b"old\nleft,right\n";
    for case in 0..10 {
        let mut engine = engine(input);
        match case {
            1 => engine.failed = true,
            2 => engine.headers_initialized = false,
            3 => engine.owned_parser = None,
            4 => engine.plain_kernel = false,
            5 => engine.cursor_start = 4,
            6 => {
                engine.resume = ResumeState::fresh(4);
                engine.resume.retry_scan = true;
            }
            7 => {
                let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
                settings.nulls = Nulls::PostgresCsv;
                engine = Engine::from_config_windowed(input, settings);
                engine.seek_to_exact(4, 2, 9);
            }
            8 | 9 => {
                engine.format_kind = FormatKind::Other;
                engine.plain_delimiter = if case == 8 { None } else { Some(b':') };
            }
            _ => {}
        }

        let outcome = engine.try_advance_window_fast::<Dynamic>(input);
        if case == 0 || case == 7 {
            assert!(matches!(outcome, WindowFastOutcome::Record), "case {case}");
            assert_eq!(
                engine.spans.resolved(input).fields().collect::<Vec<_>>(),
                [b"left".as_slice(), b"right"]
            );
            assert_eq!((engine.location, engine.record_index), (input.len(), 10));
        } else {
            assert!(matches!(outcome, WindowFastOutcome::Fallback), "case {case}");
            assert_eq!((engine.location, engine.record_index), (4, 9));
        }
    }

    for dialect in [Dialect::CSV, Dialect::TSV, Dialect::SEMICOLON, Dialect::PIPE] {
        let mut input = b"old\nleft".to_vec();
        input.extend_from_slice(&[dialect.delimiter, dialect.delimiter]);
        input.extend_from_slice(b"right\r\n");
        let mut settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
        settings.nulls = Nulls::PostgresCsv;
        let mut engine = Engine::from_config_windowed(&input, settings);
        engine.location = 4;
        engine.record_index = 9;
        assert!(matches!(engine.format_kind, FormatKind::Other));
        assert!(
            matches!(engine.try_advance_window_fast::<Dynamic>(&input), WindowFastOutcome::Record),
            "{dialect:?}"
        );
        assert_eq!(
            engine.spans.resolved(&input).fields().collect::<Vec<_>>(),
            [b"left".as_slice(), b"", b"right"]
        );
        assert_eq!(engine.spans.resolved(&input).is_null(1), Some(true));
        assert_eq!((engine.cursor_start, engine.cursor_end, engine.cursor_index), (4, input.len(), 9));
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn owned_dispatch_declines_unsupported_cached_delimiters_without_consuming_output() {
    let input = b"old\nleft:right\n";
    for delimiter in [None, Some(b':')] {
        let mut engine = engine(input);
        engine.cursor_start = 4;
        engine.cursor_index = 9;
        engine.format_kind = FormatKind::Other;
        engine.plain_delimiter = delimiter;
        let mut output = RecordStorage::new();
        output.append_field(b"retained");
        assert!(!engine.try_read_positioned_owned_fast::<Dynamic>(input, &mut output));
        assert!(!engine.try_read_window_owned_fast::<Dynamic>(input, &mut output));
        assert!(engine.parse_positioned_owned_fast::<Dynamic>(input, &mut output).is_none());
        assert!(engine.parse_window_owned_fast::<Dynamic>(input, &mut output).is_none());
        assert_eq!(output.iter().collect::<Vec<_>>(), [b"retained".as_slice()]);
        assert_eq!((engine.location, engine.record_index), (4, 9));
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn positioned_owned_commits_advance_records_and_only_fold_windowed_lines() {
    let record = b"old\nleft,right\n";
    for windowed in [false, true] {
        for trailing in [b"".as_slice(), b"following\n"] {
            let input = [record.as_slice(), trailing].concat();
            let mut scan = engine(&input);
            scan.windowed = windowed;
            scan.folded_upto = 4;
            scan.folded_lines = 1;
            let commit = OwnedFastCommit {
                record_start: 4,
                end: record.len(),
                index: 9,
                mode: OwnedFastParseMode::Plain,
            };
            scan.commit_positioned_owned_fast(&input, commit);
            assert_eq!((scan.location, scan.record_index), (record.len(), 10));
            assert_eq!(&input[scan.location..], trailing);
            assert_eq!(scan.location(&input).line, 3);
            assert_eq!(scan.terminated, windowed && trailing.is_empty());
            assert_eq!(
                (scan.folded_upto, scan.folded_lines),
                if windowed { (record.len(), 2) } else { (4, 1) }
            );
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn positioned_window_owned_reads_commit_line_counts_and_leave_following_records() {
    if !record::default_plain_packed_available() {
        return;
    }
    let plain = [vec![b'x'; 200], b",right\r\n".to_vec()].concat();
    let quoted = [b"\"left\n".to_vec(), vec![b'x'; 200], b"\",right\r\n".to_vec()].concat();
    for (record, quoted_record) in [(&plain, false), (&quoted, true)] {
        for trailing in [b"".as_slice(), b"following\n"] {
            for batched in [false, true] {
                let mut input = [b"old\n".as_slice(), record].concat();
                let end = input.len();
                input.extend_from_slice(trailing);
                let mut scan = engine(&input);
                if quoted_record && scan.owned_quoted_clmul.is_none() {
                    continue;
                }
                scan.seek_to_exact(4, 2, 9);
                assert!(scan.position(&input));
                let mut output = RecordStorage::new();
                if batched {
                    let commit = scan.parse_positioned_owned_fast::<Dynamic>(&input, &mut output).unwrap();
                    scan.commit_positioned_owned_fast_mode::<true>(&input, commit);
                } else {
                    assert!(scan.try_read_positioned_owned_fast::<Dynamic>(&input, &mut output));
                }
                let expected_first = if quoted_record {
                    [b"left\n".as_slice(), &[b'x'; 200]].concat()
                } else {
                    vec![b'x'; 200]
                };
                assert_eq!(output.iter().collect::<Vec<_>>(), [expected_first.as_slice(), b"right"]);
                assert_eq!(output.byte_range(), 4..end);
                assert_eq!(output.index(), 9);
                assert_eq!((scan.location, scan.record_index), (end, 10));
                assert_eq!(scan.location(&input).line, 3 + u64::from(quoted_record));
                assert_eq!(&input[scan.location..], trailing);
            }
        }
    }
}
