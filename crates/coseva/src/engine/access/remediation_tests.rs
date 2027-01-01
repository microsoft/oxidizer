// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::panic::{AssertUnwindSafe, catch_unwind};

use super::*;
use crate::config::{Dialect, Limits, ParserSettings, Whitespace};
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use crate::engine::{Advance, record_parser};
use crate::engine::{PHYSICAL_LINE_SCAN_BYTES, framing};
use crate::format::Dynamic;
#[test]
fn rejected_filter_skips_preserve_the_literal_hit_without_advancing_past_invalid_records() {
    let input = b"long\nTARGET\n";
    let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::new(2, 8, 8)));
    assert_eq!(engine.seek_candidate(input, &Literal::new(*b"TARGET")), (5, false));
    assert_eq!(engine.location, 0);
    assert_eq!(engine.record_index, 0);
    let error = engine.next_physical_record(input, false).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 2 });
}

#[test]
fn unstaged_positioned_records_decline_the_staged_copy_without_overwriting_output() {
    let input = b"left,right\n";
    let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    assert!(engine.advance::<Dynamic>(input).unwrap());
    let mut output = ByteRecord::from_iter(["retained"]);
    assert!(!engine.try_take_staged_byte_record(input, &mut output));
    assert_eq!(output.iter().collect::<Vec<_>>(), [b"retained"]);
    let record = engine.record::<Dynamic>(input).unwrap();
    assert_eq!(record.get(0), Some(b"left".as_slice()));
    assert_eq!(record.get(1), Some(b"right".as_slice()));
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn materialization_declines_an_unsupported_cached_delimiter_without_advancing() {
    let input = b"left:right\n";
    let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    assert!(engine.position(input));
    engine.plain_delimiter = Some(b':');
    let before = (engine.location, engine.record_index, engine.cursor_end);
    assert_eq!(engine.try_materialize_fast::<Dynamic>(input), None);
    assert_eq!((engine.location, engine.record_index, engine.cursor_end), before);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn owned_materialization_rewinds_a_partially_scanned_positioned_record() {
    let input = b"left,right\n";
    let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    assert!(engine.position(input));
    engine.location = 5;
    engine.record_index = 17;
    let mut output = ByteRecord::from_iter(["retained"]);
    engine.read_byte_record_into_slow::<Dynamic>(input, &mut output).unwrap();
    assert_eq!(output.iter().collect::<Vec<_>>(), [b"left".as_slice(), b"right"]);
    assert_eq!(output.index(), 0);
    assert_eq!(output.byte_range(), 0..input.len());
    assert_eq!(engine.record_index, 1);
}

#[test]
fn unpositioned_views_report_the_documented_caller_error() {
    let input = b"value\n";
    let views: &[fn(&mut Engine, &[u8])] = &[
        |engine, input| {
            engine.read_byte_record_into_slow::<Dynamic>(input, &mut ByteRecord::new()).unwrap();
        },
        |engine, input| {
            let mut output = ByteRecord::from_iter(["retained"]);
            engine.read_byte_record_into_slow::<Dynamic>(input, &mut output).unwrap();
        },
        #[cfg(any(test, feature = "index"))]
        |engine, input| {
            engine.locate_record::<Dynamic>(input).unwrap();
        },
    ];
    for view in views {
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        let panic = catch_unwind(AssertUnwindSafe(|| view(&mut engine, input))).unwrap_err();
        let message = panic
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| panic.downcast_ref::<String>().map(String::as_str));
        assert_eq!(
            message,
            Some("no current record: internal positioning invariant violated (views are only valid while positioned on a record)")
        );
        assert_eq!(engine.line_origin, 0);
        assert_eq!(engine.line_base, 1);
        assert_eq!(engine.location, 0);
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn eof_owned_views_reject_retained_staging_instead_of_returning_the_previous_row() {
    #[cfg(target_arch = "x86_64")]
    if !crate::search::avx2_available() {
        return;
    }
    let input = b"first\nsecond\n";
    let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    assert_eq!(engine.advance_window::<Dynamic>(input, false).unwrap(), Advance::Record,);
    let mut output = ByteRecord::new();
    engine.read_byte_record_into::<Dynamic>(input, &mut output).unwrap();
    assert_eq!(engine.advance_window::<Dynamic>(input, false).unwrap(), Advance::Record,);
    assert!(engine.staged_valid);
    assert_ne!(engine.cursor_end, NO_OFFSET);
    assert!(!engine.advance::<Dynamic>(input).unwrap());
    assert_eq!(engine.cursor_start, NO_OFFSET);
    let panic = catch_unwind(AssertUnwindSafe(|| {
        engine.read_byte_record_into_slow::<Dynamic>(input, &mut output).unwrap();
    }))
    .unwrap_err();
    let message = panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str));
    assert_eq!(
        message,
        Some("no current record: internal positioning invariant violated (views are only valid while positioned on a record)"),
    );
    assert_eq!(output.iter().collect::<Vec<_>>(), [b"first".as_slice()]);
}

#[cfg(any(test, feature = "index"))]
#[test]
fn metadata_lookups_use_folded_lines_and_scan_no_already_located_prefix() {
    let input = b"one\nsecond\nthird\n";
    let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    for (start, line) in [(0, 1), (4, 2), (11, 3)] {
        assert!(engine.advance::<Dynamic>(input).unwrap());
        PHYSICAL_LINE_SCAN_BYTES.with(|count| count.set(0));
        assert_eq!(engine.locate_record::<Dynamic>(input).unwrap(), (start, line));
        assert_eq!(PHYSICAL_LINE_SCAN_BYTES.with(Cell::get), 0);
        assert_eq!(engine.spans.capacity(), 0);
        assert_eq!(engine.location(input).line, line + 1);
        assert_eq!(PHYSICAL_LINE_SCAN_BYTES.with(Cell::get), 0);
    }
}

#[test]
fn location_after_rewind_counts_only_lines_before_the_current_record() {
    let input = b"skip\n\"a\nb\"\nlast\n";
    let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    engine.seek_to(5, 2, 1);
    for _ in 0..2 {
        assert!(engine.advance::<Dynamic>(input).unwrap());
        engine.settle::<Dynamic>(input).unwrap();
    }
    engine.finish_line_fold(input);
    assert_eq!(engine.location(input).line, 5);

    engine.rewind_to_current();
    let position = engine.location(input);
    assert_eq!((position.byte, position.line, position.record), (11, 4, 2));
}

#[test]
fn per_row_bookmarks_do_not_rescan_folded_rows() {
    for rows in [256, 512, 1024, 2048] {
        let input = b"abc,def\n".repeat(rows);
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        PHYSICAL_LINE_SCAN_BYTES.set(0);
        for i in 1..=rows {
            assert!(engine.advance::<Dynamic>(&input).unwrap());
            assert_eq!(engine.record::<Dynamic>(&input).unwrap().len(), 2);
            let position = engine.location(&input);
            assert_eq!((position.byte, position.line, position.record), (8 * i, i as u64 + 1, i as u64));
        }
        assert!(PHYSICAL_LINE_SCAN_BYTES.get() <= input.len());
    }
}

#[cfg(any(test, feature = "parallel"))]
#[test]
fn next_owned_reads_keep_data_nulls_instead_of_applying_header_rules() {
    let input = b"\\N,value\n";
    let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
    settings.nulls = Nulls::Mysql;
    let mut engine = Engine::from_config(input, settings);
    let mut output = ByteRecord::new();
    assert_eq!(
        engine.read_next_byte_record_into::<Dynamic>(input, &mut output).unwrap(),
        ControlFlow::Continue(())
    );
    assert_eq!(output.is_null(0), Some(true));
    assert_eq!(output.is_null(1), Some(false));
}

#[cfg(any(test, feature = "index"))]
#[test]
fn metadata_framing_propagates_unrepresentable_span_offsets() {
    struct RestoreOffsetLimit(Option<usize>);
    impl Drop for RestoreOffsetLimit {
        fn drop(&mut self) {
            framing::TEST_MAX_OFFSET.with(|limit| limit.set(self.0));
        }
    }
    let previous = framing::TEST_MAX_OFFSET.with(|limit| limit.replace(Some(4)));
    let _restore = RestoreOffsetLimit(previous);
    let input = b"a,b\nxx";
    for materialize in [false, true] {
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        assert!(engine.advance::<Dynamic>(input).unwrap());
        let error = if materialize {
            engine.materialize_full::<Dynamic>(input).unwrap_err()
        } else {
            engine.locate_record::<Dynamic>(input).unwrap_err()
        };
        assert_eq!(error.kind(), ErrorKind::LocationOverflow);
        assert_eq!(error.location(), Location::START);
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn repeated_borrowed_views_do_not_reinvoke_the_native_materializer() {
    #[cfg(target_arch = "x86_64")]
    if !crate::search::avx2_available() {
        return;
    }
    let mut input = b"left,right\n".to_vec();
    input.extend_from_slice(&[b'x'; 512]);
    input.push(b'\n');
    let mut engine = Engine::from_config(&input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    assert!(engine.advance::<Dynamic>(&input).unwrap());
    record_parser::CACHED_PLAIN_KERNEL_CALLS.with(|count| count.set(0));
    for _ in 0..2 {
        let record = engine.record::<Dynamic>(&input).unwrap();
        assert_eq!(record.get(0), Some(b"left".as_slice()));
        assert_eq!(record.get(1), Some(b"right".as_slice()));
        assert_eq!(record_parser::CACHED_PLAIN_KERNEL_CALLS.with(Cell::get), 1);
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn named_delimiter_materialization_commits_real_positioned_records() {
    #[cfg(target_arch = "x86_64")]
    if !crate::search::avx2_available() {
        return;
    }
    for delimiter in *b",\t;|" {
        let dialect = Dialect { delimiter, ..Dialect::CSV };
        let mut input = b"left".to_vec();
        input.push(delimiter);
        input.extend_from_slice(b"right\n");
        let end = input.len();
        input.extend_from_slice(&[b'x'; 512]);
        input.push(b'\n');
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
        assert!(engine.advance::<Dynamic>(&input).unwrap());
        assert_eq!(engine.try_materialize_fast::<Dynamic>(&input), Some((0..end, 0)));
        let record = engine.record::<Dynamic>(&input).unwrap();
        assert_eq!(record.get(0), Some(b"left".as_slice()));
        assert_eq!(record.get(1), Some(b"right".as_slice()));
        assert_eq!(record.byte_range(), 0..end);
    }
}

#[cfg(any(test, feature = "parallel"))]
#[test]
fn next_owned_reads_do_not_allocate_intermediate_borrowed_spans() {
    let input = b"left,right\nother,row\n";
    let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    let mut output = ByteRecord::new();
    for expected in [[b"left".as_slice(), b"right"], [b"other", b"row"]] {
        assert_eq!(
            engine.read_next_byte_record_into::<Dynamic>(input, &mut output).unwrap(),
            ControlFlow::Continue(())
        );
        assert_eq!(output.iter().collect::<Vec<_>>(), expected);
        assert_eq!(engine.spans.capacity(), 0);
        assert_eq!(
            engine.cursor_start, NO_OFFSET,
            "whole-record reads must not retain an already returned row"
        );
    }
    assert_eq!(
        engine.read_next_byte_record_into::<Dynamic>(input, &mut output).unwrap(),
        ControlFlow::Break(())
    );
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
#[test]
fn native_batched_mysql_materialization_validates_uncertified_records() {
    for has_marker in [false, true] {
        let mut input = Vec::new();
        for index in 0..20 {
            if index != 0 {
                input.push(b',');
            }
            input.extend_from_slice(if has_marker && index == 0 { b"\\N" } else { b"xx" });
        }
        input.push(b'\n');
        let record_end = input.len();
        input.extend_from_slice(&[b'x'; 512]);
        input.push(b'\n');
        let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        settings.nulls = Nulls::Mysql;
        let mut engine = Engine::from_config(&input, settings);
        assert!(engine.advance::<Dynamic>(&input).unwrap());
        BATCHED_MYSQL_MARKINGS.with(|count| count.set(0));
        assert_eq!(
            engine.try_materialize_batched_delim::<Dynamic, b','>(&input),
            Some((0..record_end, 0))
        );
        assert_eq!(BATCHED_MYSQL_MARKINGS.with(Cell::get), 1);
        let resolved = engine.spans.resolved(&input);
        assert_eq!(resolved.len(), 20);
        assert_eq!(resolved.is_null(0), Some(has_marker));
        assert_eq!(resolved.get(0), Some(if has_marker { b"".as_slice() } else { b"xx" }));
        assert_eq!(resolved.get(19), Some(b"xx".as_slice()));
    }
}

#[test]
fn cache_identity_includes_slice_lengths_but_ignores_empty_alias_storage_addresses() {
    static NAMES: &[&str] = &["left", "right"];
    static ALIASES: &[&[&str]] = &[&["old"]];
    assert!(!Engine::cached_identity_matches(NAMES, &[], &NAMES[..1], &[]));
    assert!(!Engine::cached_identity_matches(&NAMES[..1], &[], NAMES, &[]));
    assert!(Engine::cached_identity_matches(NAMES, &ALIASES[..0], NAMES, &[]));
    assert!(Engine::cached_identity_matches(NAMES, &[], NAMES, &ALIASES[..0]));
}

#[test]
fn text_retryability_requires_an_incomplete_last_field_at_the_raw_window_edge() {
    for (input, field, can_extend) in [
        (&b"old\nx,\xe2"[..], 1, true),
        (&b"old\nx,\xe2\x82"[..], 1, true),
        (&b"old\nx,\xff"[..], 1, false),
        (&b"old\n\xe2,x"[..], 0, false),
        (&b"old\n\xe2,\xc3\xa9"[..], 0, false),
        (&b"old\nx,\xe2\n"[..], 1, false),
        (&b"old\nx,\"\xe2\""[..], 1, false),
        (&b"old\nx,\xe2 "[..], 1, false),
    ] {
        let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        settings.trim = Whitespace::FIELDS;
        let mut engine = Engine::from_config(input, settings);
        engine.location = 4;
        engine.line_base = 20;
        engine.line_origin = 4;
        engine.record_index = 7;
        engine.cursor_start = 4;
        engine.cursor_index = 7;
        let mut output = TextRecord::new();
        let (error, retry) = engine.read_text_record_tracking::<Dynamic>(input, &mut output).unwrap_err();
        assert!(matches!(error.kind(), ErrorKind::InvalidUtf8(_)), "{input:?}");
        assert_eq!(
            error.location(),
            Location {
                byte: 4,
                line: 20,
                record: 7,
                field
            }
        );
        assert_eq!(retry, can_extend, "{input:?}");
        assert!(!engine.failed);
    }

    let input = b"old\n\"unterminated";
    let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    engine.location = 4;
    engine.cursor_start = 4;
    let (error, retry) = engine
        .read_text_record_tracking::<Dynamic>(input, &mut TextRecord::new())
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnterminatedQuotedField);
    assert!(!retry);
}

#[test]
fn cor20_materialize_full_rejects_already_failed_engine() {
    let input = b"a,b\n";
    let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    engine.cursor_start = 0;
    engine.cursor_index = 0;
    engine.cursor_end = input.len();
    engine.failed = true;
    let error = engine.materialize_full::<Dynamic>(input).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ParserFailed);
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn fast_materialization_declines_every_ineligible_state_before_changing_spans() {
    #[cfg(target_arch = "x86_64")]
    if !crate::search::avx2_available() {
        return;
    }
    let mut input = b"old\nleft,right\n".to_vec();
    input.resize(160, b'x');
    for case in 0..7 {
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        assert!(engine.spans.begin(&input, input.len()));
        assert!(engine.spans.try_push_input_bounded(0..3, false, 8, 8));
        engine.location = 4;
        engine.cursor_start = 4;
        engine.cursor_index = 8;
        engine.record_index = 8;
        match case {
            1 => engine.cursor_end = 15,
            2 => engine.failed = true,
            3 => engine.owned_parser = None,
            4 => engine.plain_kernel = false,
            5 => engine.location = 5,
            6 => {
                engine.owned_parser = None;
                engine.borrowed_fast_nulls = true;
                engine.nulls = Nulls::PostgresCsv;
            }
            _ => {}
        }
        let before = (engine.location, engine.record_index, engine.cursor_end);
        let result = engine.try_materialize_fast::<Dynamic>(&input);
        if case == 0 || case == 6 {
            assert_eq!(result, Some((4..15, 8)), "case {case}");
            assert_eq!(
                engine.spans.resolved(&input).fields().collect::<Vec<_>>(),
                [b"left".as_slice(), b"right"]
            );
            assert_eq!((engine.location, engine.record_index), (15, 9));
            assert!(!engine.staged_valid);
            assert!(!engine.staged_form_owned);
        } else {
            assert_eq!(result, None, "case {case}");
            assert_eq!((engine.location, engine.record_index, engine.cursor_end), before);
            assert_eq!(engine.spans.len(), 1, "case {case}");
            assert_eq!(
                engine.spans.resolved(&input).fields().collect::<Vec<_>>(),
                [b"old".as_slice()],
                "case {case}"
            );
        }
    }
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[test]
fn batched_materialization_tracks_quoted_runs_nulls_exact_extents_and_line_folds() {
    #[cfg(target_arch = "x86_64")]
    if !crate::search::avx2_available() {
        return;
    }
    let long_field = vec![b'a'; 80];
    let mut long_record = long_field.clone();
    long_record.extend_from_slice(b",,right\n");
    for (record, quoted, lines, expected) in [
        (b"left,,right\n".as_slice(), false, 1, vec![b"left".as_slice(), b"", b"right"]),
        (b"left,\"a\nb\",\n".as_slice(), true, 2, vec![b"left".as_slice(), b"a\nb", b""]),
        (long_record.as_slice(), false, 1, vec![long_field.as_slice(), b"", b"right"]),
    ] {
        for windowed in [false, true] {
            for prediction in [0, 3] {
                for at_edge in [false, true] {
                    let mut input = b"old\n".to_vec();
                    input.extend_from_slice(record);
                    let end = input.len();
                    if !at_edge {
                        input.resize((end + 1).max(4 + borrowed_parser::DEFAULT_BORROWED_PROBE), b'x');
                    }
                    let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
                    settings.nulls = Nulls::PostgresCsv;
                    let mut engine = Engine::from_config(&input, settings);
                    engine.location = 4;
                    engine.cursor_start = 4;
                    engine.cursor_index = 9;
                    engine.record_index = 27;
                    engine.windowed = windowed;
                    engine.borrowed_quotes = prediction;
                    engine.folded_upto = 4;
                    engine.folded_lines = 2;
                    engine.staged_valid = true;
                    engine.staged_form_owned = true;
                    if prediction == 0 && input.len() - 4 < borrowed_parser::DEFAULT_BORROWED_PROBE {
                        assert_eq!(engine.try_materialize_batched_delim::<Dynamic, b','>(&input), None);
                        assert_eq!((engine.location, engine.record_index), (4, 27));
                        assert!(engine.staged_valid && engine.staged_form_owned);
                        continue;
                    }
                    let materialized = engine.try_materialize_batched_delim::<Dynamic, b','>(&input);
                    assert_eq!(materialized, Some((4..end, 9)));
                    let resolved = engine.spans.resolved(&input);
                    assert_eq!(resolved.fields().collect::<Vec<_>>(), expected);
                    assert_eq!(resolved.is_null(if quoted { 2 } else { 1 }), Some(true));
                    assert_eq!((engine.location, engine.record_index, engine.cursor_end), (end, 10, end));
                    assert!(!engine.staged_valid && !engine.staged_form_owned);
                    let used_plain = prediction == 0 && !quoted;
                    let next_prediction = if quoted {
                        borrowed_parser::BORROWED_QUOTE_RUN
                    } else if used_plain {
                        prediction
                    } else {
                        prediction.saturating_sub(1)
                    };
                    assert_eq!(engine.borrowed_quotes, next_prediction);
                    assert_eq!(
                        engine.terminated,
                        !used_plain || at_edge,
                        "record_bytes={}, prediction={prediction}, windowed={windowed}, edge={at_edge}",
                        record.len(),
                    );
                    let folded = windowed || !quoted;
                    assert_eq!(engine.folded_lines, if folded { 2 + lines } else { 2 });
                    assert_eq!(engine.folded_upto, if folded { end } else { 4 });
                }
            }
        }
    }
}

#[cfg(any(test, feature = "parallel"))]
#[test]
fn next_owned_record_handles_lazy_staged_and_fresh_reads_without_losing_headers_or_errors() {
    let input = b"name,other\nfirst,1\nsecond,2\n";
    for mode in 0..4 {
        let mut engine = Engine::from_config(input, ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
        let mut output = ByteRecord::new();
        if mode > 0 {
            assert!(engine.advance::<Dynamic>(input).unwrap());
        }
        if mode == 2 {
            let _ = engine.record::<Dynamic>(input).unwrap();
        }
        if mode == 3 {
            let mut staged = ByteRecord::new();
            staged.push_field(b"first");
            staged.push_field(b"1");
            engine.staged_record = Some(Box::new(staged));
            engine.staged_valid = true;
            engine.cursor_end = 19;
            engine.location = 19;
            engine.record_index = 2;
        }
        assert_eq!(
            engine.read_next_byte_record_into::<Dynamic>(input, &mut output).unwrap(),
            ControlFlow::Continue(())
        );
        // A pre-positioned cursor has not yet been consumed by the caller.
        // The helper advances, settling that record before returning the next.
        let expected = if mode == 0 { b"first".as_slice() } else { b"second".as_slice() };
        assert_eq!(output.get(0), Some(expected), "mode {mode}");
        if mode == 0 {
            assert_eq!(
                engine.read_next_byte_record_into::<Dynamic>(input, &mut output).unwrap(),
                ControlFlow::Continue(())
            );
            assert_eq!(output.get(0), Some(b"second".as_slice()));
        }
        assert_eq!(
            engine.read_next_byte_record_into::<Dynamic>(input, &mut output).unwrap(),
            ControlFlow::Break(())
        );
    }
    for input in [b"\"bad".as_slice(), b"header\n\"bad".as_slice()] {
        let mut engine = Engine::from_config(input, ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
        let error = engine
            .read_next_byte_record_into::<Dynamic>(input, &mut ByteRecord::new())
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnterminatedQuotedField);
    }
}
