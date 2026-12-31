// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime format classification must preserve parse results.
//!
//! A parser configured at run time with settings that match a built-in format
//! runs that format's specialized kernel instead of the general one. That
//! substitution must produce the same parse results as the requested settings:
//! configurations that differ from a built-in in any parser-relevant setting
//! must fall back to the general kernel so options such as trimming remain
//! effective.
//!
//! An overly permissive classifier can silently change parse results. If, say,
//! the trim policy were left out of the comparison, a parser configured to trim
//! would run the plain `Csv` kernel and silently stop trimming. Every case
//! below differs from a built-in in one setting and must produce identical
//! results across all three parser front ends.
//!
//! Each perturbation is checked against the *same* options declared through
//! `csv_format!`, which serves as the reference for the runtime parser.

use coseva::config::{BlankRecords, Escape, FormatOptions, Headers, InitialSpace, Nulls, ParseOptions, Recovery, Syntax, Whitespace};
use coseva::format::{
    BackslashCsv, BackslashTsv, CommentedCsv, CsvFormat, Excel, Mysql, Pipe, PostgresCopyCsv, PythonCsv, Rfc4180, Semicolon, StaticFormat,
    TrimmedCsv,
};
use coseva::stream::ByteReader;
use coseva::stream::adapters::{IoReader, SliceReader};
use coseva::{Error, ErrorKind, Location, Record, csv_format};

/// A field is its bytes *and* whether it is NULL. A NULL field yields no
/// bytes, so recording only the bytes would make a lost NULL policy invisible.
type Field = (Vec<u8>, bool);

#[derive(Debug, Eq, PartialEq)]
struct ParseError {
    kind: ErrorKind,
    location: Location,
    field_name: Option<String>,
}

impl From<Error> for ParseError {
    fn from(error: Error) -> Self {
        Self {
            kind: error.kind(),
            location: error.location(),
            field_name: error.field_name().map(str::to_owned),
        }
    }
}

type Records = Result<Vec<Vec<Field>>, ParseError>;

fn fields(record: &Record<'_>) -> Vec<Field> {
    (0..record.len())
        .map(|index| (record.get(index).unwrap_or_default().to_vec(), record.is_null(index) == Some(true)))
        .collect()
}

fn collect<F: CsvFormat>(parser: &mut SliceReader<'_, F>) -> Records {
    let mut out = Vec::new();
    loop {
        match parser.next_line() {
            Ok(Some(mut line)) => {
                // `record()` is the borrowed path, which is the one the
                // engine's format substitution actually serves. Collecting
                // through `read_byte_record_into` would exercise the owned
                // parser instead and never reach the substitution at all.
                let record = line.record()?;
                out.push(fields(&record));
            }
            Ok(None) => return Ok(out),
            Err(error) => return Err(error.into()),
        }
    }
}

fn parse_options() -> ParseOptions {
    ParseOptions::new().headers(Headers::None)
}

/// Parse with run-time options, which is where the engine may substitute.
fn dynamic(input: &[u8], options: FormatOptions) -> Records {
    let mut parser = SliceReader::with_options(input, options, parse_options())?;
    collect(&mut parser)
}

/// Parse with a compile-time format, which folds its own constants.
fn statik<F: StaticFormat>(input: &[u8]) -> Records {
    let mut parser = SliceReader::<F>::new(input, parse_options())?;
    collect(&mut parser)
}

fn stream_dynamic(input: &[u8], options: FormatOptions) -> Records {
    // A tiny buffer puts a window seam inside almost every record, which is
    // where a substituted kernel and the general one would drift apart first.
    let mut parser = IoReader::with_options(input, options, parse_options().buffer_capacity(32))?;
    let mut out = Vec::new();
    loop {
        match parser.next_line() {
            Ok(Some(mut line)) => {
                // `record()` is the borrowed path, which is the one the
                // engine's format substitution actually serves. Collecting
                // through `read_byte_record_into` would exercise the owned
                // parser instead and never reach the substitution at all.
                let record = line.record()?;
                out.push(fields(&record));
            }
            Ok(None) => return Ok(out),
            Err(error) => return Err(error.into()),
        }
    }
}

fn push_dynamic(input: &[u8], options: FormatOptions) -> Records {
    let mut parser = ByteReader::with_options(options, parse_options())?;
    let mut out = Vec::new();
    // A byte at a time, so every record crosses a chunk boundary.
    for bytes in input.chunks(1) {
        drain_push(&mut parser, bytes, &mut out)?;
    }
    let mut items = parser.finish()?;
    while let Some(mut line) = items.next_line()? {
        let record = line.record()?;
        out.push(fields(&record));
    }
    Ok(out)
}

/// Push one chunk and collect the records it completes.
fn drain_push<F: CsvFormat>(parser: &mut ByteReader<F>, input: &[u8], out: &mut Vec<Vec<Field>>) -> Result<(), ParseError> {
    let mut items = parser.push(input)?;
    loop {
        match items.next_line() {
            Ok(Some(mut line)) => {
                // `record()` is the borrowed path, which is the one the
                // engine's format substitution actually serves. Collecting
                // through `read_byte_record_into` would exercise the owned
                // parser instead and never reach the substitution at all.
                let record = line.record()?;
                out.push(fields(&record));
            }
            Ok(None) => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Inputs that exercise the settings the classifier compares: quoting,
/// escaping, surrounding space, blank records and NULL sentinels.
fn corpus() -> Vec<Vec<u8>> {
    let mut inputs: Vec<Vec<u8>> = vec![
        b"a,b,c\n".to_vec(),
        b" a , b , c \n".to_vec(),
        b"\"a\",\" b \",c\n".to_vec(),
        b"\"a\"\"b\",c\n".to_vec(),
        b"a,,c\n\n b,c,d\n".to_vec(),
        b"\\N,a,\\N\n".to_vec(),
        b"a,\"multi\nline\",c\n".to_vec(),
        b"a,b\\,c,d\n".to_vec(),
        b"'a','b'\n".to_vec(),
        b"a;b;c\n".to_vec(),
        b"a\tb\tc\n".to_vec(),
        b"a|b|c\n".to_vec(),
        b"a^b^c\n".to_vec(),
        b"\n\n\n".to_vec(),
        b"".to_vec(),
        // Malformed quoting, which `Syntax` alone decides between rejecting
        // and recovering from. Without these the syntax setting is invisible.
        b"a,b\"c,d\n".to_vec(),
        b"\"a\"b,c\n".to_vec(),
        b"\"a\" ,b\n".to_vec(),
        b"\"unterminated,b\n".to_vec(),
        b"\"a\"\"\"b\",c\n".to_vec(),
        b"a,\"b\"x\"c\",d\n".to_vec(),
        // Space after a delimiter, which `skip_initial_space` decides on and
        // which trimming would otherwise mask.
        b"a, b,  c\n".to_vec(),
        b"a, \"b\" ,c\n".to_vec(),
        // Blank and whitespace-only records, which `blank_records` decides on.
        b"a,b\n\nc,d\n".to_vec(),
        b"a,b\n \nc,d\n".to_vec(),
        b"\n a,b\n".to_vec(),
        // NULL sentinels in every position, quoted and bare.
        b"\\N\n".to_vec(),
        b"a,\\N,b\n".to_vec(),
        b"\"\\N\",a\n".to_vec(),
        b"NULL,\\N,\n".to_vec(),
    ];

    // A deterministic generator mixes field widths so record boundaries land
    // on every alignment the kernels care about.
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..if cfg!(miri) { 16 } else { 400 } {
        let mut input = Vec::new();
        for _ in 0..=(next() % 4) {
            for field in 0..=(next() % 5) {
                if field > 0 {
                    input.push(b',');
                }
                match next() % 7 {
                    0 => input.extend_from_slice(&b"y".repeat((next() % 33) as usize)),
                    1 => input.extend_from_slice(b"\"quoted, value\""),
                    2 => input.extend_from_slice(b"\"esc\"\"aped\""),
                    3 => input.extend_from_slice(b"  padded  "),
                    4 => input.extend_from_slice(b"\\N"),
                    5 => input.extend_from_slice(b"bad\"quote"),
                    _ => {}
                }
            }
            input.push(b'\n');
        }
        inputs.push(input);
    }
    inputs
}

/// Assert a run-time configuration behaves exactly like the same format
/// declared at compile time, across all three parser front ends.
fn assert_agrees<F: StaticFormat>(options: FormatOptions, label: &str) {
    for input in corpus() {
        let shown = String::from_utf8_lossy(&input).into_owned();
        let reference = statik::<F>(&input);
        assert_eq!(
            dynamic(&input, options),
            reference,
            "{label}: run-time and compile-time slice parsing diverged on {shown:?}"
        );
        assert_eq!(
            stream_dynamic(&input, options),
            reference,
            "{label}: streaming diverged from compile-time slice parsing on {shown:?}"
        );
        assert_eq!(
            push_dynamic(&input, options),
            reference,
            "{label}: push diverged from compile-time slice parsing on {shown:?}"
        );
    }
}

csv_format! {
    /// The exact built-in shape, which the engine is expected to substitute.
    pub struct PlainCsv = FormatOptions::CSV;
    /// Tab separated, the other shape the engine substitutes.
    pub struct PlainTsv = FormatOptions::TSV;

    // Each of the following is CSV in everything but one setting a folded
    // accessor reads. None may be mistaken for CSV.
    /// CSV that trims surrounding whitespace.
    pub struct CsvTrimmed = FormatOptions::CSV.trim(Whitespace::ALL);
    /// CSV that skips the space after a delimiter.
    pub struct CsvSkipSpace = FormatOptions::CSV.initial_space(InitialSpace::Skip);
    /// CSV that reads MySQL NULL sentinels.
    pub struct CsvNulls = FormatOptions::CSV.nulls(Nulls::Mysql);
    /// CSV that drops blank records instead of preserving them.
    pub struct CsvSkipBlanks = FormatOptions::CSV.blank_records(BlankRecords::Skip);
    /// CSV that recovers from malformed quoting instead of rejecting it.
    pub struct CsvCompatible = FormatOptions::CSV.syntax(Syntax::Compatible(Recovery::PERMISSIVE));
    /// CSV with a different delimiter.
    pub struct CsvCaret = FormatOptions::CSV.delimiter(b'^');
    /// CSV with a different quote.
    pub struct CsvApostrophe = FormatOptions::CSV.quote(b'\'');
    /// CSV that escapes with a backslash rather than doubling.
    pub struct CsvBackslash = FormatOptions::CSV.escape(Escape::Backslash(b'\\'));

    // And one step away from TSV, which is the second substitution arm.
    /// TSV that trims surrounding whitespace.
    pub struct TsvTrimmed = FormatOptions::TSV.trim(Whitespace::ALL);
    /// TSV that reads MySQL NULL sentinels.
    pub struct TsvNulls = FormatOptions::TSV.nulls(Nulls::Mysql);
}

/// The two shapes the engine is expected to substitute must still be correct.
///
/// These are the cases where the substitution actually fires, so they check
/// that folding CSV and TSV constants changes nothing observable.
#[test]
fn substituted_formats_behave_like_their_static_twins() {
    assert_agrees::<PlainCsv>(FormatOptions::CSV, "csv");
    assert_agrees::<PlainTsv>(FormatOptions::TSV, "tsv");
}

/// Settings one step from CSV must not be treated as CSV.
///
/// Each case differs from `FormatOptions::CSV` in exactly one setting that a
/// folded accessor reads. If the classifier ignored that setting, the parser
/// would run the plain CSV kernel and quietly lose the behaviour.
#[test]
fn near_miss_settings_keep_their_own_behaviour() {
    assert_agrees::<CsvTrimmed>(FormatOptions::CSV.trim(Whitespace::ALL), "csv+trim");
    assert_agrees::<CsvSkipSpace>(FormatOptions::CSV.initial_space(InitialSpace::Skip), "csv+skip_initial_space");
    assert_agrees::<CsvNulls>(FormatOptions::CSV.nulls(Nulls::Mysql), "csv+nulls");
    assert_agrees::<CsvSkipBlanks>(FormatOptions::CSV.blank_records(BlankRecords::Skip), "csv+blank_records");
    assert_agrees::<CsvCompatible>(
        FormatOptions::CSV.syntax(Syntax::Compatible(Recovery::PERMISSIVE)),
        "csv+compatible",
    );
    assert_agrees::<CsvCaret>(FormatOptions::CSV.delimiter(b'^'), "csv+delimiter");
    assert_agrees::<CsvApostrophe>(FormatOptions::CSV.quote(b'\''), "csv+quote");
    assert_agrees::<CsvBackslash>(FormatOptions::CSV.escape(Escape::Backslash(b'\\')), "csv+escape");
}

/// The same, one step from TSV, so the second substitution arm is covered.
#[test]
fn near_miss_tsv_settings_keep_their_own_behaviour() {
    assert_agrees::<TsvTrimmed>(FormatOptions::TSV.trim(Whitespace::ALL), "tsv+trim");
    assert_agrees::<TsvNulls>(FormatOptions::TSV.nulls(Nulls::Mysql), "tsv+nulls");
}

/// Resetting a parser must not disturb its classification.
///
/// `reset` rebuilds the engine's cached derived state, including the format
/// classification, from the retained settings. A reset that recomputed it
/// wrongly, or forgot to recompute it at all, would leave a reused parser
/// running the wrong kernel on its second stream but not its first.
#[test]
fn a_reset_parser_keeps_parsing_its_own_format() {
    let cases: [(FormatOptions, &[u8], Records); 3] = [
        (FormatOptions::CSV, b"a,\"b,b\",c\n", statik::<PlainCsv>(b"a,\"b,b\",c\n")),
        (
            FormatOptions::CSV.delimiter(b'^'),
            b"a^\"b^b\"^c\n",
            statik::<CsvCaret>(b"a^\"b^b\"^c\n"),
        ),
        (
            FormatOptions::CSV.trim(Whitespace::ALL),
            b" a , b , c \n",
            statik::<CsvTrimmed>(b" a , b , c \n"),
        ),
    ];

    for (options, input, expected) in cases {
        let mut parser = ByteReader::with_options(options, parse_options()).expect("parser");
        let mut first = Vec::new();
        drain_push(&mut parser, input, &mut first).expect("drain");
        let mut items = parser.finish().expect("finish");
        while let Some(mut line) = items.next_line().expect("drain") {
            let record = line.record().expect("record");
            first.push(fields(&record));
        }
        assert_eq!(Ok(first), expected, "first pass diverged");

        let mut parser = items.into_reset_reader().expect("owned reader");

        let mut second = Vec::new();
        drain_push(&mut parser, input, &mut second).expect("drain");
        let mut items = parser.finish().expect("finish");
        while let Some(mut line) = items.next_line().expect("drain") {
            let record = line.record().expect("record");
            second.push(fields(&record));
        }
        assert_eq!(Ok(second), expected, "a reset parser changed behaviour");
    }
}

/// Parse-result parity between the listed built-in format markers and their
/// corresponding runtime `FormatOptions` constants across the slice, streaming,
/// and push parser front ends.
#[test]
fn built_in_static_formats_match_their_constants() {
    assert_agrees::<Semicolon>(FormatOptions::SEMICOLON, "semicolon");
    assert_agrees::<Pipe>(FormatOptions::PIPE, "pipe");
    assert_agrees::<BackslashCsv>(FormatOptions::BACKSLASH_CSV, "backslash_csv");
    assert_agrees::<BackslashTsv>(FormatOptions::BACKSLASH_TSV, "backslash_tsv");
    assert_agrees::<CommentedCsv>(FormatOptions::COMMENTED_CSV, "commented_csv");
    assert_agrees::<TrimmedCsv>(FormatOptions::TRIMMED_CSV, "trimmed_csv");
    assert_agrees::<PythonCsv>(FormatOptions::PYTHON_CSV, "python_csv");
    assert_agrees::<Rfc4180>(FormatOptions::RFC4180, "rfc4180");
    assert_agrees::<Excel>(FormatOptions::EXCEL, "excel");
    assert_agrees::<PostgresCopyCsv>(FormatOptions::POSTGRES_COPY_CSV, "postgres_copy_csv");
    assert_agrees::<Mysql>(FormatOptions::MYSQL, "mysql");
}
