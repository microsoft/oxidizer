// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::num::NonZeroUsize;

use ::serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use super::{
    BlankRecords, EmitOptions, Escape, FieldCount, FormatOptions, Headers, InitialSpace, Limits, Nulls, ParseOptions, Quoting, ReadBom,
    RecordEnding, Recovery, Syntax, Whitespace, WriteBom, WriteHeaders, validate_buffer_capacity,
};
use crate::Error;

/// Fixed-capacity byte sequence for Serde fields so oversized untrusted
/// sequences fail during deserialization without heap allocation.
#[derive(Clone, Copy)]
struct BoundedBytes<const MAX: usize> {
    bytes: [u8; MAX],
    len: usize,
}

impl<const MAX: usize> BoundedBytes<MAX> {
    fn from_slice(slice: &[u8]) -> Self {
        let mut bytes = [0; MAX];
        bytes[..slice.len()].copy_from_slice(slice);
        Self { bytes, len: slice.len() }
    }

    fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    const fn len(&self) -> usize {
        self.len
    }

    const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl<const MAX: usize> Serialize for BoundedBytes<MAX> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.as_slice().serialize(serializer)
    }
}

impl<'de, const MAX: usize> Deserialize<'de> for BoundedBytes<MAX> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct BoundedBytesVisitor<const MAX: usize>;

        impl<'de, const MAX: usize> de::Visitor<'de> for BoundedBytesVisitor<MAX> {
            type Value = BoundedBytes<MAX>;

            fn expecting(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                write!(formatter, "a sequence of at most {MAX} bytes")
            }

            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut bytes = [0; MAX];
                let mut len = 0;
                while let Some(byte) = seq.next_element::<u8>()? {
                    if len == MAX {
                        return Err(de::Error::custom(format!("byte sequence length exceeds maximum of {MAX} bytes")));
                    }
                    bytes[len] = byte;
                    len += 1;
                }
                Ok(BoundedBytes { bytes, len })
            }
        }

        deserializer.deserialize_seq(BoundedBytesVisitor::<MAX>)
    }
}

/// Validated Serde wire representation of [`FormatOptions`].
///
/// Separator fields are intentionally asymmetric: `delimiter` carries the
/// complete delimiter byte sequence, while `record_ending_tail` carries only
/// the trailing bytes after `RecordEnding::Byte` and is empty for semantic
/// newline modes.
#[derive(Clone, ::serde::Serialize, ::serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FormatData {
    delimiter: BoundedBytes<4>,
    quote: u8,
    record_ending: RecordEnding,
    /// Trailing bytes following the lead byte of `RecordEnding::Byte`; always
    /// empty for semantic newline endings (`RecordEnding::Newline` and
    /// `RecordEnding::CrLf`).
    record_ending_tail: BoundedBytes<3>,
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
        let mut delimiter_buf = [0; 4];
        delimiter_buf[0] = dialect.delimiter;
        let delimiter_tail = dialect.delimiter_tail();
        let tail = delimiter_tail.as_slice();
        delimiter_buf[1..=tail.len()].copy_from_slice(tail);
        Self {
            delimiter: BoundedBytes::from_slice(&delimiter_buf[..=tail.len()]),
            quote: dialect.quote,
            record_ending: dialect.record_ending,
            record_ending_tail: BoundedBytes::from_slice(dialect.ending_tail().as_slice()),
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

impl Serialize for FormatOptions {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.validate().map_err(::serde::ser::Error::custom)?;
        if self.dialect.multibyte() {
            return Err(::serde::ser::Error::custom(
                "multi-byte FormatOptions require MultibyteFormatOptions for serialization",
            ));
        }
        FormatData::from(*self).serialize(serializer)
    }
}

fn format_from_data(data: &FormatData, allow_multibyte: bool) -> Result<FormatOptions, Error> {
    let invalid_static = |message: &'static str| Error::detailed(crate::ErrorKind::Configuration, message);
    if data.delimiter.is_empty() {
        return Err(invalid_static("delimiter length must be between one and four bytes (got 0)"));
    }
    if !data.record_ending_tail.is_empty() && !matches!(data.record_ending, RecordEnding::Byte(_)) {
        return Err(invalid_static("only byte record endings can have a separator tail"));
    }
    if !allow_multibyte && (data.delimiter.len() != 1 || !data.record_ending_tail.is_empty()) {
        return Err(invalid_static(
            "multi-byte separators require MultibyteFormatOptions for deserialization",
        ));
    }
    let format = FormatOptions::new()
        .delimiter(data.delimiter.as_slice()[0])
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
    let format = if allow_multibyte {
        let format = format.delimiter_sequence(data.delimiter.as_slice());
        match data.record_ending {
            RecordEnding::Byte(byte) => {
                let mut ending = [0; 4];
                ending[0] = byte;
                let len = 1 + data.record_ending_tail.len();
                ending[1..len].copy_from_slice(data.record_ending_tail.as_slice());
                format.record_ending_sequence(&ending[..len])
            }
            _ => format,
        }
    } else {
        format
    };
    format.validate()?;
    Ok(format)
}

impl TryFrom<FormatData> for FormatOptions {
    type Error = Error;

    fn try_from(data: FormatData) -> Result<Self, Error> {
        format_from_data(&data, false)
    }
}

/// Explicit Serde adapter for [`FormatOptions`] values that may carry
/// multi-byte delimiters or record endings.
///
/// [`FormatOptions`]'s own `Serialize` and `Deserialize` implementations only
/// accept single-byte separators so enabling the `multibyte` Cargo feature
/// never alters which `FormatOptions` payloads succeed. Wrap a
/// [`FormatOptions`] in `MultibyteFormatOptions` to opt in to serializing and
/// deserializing multi-byte separators.
#[cfg(any(test, feature = "multibyte"))]
#[cfg_attr(docsrs, doc(cfg(all(feature = "serde", feature = "multibyte"))))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MultibyteFormatOptions(FormatOptions);

#[cfg(any(test, feature = "multibyte"))]
impl MultibyteFormatOptions {
    /// Wrap a [`FormatOptions`] for multi-byte-capable Serde serialization.
    #[must_use]
    pub const fn new(format: FormatOptions) -> Self {
        Self(format)
    }

    /// Return the wrapped [`FormatOptions`].
    #[must_use]
    pub const fn get(self) -> FormatOptions {
        self.0
    }

    /// Consume this adapter and return the wrapped [`FormatOptions`].
    #[must_use]
    pub const fn into_inner(self) -> FormatOptions {
        self.0
    }
}

#[cfg(any(test, feature = "multibyte"))]
impl From<FormatOptions> for MultibyteFormatOptions {
    fn from(format: FormatOptions) -> Self {
        Self(format)
    }
}

#[cfg(any(test, feature = "multibyte"))]
impl From<MultibyteFormatOptions> for FormatOptions {
    fn from(format: MultibyteFormatOptions) -> Self {
        format.0
    }
}

#[cfg(any(test, feature = "multibyte"))]
impl Serialize for MultibyteFormatOptions {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.validate().map_err(::serde::ser::Error::custom)?;
        FormatData::from(self.0).serialize(serializer)
    }
}

#[cfg(any(test, feature = "multibyte"))]
impl<'de> Deserialize<'de> for MultibyteFormatOptions {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let data = FormatData::deserialize(deserializer)?;
        format_from_data(&data, true).map(Self).map_err(de::Error::custom)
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
        let _ = validate_buffer_capacity(data.buffer_capacity)?;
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
        let _ = validate_buffer_capacity(data.output_chunk_size.get())?;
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
            data.record_ending_tail = BoundedBytes::from_slice(b"|");
            let error = FormatOptions::try_from(data).expect_err("tail requires a byte ending");
            assert_eq!(error.kind(), crate::ErrorKind::Configuration);
            assert_eq!(error.to_string(), "only byte record endings can have a separator tail");
        }
    }

    #[test]
    fn emit_header_policy_survives_serde() {
        for headers in [WriteHeaders::None, WriteHeaders::Auto] {
            let original = EmitOptions::new().headers(headers);
            let data = EmitData::from(original);
            let rebuilt = EmitOptions::try_from(data).expect("valid emit settings");
            assert_eq!(rebuilt.writes_headers(), original.writes_headers());
        }
    }

    #[test]
    fn invalid_recovery_values_are_rejected_during_deserialization() {
        for input in ["null", "\"1\"", "-1", "256"] {
            serde_json::from_str::<Recovery>(input).expect_err("not an unsigned byte");
        }
    }

    #[test]
    fn serialized_separator_lengths_are_checked_before_building_the_format() {
        let mut data = FormatData::from(FormatOptions::CSV);
        data.delimiter = BoundedBytes::from_slice(&[]);
        let error = FormatOptions::try_from(data).expect_err("empty delimiter");
        assert_eq!(error.kind(), crate::ErrorKind::Configuration);
        assert_eq!(error.to_string(), "delimiter length must be between one and four bytes (got 0)");

        let valid = serde_json::to_value(FormatOptions::CSV).unwrap();
        for len in [5, 6] {
            let mut payload = valid.clone();
            payload["delimiter"] = serde_json::json!(vec![b'|'; len]);
            let error = serde_json::from_value::<FormatOptions>(payload).expect_err("oversized delimiter");
            assert!(error.to_string().contains("maximum of 4 bytes"), "{error}");
        }
        let mut payload = valid.clone();
        payload["record_ending"] = serde_json::json!({"Byte": b'<'});
        payload["record_ending_tail"] = serde_json::json!(b"END>".to_vec());
        let error = serde_json::from_value::<FormatOptions>(payload).expect_err("oversized record ending tail");
        assert!(error.to_string().contains("maximum of 3 bytes"), "{error}");

        let mut wrong_type = valid;
        wrong_type["delimiter"] = serde_json::json!("not-a-seq");
        let error = serde_json::from_value::<FormatOptions>(wrong_type).expect_err("non-sequence delimiter");
        assert!(error.to_string().contains("at most 4 bytes"), "{error}");
    }

    #[test]
    fn invalid_format_options_fail_to_serialize() {
        let colliding = FormatOptions::CSV.delimiter(b'"').quote(b'"');
        serde_json::to_string(&colliding).expect_err("invalid FormatOptions must fail to serialize");
    }

    #[test]
    #[cfg(any(test, feature = "multibyte"))]
    fn serialized_four_byte_separators_round_trip_via_multibyte_adapter_and_reject_on_plain_format() {
        let format = FormatOptions::CSV.delimiter_sequence(b"|abc").record_ending_sequence(b"<E>;");
        // Plain FormatOptions rejects serializing and deserializing multi-byte configs.
        serde_json::to_string(&format).expect_err("plain FormatOptions must reject serializing multi-byte");
        let wrapped = MultibyteFormatOptions::new(format);
        assert_eq!(wrapped.get(), format);
        assert_eq!(FormatOptions::from(MultibyteFormatOptions::from(format)), format);
        let json = serde_json::to_string(&wrapped).expect("adapter serializes multi-byte");
        serde_json::from_str::<FormatOptions>(&json).expect_err("plain FormatOptions must reject deserializing multi-byte");
        let rebuilt: MultibyteFormatOptions = serde_json::from_str(&json).expect("adapter deserializes multi-byte");
        assert_eq!(rebuilt.into_inner(), format);

        // Single-byte configurations round-trip through both FormatOptions and MultibyteFormatOptions.
        let single_json = serde_json::to_string(&FormatOptions::CSV).expect("single-byte serializes");
        let single_plain: FormatOptions = serde_json::from_str(&single_json).expect("single-byte deserializes");
        let single_wrapped: MultibyteFormatOptions = serde_json::from_str(&single_json).expect("adapter accepts single-byte");
        assert_eq!(single_plain, FormatOptions::CSV);
        assert_eq!(single_wrapped.get(), FormatOptions::CSV);
    }
}
