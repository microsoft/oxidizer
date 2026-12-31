// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::ops::ControlFlow;

use coseva_unsafe::storage::RecordStorage;

use super::*;
use crate::error::ErrorKind;
use crate::format::Dynamic;

#[test]
fn resetting_a_window_restores_mysql_nulls_and_crlf_record_boundaries() {
    let input = b"left,\\N\r\n";
    let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    for (nulls, ending) in [
        (Nulls::Mysql, RecordEnding::Newline),
        (Nulls::None, RecordEnding::CrLf),
        (Nulls::None, RecordEnding::Newline),
        (Nulls::Mysql, RecordEnding::CrLf),
    ] {
        let mut settings = ParserSettings::unheaded(
            Dialect {
                record_ending: ending,
                ..Dialect::CSV
            },
            Limits::DEFAULT,
        );
        settings.nulls = nulls;
        engine.reset_for(&settings);
        let mut output = RecordStorage::new();
        assert!(engine.read_physical_storage::<Dynamic>(input, &mut output, false).unwrap());
        assert_eq!(output.len(), 2);
        assert_eq!(output.get(0), Some(b"left".as_slice()));
        assert_eq!(output.get(1), Some(if nulls == Nulls::Mysql { b"".as_slice() } else { b"\\N" }));
        assert_eq!(output.is_null(1), Some(nulls == Nulls::Mysql));
        assert_eq!((engine.location, engine.record_index), (input.len(), 1));
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
)]
fn a_non_csv_growing_window_keeps_field_checks_enabled_after_its_initial_empty_input() {
    let limit = Limits::DEFAULT.max_field_bytes;
    let mut input = Vec::with_capacity(limit + 4);
    let mut output = RecordStorage::new();
    for quoted in [false, true] {
        for len in [limit, limit + 1] {
            input.clear();
            if quoted {
                input.push(b'"');
            }
            input.resize(input.len() + len, b'x');
            if quoted {
                input.push(b'"');
            }
            input.push(b'\n');
            let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::TSV, Limits::DEFAULT));
            output.clear_fields();
            let result = engine.read_physical_storage::<Dynamic>(&input, &mut output, false);
            if len == limit {
                assert!(result.unwrap());
                let start = usize::from(quoted);
                assert_eq!(output.get(0), Some(&input[start..start + len]));
            } else {
                let error = result.expect_err("the widened field exceeds the configured limit");
                assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit });
            }
        }
    }
}

#[test]
fn default_csv_selection_does_not_repeat_generic_owned_parser_dispatch() {
    let input = b"a,b\n";
    OWNED_DISPATCHES.set(0);
    let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    let mut output = RecordStorage::new();
    assert!(engine.read_physical_storage::<Dynamic>(input, &mut output, false).unwrap());
    assert_eq!(output.iter().collect::<Vec<_>>(), [b"a", b"b"]);
    assert_eq!(OWNED_DISPATCHES.get(), 0);
}

#[test]
fn reselection_erases_stale_parsers_and_fast_flags_instead_of_relying_on_constructor_defaults() {
    for case in 0..7 {
        let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        match case {
            1 => settings.skip_initial_space = true,
            2 => settings.nulls = Nulls::PostgresCsv,
            3 => settings.dialect.quote = b'\'',
            4 => settings.dialect.record_ending = RecordEnding::Byte(b'\n'),
            5 => settings.dialect.escape = Escape::Backslash(b'\\'),
            6 => settings.dialect.escape = Escape::Backslash(b'!'),
            _ => {}
        }
        let mut engine = Engine::from_config(b"", settings.clone());
        engine.borrowed_fast_nulls = true;
        engine.batched_plain = false;
        engine.batched_plain_unchecked = false;
        engine.positioned_owned_fast = true;
        engine.general_plain_fast = false;
        engine.owned_parser = Some(try_parse_default_record::<false>);
        engine.quoted_prefix_parser = Some(try_parse_default_quoted_record::<false>);
        engine.interior_prefix_parser = Some(try_parse_default_quoted_record::<false>);
        engine.multi_quote_parser = Some(try_parse_default_quoted_record::<false>);
        engine.interior_handoff_parser = Some(try_parse_default_quoted_record::<false>);
        engine.select_parsers(&settings, true);
        assert_eq!(engine.batched_plain, case != 1, "case {case}");
        assert!(engine.batched_plain_unchecked, "case {case}");
        assert_eq!(engine.general_plain_fast, case != 1, "case {case}");
        assert_eq!(engine.positioned_owned_fast, case == 0, "case {case}");
        assert_eq!(engine.borrowed_fast_nulls, case == 2, "case {case}");
        assert!(engine.interior_prefix_parser.is_none(), "case {case}");
        assert_eq!(engine.owned_parser.is_some(), case == 0 || case == 5, "case {case}");
        assert_eq!(engine.quoted_prefix_parser.is_some(), case == 0, "case {case}");
        assert_eq!(engine.multi_quote_parser.is_some(), case == 0, "case {case}");
        assert_eq!(engine.interior_handoff_parser.is_some(), case == 0, "case {case}");
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
)]
fn named_constructor_dispatches_every_selected_quoted_parser_with_the_actual_delimiter() {
    let mut oversized = vec![b'x'; Limits::DEFAULT.max_field_bytes + 1];
    oversized.push(b'\n');
    let mut quoted_oversized = vec![b'"'];
    quoted_oversized.extend_from_slice(&oversized[..oversized.len() - 1]);
    quoted_oversized.extend_from_slice(b"\"\n");
    for (dialect, delimiter) in [
        (Dialect::CSV, b','),
        (Dialect::TSV, b'\t'),
        (Dialect::SEMICOLON, b';'),
        (Dialect::PIPE, b'|'),
    ] {
        for checked in [false, true] {
            let settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
            let engine = Engine::from_config_checking(b"", settings, checked);
            let mut output = RecordStorage::new();
            assert_eq!(engine.owned_parser.unwrap()(&oversized, &mut output).is_some(), !checked);
            let mut input = b"\"left\"".to_vec();
            input.push(delimiter);
            input.extend_from_slice(b"\"right\"\n");
            for parser in [
                engine.quoted_prefix_parser,
                engine.interior_handoff_parser,
                engine.multi_quote_parser,
            ] {
                let mut output = RecordStorage::new();
                assert_eq!(parser.unwrap()(&quoted_oversized, &mut output).is_some(), !checked);
                output.clear_fields();
                assert_eq!(
                    parser.unwrap()(&input, &mut output),
                    Some(ControlFlow::Break(input.len())),
                    "{dialect:?}, checked={checked}"
                );
                assert_eq!(output.iter().collect::<Vec<_>>(), [b"left".as_slice(), b"right"]);
            }
            assert_eq!(engine.kernel_delimiter, (delimiter != b',').then_some(delimiter));
            assert_eq!(engine.plain_delimiter, Some(delimiter));
        }
    }
}

#[cfg(any(test, feature = "index"))]
#[test]
#[cfg_attr(
    miri,
    ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
)]
fn indexed_constructors_select_the_field_limit_mode_at_the_exact_input_boundary() {
    let limit = Limits::DEFAULT.max_field_bytes;
    let mut probe = vec![b'x'; limit + 1];
    probe.push(b'\n');
    let mut quoted_probe = vec![b'"'];
    quoted_probe.extend_from_slice(&probe[..probe.len() - 1]);
    quoted_probe.extend_from_slice(b"\"\n");
    for len in [limit, limit + 1] {
        let input = vec![b'x'; len];
        let location = Location {
            byte: 3,
            line: 0,
            record: 17,
            field: 0,
        };
        for engine in [
            Engine::from_default_csv_at(&input, Limits::DEFAULT, location),
            Engine::from_config_at(&input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT), location),
        ] {
            let mut output = RecordStorage::new();
            assert_eq!(engine.owned_parser.unwrap()(&probe, &mut output).is_some(), len == limit);
            for parser in [
                engine.quoted_prefix_parser,
                engine.multi_quote_parser,
                engine.interior_handoff_parser,
            ] {
                output.clear_fields();
                assert_eq!(parser.unwrap()(&quoted_probe, &mut output).is_some(), len == limit);
            }
            assert_eq!((engine.line_base, engine.line_origin, engine.folded_upto), (1, 3, 3));
            assert_eq!((engine.location, engine.record_index, engine.folded_lines), (3, 17, 0));
            assert!(!engine.speculative_window);
            assert!(!engine.windowed);
            assert!(!engine.consume_first_record);
            assert!(!engine.header_lookup_ready);
            assert!(engine.headers_initialized);
            assert!(!engine.skip_initial_space);
            assert!(!engine.general_parsing);
            assert!(engine.plain_kernel);
            assert_eq!(engine.plain_delimiter, Some(b','));
            assert!(!engine.record_pass);
            assert_eq!(
                (engine.interior_quotes, engine.borrowed_quotes, engine.ascii_structural_backoff),
                (0, 0, 0)
            );
            assert!(!engine.ascii_structural_succeeded);
            assert!(!engine.skips_records);
            assert!(!engine.staged_valid);
            assert!(!engine.staged_form_owned);
            assert_eq!(engine.spans.capacity(), 0);
            assert_eq!(engine.owned_hint, (0, 0));
            assert_eq!((engine.filter_backoff, engine.cursor_index), (0, 0));
            assert!(!engine.terminated);
            #[cfg(any(test, feature = "serde"))]
            {
                let mut engine = engine;
                assert!(!engine.serde_cache.is_ready());
                engine.ensure_headers_synced(&input).unwrap();
                assert!(engine.serde_cache.is_ready());
            }
        }
    }
}
