// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! General-parser oracle differential tests comparing vectorized kernels
//! against the general parser without exposing `force_general_parser` in the
//! public crate API.

use core::fmt::Display;
use core::ops::ControlFlow;
use std::io::Cursor;
use std::sync::OnceLock;

use crate::config::{FieldCount, FormatOptions, Headers, Limits, Nulls, ParseOptions};
use crate::encoding::{ByteRecordRef, DecodeRecord};
use crate::stream::adapters::{IoReader, SliceReader};
use crate::stream::{ByteReader, ReaderItems};
use crate::{ByteRecord, Error, ErrorKind, Line, Location, TextRecord};

const fn iterations(native: usize, interpreted: usize) -> usize {
    if cfg!(miri) { interpreted } else { native }
}

#[derive(Clone, Copy)]
struct Generator(u64);

impl Generator {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    fn below(&mut self, limit: usize) -> usize {
        let bytes = self.next().to_le_bytes();
        usize::from(u16::from_le_bytes([bytes[6], bytes[7]])) % limit
    }

    fn pick(&mut self, limit: usize) -> usize {
        self.below(limit)
    }
}

#[derive(Clone, Copy, Debug)]
enum Target {
    Record,
    ByteRecord,
    TextRecord,
}

const TARGETS: [Target; 3] = [Target::Record, Target::ByteRecord, Target::TextRecord];

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Row(Vec<Vec<u8>>, Vec<bool>),
    Failed,
}

#[derive(Debug, PartialEq, Eq)]
enum ParseEvent {
    Row(Vec<Vec<u8>>, Vec<bool>),
    Error(ErrorKind, usize, u64, u64, usize),
    End,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct RecordSnapshot {
    fields: Vec<Vec<u8>>,
    nulls: Vec<bool>,
    null_aware: bool,
}

impl From<&ByteRecord> for RecordSnapshot {
    fn from(record: &ByteRecord) -> Self {
        Self {
            fields: record.iter().map(<[u8]>::to_vec).collect(),
            nulls: (0..record.len()).map(|index| record.is_null(index) == Some(true)).collect(),
            null_aware: ByteRecordRef::new(record).is_null_aware(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum FrontEnd {
    Slice,
    Io(usize),
    Push(usize),
}

#[derive(Clone, Copy, Debug)]
enum ReadPath {
    Borrowed,
    Bytes,
    Text,
}

fn error_event(error: &Error) -> ParseEvent {
    let location = error.location();
    ParseEvent::Error(error.kind(), location.byte, location.line, location.record, location.field)
}

fn read_fields(
    line: &mut Line<'_>,
    target: Target,
    bytes: &mut ByteRecord,
    text: &mut TextRecord,
) -> Result<(Vec<Vec<u8>>, Vec<bool>), Error> {
    match target {
        Target::Record => line.record().map(|record| {
            (
                record.iter().map(<[u8]>::to_vec).collect(),
                (0..record.len()).map(|index| record.is_null(index) == Some(true)).collect(),
            )
        }),
        Target::ByteRecord => line.read_byte_record_into(bytes).map(|()| {
            (
                bytes.iter().map(<[u8]>::to_vec).collect(),
                (0..bytes.len()).map(|index| bytes.is_null(index) == Some(true)).collect(),
            )
        }),
        Target::TextRecord => line.read_text_record_into(text).map(|()| {
            (
                text.iter().map(|field| field.as_bytes().to_vec()).collect(),
                (0..text.len()).map(|index| text.is_null(index) == Some(true)).collect(),
            )
        }),
    }
}

fn line_outcome(line: &mut Line<'_>, target: Target, bytes: &mut ByteRecord, text: &mut TextRecord) -> Outcome {
    read_fields(line, target, bytes, text).map_or(Outcome::Failed, |(fields, nulls)| Outcome::Row(fields, nulls))
}

fn read_snapshot(line: &mut Line<'_>, path: ReadPath, bytes: &mut ByteRecord, text: &mut TextRecord) -> Result<RecordSnapshot, Error> {
    match path {
        ReadPath::Borrowed => {
            let record = line.record()?;
            Ok(RecordSnapshot {
                fields: record.iter().map(<[u8]>::to_vec).collect(),
                nulls: (0..record.len()).map(|index| record.is_null(index) == Some(true)).collect(),
                null_aware: record.is_null_aware(),
            })
        }
        ReadPath::Bytes => {
            line.read_byte_record_into(bytes)?;
            Ok(RecordSnapshot::from(&*bytes))
        }
        ReadPath::Text => {
            line.read_text_record_into(text)?;
            Ok(RecordSnapshot {
                fields: text.iter().map(|field| field.as_bytes().to_vec()).collect(),
                nulls: (0..text.len()).map(|index| text.is_null(index) == Some(true)).collect(),
                null_aware: text.null_aware(),
            })
        }
    }
}

fn parse_snapshots(
    input: &[u8],
    format: FormatOptions,
    options: ParseOptions,
    frontend: FrontEnd,
    path: ReadPath,
) -> Result<Vec<RecordSnapshot>, (ErrorKind, Location)> {
    let mut bytes = ByteRecord::new();
    let mut text = TextRecord::new();
    let mut rows = Vec::new();
    let map_err = |error: Error| (error.kind(), error.location());

    match frontend {
        FrontEnd::Slice => {
            let mut reader = SliceReader::with_options(input, format, options).map_err(map_err)?;
            while let Some(mut line) = reader.next_line().map_err(map_err)? {
                rows.push(read_snapshot(&mut line, path, &mut bytes, &mut text).map_err(map_err)?);
            }
        }
        FrontEnd::Io(capacity) => {
            let mut reader = IoReader::with_options(Cursor::new(input), format, options.buffer_capacity(capacity)).map_err(map_err)?;
            while let Some(mut line) = reader.next_line().map_err(map_err)? {
                rows.push(read_snapshot(&mut line, path, &mut bytes, &mut text).map_err(map_err)?);
            }
        }
        FrontEnd::Push(chunk_size) => {
            let mut reader = ByteReader::with_options(format, options).map_err(map_err)?;
            for chunk in input.chunks(chunk_size.max(1)) {
                let mut items = reader.push(chunk).map_err(map_err)?;
                while let Some(mut line) = items.next_line().map_err(map_err)? {
                    rows.push(read_snapshot(&mut line, path, &mut bytes, &mut text).map_err(map_err)?);
                }
            }
            let mut tail = reader.finish().map_err(map_err)?;
            while let Some(mut line) = tail.next_line().map_err(map_err)? {
                rows.push(read_snapshot(&mut line, path, &mut bytes, &mut text).map_err(map_err)?);
            }
        }
    }
    Ok(rows)
}

fn option_outcomes(
    input: &[u8],
    format: FormatOptions,
    options: ParseOptions,
    target: Target,
    buffer_capacity: Option<usize>,
) -> Vec<Outcome> {
    let options = options.headers(Headers::None);
    let mut bytes = ByteRecord::new();
    let mut text = TextRecord::new();
    let mut outcomes = Vec::new();
    if let Some(capacity) = buffer_capacity {
        let mut reader = IoReader::with_options(Cursor::new(input), format, options.buffer_capacity(capacity)).expect("format is valid");
        while let Ok(Some(mut line)) = reader.next_line() {
            let outcome = line_outcome(&mut line, target, &mut bytes, &mut text);
            if outcome == Outcome::Failed {
                break;
            }
            outcomes.push(outcome);
        }
    } else {
        let mut reader = SliceReader::with_options(input, format, options).expect("format is valid");
        while let Ok(Some(mut line)) = reader.next_line() {
            let outcome = line_outcome(&mut line, target, &mut bytes, &mut text);
            if outcome == Outcome::Failed {
                break;
            }
            outcomes.push(outcome);
        }
    }
    outcomes
}

fn assert_frontend_matches_general_parser(
    input: &[u8],
    format: FormatOptions,
    options: &ParseOptions,
    frontend: FrontEnd,
    path: ReadPath,
    context: impl Display,
) {
    assert_eq!(
        parse_snapshots(input, format, options.clone(), frontend, path),
        parse_snapshots(input, format, options.clone().force_general_parser(true), frontend, path),
        "general parser {frontend:?}/{path:?}: {context}/{input:?}/{format:?}",
    );
}

fn assert_target_matches_general_parser(
    input: &[u8],
    format: FormatOptions,
    options: &ParseOptions,
    target: Target,
    buffer_capacity: Option<usize>,
    context: impl Display,
) {
    assert_eq!(
        option_outcomes(input, format, options.clone(), target, buffer_capacity),
        option_outcomes(input, format, options.clone().force_general_parser(true), target, buffer_capacity),
        "{target:?} diverged for {format:?} with {options:?} (capacity: {buffer_capacity:?}) in {context}: {input:?}",
    );
}

fn assert_matches_general_parser(
    input: &[u8],
    format: FormatOptions,
    options: &ParseOptions,
    buffer_capacity: usize,
    context: impl Display,
) {
    for frontend in [
        FrontEnd::Slice,
        FrontEnd::Io(1),
        FrontEnd::Io(buffer_capacity),
        FrontEnd::Push(1),
        FrontEnd::Push(buffer_capacity),
    ] {
        for path in [ReadPath::Borrowed, ReadPath::Bytes, ReadPath::Text] {
            assert_frontend_matches_general_parser(input, format, options, frontend, path, &context);
        }
    }
    for target in TARGETS {
        for capacity in [None, Some(buffer_capacity)] {
            assert_target_matches_general_parser(input, format, options, target, capacity, &context);
        }
    }
}

fn general_preset_events(input: &[u8], format: FormatOptions, limits: Limits, target: Target) -> Vec<ParseEvent> {
    preset_events(
        input,
        format,
        ParseOptions::new().headers(Headers::None).limits(limits).force_general_parser(true),
        target,
    )
}

fn kernel_preset_events(input: &[u8], format: FormatOptions, limits: Limits, target: Target) -> Vec<ParseEvent> {
    preset_events(input, format, ParseOptions::new().headers(Headers::None).limits(limits), target)
}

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

fn push_format_events(input: &[u8], format: FormatOptions, limits: Limits, chunk_size: usize) -> Vec<ParseEvent> {
    fn drain_items<B: AsRef<[u8]>>(
        items: &mut ReaderItems<'_, B>,
        record: &mut ByteRecord,
        events: &mut Vec<ParseEvent>,
    ) -> ControlFlow<()> {
        loop {
            match items.next_line() {
                Ok(Some(mut line)) => match line.read_byte_record_into(record) {
                    Ok(()) => events.push(ParseEvent::Row(
                        record.iter().map(<[u8]>::to_vec).collect(),
                        (0..record.len()).map(|index| record.is_null(index) == Some(true)).collect(),
                    )),
                    Err(error) => {
                        events.push(error_event(&error));
                        return ControlFlow::Break(());
                    }
                },
                Ok(None) => return ControlFlow::Continue(()),
                Err(error) => {
                    events.push(error_event(&error));
                    return ControlFlow::Break(());
                }
            }
        }
    }

    let mut reader = ByteReader::with_options(format, ParseOptions::new().headers(Headers::None).limits(limits)).expect("format is valid");
    let mut record = ByteRecord::new();
    let mut events = Vec::new();
    for chunk in input.chunks(chunk_size.max(1)) {
        match reader.push(chunk) {
            Ok(mut items) => {
                if drain_items(&mut items, &mut record, &mut events).is_break() {
                    return events;
                }
            }
            Err(error) => {
                events.push(error_event(&error));
                return events;
            }
        }
    }
    match reader.finish() {
        Ok(mut tail) => {
            if drain_items(&mut tail, &mut record, &mut events).is_break() {
                return events;
            }
        }
        Err(error) => {
            events.push(error_event(&error));
            return events;
        }
    }
    events.push(ParseEvent::End);
    events
}

const ORACLE_PRESETS: [FormatOptions; 6] = [
    FormatOptions::CSV,
    FormatOptions::TSV,
    FormatOptions::MYSQL,
    FormatOptions::POSTGRES_COPY_CSV,
    FormatOptions::RFC4180,
    FormatOptions::PYTHON_ESCAPED,
];

#[test]
fn generated_inputs_match_the_general_parser() {
    const ALPHABET: &[u8] = b"ab,\"\r\n\t\\N \0;#";
    let mut generator = Generator(0x6D_3E_92_A1_04_C7_5B_88);
    for case in 0..iterations(40_000, 16) {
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

#[test]
fn generated_inputs_under_tight_limits_match_the_general_parser() {
    const ALPHABET: &[u8] = b"abcdef,,\"\r\n\n\t\\N ;";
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
    for case in 0..iterations(20_000, 16) {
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

#[test]
fn generated_non_ascii_inputs_match_the_general_parser() {
    const FORMATS: [(FormatOptions, u8); 4] = [
        (FormatOptions::CSV, b','),
        (FormatOptions::TSV, b'\t'),
        (FormatOptions::SEMICOLON, b';'),
        (FormatOptions::PIPE, b'|'),
    ];
    let mut generator = Generator(0x5B_E1_07_C9_3D_A4_82_6F);
    for case in 0..iterations(10_000, 16) {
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

fn assert_block_edges_match_the_general_parser(offsets: core::ops::RangeInclusive<usize>) {
    for (format, delimiter) in BLOCK_EDGE_PRESETS {
        let delimiter = [delimiter];
        let tokens: [&[u8]; 5] = [&delimiter, b"\"", b"\r\n", b"\n", b"\"\""];
        for lead in offsets.clone() {
            for token in tokens {
                for tail in 0..=70 {
                    if cfg!(miri) && tail != 0 && tail != 70 {
                        continue;
                    }
                    for quoted in [false, true] {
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

#[test]
fn structural_bytes_at_32_byte_block_edges_match_the_general_parser() {
    assert_block_edges_match_the_general_parser(30..=34);
}

#[test]
fn structural_bytes_at_64_byte_block_edges_match_the_general_parser() {
    assert_block_edges_match_the_general_parser(62..=66);
}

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
    let count = iterations(3_000, 4);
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

fn assert_snapshot_corpus(frontend: fn(usize) -> FrontEnd, path: ReadPath) {
    for (index, case) in quoted_cases().iter().enumerate() {
        assert_frontend_matches_general_parser(
            &case.input,
            case.format,
            &case.options,
            frontend(case.capacity),
            path,
            format_args!("case {index}"),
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
            format_args!("case {index}"),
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

snapshot_tests!(quoted_slice, |_| FrontEnd::Slice);
snapshot_tests!(quoted_io_bytewise, |_| FrontEnd::Io(1));
snapshot_tests!(quoted_io_buffered, FrontEnd::Io);
snapshot_tests!(quoted_push_bytewise, |_| FrontEnd::Push(1));
snapshot_tests!(quoted_push_buffered, FrontEnd::Push);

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

target_tests!(quoted_cursor_slice, |_| None);
target_tests!(quoted_cursor_io, Some);
