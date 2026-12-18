// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;
use crate::config::Recovery;

#[test]
fn retrying_a_nonignored_quoted_record_preserves_its_incremental_scanning_checkpoint() {
    let input = b"\"abcd\"\n";
    let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
    settings.blank_records = BlankRecords::Skip;
    let mut engine = Engine::from_config_windowed(b"", settings);
    for len in [1, 2, 3] {
        assert_eq!(engine.advance_window::<Dynamic>(&input[..len], false).unwrap(), Advance::NeedMore);
    }
    let parses = engine.streaming_work.parse_attempts;
    let scanned = engine.streaming_work.resume_bytes;
    assert_eq!(engine.advance_window::<Dynamic>(&input[..4], false).unwrap(), Advance::NeedMore);
    assert_eq!(engine.streaming_work.parse_attempts, parses);
    assert_eq!(engine.streaming_work.resume_bytes - scanned, 1);
    assert_eq!(engine.resume.scanned_to, 4);
    assert!(engine.resume.in_quotes);
    assert_eq!(engine.advance_window::<Dynamic>(input, false).unwrap(), Advance::Record);
    assert_eq!(engine.record::<Dynamic>(input).unwrap().get(0), Some(b"abcd".as_slice()));
    assert_eq!((engine.location, engine.record_index), (input.len(), 1));
}

#[test]
fn inactive_trim_scopes_do_not_scan_or_materialize_fields() {
    let input = b" a , b \n";
    for (trim, header, visits, expected) in [
        (Whitespace::NONE, false, 0, [b" a ".as_slice(), b" b "]),
        (Whitespace::HEADERS, false, 0, [b" a ".as_slice(), b" b "]),
        (Whitespace::HEADERS, true, 2, [b"a".as_slice(), b"b"]),
        (Whitespace::FIELDS, false, 2, [b"a".as_slice(), b"b"]),
    ] {
        let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        settings.trim = trim;
        let mut engine = Engine::from_config(input, settings);
        TRIM_FIELD_VISITS.set(0);
        let record = engine.next_physical_record(input, header).unwrap().unwrap();
        assert_eq!(record.iter().collect::<Vec<_>>(), expected);
        assert_eq!(TRIM_FIELD_VISITS.get(), visits);
    }
}

#[test]
fn owned_record_presizing_drops_a_hint_more_than_eight_times_the_latest_record() {
    let input = b"a,b,c,d,e,f,g,h,i\nz\nq\n";
    let settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
    let mut engine = Engine::from_config(input, settings.clone());
    for expected in [b"abcdefghi".as_slice(), b"z"] {
        let mut output = RecordStorage::new();
        assert!(engine.read_physical_storage::<Dynamic>(input, &mut output, false).unwrap());
        assert_eq!(output.iter().flatten().copied().collect::<Vec<_>>(), expected);
    }
    let mut output = RecordStorage::new();
    assert!(engine.read_physical_storage::<Dynamic>(input, &mut output, false).unwrap());
    assert_eq!(output.iter().collect::<Vec<_>>(), [b"q"]);
    let control_input = b"q\nq\n";
    let mut control = Engine::from_config(control_input, settings);
    let mut initial = RecordStorage::new();
    assert!(
        control
            .read_physical_storage::<Dynamic>(control_input, &mut initial, false)
            .unwrap()
    );
    let mut control_output = RecordStorage::new();
    assert!(
        control
            .read_physical_storage::<Dynamic>(control_input, &mut control_output, false)
            .unwrap()
    );
    assert_eq!(output.field_capacity(), control_output.field_capacity());
    assert_eq!(output.byte_capacity(), control_output.byte_capacity());
}

#[test]
fn general_direct_reads_fold_each_completed_record_line_exactly_once() {
    let input = b"a|b\nc|d\n";
    for mysql in [false, true] {
        let mut settings = ParserSettings::unheaded(
            Dialect {
                delimiter: b'|',
                escape: if mysql { Escape::Mysql } else { Escape::DoubleQuote },
                ..Dialect::CSV
            },
            Limits::DEFAULT,
        );
        if mysql {
            settings.nulls = Nulls::Mysql;
        }
        let mut engine = Engine::from_config(input, settings);
        let mut output = RecordStorage::new();
        for (end, newlines) in [(4, 1), (8, 2)] {
            let accepted = if mysql {
                engine.try_read_general_mysql_direct(input, &mut output, false)
            } else {
                engine.try_read_general_direct(input, &mut output, false)
            };
            assert!(accepted);
            assert_eq!(engine.folded_upto, end);
            assert_eq!(engine.folded_lines, newlines);
            assert_eq!(engine.location(input).line, newlines + 1);
        }
    }
}

#[test]
fn direct_record_scan_budgets_include_the_terminator_at_the_exact_boundary() {
    for len in [4095, 4096, 4097] {
        let mut input = vec![b'a'; len];
        input[len - 1] = b'\n';
        for mysql in [false, true] {
            let mut settings = ParserSettings::unheaded(
                Dialect {
                    delimiter: b'|',
                    escape: if mysql { Escape::Mysql } else { Escape::DoubleQuote },
                    ..Dialect::CSV
                },
                Limits::DEFAULT,
            );
            if mysql {
                settings.nulls = Nulls::Mysql;
            }
            let mut engine = Engine::from_config(&input, settings);
            let mut output = RecordStorage::new();
            output.append_field(b"retained");
            let accepted = if mysql {
                engine.try_read_general_mysql_direct(&input, &mut output, false)
            } else {
                engine.try_read_general_direct(&input, &mut output, false)
            };
            assert_eq!(accepted, len <= 4096);
            if accepted {
                assert_eq!(output.iter().collect::<Vec<_>>(), [&input[..len - 1]]);
                assert_eq!((engine.location, engine.record_index), (len, 1));
            } else {
                assert!(output.is_empty());
                assert_eq!((engine.location, engine.record_index), (0, 0));
            }
        }
    }
}

#[cfg(any(test, feature = "index"))]
#[test]
fn plain_record_framing_has_an_exact_inclusive_work_budget() {
    for len in [4095, 4096, 4097] {
        let mut input = vec![b'a'; len];
        input[len - 1] = b'\n';
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.cursor_start = 0;
        assert_eq!(engine.frame_plain_record::<Dynamic>(&input).unwrap(), len <= 4096);
        if len <= 4096 {
            assert_eq!((engine.location, engine.record_index), (len, 1));
            let record = engine.record::<Dynamic>(&input).unwrap();
            assert_eq!(record.get(0), Some(&input[..len - 1]));
            assert_eq!(record.byte_range(), 0..len);
        } else {
            assert_eq!((engine.location, engine.record_index), (0, 0));
            assert!(!engine.terminated);
        }
    }
}

#[test]
fn direct_line_end_accepts_only_lf_and_complete_crlf_at_the_requested_offset() {
    for (input, at, expected) in [
        (b"xx\nrest".as_slice(), 2, Some(3)),
        (b"xx\r\nrest".as_slice(), 2, Some(4)),
        (b"xx\rXrest".as_slice(), 2, None),
        (b"xx\r".as_slice(), 2, None),
        (b"xxX\nrest".as_slice(), 2, None),
        (b"xxXYrest".as_slice(), 2, None),
        (b"\n".as_slice(), 0, Some(1)),
        (b"\r\n".as_slice(), 0, Some(2)),
    ] {
        assert_eq!(Engine::general_direct_line_end(input, at), expected, "{input:?} at {at}");
    }
}

#[test]
fn direct_general_reader_declines_each_unsupported_policy_without_mutating_output() {
    let input = b"old\nleft,right\n";
    for case in 0..12 {
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.location = 4;
        engine.record_index = 9;
        match case {
            1 => engine.failed = true,
            2 => engine.windowed = true,
            3 => engine.dialect.comment = Some(b'#'),
            4 => engine.blank_records = BlankRecords::Skip,
            5 => engine.nulls = Nulls::Mysql,
            6 => engine.field_count = FieldCount::MatchFirst,
            7 => engine.limits = Limits::new(64, 32, 8),
            8 => engine.dialect.record_ending = RecordEnding::CrLf,
            9 => engine.dialect.escape = Escape::Backslash(b'\\'),
            10 => engine.skip_initial_space = true,
            11 => engine.syntax = Syntax::Compatible(Recovery::PERMISSIVE),
            _ => {}
        }
        let mut output = RecordStorage::new();
        output.append_field(b"retained");
        assert_eq!(engine.can_read_general_direct(input), case == 0, "case {case}");
        assert_eq!(engine.try_read_general_direct(input, &mut output, false), case == 0, "case {case}");
        if case == 0 {
            assert_eq!(output.iter().collect::<Vec<_>>(), [b"left".as_slice(), b"right"]);
            assert_eq!((engine.location, engine.record_index), (input.len(), 10));
        } else {
            assert_eq!(output.iter().collect::<Vec<_>>(), [b"retained"]);
            assert_eq!((engine.location, engine.record_index), (4, 9));
        }
    }
}

#[test]
fn direct_mysql_reader_declines_each_unsupported_policy_without_clearing_previous_output() {
    let input = b"old\nleft,right\n";
    for case in 0..15 {
        let mut settings = ParserSettings::unheaded(
            Dialect {
                escape: Escape::Mysql,
                ..Dialect::CSV
            },
            Limits::DEFAULT,
        );
        settings.nulls = Nulls::Mysql;
        let mut engine = Engine::from_config(input, settings);
        engine.location = 4;
        engine.record_index = 9;
        match case {
            1 => engine.failed = true,
            2 => engine.windowed = true,
            3 => engine.dialect.comment = Some(b'#'),
            4 => engine.blank_records = BlankRecords::Skip,
            5 => engine.nulls = Nulls::PostgresCsv,
            6 => engine.nulls = Nulls::None,
            7 => engine.field_count = FieldCount::Exact(2),
            8 => engine.limits = Limits::new(64, 32, 8),
            9 => engine.dialect.record_ending = RecordEnding::Byte(b'\n'),
            10 => engine.dialect.escape = Escape::Backslash(b'\\'),
            11 => engine.skip_initial_space = true,
            12 => engine.trim = Whitespace::FIELDS,
            13 => {
                engine.nulls = Nulls::None;
                engine.syntax = Syntax::Compatible(Recovery::NONE);
            }
            14 => {
                engine.nulls = Nulls::PostgresCsv;
                engine.syntax = Syntax::Compatible(Recovery::NONE);
            }
            _ => {}
        }
        let mut output = RecordStorage::new();
        output.append_field(b"retained");
        let eligible = case == 0 || case == 13;
        assert_eq!(
            engine.try_read_general_mysql_direct(input, &mut output, false),
            eligible,
            "case {case}"
        );
        if eligible {
            assert_eq!(output.iter().collect::<Vec<_>>(), [b"left".as_slice(), b"right"]);
            assert_eq!(output.null_aware(), case == 0);
            assert_eq!((engine.location, engine.record_index), (input.len(), 10));
        } else {
            assert_eq!(output.iter().collect::<Vec<_>>(), [b"retained"]);
            assert_eq!((engine.location, engine.record_index), (4, 9));
        }
    }
}

#[test]
fn quoted_direct_scan_distinguishes_stop_bytes_doubled_quotes_and_the_exact_scan_edge() {
    for (input, end, trim, next, fields) in [
        (b"xx\" a \",rest".as_slice(), 12, false, Some(7), vec![b" a ".as_slice()]),
        (b"xx\" a \",rest".as_slice(), 12, true, Some(7), vec![b"a".as_slice()]),
        (b"xx\"a\rrest".as_slice(), 9, false, None, vec![]),
        (b"xx\"a\nrest".as_slice(), 9, false, None, vec![]),
        (b"xx\"a\rb\",x".as_slice(), 9, false, None, vec![]),
        (b"xx\"a\nb\",x".as_slice(), 9, false, None, vec![]),
        (b"xx\"a\0b\",x".as_slice(), 9, false, Some(7), vec![b"a\0b".as_slice()]),
        (b"xx\"abc".as_slice(), 6, false, None, vec![]),
        (b"xx\"a\"\"b\",x".as_slice(), 10, false, None, vec![]),
        // A closing quote exactly at the end appends its field but cannot
        // certify a record: the caller must clear and retry the full parser.
        (b"xx\"a\"".as_slice(), 5, false, None, vec![b"a".as_slice()]),
        (b"xx\"a\",".as_slice(), 6, false, Some(5), vec![b"a".as_slice()]),
    ] {
        let mut output = RecordStorage::new();
        output.append_field(b"prefix");
        assert_eq!(
            Engine::try_scan_general_direct_quoted(input, &mut output, 2, end, b'"', trim),
            next,
            "{input:?}"
        );
        let expected: Vec<_> = core::iter::once(b"prefix".as_slice()).chain(fields).collect();
        assert_eq!(output.iter().collect::<Vec<_>>(), expected, "{input:?}");
    }
}

#[test]
fn ending_search_handles_out_of_range_starts_and_lone_lfs_in_strict_crlf() {
    let input = b"\nold\nvalid\r\nnext";
    let engine = Engine::from_config(
        input,
        ParserSettings::unheaded(
            Dialect {
                record_ending: RecordEnding::CrLf,
                ..Dialect::CSV
            },
            Limits::DEFAULT,
        ),
    );
    assert_eq!(engine.find_record_ending(input, input.len() + 1), None);
    assert_eq!(engine.find_record_ending(input, input.len()), None);
    assert_eq!(engine.find_record_ending(input, 0), Some(12));
    assert_eq!(engine.find_record_ending(input, 5), Some(12));
    assert_eq!(engine.find_record_ending(input, 11), None);
}

#[cfg(any(test, feature = "index"))]
#[test]
fn plain_framing_commits_extent_and_lines_but_declines_views_and_non_plain_records() {
    let input = b"old\nleft,right\nnext\n";
    for case in 0..5 {
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.location = 4;
        engine.cursor_start = 4;
        engine.cursor_index = 7;
        engine.record_index = 7;
        engine.folded_upto = 4;
        engine.folded_lines = 2;
        match case {
            1 => engine.cursor_start = 0,
            2 => engine.cursor_end = 15,
            3 => engine.owned_parser = None,
            4 => engine.plain_kernel = false,
            _ => {}
        }
        assert_eq!(engine.frame_plain_record::<Dynamic>(input).unwrap(), case == 0, "case {case}");
        if case == 0 {
            assert_eq!((engine.location, engine.record_index), (15, 8));
            assert_eq!((engine.folded_upto, engine.folded_lines), (15, 3));
            assert!(engine.terminated);
            assert_eq!(engine.cursor_end, NO_OFFSET);
            let record = engine.record::<Dynamic>(input).unwrap();
            assert_eq!(record.byte_range(), 4..15);
            assert_eq!(record.index(), 7);
            assert_eq!(record.iter().collect::<Vec<_>>(), [b"left".as_slice(), b"right"]);
        } else {
            assert_eq!((engine.location, engine.record_index), (4, 7));
            assert_eq!((engine.folded_upto, engine.folded_lines), (4, 2));
            assert!(!engine.terminated);
        }
    }
    for tail in [b"\"left\",right\n".as_slice(), b"left,\"right\"\n", b"left,right"] {
        let mut engine = Engine::from_config(tail, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.cursor_start = 0;
        assert!(!engine.frame_plain_record::<Dynamic>(tail).unwrap());
        assert_eq!((engine.location, engine.record_index), (0, 0));
    }
}
