// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Zero-copy CSV reader for an in-memory byte slice.

#[cfg(test)]
use core::cell::Cell;
use core::marker::PhantomData;
use core::ops::ControlFlow;

#[cfg(any(test, feature = "index"))]
use crate::config::{BlankRecords, Escape, FieldCount, Headers, Limits, Nulls, RecordEnding, Syntax, Whitespace};
use crate::config::{FormatOptions, ParseOptions, ReadBom};
use crate::encoding::DecodeSink;
use crate::engine::{Engine, FieldAliases, TypedMapping};
use crate::format::{CsvFormat, Dynamic, StaticFormat, validated};
use crate::line::LineSource;
use crate::{ByteRecord, Error, ErrorKind, Line, Location, Predicate};
#[cfg(test)]
std::thread_local! {
    static SLOW_LINE_CALLS: Cell<usize> = const { Cell::new(0) };
    static SEEK_REPOSITIONS: Cell<usize> = const { Cell::new(0) };
}

/// CSV reader for input held in memory.
///
/// If the whole document is in a `&[u8]` or `&str`, use `SliceReader`. Fields
/// borrow directly from the input without copying, except when unescaping
/// needs internal scratch storage.
///
/// By default, the reader treats the first record as headers. See
/// [`Headers`](crate::config::Headers) to change this behavior.
///
/// ```
/// use coseva::config::ParseOptions;
/// use coseva::format::Csv;
/// use coseva::stream::adapters::SliceReader;
///
/// let mut reader = SliceReader::<Csv>::new(
///     b"city,population\nBoston,650706\nDenver,715522\n",
///     ParseOptions::new(),
/// )?;
///
/// assert_eq!(reader.header_index("population")?, Some(1));
///
/// let mut total = 0;
/// while let Some(mut line) = reader.next_line()? {
///     total += line
///         .record()?
///         .parse::<u64>(1)?
///         .ok_or("missing population")?;
/// }
/// assert_eq!(total, 1_366_228);
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
pub struct SliceReader<'input, F = Dynamic> {
    input: &'input [u8],
    core: Engine,
    failure: Option<Error>,
    marker: PhantomData<fn() -> F>,
}

impl<F> core::fmt::Debug for SliceReader<'_, F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SliceReader")
            .field("input_len", &self.input.len())
            .field("position", &self.core.location(self.input))
            .field("failed", &self.failure.is_some())
            .finish()
    }
}

impl<'input> SliceReader<'input, Dynamic> {
    /// Create a reader for an explicit format and parse configuration.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid format or rejected leading BOM.
    pub fn with_options<S: AsRef<[u8]> + ?Sized>(input: &'input S, format: FormatOptions, options: ParseOptions) -> Result<Self, Error> {
        Self::build(input.as_ref(), format, options)
    }
}

impl<'input, F: StaticFormat> SliceReader<'input, F> {
    /// Create a reader specialized for the compile-time format `F`.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid parse configuration or a rejected leading BOM.
    pub fn new<S: AsRef<[u8]> + ?Sized>(input: &'input S, options: ParseOptions) -> Result<Self, Error> {
        Self::build(input.as_ref(), validated::<F>(), options)
    }
}

impl<'input, F: CsvFormat> SliceReader<'input, F> {
    pub(crate) fn build(input: &'input [u8], format: FormatOptions, options: ParseOptions) -> Result<Self, Error> {
        let settings = options.into_settings(format)?;
        if settings.bom == ReadBom::Reject && input.starts_with(b"\xEF\xBB\xBF") {
            return Err(Error::new(ErrorKind::RejectedBom, Location::START));
        }
        Ok(Self {
            input,
            core: Engine::from_config(input, settings),
            failure: None,
            marker: PhantomData,
        })
    }

    #[cfg(any(test, feature = "index"))]
    #[inline]
    pub(crate) fn build_at_indexed(input: &'input [u8], format: FormatOptions, limits: Limits, location: Location) -> Result<Self, Error> {
        let is_default_csv = format.dialect.delimiter == b','
            && format.dialect.quote == b'"'
            && matches!(format.dialect.record_ending, RecordEnding::Newline)
            && matches!(format.dialect.escape, Escape::DoubleQuote)
            && format.dialect.comment.is_none()
            && !format.dialect.multibyte()
            && format.trim == Whitespace::NONE
            && matches!(format.blank_records, BlankRecords::Preserve)
            && matches!(format.syntax, Syntax::Strict)
            && !format.skip_initial_space
            && matches!(format.nulls, Nulls::None);
        if is_default_csv && location.field == 0 && location.byte <= input.len() {
            return Ok(Self {
                input,
                core: Engine::from_default_csv_at(input, limits, location),
                failure: None,
                marker: PhantomData,
            });
        }
        let options = ParseOptions::new()
            .headers(Headers::None)
            .field_count(FieldCount::Flexible)
            .limits(limits);
        Self::build_at(input, format.read_bom(ReadBom::Preserve), options, location)
    }

    #[cfg(any(test, feature = "parallel"))]
    #[inline]
    pub(crate) fn read_next_byte_record_into(&mut self, output: &mut ByteRecord) -> Result<ControlFlow<()>, Error> {
        self.check_failed()?;
        self.core
            .read_next_byte_record_into::<F>(self.input, output)
            .map_err(|error| self.fail(error))
    }

    #[cfg(any(test, feature = "index"))]
    #[inline]
    pub(crate) fn build_at(input: &'input [u8], format: FormatOptions, options: ParseOptions, location: Location) -> Result<Self, Error> {
        let settings = options.into_settings(format)?;
        Self::check_seek_location(input, location)?;
        debug_assert!(matches!(settings.bom, ReadBom::Preserve));
        debug_assert!(matches!(settings.headers, Headers::None));
        debug_assert_eq!(settings.field_count, FieldCount::Flexible);
        Ok(Self {
            input,
            core: Engine::from_config_at(input, settings, location),
            failure: None,
            marker: PhantomData,
        })
    }

    #[inline]
    fn resolve_optional_typed_mapping(&mut self, names: &'static [&'static str], aliases: FieldAliases) -> Result<TypedMapping, Error> {
        self.check_failed()?;
        self.core
            .resolve_optional_typed_mapping(self.input, names, aliases)
            .map_err(|error| self.fail(error))
    }

    /// Return the first fatal error that stopped this reader, if any.
    #[must_use]
    #[inline]
    pub const fn failure(&self) -> Option<&Error> {
        self.failure.as_ref()
    }

    /// Return the configured or discovered headers.
    ///
    /// # Errors
    ///
    /// Returns a parse error when discovering first-record headers fails, or
    /// replays an earlier latched error.
    pub fn headers(&mut self) -> Result<Option<&ByteRecord>, Error> {
        self.check_failed()?;
        if let Err(error) = self.core.ensure_headers(self.input) {
            return Err(self.fail(error));
        }
        Ok(self.core.header_record())
    }

    /// Resolve the first column carrying the requested header name.
    ///
    /// # Errors
    ///
    /// Returns a parse error when discovering first-record headers fails.
    pub fn header_index(&mut self, name: impl AsRef<[u8]>) -> Result<Option<usize>, Error> {
        self.check_failed()?;
        self.core.header_index(self.input, name).map_err(|error| self.fail(error))
    }

    /// Resolve every duplicate header with the requested name.
    ///
    /// # Errors
    ///
    /// Returns a parse error when discovering first-record headers fails.
    pub fn header_indices(&mut self, name: impl AsRef<[u8]>) -> Result<&[usize], Error> {
        self.check_failed()?;
        if let Err(error) = self.core.ensure_headers(self.input) {
            return Err(self.fail(error));
        }
        Ok(self.core.settled_header_indices(name))
    }

    /// Whether this reader uses discovered or caller-provided headers.
    #[must_use]
    #[inline]
    pub fn has_headers(&self) -> bool {
        self.core.has_headers()
    }

    /// Replace the header record without consuming input.
    #[inline]
    pub fn set_headers(&mut self, headers: ByteRecord) {
        self.core.set_headers(headers);
    }

    #[inline]
    fn advance(&mut self) -> Result<bool, Error> {
        self.check_failed()?;
        self.core.advance::<F>(self.input).map_err(|error| self.fail(error))
    }

    #[inline]
    fn check_failed(&self) -> Result<(), Error> {
        match &self.failure {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }

    #[inline]
    fn fail(&mut self, error: Error) -> Error {
        self.failure.get_or_insert(error).clone()
    }

    #[inline]
    fn advance_with_filter(&mut self, predicate: &Predicate) -> Result<bool, Error> {
        self.check_failed()?;
        self.core.advance_with_filter::<F>(self.input, predicate).map_err(|error| {
            if error.kind() == ErrorKind::DuplicateHeader {
                error
            } else {
                self.fail(error)
            }
        })
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "keeps steady-state SliceReader::next_line inline without spilling Line construction"
    )]
    fn current_line(&mut self) -> Line<'_, F> {
        Line::new(&mut self.core, self.input, 0, Some(&mut self.failure))
    }

    #[cold]
    fn next_line_slow(&mut self) -> Result<Option<Line<'_, F>>, Error> {
        #[cfg(test)]
        SLOW_LINE_CALLS.set(SLOW_LINE_CALLS.get() + 1);
        self.next_line_view(None)
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "eliminates per-row out-of-line next_line_view call overhead on SliceReader"
    )]
    pub(crate) fn next_line_fast(&mut self) -> Result<Option<Line<'_, F>>, Error> {
        if self.failure.is_none() {
            if self.core.try_advance_fast(self.input) {
                return Ok(Some(self.current_line()));
            }
            if self.core.try_eof_fast(self.input) {
                return Ok(None);
            }
        }
        self.next_line_slow()
    }

    #[inline]
    fn decode_with_mapping<'record, S>(&'record mut self, mapping: &TypedMapping, sink: S) -> Result<S::Output, Error>
    where
        S: DecodeSink<'record>,
    {
        self.check_failed()?;
        let core = &mut self.core;
        let failure = &mut self.failure;
        core.decode_with_mapping::<_, F>(self.input, mapping, sink)
            .map_err(|error| failure.get_or_insert(error).clone())
    }

    /// Current reader location.
    #[must_use]
    #[inline]
    pub fn location(&self) -> Location {
        self.core.location(self.input)
    }

    #[cfg(all(any(test, feature = "index"), any(test, feature = "parallel")))]
    pub(crate) const fn byte_offset(&self) -> usize {
        self.core.byte_offset()
    }

    /// Seek to a previously observed record boundary.
    ///
    /// Seeking keeps discovered or provided headers and the established
    /// first-record field count. A successful seek clears any earlier parse
    /// failure.
    ///
    /// # Errors
    ///
    /// Returns an error if header or field-width discovery fails. Also returns
    /// an error if `location.field` is nonzero or `location.byte` passes end of
    /// input.
    pub fn seek(&mut self, location: Location) -> Result<(), Error> {
        Self::check_seek_location(self.input, location)?;
        if !self.core.headers_settled() {
            self.core.ensure_headers(self.input).map_err(|error| self.fail(error))?;
        }
        if self.core.needs_first_record_width() && self.core.advance::<F>(self.input).map_err(|error| self.fail(error))? {
            self.core.settle::<F>(self.input).map_err(|error| self.fail(error))?;
        }
        self.core.seek_to(location.byte, location.line, location.record);
        #[cfg(test)]
        SEEK_REPOSITIONS.set(SEEK_REPOSITIONS.get() + 1);
        self.failure = None;
        if self.core.rediscover_headers_from(location.byte) {
            self.core.ensure_headers(self.input).map_err(|error| self.fail(error))?;
        }
        Ok(())
    }

    fn check_seek_location(input: &[u8], location: Location) -> Result<(), Error> {
        if location.field != 0 {
            return Err(Error::detailed(
                ErrorKind::Configuration,
                "CSV seek positions must identify a record boundary with field 0",
            ));
        }
        if location.byte > input.len() {
            return Err(Error::detailed(
                ErrorKind::Configuration,
                "CSV seek positions must lie within the input",
            ));
        }
        Ok(())
    }

    /// Return `true` when parsing reaches EOF or stops after an error.
    #[must_use]
    #[inline]
    pub const fn is_done(&self) -> bool {
        self.failure.is_some() || self.core.is_done(self.input)
    }
}

impl<F: CsvFormat> LineSource for SliceReader<'_, F> {
    type Format = F;

    #[inline]
    fn advance_line(&mut self, predicate: Option<&Predicate>) -> Result<ControlFlow<(), ()>, Error> {
        let advanced = match predicate {
            Some(predicate) => self.advance_with_filter(predicate)?,
            None => self.advance()?,
        };
        Ok(if advanced {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(())
        })
    }

    #[inline]
    fn line_view(&mut self) -> Line<'_, F> {
        self.current_line()
    }

    #[inline]
    fn resolve_typed_mapping(&mut self, names: &'static [&'static str], aliases: FieldAliases) -> Result<TypedMapping, Error> {
        self.resolve_optional_typed_mapping(names, aliases)
    }

    #[inline]
    fn decode_through<'record, S>(&'record mut self, mapping: &TypedMapping, sink: S) -> Result<S::Output, Error>
    where
        S: DecodeSink<'record>,
    {
        self.decode_with_mapping(mapping, sink)
    }
}

#[cfg(all(test, any(test, feature = "std")))]
mod remediation_tests;

#[cfg(all(test, any(test, feature = "index")))]
mod tests {
    use super::*;

    #[test]
    fn indexed_readers_honor_custom_quotes_comments_and_null_markers() {
        let cases = [
            (FormatOptions::CSV.quote(b'\''), b"'a,b',c\n".as_slice(), b"a,b".as_slice()),
            (
                FormatOptions::CSV.comment(Some(b'#')),
                b"#ignored\nkept,c\n".as_slice(),
                b"kept".as_slice(),
            ),
            (
                FormatOptions::CSV.escape(Escape::Backslash(b'\\')),
                b"\"a\\\"b\",c\n".as_slice(),
                b"a\"b".as_slice(),
            ),
        ];
        for (format, input, expected) in cases {
            let mut reader =
                SliceReader::<Dynamic>::build_at_indexed(input, format, Limits::default(), Location::START).expect("valid indexed format");
            let mut line = reader.next_line().expect("next record").expect("record");
            let record = line.record().expect("fields");
            assert_eq!(record.get(0), Some(expected));
            assert_eq!(record.get(1), Some(b"c".as_slice()));
        }
        let mut reader = SliceReader::<Dynamic>::build_at_indexed(
            b"\\N,value\n",
            FormatOptions::CSV.nulls(Nulls::Mysql),
            Limits::default(),
            Location::START,
        )
        .expect("NULL-aware indexed reader");
        let mut line = reader.next_line().expect("next record").expect("record");
        let record = line.record().expect("fields");
        assert_eq!(record.is_null(0), Some(true));
        assert_eq!(record.get(1), Some(b"value".as_slice()));
    }

    #[test]
    fn indexed_readers_reject_non_boundary_locations_instead_of_using_fast_construction() {
        let error = SliceReader::<Dynamic>::build_at_indexed(
            b"value\n",
            FormatOptions::CSV,
            Limits::default(),
            Location {
                field: 1,
                ..Location::START
            },
        )
        .expect_err("a field position is not a record boundary");
        assert_eq!(error.kind(), ErrorKind::Configuration);
        assert_eq!(error.to_string(), "CSV seek positions must identify a record boundary with field 0");
    }

    #[test]
    fn slice_reader_debug_summarizes_state_without_dumping_input_bytes() {
        let reader = SliceReader::<crate::format::Csv>::new(b"secret_input\n", ParseOptions::new().headers(Headers::None)).expect("reader");
        let formatted = format!("{reader:?}");
        assert!(formatted.contains("SliceReader"), "{formatted}");
        assert!(formatted.contains("input_len: 13"), "{formatted}");
        assert!(formatted.contains("failed: false"), "{formatted}");
        assert!(!formatted.contains("secret_input"), "{formatted}");
    }
}
