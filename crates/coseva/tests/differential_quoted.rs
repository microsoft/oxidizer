// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Long quoted-input corpus, isolated so baseline budgets apply separately.

#![cfg(feature = "test-util")]

mod common;

use std::sync::OnceLock;

use common::differential::{Generator, Target, assert_frontend_matches_general_parser, assert_target_matches_general_parser};
use common::{FrontEnd, ReadPath};
use coseva::config::{FieldCount, FormatOptions, Limits, ParseOptions};

/// A document of records shaped like real quoted CSV: long quoted fields that
/// cross 64-byte blocks, doubled quotes, embedded delimiters and line breaks,
/// CRLF endings, and the occasional malformed field.
fn structured_quoted_document(generator: &mut Generator, delimiter: u8) -> Vec<u8> {
    let mut input = Vec::new();
    for _ in 0..=generator.pick(12) {
        for index in 0..=generator.pick(8) {
            if index > 0 {
                input.push(delimiter);
            }
            match generator.pick(40) {
                0..=15 => {
                    for _ in 0..generator.pick(30) {
                        input.push(b"ab 1"[generator.pick(4)]);
                    }
                }
                16..=38 => {
                    input.push(b'"');
                    for _ in 0..generator.pick(150) {
                        let byte = [b'a', b'b', b' ', b'\n', b'\r', b'"', delimiter][generator.pick(7)];
                        input.push(byte);
                        if byte == b'"' {
                            input.push(b'"');
                        }
                    }
                    input.push(b'"');
                }
                _ => {
                    let corrupt: [&[u8]; 6] = [b"a\"b", b"\"a\"b", b" \"a\"", b"\"a\"\r", b"\"a\"\"\"", b"\""];
                    input.extend_from_slice(corrupt[generator.pick(corrupt.len())]);
                }
            }
        }
        if generator.pick(3) == 0 {
            input.push(b'\r');
        }
        input.push(b'\n');
    }
    if generator.pick(4) == 0 {
        input.pop();
    }
    input
}

struct QuotedCase {
    input: Vec<u8>,
    format: FormatOptions,
    options: ParseOptions,
    capacity: usize,
}

fn quoted_cases() -> &'static [QuotedCase] {
    static CASES: OnceLock<Vec<QuotedCase>> = OnceLock::new();
    CASES.get_or_init(generate_quoted_cases)
}

fn generate_quoted_cases() -> Vec<QuotedCase> {
    let formats = [
        (FormatOptions::CSV, b','),
        (FormatOptions::TSV, b'\t'),
        (FormatOptions::SEMICOLON, b';'),
        (FormatOptions::PIPE, b'|'),
    ];
    let variants = [
        ParseOptions::new().field_count(FieldCount::MatchFirst),
        ParseOptions::new().limits(Limits::new(Limits::DEFAULT.max_record_bytes, Limits::DEFAULT.max_field_bytes, 5)),
        ParseOptions::new().limits(Limits::new(Limits::DEFAULT.max_record_bytes, 4, Limits::DEFAULT.max_fields)),
        ParseOptions::new().limits(Limits::new(Limits::DEFAULT.max_record_bytes, 70, Limits::DEFAULT.max_fields)),
        ParseOptions::new().limits(Limits::new(160, Limits::DEFAULT.max_field_bytes, Limits::DEFAULT.max_fields)),
        ParseOptions::new().limits(Limits::new(200, 64, 6)),
    ];
    let mut generator = Generator(0x3C_A9_5E_17_B2_60_D4_8F);
    let count = common::iterations(3_000, 4);
    let mut cases = Vec::with_capacity(count);
    for _ in 0..count {
        let (format, delimiter) = formats[generator.pick(formats.len())];
        let input = structured_quoted_document(&mut generator, delimiter);
        let options = if generator.pick(3) == 0 {
            variants[generator.pick(variants.len())].clone()
        } else {
            ParseOptions::new()
        };
        let capacity = [64, 97, 256, 4096][generator.pick(4)];
        cases.push(QuotedCase {
            input,
            format,
            options,
            capacity,
        });
    }
    cases
}

// Keep every original document/path combination, but let mutation testing select
// a reader and record representation without repeating the rest of the matrix.
fn assert_snapshot_corpus(frontend: fn(usize) -> FrontEnd, path: ReadPath) {
    for (index, case) in quoted_cases().iter().enumerate() {
        assert_frontend_matches_general_parser(
            &case.input,
            case.format,
            &case.options,
            frontend(case.capacity),
            path,
            &format!("case {index}"),
        );
    }
}

fn assert_target_corpus(target: Target, capacity: fn(usize) -> Option<usize>) {
    for (index, case) in quoted_cases().iter().enumerate() {
        assert_target_matches_general_parser(
            &case.input,
            case.format,
            &case.options,
            target,
            capacity(case.capacity),
            &format!("case {index}"),
        );
    }
}

macro_rules! snapshot_tests {
    ($module:ident, $frontend:expr) => {
        mod $module {
            use super::*;

            #[test]
            fn borrowed_records_match_the_general_parser() {
                assert_snapshot_corpus($frontend, ReadPath::Borrowed);
            }

            #[test]
            fn byte_records_match_the_general_parser() {
                assert_snapshot_corpus($frontend, ReadPath::Bytes);
            }

            #[test]
            fn text_records_match_the_general_parser() {
                assert_snapshot_corpus($frontend, ReadPath::Text);
            }
        }
    };
}

snapshot_tests!(slice, |_| FrontEnd::Slice);
snapshot_tests!(io_bytewise, |_| FrontEnd::Io(1));
snapshot_tests!(io_buffered, FrontEnd::Io);
snapshot_tests!(push_bytewise, |_| FrontEnd::Push(1));
snapshot_tests!(push_buffered, FrontEnd::Push);

macro_rules! target_tests {
    ($module:ident, $capacity:expr) => {
        mod $module {
            use super::*;

            #[test]
            fn borrowed_records_match_the_general_parser() {
                assert_target_corpus(Target::Record, $capacity);
            }

            #[test]
            fn byte_records_match_the_general_parser() {
                assert_target_corpus(Target::ByteRecord, $capacity);
            }

            #[test]
            fn text_records_match_the_general_parser() {
                assert_target_corpus(Target::TextRecord, $capacity);
            }
        }
    };
}

target_tests!(cursor_slice, |_| None);
target_tests!(cursor_io, Some);
