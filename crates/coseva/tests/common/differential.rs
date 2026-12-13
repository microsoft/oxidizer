// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(feature = "test-util")]
use std::io::Cursor;

#[cfg(feature = "test-util")]
use coseva::config::{FormatOptions, Headers, ParseOptions};
#[cfg(feature = "test-util")]
use coseva::stream::adapters::{IoReader, SliceReader};
#[cfg(feature = "test-util")]
use coseva::{ByteRecord, Error, Line, TextRecord};

#[cfg(feature = "test-util")]
use super::{FrontEnd, ReadPath, parse_snapshots};

#[derive(Clone, Copy)]
pub(crate) struct Generator(pub(crate) u64);

impl Generator {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    /// The low bits of a power-of-two LCG repeat with a short period, so
    /// draw from the top 16 bits, which have the full period.
    pub(crate) fn below(&mut self, limit: usize) -> usize {
        let bytes = self.next().to_le_bytes();
        usize::from(u16::from_le_bytes([bytes[6], bytes[7]])) % limit
    }

    /// Like `below`, but from the high bits, whose period is long enough for
    /// structured inputs that draw several small choices in a row.
    #[cfg(feature = "test-util")]
    pub(crate) fn pick(&mut self, limit: usize) -> usize {
        let bytes = self.next().to_be_bytes();
        usize::from(u16::from_be_bytes([bytes[0], bytes[1]])) % limit
    }
}

/// The record type a differential read fills.
#[cfg(feature = "test-util")]
#[derive(Clone, Copy, Debug)]
pub(crate) enum Target {
    Record,
    ByteRecord,
    TextRecord,
}

#[cfg(feature = "test-util")]
pub(crate) const TARGETS: [Target; 3] = [Target::Record, Target::ByteRecord, Target::TextRecord];

/// One record as a reader returned it: its fields and NULL flags, or a
/// failure.
#[cfg(feature = "test-util")]
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Row(Vec<Vec<u8>>, Vec<bool>),
    Failed,
}

/// Read one record into `target` and copy out its fields and NULL flags.
#[cfg(feature = "test-util")]
pub(crate) fn read_fields(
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

#[cfg(feature = "test-util")]
fn line_outcome(line: &mut Line<'_>, target: Target, bytes: &mut ByteRecord, text: &mut TextRecord) -> Outcome {
    read_fields(line, target, bytes, text).map_or(Outcome::Failed, |(fields, nulls)| Outcome::Row(fields, nulls))
}

/// Read every record of `input` into `target`, from a slice, or from a stream
/// when given a buffer capacity. Reading stops at the first failure.
#[cfg(feature = "test-util")]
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

#[cfg(feature = "test-util")]
pub(crate) fn assert_frontend_matches_general_parser(
    input: &[u8],
    format: FormatOptions,
    options: &ParseOptions,
    frontend: FrontEnd,
    path: ReadPath,
    context: &str,
) {
    assert_eq!(
        parse_snapshots(input, format, options.clone(), frontend, path, None),
        parse_snapshots(input, format, options.clone().force_general_parser(true), frontend, path, None),
        "general parser {frontend:?}/{path:?}: {context}/{input:?}/{format:?}",
    );
}

#[cfg(feature = "test-util")]
pub(crate) fn assert_target_matches_general_parser(
    input: &[u8],
    format: FormatOptions,
    options: &ParseOptions,
    target: Target,
    buffer_capacity: Option<usize>,
    context: &str,
) {
    assert_eq!(
        option_outcomes(input, format, options.clone(), target, buffer_capacity),
        option_outcomes(input, format, options.clone().force_general_parser(true), target, buffer_capacity,),
        "{target:?} diverged for {format:?} with {options:?} (capacity: {buffer_capacity:?}) in {context}: {input:?}",
    );
}

/// Check every record type, from a slice and from a stream, against the
/// general parser.
#[cfg(feature = "test-util")]
pub(crate) fn assert_matches_general_parser(
    input: &[u8],
    format: FormatOptions,
    options: &ParseOptions,
    buffer_capacity: usize,
    context: &str,
) {
    for frontend in [
        FrontEnd::Slice,
        FrontEnd::Io(1),
        FrontEnd::Io(buffer_capacity),
        FrontEnd::Push(1),
        FrontEnd::Push(buffer_capacity),
    ] {
        for path in [ReadPath::Borrowed, ReadPath::Bytes, ReadPath::Text] {
            assert_frontend_matches_general_parser(input, format, options, frontend, path, context);
        }
    }
    for target in TARGETS {
        for capacity in [None, Some(buffer_capacity)] {
            assert_target_matches_general_parser(input, format, options, target, capacity, context);
        }
    }
}
