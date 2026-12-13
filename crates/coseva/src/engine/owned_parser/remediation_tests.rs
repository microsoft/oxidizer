// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;

#[test]
fn quoted_resumes_keep_the_exact_remaining_budget_of_nonzero_records() {
    struct RestoreLimit(Option<usize>);
    impl Drop for RestoreLimit {
        fn drop(&mut self) {
            OWNED_RESUME_RECORD_BYTES.with(|limit| limit.set(self.0));
        }
    }
    let input = b"p\nx,\"q\"\n";
    for budget in [4, 5, 6] {
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        let mut output = RecordStorage::new();
        engine.parse_owned_record::<Dynamic>(input, &mut output, 0, false).unwrap();
        output.clear_fields();
        assert!(!engine.try_parse_owned_plain::<Dynamic>(input, &mut output, 2).unwrap());
        assert_eq!(engine.location, 4);
        assert_eq!(output.iter().collect::<Vec<_>>(), [b"x".as_slice()]);
        let previous = OWNED_RESUME_RECORD_BYTES.with(|limit| limit.replace(Some(budget)));
        let _restore = RestoreLimit(previous);
        let complete = engine.resume_owned_after_interior_quote(input, &mut output, 2).unwrap();
        assert_eq!(complete, budget == 6, "budget={budget}");
        assert_eq!(engine.location, if complete { input.len() } else { 4 });
        assert_eq!(
            output.iter().collect::<Vec<_>>(),
            if complete {
                vec![b"x".as_slice(), b"q"]
            } else {
                vec![b"x".as_slice()]
            },
        );
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
#[test]
fn windowed_quoted_predictions_keep_plain_rows_on_the_plain_kernel() {
    let mut input = vec![b'"'];
    input.extend_from_slice(&[b'a'; 128]);
    input.extend_from_slice(b"\"\nleft,right\n");
    let mut engine = Engine::from_config_windowed(&input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    let mut output = RecordStorage::new();
    engine.parse_owned_record::<Dynamic>(&input, &mut output, 0, false).unwrap();
    assert!(engine.interior_quotes > 0);
    assert!(engine.interior_prefix_parser.is_none());
    let start = engine.location;
    output.clear_fields();
    record_parser::OWNED_QUOTED_KERNEL_CALLS.with(|count| count.set(0));
    engine.parse_owned_record::<Dynamic>(&input, &mut output, start, false).unwrap();
    assert_eq!(output.iter().collect::<Vec<_>>(), [b"left".as_slice(), b"right"]);
    assert_eq!(engine.location, input.len());
    assert_eq!(record_parser::OWNED_QUOTED_KERNEL_CALLS.with(core::cell::Cell::get), 0,);
}

#[test]
fn resumed_plain_record_limits_are_measured_from_the_actual_nonzero_record_start() {
    let input = b"p\nab,c\n";
    for limit in [4, 5, 6] {
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::new(limit, 16, 8)));
        let mut output = RecordStorage::new();
        engine.parse_owned_record::<Dynamic>(input, &mut output, 0, false).unwrap();
        assert_eq!(engine.location, 2);
        output.clear_fields();
        let result = engine.try_parse_owned_plain_from::<Dynamic>(input, &mut output, 2, 2);
        if limit == 4 {
            assert_eq!(result.unwrap_err().kind(), ErrorKind::RecordTooLarge { limit: 4 });
        } else {
            assert!(result.unwrap());
            assert_eq!(output.iter().collect::<Vec<_>>(), [b"ab".as_slice(), b"c"]);
            assert_eq!(engine.location, input.len());
        }
    }
}

#[test]
fn owned_plain_kernels_keep_literal_and_permitted_interior_quotes_unquoted() {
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
        let mut output = RecordStorage::new();
        engine.parse_owned_record::<Dynamic>(&input, &mut output, 0, false).unwrap();
        output.clear_fields();
        assert!(
            engine
                .try_parse_owned_plain_from_mode::<Dynamic, false>(&input, &mut output, 4, 4)
                .unwrap()
        );
        assert_eq!(engine.location, input.len());
        assert_eq!(output.iter().collect::<Vec<_>>(), [b"head".as_slice(), field, b"tail"]);
    }
}

#[test]
fn oversized_empty_runs_fail_before_reserving_or_publishing_the_rejected_batch() {
    let input = [vec![b','; 33], b"\n".to_vec()].concat();
    for limit in [32, 33, 34] {
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(Dialect::CSV, Limits::new(64, 1, limit)));
        let mut output = RecordStorage::new();
        let result = engine.try_parse_owned_plain_from_mode::<Dynamic, false>(&input, &mut output, 0, 0);
        if limit == 34 {
            assert!(result.unwrap());
            assert_eq!(output.len(), 34);
            assert!(output.iter().all(<[u8]>::is_empty));
            assert_eq!(engine.location, input.len());
        } else {
            let error = result.unwrap_err();
            assert_eq!(error.kind(), ErrorKind::TooManyFields { limit });
            assert_eq!((error.location().byte, error.location().field), (limit, limit));
            let published = if limit == 32 { 0 } else { 33 };
            assert_eq!(output.len(), published);
            assert_eq!(output.field_capacity(), published);
            assert_eq!(output.byte_capacity(), 0);
            assert_eq!(engine.location, 0);
        }
    }
}

#[test]
fn scalar_owned_custom_endings_preserve_field_limit_error_precedence_at_crlf() {
    for ending in [RecordEnding::Newline, RecordEnding::Byte(b';'), RecordEnding::Byte(b'|')] {
        let mut input = b"old".to_vec();
        input.push(ending.byte());
        input.extend_from_slice(b"x,aaa\r\n");
        input.push(ending.byte());
        let dialect = Dialect::new(b',', b'"', ending, Escape::DoubleQuote).unwrap();
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(dialect, Limits::new(64, 3, 1)));
        let mut output = RecordStorage::new();
        engine.parse_owned_record::<Dynamic>(&input, &mut output, 0, false).unwrap();
        assert_eq!(engine.location, 4);
        output.clear_fields();
        assert!(!engine.parse_owned_unquoted_field(&input, &mut output, 4, false).unwrap());
        let error = engine.parse_owned_unquoted_field(&input, &mut output, 4, false).unwrap_err();
        assert_eq!(
            error.kind(),
            if ending == RecordEnding::Newline {
                ErrorKind::TooManyFields { limit: 1 }
            } else {
                ErrorKind::FieldTooLarge { limit: 3 }
            },
            "{ending:?}"
        );
        assert_eq!((error.location().byte, error.location().field), (10, 1));
        assert_eq!(engine.location, 6);
        assert_eq!(output.iter().collect::<Vec<_>>(), [b"x".as_slice()]);
    }
}

#[test]
fn disabled_quote_syntax_keeps_literal_quote_rows_in_the_structural_plain_parser() {
    let input = b"old\n\"literal\",one,,three\n";
    for skip_initial_space in [false, true] {
        for certify_ascii in [false, true] {
            let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
            settings.syntax = Syntax::Compatible(crate::config::Recovery::NONE);
            settings.skip_initial_space = skip_initial_space;
            let mut engine = Engine::from_config(input, settings);
            engine.location = 4;
            let mut output = RecordStorage::new();
            OWNED_SCALAR_FIELD_SEARCHES.with(|count| count.set(0));
            if certify_ascii {
                engine.parse_owned_text_record::<Dynamic>(input, &mut output, 4, false).unwrap();
            } else {
                engine.parse_owned_record::<Dynamic>(input, &mut output, 4, false).unwrap();
            }
            assert_eq!(
                output.iter().collect::<Vec<_>>(),
                [b"\"literal\"".as_slice(), b"one", b"", b"three"]
            );
            assert_eq!(engine.location, input.len());
            assert_eq!(
                OWNED_SCALAR_FIELD_SEARCHES.with(core::cell::Cell::get),
                if skip_initial_space { 4 } else { 0 },
                "skip_initial_space={skip_initial_space}, certify_ascii={certify_ascii}"
            );
        }
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[test]
fn ascii_prediction_backoff_has_distinct_initial_failure_repeat_failure_and_countdown_states() {
    for (succeeded, backoff, next_backoff) in [(false, 0, 3), (true, 0, 1), (false, 2, 1), (true, 2, 1)] {
        let input = b"old\nleft,\"right\"\n";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.location = 4;
        engine.interior_quotes = 4;
        engine.ascii_structural_backoff = backoff;
        engine.ascii_structural_succeeded = succeeded;
        // No whole-record parser means the structural probe must decline,
        // independently of this machine's available instruction sets.
        engine.owned_parser = None;
        engine.quoted_prefix_parser = None;
        engine.interior_prefix_parser = None;
        #[cfg(target_arch = "x86_64")]
        {
            engine.owned_quoted_clmul = None;
        }
        let mut output = RecordStorage::new();
        engine
            .parse_owned_record_mode::<Dynamic, true>(input, &mut output, 4, false)
            .unwrap();
        assert_eq!(output.iter().collect::<Vec<_>>(), [b"left".as_slice(), b"right"]);
        assert_eq!(engine.location, input.len());
        assert_eq!(engine.ascii_structural_backoff, next_backoff);
        assert_eq!(engine.ascii_structural_succeeded, succeeded);
        assert_eq!(engine.interior_quotes, 3);
    }
}

#[test]
fn byte_parsing_and_leading_quotes_do_not_spend_the_ascii_prediction_backoff() {
    for (input, certify) in [
        (b"old\nleft,\"right\"\n".as_slice(), false),
        (b"old\n\"left\",right\n".as_slice(), true),
    ] {
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.location = 4;
        engine.interior_quotes = 4;
        engine.ascii_structural_backoff = 2;
        engine.owned_parser = None;
        engine.quoted_prefix_parser = None;
        engine.interior_prefix_parser = None;
        #[cfg(target_arch = "x86_64")]
        {
            engine.owned_quoted_clmul = None;
        }
        let mut output = RecordStorage::new();
        if certify {
            engine.parse_owned_text_record::<Dynamic>(input, &mut output, 4, false).unwrap();
        } else {
            engine.parse_owned_record::<Dynamic>(input, &mut output, 4, false).unwrap();
        }
        assert_eq!(output.iter().collect::<Vec<_>>(), [b"left".as_slice(), b"right"]);
        assert_eq!(engine.location, input.len());
        assert_eq!(engine.ascii_structural_backoff, 2);
        assert_eq!(engine.interior_quotes, 3);
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn successful_ascii_structural_prediction_commits_the_relative_offset_and_remembers_success() {
    if !crate::search::avx2_available() {
        return;
    }
    let record = format!("head,\"{}\",tail\n", "a".repeat(40));
    let mut input = b"old\n".to_vec();
    input.extend_from_slice(record.as_bytes());
    input.resize(input.len() + 128, b'x');
    let mut engine = Engine::from_config(&input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    engine.location = 4;
    engine.interior_quotes = 4;
    engine.owned_quoted_clmul = None;
    let mut output = RecordStorage::new();
    engine.parse_owned_text_record::<Dynamic>(&input, &mut output, 4, false).unwrap();
    assert_eq!(
        output.iter().collect::<Vec<_>>(),
        [b"head".as_slice(), vec![b'a'; 40].as_slice(), b"tail"]
    );
    assert_eq!(engine.location, 4 + record.len());
    assert!(engine.ascii_structural_succeeded);
    assert_eq!(engine.ascii_structural_backoff, 0);
    assert_eq!(engine.interior_quotes, 3);
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
#[test]
fn quoted_window_accepts_exact_span_bounds_and_reserves_the_wire_size_once() {
    let input = b"\"value\"\n";
    let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    let mut output = RecordStorage::new();
    assert!(engine.try_parse_window_owned_quoted(input, &mut output, 0, input.len()));
    assert_eq!(output.iter().collect::<Vec<_>>(), [b"value".as_slice()]);
    assert_eq!(output.byte_capacity(), input.len());
    assert_eq!(engine.location, input.len());
    assert!(engine.terminated);
    assert_eq!(engine.interior_quotes, INTERIOR_QUOTE_RUN);
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
#[test]
fn window_quoted_probe_uses_its_exact_prefix_and_never_allocates_spans_for_slice_reads() {
    for windowed in [false, true] {
        for tag in [FormatTag::Csv, FormatTag::Custom] {
            for content_len in [124, 125, 126, 127] {
                let input = format!("\"{}\"\n", "a".repeat(content_len));
                let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
                settings.format_tag = tag;
                let mut engine = if windowed {
                    Engine::from_config_windowed(input.as_bytes(), settings)
                } else {
                    Engine::from_config(input.as_bytes(), settings)
                };
                let mut output = RecordStorage::new();
                engine
                    .parse_owned_record::<Dynamic>(input.as_bytes(), &mut output, 0, false)
                    .unwrap();
                assert_eq!(output.iter().collect::<Vec<_>>(), [vec![b'a'; content_len]]);
                assert_eq!(engine.location, input.len());
                assert_eq!(
                    engine.spans.capacity() != 0,
                    windowed && input.len() > WINDOW_OWNED_QUOTED_PROBE,
                    "windowed={windowed}, tag={tag:?}, content_len={content_len}"
                );
            }
        }
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
#[test]
fn a_plain_window_after_a_quoted_window_spends_instead_of_rearming_the_prediction() {
    let input = format!("\"{}\"\n{}\n", "a".repeat(160), "b".repeat(160));
    let mut engine = Engine::from_config_windowed(input.as_bytes(), ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    let mut output = RecordStorage::new();
    engine
        .parse_owned_record::<Dynamic>(input.as_bytes(), &mut output, 0, false)
        .unwrap();
    assert_eq!(engine.interior_quotes, INTERIOR_QUOTE_RUN);
    assert_eq!(output.iter().collect::<Vec<_>>(), [vec![b'a'; 160]]);
    let start = engine.location;
    output.clear_fields();
    engine
        .parse_owned_record::<Dynamic>(input.as_bytes(), &mut output, start, false)
        .unwrap();
    assert_eq!(output.iter().collect::<Vec<_>>(), [vec![b'b'; 160]]);
    assert_eq!(engine.location, input.len());
    assert_eq!(engine.interior_quotes, INTERIOR_QUOTE_RUN - 1);
}

#[test]
fn custom_field_limits_prevent_unchecked_window_quoted_parsing() {
    let input = format!("\"{}\"\n", "a".repeat(129));
    let mut engine = Engine::from_config_windowed(input.as_bytes(), ParserSettings::unheaded(Dialect::CSV, Limits::new(4096, 128, 64)));
    let error = engine
        .parse_owned_record::<Dynamic>(input.as_bytes(), &mut RecordStorage::new(), 0, false)
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 128 });
    assert_eq!(engine.spans.capacity(), 0);
}

#[test]
fn scalar_only_errors_are_not_reparsed_and_header_reparses_do_not_mark_nulls() {
    let dialect = Dialect::new(b',', b'"', RecordEnding::Newline, Escape::Backslash(b'\\')).unwrap();
    let input = b"\"bad\\q\"\n";
    let mut settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
    settings.skip_initial_space = true;
    let mut engine = Engine::from_config(input, settings);
    OWNED_SCALAR_QUOTE_SEARCHES.with(|count| count.set(0));
    let error = engine
        .read_physical_storage::<Dynamic>(input, &mut RecordStorage::new(), false)
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidEscape(b'q'));
    assert_eq!(OWNED_SCALAR_QUOTE_SEARCHES.with(core::cell::Cell::get), 1);

    for header in [false, true] {
        let input = b",long\n";
        let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::new(64, 2, 8));
        settings.nulls = Nulls::PostgresCsv;
        let mut engine = Engine::from_config(input, settings);
        let mut output = RecordStorage::new();
        let error = engine.read_physical_storage::<Dynamic>(input, &mut output, header).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 2 });
        assert_eq!(output.is_null(0), Some(!header));
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests retain Miri boundary coverage"
)]
fn selected_prefix_parsers_accept_exact_default_field_limits_without_scalar_rescanning() {
    for fields in [2, Limits::DEFAULT.max_fields] {
        let mut quoted = b"\"a\",".repeat(fields);
        *quoted.last_mut().unwrap() = b'\n';
        let mut engine = Engine::from_config(&quoted, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        let mut output = RecordStorage::new();
        OWNED_SCALAR_QUOTE_SEARCHES.with(|count| count.set(0));
        engine.parse_owned_record::<Dynamic>(&quoted, &mut output, 0, false).unwrap();
        assert_eq!(output.len(), fields);
        assert!(output.iter().all(|field| field == b"a"));
        assert_eq!(engine.location, quoted.len());
        assert_eq!(OWNED_SCALAR_QUOTE_SEARCHES.with(core::cell::Cell::get), 0);

        let mut input = b"a,\"b\",c\n".to_vec();
        let start = input.len();
        input.extend_from_slice(&b"a,".repeat(fields));
        *input.last_mut().unwrap() = b'\n';
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        output.clear_fields();
        engine.parse_owned_record::<Dynamic>(&input, &mut output, 0, false).unwrap();
        assert_eq!(engine.location, start);
        output.clear_fields();
        OWNED_SCALAR_FIELD_SEARCHES.with(|count| count.set(0));
        engine.parse_owned_record::<Dynamic>(&input, &mut output, start, false).unwrap();
        assert_eq!(output.len(), fields);
        assert!(output.iter().all(|field| field == b"a"));
        assert_eq!(engine.location, input.len());
        assert_eq!(OWNED_SCALAR_FIELD_SEARCHES.with(core::cell::Cell::get), 0);
    }
}

#[test]
fn selected_prefixes_and_resumed_quote_runs_do_not_repeat_scalar_field_searches() {
    for record in [
        b"\"a\",plain,\"b\",tail\n".as_slice(),
        b"head,\"a\",tail\n",
        b"head,\"a\",plain,\"b\",tail\n",
    ] {
        let mut input = b"a,\"b\",c\n".to_vec();
        let start = input.len();
        input.extend_from_slice(record);
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        let mut output = RecordStorage::new();
        OWNED_SCALAR_QUOTE_SEARCHES.with(|count| count.set(0));
        engine.parse_owned_record::<Dynamic>(&input, &mut output, 0, false).unwrap();
        assert_eq!(OWNED_SCALAR_QUOTE_SEARCHES.with(core::cell::Cell::get), 0);
        output.clear_fields();
        OWNED_SCALAR_FIELD_SEARCHES.with(|count| count.set(0));
        engine.parse_owned_record::<Dynamic>(&input, &mut output, start, false).unwrap();
        assert_eq!(engine.location, input.len());
        assert_eq!(OWNED_SCALAR_QUOTE_SEARCHES.with(core::cell::Cell::get), 0);
        assert_eq!(OWNED_SCALAR_FIELD_SEARCHES.with(core::cell::Cell::get), 0);
        let expected = if record.starts_with(b"head,") {
            if record.windows(5).any(|window| window == b"plain") {
                vec![b"head".as_slice(), b"a", b"plain", b"b", b"tail"]
            } else {
                vec![b"head".as_slice(), b"a", b"tail"]
            }
        } else {
            vec![b"a".as_slice(), b"plain", b"b", b"tail"]
        };
        assert_eq!(output.iter().collect::<Vec<_>>(), expected);
    }
}

#[test]
fn custom_owned_endings_keep_literal_cr_and_reject_crlf_after_a_closing_quote() {
    for ending in *b";|" {
        let dialect = Dialect::new(b',', b'"', RecordEnding::Byte(ending), Escape::DoubleQuote).unwrap();
        let input = [b'a', b'\r', ending];
        for scalar in [false, true] {
            let mut engine = Engine::from_config(&input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
            let mut output = RecordStorage::new();
            if scalar {
                assert!(engine.parse_owned_unquoted_field(&input, &mut output, 0, false).unwrap());
            } else {
                assert!(
                    engine
                        .try_parse_owned_plain_from_mode::<Dynamic, false>(&input, &mut output, 0, 0)
                        .unwrap()
                );
            }
            assert_eq!(output.iter().collect::<Vec<_>>(), [b"a\r".as_slice()]);
            assert_eq!(engine.location, input.len());
        }
        let input = [b'"', b'a', b'"', b'\r', b'\n', ending];
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
        let error = engine
            .parse_owned_record::<Dynamic>(&input, &mut RecordStorage::new(), 0, false)
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnexpectedByteAfterQuote(b'\r'));
        assert_eq!(error.location().byte, 3);
    }
}
