// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;
use crate::config::{Dialect, ParserSettings, Recovery, Tail};

#[test]
fn direct_owned_general_reads_avoid_allocating_an_intermediate_borrowed_record() {
    let input = b"a^b\n";
    for mysql in [false, true] {
        let mut settings = ParserSettings::unheaded(
            Dialect {
                delimiter: b'^',
                escape: if mysql { Escape::Mysql } else { Escape::DoubleQuote },
                ..Dialect::CSV
            },
            Limits::DEFAULT,
        );
        if mysql {
            settings.nulls = Nulls::Mysql;
        } else {
            settings.trim = Whitespace::FIELDS.unquoted_only();
        }
        let mut engine = Engine::from_config(input, settings);
        let mut output = RecordStorage::new();
        assert!(engine.read_physical_storage::<Dynamic>(input, &mut output, false).unwrap());
        assert_eq!(output.iter().collect::<Vec<_>>(), [b"a", b"b"]);
        assert_eq!(engine.spans.capacity(), 0);
        assert_eq!(engine.spans.scratch_capacity(), 0);
    }
}

#[test]
fn forced_general_parser_declines_direct_owned_readers_and_uses_span_fallback() {
    for mysql in [false, true] {
        let input = if mysql {
            b"h1^h2\n\\N^a\\tb\n".as_slice()
        } else {
            b"h1^h2\n a ^ b \n".as_slice()
        };
        let mut settings = ParserSettings::unheaded(
            Dialect {
                delimiter: b'^',
                escape: if mysql { Escape::Mysql } else { Escape::DoubleQuote },
                ..Dialect::CSV
            },
            Limits::DEFAULT,
        );
        settings.force_general_parser = true;
        if mysql {
            settings.nulls = Nulls::Mysql;
        } else {
            settings.trim = Whitespace::FIELDS.unquoted_only();
        }
        let mut engine = Engine::from_config(input, settings);
        let mut output = RecordStorage::new();
        let probe = if mysql {
            engine.try_read_general_mysql_direct(input, &mut output, true)
        } else {
            engine.try_read_general_direct(input, &mut output, true)
        };
        assert_eq!(probe, DirectReadOutcome::Fallback);
        assert!(engine.read_physical_storage::<Dynamic>(input, &mut output, true).unwrap());
        assert_eq!(output.iter().collect::<Vec<_>>(), [b"h1", b"h2"]);
        assert!(engine.spans.capacity() > 0, "forced general parser must run the span-based path");

        assert!(engine.read_physical_storage::<Dynamic>(input, &mut output, false).unwrap());
        if mysql {
            assert_eq!(output.iter().collect::<Vec<_>>(), [b"".as_slice(), b"a\tb"]);
            assert_eq!(output.is_null(0), Some(true));
        } else {
            assert_eq!(output.iter().collect::<Vec<_>>(), [b"a", b"b"]);
        }
    }
}

#[test]
fn final_unquoted_fields_respect_header_only_trimming() {
    for input in [b"a; b \n".as_slice(), b"a;\" b \"\n"] {
        for header in [false, true] {
            let mut settings = ParserSettings::unheaded(Dialect::SEMICOLON, Limits::DEFAULT);
            settings.trim = Whitespace::HEADERS;
            let mut engine = Engine::from_config(input, settings);
            let mut output = RecordStorage::new();
            assert_eq!(
                engine.try_read_general_direct(input, &mut output, header),
                DirectReadOutcome::Committed
            );
            assert_eq!(
                output.iter().collect::<Vec<_>>(),
                [b"a".as_slice(), if header { b"b" } else { b" b " }]
            );
            assert!(!output.null_aware());
        }
    }
}

#[test]
fn mysql_carriage_returns_before_delimiters_are_field_content_not_record_endings() {
    let input = b"a\r\tb\n";
    let mut settings = ParserSettings::unheaded(Dialect::MYSQL, Limits::DEFAULT);
    settings.nulls = Nulls::Mysql;
    let mut engine = Engine::from_config(input, settings);
    let mut output = RecordStorage::new();
    assert_eq!(
        engine.try_read_general_mysql_direct(input, &mut output, false),
        DirectReadOutcome::Committed
    );
    assert_eq!(output.iter().collect::<Vec<_>>(), [b"a\r".as_slice(), b"b"]);
}

#[test]
fn direct_general_fallback_clears_fields_after_each_ambiguous_suffix() {
    for input in [
        b"first,second,".as_slice(),
        b"first,\"a\"x\n",
        b"first,second\r",
        b"first,seco\"nd\n",
    ] {
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        let mut output = RecordStorage::new();
        assert_eq!(
            engine.try_read_general_direct(input, &mut output, false),
            DirectReadOutcome::Fallback
        );
        assert!(output.is_empty());
        assert_eq!((engine.location, engine.record_index), (0, 0));
    }
}

#[cfg(any(test, feature = "multibyte"))]
#[test]
fn mysql_multibyte_delimiters_use_the_full_parser_without_splitting_the_tail() {
    let input = b"left||right\n";
    let mut settings = ParserSettings::unheaded(
        Dialect {
            delimiter: b'|',
            delimiter_tail: Tail::of(b"||"),
            escape: Escape::Mysql,
            ..Dialect::CSV
        },
        Limits::DEFAULT,
    );
    settings.nulls = Nulls::Mysql;
    let mut engine = Engine::from_config(input, settings);
    let mut output = RecordStorage::new();
    output.append_field(b"retained");
    assert_eq!(
        engine.try_read_general_mysql_direct(input, &mut output, false),
        DirectReadOutcome::Fallback
    );
    assert_eq!(output.iter().collect::<Vec<_>>(), [b"retained"]);
    assert!(engine.read_physical_storage::<Dynamic>(input, &mut output, false).unwrap());
    assert_eq!(output.iter().collect::<Vec<_>>(), [b"left".as_slice(), b"right"]);
}

#[test]
fn direct_general_reads_commit_exact_ranges_and_respect_trim_scope() {
    let input = b"old\n  a ;\" b \";\r\nnext\n";
    for (trim, header, expected) in [
        (Whitespace::HEADERS, true, [&b"a"[..], &b"b"[..], &b""[..]]),
        (Whitespace::HEADERS, false, [&b"  a "[..], &b" b "[..], &b""[..]]),
        (Whitespace::FIELDS.unquoted_only(), false, [&b"a"[..], &b" b "[..], &b""[..]]),
    ] {
        let mut settings = ParserSettings::unheaded(Dialect::SEMICOLON, Limits::DEFAULT);
        settings.trim = trim;
        let mut engine = Engine::from_config(input, settings);
        engine.location = 4;
        engine.record_index = 7;
        let mut output = RecordStorage::new();
        output.append_field(b"stale");
        assert_eq!(
            engine.try_read_general_direct(input, &mut output, header),
            DirectReadOutcome::Committed
        );
        assert_eq!(output.iter().collect::<Vec<_>>(), expected);
        assert!(!output.null_aware());
        assert_eq!(engine.location, 17);
        assert_eq!(engine.record_index, 8);
        assert!(!engine.terminated);
        assert_eq!(
            engine.try_read_general_direct(input, &mut output, header),
            DirectReadOutcome::Committed
        );
        assert_eq!(output.iter().collect::<Vec<_>>(), [b"next"]);
        assert!(engine.terminated);
    }
}

#[test]
fn direct_general_fallback_clears_partial_fields_without_committing_the_cursor() {
    for (input, expected) in [
        (&b"first,\"a\"\"b\",last\n"[..], [&b"first"[..], &b"a\"b"[..], &b"last"[..]]),
        (&b"first,\"a\nb\",last\n"[..], [&b"first"[..], &b"a\nb"[..], &b"last"[..]]),
        (&b"first,second,last"[..], [&b"first"[..], &b"second"[..], &b"last"[..]]),
    ] {
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.record_index = 3;
        let mut output = RecordStorage::new();
        output.append_field(b"stale");
        assert_eq!(
            engine.try_read_general_direct(input, &mut output, false),
            DirectReadOutcome::Fallback
        );
        assert_eq!(output.len(), 0);
        assert_eq!(engine.location, 0);
        assert_eq!(engine.record_index, 3);
        assert!(!engine.terminated);
        let record = engine.next_physical_record(input, false).unwrap().unwrap();
        assert_eq!(record.iter().collect::<Vec<_>>(), expected);
        assert_eq!(record.byte_range(), 0..input.len());
        assert_eq!(record.index(), 3);
    }
}

#[cfg(any(test, feature = "multibyte"))]
#[test]
fn direct_general_multibyte_delimiters_require_the_complete_tail() {
    let input = b"one|x||\"two\"||\r\n";
    let settings = ParserSettings::unheaded(
        Dialect {
            delimiter: b'|',
            delimiter_tail: Tail::of(b"||"),
            ..Dialect::CSV
        },
        Limits::DEFAULT,
    );
    let mut engine = Engine::from_config(input, settings);
    let mut output = RecordStorage::new();
    assert_eq!(
        engine.try_read_general_direct(input, &mut output, false),
        DirectReadOutcome::Committed
    );
    assert_eq!(output.iter().collect::<Vec<_>>(), [&b"one|x"[..], &b"two"[..], &b""[..]],);
    assert_eq!(engine.location, input.len());
    assert!(engine.terminated);

    for (input, matches) in [(&b"||"[..], true), (&b"|x"[..], false), (&b"|"[..], false), (&b"x|"[..], false)] {
        assert_eq!(Engine::matches_general_delim(input, 0, b'|', b"|"), matches);
    }
}

#[test]
fn mysql_direct_reads_decode_multiple_escapes_and_only_mark_whole_null_fields() {
    let input = b"old\nab\\tcd\\n\\qtail,\\N,x\\N,\\\\N,\\0\\b\\r\\Z,,\\Ntail\r\n";
    for header in [false, true] {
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
        engine.record_index = 11;
        let mut output = RecordStorage::new();
        output.append_field(b"stale");
        assert_eq!(
            engine.try_read_general_mysql_direct(input, &mut output, header),
            DirectReadOutcome::Committed
        );
        assert_eq!(
            output.iter().collect::<Vec<_>>(),
            [
                &b"ab\tcd\nqtail"[..],
                if header { &b"N"[..] } else { &b""[..] },
                &b"xN"[..],
                &b"\\N"[..],
                &b"\0\x08\r\x1a"[..],
                &b""[..],
                &b"Ntail"[..],
            ]
        );
        assert_eq!(output.null_aware(), !header);
        assert_eq!(output.is_null(1), Some(!header));
        assert_eq!(output.is_null(5), Some(false));
        assert_eq!(engine.location, input.len());
        assert_eq!(engine.record_index, 12);
        assert!(engine.terminated);
    }
}

#[test]
fn mysql_direct_read_preserves_an_escaped_physical_carriage_return() {
    for input in [b"a,\\\r\n".as_slice(), b"a,\\\r\r\n"] {
        let mut settings = ParserSettings::unheaded(
            Dialect {
                escape: Escape::Mysql,
                ..Dialect::CSV
            },
            Limits::DEFAULT,
        );
        settings.nulls = Nulls::Mysql;
        let mut engine = Engine::from_config(input, settings);
        let mut output = RecordStorage::new();
        assert_eq!(
            engine.try_read_general_mysql_direct(input, &mut output, false),
            DirectReadOutcome::Committed
        );
        assert_eq!(output.iter().collect::<Vec<_>>(), [b"a".as_slice(), b"\r"]);
        assert_eq!(engine.location, input.len());
        assert!(engine.terminated);
    }
}

#[test]
fn mysql_direct_read_declines_incomplete_escapes_without_leaving_partial_fields() {
    for input in [b"a,b\\".as_slice(), b"a,b\\\n"] {
        let mut settings = ParserSettings::unheaded(
            Dialect {
                escape: Escape::Mysql,
                ..Dialect::CSV
            },
            Limits::DEFAULT,
        );
        settings.nulls = Nulls::Mysql;
        let mut engine = Engine::from_config(input, settings);
        let mut output = RecordStorage::new();
        assert_eq!(
            engine.try_read_general_mysql_direct(input, &mut output, false),
            DirectReadOutcome::Fallback
        );
        assert!(output.is_empty());
        assert_eq!((engine.location, engine.record_index), (0, 0));
    }
}

#[test]
fn mysql_escape_segments_decode_complete_pairs_and_preserve_output_prefixes() {
    let input = b"prefix--ab\\tcd\\\\ef\\\\--suffix";
    let start = 8;
    let end = input.len() - b"--suffix".len();
    let mut output = RecordStorage::new();
    output.append_field(b"existing");
    Engine::append_mysql_escaped_field(&mut output, input, start, end, start + 2, false);
    assert_eq!(output.iter().collect::<Vec<_>>(), [&b"existing"[..], &b"ab\tcd\\ef\\"[..]]);
}

#[test]
fn mysql_direct_quoting_fallback_does_not_accept_quoted_nulls_as_unquoted_nulls() {
    let input = b"a,\"\\N\"\n";
    let mut settings = ParserSettings::unheaded(
        Dialect {
            escape: Escape::Mysql,
            ..Dialect::CSV
        },
        Limits::DEFAULT,
    );
    settings.nulls = Nulls::Mysql;
    let mut engine = Engine::from_config(input, settings.clone());
    let mut output = RecordStorage::new();
    assert_eq!(
        engine.try_read_general_mysql_direct(input, &mut output, false),
        DirectReadOutcome::Fallback
    );
    assert_eq!(output.len(), 0);
    assert_eq!(engine.location, 0);
    let record = engine.next_physical_record(input, false).unwrap().unwrap();
    assert_eq!(record.get(1), Some(&b"N"[..]));
    assert_eq!(record.is_null(1), Some(false));

    settings.syntax = Syntax::Compatible(Recovery::NONE);
    let mut unquoted = Engine::from_config(input, settings);
    assert_eq!(
        unquoted.try_read_general_mysql_direct(input, &mut output, false),
        DirectReadOutcome::Committed
    );
    assert_eq!(output.iter().collect::<Vec<_>>(), [&b"a"[..], &b"\"N\""[..]]);
    assert_eq!(output.is_null(1), Some(false));
}
