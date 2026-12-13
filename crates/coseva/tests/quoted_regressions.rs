// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Small expected-result oracles for the long quoted differential corpus.

#![cfg(feature = "test-util")]

mod common;

use common::{FrontEnd, ReadPath, parse_rows};
use coseva::config::{FormatOptions, Headers, Limits, ParseOptions};
use coseva::{ErrorKind, Location};

fn for_readers(mut check: impl FnMut(FrontEnd, ReadPath, bool)) {
    for frontend in [
        FrontEnd::Slice,
        FrontEnd::Io(1),
        FrontEnd::Io(64),
        FrontEnd::Push(1),
        FrontEnd::Push(64),
    ] {
        for path in [ReadPath::Borrowed, ReadPath::Bytes, ReadPath::Text] {
            for general in [false, true] {
                check(frontend, path, general);
            }
        }
    }
}

fn assert_rows(input: &[u8], format: FormatOptions, options: &ParseOptions, expected: &[&[&[u8]]]) {
    let expected: Vec<Vec<Vec<u8>>> = expected
        .iter()
        .map(|row| row.iter().map(|field| field.to_vec()).collect())
        .collect();
    for_readers(|frontend, path, general| {
        let rows = parse_rows(
            input,
            format,
            options.clone().headers(Headers::None).force_general_parser(general),
            frontend,
            path,
        )
        .expect("valid quoted records");
        assert_eq!(rows, expected, "{frontend:?}/{path:?}/general={general}: {input:?}");
    });
}

fn assert_error(input: &[u8], options: &ParseOptions, expected: ErrorKind, location: Location) {
    for_readers(|frontend, path, general| {
        let error = parse_rows(
            input,
            FormatOptions::CSV,
            options.clone().headers(Headers::None).force_general_parser(general),
            frontend,
            path,
        )
        .expect_err("invalid quoted records");
        assert_eq!(
            (error.kind(), error.location()),
            (expected, location),
            "{frontend:?}/{path:?}/general={general}: {input:?}",
        );
    });
}

#[test]
fn doubled_quotes_preserve_each_copied_segment_and_the_final_tail() {
    assert_rows(
        b"\"a\"\"b\"\"c\",tail\r\n\"\"\"\",last\n\"plain\",end",
        FormatOptions::CSV,
        &ParseOptions::new(),
        &[&[b"a\"b\"c", b"tail"], &[b"\"", b"last"], &[b"plain", b"end"]],
    );
}

#[test]
fn unquoted_tails_strip_cr_only_before_a_record_terminator() {
    for (input, expected) in [
        (b"\"q\",tail\r\n".as_slice(), b"tail".as_slice()),
        (b"\"q\",tail\n", b"tail"),
        (b"\"q\",\r\n", b""),
        (b"\"q\",\n", b""),
        (b"\"q\",tail\r", b"tail\r"),
        (b"\"q\",\r", b"\r"),
    ] {
        assert_rows(input, FormatOptions::CSV, &ParseOptions::new(), &[&[b"q", expected]]);
    }
}

#[test]
fn doubled_quotes_and_closing_quotes_cross_structural_blocks() {
    for offset in [62, 63, 64, 126, 127, 128] {
        let prefix = "a".repeat(offset);
        let input = format!("\"{prefix}\"\"b\",end\n\"{prefix}\",last\n");
        let escaped = format!("{prefix}\"b");
        assert_rows(
            input.as_bytes(),
            FormatOptions::CSV,
            &ParseOptions::new(),
            &[&[escaped.as_bytes(), b"end"], &[prefix.as_bytes(), b"last"]],
        );
    }
}

#[test]
fn embedded_delimiters_and_line_breaks_are_quoted_data_in_every_format() {
    for (format, delimiter) in [
        (FormatOptions::CSV, ','),
        (FormatOptions::TSV, '\t'),
        (FormatOptions::SEMICOLON, ';'),
        (FormatOptions::PIPE, '|'),
    ] {
        let input = format!("\"a{delimiter}b\r\nc\"{delimiter}\"d\"\"e\"\r\n");
        let first = format!("a{delimiter}b\r\nc");
        assert_rows(input.as_bytes(), format, &ParseOptions::new(), &[&[first.as_bytes(), b"d\"e"]]);
    }
}

#[test]
fn malformed_quotes_report_the_original_byte_record_and_field() {
    for (input, kind, byte, field) in [
        (
            b"\"ok\",a\n\"bad\"x,z\n".as_slice(),
            ErrorKind::UnexpectedByteAfterQuote(b'x'),
            12,
            1,
        ),
        (b"\"ok\",a\nraw\"bad,z\n", ErrorKind::UnexpectedQuote, 10, 0),
        (b"\"ok\",a\n\"bad", ErrorKind::UnterminatedQuotedField, 11, 0),
    ] {
        assert_error(
            input,
            &ParseOptions::new(),
            kind,
            Location {
                byte,
                line: 2,
                record: 1,
                field,
            },
        );
    }
}

#[test]
fn a_doubled_quote_crossing_the_field_window_reports_the_raw_limit() {
    assert_error(
        b"\"a\"\"\"\"b\",x\n",
        &ParseOptions::new().limits(Limits::new(Limits::DEFAULT.max_record_bytes, 3, Limits::DEFAULT.max_fields)),
        ErrorKind::FieldTooLarge { limit: 3 },
        Location {
            byte: 5,
            line: 1,
            record: 0,
            field: 0,
        },
    );
}

#[test]
fn a_quoted_record_limit_is_relative_to_its_nonzero_start() {
    assert_error(
        b"p,q\n\"ab\"\"cd\",x\n",
        &ParseOptions::new().limits(Limits::new(6, Limits::DEFAULT.max_field_bytes, Limits::DEFAULT.max_fields)),
        ErrorKind::RecordTooLarge { limit: 6 },
        Location {
            byte: 11,
            line: 2,
            record: 1,
            field: 0,
        },
    );
}

#[test]
fn an_unquoted_tail_cannot_extend_a_quoted_record_past_its_limit() {
    assert_error(
        b"\"q\",tail\n",
        &ParseOptions::new().limits(Limits::new(8, Limits::DEFAULT.max_field_bytes, Limits::DEFAULT.max_fields)),
        ErrorKind::RecordTooLarge { limit: 8 },
        Location {
            byte: 9,
            line: 2,
            record: 0,
            field: 2,
        },
    );
}
