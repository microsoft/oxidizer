// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::iter;
use core::num::NonZeroUsize;

use ::serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use super::{
    BlankRecords, EmitOptions, Escape, FieldCount, FormatOptions, Headers, InitialSpace, Limits, Nulls, ParseOptions, Quoting, ReadBom,
    RecordEnding, Recovery, Syntax, Whitespace, WriteBom, WriteHeaders, validate_buffer_capacity,
};
use crate::Error;
#[derive(Clone, ::serde::Serialize, ::serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FormatData {
    delimiter: Vec<u8>,
    quote: u8,
    record_ending: RecordEnding,
    record_ending_tail: Vec<u8>,
    escape: Escape,
    comment: Option<u8>,
    trim: Whitespace,
    blank_records: BlankRecords,
    read_bom: ReadBom,
    write_bom: WriteBom,
    syntax: Syntax,
    nulls: Nulls,
    quoting: Quoting,
    initial_space: InitialSpace,
}

impl From<FormatOptions> for FormatData {
    fn from(format: FormatOptions) -> Self {
        let dialect = format.dialect;
        Self {
            delimiter: iter::once(dialect.delimiter)
                .chain(dialect.delimiter_tail().as_slice().iter().copied())
                .collect(),
            quote: dialect.quote,
            record_ending: dialect.record_ending,
            record_ending_tail: dialect.ending_tail().as_slice().to_vec(),
            escape: dialect.escape,
            comment: dialect.comment,
            trim: format.trim,
            blank_records: format.blank_records,
            read_bom: format.read_bom,
            write_bom: format.write_bom,
            syntax: format.syntax,
            nulls: format.nulls,
            quoting: format.quoting,
            initial_space: if format.skip_initial_space {
                InitialSpace::Skip
            } else {
                InitialSpace::Preserve
            },
        }
    }
}

impl TryFrom<FormatData> for FormatOptions {
    type Error = Error;

    fn try_from(data: FormatData) -> Result<Self, Error> {
        let invalid = |message| Error::detailed(crate::ErrorKind::Configuration, message);
        if data.delimiter.is_empty() || data.delimiter.len() > 4 || data.record_ending_tail.len() > 3 {
            return Err(invalid("separator length must be between one and four bytes"));
        }
        if !data.record_ending_tail.is_empty() && !matches!(data.record_ending, RecordEnding::Byte(_)) {
            return Err(invalid("only byte record endings can have a separator tail"));
        }
        let format = Self::new()
            .delimiter(data.delimiter[0])
            .quote(data.quote)
            .record_ending(data.record_ending)
            .escape(data.escape)
            .comment(data.comment)
            .trim(data.trim)
            .blank_records(data.blank_records)
            .read_bom(data.read_bom)
            .write_bom(data.write_bom)
            .syntax(data.syntax)
            .nulls(data.nulls)
            .quoting(data.quoting)
            .initial_space(data.initial_space);
        #[cfg(any(test, feature = "multibyte"))]
        let format = {
            let format = format.delimiter_sequence(&data.delimiter);
            match data.record_ending {
                RecordEnding::Byte(byte) => {
                    let mut ending = vec![byte];
                    ending.extend_from_slice(&data.record_ending_tail);
                    format.record_ending_sequence(&ending)
                }
                _ => format,
            }
        };
        #[cfg(not(any(test, feature = "multibyte")))]
        if data.delimiter.len() != 1 || !data.record_ending_tail.is_empty() {
            return Err(invalid("multi-byte separators require the `multibyte` feature"));
        }
        format.validate()?;
        Ok(format)
    }
}

#[derive(::serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ParseData {
    limits: Limits,
    field_count: FieldCount,
    headers: Headers,
    buffer_capacity: usize,
}

impl TryFrom<ParseData> for ParseOptions {
    type Error = Error;

    fn try_from(data: ParseData) -> Result<Self, Error> {
        validate_buffer_capacity(data.buffer_capacity)?;
        Ok(Self::new()
            .limits(data.limits)
            .field_count(data.field_count)
            .headers(data.headers)
            .buffer_capacity(data.buffer_capacity))
    }
}

#[derive(Clone, ::serde::Serialize, ::serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EmitData {
    field_count: FieldCount,
    headers: WriteHeaders,
    output_chunk_size: NonZeroUsize,
}

impl From<EmitOptions> for EmitData {
    fn from(options: EmitOptions) -> Self {
        Self {
            field_count: options.field_count_policy(),
            headers: if options.writes_headers() {
                WriteHeaders::Auto
            } else {
                WriteHeaders::None
            },
            output_chunk_size: options.chunk_size(),
        }
    }
}

impl TryFrom<EmitData> for EmitOptions {
    type Error = Error;

    fn try_from(data: EmitData) -> Result<Self, Error> {
        validate_buffer_capacity(data.output_chunk_size.get())?;
        Ok(Self::new()
            .field_count(data.field_count)
            .headers(data.headers)
            .output_chunk_size(data.output_chunk_size))
    }
}

impl Serialize for Recovery {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(self.bits())
    }
}

impl<'de> Deserialize<'de> for Recovery {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let flags = u8::deserialize(deserializer)?;
        Self::from_bits(flags).ok_or_else(|| de::Error::custom("unknown CSV recovery switches"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serde_rejects_a_tail_on_nonbyte_record_endings_with_a_useful_error() {
        for ending in [RecordEnding::Newline, RecordEnding::CrLf] {
            let mut data = FormatData::from(FormatOptions::CSV);
            data.record_ending = ending;
            data.record_ending_tail = vec![b'|'];
            let error = FormatOptions::try_from(data).expect_err("tail requires a byte ending");
            assert_eq!(error.kind(), crate::ErrorKind::Configuration);
            assert_eq!(error.to_string(), "only byte record endings can have a separator tail");
        }
    }

    #[test]
    fn emit_header_policy_survives_serde_and_invalid_recovery_is_an_error() {
        for headers in [WriteHeaders::None, WriteHeaders::Auto] {
            let original = EmitOptions::new().headers(headers);
            let data = EmitData::from(original);
            let rebuilt = EmitOptions::try_from(data).expect("valid emit settings");
            assert_eq!(rebuilt.writes_headers(), original.writes_headers());
        }
        for input in ["null", "\"1\"", "-1", "256"] {
            serde_json::from_str::<Recovery>(input).expect_err("not an unsigned byte");
        }
    }

    #[test]
    fn serialized_separator_lengths_are_checked_before_building_the_format() {
        for len in [0, 5, 6] {
            let mut data = FormatData::from(FormatOptions::CSV);
            data.delimiter = vec![b'|'; len];
            let error = FormatOptions::try_from(data).expect_err("invalid delimiter length");
            assert_eq!(error.kind(), crate::ErrorKind::Configuration);
            assert_eq!(error.to_string(), "separator length must be between one and four bytes");
        }
        let mut data = FormatData::from(FormatOptions::CSV);
        data.record_ending = RecordEnding::Byte(b'<');
        data.record_ending_tail = b"END>".to_vec();
        let error = FormatOptions::try_from(data).expect_err("invalid record ending length");
        assert_eq!(error.to_string(), "separator length must be between one and four bytes");
    }

    #[test]
    #[cfg(any(test, feature = "multibyte"))]
    fn serialized_four_byte_separators_round_trip_at_the_length_limit() {
        let format = FormatOptions::CSV.delimiter_sequence(b"|abc").record_ending_sequence(b"<E>;");
        let rebuilt = FormatOptions::try_from(FormatData::from(format)).expect("valid lengths");
        assert_eq!(rebuilt, format);
    }
}
