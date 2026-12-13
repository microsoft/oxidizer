// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use coseva_unsafe::storage::RecordStorage;

use super::*;
use crate::config::Recovery;
use crate::engine::Advance;
use crate::format::Dynamic;

const SELECTION_PATHS: [&str; 8] = [
    "batched_plain",
    "batched_plain_unchecked",
    "general_plain_fast",
    "positioned_owned_fast",
    "borrowed_fast_nulls",
    "owned_parser",
    "quoted_prefix_parser",
    "multi_quote_parser",
];

fn selection(engine: &Engine) -> [bool; 8] {
    [
        engine.batched_plain,
        engine.batched_plain_unchecked,
        engine.general_plain_fast,
        engine.positioned_owned_fast,
        engine.borrowed_fast_nulls,
        engine.owned_parser.is_some(),
        engine.quoted_prefix_parser.is_some(),
        engine.multi_quote_parser.is_some(),
    ]
}

fn assert_selection(engine: &Engine, expected: [bool; 8], case: &str) {
    let actual = selection(engine);
    for (index, path) in SELECTION_PATHS.iter().enumerate() {
        assert_eq!(actual[index], expected[index], "{case}: {path}");
    }
}

// Eligibility boundaries checked below:
// - `positioned_owned_fast` stays enabled for `skip blanks` and `comments`
//   because record positioning has already skipped ignored records before
//   materializing the owned row.
// - `borrowed_fast_nulls` applies only on the borrowed path for
//   `Nulls::PostgresCsv` with single-byte doubled-quote named dialects.
#[test]
fn parser_selection_retains_only_the_fast_paths_each_policy_allows() {
    let base = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
    let mut cases = vec![("default", base.clone(), [true, true, true, true, false, true, true, true], true)];
    let mut add = |name, settings: ParserSettings, flags, postgres_fast_nulls| {
        cases.push((name, settings, flags, postgres_fast_nulls));
    };

    let mut settings = base.clone();
    settings.limits = Limits::new(64, 16, 8);
    add("limits", settings, [true, false, true, false, false, false, false, false], false);
    let mut settings = base.clone();
    settings.field_count = FieldCount::Exact(2);
    add("width", settings, [true, true, true, false, false, false, false, false], false);
    let mut settings = base.clone();
    settings.trim = Whitespace::FIELDS;
    add("trim", settings, [true, true, true, false, false, false, false, false], false);
    let mut settings = base.clone();
    settings.blank_records = BlankRecords::Skip;
    add(
        "skip blanks",
        settings,
        [true, true, false, true, false, false, false, false],
        false,
    );
    let mut settings = base.clone();
    settings.syntax = Syntax::Compatible(Recovery::PERMISSIVE);
    add("recovery", settings, [true, true, true, false, false, false, false, false], false);
    let mut settings = base.clone();
    settings.skip_initial_space = true;
    add(
        "initial space",
        settings,
        [false, true, false, false, false, false, false, false],
        false,
    );
    let mut settings = base.clone();
    settings.nulls = Nulls::Mysql;
    add("mysql nulls", settings, [true, true, true, false, false, false, false, false], true);
    let mut settings = base.clone();
    settings.nulls = Nulls::PostgresCsv;
    add(
        "postgres nulls",
        settings,
        [true, true, true, false, true, false, false, false],
        true,
    );
    let mut settings = base.clone();
    settings.dialect.comment = Some(b'#');
    add("comments", settings, [true, true, false, true, false, false, false, false], false);
    let mut settings = base.clone();
    settings.dialect.delimiter = b'^';
    add(
        "custom delimiter",
        settings,
        [true, true, false, false, false, false, false, false],
        false,
    );
    let mut settings = base;
    settings.dialect.escape = Escape::Unquoted(b'\\');
    add(
        "unquoted escape",
        settings,
        [true, false, true, false, false, false, false, false],
        false,
    );

    for (name, settings, expected, postgres_fast_nulls) in cases {
        let engine = Engine::from_config(b"a,b\n", settings.clone());
        assert_selection(&engine, expected, name);
        assert!(engine.interior_prefix_parser.is_none(), "{name}: interior_prefix_parser");
        assert_eq!(
            engine.interior_handoff_parser.is_some(),
            engine.multi_quote_parser.is_some(),
            "{name}: interior_handoff_parser matches multi_quote_parser"
        );
        let mut postgres = settings;
        postgres.nulls = Nulls::PostgresCsv;
        let engine = Engine::from_config(b"a,b\n", postgres);
        assert_eq!(
            engine.borrowed_fast_nulls, postgres_fast_nulls,
            "{name}: borrowed_fast_nulls under PostgresCsv"
        );
    }
}

#[cfg(any(test, feature = "multibyte"))]
#[test]
fn a_named_delimiter_prefix_does_not_make_a_multibyte_dialect_eligible_for_single_byte_kernels() {
    let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
    settings.dialect.delimiter_tail = crate::config::Tail::of(b",,");
    let engine = Engine::from_config(b"a,,b\n", settings.clone());
    assert_selection(
        &engine,
        [true, true, false, false, false, false, false, false],
        "multibyte delimiter",
    );
    settings.nulls = Nulls::PostgresCsv;
    assert!(!Engine::from_config(b"a,,b\n", settings).borrowed_fast_nulls);
}

#[test]
fn a_growing_quoted_window_folds_embedded_lines_only_when_the_record_is_complete() {
    let input = b"\"a\nb\"\n";
    let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
    assert!(engine.windowed);
    for len in 1..input.len() {
        assert_eq!(engine.advance_window::<Dynamic>(&input[..len], false).unwrap(), Advance::NeedMore);
        assert_eq!(engine.folded_lines, 0);
    }
    assert_eq!(engine.advance_window::<Dynamic>(input, false).unwrap(), Advance::Record);
    assert_eq!(engine.record::<Dynamic>(input).unwrap().get(0), Some(b"a\nb".as_slice()));
    assert_eq!(engine.location(input).line, 3);
}

#[test]
fn named_dialects_select_parsers_that_decode_their_own_delimiters_and_escapes() {
    for (dialect, input, expected, quoted) in [
        (Dialect::TSV, &b"\"a\"\"b\"\tc\n"[..], &b"a\"b"[..], true),
        (Dialect::SEMICOLON, &b"\"a\"\"b\";c\n"[..], &b"a\"b"[..], true),
        (Dialect::PIPE, &b"\"a\"\"b\"|c\n"[..], &b"a\"b"[..], true),
        (Dialect::BACKSLASH_CSV, &b"\"a\\\"b\",c\n"[..], &b"a\"b"[..], false),
        (Dialect::BACKSLASH_TSV, &b"\"a\\\\b\"\tc\n"[..], &b"a\\b"[..], false),
    ] {
        for check_limit in [false, true] {
            let settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
            let engine = Engine::from_config_checking(input, settings, check_limit);
            assert_eq!(engine.quoted_prefix_parser.is_some(), quoted, "{dialect:?}");
            assert_eq!(engine.multi_quote_parser.is_some(), quoted, "{dialect:?}");
            let mut output = RecordStorage::new();
            assert_eq!(engine.owned_parser.unwrap()(input, &mut output), Some(input.len()));
            assert_eq!(output.iter().collect::<Vec<_>>(), [expected, b"c"]);
        }
    }
}

#[cfg(any(test, feature = "index"))]
#[test]
fn indexed_default_constructor_matches_generic_positioned_reads() {
    let input = b"ignored\n\"a\",b\nc,d\n";
    for limits in [Limits::DEFAULT, Limits::new(64, 16, 8)] {
        for line in [0, 7] {
            let location = Location {
                byte: 8,
                line,
                record: 19,
                field: 0,
            };
            let mut direct = Engine::from_default_csv_at(input, limits, location);
            let mut generic = Engine::from_config_at(input, ParserSettings::unheaded(Dialect::CSV, limits), location);
            assert_eq!(selection(&direct), selection(&generic));
            assert_eq!(direct.line_base, line.max(1));
            assert_eq!(direct.line_origin, 8);
            assert_eq!(direct.folded_upto, 8);
            for (range, index, fields) in [(8..14, 19, [b"a", b"b"]), (14..18, 20, [b"c", b"d"])] {
                let actual = direct.next_physical_record(input, false).unwrap().unwrap();
                let expected = generic.next_physical_record(input, false).unwrap().unwrap();
                assert_eq!(actual, expected);
                assert_eq!(actual.iter().collect::<Vec<_>>(), fields);
                assert_eq!(actual.byte_range(), range);
                assert_eq!(actual.index(), index);
            }
            assert!(direct.next_physical_record(input, false).unwrap().is_none());
            assert!(generic.next_physical_record(input, false).unwrap().is_none());
        }
    }
}
