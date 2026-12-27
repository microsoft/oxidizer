// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Sans-I/O streaming invariants for [`coseva::stream`] and
//! [`coseva::stream::adapters`].
//!
//! Complements `split_differential.rs` by asserting four cross-cutting
//! streaming invariants:
//!
//! 1. **Unified split-invariance matrix**: [`SliceReader`], [`IoReader`], and
//!    [`ByteReader`] agree on records, nulls, byte ranges, record indices, and
//!    `(ErrorKind, Location)` across dialects, read modes, and headered
//!    predicate filtering (including errors inside discarded rows).
//! 2. **`IoWriter` partial-write & `flush()`/`finish()` retry matrix**:
//!    transient write/flush errors and partial writes never poison the writer,
//!    preserve the exact unwritten suffix in [`IoWriter::pending`], keep
//!    [`IoWriter::into_inner`] returning `Err(self)` until `finish()` succeeds,
//!    and retry cleanly to match [`BytesWriter::finish_vec`] byte-for-byte.
//! 3. **`ByteReader` boundary-assembly promptness**:
//!    completed records are emitted immediately upon crossing their boundary,
//!    and strict record limits stay enforced across long streams.
//! 4. **Drop-cancellation (`ErrorKind::Cancelled`)** for both [`ReaderItems`]
//!    and [`WriterChunks`]: undrained drops latch `Cancelled`, drained drops do
//!    not, and prior parse errors are never overwritten by `Cancelled`.

use std::collections::BTreeSet;
use std::io::{self, Cursor, Read, Write};
use std::num::NonZeroUsize;
use std::ops::{ControlFlow, Range};

use bytesbuf::mem::GlobalPool;
use coseva::config::{EmitOptions, FieldCount, FormatOptions, Headers, Limits, ParseOptions, ReadBom, Whitespace, WriteBom};
use coseva::format::{Csv, Dynamic};
use coseva::stream::adapters::{BytesWriter, IoReader, IoWriter, SliceReader};
use coseva::stream::{ByteReader, ReaderItems, RecordWriter};
use coseva::{ByteRecord, Error, ErrorKind, Line, Location, Predicate, Record, TextRecord};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Event {
    Record {
        fields: Vec<Vec<u8>>,
        nulls: Vec<bool>,
        range: Range<usize>,
        index: u64,
    },
    Failure(ErrorKind, Location),
    End,
}

#[derive(Debug, Clone, Copy)]
enum ReadMode {
    Raw,
    Bytes,
    Text,
}

fn event_from_record(record: &Record<'_>) -> Event {
    Event::Record {
        fields: record.iter().map(<[u8]>::to_vec).collect(),
        nulls: (0..record.len()).map(|i| record.is_null(i) == Some(true)).collect(),
        range: record.byte_range(),
        index: record.index(),
    }
}

fn event_from_byte_record(record: &ByteRecord) -> Event {
    Event::Record {
        fields: record.iter().map(<[u8]>::to_vec).collect(),
        nulls: (0..record.len()).map(|i| record.is_null(i) == Some(true)).collect(),
        range: record.byte_range(),
        index: record.index(),
    }
}

fn event_from_text_record(record: &TextRecord) -> Event {
    Event::Record {
        fields: record.iter().map(|s| s.as_bytes().to_vec()).collect(),
        nulls: (0..record.len()).map(|i| record.is_null(i) == Some(true)).collect(),
        range: record.byte_range(),
        index: record.index(),
    }
}

fn failure_event(error: &Error) -> Event {
    Event::Failure(error.kind(), error.location())
}

/// Custom `Read` source that emits at most `pattern[i]` bytes per `read` call
/// and optionally injects `io::ErrorKind::Interrupted` errors between reads.
struct ShortReader<'a> {
    input: &'a [u8],
    offset: usize,
    pattern: &'a [usize],
    step: usize,
    inject_interrupted: bool,
    interrupted_next: bool,
}

impl<'a> ShortReader<'a> {
    fn fixed(input: &'a [u8], chunk_size: usize) -> Self {
        Self {
            input,
            offset: 0,
            pattern: &[],
            step: chunk_size.max(1),
            inject_interrupted: false,
            interrupted_next: false,
        }
    }

    fn alternating(input: &'a [u8], pattern: &'a [usize], inject_interrupted: bool) -> Self {
        assert!(!pattern.is_empty(), "alternating chunk pattern must be non-empty");
        Self {
            input,
            offset: 0,
            pattern,
            step: 0,
            inject_interrupted,
            interrupted_next: inject_interrupted,
        }
    }
}

impl Read for ShortReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.inject_interrupted && self.interrupted_next {
            self.interrupted_next = false;
            return Err(io::Error::new(io::ErrorKind::Interrupted, "simulated EINTR"));
        }
        if self.inject_interrupted {
            self.interrupted_next = true;
        }
        if self.offset >= self.input.len() {
            return Ok(0);
        }
        let max_take = if self.pattern.is_empty() {
            self.step
        } else {
            let size = self.pattern[self.step % self.pattern.len()].max(1);
            self.step += 1;
            size
        };
        let take = (self.input.len() - self.offset).min(buf.len()).min(max_take);
        buf[..take].copy_from_slice(&self.input[self.offset..self.offset + take]);
        self.offset += take;
        Ok(take)
    }
}

fn run_slice(input: &[u8], format: FormatOptions, options: &ParseOptions, mode: ReadMode, predicate: Option<&Predicate>) -> Vec<Event> {
    let mut reader = match SliceReader::with_options(input, format, options.clone()) {
        Ok(reader) => reader,
        Err(error) => return vec![failure_event(&error)],
    };
    let mut events = Vec::new();
    match (mode, predicate) {
        (ReadMode::Raw, Some(pred)) => loop {
            match reader.next_matching_line(pred) {
                Ok(Some(mut line)) => match line.record() {
                    Ok(record) => events.push(event_from_record(&record)),
                    Err(error) => {
                        events.push(failure_event(&error));
                        return events;
                    }
                },
                Ok(None) => {
                    events.push(Event::End);
                    return events;
                }
                Err(error) => {
                    events.push(failure_event(&error));
                    return events;
                }
            }
        },
        (ReadMode::Raw, None) => loop {
            match reader.next_line() {
                Ok(Some(mut line)) => match line.record() {
                    Ok(record) => events.push(event_from_record(&record)),
                    Err(error) => {
                        events.push(failure_event(&error));
                        return events;
                    }
                },
                Ok(None) => {
                    events.push(Event::End);
                    return events;
                }
                Err(error) => {
                    events.push(failure_event(&error));
                    return events;
                }
            }
        },
        (ReadMode::Bytes, None) => {
            for item in reader.byte_records() {
                match item {
                    Ok(record) => events.push(event_from_byte_record(&record)),
                    Err(error) => {
                        events.push(failure_event(&error));
                        return events;
                    }
                }
            }
            events.push(Event::End);
            events
        }
        (ReadMode::Text, None) => {
            for item in reader.text_records() {
                match item {
                    Ok(record) => events.push(event_from_text_record(&record)),
                    Err(error) => {
                        events.push(failure_event(&error));
                        return events;
                    }
                }
            }
            events.push(Event::End);
            events
        }
        (ReadMode::Bytes, Some(pred)) => {
            for item in reader.matching_byte_records(pred) {
                match item {
                    Ok(record) => events.push(event_from_byte_record(&record)),
                    Err(error) => {
                        events.push(failure_event(&error));
                        return events;
                    }
                }
            }
            events.push(Event::End);
            events
        }
        (ReadMode::Text, Some(pred)) => {
            for item in reader.matching_text_records(pred) {
                match item {
                    Ok(record) => events.push(event_from_text_record(&record)),
                    Err(error) => {
                        events.push(failure_event(&error));
                        return events;
                    }
                }
            }
            events.push(Event::End);
            events
        }
    }
}

fn read_line_event(
    line: &mut Line<'_>,
    mode: ReadMode,
    byte_record: &mut ByteRecord,
    text_record: &mut TextRecord,
) -> Result<Event, Error> {
    match mode {
        ReadMode::Raw => line.record().map(|r| event_from_record(&r)),
        ReadMode::Bytes => {
            line.read_byte_record_into(byte_record)?;
            Ok(event_from_byte_record(byte_record))
        }
        ReadMode::Text => {
            line.read_text_record_into(text_record)?;
            Ok(event_from_text_record(text_record))
        }
    }
}

fn run_io<R: Read>(source: R, format: FormatOptions, options: ParseOptions, mode: ReadMode, predicate: Option<&Predicate>) -> Vec<Event> {
    let mut reader = match IoReader::with_options(source, format, options) {
        Ok(reader) => reader,
        Err(error) => return vec![failure_event(&error)],
    };
    let mut events = Vec::new();
    let mut byte_record = ByteRecord::new();
    let mut text_record = TextRecord::new();

    match (mode, predicate) {
        (ReadMode::Bytes, None) => loop {
            match reader.read_byte_record_into(&mut byte_record) {
                Ok(true) => events.push(event_from_byte_record(&byte_record)),
                Ok(false) => {
                    events.push(Event::End);
                    return events;
                }
                Err(error) => {
                    events.push(failure_event(&error));
                    return events;
                }
            }
        },
        (ReadMode::Text, None) => loop {
            match reader.read_text_record_into(&mut text_record) {
                Ok(true) => events.push(event_from_text_record(&text_record)),
                Ok(false) => {
                    events.push(Event::End);
                    return events;
                }
                Err(error) => {
                    events.push(failure_event(&error));
                    return events;
                }
            }
        },
        (_, pred) => loop {
            let next = match pred {
                Some(predicate) => reader.next_matching_line(predicate),
                None => reader.next_line(),
            };
            match next {
                Ok(Some(mut line)) => match read_line_event(&mut line, mode, &mut byte_record, &mut text_record) {
                    Ok(event) => events.push(event),
                    Err(error) => {
                        events.push(failure_event(&error));
                        return events;
                    }
                },
                Ok(None) => {
                    events.push(Event::End);
                    return events;
                }
                Err(error) => {
                    events.push(failure_event(&error));
                    return events;
                }
            }
        },
    }
}

fn drain_reader_items<B: AsRef<[u8]>>(
    items: &mut ReaderItems<'_, B>,
    mode: ReadMode,
    predicate: Option<&Predicate>,
    byte_record: &mut ByteRecord,
    text_record: &mut TextRecord,
    events: &mut Vec<Event>,
) -> ControlFlow<()> {
    match (mode, predicate) {
        (ReadMode::Bytes, None) => loop {
            match items.read_byte_record_into(byte_record) {
                Ok(true) => events.push(event_from_byte_record(byte_record)),
                Ok(false) => return ControlFlow::Continue(()),
                Err(error) => {
                    events.push(failure_event(&error));
                    return ControlFlow::Break(());
                }
            }
        },
        (ReadMode::Text, None) => loop {
            match items.read_text_record_into(text_record) {
                Ok(true) => events.push(event_from_text_record(text_record)),
                Ok(false) => return ControlFlow::Continue(()),
                Err(error) => {
                    events.push(failure_event(&error));
                    return ControlFlow::Break(());
                }
            }
        },
        (_, pred) => loop {
            let next = match pred {
                Some(predicate) => items.next_matching_line(predicate),
                None => items.next_line(),
            };
            match next {
                Ok(Some(mut line)) => match read_line_event(&mut line, mode, byte_record, text_record) {
                    Ok(event) => events.push(event),
                    Err(error) => {
                        events.push(failure_event(&error));
                        return ControlFlow::Break(());
                    }
                },
                Ok(None) => return ControlFlow::Continue(()),
                Err(error) => {
                    events.push(failure_event(&error));
                    return ControlFlow::Break(());
                }
            }
        },
    }
}

fn run_byte_reader(
    chunks: &[&[u8]],
    format: FormatOptions,
    options: &ParseOptions,
    mode: ReadMode,
    predicate: Option<&Predicate>,
) -> Vec<Event> {
    let mut reader = match ByteReader::with_options(format, options.clone()) {
        Ok(reader) => reader,
        Err(error) => return vec![failure_event(&error)],
    };
    let mut byte_record = ByteRecord::new();
    let mut text_record = TextRecord::new();
    let mut events = Vec::new();

    for &chunk in chunks {
        match reader.push(chunk) {
            Ok(mut items) => {
                if drain_reader_items(&mut items, mode, predicate, &mut byte_record, &mut text_record, &mut events).is_break() {
                    return events;
                }
            }
            Err(error) => {
                events.push(failure_event(&error));
                return events;
            }
        }
    }

    match reader.finish() {
        Ok(mut items) => {
            if drain_reader_items(&mut items, mode, predicate, &mut byte_record, &mut text_record, &mut events).is_continue() {
                events.push(Event::End);
            }
        }
        Err(error) => events.push(failure_event(&error)),
    }
    events
}

/// Choose cut points for sampled 2-split partitions `(i, j)`.
///
/// Includes edges, BOM offsets, structural bytes (delimiters, quotes, escapes,
/// line endings, comments), and evenly spaced points so hazardous boundaries
/// are always hit while keeping test runtime tight.
fn sample_cut_points(input: &[u8]) -> Vec<usize> {
    // Miri keeps every single split and bytewise feed, with fewer paired cuts.
    let (exhaustive_length, sample_size) = if cfg!(miri) { (4, 4) } else { (20, 16) };
    if input.len() <= exhaustive_length {
        return (0..=input.len()).collect();
    }
    let mut points = BTreeSet::new();
    for edge in 0..=4 {
        if edge <= input.len() {
            points.insert(edge);
        }
        points.insert(input.len().saturating_sub(edge));
    }
    for (idx, &byte) in input.iter().enumerate() {
        if matches!(byte, b'\r' | b'\n' | b'"' | b'\\' | b'#' | b',' | b'\t') {
            points.insert(idx);
            points.insert(idx + 1);
        }
    }
    let step = (input.len() / 8).max(1);
    let mut pos = 0;
    while pos <= input.len() {
        points.insert(pos);
        pos += step;
    }
    let all: Vec<usize> = points.into_iter().collect();
    if all.len() <= sample_size {
        return all;
    }
    let stride = all.len().div_ceil(sample_size);
    let mut sampled: Vec<usize> = all.iter().step_by(stride).copied().collect();
    if sampled.last().copied() != Some(input.len()) {
        sampled.push(input.len());
    }
    sampled
}

fn assert_split_invariance(
    label: &str,
    input: &[u8],
    format: FormatOptions,
    options: &ParseOptions,
    mode: ReadMode,
    predicate: Option<&Predicate>,
) {
    let expected = run_slice(input, format, options, mode, predicate);

    // Every 1-split partition (0..=input.len()) through ByteReader.
    for split in 0..=input.len() {
        let chunks = [&input[..split], &input[split..]];
        let actual = run_byte_reader(&chunks, format, options, mode, predicate);
        assert_eq!(actual, expected, "{label}: ByteReader 1-split={split} mode={mode:?}");
    }

    // Sampled 2-split partitions (i, j) through ByteReader.
    let cuts = sample_cut_points(input);
    for (a_idx, &i) in cuts.iter().enumerate() {
        for &j in &cuts[a_idx..] {
            let chunks = [&input[..i], &input[i..j], &input[j..]];
            let actual = run_byte_reader(&chunks, format, options, mode, predicate);
            assert_eq!(actual, expected, "{label}: ByteReader 2-split=({i},{j}) mode={mode:?}");
        }
    }

    // 1-byte-at-a-time drip through ByteReader.
    let single_bytes: Vec<&[u8]> = input.chunks(1).collect();
    let actual_drip = run_byte_reader(&single_bytes, format, options, mode, predicate);
    assert_eq!(actual_drip, expected, "{label}: ByteReader 1-byte drip mode={mode:?}");

    // IoReader across varied small chunk sizes and matching buffer capacities.
    for chunk_size in [1_usize, 2, 3, 7, 13, 64] {
        let actual = run_io(
            ShortReader::fixed(input, chunk_size),
            format,
            options.clone().buffer_capacity(chunk_size),
            mode,
            predicate,
        );
        assert_eq!(actual, expected, "{label}: IoReader fixed chunk_size={chunk_size} mode={mode:?}");
    }

    // Custom alternating short-reading Read with injected EINTR.
    let actual_short = run_io(
        ShortReader::alternating(input, &[1, 2, 1, 3, 5, 1, 7], true),
        format,
        options.clone().buffer_capacity(3),
        mode,
        predicate,
    );
    assert_eq!(
        actual_short, expected,
        "{label}: IoReader alternating short-read + EINTR mode={mode:?}"
    );
}

struct DialectCase {
    label: &'static str,
    format: FormatOptions,
    options: ParseOptions,
    input: &'static [u8],
}

fn dialect_matrix_cases() -> Vec<DialectCase> {
    let no_headers = || ParseOptions::new().headers(Headers::None);
    let strict_width = ParseOptions::new().headers(Headers::None).field_count(FieldCount::MatchFirst);
    let commented_trimmed = FormatOptions::COMMENTED_CSV.trim(Whitespace::ALL.unquoted_only());

    vec![
        // Standard CSV: BOM, CRLF/CR/LF, multiline quoted, escaped quotes, empty records.
        DialectCase {
            label: "csv_bom_multiline_escaped_empty",
            format: FormatOptions::CSV,
            options: no_headers(),
            input: b"\xEF\xBB\xBFa,\"b\"\"c\",d\r\n\"line1\nline2\r\nline3\",,\r\n\nplain\r",
        },
        // Standard CSV: malformed quotes and field-count mismatch.
        DialectCase {
            label: "csv_unexpected_byte_after_quote",
            format: FormatOptions::CSV,
            options: no_headers(),
            input: b"a,b\n\"ok\"bad,c\n",
        },
        DialectCase {
            label: "csv_unterminated_quoted_field",
            format: FormatOptions::CSV,
            options: no_headers(),
            input: b"a,b\n\"still\nopen",
        },
        DialectCase {
            label: "csv_field_count_mismatch",
            format: FormatOptions::CSV,
            options: strict_width,
            input: b"a,b\n1,2\nonly_one\n",
        },
        // Invalid UTF-8 (valid for raw/byte modes, exact InvalidUtf8 + Location for text mode).
        DialectCase {
            label: "csv_invalid_utf8",
            format: FormatOptions::CSV,
            options: no_headers(),
            input: b"ok,row\nfoo,\xFF\xFEbar\nnext,row\n",
        },
        // TSV: tabs, quotes, CRLF, empty fields.
        DialectCase {
            label: "tsv_multiline_and_empty",
            format: FormatOptions::TSV,
            options: no_headers(),
            input: b"\xEF\xBB\xBFk\tv\r\n\"a\tb\nc\"\t\"x\"\"y\"\n\t\n",
        },
        // RFC4180: valid CRLF document.
        DialectCase {
            label: "rfc4180_valid_crlf",
            format: FormatOptions::RFC4180,
            options: no_headers(),
            input: b"col1,col2\r\n\"a\r\nb\",\"c\"\"d\"\r\n,\r\n",
        },
        // RFC4180: rejects bare LF with InvalidRecordEnding.
        DialectCase {
            label: "rfc4180_bare_lf_error",
            format: FormatOptions::RFC4180,
            options: no_headers(),
            input: b"a,b\r\nc,d\ne,f\r\n",
        },
        // RFC4180: rejects leading UTF-8 BOM with RejectedBom even when BOM is split.
        DialectCase {
            label: "rfc4180_rejected_bom",
            format: FormatOptions::RFC4180,
            options: no_headers(),
            input: b"\xEF\xBB\xBFa,b\r\n",
        },
        // CSV with ReadBom::Preserve keeps BOM bytes intact.
        DialectCase {
            label: "csv_preserve_bom",
            format: FormatOptions::CSV.read_bom(ReadBom::Preserve),
            options: no_headers(),
            input: b"\xEF\xBB\xBFa,b\nc,d\n",
        },
        // MYSQL: tab-delimited, backslash escapes, \N nulls, escaped newline.
        DialectCase {
            label: "mysql_escapes_and_nulls",
            format: FormatOptions::MYSQL,
            options: no_headers(),
            input: b"id\t\\N\tval\\t1\n2\ta\\\\b\tline1\\\nline2\n",
        },
        // POSTGRES_COPY_CSV: empty unquoted == NULL, "" == empty non-null, "" escape.
        DialectCase {
            label: "postgres_csv_nulls_and_empty",
            format: FormatOptions::POSTGRES_COPY_CSV,
            options: no_headers(),
            input: b",\"\",\"a\"\"b\"\r\n\"line1\nline2\",,\n",
        },
        // Comments + whitespace trimming (unquoted only) + skipped blank lines.
        DialectCase {
            label: "commented_trimmed_csv",
            format: commented_trimmed,
            options: no_headers(),
            input: b"# leading comment\n\n  alpha , \"  kept  \" \r\n# mid comment\r\n  beta , gamma  \n\n",
        },
        // Commented + trimmed CSV with error after comment lines (verifies line numbers).
        DialectCase {
            label: "commented_trimmed_error_location",
            format: commented_trimmed,
            options: no_headers(),
            input: b"# c1\n# c2\n  ok , row \n  bad\"quote , x \n",
        },
    ]
}

#[test]
fn unified_split_invariance_across_dialects_and_read_modes() {
    for case in dialect_matrix_cases() {
        for mode in [ReadMode::Raw, ReadMode::Bytes, ReadMode::Text] {
            assert_split_invariance(case.label, case.input, case.format, &case.options, mode, None);
        }
    }
}

#[test]
fn unified_split_invariance_headered_predicate_filtering() {
    let headered = ParseOptions::new().headers(Headers::FirstRecord);

    // Valid multi-row document with BOM, CRLF, multiline quoted fields, matching & non-matching rows.
    let valid_doc = b"\xEF\xBB\xBFcity,country,note\r\n\
        Boston,US,\"east\ncoast\"\r\n\
        Paris,FR,\"euro\"\"pe\"\n\
        Denver,US,mile high\r\n\
        Tokyo,JP,pacific\n\
        Austin,US,texas";

    let predicates = [
        ("eq_name_hit", Predicate::equals("country", "US")),
        ("eq_name_miss", Predicate::equals("country", "DE")),
        ("contains_name", Predicate::contains("note", "coast")),
        ("starts_with_index", Predicate::starts_with(0, "Den")),
        ("ends_with_name", Predicate::ends_with("city", "ton")),
        ("missing_header", Predicate::equals("nonexistent", "US")),
    ];

    for (pred_label, predicate) in &predicates {
        for mode in [ReadMode::Raw, ReadMode::Bytes, ReadMode::Text] {
            assert_split_invariance(pred_label, valid_doc, FormatOptions::CSV, &headered, mode, Some(predicate));
        }
    }
}

fn assert_predicate_error_case(label: &str, input: &[u8], options: &ParseOptions, predicate: &Predicate, expected_kind: ErrorKind) {
    let expected = run_slice(input, FormatOptions::CSV, options, ReadMode::Raw, Some(predicate));
    assert!(
        expected
            .iter()
            .any(|event| matches!(event, Event::Failure(kind, _) if *kind == expected_kind)),
        "{label}: expected {expected_kind:?}, got {expected:?}"
    );
    assert_split_invariance(label, input, FormatOptions::CSV, options, ReadMode::Raw, Some(predicate));
}

#[test]
fn unified_split_invariance_predicate_validates_discarded_rows_and_duplicate_headers() {
    let headered = ParseOptions::new().headers(Headers::FirstRecord);
    let headered_strict = ParseOptions::new()
        .headers(Headers::FirstRecord)
        .field_count(FieldCount::MatchFirst);
    let pred_us = Predicate::equals("country", "US");

    assert_predicate_error_case(
        "discarded_row_quote_error",
        b"city,country\nBoston,US\nParis,FR\"bad\nDenver,US\n",
        &headered,
        &pred_us,
        ErrorKind::UnexpectedQuote,
    );
    assert_predicate_error_case(
        "discarded_row_width_error",
        b"city,country\nBoston,US\nonly_one_field\nDenver,US\n",
        &headered_strict,
        &pred_us,
        ErrorKind::FieldCountMismatch { expected: 2, actual: 1 },
    );
    assert_predicate_error_case(
        "zero_match_predicate_still_validates_syntax",
        b"city,country\nBoston,US\nParis,\"unterminated",
        &headered,
        &Predicate::equals("country", "DE"),
        ErrorKind::UnterminatedQuotedField,
    );
    assert_predicate_error_case(
        "duplicate_header_predicate",
        b"k,k\n1,2\n",
        &headered,
        &Predicate::equals("k", "1"),
        ErrorKind::DuplicateHeader,
    );
}

#[derive(Debug, Clone, Copy)]
enum WriteFault {
    Partial(usize),
    Error(io::ErrorKind),
}

#[derive(Debug)]
struct FaultySink {
    written: Vec<u8>,
    write_script: Vec<WriteFault>,
    write_idx: usize,
    flush_errors: Vec<Option<io::ErrorKind>>,
    flush_idx: usize,
    write_calls: usize,
    flush_calls: usize,
    default_max_write: usize,
}

impl FaultySink {
    fn new(write_script: Vec<WriteFault>, flush_errors: Vec<Option<io::ErrorKind>>, default_max_write: usize) -> Self {
        Self {
            written: Vec::new(),
            write_script,
            write_idx: 0,
            flush_errors,
            flush_idx: 0,
            write_calls: 0,
            flush_calls: 0,
            default_max_write: default_max_write.max(1),
        }
    }
}

impl Write for FaultySink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_calls += 1;
        let action = if self.write_idx < self.write_script.len() {
            let fault = self.write_script[self.write_idx];
            self.write_idx += 1;
            fault
        } else {
            WriteFault::Partial(self.default_max_write)
        };
        match action {
            WriteFault::Partial(max_bytes) => {
                let take = buf.len().min(max_bytes.max(1));
                self.written.extend_from_slice(&buf[..take]);
                Ok(take)
            }
            WriteFault::Error(kind) => Err(io::Error::new(kind, "injected write fault")),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_calls += 1;
        if self.flush_idx < self.flush_errors.len() {
            let fault = self.flush_errors[self.flush_idx];
            self.flush_idx += 1;
            if let Some(kind) = fault {
                return Err(io::Error::new(kind, "injected flush fault"));
            }
        }
        Ok(())
    }
}

fn check_prefix_invariant(writer: &IoWriter<'_, FaultySink>, reference: &[u8]) {
    let mut combined = writer.get_ref().written.clone();
    combined.extend_from_slice(&writer.pending().to_vec());
    assert!(
        reference.starts_with(&combined),
        "written ({} bytes) + pending ({} bytes) diverged from reference ({} bytes)",
        writer.get_ref().written.len(),
        writer.pending().len(),
        reference.len(),
    );
}

fn build_reference_output(rows: &[[&str; 3]], format: FormatOptions, options: EmitOptions, memory: &GlobalPool) -> Vec<u8> {
    let mut ref_writer = BytesWriter::with_options(format, options, memory).expect("valid options");
    for row in rows {
        ref_writer.push(*row).expect("push ref");
    }
    let mut ref_pending = ref_writer.begin_record().expect("begin ref");
    ref_pending.write_field("pending_row").expect("field");
    ref_pending.write_field("value, with \"quotes\"\nand newline").expect("field");
    ref_pending.write_field("42").expect("field");
    ref_pending.finish().expect("finish pending ref");
    ref_writer.finish_vec().expect("finish ref")
}

fn retry_flush_until_ok(writer: &mut IoWriter<'_, FaultySink>, expected: &[u8]) {
    loop {
        match writer.flush() {
            Ok(()) => return,
            Err(retry_err) => {
                assert!(matches!(
                    retry_err.kind(),
                    ErrorKind::Io(io::ErrorKind::WouldBlock | io::ErrorKind::BrokenPipe)
                ));
                assert!(writer.failure().is_none());
                check_prefix_invariant(writer, expected);
            }
        }
    }
}

fn retry_finish_until_ok<'m>(mut writer: IoWriter<'m, FaultySink>, expected: &[u8]) -> IoWriter<'m, FaultySink> {
    loop {
        match writer.finish() {
            Ok(()) => return writer,
            Err(err) => {
                assert!(matches!(
                    err.kind(),
                    ErrorKind::Io(io::ErrorKind::WouldBlock | io::ErrorKind::BrokenPipe)
                ));
                assert!(writer.failure().is_none());
                check_prefix_invariant(&writer, expected);
                assert_eq!(
                    writer.get_ref().written.len() + writer.pending().len(),
                    expected.len(),
                    "written + pending must equal full document length during finish retry"
                );
                writer = writer
                    .into_inner()
                    .expect_err("into_inner must still return Err while finish retrying");
            }
        }
    }
}

fn run_io_writer_retry_case(rows: &[[&str; 3]], bom: WriteBom, chunk_size: usize, memory: &GlobalPool) {
    let format = FormatOptions::CSV.write_bom(bom);
    let options = EmitOptions::new().output_chunk_size(NonZeroUsize::new(chunk_size).expect("nonzero"));
    let expected = build_reference_output(rows, format, options, memory);

    let write_script = vec![
        WriteFault::Partial(1),
        WriteFault::Error(io::ErrorKind::Interrupted),
        WriteFault::Error(io::ErrorKind::WouldBlock),
        WriteFault::Partial(2),
        WriteFault::Error(io::ErrorKind::BrokenPipe),
        WriteFault::Partial(3),
        WriteFault::Error(io::ErrorKind::Interrupted),
        WriteFault::Partial(7),
        WriteFault::Error(io::ErrorKind::WouldBlock),
        WriteFault::Partial(1),
        WriteFault::Error(io::ErrorKind::BrokenPipe),
        WriteFault::Partial(2),
    ];
    let flush_errors = vec![
        Some(io::ErrorKind::Interrupted),
        Some(io::ErrorKind::WouldBlock),
        Some(io::ErrorKind::BrokenPipe),
        None,
        Some(io::ErrorKind::WouldBlock),
        Some(io::ErrorKind::Interrupted),
        Some(io::ErrorKind::BrokenPipe),
        None,
    ];

    let sink = FaultySink::new(write_script, flush_errors, 3);
    let mut writer = IoWriter::with_options(sink, format, options, memory).expect("valid options");

    for row in rows {
        match writer.push(*row) {
            Ok(()) => {
                assert!(writer.failure().is_none());
                assert!(writer.pending().is_empty());
            }
            Err(err) => {
                assert!(err.record_accepted());
                assert!(matches!(
                    err.error().kind(),
                    ErrorKind::Io(io::ErrorKind::WouldBlock | io::ErrorKind::BrokenPipe)
                ));
                assert!(writer.failure().is_none());
                assert!(!writer.pending().is_empty());
                check_prefix_invariant(&writer, &expected);

                writer = writer.into_inner().expect_err("unfinished writer must return Err(self)");
                retry_flush_until_ok(&mut writer, &expected);
                assert!(writer.pending().is_empty());
            }
        }
    }

    // Dropped PendingIoRecord must roll back cleanly without affecting output.
    {
        let mut abandoned = writer.begin_record().expect("begin abandoned");
        abandoned.write_field("should_not_appear").expect("field");
        abandoned.write_field("discard").expect("field");
        abandoned.write_field("0").expect("field");
    }
    assert!(writer.failure().is_none());

    // Committed PendingIoRecord that may hit transient I/O errors during finish().
    let mut pending_rec = writer.begin_record().expect("begin pending");
    pending_rec.write_field("pending_row").expect("field");
    pending_rec.write_field("value, with \"quotes\"\nand newline").expect("field");
    pending_rec.write_field("42").expect("field");
    if let Err(err) = pending_rec.finish() {
        assert!(err.record_accepted());
        assert!(matches!(
            err.error().kind(),
            ErrorKind::Io(io::ErrorKind::WouldBlock | io::ErrorKind::BrokenPipe)
        ));
        assert!(writer.failure().is_none());
        assert!(!writer.pending().is_empty());
        check_prefix_invariant(&writer, &expected);
    }

    writer = writer.into_inner().expect_err("into_inner must reject unfinished writer");
    writer = retry_finish_until_ok(writer, &expected);

    assert!(writer.failure().is_none());
    assert!(writer.pending().is_empty());

    let writes_before = writer.get_ref().write_calls;
    let flushes_before = writer.get_ref().flush_calls;
    writer.finish().expect("idempotent finish");
    assert_eq!(writer.get_ref().write_calls, writes_before);
    assert_eq!(writer.get_ref().flush_calls, flushes_before);

    let sink = writer.into_inner().expect("into_inner must return Ok(sink) after finish");
    assert_eq!(
        sink.written, expected,
        "IoWriter output mismatch for bom={bom:?} chunk_size={chunk_size}"
    );
}

#[test]
fn io_writer_partial_write_and_flush_finish_retry_matrix() {
    let memory = GlobalPool::new();

    let rows: Vec<[&str; 3]> = vec![
        ["city", "note", "pop"],
        ["Boston", "east, \"coast\"", "650706"],
        ["Denver", "line1\nline2", "715522"],
        [
            "LongCityNameExceedingChunk",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "999999999",
        ],
        ["Zurich", "plain", "421878"],
    ];

    for bom in [WriteBom::Omit, WriteBom::Emit] {
        for chunk_size in [1_usize, 7, 64] {
            run_io_writer_retry_case(&rows, bom, chunk_size, &memory);
        }
    }
}

#[test]
fn io_writer_recovers_when_bom_write_fails_mid_sequence() {
    let memory = GlobalPool::new();
    let format = FormatOptions::CSV.write_bom(WriteBom::Emit);
    let options = EmitOptions::new().output_chunk_size(NonZeroUsize::new(1).expect("nonzero"));

    let mut ref_writer = BytesWriter::with_options(format, options, &memory).expect("ref");
    ref_writer.push(["a", "b"]).expect("ref push");
    let expected = ref_writer.finish_vec().expect("ref finish");
    assert_eq!(expected, b"\xEF\xBB\xBFa,b\n");

    // Fail right after writing the first byte (0xEF) of the 3-byte UTF-8 BOM.
    let sink = FaultySink::new(
        vec![
            WriteFault::Partial(1),
            WriteFault::Error(io::ErrorKind::WouldBlock),
            WriteFault::Partial(1),
            WriteFault::Error(io::ErrorKind::BrokenPipe),
            WriteFault::Partial(1),
        ],
        vec![Some(io::ErrorKind::WouldBlock), None],
        2,
    );
    let mut writer = IoWriter::with_options(sink, format, options, &memory).expect("writer");
    let err = writer.push(["a", "b"]).expect_err("mid-BOM would block");
    assert!(err.record_accepted());
    assert_eq!(err.error().kind(), ErrorKind::Io(io::ErrorKind::WouldBlock));
    assert_eq!(writer.get_ref().written, b"\xEF");
    assert_eq!(writer.pending().to_vec(), b"\xBB\xBFa,b\n");
    assert!(writer.failure().is_none());

    let err2 = writer.finish().expect_err("mid-BOM broken pipe");
    assert_eq!(err2.kind(), ErrorKind::Io(io::ErrorKind::BrokenPipe));
    assert_eq!(writer.get_ref().written, b"\xEF\xBB");
    assert_eq!(writer.pending().to_vec(), b"\xBFa,b\n");

    let err3 = writer.finish().expect_err("flush would block");
    assert_eq!(err3.kind(), ErrorKind::Io(io::ErrorKind::WouldBlock));
    assert_eq!(writer.get_ref().written, expected);
    assert!(writer.pending().is_empty());

    writer.finish().expect("final finish succeeds");
    let sink = writer.into_inner().expect("ok after finish");
    assert_eq!(sink.written, expected);
}

#[test]
fn byte_reader_multi_record_tiny_chunks_promptness_and_linearity() {
    const NUM_RECORDS: usize = if cfg!(miri) { 32 } else { 5_000 };

    let mut document = Vec::with_capacity(NUM_RECORDS * 36);
    let mut record_end_offsets = Vec::with_capacity(NUM_RECORDS);
    for i in 0..NUM_RECORDS {
        let row = format!("row-{i:05},\"val,{i}\",{}\n", i * 3);
        document.extend_from_slice(row.as_bytes());
        record_end_offsets.push(document.len());
    }

    // Tight max_record_bytes (256 bytes << ~130 KiB document) ensures each
    // completed record is released promptly instead of accumulating into one
    // oversized record.
    let options = ParseOptions::new().headers(Headers::None).limits(Limits::new(256, 128, 8));
    let mut reader = ByteReader::<Csv>::new(options).expect("valid options");
    let mut record = ByteRecord::new();

    let chunk_sizes = [1_usize, 2, 3, 5, 7];
    let mut offset = 0;
    let mut step = 0;
    let mut emitted = 0_usize;

    while offset < document.len() {
        let take = chunk_sizes[step % chunk_sizes.len()].min(document.len() - offset);
        let chunk = &document[offset..offset + take];
        offset += take;
        step += 1;

        {
            let mut items = reader.push(chunk).expect("push");
            while items.read_byte_record_into(&mut record).expect("read") {
                let expected_c0 = format!("row-{emitted:05}");
                let expected_c1 = format!("val,{emitted}");
                let expected_c2 = format!("{}", emitted * 3);
                assert_eq!(record.get(0), Some(expected_c0.as_bytes()));
                assert_eq!(record.get(1), Some(expected_c1.as_bytes()));
                assert_eq!(record.get(2), Some(expected_c2.as_bytes()));
                assert_eq!(record.index(), emitted as u64);
                assert_eq!(record.byte_range().end, record_end_offsets[emitted]);
                emitted += 1;
            }
        }

        // Promptness invariant: every record whose '\n' has been pushed must
        // already have been emitted on this push (never held back until EOF).
        let expected_ready = record_end_offsets.partition_point(|&end| end <= offset);
        assert_eq!(emitted, expected_ready, "record withheld at byte offset={offset}");

        // Position invariant: record & line counters match emitted records, and
        // byte offset matches the end of the last emitted record.
        let loc = reader.location();
        assert_eq!(loc.record, emitted as u64);
        assert_eq!(loc.line, emitted as u64 + 1);
        let expected_byte = if emitted == 0 { 0 } else { record_end_offsets[emitted - 1] };
        assert_eq!(loc.byte, expected_byte);
    }

    let mut tail = reader.finish().expect("finish");
    assert!(
        !tail.read_byte_record_into(&mut record).expect("tail"),
        "all LF-terminated records should have been emitted before finish"
    );
    assert_eq!(emitted, NUM_RECORDS);
    let final_loc = tail.location();
    assert_eq!(final_loc.byte, document.len());
    assert_eq!(final_loc.record, NUM_RECORDS as u64);
    assert_eq!(final_loc.line, NUM_RECORDS as u64 + 1);
}

#[test]
fn byte_reader_single_long_record_split_across_tiny_chunks_scales_linearly() {
    const PAYLOAD_LEN: usize = if cfg!(miri) { 257 } else { 128 * 1024 };
    let payload: Vec<u8> = (0..PAYLOAD_LEN).map(|i| b"abcdefghijklmnopqrstuvwxyz"[i % 26]).collect();
    let mut input = Vec::with_capacity(PAYLOAD_LEN + 16);
    input.extend_from_slice(b"head,\"");
    input.extend_from_slice(&payload);
    input.extend_from_slice(b"\",tail\n");

    let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None)).expect("valid");
    let mut record = ByteRecord::new();
    let mut emitted = 0_usize;

    let chunk_count = input.chunks(5).len();
    for (idx, chunk) in input.chunks(5).enumerate() {
        let mut items = reader.push(chunk).expect("push");
        while items.read_byte_record_into(&mut record).expect("read") {
            assert_eq!(record.get(0), Some(b"head".as_slice()));
            assert_eq!(record.get(1), Some(payload.as_slice()));
            assert_eq!(record.get(2), Some(b"tail".as_slice()));
            assert_eq!(record.byte_range(), 0..input.len());
            assert_eq!(record.index(), 0);
            emitted += 1;
        }
        let is_last = idx + 1 == chunk_count;
        assert_eq!(
            emitted,
            usize::from(is_last),
            "long record must emit immediately on the chunk containing its terminator"
        );
    }

    let loc = reader.location();
    assert_eq!(loc.byte, input.len());
    assert_eq!(loc.line, 2);
    assert_eq!(loc.record, 1);

    let mut tail = reader.finish().expect("finish");
    assert!(!tail.read_byte_record_into(&mut record).expect("eof"));
    assert_eq!(emitted, 1);
}

#[test]
fn byte_reader_undrained_drop_cancels_even_when_zero_records_available() {
    // Case A: chunk has 0 complete records (partial line), dropped without draining.
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None)).expect("valid");
    {
        let _items = reader.push(b"partial_without_newline").expect("push");
    }
    let latched = reader.failure().expect("must latch Cancelled");
    assert_eq!(latched.kind(), ErrorKind::Cancelled);
    assert!(latched.is_cancelled());
    assert!(reader.is_done());

    let push_err = reader.push(b"next\n").expect_err("push must surface Cancelled once");
    assert_eq!(push_err.kind(), ErrorKind::Cancelled);
    let finish_err = reader.finish().expect_err("subsequent calls must report ParserFailed");
    assert_eq!(finish_err.kind(), ErrorKind::ParserFailed);

    // Case B: chunk has 2 records, caller reads 1 via next_line() and drops early.
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None)).expect("valid");
    {
        let mut items = reader.push(b"a,1\nb,2\n").expect("push");
        let mut first = items.next_line().expect("first").expect("row");
        assert_eq!(first.record().expect("rec").get(0), Some(b"a".as_slice()));
    }
    assert_eq!(reader.failure().map(Error::kind), Some(ErrorKind::Cancelled));
    assert_eq!(reader.push(b"c,3\n").expect_err("cancelled").kind(), ErrorKind::Cancelled);

    // Case C: caller reads all complete records via read_byte_record_into / read_text_record_into
    // WITHOUT observing Ok(false), then drops early -> still cancels.
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None)).expect("valid");
    let mut byte_rec = ByteRecord::new();
    {
        let mut items = reader.push(b"a,1\n").expect("push");
        assert!(items.read_byte_record_into(&mut byte_rec).expect("first"));
        // Dropped before observing Ok(false)!
    }
    assert_eq!(reader.failure().map(Error::kind), Some(ErrorKind::Cancelled));

    let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None)).expect("valid");
    let mut text_rec = TextRecord::new();
    {
        let mut items = reader.push(b"a,1\n").expect("push");
        assert!(items.read_text_record_into(&mut text_rec).expect("first"));
    }
    assert_eq!(reader.failure().map(Error::kind), Some(ErrorKind::Cancelled));

    // Case D: next_matching_line dropped after finding 1 match before observing Ok(None).
    let pred = Predicate::equals("k", "1");
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::FirstRecord)).expect("valid");
    {
        let mut items = reader.push(b"k,v\n1,a\n1,b\n").expect("push");
        let mut first = items.next_matching_line(&pred).expect("match").expect("row");
        assert_eq!(first.record().expect("rec").get(1), Some(b"a".as_slice()));
    }
    assert_eq!(reader.failure().map(Error::kind), Some(ErrorKind::Cancelled));
    assert_eq!(reader.finish().expect_err("cancelled").kind(), ErrorKind::Cancelled);
}

#[test]
fn byte_reader_drained_drop_does_not_cancel() {
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None)).expect("valid");

    // Partial chunk (0 complete records) drained to Ok(None).
    {
        let mut items = reader.push(b"par").expect("push 1");
        assert!(items.next_line().expect("drain").is_none());
    }
    assert!(reader.failure().is_none());

    // Complete record drained via read_byte_record_into to Ok(false).
    let mut byte_rec = ByteRecord::new();
    {
        let mut items = reader.push(b"tial,1\n").expect("push 2");
        assert!(items.read_byte_record_into(&mut byte_rec).expect("row 1"));
        assert_eq!(byte_rec.get(0), Some(b"partial".as_slice()));
        assert!(!items.read_byte_record_into(&mut byte_rec).expect("done"));
    }
    assert!(reader.failure().is_none());

    // Complete record drained via read_text_record_into to Ok(false).
    let mut text_rec = TextRecord::new();
    {
        let mut items = reader.push(b"second,2\n").expect("push 3");
        assert!(items.read_text_record_into(&mut text_rec).expect("row 2"));
        assert_eq!(text_rec.get(0), Some("second"));
        assert!(!items.read_text_record_into(&mut text_rec).expect("done"));
    }
    assert!(reader.failure().is_none());

    // Trailing unterminated record drained through finish().
    {
        let mut items = reader.push(b"third,3").expect("push 4");
        assert!(items.next_line().expect("pending").is_none());
    }
    assert!(reader.failure().is_none());

    let mut tail = reader.finish().expect("finish");
    let mut last = tail.next_line().expect("last").expect("row 3");
    assert_eq!(last.record().expect("rec").get(0), Some(b"third".as_slice()));
    assert!(tail.next_line().expect("eof").is_none());
    assert!(tail.failure().is_none());
}

#[test]
fn byte_reader_drop_after_parse_error_preserves_original_error() {
    // 1. Error surfaced via line.record(), then ReaderItems dropped immediately.
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None)).expect("valid");
    let orig_loc;
    {
        let mut items = reader.push(b"ok,1\n\"bad\"x,2\n").expect("push");
        let mut first = items.next_line().expect("first").expect("row 1");
        assert_eq!(first.record().expect("rec 1").get(0), Some(b"ok".as_slice()));

        let err = items
            .next_line()
            .and_then(|opt| {
                let mut line = opt.expect("malformed row must be present");
                line.record().map(|_| ())
            })
            .expect_err("expected quote error");
        assert_eq!(err.kind(), ErrorKind::UnexpectedByteAfterQuote(b'x'));
        orig_loc = err.location();
        // Drop `items` immediately without calling next_line() again.
    }
    let latched = reader.failure().expect("failure latched");
    assert_eq!(latched.kind(), ErrorKind::UnexpectedByteAfterQuote(b'x'));
    assert_eq!(latched.location(), orig_loc);
    assert!(!latched.is_cancelled());

    let replay = reader.push(b"more,3\n").expect_err("must report ParserFailed");
    assert_eq!(replay.kind(), ErrorKind::ParserFailed);
    assert_eq!(replay.location(), orig_loc);

    // 2. Error surfaced via read_text_record_into (InvalidUtf8), then ReaderItems dropped.
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None)).expect("valid");
    let mut text = TextRecord::new();
    let utf8_kind;
    let utf8_loc;
    {
        let mut items = reader.push(b"good\n\xFFbad\n").expect("push");
        assert!(items.read_text_record_into(&mut text).expect("row 1"));
        let err = items.read_text_record_into(&mut text).expect_err("invalid utf8");
        assert!(matches!(err.kind(), ErrorKind::InvalidUtf8(_)));
        utf8_kind = err.kind();
        utf8_loc = err.location();
    }
    let latched = reader.failure().expect("utf8 failure latched");
    assert_eq!(latched.kind(), utf8_kind);
    assert_eq!(latched.location(), utf8_loc);
    let finish_replay = reader.finish().expect_err("must report ParserFailed");
    assert_eq!(finish_replay.kind(), ErrorKind::ParserFailed);
    assert_eq!(finish_replay.location(), utf8_loc);

    // 3. Error surfaced via RejectedBom on push(), then ReaderItems dropped.
    let mut reader = ByteReader::with_options(
        FormatOptions::CSV.read_bom(ReadBom::Reject),
        ParseOptions::new().headers(Headers::None),
    )
    .expect("valid");
    {
        let mut items = reader.push(b"\xEF\xBB\xBFa,b\n").expect("push");
        let err = items.next_line().expect_err("rejected bom");
        assert_eq!(err.kind(), ErrorKind::RejectedBom);
    }
    assert_eq!(reader.failure().map(Error::kind), Some(ErrorKind::RejectedBom));
}

#[test]
fn record_writer_undrained_drop_cancels_for_zero_and_multiple_chunks() {
    let memory = GlobalPool::new();

    // Case A: Small record where 0 full chunks are ready (output_chunk_size = 64),
    // dropped without calling next() to observe None.
    let opts_large = EmitOptions::new().output_chunk_size(NonZeroUsize::new(64).expect("nonzero"));
    let mut writer = RecordWriter::<Csv>::new(opts_large, &memory).expect("valid");
    {
        let _chunks = writer.push(["a", "b"]).expect("push");
    }
    let latched = writer.failure().expect("must latch Cancelled");
    assert_eq!(latched.kind(), ErrorKind::Cancelled);
    assert!(latched.is_cancelled());

    assert_eq!(writer.push(["c", "d"]).expect_err("push cancelled").kind(), ErrorKind::Cancelled);
    assert_eq!(
        writer.push_slices(&[b"c", b"d"]).expect_err("push_slices cancelled").kind(),
        ErrorKind::Cancelled
    );
    assert_eq!(
        writer.push_nullable([Some("c"), None]).expect_err("push_nullable cancelled").kind(),
        ErrorKind::Cancelled
    );
    assert_eq!(
        writer.begin_record().expect_err("begin_record cancelled").kind(),
        ErrorKind::Cancelled
    );
    assert_eq!(writer.flush().expect_err("flush cancelled").kind(), ErrorKind::Cancelled);
    assert_eq!(writer.finish().expect_err("finish cancelled").kind(), ErrorKind::Cancelled);

    // Case B: Record exceeding output_chunk_size (4 bytes), taking 1 chunk when more remain.
    let opts_small = EmitOptions::new().output_chunk_size(NonZeroUsize::new(4).expect("nonzero"));
    let mut writer = RecordWriter::<Csv>::new(opts_small, &memory).expect("valid");
    {
        let mut chunks = writer.push(["Boston", "650706"]).expect("push");
        let first = chunks.next().expect("at least one chunk");
        assert_eq!(first.len(), 4);
        // Dropped while more chunks remain!
    }
    assert_eq!(writer.failure().map(Error::kind), Some(ErrorKind::Cancelled));
    assert_eq!(
        writer.begin_record().expect_err("begin_record cancelled").kind(),
        ErrorKind::Cancelled
    );
    assert_eq!(writer.finish().expect_err("finish cancelled").kind(), ErrorKind::Cancelled);

    // Case C: Taking all full chunks WITHOUT calling next() one more time to observe None.
    // "a,b\n" is 4 bytes == output_chunk_size(4) -> exactly 1 full chunk.
    let mut writer = RecordWriter::<Csv>::new(opts_small, &memory).expect("valid");
    {
        let mut chunks = writer.push(["a", "b"]).expect("push");
        let only = chunks.next().expect("1 full chunk");
        assert_eq!(only.to_vec(), b"a,b\n");
        // Dropped without observing None!
    }
    assert_eq!(writer.failure().map(Error::kind), Some(ErrorKind::Cancelled));
    assert_eq!(writer.finish().expect_err("finish cancelled").kind(), ErrorKind::Cancelled);

    // Case D: PendingRecord::finish() returns WriterChunks; dropping it undrained cancels.
    let mut writer = RecordWriter::<Csv>::new(opts_large, &memory).expect("valid");
    {
        let mut pending = writer.begin_record().expect("begin");
        pending.write_field("x").expect("field");
        pending.write_field("y").expect("field");
        let _chunks = pending.finish().expect("commit");
        // Dropped undrained!
    }
    assert_eq!(writer.failure().map(Error::kind), Some(ErrorKind::Cancelled));
    assert_eq!(writer.finish().expect_err("finish cancelled").kind(), ErrorKind::Cancelled);
}

#[test]
fn record_writer_drained_drop_does_not_cancel() {
    let memory = GlobalPool::new();
    let opts = EmitOptions::new().output_chunk_size(NonZeroUsize::new(8).expect("nonzero"));
    let mut writer = RecordWriter::<Csv>::new(opts, &memory).expect("valid");
    let mut out = Vec::new();

    // Small record (0 full chunks ready) drained to None.
    {
        let mut chunks = writer.push(["a", "b"]).expect("push small");
        assert!(chunks.next().is_none());
    }
    assert!(writer.failure().is_none());

    // Large record exceeding output_chunk_size drained to None.
    {
        let chunks = writer.push(["Boston", "650706", "Massachusetts"]).expect("push large");
        let mut yielded = 0_usize;
        for chunk in chunks {
            assert_eq!(chunk.len(), 8);
            out.extend_from_slice(&chunk.to_vec());
            yielded += 1;
        }
        assert!(yielded >= 3);
    }
    assert!(writer.failure().is_none());

    // PendingRecord committed and drained to None.
    {
        let mut pending = writer.begin_record().expect("begin");
        pending.write_field("Denver").expect("field");
        pending.write_field("715522").expect("field");
        for chunk in pending.finish().expect("commit") {
            out.extend_from_slice(&chunk.to_vec());
        }
    }
    assert!(writer.failure().is_none());

    if let Some(tail) = writer.finish().expect("finish") {
        out.extend_from_slice(&tail.to_vec());
    }
    assert_eq!(out, b"a,b\nBoston,650706,Massachusetts\nDenver,715522\n");
}

const fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn byte_reader_is_send_and_sync() {
    assert_send_sync::<ByteReader<Dynamic>>();
    assert_send_sync::<ByteReader<Csv>>();
}

#[test]
fn dropping_unfinished_operation_cancels_reader() {
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None)).expect("valid");
    {
        let mut items = reader.push(b"a,1\nb,2\n").expect("push");
        let mut first = items.next_line().expect("first").expect("row");
        assert_eq!(first.record().expect("rec").get(0), Some(b"a".as_slice()));
    }
    assert!(reader.failure().is_some_and(Error::is_cancelled));
    let err = reader.push(b"c,3\n").expect_err("cancelled");
    assert!(err.is_cancelled());
    let err = reader.finish().expect_err("parser failed");
    assert_eq!(err.kind(), ErrorKind::ParserFailed);
}

#[test]
fn drained_finish_allows_reader_reset_and_reuse() {
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None)).expect("valid");
    {
        let mut items = reader.push(b"a,1\n").expect("push");
        assert!(items.next_line().expect("row").is_some());
        assert!(items.next_line().expect("end").is_none());
    }
    let mut done = reader.finish().expect("finish");
    assert!(done.next_line().expect("eof").is_none());
    let mut reused = done.into_reset_reader().expect("owned reader");
    let mut items = reused.push(b"x,9\n").expect("reused push");
    let mut row = items.next_line().expect("row").expect("some");
    assert_eq!(row.record().expect("rec").get(0), Some(b"x".as_slice()));
    assert!(items.next_line().expect("end").is_none());
}

#[test]
fn record_writer_is_send_and_sync() {
    assert_send_sync::<RecordWriter<'_, Dynamic>>();
    assert_send_sync::<RecordWriter<'_, Csv>>();
}

#[test]
fn dropping_unexhausted_chunks_cancels_writer() {
    let memory = GlobalPool::new();
    let options = EmitOptions::new().output_chunk_size(NonZeroUsize::new(4).expect("nonzero"));
    let mut writer = RecordWriter::<Csv>::new(options, &memory).expect("valid");
    {
        let _chunks = writer.push(["Boston", "650706"]).expect("push");
    }
    assert!(writer.failure().is_some_and(Error::is_cancelled));
    assert!(writer.push(["a", "b"]).expect_err("cancelled").is_cancelled());
    assert!(writer.finish().expect_err("cancelled").is_cancelled());
}

#[test]
fn pending_record_drop_rolls_back_without_cancelling() {
    let memory = GlobalPool::new();
    let mut writer = RecordWriter::<Csv>::new(EmitOptions::new(), &memory).expect("valid");
    {
        let mut rec = writer.begin_record().expect("begin");
        rec.write_field("discard").expect("field");
    }
    assert!(writer.failure().is_none());
    let mut rec = writer.begin_record().expect("begin");
    rec.write_field("keep").expect("field");
    rec.write_field("1").expect("field");
    for _chunk in rec.finish().expect("finish") {}
    let tail = writer.finish().expect("finish").expect("tail");
    assert_eq!(tail.to_vec(), b"keep,1\n");
}

#[test]
fn seeking_to_start_discovers_only_the_first_record_width() {
    let options = ParseOptions::new().headers(Headers::None).field_count(FieldCount::MatchFirst);
    for materialize in [None, Some(false), Some(true)] {
        let mut reader = SliceReader::<Csv>::new(b"a,b\nshort\n", options.clone()).unwrap();
        let start = reader.location();
        if let Some(view) = materialize {
            let mut first = reader.next_line().unwrap().unwrap();
            if view {
                assert_eq!(first.record().unwrap().len(), 2);
            }
        }

        reader.seek(start).unwrap();
        assert_eq!(reader.location(), start);
        assert_eq!(reader.next_line().unwrap().unwrap().record().unwrap().len(), 2);
        let error = reader.next_line().unwrap().unwrap().record().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 1 });
        assert_eq!(error.location().record, 1);
    }
}

#[test]
fn seeking_before_the_first_read_preserves_the_original_first_record_width() {
    let input = b"a,b\nc,d\nshort\n";
    let mut reader = SliceReader::<Csv>::new(
        input,
        ParseOptions::new().headers(Headers::None).field_count(FieldCount::MatchFirst),
    )
    .expect("valid reader");
    // Seek straight to the 1-field row so the reader cannot derive the width
    // from an intermediate 2-field row (`c,d`) first.
    reader
        .seek(Location {
            byte: 8,
            line: 3,
            record: 2,
            field: 0,
        })
        .expect("seek to short row");
    let err = reader
        .next_line()
        .expect("advance to short row")
        .expect("short row")
        .record()
        .expect_err("short row must conflict with first record's 2-field width");
    assert_eq!(err.kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 1 });
    assert_eq!(reader.failure().map(Error::kind), Some(err.kind()));
    let replay = reader.next_line().expect_err("failure must replay");
    assert_eq!(replay.kind(), err.kind());
}

#[test]
fn io_reader_reads_and_seeks() {
    let input = Cursor::new(&b"city,pop\nParis,2\nLyon,1\n"[..]);
    let mut reader = IoReader::<_, Csv>::new(input, ParseOptions::new()).unwrap();
    let mut first = reader.next_line().unwrap().unwrap();
    assert_eq!(first.record().unwrap().get(0), Some(b"Paris".as_slice()));
    let bookmark = reader.location();
    let mut second = reader.next_line().unwrap().unwrap();
    assert_eq!(second.record().unwrap().get(0), Some(b"Lyon".as_slice()));
    assert!(reader.next_line().unwrap().is_none());

    reader.seek(bookmark).unwrap();
    assert_eq!(reader.location(), bookmark);
    let mut again = reader.next_line().unwrap().unwrap();
    assert_eq!(again.record().unwrap().get(0), Some(b"Lyon".as_slice()));
}

#[test]
fn io_reader_replays_first_failure() {
    let input = Cursor::new(&b"a,\"bad\n"[..]);
    let mut reader = IoReader::<_, Csv>::new(input, ParseOptions::new().headers(Headers::None)).unwrap();
    let first_err = match reader.next_line() {
        Ok(Some(mut line)) => line.record().unwrap_err(),
        Err(err) => err,
        Ok(None) => panic!("expected error"),
    };
    assert_eq!(reader.failure().map(Error::kind), Some(first_err.kind()));
    let second_err = reader.next_line().unwrap_err();
    assert_eq!(second_err.kind(), ErrorKind::ParserFailed);
    assert_eq!(second_err.location(), first_err.location());
}

#[test]
fn io_writer_recovers_from_partial_write_and_retries_without_duplication() {
    #[derive(Debug)]
    struct FlakyWriter {
        written: Vec<u8>,
        max_per_write: usize,
        fail_after: usize,
        writes: usize,
        blocked: bool,
    }

    impl Write for FlakyWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.blocked {
                return Err(io::Error::new(io::ErrorKind::WouldBlock, "try again"));
            }
            if self.writes >= self.fail_after {
                self.blocked = true;
                return Err(io::Error::new(io::ErrorKind::WouldBlock, "try again"));
            }
            self.writes += 1;
            let take = buf.len().min(self.max_per_write);
            self.written.extend_from_slice(&buf[..take]);
            Ok(take)
        }

        fn flush(&mut self) -> io::Result<()> {
            if self.blocked {
                return Err(io::Error::new(io::ErrorKind::WouldBlock, "flush blocked"));
            }
            Ok(())
        }
    }

    let memory = GlobalPool::new();
    let sink = FlakyWriter {
        written: Vec::new(),
        max_per_write: 3,
        fail_after: 2,
        writes: 0,
        blocked: false,
    };
    let options = EmitOptions::new().output_chunk_size(NonZeroUsize::new(8).expect("nonzero"));
    let mut writer = IoWriter::<_, Csv>::new(sink, options, &memory).expect("valid");
    let err = writer.push(["Boston", "650706"]).expect_err("would block");
    assert!(err.record_accepted());
    assert_eq!(err.error().kind(), ErrorKind::Io(io::ErrorKind::WouldBlock));
    assert!(writer.failure().is_none());
    assert!(!writer.pending().is_empty());

    writer.get_mut().blocked = false;
    writer.get_mut().fail_after = usize::MAX;
    writer.flush().expect("flush retry");
    assert!(writer.pending().is_empty());

    writer.push(["Denver", "715522"]).expect("second row");
    writer.finish().expect("finish");
    let sink = writer.into_inner().expect("finished");
    assert_eq!(sink.written, b"Boston,650706\nDenver,715522\n");
}
