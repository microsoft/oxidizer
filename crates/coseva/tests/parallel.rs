// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Parallel slice parsing, checked against the serial parser it must match.
//!
//! [`SliceReader`] is the reference throughout: the parallel parser is only
//! ever an optimization of it, so every test here asks whether the two agree
//! on records, on their order, on the positions they carry, and on which error
//! a malformed document produces.

#![cfg(feature = "parallel")]

use std::any::Any;
use std::cell::RefCell;
use std::num::NonZeroUsize;
use std::ops::Range;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use coseva::config::{BlankRecords, Escape, FieldCount, FormatOptions, Headers, ParseOptions, ReadBom, RecordEnding, Recovery, Syntax};
use coseva::format::Csv;
use coseva::parallel::ParallelParser;
use coseva::stream::adapters::SliceReader;
use coseva::{ByteRecord, Error, ErrorKind};

mod common;

#[test]
fn collection_and_batches_return_document_preparation_errors() {
    for threads in [1, 2] {
        let parser = ParallelParser::builder_with_options(
            FormatOptions::CSV.read_bom(ReadBom::Reject),
            ParseOptions::new().headers(Headers::None),
        )
        .threads(nz(threads))
        .parallel_threshold(0)
        .build()
        .expect("valid parallel configuration");
        let input = b"\xef\xbb\xbfvalue\n";
        assert_eq!(
            parser.byte_records(input).expect_err("BOM is rejected").kind(),
            ErrorKind::RejectedBom
        );
        let mut delivered = false;
        let result: Result<(), Error> = parser.for_each_batch(input, |_| {
            delivered = true;
            Ok(())
        });
        assert_eq!(result.expect_err("BOM is rejected").kind(), ErrorKind::RejectedBom);
        assert!(!delivered);
    }
}

#[test]
fn all_entry_points_preserve_preparation_and_serial_parse_errors() {
    for threads in [1, 2] {
        for (input, format, options, expected) in [
            (
                b"\xef\xbb\xbfvalue\n".as_slice(),
                FormatOptions::CSV.read_bom(ReadBom::Reject),
                ParseOptions::new().headers(Headers::None),
                ErrorKind::RejectedBom,
            ),
            (
                b"\"bad\"x\n",
                FormatOptions::CSV,
                ParseOptions::new(),
                ErrorKind::UnexpectedByteAfterQuote(b'x'),
            ),
            (
                b"ba\"d\n",
                FormatOptions::CSV,
                ParseOptions::new().headers(Headers::None).field_count(FieldCount::MatchFirst),
                ErrorKind::UnexpectedQuote,
            ),
            (
                b"ok\nba\"d\n",
                FormatOptions::CSV,
                ParseOptions::new().headers(Headers::None).field_count(FieldCount::Flexible),
                ErrorKind::UnexpectedQuote,
            ),
            (
                b"\"bad\n",
                FormatOptions::CSV,
                ParseOptions::new().headers(Headers::None).field_count(FieldCount::MatchFirst),
                ErrorKind::UnterminatedQuotedField,
            ),
            (
                b"ok\n\"bad\n",
                FormatOptions::CSV,
                ParseOptions::new().headers(Headers::None).field_count(FieldCount::Flexible),
                ErrorKind::UnterminatedQuotedField,
            ),
        ] {
            let parser = ParallelParser::builder_with_options(format, options)
                .threads(nz(threads))
                .parallel_threshold(0)
                .build()
                .unwrap();
            assert_eq!(parser.byte_records(input).unwrap_err().kind(), expected);
            assert_eq!(parser.for_each_batch(input, |_| Ok::<(), Error>(())).unwrap_err().kind(), expected);
            assert_eq!(parser.for_each_record(input, |_| Ok::<(), Error>(())).unwrap_err().kind(), expected);
            assert_eq!(parser.fold(input, || (), |(), _| Ok::<(), Error>(())).unwrap_err().kind(), expected);
            if matches!(expected, ErrorKind::RejectedBom | ErrorKind::UnexpectedByteAfterQuote(_)) {
                assert_eq!(parser.headers(input).unwrap_err().kind(), expected);
            }
        }
    }
}

#[test]
fn serial_borrowed_callbacks_return_their_original_error() {
    let parser = ParallelParser::<Csv>::builder(ParseOptions::new().headers(Headers::None).field_count(FieldCount::Flexible))
        .threads(nz(1))
        .build()
        .unwrap();
    let input = b"one\ntwo\n";
    let failure = || Error::from(std::io::Error::other("consumer stopped"));
    let error = parser.for_each_record(input, |_| Err(failure())).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Io(std::io::ErrorKind::Other));
    assert_eq!(std::error::Error::source(&error).unwrap().to_string(), "consumer stopped");
    let error = parser.fold(input, || (), |(), _| Err(failure())).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Io(std::io::ErrorKind::Other));
    assert_eq!(std::error::Error::source(&error).unwrap().to_string(), "consumer stopped");
}

/// Every record a serial parse produces, with the positions it assigns.
fn nz(n: usize) -> NonZeroUsize {
    NonZeroUsize::new(n).expect("nonzero test count")
}

fn serial(input: &[u8], format: FormatOptions, options: ParseOptions) -> Vec<ByteRecord> {
    let mut parser = SliceReader::with_options(input, format, options).expect("valid configuration");
    let mut records = Vec::new();
    while let Some(mut line) = parser.next_line().expect("a well-formed document") {
        let mut record = ByteRecord::new();
        line.read_byte_record_into(&mut record).expect("a well-formed record");
        records.push(record);
    }
    records
}

fn same(left: &[ByteRecord], right: &[ByteRecord]) {
    assert_eq!(left.len(), right.len(), "record counts differ");
    for (index, (want, got)) in left.iter().zip(right).enumerate() {
        assert!(want.iter().eq(got.iter()), "fields of record {index} differ");
        assert_eq!(want.byte_range(), got.byte_range(), "byte range of record {index} differs");
        assert_eq!(want.index(), got.index(), "index of record {index} differs");
    }
}

/// Append `records` hostile data rows without a header to `document`.
fn append_hostile_rows(document: &mut Vec<u8>, records: usize) {
    for index in 0..records {
        let row = match index % 4 {
            0 => format!("{index},plain,nothing to see,{index}\n"),
            1 => format!("{index},\"quoted, with a comma\",fine,{index}\n"),
            2 => format!("{index},\"spans\na line\",\"and a \"\"quote\"\"\",{index}\n"),
            _ => format!("{index},,\"\",{index}\n"),
        };
        document.extend_from_slice(row.as_bytes());
    }
}

/// A document with quoted fields holding delimiters, record endings and
/// doubled quotes, so a split at the wrong byte cannot go unnoticed.
fn hostile_document(records: usize) -> Vec<u8> {
    let mut document = Vec::from(b"id,name,note,value\n".as_slice());
    append_hostile_rows(&mut document, records);
    document
}

/// A hostile document containing two malformed rows separated by valid rows,
/// returning the document and the byte offset of the first failure.
fn document_with_two_failures() -> (Vec<u8>, usize) {
    let rows = common::iterations(4_000, 64);
    let mut document = hostile_document(rows);
    let early = document.len();
    document.extend_from_slice(b"9,\"unterminated,x,1\n");
    append_hostile_rows(&mut document, rows);
    document.extend_from_slice(b"9,\"another one,x,1\n");
    (document, early)
}

fn hostile_crlf_document(records: usize) -> Vec<u8> {
    let lf = hostile_document(records);
    let mut crlf = Vec::with_capacity(lf.len() + records + 1);
    for byte in lf {
        if byte == b'\n' {
            crlf.push(b'\r');
        }
        crlf.push(byte);
    }
    crlf
}

/// A parser that splits whatever it is given, so small documents in tests
/// still take the threaded path.
fn eager(count: usize) -> ParallelParser<Csv> {
    ParallelParser::<Csv>::builder(ParseOptions::new())
        .threads(nz(count))
        .parallel_threshold(0)
        .build()
        .expect("valid parallel configuration")
}

#[test]
fn skewed_quoted_chunks_preserve_record_order_and_positions() {
    let mut document = b"id,note\n0,\"".to_vec();
    document.extend_from_slice(&b"line\n".repeat(common::iterations(64 * 1024, 1024)));
    document.extend_from_slice(b"\"\n");
    let note = "tail".repeat(32);
    let tail_records = common::iterations(2_048, 32);
    for index in 1..=tail_records {
        document.extend_from_slice(format!("{index},{note}\n").as_bytes());
    }
    let options = ParseOptions::new();
    let expected = serial(&document, FormatOptions::CSV, options.clone());
    assert_eq!(expected.len(), tail_records + 1);
    for workers in [2, 4] {
        for batch in [1, common::iterations(17, 2)] {
            let actual = ParallelParser::<Csv>::builder(options.clone())
                .threads(nz(workers))
                .batch_records(nz(batch))
                .parallel_threshold(0)
                .build()
                .expect("valid parallel configuration")
                .byte_records(&document)
                .expect("valid skewed input");
            same(&expected, &actual);
        }
    }
}

#[test]
fn records_and_their_order_match_a_serial_parse() {
    for (format, document) in [
        (FormatOptions::CSV, hostile_document(common::iterations(5_000, 64))),
        (
            FormatOptions::CSV.record_ending(RecordEnding::CrLf),
            hostile_crlf_document(common::iterations(5_000, 64)),
        ),
    ] {
        let want = serial(&document, format, ParseOptions::new());

        for count in 1..=17 {
            let got = ParallelParser::builder_with_options(format, ParseOptions::new())
                .threads(nz(count))
                .parallel_threshold(0)
                .build()
                .expect("valid parallel configuration")
                .byte_records(&document)
                .expect("a well-formed document");
            same(&want, &got);
        }
    }
}

/// A hostile document in a dialect quoting with `quote` and ending records
/// with `ending`.
///
/// Quoted fields hold the dialect's own ending, delimiter, line feed and
/// doubled quote. Unquoted fields hold whichever of `\n` and `"` the dialect
/// does not use, so a splitter that assumes CSV's bytes cuts records apart.
fn dialect_document(records: usize, quote: u8, ending: u8) -> Vec<u8> {
    let quote_char = char::from(quote);
    let ending_char = char::from(ending);
    let foreign = b"\n\""
        .iter()
        .copied()
        .filter(|&byte| byte != quote && byte != ending)
        .map(char::from)
        .collect::<String>();
    let mut document = format!("id,name,note,value{ending_char}").into_bytes();
    for index in 0..records {
        let row = match index % 4 {
            0 => format!("{index},plain{foreign}text,nothing to see,{index}{ending_char}"),
            1 => format!("{index},{quote_char}quoted, with a comma{quote_char},fine,{index}{ending_char}"),
            2 => format!(
                "{index},{quote_char}spans{ending_char}an{foreign}ending{quote_char},{quote_char}and a {quote_char}{quote_char}quote{quote_char}{quote_char}{quote_char},{index}{ending_char}"
            ),
            _ => format!("{index},{foreign},{quote_char}{quote_char},{index}{ending_char}"),
        };
        document.extend_from_slice(row.as_bytes());
    }
    document
}

/// The format a [`dialect_document`] is written in.
fn dialect_format(quote: u8, ending: u8) -> FormatOptions {
    let format = FormatOptions::CSV.quote(quote);
    if ending == b'\n' {
        format
    } else {
        format.record_ending(RecordEnding::Byte(ending))
    }
}

#[test]
fn byte_terminated_and_custom_quote_dialects_match_a_serial_parse() {
    let records = common::iterations(5_000, 64);
    for (quote, ending) in [(b'"', b'|'), (b'\'', b'\n'), (b'\'', b'|')] {
        let format = dialect_format(quote, ending);
        let document = dialect_document(records, quote, ending);
        let want = serial(&document, format, ParseOptions::new());
        assert_eq!(want.len(), records, "quote {quote} ending {ending}");

        for count in 1..=17 {
            let got = ParallelParser::builder_with_options(format, ParseOptions::new())
                .threads(nz(count))
                .parallel_threshold(0)
                .build()
                .expect("valid parallel configuration")
                .byte_records(&document)
                .expect("a well-formed document");
            same(&want, &got);
        }
    }
}

#[test]
fn byte_terminated_and_custom_quote_dialects_report_the_serial_failure() {
    for (quote, ending) in [(b'"', b'|'), (b'\'', b'\n'), (b'\'', b'|')] {
        let format = dialect_format(quote, ending);
        let mut document = dialect_document(common::iterations(3_000, 64), quote, ending);
        let quote_char = char::from(quote);
        let ending_char = char::from(ending);
        document.extend_from_slice(format!("9,bare{quote_char}quote,x,1{ending_char}").as_bytes());
        document.extend_from_slice(&dialect_document(common::iterations(3_000, 64), quote, ending));
        let want = serial_failure_in(&document, format, ParseOptions::new());

        for count in [1, 2, 3, 8, 17] {
            let failure = ParallelParser::builder_with_options(format, ParseOptions::new())
                .threads(nz(count))
                .parallel_threshold(0)
                .build()
                .expect("valid parallel configuration")
                .byte_records(&document)
                .expect_err("a malformed document");
            assert_eq!(
                failure.location(),
                want.location(),
                "quote {quote} ending {ending} with {count} threads"
            );
        }
    }
}

#[test]
fn the_batch_size_changes_nothing_but_the_batches() {
    let document = hostile_document(common::iterations(2_000, 128));
    let want = serial(&document, FormatOptions::CSV, ParseOptions::new());

    for size in [1, 2, 7, 64, 100_000] {
        let got = ParallelParser::<Csv>::builder(ParseOptions::new())
            .threads(nz(4))
            .parallel_threshold(0)
            .batch_records(nz(size))
            .build()
            .expect("valid parallel configuration")
            .byte_records(&document)
            .expect("a well-formed document");
        same(&want, &got);
    }
}

#[test]
fn a_document_below_the_threshold_parses_on_the_calling_thread() {
    let document = hostile_document(common::iterations(100, 8));
    let want = serial(&document, FormatOptions::CSV, ParseOptions::new());
    let got = ParallelParser::<Csv>::builder(ParseOptions::new())
        .threads(nz(8))
        .build()
        .expect("valid parallel configuration")
        .byte_records(&document)
        .expect("a well-formed document");
    same(&want, &got);
}

#[test]
fn batches_are_bounded_by_the_configured_work_unit() {
    let expected_records = common::iterations(5_000, 256);
    let document = hostile_document(expected_records);
    let bound = common::iterations(32, 2);
    let largest = AtomicUsize::new(0);
    let total = AtomicUsize::new(0);
    ParallelParser::<Csv>::builder(ParseOptions::new())
        .threads(nz(4))
        .parallel_threshold(0)
        .batch_records(nz(bound))
        .build()
        .expect("valid parallel configuration")
        .for_each_batch::<_, Error>(&document, |batch| {
            largest.fetch_max(batch.len(), Ordering::Relaxed);
            total.fetch_add(batch.len(), Ordering::Relaxed);
            batch.clear();
            Ok(())
        })
        .expect("a well-formed document");
    assert!(
        largest.load(Ordering::Relaxed) <= bound,
        "a batch exceeded the configured work unit"
    );
    assert_eq!(
        total.load(Ordering::Relaxed),
        expected_records,
        "delivered record count must match the fixture's data-record count"
    );
}

#[test]
fn headers_are_read_once_rather_than_once_per_chunk() {
    let count = common::iterations(3_000, 64);
    let document = hostile_document(count);
    let parser = eager(4);

    let headers = parser.headers(&document).expect("a well-formed header record").expect("headers");
    assert_eq!(headers.get(0), Some(&b"id"[..]));

    // Every chunk after the first would otherwise eat a data record.
    let records = parser.byte_records(&document).expect("a well-formed document");
    assert_eq!(records.len(), count);
    assert_eq!(records[0].get(1), Some(&b"plain"[..]));
}

#[test]
fn every_entry_point_takes_text_input_without_conversion() {
    let document = String::from_utf8(hostile_document(common::iterations(1_000, 64))).expect("an ASCII document");
    let want = serial(document.as_bytes(), FormatOptions::CSV, ParseOptions::new());
    let parser = eager(4);

    let headers = parser
        .headers(document.as_str())
        .expect("a well-formed header record")
        .expect("headers");
    assert_eq!(headers.get(0), Some(&b"id"[..]));

    same(&want, &parser.byte_records(&document).expect("a well-formed document"));

    let mut batched = Vec::new();
    parser
        .for_each_batch::<_, Error>(document.as_str(), |batch| {
            batched.append(batch);
            Ok(())
        })
        .expect("a well-formed document");
    same(&want, &batched);

    let seen = AtomicUsize::new(0);
    parser
        .for_each_record::<_, Error>(&document, |_| {
            seen.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
        .expect("a well-formed document");
    assert_eq!(seen.load(Ordering::Relaxed), want.len());

    let counts = parser
        .fold::<usize, _, _, Error>(
            document.as_str(),
            || 0,
            |count, _| {
                *count += 1;
                Ok(())
            },
        )
        .expect("a well-formed document");
    assert_eq!(counts.iter().sum::<usize>(), want.len());
}

#[test]
fn a_headerless_document_keeps_every_record() {
    let count = common::iterations(3_000, 64);
    let document = hostile_document(count);
    let options = ParseOptions::new().headers(Headers::None);
    let want = serial(&document, FormatOptions::CSV, options.clone());
    let got = ParallelParser::<Csv>::builder(options)
        .threads(nz(4))
        .parallel_threshold(0)
        .build()
        .expect("valid parallel configuration")
        .byte_records(&document)
        .expect("a well-formed document");
    same(&want, &got);
    assert_eq!(got.len(), count + 1);
}

#[test]
fn provided_headers_consume_no_record() {
    let document = hostile_document(common::iterations(2_000, 64));
    let names = ByteRecord::from_iter(["id", "name", "note", "value"]);
    let options = ParseOptions::new().headers(Headers::Provided(names));
    let want = serial(&document, FormatOptions::CSV, options.clone());
    let got = ParallelParser::<Csv>::builder(options)
        .threads(nz(4))
        .parallel_threshold(0)
        .build()
        .expect("valid parallel configuration")
        .byte_records(&document)
        .expect("a well-formed document");
    same(&want, &got);
}

#[test]
fn a_matched_field_count_is_taken_from_the_first_record_of_the_document() {
    let mut document = hostile_document(common::iterations(2_000, 64));
    document.extend_from_slice(b"one,two\n");
    let options = ParseOptions::new().field_count(FieldCount::MatchFirst);

    // Every chunk must be measured against the document's first record, not
    // against its own, so the ragged record at the end is rejected wherever a
    // chunk boundary happens to fall.
    let failure = ParallelParser::<Csv>::builder(options.clone())
        .threads(nz(4))
        .parallel_threshold(0)
        .build()
        .expect("valid parallel configuration")
        .byte_records(&document)
        .expect_err("a ragged record");
    let want = serial_failure(&document, options);
    assert_eq!(failure.kind(), want.kind());
    // The record's position is the same; only the field index differs, because
    // the parallel parser resolves the rule to `FieldCount::Exact` up front and
    // so reports the record rather than the field it ran short at.
    assert_eq!(failure.location().byte, want.location().byte);
    assert_eq!(failure.location().record, want.location().record);
}

#[test]
fn the_reported_failure_is_the_first_in_the_document() {
    let (document, early) = document_with_two_failures();

    // Whichever thread reaches a failure first, the one that is reported is
    // the one at the lowest byte offset.
    for count in [1, 2, 3, 8, 16] {
        let failure = eager(count).byte_records(&document).expect_err("a malformed document");
        assert_eq!(
            failure.location(),
            serial_failure(&document, ParseOptions::new()).location(),
            "with {count} threads"
        );
        assert!(failure.location().byte >= early);
    }
}

/// The failure a serial parse gives up with.
fn serial_failure(input: &[u8], options: ParseOptions) -> Error {
    serial_failure_in(input, FormatOptions::CSV, options)
}

/// The failure a serial parse of `input` in `format` gives up with.
fn serial_failure_in(input: &[u8], format: FormatOptions, options: ParseOptions) -> Error {
    let mut parser = SliceReader::with_options(input, format, options).expect("valid configuration");
    loop {
        match parser.next_line() {
            Ok(Some(mut line)) => {
                if let Err(error) = line.read_byte_record_into(&mut ByteRecord::new()) {
                    return error;
                }
            }
            Ok(None) => unreachable!("the document is malformed"),
            Err(error) => return error,
        }
    }
}

/// A consumer error type that is not a parse error, which is the case the
/// [`From`] bound on `for_each_batch` exists to serve.
#[derive(Debug, Eq, PartialEq)]
enum Enough {
    Consumer,
    Parse(Error),
}

impl From<Error> for Enough {
    fn from(error: Error) -> Self {
        Self::Parse(error)
    }
}

#[test]
fn an_error_from_the_consumer_stops_parsing_and_is_returned_unchanged() {
    let count = common::iterations(20_000, 256);
    let document = hostile_document(count);
    let seen = AtomicUsize::new(0);
    let failure = ParallelParser::<Csv>::builder(ParseOptions::new())
        .threads(nz(4))
        .parallel_threshold(0)
        .batch_records(nz(8))
        .build()
        .expect("valid parallel configuration")
        .for_each_batch::<_, Enough>(&document, |batch| {
            if seen.fetch_add(batch.len(), Ordering::Relaxed) > 100 {
                return Err(Enough::Consumer);
            }
            batch.clear();
            Ok(())
        })
        .expect_err("the consumer's error");
    assert_eq!(failure, Enough::Consumer);
    assert!(seen.load(Ordering::Relaxed) < count);
}

fn consumer_then_parse_error_document() -> Vec<u8> {
    let mut document = Vec::from(&b"id,value\n"[..]);
    for index in 0..256 {
        document.extend_from_slice(format!("{index},ok\n").as_bytes());
    }
    for index in 0..16 {
        document.extend_from_slice(format!("reject-{index},prefix\n").as_bytes());
    }
    document.extend_from_slice(b"malformed,\"unterminated");
    document
}

fn rejects_the_partial_batch(parser: &ParallelParser<Csv>) {
    let failure = parser
        .for_each_batch::<_, Enough>(&consumer_then_parse_error_document(), |batch| {
            if batch
                .iter()
                .any(|record| record.get(0).is_some_and(|field| field.starts_with(b"reject-")))
            {
                return Err(Enough::Consumer);
            }
            batch.clear();
            Ok(())
        })
        .expect_err("the consumer rejects the prefix before the malformed record");
    assert_eq!(failure, Enough::Consumer);
}

#[test]
fn a_serial_consumer_error_wins_over_a_later_parse_error_in_the_same_batch() {
    rejects_the_partial_batch(
        &ParallelParser::<Csv>::builder(ParseOptions::new())
            .build()
            .expect("valid parallel configuration"),
    );
}

#[test]
fn a_threaded_consumer_error_wins_over_a_later_parse_error_in_the_same_batch() {
    rejects_the_partial_batch(&eager(2));
}

#[test]
fn a_format_that_cannot_be_split_exactly_is_rejected() {
    let unsplittable = [
        FormatOptions::CSV.comment(Some(b'#')),
        FormatOptions::CSV.escape(Escape::Backslash(b'\\')),
        FormatOptions::CSV.escape(Escape::Mysql),
        FormatOptions::CSV.blank_records(BlankRecords::Skip),
        FormatOptions::CSV.syntax(Syntax::Compatible(Recovery::NONE.union(Recovery::UNQUOTED_QUOTES))),
        FormatOptions::CSV.syntax(Syntax::Compatible(Recovery::NONE.without(Recovery::QUOTING))),
    ];

    for format in unsplittable {
        let failure = ParallelParser::builder_with_options(format, ParseOptions::new())
            .build()
            .expect_err("an unsplittable format");
        let cause = std::error::Error::source(&failure).expect("parallel config failure preserves cause");
        assert!(
            cause.to_string().contains("parallel parsing cannot split"),
            "unexpected cause: {cause}"
        );
    }
}

#[test]
fn a_dynamic_format_splits_as_a_static_one_does() {
    let document = hostile_document(common::iterations(3_000, 64))
        .into_iter()
        .map(|byte| if byte == b',' { b'\t' } else { byte })
        .collect::<Vec<_>>();
    let want = serial(&document, FormatOptions::TSV, ParseOptions::new());
    let got = ParallelParser::builder_with_options(FormatOptions::TSV, ParseOptions::new())
        .threads(nz(4))
        .parallel_threshold(0)
        .build()
        .expect("valid parallel configuration")
        .byte_records(&document)
        .expect("a well-formed document");
    same(&want, &got);
}

#[test]
fn a_document_with_carriage_returns_splits_the_same_way() {
    let source = hostile_document(common::iterations(3_000, 64));
    let mut document = Vec::with_capacity(source.len());
    for byte in source {
        if byte == b'\n' {
            document.push(b'\r');
        }
        document.push(byte);
    }
    let want = serial(&document, FormatOptions::CSV, ParseOptions::new());
    let got = eager(4).byte_records(&document).expect("a well-formed document");
    same(&want, &got);
}

#[test]
fn a_short_or_empty_document_is_handled_without_threads_going_wrong() {
    for document in [&b""[..], b"a,b\n", b"a,b\nc,d\n", b"a,b\nc,d", b"\"a\nb\",c\n1,2\n"] {
        let want = serial(document, FormatOptions::CSV, ParseOptions::new());
        let got = eager(8).byte_records(document).expect("a valid document");
        same(&want, &got);
    }
}

#[test]
fn a_thread_count_beyond_any_chunk_count_is_harmless() {
    let document = b"a\nb\n";
    let parser = ParallelParser::<Csv>::builder(ParseOptions::new().headers(Headers::None))
        .threads(nz(usize::MAX))
        .parallel_threshold(0)
        .build()
        .expect("valid parallel configuration");

    let records = parser.byte_records(document).expect("a valid document");
    assert_eq!(records.len(), 2);

    let seen = AtomicUsize::new(0);
    parser
        .for_each_record::<_, Error>(document, |_| {
            seen.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
        .expect("a valid document");
    assert_eq!(seen.into_inner(), 2);

    let counts = parser
        .fold::<usize, _, _, Error>(
            document,
            || 0,
            |count, _| {
                *count += 1;
                Ok(())
            },
        )
        .expect("a valid document");
    assert_eq!(counts.into_iter().sum::<usize>(), 2);
}

#[test]
fn a_document_whose_records_dwarf_a_chunk_still_agrees() {
    // One enormous quoted field per record, so most chunks hold a single
    // record and many workers find their chunk already consumed.
    let mut document = Vec::from(&b"id,blob\n"[..]);
    for index in 0..common::iterations(200, 8) {
        document.extend_from_slice(format!("{index},\"").as_bytes());
        document.extend(std::iter::repeat_n(b'x', common::iterations(4_096, 128)));
        document.extend_from_slice(b",\ny\"\n");
    }
    let want = serial(&document, FormatOptions::CSV, ParseOptions::new());
    let got = eager(8).byte_records(&document).expect("a valid document");
    same(&want, &got);
}

/// A small deterministic generator, so a failure is reproducible from its seed.
const fn nonzero(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).expect("bound is non-zero")
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: NonZeroUsize) -> usize {
        usize::try_from(self.next() % bound.get() as u64).expect("a bound that fits")
    }

    /// A lowercase letter, the filler these documents are made of.
    fn letter(&mut self) -> u8 {
        b'a' + u8::try_from(self.below(nonzero(26))).expect("a letter within the alphabet")
    }
}

/// A random well-formed document, weighted towards the bytes that matter.
fn generated_document(rng: &mut Rng, records: usize) -> Vec<u8> {
    let mut document = Vec::new();
    for _ in 0..records {
        let fields = 1 + rng.below(nonzero(4));
        for field in 0..fields {
            if field > 0 {
                document.push(b',');
            }
            if rng.below(nonzero(3)) == 0 {
                document.push(b'"');
                for _ in 0..rng.below(nonzero(12)) {
                    match rng.below(nonzero(6)) {
                        0 => document.extend_from_slice(b"\"\""),
                        1 => document.push(b','),
                        2 => document.push(b'\n'),
                        3 => document.extend_from_slice(b"\r\n"),
                        _ => document.push(rng.letter()),
                    }
                }
                document.push(b'"');
            } else {
                for _ in 0..rng.below(nonzero(8)) {
                    document.push(rng.letter());
                }
            }
        }
        document.push(b'\n');
    }
    document
}

#[test]
fn generated_documents_match_a_serial_parse() {
    let mut rng = Rng(0x5eed_1234_9abc_def1);
    let max_records = nonzero(common::iterations(300, 32));
    for case in 0..common::iterations(200, 4) {
        let records = 1 + rng.below(max_records);
        let document = generated_document(&mut rng, records);
        let want = serial(&document, FormatOptions::CSV, ParseOptions::new());
        for count in [2, 3, 5] {
            let got = eager(count)
                .byte_records(&document)
                .unwrap_or_else(|error| panic!("case {case} with {count} threads: {error}"));
            same(&want, &got);
        }
    }
}

/// One record's identity, made comparable across the two parsers: the fields,
/// the absolute byte range, and the record index it carries.
type Snapshot = (Vec<Vec<u8>>, Range<usize>, u64);

/// A serial parse's records reduced to comparable snapshots.
fn snapshots(records: &[ByteRecord]) -> Vec<Snapshot> {
    records
        .iter()
        .map(|record| (record.iter().map(<[u8]>::to_vec).collect(), record.byte_range(), record.index()))
        .collect()
}

/// Every record `for_each_record` produces, restored to document order.
///
/// The borrowed path delivers records on the worker threads in no guaranteed
/// order, so each is snapshotted under a lock and the results are sorted by the
/// byte offset each carries. Records are disjoint, so that offset is a total
/// order and reproduces the serial sequence exactly when the parse agrees.
fn borrowed_in_order(parser: &ParallelParser<Csv>, input: &[u8]) -> Vec<Snapshot> {
    let collected = Mutex::new(Vec::new());
    parser
        .for_each_record::<_, Error>(input, |record| {
            let snapshot = (
                record.into_iter().map(<[u8]>::to_vec).collect::<Vec<_>>(),
                record.byte_range(),
                record.index(),
            );
            collected.lock().expect("an uncontended lock").push(snapshot);
            Ok(())
        })
        .expect("a well-formed document");
    let mut records = collected.into_inner().expect("no panic poisoned the lock");
    records.sort_by_key(|(_, range, _)| range.start);
    records
}

fn borrowed_in_order_with_format(format: FormatOptions, input: &[u8], count: usize) -> Vec<Snapshot> {
    let collected = Mutex::new(Vec::new());
    ParallelParser::builder_with_options(format, ParseOptions::new())
        .threads(nz(count))
        .parallel_threshold(0)
        .build()
        .expect("valid parallel configuration")
        .for_each_record::<_, Error>(input, |record| {
            let snapshot = (
                record.into_iter().map(<[u8]>::to_vec).collect::<Vec<_>>(),
                record.byte_range(),
                record.index(),
            );
            collected.lock().expect("an uncontended lock").push(snapshot);
            Ok(())
        })
        .expect("a well-formed document");
    let mut records = collected.into_inner().expect("no panic poisoned the lock");
    records.sort_by_key(|(_, range, _)| range.start);
    records
}

fn serial_snapshots_until_failure(input: &[u8]) -> (Vec<Snapshot>, Error) {
    let mut parser = SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new()).expect("valid configuration");
    let mut records = Vec::new();
    loop {
        match parser.next_line() {
            Ok(Some(mut line)) => {
                let mut record = ByteRecord::new();
                match line.read_byte_record_into(&mut record) {
                    Ok(()) => records.push(record),
                    Err(error) => return (snapshots(&records), error),
                }
            }
            Ok(None) => unreachable!("the document is malformed"),
            Err(error) => return (snapshots(&records), error),
        }
    }
}

#[test]
fn for_each_record_agrees_with_a_serial_parse() {
    for (format, document) in [
        (FormatOptions::CSV, hostile_document(common::iterations(5_000, 64))),
        (
            FormatOptions::CSV.record_ending(RecordEnding::CrLf),
            hostile_crlf_document(common::iterations(5_000, 64)),
        ),
    ] {
        let want = snapshots(&serial(&document, format, ParseOptions::new()));

        // The threaded borrowed path and its serial fallback must both
        // reproduce the serial parse: the fields, the absolute ranges, and the
        // indices.
        for count in 1..=17 {
            let got = borrowed_in_order_with_format(format, &document, count);
            assert_eq!(got, want, "with {count} threads");
        }
    }
}

#[test]
fn for_each_batch_delivers_the_serial_prefix_before_a_parse_error() {
    let document = b"id,name\n1,ok\n2,\"unterminated".to_vec();
    let (want, want_error) = serial_snapshots_until_failure(&document);
    assert!(!want.is_empty(), "the malformed input needs a valid prefix");

    for count in [1, 2, 4, 8] {
        let mut got = Vec::new();
        let failure = ParallelParser::<Csv>::builder(ParseOptions::new())
            .threads(nz(count))
            .parallel_threshold(0)
            .batch_records(nz(1024))
            .build()
            .expect("valid parallel configuration")
            .for_each_batch::<_, Error>(&document, |batch| {
                got.extend(snapshots(batch));
                batch.clear();
                Ok(())
            })
            .expect_err("a malformed document");
        assert_eq!(got, want, "with {count} threads");
        assert_eq!(failure.kind(), want_error.kind(), "with {count} threads");
        assert_eq!(failure.location(), want_error.location(), "with {count} threads");
    }
}

#[test]
fn for_each_record_below_the_threshold_runs_on_the_calling_thread_in_order() {
    let document = hostile_document(common::iterations(200, 8));
    let want = snapshots(&serial(&document, FormatOptions::CSV, ParseOptions::new()));
    let caller = thread::current().id();

    // The default threshold leaves a small document on the calling thread, so
    // the records arrive in document order without a sort.
    let order = Mutex::new(Vec::new());
    ParallelParser::<Csv>::builder(ParseOptions::new())
        .threads(nz(8))
        .build()
        .expect("valid parallel configuration")
        .for_each_record::<_, Error>(&document, |record| {
            assert_eq!(thread::current().id(), caller, "small document must run on the calling thread");
            order.lock().expect("an uncontended lock").push((
                record.into_iter().map(<[u8]>::to_vec).collect::<Vec<_>>(),
                record.byte_range(),
                record.index(),
            ));
            Ok(())
        })
        .expect("a well-formed document");
    assert_eq!(order.into_inner().expect("no panic poisoned the lock"), want);
}

#[test]
fn for_each_record_sums_a_column_across_threads() {
    let mut document = Vec::from(&b"n\n"[..]);
    let mut expected = 0_u64;
    for value in 0..u64::try_from(common::iterations(20_000, 64)).expect("iteration count fits u64") {
        document.extend_from_slice(format!("{value}\n").as_bytes());
        expected += value;
    }

    for count in [1, 2, 4, 8] {
        let total = AtomicU64::new(0);
        eager(count)
            .for_each_record::<_, Error>(&document, |record| {
                // Pure numeric counter; worker join establishes happens-before before `into_inner`.
                total.fetch_add(record.parse::<u64>(0)?.unwrap_or(0), Ordering::Relaxed);
                Ok(())
            })
            .expect("a well-formed document");
        assert_eq!(total.into_inner(), expected, "with {count} threads");
    }
}

#[test]
fn for_each_record_reports_the_first_failure_in_the_document() {
    let (document, early) = document_with_two_failures();

    // However the chunks are dealt out, the failure returned is the one at the
    // lowest byte offset, exactly as the serial parser and the ordered path
    // report it.
    let want = serial_failure(&document, ParseOptions::new());
    for count in [1, 2, 3, 8, 16] {
        let failure = eager(count)
            .for_each_record::<_, Error>(&document, |_| Ok(()))
            .expect_err("a malformed document");
        assert_eq!(failure.location(), want.location(), "with {count} threads");
        assert!(failure.location().byte >= early);
    }
}

#[test]
fn for_each_record_stops_and_returns_a_consumer_error_unchanged() {
    let count = common::iterations(20_000, 256);
    let document = hostile_document(count);
    let seen = AtomicUsize::new(0);
    let failure = eager(4)
        .for_each_record::<_, Enough>(&document, |_| {
            // Independent count; no other shared state is synchronized through `seen`.
            if seen.fetch_add(1, Ordering::Relaxed) > 100 {
                return Err(Enough::Consumer);
            }
            Ok(())
        })
        .expect_err("the consumer's error");
    assert_eq!(failure, Enough::Consumer);
    // A refusing consumer fences off the later chunks, so the whole document is
    // never parsed.
    assert!(seen.load(Ordering::Relaxed) < count);
}

/// The payload of a callback's panic, a type nothing else raises.
#[derive(Debug)]
struct MyPanic;

/// Closed until the worker whose callback panicked has exited.
#[derive(Default)]
struct ExitGate {
    exited: Mutex<bool>,
    changed: Condvar,
}

impl ExitGate {
    fn wait(&self) {
        let exited = self.exited.lock().expect("the gate is not poisoned");
        let (exited, _) = self
            .changed
            .wait_timeout_while(exited, Duration::from_mins(1), |exited| !*exited)
            .expect("the gate is not poisoned");
        let reached = *exited;
        drop(exited);
        assert!(reached, "the panicking worker never exited");
    }
}

/// Opens its gate when its thread's locals are destroyed, which is after the
/// thread has finished unwinding.
struct ExitNotice(Arc<ExitGate>);

impl Drop for ExitNotice {
    fn drop(&mut self) {
        *self.0.exited.lock().expect("the gate is not poisoned") = true;
        self.0.changed.notify_all();
    }
}

thread_local! {
    static EXIT_NOTICE: RefCell<Option<ExitNotice>> = const { RefCell::new(None) };
}

/// Run `parse` with a callback that panics with [`MyPanic`] on its first call
/// and holds every other call until the panicking worker has exited, returning
/// the panic payload and how many calls were made.
///
/// Holding the other calls makes the count deterministic: once the panic is
/// known, every other worker has at most one call in flight.
#[expect(clippy::panic, reason = "the callback's panic is what is under test")]
fn parse_with_a_panicking_callback(parse: impl FnOnce(&(dyn Fn() + Sync))) -> (Box<dyn Any + Send>, usize) {
    let calls = AtomicUsize::new(0);
    let gate = Arc::new(ExitGate::default());
    let callback = || {
        // Atomic RMW uniquely elects exactly one worker (return value 0);
        // `ExitGate`'s mutex/condvar provides synchronization with waiting workers.
        if calls.fetch_add(1, Ordering::Relaxed) == 0 {
            EXIT_NOTICE.set(Some(ExitNotice(Arc::clone(&gate))));
            panic::panic_any(MyPanic);
        }
        gate.wait();
    };
    let payload = panic::catch_unwind(AssertUnwindSafe(|| parse(&callback))).expect_err("the callback panicked");
    (payload, calls.into_inner())
}

#[test]
fn for_each_record_stops_on_a_panic_and_raises_its_payload() {
    let document = hostile_document(common::iterations(5_000, 64));
    for count in [2, 4] {
        let (payload, calls) = parse_with_a_panicking_callback(|callback| {
            drop(eager(count).for_each_record::<_, Error>(&document, |_| {
                callback();
                Ok(())
            }));
        });
        assert!(payload.downcast_ref::<MyPanic>().is_some(), "with {count} threads");
        assert!(calls <= count, "{calls} calls with {count} threads");
    }
}

#[test]
fn fold_stops_on_a_panic_and_raises_its_payload() {
    let document = hostile_document(common::iterations(5_000, 64));
    for count in [2, 4] {
        let (payload, calls) = parse_with_a_panicking_callback(|callback| {
            drop(eager(count).fold::<(), _, _, Error>(
                &document,
                || (),
                |(), _| {
                    callback();
                    Ok(())
                },
            ));
        });
        assert!(payload.downcast_ref::<MyPanic>().is_some(), "with {count} threads");
        assert!(calls <= count, "{calls} calls with {count} threads");
    }
}

#[test]
fn fold_init_and_batch_consumer_preserve_panic_payloads() {
    let document = hostile_document(common::iterations(5_000, 64));
    for threads in [1, 2, 4] {
        let initialized = AtomicUsize::new(0);
        let steps = AtomicUsize::new(0);
        let payload = panic::catch_unwind(AssertUnwindSafe(|| {
            drop(eager(threads).fold::<(), _, _, Error>(
                &document,
                || {
                    initialized.fetch_add(1, Ordering::Relaxed);
                    panic::panic_any(MyPanic);
                },
                |(), _| {
                    steps.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                },
            ));
        }))
        .expect_err("init panics");
        assert!(payload.downcast_ref::<MyPanic>().is_some());
        assert!((1..=threads).contains(&initialized.into_inner()));
        assert_eq!(steps.into_inner(), 0);

        let calls = AtomicUsize::new(0);
        let payload = panic::catch_unwind(AssertUnwindSafe(|| {
            drop(eager(threads).for_each_batch::<_, Error>(&document, |batch| {
                assert_ne!(batch.as_slice(), []);
                calls.fetch_add(1, Ordering::Relaxed);
                panic::panic_any(MyPanic);
            }));
        }))
        .expect_err("batch consumer panics");
        assert!(payload.downcast_ref::<MyPanic>().is_some());
        assert_eq!(calls.into_inner(), 1);
    }
}

#[test]
fn for_each_record_handles_short_and_empty_documents() {
    for document in [&b""[..], b"a,b\n", b"a,b\nc,d\n", b"a,b\nc,d", b"\"a\nb\",c\n1,2\n"] {
        let want = snapshots(&serial(document, FormatOptions::CSV, ParseOptions::new()));
        let got = borrowed_in_order(&eager(8), document);
        assert_eq!(got, want);
    }
}

/// The total number of fields a serial parse of `document` sees.
///
/// This is the reduction the `fold` tests reproduce in parallel: summing a
/// per-record quantity is the workload `fold` exists to make scale, and the
/// serial total is the answer every thread count has to agree on.
fn serial_field_count(document: &[u8]) -> usize {
    serial(document, FormatOptions::CSV, ParseOptions::new())
        .iter()
        .map(ByteRecord::len)
        .sum()
}

#[test]
fn fold_sums_a_column_across_threads() {
    let mut document = Vec::from(&b"n\n"[..]);
    let mut expected = 0_u64;
    for value in 0..u64::try_from(common::iterations(20_000, 64)).unwrap() {
        document.extend_from_slice(format!("{value}\n").as_bytes());
        expected += value;
    }

    // Each worker sums into its own u64; combining the per-worker sums must
    // reproduce the serial total on every thread count, with no shared atomic
    // in the hot loop.
    for count in [1, 2, 4, 8] {
        let subtotals = eager(count)
            .fold::<u64, _, _, Error>(
                &document,
                || 0,
                |sum, record| {
                    *sum += record.parse::<u64>(0)?.unwrap_or(0);
                    Ok(())
                },
            )
            .expect("a well-formed document");
        assert_eq!(subtotals.into_iter().sum::<u64>(), expected, "with {count} threads");
    }
}

#[test]
fn fold_agrees_with_a_serial_parse() {
    for (format, document) in [
        (FormatOptions::CSV, hostile_document(common::iterations(5_000, 64))),
        (
            FormatOptions::CSV.record_ending(RecordEnding::CrLf),
            hostile_crlf_document(common::iterations(5_000, 64)),
        ),
    ] {
        let want: usize = serial(&document, format, ParseOptions::new()).iter().map(ByteRecord::len).sum();

        // The threaded fold and its serial fallback must both reproduce the
        // serial reduction over a document whose quoted fields resist a naive
        // split.
        for count in 1..=17 {
            let got: usize = ParallelParser::builder_with_options(format, ParseOptions::new())
                .threads(nz(count))
                .parallel_threshold(0)
                .build()
                .expect("valid parallel configuration")
                .fold::<usize, _, _, Error>(
                    &document,
                    || 0,
                    |fields, record| {
                        *fields += record.len();
                        Ok(())
                    },
                )
                .expect("a well-formed document")
                .into_iter()
                .sum();
            assert_eq!(got, want, "with {count} threads");
        }
    }
}

#[test]
fn fold_below_the_threshold_folds_on_the_calling_thread() {
    let document = hostile_document(common::iterations(200, 8));
    let want = serial_field_count(&document);
    let caller = thread::current().id();

    // Under the default threshold the reduction runs on the calling thread, so
    // it comes back as a single accumulator rather than one per worker.
    let subtotals = ParallelParser::<Csv>::builder(ParseOptions::new())
        .threads(nz(8))
        .build()
        .expect("valid parallel configuration")
        .fold::<usize, _, _, Error>(
            &document,
            || {
                assert_eq!(thread::current().id(), caller, "small fold init must run on the calling thread");
                0
            },
            |fields, record| {
                assert_eq!(thread::current().id(), caller, "small fold step must run on the calling thread");
                *fields += record.len();
                Ok(())
            },
        )
        .expect("a well-formed document");
    assert_eq!(subtotals.len(), 1, "the serial fallback folds into one accumulator");
    assert_eq!(subtotals.into_iter().sum::<usize>(), want);
}

#[test]
fn fold_returns_one_accumulator_per_worker() {
    let document = hostile_document(common::iterations(5_000, 64));
    let want = serial_field_count(&document);

    // A document this size splits into more chunks than threads, so every
    // requested worker gets one and hands back its own accumulator.
    for count in [2, 4, 8] {
        let subtotals = eager(count)
            .fold::<usize, _, _, Error>(
                &document,
                || 0,
                |fields, record| {
                    *fields += record.len();
                    Ok(())
                },
            )
            .expect("a well-formed document");
        assert_eq!(subtotals.len(), count, "with {count} threads");
        assert_eq!(subtotals.into_iter().sum::<usize>(), want, "with {count} threads");
    }
}

#[test]
fn fold_reports_the_first_failure_in_the_document() {
    let (document, early) = document_with_two_failures();

    // The reduction reports the same lowest-offset failure the serial parser
    // and the ordered path do, whichever worker reached it.
    let want = serial_failure(&document, ParseOptions::new());
    for count in [1, 2, 3, 8, 16] {
        let failure = eager(count)
            .fold::<usize, _, _, Error>(&document, || 0, |_, _| Ok(()))
            .expect_err("a malformed document");
        assert_eq!(failure.location(), want.location(), "with {count} threads");
        assert!(failure.location().byte >= early);
    }
}

#[test]
fn fold_stops_and_returns_a_consumer_error_unchanged() {
    let count = common::iterations(20_000, 256);
    let document = hostile_document(count);
    let seen = AtomicUsize::new(0);
    let failure = eager(4)
        .fold::<usize, _, _, Enough>(
            &document,
            || 0,
            |_, _| {
                // Independent count; no other shared state is synchronized through `seen`.
                if seen.fetch_add(1, Ordering::Relaxed) > 100 {
                    return Err(Enough::Consumer);
                }
                Ok(())
            },
        )
        .expect_err("the consumer's error");
    assert_eq!(failure, Enough::Consumer);
    // A refusing fold fences off the later chunks, so the whole document is
    // never parsed.
    assert!(seen.load(Ordering::Relaxed) < count);
}

#[test]
fn builder_rejects_invalid_parse_options() {
    let failure = ParallelParser::<Csv>::builder(ParseOptions::new().buffer_capacity(0))
        .build()
        .expect_err("a zero buffer is invalid");
    assert_eq!(failure.kind(), ErrorKind::Configuration);
}

#[test]
fn record_serial_fallback_runs_callbacks_on_the_calling_thread() {
    let caller = thread::current().id();
    let parser = ParallelParser::<Csv>::builder(ParseOptions::new().headers(Headers::None))
        .threads(nz(2))
        .parallel_threshold(usize::MAX)
        .build()
        .expect("valid parallel configuration");

    parser
        .for_each_record::<_, Error>(b"a\nb\n", |_| {
            assert_eq!(thread::current().id(), caller);
            Ok(())
        })
        .expect("the serial fallback parses");
}

#[test]
#[cfg(feature = "multibyte")]
fn splittable_errors_name_the_exact_unsupported_feature() {
    let multi = ParallelParser::builder_with_options(FormatOptions::CSV.delimiter_sequence(b"--"), ParseOptions::new())
        .build()
        .expect_err("multi-byte delimiters cannot be split");
    assert_eq!(
        std::error::Error::source(&multi).expect("cause").to_string(),
        "parallel parsing cannot split a format with multi-byte separators"
    );

    let bare = ParallelParser::builder_with_options(
        FormatOptions::CSV.syntax(Syntax::Compatible(
            Recovery::NONE.union(Recovery::QUOTING).union(Recovery::UNQUOTED_QUOTES),
        )),
        ParseOptions::new(),
    )
    .build()
    .expect_err("bare quotes cannot be split");
    assert_eq!(
        std::error::Error::source(&bare).expect("cause").to_string(),
        "parallel parsing cannot split a format permitting bare quotes in unquoted fields"
    );
}

#[test]
fn dense_prefix_wide_tail_collection_preserves_order_and_errors_across_threads() {
    let mut document = b"a,b\n".repeat(64);
    let wide = vec![b'w'; 32_768];
    for index in 0..4_u8 {
        document.push(b'0' + index);
        document.push(b',');
        document.extend_from_slice(&wide);
        document.push(b'\n');
    }

    let options = ParseOptions::new().headers(Headers::None);
    let want = serial(&document, FormatOptions::CSV, options.clone());
    assert_eq!(want.len(), 68);

    for threads in [1, 2, 4] {
        let got = ParallelParser::<Csv>::builder(options.clone())
            .threads(nz(threads))
            .parallel_threshold(0)
            .build()
            .unwrap()
            .byte_records(&document)
            .unwrap();
        same(&want, &got);
        if threads == 1 {
            assert!(
                got.capacity() <= 64 + 4_096,
                "serial collection capacity {} grew with input bytes {}",
                got.capacity(),
                document.len()
            );
        }
    }

    let mut malformed = document;
    malformed.extend_from_slice(b"9,\"unterminated");
    malformed.extend_from_slice(&wide);
    for threads in [1, 2, 4] {
        let error = ParallelParser::<Csv>::builder(options.clone())
            .threads(nz(threads))
            .parallel_threshold(0)
            .build()
            .unwrap()
            .byte_records(&malformed)
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnterminatedQuotedField);
        assert_eq!(error.location().byte, malformed.len());
    }
}

#[test]
fn huge_batch_records_on_sparse_input_bounds_capacity_and_flushes_at_configured_limit() {
    let wide = vec![b'z'; 32_768];
    let mut sparse = Vec::with_capacity((wide.len() + 1) * 2);
    for _ in 0..2 {
        sparse.extend_from_slice(&wide);
        sparse.push(b'\n');
    }
    let options = ParseOptions::new().headers(Headers::None);
    let want = serial(&sparse, FormatOptions::CSV, options.clone());

    for batch_records in [1_000_000, usize::MAX] {
        for threads in [1, 2] {
            let parser = ParallelParser::<Csv>::builder(options.clone())
                .threads(nz(threads))
                .parallel_threshold(0)
                .batch_records(nz(batch_records))
                .build()
                .unwrap();
            let mut got = Vec::new();
            parser
                .for_each_batch::<_, Error>(&sparse, |batch| {
                    assert!(
                        batch.capacity() <= 4_096,
                        "upfront batch capacity {} exceeded bounded cap (batch_records={batch_records}, threads={threads})",
                        batch.capacity()
                    );
                    got.append(batch);
                    Ok(())
                })
                .unwrap();
            same(&want, &got);
        }
    }

    let flush_limit = 4_100;
    let dense = b"x\n".repeat(flush_limit + 1);
    let want_dense = serial(&dense, FormatOptions::CSV, options.clone());
    let parser = ParallelParser::<Csv>::builder(options)
        .threads(nz(1))
        .batch_records(nz(flush_limit))
        .build()
        .unwrap();
    let mut batch_sizes = Vec::new();
    let mut got_dense = Vec::new();
    parser
        .for_each_batch::<_, Error>(&dense, |batch| {
            batch_sizes.push(batch.len());
            got_dense.append(batch);
            Ok(())
        })
        .unwrap();
    assert_eq!(batch_sizes, [flush_limit, 1]);
    same(&want_dense, &got_dense);
}

#[test]
fn callback_added_records_never_leak_into_later_batches() {
    let input = b"a\nb\nc\n".repeat(512);
    let options = ParseOptions::new().headers(Headers::None);
    let expected = serial(&input, FormatOptions::CSV, options.clone());
    for threads in [1, 2] {
        let parser = ParallelParser::<Csv>::builder(options.clone())
            .threads(nz(threads))
            .parallel_threshold(0)
            .batch_records(nz(1))
            .build()
            .unwrap();
        let mut seen = Vec::new();
        parser
            .for_each_batch::<_, Error>(&input, |batch| {
                seen.extend_from_slice(batch);
                batch.push(ByteRecord::new());
                Ok(())
            })
            .unwrap();
        same(&expected, &seen);
    }
}
