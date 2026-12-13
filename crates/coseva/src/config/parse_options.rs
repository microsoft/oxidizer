// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::{BufferCapacity, DEFAULT_READ_BUFFER_BYTES, validate_buffer_capacity};
use crate::Error;
use crate::config::{BlankRecords, Dialect, FieldCount, FormatOptions, FormatTag, Headers, Limits, Nulls, ReadBom, Syntax, Whitespace};

/// Per-invocation parser configuration, separate from the CSV format.
///
/// [`FormatOptions`] defines what the bytes mean. This type defines how to read
/// them: header handling, field-count rules, resource limits, and buffer size.
/// Pass both together when you build a parser.
///
/// # Untrusted deserialized configuration
///
/// When the `serde` feature is enabled, deserializing `ParseOptions` validates
/// basic structural invariants (`buffer_capacity` in `1..=isize::MAX`) but does
/// not impose application-specific memory budgets. If you deserialize options
/// from an untrusted source, clamp `buffer_capacity` and enforce explicit
/// [`Limits`] before passing the configuration to a reader.
///
/// ```
/// use coseva::config::{FieldCount, FormatOptions, Headers, Limits, ParseOptions};
/// use coseva::stream::adapters::SliceReader;
///
/// let options = ParseOptions::new()
///     .headers(Headers::None)
///     .field_count(FieldCount::Exact(2))
///     .limits(Limits::new(64 * 1024, 8 * 1024, 256));
///
/// let mut reader = SliceReader::with_options(b"Boston,650706\n", FormatOptions::CSV, options)?;
/// let count = reader
///     .byte_records()
///     .try_fold(0usize, |count, record| record.map(|_| count + 1))?;
/// assert_eq!(count, 1);
/// # Ok::<(), coseva::Error>(())
/// ```
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
#[cfg_attr(any(test, feature = "serde"), derive(::serde::Serialize, ::serde::Deserialize))]
#[cfg_attr(any(test, feature = "serde"), serde(try_from = "super::serde::ParseData"))]
pub struct ParseOptions {
    limits: Limits,
    field_count: FieldCount,
    headers: Headers,
    buffer_capacity: usize,
    #[cfg(test)]
    #[cfg_attr(any(test, feature = "serde"), serde(skip))]
    force_general_parser: bool,
}

/// Combined internal reader settings joining caller-selected [`ParseOptions`]
/// with byte-level [`FormatOptions`].
///
/// Production readers construct this through [`ParseOptions::into_settings`],
/// which validates both inputs before handoff to the engine; internal test
/// helpers also construct it directly.
#[derive(Clone, Debug)]
pub(crate) struct ParserSettings {
    pub(crate) dialect: Dialect,
    pub(crate) limits: Limits,
    pub(crate) field_count: FieldCount,
    pub(crate) headers: Headers,
    pub(crate) trim: Whitespace,
    pub(crate) blank_records: BlankRecords,
    pub(crate) bom: ReadBom,
    pub(crate) syntax: Syntax,
    pub(crate) nulls: Nulls,
    pub(crate) skip_initial_space: bool,
    /// Built-in tag of the format, carried through so the engine can recognize
    /// a well-known format without comparing every field it affects.
    pub(crate) format_tag: FormatTag,
    #[cfg_attr(
        not(any(test, feature = "std")),
        expect(dead_code, reason = "buffer capacity configures only std I/O readers")
    )]
    pub(crate) buffer_capacity: BufferCapacity,
    #[cfg(test)]
    pub(crate) force_general_parser: bool,
}

impl ParserSettings {
    /// Configuration that consumes the first record as headers. This matches
    /// [`ParseOptions::new`] and [`Headers::default`].
    #[cfg(test)]
    pub(crate) const fn headed(dialect: Dialect, limits: Limits) -> Self {
        Self {
            dialect,
            limits,
            field_count: FieldCount::Flexible,
            headers: Headers::FirstRecord,
            trim: Whitespace::NONE,
            blank_records: BlankRecords::Preserve,
            bom: ReadBom::Detect,
            syntax: Syntax::Strict,
            nulls: Nulls::None,
            skip_initial_space: false,
            format_tag: FormatTag::Custom,
            buffer_capacity: BufferCapacity::DEFAULT_READ,
            #[cfg(test)]
            force_general_parser: false,
        }
    }

    /// Headerless configuration for internal tests.
    #[cfg(test)]
    pub(crate) const fn unheaded(dialect: Dialect, limits: Limits) -> Self {
        Self {
            dialect,
            limits,
            field_count: FieldCount::Flexible,
            headers: Headers::None,
            trim: Whitespace::NONE,
            blank_records: BlankRecords::Preserve,
            bom: ReadBom::Detect,
            syntax: Syntax::Strict,
            nulls: Nulls::None,
            skip_initial_space: false,
            format_tag: FormatTag::Custom,
            buffer_capacity: BufferCapacity::DEFAULT_READ,
            #[cfg(test)]
            force_general_parser: false,
        }
    }
}

impl ParseOptions {
    /// Start with bounded limits and header detection enabled.
    ///
    /// ```
    /// use coseva::config::ParseOptions;
    /// use coseva::format::Csv;
    /// use coseva::stream::adapters::SliceReader;
    ///
    /// // The default treats the first record as headers.
    /// let mut reader = SliceReader::<Csv>::new(b"city\nBoston\n", ParseOptions::new())?;
    /// assert_eq!(reader.headers()?.and_then(|h| h.get(0)), Some(&b"city"[..]));
    /// # Ok::<(), coseva::Error>(())
    /// ```
    #[must_use]
    #[inline]
    pub const fn new() -> Self {
        Self {
            limits: Limits::DEFAULT,
            field_count: FieldCount::Flexible,
            headers: Headers::FirstRecord,
            buffer_capacity: DEFAULT_READ_BUFFER_BYTES,
            #[cfg(test)]
            force_general_parser: false,
        }
    }

    /// Set resource limits.
    #[must_use]
    #[inline]
    pub const fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Set field-count rules.
    #[must_use]
    #[inline]
    pub const fn field_count(mut self, field_count: FieldCount) -> Self {
        self.field_count = field_count;
        self
    }

    /// Configure header handling.
    #[must_use]
    #[inline]
    pub fn headers(mut self, headers: Headers) -> Self {
        self.headers = headers;
        self
    }

    /// Set the input-buffer capacity used when reading from a source.
    ///
    /// Buffered readers allocate this much when created, so this figure is a
    /// real memory commitment per parser rather than a tuning hint. Defaults to
    /// 8 KiB. The capacity is a starting point rather than a ceiling: a record
    /// longer than the buffer grows it, and `Limits::max_record_bytes` bounds
    /// that growth.
    ///
    /// A larger buffer refills less often, which helps on slow sources such as
    /// a file or a socket. A smaller buffer costs less to set up and holds less
    /// memory when many parsers run at once or inputs are short.
    ///
    /// `IoReader` buffers its input in this buffer, so do not wrap a `File` in
    /// a `BufReader` before you pass it in. The data is then copied twice:
    /// once into the `BufReader` and again into the reader buffer.
    /// `IoReader::new_path` and `IoReader::from_path` open the file without a
    /// `BufReader`.
    #[must_use]
    #[inline]
    pub const fn buffer_capacity(mut self, capacity: usize) -> Self {
        self.buffer_capacity = capacity;
        self
    }

    /// Force every record onto the general parser and bypass the vectorized
    /// kernel.
    ///
    /// Unit tests use the general parser as an oracle for the kernel, which is
    /// only an optimization of it.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn force_general_parser(mut self, force: bool) -> Self {
        self.force_general_parser = force;
        self
    }

    /// The field-count rule as configured, before any parser resolves it.
    #[cfg(any(test, feature = "parallel"))]
    pub(crate) const fn requested_field_count(&self) -> FieldCount {
        self.field_count
    }

    pub(crate) fn into_settings(self, format: FormatOptions) -> Result<ParserSettings, Error> {
        format.validate()?;
        let buffer_capacity = validate_buffer_capacity(self.buffer_capacity)?;
        Ok(ParserSettings {
            dialect: format.dialect,
            limits: self.limits,
            field_count: self.field_count,
            headers: self.headers,
            trim: format.trim,
            blank_records: format.blank_records,
            bom: format.read_bom,
            syntax: format.syntax,
            nulls: format.nulls,
            skip_initial_space: format.skip_initial_space,
            format_tag: format.tag,
            buffer_capacity,
            #[cfg(test)]
            force_general_parser: self.force_general_parser,
        })
    }
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod mutation_tests {
    use super::*;

    #[test]
    fn general_parser_override_survives_settings_validation_in_both_directions() {
        for force in [false, true] {
            let settings = ParseOptions::new()
                .force_general_parser(force)
                .into_settings(FormatOptions::CSV)
                .expect("valid configuration");
            assert_eq!(settings.force_general_parser, force);
        }
    }
}
