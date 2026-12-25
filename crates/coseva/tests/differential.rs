// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Differential and generated-input tests.

mod common;

use std::error::Error as StdError;
use std::io::{Cursor, Read};

use bytesbuf::mem::GlobalPool;
use common::differential::Generator;
#[cfg(feature = "test-util")]
use common::differential::{TARGETS, Target, assert_matches_general_parser, read_fields};
#[cfg(feature = "test-util")]
use coseva::Error;
use coseva::config::{BlankRecords, EmitOptions, Escape, FormatOptions, Headers, Limits, ParseOptions, RecordEnding, Recovery, Syntax};
#[cfg(feature = "test-util")]
use coseva::config::{FieldCount, Nulls};
use coseva::format::Csv;
use coseva::stream::adapters::{BytesWriter, IoReader, IoWriter, SliceReader};
use coseva::stream::{ByteReader, ReaderItems};
use coseva::{ByteRecord, ErrorKind, Location, TextRecord};

type Rows = Vec<Vec<Vec<u8>>>;

#[test]
fn windowed_text_reads_preserve_long_quoted_fields_and_predicted_quote_errors() {
    let value = "x".repeat(256);
    let input = format!("\"{value}\",tail\n");
    let options = ParseOptions::new().headers(Headers::None);
    let mut parser = IoReader::with_options(Cursor::new(input.as_bytes()), FormatOptions::CSV, options.clone()).unwrap();
    let mut record = TextRecord::new();
    assert!(parser.read_text_record_into(&mut record).unwrap());
    assert_eq!(record.get(0), Some(value.as_str()));
    assert_eq!(record.get(1), Some("tail"));
    assert_eq!(record.byte_range(), 0..input.len());
    assert!(!parser.read_text_record_into(&mut record).unwrap());

    for (input, invalid_byte) in [
        (b"a,\"good\",tail\na\"bad\n".as_slice(), 15),
        (b"a,\"good\",tail\na,\"good\",tail\"bad\n", 27),
    ] {
        let mut parser = IoReader::with_options(Cursor::new(input), FormatOptions::CSV, options.clone()).unwrap();
        assert!(parser.read_text_record_into(&mut record).unwrap());
        assert_eq!(record.get(1), Some("good"));
        let error = parser.read_text_record_into(&mut record).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
        assert_eq!(error.location().byte, invalid_byte);
    }
}

#[test]
fn field_count_error_uses_owned_record_width_not_header_spans() {
    use common::{FrontEnd, ReadPath, parse_snapshots};

    let input = b"a,b,c\n1,2\n";
    let options = ParseOptions::new().field_count(coseva::config::FieldCount::MatchFirst);
    for frontend in [
        FrontEnd::Slice,
        FrontEnd::Io(1),
        FrontEnd::Io(64),
        FrontEnd::Push(1),
        FrontEnd::Push(64),
    ] {
        for path in [ReadPath::Borrowed, ReadPath::Bytes, ReadPath::Text] {
            let (kind, location) = parse_snapshots(input, FormatOptions::CSV, options.clone(), frontend, path, None).unwrap_err();
            assert_eq!(kind, ErrorKind::FieldCountMismatch { expected: 3, actual: 2 });
            assert_eq!(
                location,
                Location {
                    byte: input.len(),
                    line: 3,
                    record: 1,
                    field: 2
                },
                "{frontend:?}/{path:?}"
            );
        }
    }
}

fn generated_rows() -> Rows {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789,\";'|\r\n\t\\\0";
    let mut generator = Generator(0xC5_61_9B_42_D3_8F_27_A1);
    let count = common::iterations(512, 16);
    let mut rows = Vec::with_capacity(count);
    for _ in 0..count {
        let field_count = generator.below(7) + 1;
        let mut row = Vec::with_capacity(field_count);
        for _ in 0..field_count {
            let field_len = generator.below(49);
            let mut field = Vec::with_capacity(field_len);
            for _ in 0..field_len {
                field.push(ALPHABET[generator.below(ALPHABET.len())]);
            }
            row.push(field);
        }
        rows.push(row);
    }
    rows
}

fn parse_better(input: &[u8]) -> Result<Rows, Box<dyn StdError>> {
    let mut reader = SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new().headers(Headers::None))?;
    let mut rows = Vec::new();
    while let Some(mut line) = reader.next_line()? {
        let record = line.record()?;
        rows.push(record.iter().map(<[u8]>::to_vec).collect());
    }
    Ok(rows)
}

fn parse_csv(input: &[u8]) -> Result<Rows, Box<dyn StdError>> {
    csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(input)
        .byte_records()
        .map(|record| record.map(|record| record.iter().map(<[u8]>::to_vec).collect()).map_err(Into::into))
        .collect()
}

fn parse_better_owned(input: &[u8]) -> Result<Rows, Box<dyn StdError>> {
    let mut reader = SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new().headers(Headers::None))?;
    let mut record = ByteRecord::with_capacity(8, 128);
    let mut rows = Vec::new();
    while let Some(mut line) = reader.next_line()? {
        line.read_byte_record_into(&mut record)?;
        let mut row = Vec::with_capacity(record.len());
        for index in 0..record.len() {
            row.push(record.get(index).ok_or("owned record endpoint was missing")?.to_vec());
        }
        rows.push(row);
    }
    Ok(rows)
}

fn parse_io_owned(input: &[u8]) -> Result<Rows, Box<dyn StdError>> {
    let mut reader = IoReader::with_options(
        Cursor::new(input),
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::None).buffer_capacity(127),
    )?;
    let mut record = ByteRecord::with_capacity(8, 128);
    let mut rows = Vec::new();
    while reader.read_byte_record_into(&mut record)? {
        rows.push(record.iter().map(<[u8]>::to_vec).collect());
    }
    Ok(rows)
}

#[test]
fn generated_records_match_csv() -> Result<(), Box<dyn StdError>> {
    let expected = generated_rows();
    let memory = GlobalPool::new();

    let mut better = IoWriter::with_options(Vec::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    for row in &expected {
        better.push(row.iter().map(Vec::as_slice))?;
    }
    better.finish()?;
    let better_output = better.into_inner().expect("finished writer");
    assert_eq!(parse_better(&better_output)?, expected);
    assert_eq!(parse_better_owned(&better_output)?, expected);
    assert_eq!(parse_io_owned(&better_output)?, expected);
    assert_eq!(parse_csv(&better_output)?, expected);

    let mut direct = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new(), &memory)?;
    for row in &expected {
        let fields: Vec<&[u8]> = row.iter().map(Vec::as_slice).collect();
        direct.push_slices(&fields)?;
    }
    let direct_output = direct.finish_vec()?;
    assert_eq!(parse_better(&direct_output)?, expected);
    assert_eq!(parse_csv(&direct_output)?, expected);

    let mut csv = csv::WriterBuilder::new().flexible(true).from_writer(Vec::new());
    for row in &expected {
        csv.write_record(row)?;
    }
    let csv_output = csv.into_inner()?;
    assert_eq!(parse_better(&csv_output)?, expected);
    assert_eq!(parse_better_owned(&csv_output)?, expected);
    assert_eq!(parse_io_owned(&csv_output)?, expected);
    assert_eq!(parse_csv(&csv_output)?, expected);
    Ok(())
}

#[test]
fn generated_custom_dialect_round_trips() -> Result<(), Box<dyn StdError>> {
    let format = FormatOptions::CSV
        .delimiter(b';')
        .quote(b'\'')
        .record_ending(RecordEnding::Byte(b'|'))
        .escape(Escape::Backslash(b'\\'));
    let expected = generated_rows();
    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(Vec::new(), format, EmitOptions::new(), &memory)?;
    for row in &expected {
        writer.push(row.iter().map(Vec::as_slice))?;
    }
    writer.finish()?;
    let output = writer.into_inner().expect("finished writer");

    let mut reader = SliceReader::with_options(&output, format, ParseOptions::new().headers(Headers::None))?;
    for expected_row in expected {
        let mut line = reader.next_line()?.expect("missing generated record");
        let row = line.record()?;
        assert_eq!(row.iter().collect::<Vec<_>>(), expected_row);
    }
    assert!(reader.next_line()?.is_none());
    Ok(())
}

#[test]
fn arbitrary_inputs_respect_limits_without_panicking() -> Result<(), Box<dyn StdError>> {
    const ALPHABET: &[u8] = b"ab,\"\r\n\\\0";
    let mut generator = Generator(0x74_0C_2E_91_A5_6B_38_DF);
    for _ in 0..common::iterations(20_000, 16) {
        let input_len = generator.below(129);
        let mut input = Vec::with_capacity(input_len);
        for _ in 0..input_len {
            input.push(ALPHABET[generator.below(ALPHABET.len())]);
        }
        let mut reader = SliceReader::with_options(&input, FormatOptions::CSV, ParseOptions::new().limits(Limits::new(96, 32, 16)))?;
        let mut records = 0;
        while let Ok(outcome) = reader.next_line() {
            let Some(mut line) = outcome else {
                break;
            };
            if line.record().is_err() {
                break;
            }
            records += 1;
            assert!(records <= input.len() + 1);
        }

        let mut reader = SliceReader::with_options(&input, FormatOptions::CSV, ParseOptions::new().limits(Limits::new(96, 32, 16)))?;
        let mut record = ByteRecord::with_capacity(8, 64);
        let mut records = 0;
        while let Ok(outcome) = reader.next_line() {
            let Some(mut line) = outcome else {
                break;
            };
            if line.read_byte_record_into(&mut record).is_err() {
                break;
            }
            records += 1;
            assert!(records <= input.len() + 1);
        }
    }
    Ok(())
}

#[derive(Debug, Eq, PartialEq)]
enum ParseEvent {
    Row(Vec<Vec<u8>>, Vec<bool>),
    Error(ErrorKind, usize, u64, u64, usize),
    End,
}

fn slice_events(input: &[u8], format: FormatOptions, syntax: Syntax, limits: Limits, blank_records: BlankRecords) -> Vec<ParseEvent> {
    let mut reader = SliceReader::with_options(
        input,
        format.syntax(syntax).blank_records(blank_records),
        ParseOptions::new().headers(Headers::None).limits(limits),
    )
    .expect("generated format is valid");
    let mut events = Vec::new();
    loop {
        match reader.next_line() {
            Ok(Some(mut line)) => match line.record() {
                Ok(record) => events.push(ParseEvent::Row(
                    record.iter().map(<[u8]>::to_vec).collect(),
                    (0..record.len()).map(|index| record.is_null(index) == Some(true)).collect(),
                )),
                Err(error) => {
                    let location = error.location();
                    events.push(ParseEvent::Error(
                        error.kind(),
                        location.byte,
                        location.line,
                        location.record,
                        location.field,
                    ));
                    return events;
                }
            },
            Ok(None) => {
                events.push(ParseEvent::End);
                return events;
            }
            Err(error) => {
                let location = error.location();
                events.push(ParseEvent::Error(
                    error.kind(),
                    location.byte,
                    location.line,
                    location.record,
                    location.field,
                ));
                return events;
            }
        }
    }
}

fn streaming_events(
    input: &[u8],
    format: FormatOptions,
    syntax: Syntax,
    limits: Limits,
    blank_records: BlankRecords,
    buffer_capacity: usize,
) -> Vec<ParseEvent> {
    let mut reader = IoReader::with_options(
        Cursor::new(input),
        format.syntax(syntax).blank_records(blank_records),
        ParseOptions::new()
            .headers(Headers::None)
            .limits(limits)
            .buffer_capacity(buffer_capacity),
    )
    .expect("generated format is valid");
    let mut record = ByteRecord::new();
    let mut events = Vec::new();
    loop {
        match reader.next_line() {
            Ok(Some(mut line)) => match line.read_byte_record_into(&mut record) {
                Ok(()) => events.push(ParseEvent::Row(
                    record.iter().map(<[u8]>::to_vec).collect(),
                    (0..record.len()).map(|index| record.is_null(index) == Some(true)).collect(),
                )),
                Err(error) => {
                    let location = error.location();
                    events.push(ParseEvent::Error(
                        error.kind(),
                        location.byte,
                        location.line,
                        location.record,
                        location.field,
                    ));
                    return events;
                }
            },
            Ok(None) => {
                events.push(ParseEvent::End);
                return events;
            }
            Err(error) => {
                let location = error.location();
                events.push(ParseEvent::Error(
                    error.kind(),
                    location.byte,
                    location.line,
                    location.record,
                    location.field,
                ));
                return events;
            }
        }
    }
}

fn push_events(input: &[u8], format: FormatOptions, syntax: Syntax, limits: Limits, chunk_size: usize) -> Vec<ParseEvent> {
    push_format_events(input, format.syntax(syntax), limits, chunk_size)
}

fn push_format_events(input: &[u8], format: FormatOptions, limits: Limits, chunk_size: usize) -> Vec<ParseEvent> {
    fn failure(error: &coseva::Error) -> ParseEvent {
        let location = error.location();
        ParseEvent::Error(error.kind(), location.byte, location.line, location.record, location.field)
    }

    fn drain_items<B: AsRef<[u8]>>(
        items: &mut ReaderItems<'_, B>,
        record: &mut ByteRecord,
        events: &mut Vec<ParseEvent>,
        failure: fn(&coseva::Error) -> ParseEvent,
    ) -> bool {
        loop {
            match items.next_line() {
                Ok(Some(mut line)) => match line.read_byte_record_into(record) {
                    Ok(()) => events.push(ParseEvent::Row(
                        record.iter().map(<[u8]>::to_vec).collect(),
                        (0..record.len()).map(|index| record.is_null(index) == Some(true)).collect(),
                    )),
                    Err(error) => {
                        events.push(failure(&error));
                        return false;
                    }
                },
                Ok(None) => return true,
                Err(error) => {
                    events.push(failure(&error));
                    return false;
                }
            }
        }
    }

    let mut parser = ByteReader::with_options(format, ParseOptions::new().headers(Headers::None).limits(limits)).expect("valid options");
    let mut record = ByteRecord::new();
    let mut events = Vec::new();

    for chunk in input.chunks(chunk_size) {
        let mut items = match parser.push(chunk) {
            Ok(items) => items,
            Err(error) => {
                events.push(failure(&error));
                return events;
            }
        };
        if !drain_items(&mut items, &mut record, &mut events, failure) {
            return events;
        }
    }

    let mut items = match parser.finish() {
        Ok(items) => items,
        Err(error) => {
            events.push(failure(&error));
            return events;
        }
    };
    if drain_items(&mut items, &mut record, &mut events, failure) {
        events.push(ParseEvent::End);
    }
    events
}

fn chunk_events(input: &[u8], format: FormatOptions, syntax: Syntax, limits: Limits, chunk_size: usize) -> Vec<ParseEvent> {
    fn failure(error: &coseva::Error) -> ParseEvent {
        let location = error.location();
        ParseEvent::Error(error.kind(), location.byte, location.line, location.record, location.field)
    }

    fn drain_items<B: AsRef<[u8]>>(
        items: &mut ReaderItems<'_, B>,
        record: &mut ByteRecord,
        events: &mut Vec<ParseEvent>,
        failure: fn(&coseva::Error) -> ParseEvent,
    ) -> bool {
        loop {
            match items.next_line() {
                Ok(Some(mut line)) => match line.read_byte_record_into(record) {
                    Ok(()) => events.push(ParseEvent::Row(
                        record.iter().map(<[u8]>::to_vec).collect(),
                        (0..record.len()).map(|index| record.is_null(index) == Some(true)).collect(),
                    )),
                    Err(error) => {
                        events.push(failure(&error));
                        return false;
                    }
                },
                Ok(None) => return true,
                Err(error) => {
                    events.push(failure(&error));
                    return false;
                }
            }
        }
    }

    let mut parser =
        ByteReader::with_options(format.syntax(syntax), ParseOptions::new().headers(Headers::None).limits(limits)).expect("valid options");
    let mut record = ByteRecord::new();
    let mut events = Vec::new();

    for bytes in input.chunks(chunk_size) {
        let mut items = match parser.push(bytes) {
            Ok(items) => items,
            Err(error) => {
                events.push(failure(&error));
                return events;
            }
        };
        if !drain_items(&mut items, &mut record, &mut events, failure) {
            return events;
        }
    }

    let mut items = match parser.finish() {
        Ok(items) => items,
        Err(error) => {
            events.push(failure(&error));
            return events;
        }
    };
    if drain_items(&mut items, &mut record, &mut events, failure) {
        events.push(ParseEvent::End);
    }
    events
}

fn slice_preset_events(input: &[u8], format: FormatOptions) -> Vec<ParseEvent> {
    let mut reader = SliceReader::with_options(input, format, ParseOptions::new().headers(Headers::None)).expect("format is valid");
    let mut events = Vec::new();
    loop {
        match reader.next_line() {
            Ok(Some(mut line)) => match line.record() {
                Ok(record) => events.push(ParseEvent::Row(
                    record.iter().map(<[u8]>::to_vec).collect(),
                    (0..record.len()).map(|index| record.is_null(index) == Some(true)).collect(),
                )),
                Err(error) => {
                    let location = error.location();
                    events.push(ParseEvent::Error(
                        error.kind(),
                        location.byte,
                        location.line,
                        location.record,
                        location.field,
                    ));
                    return events;
                }
            },
            Ok(None) => {
                events.push(ParseEvent::End);
                return events;
            }
            Err(error) => {
                let location = error.location();
                events.push(ParseEvent::Error(
                    error.kind(),
                    location.byte,
                    location.line,
                    location.record,
                    location.field,
                ));
                return events;
            }
        }
    }
}

fn streaming_preset_events(input: &[u8], format: FormatOptions, buffer_capacity: usize) -> Vec<ParseEvent> {
    let mut reader = IoReader::with_options(
        Cursor::new(input),
        format,
        ParseOptions::new().headers(Headers::None).buffer_capacity(buffer_capacity),
    )
    .expect("format is valid");
    let mut record = ByteRecord::new();
    let mut events = Vec::new();
    loop {
        match reader.next_line() {
            Ok(Some(mut line)) => match line.read_byte_record_into(&mut record) {
                Ok(()) => events.push(ParseEvent::Row(
                    record.iter().map(<[u8]>::to_vec).collect(),
                    (0..record.len()).map(|index| record.is_null(index) == Some(true)).collect(),
                )),
                Err(error) => {
                    let location = error.location();
                    events.push(ParseEvent::Error(
                        error.kind(),
                        location.byte,
                        location.line,
                        location.record,
                        location.field,
                    ));
                    return events;
                }
            },
            Ok(None) => {
                events.push(ParseEvent::End);
                return events;
            }
            Err(error) => {
                let location = error.location();
                events.push(ParseEvent::Error(
                    error.kind(),
                    location.byte,
                    location.line,
                    location.record,
                    location.field,
                ));
                return events;
            }
        }
    }
}

// Replaying the fixed generator to each shard's start preserves the original
// 20,000-case corpus exactly while keeping each mutation-test process short.
fn generated_inputs_match_across_all_reader_modes_range(start: usize, end: usize) {
    const ALPHABET: &[u8] = b"ab,;\"'\r\n|\\#\0";
    let (start, end) = if cfg!(miri) {
        (start / 5_000 * 16, end / 5_000 * 16)
    } else {
        (start, end)
    };
    let formats = [
        FormatOptions::CSV,
        FormatOptions::CSV.comment(Some(b'#')),
        FormatOptions::CSV
            .delimiter(b';')
            .quote(b'\'')
            .record_ending(RecordEnding::Byte(b'|'))
            .escape(Escape::Backslash(b'\\'))
            .comment(Some(b'#')),
    ];
    let parse_modes = [Syntax::Strict, Syntax::Compatible(Recovery::PERMISSIVE)];
    let mut generator = Generator(0xA7_13_D8_4C_92_6E_05_B1);
    for case in 0..end {
        let input_len = generator.below(129);
        let mut input = Vec::with_capacity(input_len);
        for _ in 0..input_len {
            input.push(ALPHABET[generator.below(ALPHABET.len())]);
        }
        let format = formats[generator.below(formats.len())];
        let syntax = parse_modes[generator.below(parse_modes.len())];
        if case < start {
            continue;
        }
        for limits in [Limits::new(96, 32, 16), Limits::DEFAULT] {
            assert_reader_modes_agree(&input, format, syntax, limits, || {
                format!("{format:?} in {syntax:?} mode with {limits:?} in generated case {case}: {input:?}")
            });
        }
    }
}

/// Reads `input` through the slice, streaming, push, and chunk readers at
/// several buffer and chunk sizes, asserts they report the same events, and
/// returns them.
fn assert_reader_modes_agree(
    input: &[u8],
    format: FormatOptions,
    syntax: Syntax,
    limits: Limits,
    context: impl Fn() -> String,
) -> Vec<ParseEvent> {
    let expected = slice_events(input, format, syntax, limits, BlankRecords::Preserve);
    for buffer_capacity in [1, 2, 3, 7, 8, 64] {
        assert_eq!(
            streaming_events(input, format, syntax, limits, BlankRecords::Preserve, buffer_capacity,),
            expected,
            "streaming divergence with {buffer_capacity}-byte buffers for {}",
            context(),
        );
    }
    for chunk_size in [7, 8, 64] {
        assert_eq!(
            push_events(input, format, syntax, limits, chunk_size),
            expected,
            "push divergence with {chunk_size}-byte chunks for {}",
            context(),
        );
        assert_eq!(
            chunk_events(input, format, syntax, limits, chunk_size),
            expected,
            "chunk divergence with {chunk_size}-byte chunks for {}",
            context(),
        );
    }
    expected
}

/// A doubled quote that starts on the last byte the field limit admits moves
/// the quoted-field cursor past its scan window. Every reader reports the
/// field as too large rather than panicking.
#[test]
fn a_doubled_quote_across_the_field_limit_is_an_error_in_every_reader() {
    let input = b"\"\"\"\"\"\"\"x\"\n";
    let limits = Limits::new(1024, 4, 16);
    for syntax in [Syntax::Strict, Syntax::Compatible(Recovery::PERMISSIVE)] {
        let events = assert_reader_modes_agree(input, FormatOptions::CSV, syntax, limits, || format!("{syntax:?}"));
        assert!(
            matches!(events.as_slice(), [ParseEvent::Error(ErrorKind::FieldTooLarge { limit: 4 }, ..)]),
            "{syntax:?}: {events:?}",
        );
    }
    let mut parser = IoReader::with_options(
        Cursor::new(&input[..]),
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::None).limits(limits),
    )
    .expect("valid options");
    let error = parser
        .read_text_record_into(&mut TextRecord::new())
        .expect_err("the field is too large");
    assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 4 });
}

/// The rows `input` yields when a reader hands it over in two reads that
/// split it at `split`, collected through the owned record readers.
fn split_read_rows(input: &[u8], split: usize, format: FormatOptions) -> [Rows; 3] {
    let open = || {
        IoReader::with_options(
            Cursor::new(&input[..split]).chain(Cursor::new(&input[split..])),
            format,
            ParseOptions::new().headers(Headers::None),
        )
        .expect("valid options")
    };
    let mut bytes = Rows::new();
    let (mut parser, mut record) = (open(), ByteRecord::new());
    while parser.read_byte_record_into(&mut record).expect("valid") {
        bytes.push(record.iter().map(<[u8]>::to_vec).collect());
    }
    let mut text = Rows::new();
    let (mut parser, mut record) = (open(), TextRecord::new());
    while parser.read_text_record_into(&mut record).expect("valid") {
        text.push(record.iter().map(|field| field.as_bytes().to_vec()).collect());
    }
    let mut lines = Rows::new();
    let (mut parser, mut record) = (open(), ByteRecord::new());
    while let Some(mut line) = parser.next_line().expect("valid") {
        line.read_byte_record_into(&mut record).expect("valid");
        lines.push(record.iter().map(<[u8]>::to_vec).collect());
    }
    [bytes, text, lines]
}

/// A record terminator that is also a byte the parser skips as whitespace
/// cannot be recognized from the last byte of a window. A record that ends
/// on such a byte at a read boundary is not split in two.
#[test]
fn a_whitespace_terminator_at_a_read_boundary_does_not_split_the_record() {
    let cases: [(&[u8], FormatOptions); 2] = [
        (
            b"\"a\"\t,b\t",
            FormatOptions::CSV
                .record_ending(RecordEnding::Byte(b'\t'))
                .syntax(Syntax::Compatible(Recovery::PERMISSIVE)),
        ),
        (
            b"\"a\" ,b ",
            FormatOptions::CSV
                .record_ending(RecordEnding::Byte(b' '))
                .syntax(Syntax::Compatible(Recovery::PERMISSIVE)),
        ),
    ];
    for (input, format) in cases {
        let expected = parse_slice_rows(input, format);
        for split in 0..=input.len() {
            for (reader, rows) in ["bytes", "text", "lines"].into_iter().zip(split_read_rows(input, split, format)) {
                assert_eq!(
                    rows,
                    expected,
                    "{reader} reader on {:?} split at {split}",
                    String::from_utf8_lossy(input),
                );
            }
        }
    }
}

fn parse_slice_rows(input: &[u8], format: FormatOptions) -> Rows {
    let mut parser = SliceReader::with_options(input, format, ParseOptions::new().headers(Headers::None)).expect("valid options");
    let mut rows = Rows::new();
    while let Some(mut line) = parser.next_line().expect("valid") {
        let record = line.record().expect("valid");
        rows.push(record.iter().map(<[u8]>::to_vec).collect());
    }
    rows
}

/// A header discovered in a window carries its real record index, as it does
/// when it is discovered in a slice.
#[test]
fn a_rediscovered_header_keeps_its_record_index_in_every_reader() {
    let input = b"h1,h2\na,b\nc,d\n";
    let target = Location {
        byte: 0,
        line: 1,
        record: 5,
        field: 0,
    };
    let mut slice = SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new()).expect("valid options");
    slice.headers().expect("valid");
    slice.seek(target).expect("seek");
    let expected = slice.headers().expect("valid").expect("header").index();
    let mut io = IoReader::with_options(Cursor::new(&input[..]), FormatOptions::CSV, ParseOptions::new()).expect("valid options");
    io.headers().expect("valid");
    io.seek(target).expect("seek");
    assert_eq!(io.headers().expect("valid").expect("header").index(), expected);
}

#[test]
fn generated_inputs_match_across_all_reader_modes() {
    generated_inputs_match_across_all_reader_modes_range(0, 5_000);
}

#[test]
fn generated_inputs_match_across_all_reader_modes_cases_5000_to_9999() {
    generated_inputs_match_across_all_reader_modes_range(5_000, 10_000);
}

#[test]
fn generated_inputs_match_across_all_reader_modes_cases_10000_to_14999() {
    generated_inputs_match_across_all_reader_modes_range(10_000, 15_000);
}

#[test]
fn generated_inputs_match_across_all_reader_modes_cases_15000_to_19999() {
    generated_inputs_match_across_all_reader_modes_range(15_000, 20_000);
}

#[test]
fn generated_inputs_match_named_streaming_kernels() {
    const ALPHABET: &[u8] = b"ab,;\"\r\n\t|\\\0";
    const DIALECTS: [FormatOptions; 6] = [
        FormatOptions::TSV,
        FormatOptions::SEMICOLON,
        FormatOptions::PIPE,
        FormatOptions::BACKSLASH_CSV,
        FormatOptions::BACKSLASH_TSV,
        FormatOptions::RFC4180,
    ];
    let mut generator = Generator(0x5E_92_A7_31_C4_68_DB_0F);
    for case in 0..common::iterations(20_000, 16) {
        let input_len = generator.below(257);
        let mut input = Vec::with_capacity(input_len);
        for _ in 0..input_len {
            input.push(ALPHABET[generator.below(ALPHABET.len())]);
        }
        let format = DIALECTS[generator.below(DIALECTS.len())];
        let expected = slice_events(&input, format, Syntax::Strict, Limits::DEFAULT, BlankRecords::Preserve);
        for buffer_capacity in [2, 3, 7, 8, 64, 256] {
            assert_eq!(
                streaming_events(
                    &input,
                    format,
                    Syntax::Strict,
                    Limits::DEFAULT,
                    BlankRecords::Preserve,
                    buffer_capacity,
                ),
                expected,
                "named streaming divergence for {format:?} with {buffer_capacity}-byte buffers in generated case {case}: {input:?}",
            );
        }
    }
}

#[test]
fn generated_inputs_match_commented_streaming_kernel() {
    const ALPHABET: &[u8] = b"ab,#\"\r\n\0";
    let mut generator = Generator(0x73_A1_C9_5E_20_D4_8B_F6);
    for case in 0..common::iterations(20_000, 16) {
        let input_len = generator.below(257);
        let mut input = Vec::with_capacity(input_len);
        for _ in 0..input_len {
            input.push(ALPHABET[generator.below(ALPHABET.len())]);
        }
        let expected = slice_events(
            &input,
            FormatOptions::COMMENTED_CSV,
            Syntax::Strict,
            Limits::DEFAULT,
            BlankRecords::Skip,
        );
        for buffer_capacity in [2, 3, 7, 8, 64, 256] {
            assert_eq!(
                streaming_events(
                    &input,
                    FormatOptions::COMMENTED_CSV,
                    Syntax::Strict,
                    Limits::DEFAULT,
                    BlankRecords::Skip,
                    buffer_capacity,
                ),
                expected,
                "commented streaming divergence with {buffer_capacity}-byte buffers in generated case {case}: {input:?}",
            );
        }
    }
}

#[test]
fn generated_inputs_match_database_streaming_kernels() {
    const ALPHABET: &[u8] = b"ab,\"\r\n\t\\Nnrt0Z\0|@";
    // A separator only the general parser can find, so the two front ends are
    // compared over inputs where a partial separator straddles a refill.
    #[cfg(feature = "multibyte")]
    const PRESETS: [FormatOptions; 4] = [
        FormatOptions::POSTGRES_COPY_CSV,
        FormatOptions::MYSQL,
        FormatOptions::PYTHON_ESCAPED,
        FormatOptions::CSV.delimiter_sequence(b"||").record_ending_sequence(b"@@"),
    ];
    #[cfg(not(feature = "multibyte"))]
    const PRESETS: [FormatOptions; 3] = [
        FormatOptions::POSTGRES_COPY_CSV,
        FormatOptions::MYSQL,
        FormatOptions::PYTHON_ESCAPED,
    ];
    let mut generator = Generator(0x49_B7_D2_6C_A8_31_E5_0F);
    for case in 0..common::iterations(20_000, 16) {
        let input_len = generator.below(257);
        let mut input = Vec::with_capacity(input_len);
        for _ in 0..input_len {
            input.push(ALPHABET[generator.below(ALPHABET.len())]);
        }
        let format = PRESETS[generator.below(PRESETS.len())];
        let expected = slice_preset_events(&input, format);
        for buffer_capacity in [2, 3, 7, 8, 64, 256] {
            assert_eq!(
                streaming_preset_events(&input, format, buffer_capacity),
                expected,
                "database streaming divergence for {format:?} with {buffer_capacity}-byte buffers in generated case {case}: {input:?}",
            );
        }
    }
}

/// Parse with the general parser forced, so it can serve as the oracle its
/// own optimization is checked against.
#[cfg(feature = "test-util")]
fn general_preset_events(input: &[u8], format: FormatOptions, limits: Limits, target: Target) -> Vec<ParseEvent> {
    preset_events(
        input,
        format,
        ParseOptions::new().headers(Headers::None).limits(limits).force_general_parser(true),
        target,
    )
}

/// Parse the same bytes the way a caller would, through whichever fast path
/// the format and the record shape select.
#[cfg(feature = "test-util")]
fn kernel_preset_events(input: &[u8], format: FormatOptions, limits: Limits, target: Target) -> Vec<ParseEvent> {
    preset_events(input, format, ParseOptions::new().headers(Headers::None).limits(limits), target)
}

#[cfg(feature = "test-util")]
fn preset_events(input: &[u8], format: FormatOptions, options: ParseOptions, target: Target) -> Vec<ParseEvent> {
    let mut reader = SliceReader::with_options(input, format, options).expect("format is valid");
    let mut bytes = ByteRecord::with_capacity(8, 128);
    let mut text = TextRecord::with_capacity(8, 128);
    let mut events = Vec::new();
    loop {
        match reader.next_line() {
            Ok(Some(mut line)) => match read_fields(&mut line, target, &mut bytes, &mut text) {
                Ok((fields, nulls)) => events.push(ParseEvent::Row(fields, nulls)),
                Err(error) => {
                    events.push(error_event(&error));
                    return events;
                }
            },
            Ok(None) => {
                events.push(ParseEvent::End);
                return events;
            }
            Err(error) => {
                events.push(error_event(&error));
                return events;
            }
        }
    }
}

#[cfg(feature = "test-util")]
fn error_event(error: &Error) -> ParseEvent {
    let location = error.location();
    ParseEvent::Error(error.kind(), location.byte, location.line, location.record, location.field)
}

/// The vectorized kernel is only ever an optimization of the general parser,
/// so the general parser is the one oracle that can check it.
///
/// The generative tests around this one cross-check the *front ends* against
/// each other. They share the parser core, so a bug in the core is invisible
/// to them -- they agree, identically wrongly. `csv` is an outside reference
/// but cannot express strict CRLF, `MySQL` escapes or either NULL policy, which
/// is precisely the set of dialects the kernel was specialized for. Two real
/// bugs reached the tree through that gap: a wrong error `field` index on the
/// `CrLf` pass, and a missed commit point in the `MySQL` bail.
#[cfg(feature = "test-util")]
const ORACLE_PRESETS: [FormatOptions; 6] = [
    FormatOptions::CSV,
    FormatOptions::TSV,
    FormatOptions::MYSQL,
    FormatOptions::POSTGRES_COPY_CSV,
    FormatOptions::RFC4180,
    FormatOptions::PYTHON_ESCAPED,
];

#[cfg(feature = "test-util")]
#[test]
fn generated_inputs_match_the_general_parser() {
    const ALPHABET: &[u8] = b"ab,\"\r\n\t\\N \0;#";
    let mut generator = Generator(0x6D_3E_92_A1_04_C7_5B_88);
    for case in 0..common::iterations(40_000, 16) {
        let input_len = generator.below(257);
        let mut input = Vec::with_capacity(input_len);
        for _ in 0..input_len {
            input.push(ALPHABET[generator.below(ALPHABET.len())]);
        }
        let format = ORACLE_PRESETS[generator.below(ORACLE_PRESETS.len())];
        for target in TARGETS {
            assert_eq!(
                kernel_preset_events(&input, format, Limits::DEFAULT, target),
                general_preset_events(&input, format, Limits::DEFAULT, target),
                "kernel diverged from the general parser for {format:?} ({target:?}) in generated case {case}: {input:?}",
            );
        }
    }
}

/// The kernels check limits where they find separators, while the general
/// parser bounds every scan by the first limit it can cross. Under limits
/// small enough to bite on most records, the reported error, and whether a
/// record is accepted at all, must still be the general parser's.
#[cfg(feature = "test-util")]
#[test]
fn generated_inputs_under_tight_limits_match_the_general_parser() {
    const ALPHABET: &[u8] = b"abcdef,,\"\r\n\n\t\\N ;";
    // A field of exactly the limit followed by `\r\n`: the `\r` is part of
    // the record ending, not of the field. The last input puts a doubled
    // quote across the end of the field window while the decoded field still
    // fits the limit.
    for input in [&b"ab\r\n"[..], b"x,ab\r\nc\n", b"\"ab\"\r\n", b"abc\r\n", b"\"\"\"\"\"c\"\n"] {
        for format in ORACLE_PRESETS {
            for target in TARGETS {
                let limits = Limits::new(64, 2, 8);
                assert_eq!(
                    kernel_preset_events(input, format, limits, target),
                    general_preset_events(input, format, limits, target),
                    "kernel diverged from the general parser for {format:?} ({target:?}): {input:?}",
                );
            }
        }
    }
    let mut generator = Generator(0x1F_83_C4_5A_E2_97_0D_66);
    for case in 0..common::iterations(20_000, 16) {
        let input_len = generator.below(65);
        let mut input = Vec::with_capacity(input_len);
        for _ in 0..input_len {
            input.push(ALPHABET[generator.below(ALPHABET.len())]);
        }
        let format = ORACLE_PRESETS[generator.below(ORACLE_PRESETS.len())];
        let limits = Limits::new(generator.below(16) + 1, generator.below(8) + 1, generator.below(6) + 1);
        for target in TARGETS {
            assert_eq!(
                kernel_preset_events(&input, format, limits, target),
                general_preset_events(&input, format, limits, target),
                "kernel diverged from the general parser for {format:?} under {limits:?} ({target:?}) in generated case {case}: {input:?}",
            );
        }
    }
}

/// Text reads skip UTF-8 validation for records the kernels certify as ASCII,
/// so a certificate issued for bytes a kernel did not check would turn
/// invalid UTF-8 into an accepted record. The general parser validates every
/// field, so a wrong certificate shows here as a row where it reports an
/// error. The other generators are ASCII-only and cannot show it.
#[cfg(feature = "test-util")]
#[test]
fn generated_non_ascii_inputs_match_the_general_parser() {
    const FORMATS: [(FormatOptions, u8); 4] = [
        (FormatOptions::CSV, b','),
        (FormatOptions::TSV, b'\t'),
        (FormatOptions::SEMICOLON, b';'),
        (FormatOptions::PIPE, b'|'),
    ];
    let mut generator = Generator(0x5B_E1_07_C9_3D_A4_82_6F);
    for case in 0..common::iterations(10_000, 16) {
        let (format, delimiter) = FORMATS[generator.below(FORMATS.len())];
        let delimiter = [delimiter];
        let mut input = Vec::new();
        for _ in 0..generator.below(48) {
            let token: &[u8] = match generator.below(64) {
                0..=19 => b"abcdefgh",
                20..=29 => b"abcdefghijklmnop",
                30..=39 => &delimiter,
                40..=45 => b"\n",
                46..=48 => b"\r\n",
                49..=52 => b"\"",
                53..=59 => "\u{e9}".as_bytes(),
                60..=61 => "\u{20ac}".as_bytes(),
                62 => b"\xFF",
                _ => b"\xC3",
            };
            input.extend_from_slice(token);
        }
        for target in TARGETS {
            assert_eq!(
                kernel_preset_events(&input, format, Limits::DEFAULT, target),
                general_preset_events(&input, format, Limits::DEFAULT, target),
                "kernel diverged from the general parser for {format:?} ({target:?}) in generated case {case}: {input:?}",
            );
        }
    }
}

/// Every preset, with the delimiter its records are split on.
#[cfg(feature = "test-util")]
const BLOCK_EDGE_PRESETS: [(FormatOptions, u8); 14] = [
    (FormatOptions::CSV, b','),
    (FormatOptions::TSV, b'\t'),
    (FormatOptions::SEMICOLON, b';'),
    (FormatOptions::PIPE, b'|'),
    (FormatOptions::BACKSLASH_CSV, b','),
    (FormatOptions::BACKSLASH_TSV, b'\t'),
    (FormatOptions::COMMENTED_CSV, b','),
    (FormatOptions::TRIMMED_CSV, b','),
    (FormatOptions::PYTHON_CSV, b','),
    (FormatOptions::PYTHON_ESCAPED, b','),
    (FormatOptions::RFC4180, b','),
    (FormatOptions::EXCEL, b','),
    (FormatOptions::POSTGRES_COPY_CSV, b','),
    (FormatOptions::MYSQL, b'\t'),
];

/// A record of `lead` filler bytes, then `token`, then `tail` filler bytes and
/// an LF, followed by a 40-byte record so the block after the token is
/// complete. A quoted record opens its field at offset 0, so the token lands
/// inside it, and closes it before the LF. `token` starts at record-relative
/// offset `lead` either way.
#[cfg(feature = "test-util")]
fn block_edge_input(prefix: &[u8], lead: usize, token: &[u8], tail: usize, quoted: bool) -> Vec<u8> {
    const LETTERS: &[u8; 26] = b"abcdefghijklmnopqrstuvwxyz";
    let filler = |count: usize, from: usize| (from..from + count).map(|index| LETTERS[index % 26]);
    let mut input = prefix.to_vec();
    if quoted {
        input.push(b'"');
        input.extend(filler(lead - 1, 0));
    } else {
        input.extend(filler(lead, 0));
    }
    input.extend_from_slice(token);
    input.extend(filler(tail, lead));
    if quoted {
        input.push(b'"');
    }
    input.push(b'\n');
    input.extend(filler(40, 7));
    input.push(b'\n');
    input
}

/// The vectorized kernels read records in 32- and 64-byte blocks, so a
/// separator, quote, CR, or LF on either side of a block edge takes a path that
/// short generated records rarely reach. The packed kernel once kept a CR that
/// ended one 32-byte block when the LF opened the next. Every preset, every
/// record type, and the streaming and push front ends must still read such
/// records exactly as the general parser does.
#[cfg(feature = "test-util")]
fn assert_block_edges_match_the_general_parser(offsets: core::ops::RangeInclusive<usize>) {
    for (format, delimiter) in BLOCK_EDGE_PRESETS {
        let delimiter = [delimiter];
        let tokens: [&[u8]; 5] = [&delimiter, b"\"", b"\r\n", b"\n", b"\"\""];
        for lead in offsets.clone() {
            for token in tokens {
                for tail in 0..=70 {
                    // Miri samples tails but keeps every block edge, preset, token, and reader route.
                    if cfg!(miri) && tail != 0 && tail != 70 {
                        continue;
                    }
                    for quoted in [false, true] {
                        // A one-byte record first moves the block edge off the
                        // stream's buffer and chunk edges.
                        let prefix: &[u8] = if tail % 2 == 0 { b"" } else { b"x\n" };
                        let input = block_edge_input(prefix, lead, token, tail, quoted);
                        let context = || {
                            format!(
                                "{format:?} with {:?} at offset {lead}: {:?}",
                                token.escape_ascii().to_string(),
                                input.escape_ascii().to_string()
                            )
                        };
                        for target in TARGETS {
                            let expected = general_preset_events(&input, format, Limits::DEFAULT, target);
                            assert_eq!(
                                kernel_preset_events(&input, format, Limits::DEFAULT, target),
                                expected,
                                "{target:?} diverged from the general parser for {}",
                                context()
                            );
                            if !matches!(target, Target::ByteRecord) {
                                continue;
                            }
                            for size in [32, 64] {
                                assert_eq!(
                                    streaming_preset_events(&input, format, size),
                                    expected,
                                    "streaming with {size}-byte buffers diverged for {}",
                                    context()
                                );
                                assert_eq!(
                                    push_format_events(&input, format, Limits::DEFAULT, size),
                                    expected,
                                    "push with {size}-byte chunks diverged for {}",
                                    context()
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(feature = "test-util")]
#[test]
fn structural_bytes_at_32_byte_block_edges_match_the_general_parser() {
    assert_block_edges_match_the_general_parser(30..=34);
}

#[cfg(feature = "test-util")]
#[test]
fn structural_bytes_at_64_byte_block_edges_match_the_general_parser() {
    assert_block_edges_match_the_general_parser(62..=66);
}

/// After a record with an interior quote, the next few are predicted to have
/// one too, and a text record so predicted may be read whole by a structural
/// kernel. That kernel must split on the format's own delimiter and still
/// apply the configured limits, field count and NULL policy.
#[cfg(feature = "test-util")]
#[test]
fn predicted_interior_quoted_text_records_match_the_general_parser() {
    let formats = [
        (FormatOptions::CSV, ','),
        (FormatOptions::TSV, '\t'),
        (FormatOptions::SEMICOLON, ';'),
        (FormatOptions::PIPE, '|'),
        (FormatOptions::BACKSLASH_CSV, ','),
        (FormatOptions::CSV.nulls(Nulls::PostgresCsv), ','),
    ];
    let variants = [
        ParseOptions::new(),
        ParseOptions::new().field_count(FieldCount::MatchFirst),
        ParseOptions::new().limits(Limits::new(Limits::DEFAULT.max_record_bytes, 24, Limits::DEFAULT.max_fields)),
        ParseOptions::new().limits(Limits::new(36, Limits::DEFAULT.max_field_bytes, Limits::DEFAULT.max_fields)),
        ParseOptions::new().limits(Limits::new(Limits::DEFAULT.max_record_bytes, Limits::DEFAULT.max_field_bytes, 5)),
    ];
    for (format, delimiter) in formats {
        let others: String = [',', '\t', ';', '|'].into_iter().filter(|&other| other != delimiter).collect();
        let input: String = (0..12)
            .flat_map(|row| {
                let plain = if row == 7 {
                    format!(
                        "x{row}{delimiter}{}{delimiter}{delimiter}w{delimiter}v{delimiter}u\n",
                        "y".repeat(30)
                    )
                } else {
                    format!("x{row}{delimiter}y{others}\\z{delimiter}{delimiter}w\n")
                };
                [format!("a{row}{delimiter}\"q\"{delimiter}c{others}g{delimiter}h\n"), plain]
            })
            .collect();
        for options in &variants {
            assert_matches_general_parser(input.as_bytes(), format, options, 64, "alternating rows");
        }
    }
}

/// Every record boundary a stream reports must be seekable back to, and
/// reading on from there must reproduce exactly the tail that followed it the
/// first time. Rewinding must likewise reproduce the whole stream.
#[test]
fn generated_inputs_replay_from_every_seeked_boundary() {
    const ALPHABET: &[u8] = b"ab,,\r\n\"ab\r\n";
    let mut generator = Generator(0x3C_71_E4_08_5A_9D_26_B3);
    for case in 0..common::iterations(2_000, 16) {
        let input_len = generator.below(129);
        let mut input = Vec::with_capacity(input_len);
        for _ in 0..input_len {
            input.push(ALPHABET[generator.below(ALPHABET.len())]);
        }
        for buffer_capacity in [1, 3, 8, 64] {
            let full = streaming_events(
                &input,
                FormatOptions::CSV,
                Syntax::Strict,
                Limits::DEFAULT,
                BlankRecords::Preserve,
                buffer_capacity,
            );
            let boundaries = record_boundaries(&input, buffer_capacity);

            for (skipped, boundary) in boundaries.iter().enumerate() {
                let replayed = seeked_events(&input, buffer_capacity, Some(*boundary));
                assert_eq!(
                    replayed,
                    full[skipped..],
                    "seek to {boundary:?} with {buffer_capacity}-byte buffers diverged in generated case {case}: {input:?}",
                );
            }

            let rewound = seeked_events(&input, buffer_capacity, None);
            assert_eq!(
                rewound, full,
                "rewind with {buffer_capacity}-byte buffers diverged in generated case {case}: {input:?}",
            );
        }
    }
}

/// The location reported immediately before each successfully read record.
fn record_boundaries(input: &[u8], buffer_capacity: usize) -> Vec<Location> {
    let mut reader = seekable_reader(input, buffer_capacity);
    let mut record = ByteRecord::new();
    let mut boundaries = Vec::new();
    loop {
        let location = reader.location();
        let Ok(Some(mut line)) = reader.next_line() else {
            return boundaries;
        };
        if line.read_byte_record_into(&mut record).is_err() {
            return boundaries;
        }
        boundaries.push(location);
    }
}

/// Read a stream to its end after either seeking to `target` or rewinding.
fn seeked_events(input: &[u8], buffer_capacity: usize, target: Option<Location>) -> Vec<ParseEvent> {
    let mut reader = seekable_reader(input, buffer_capacity);
    // Consume a record first, so the seek has to undo real progress.
    let mut record = ByteRecord::new();
    if let Ok(Some(mut line)) = reader.next_line() {
        let _ = line.read_byte_record_into(&mut record);
    }
    match target {
        Some(location) => reader.seek(location).expect("boundary is seekable"),
        None => reader.rewind().expect("cursor input rewinds"),
    }
    drain(&mut reader)
}

fn seekable_reader(input: &[u8], buffer_capacity: usize) -> IoReader<Cursor<Vec<u8>>> {
    IoReader::with_options(
        Cursor::new(input.to_vec()),
        FormatOptions::CSV,
        ParseOptions::new()
            .headers(Headers::None)
            .limits(Limits::DEFAULT)
            .buffer_capacity(buffer_capacity),
    )
    .expect("generated format is valid")
}

fn drain(reader: &mut IoReader<Cursor<Vec<u8>>>) -> Vec<ParseEvent> {
    let mut record = ByteRecord::new();
    let mut events = Vec::new();
    loop {
        let outcome = match reader.next_line() {
            Ok(Some(mut line)) => line.read_byte_record_into(&mut record).map(|()| true),
            Ok(None) => Ok(false),
            Err(error) => Err(error),
        };
        match outcome {
            Ok(true) => events.push(ParseEvent::Row(
                record.iter().map(<[u8]>::to_vec).collect(),
                (0..record.len()).map(|index| record.is_null(index) == Some(true)).collect(),
            )),
            Ok(false) => {
                events.push(ParseEvent::End);
                return events;
            }
            Err(error) => {
                let location = error.location();
                events.push(ParseEvent::Error(
                    error.kind(),
                    location.byte,
                    location.line,
                    location.record,
                    location.field,
                ));
                return events;
            }
        }
    }
}

/// Every record boundary a slice reports must be seekable back to, and reading
/// on from there must reproduce exactly the tail that followed it the first
/// time, including the absolute byte, line, and record numbers.
#[test]
fn generated_slice_seeks_replay_from_every_boundary() {
    const ALPHABET: &[u8] = b"ab,,\r\n\"ab\r\n";
    let mut generator = Generator(0x5E_1B_A7_43_9C_02_D8_6F);
    for case in 0..common::iterations(2_000, 16) {
        let input_len = generator.below(129);
        let mut input = Vec::with_capacity(input_len);
        for _ in 0..input_len {
            input.push(ALPHABET[generator.below(ALPHABET.len())]);
        }
        let full = slice_events(&input, FormatOptions::CSV, Syntax::Strict, Limits::DEFAULT, BlankRecords::Preserve);

        for (skipped, boundary) in slice_boundaries(&input).iter().enumerate() {
            let replayed = slice_seeked_events(&input, *boundary);
            assert_eq!(
                replayed,
                full[skipped..],
                "seek to {boundary:?} diverged in generated case {case}: {input:?}",
            );
        }
    }
}

/// The location reported immediately before each successfully read record.
fn slice_boundaries(input: &[u8]) -> Vec<Location> {
    let mut reader = seekable_slice(input);
    let mut record = ByteRecord::new();
    let mut boundaries = Vec::new();
    loop {
        let location = reader.location();
        let Ok(Some(mut line)) = reader.next_line() else {
            return boundaries;
        };
        if line.read_byte_record_into(&mut record).is_err() {
            return boundaries;
        }
        boundaries.push(location);
    }
}

/// Read a slice to its end after seeking back to `target`.
fn slice_seeked_events(input: &[u8], target: Location) -> Vec<ParseEvent> {
    let mut reader = seekable_slice(input);
    // Consume a record first, so the seek has to undo real progress.
    let mut record = ByteRecord::new();
    if let Ok(Some(mut line)) = reader.next_line() {
        let _ = line.read_byte_record_into(&mut record);
    }
    reader.seek(target).expect("boundary is seekable");
    drain_slice(&mut reader)
}

fn seekable_slice(input: &[u8]) -> SliceReader<'_> {
    SliceReader::with_options(
        input,
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::None).limits(Limits::DEFAULT),
    )
    .expect("generated format is valid")
}

fn drain_slice(reader: &mut SliceReader<'_>) -> Vec<ParseEvent> {
    let mut events = Vec::new();
    loop {
        match reader.next_line() {
            Ok(Some(mut line)) => match line.record() {
                Ok(record) => events.push(ParseEvent::Row(
                    record.iter().map(<[u8]>::to_vec).collect(),
                    (0..record.len()).map(|index| record.is_null(index) == Some(true)).collect(),
                )),
                Err(error) => {
                    let location = error.location();
                    events.push(ParseEvent::Error(
                        error.kind(),
                        location.byte,
                        location.line,
                        location.record,
                        location.field,
                    ));
                    return events;
                }
            },
            Ok(None) => {
                events.push(ParseEvent::End);
                return events;
            }
            Err(error) => {
                let location = error.location();
                events.push(ParseEvent::Error(
                    error.kind(),
                    location.byte,
                    location.line,
                    location.record,
                    location.field,
                ));
                return events;
            }
        }
    }
}

/// `Record::byte_range` is documented as an offset into the whole source, so
/// every parser has to report the same range for the same record no matter how
/// the bytes were delivered. The windowed parsers rebase their spans as the
/// window slides, which is exactly where the three could drift apart.
#[test]
fn all_parsers_agree_on_record_byte_ranges() {
    for input in [
        &b"a,b\n1,2\n3,4\n"[..],
        &b"a,b\n1,2\n3,4"[..],
        &b"a,b\r\n1,2\r\n3,4\r\n"[..],
        &b"a,b\n\"x,y\",z\n5,6\n"[..],
        &b"a,b\n\"multi\nline\",z\n5,6\n"[..],
    ] {
        let mut slice = SliceReader::<Csv>::new(input, ParseOptions::new()).expect("parser");
        let mut expected = Vec::new();
        while let Some(mut line) = slice.next_line().expect("slice advances") {
            expected.push(line.record().expect("slice record").byte_range());
        }

        for capacity in [1usize, 3, 8, 64, 4096] {
            let mut parser = IoReader::with_options(
                Cursor::new(input.to_vec()),
                FormatOptions::CSV,
                ParseOptions::new().buffer_capacity(capacity),
            )
            .expect("valid options");
            let mut actual = Vec::new();
            while let Some(mut line) = parser.next_line().expect("streaming advances") {
                actual.push(line.record().expect("streaming record").byte_range());
            }
            assert_eq!(
                expected, actual,
                "streaming with capacity {capacity} disagrees with the slice parser on {input:?}",
            );
        }

        for chunk in [1usize, 3, 64] {
            let mut parser = ByteReader::<Csv>::new(ParseOptions::new()).expect("parser");
            let mut actual = Vec::new();
            for bytes in input.chunks(chunk) {
                let mut items = parser.push(bytes).expect("push");
                while let Some(mut line) = items.next_line().expect("push advances") {
                    actual.push(line.record().expect("push record").byte_range());
                }
            }
            let mut items = parser.finish().expect("finish");
            while let Some(mut line) = items.next_line().expect("push finish advances") {
                actual.push(line.record().expect("push record").byte_range());
            }
            assert_eq!(
                expected, actual,
                "push with chunk {chunk} disagrees with the slice parser on {input:?}",
            );
        }
    }
}
