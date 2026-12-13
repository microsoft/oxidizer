// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Cursor-free record access shared by every parser.
//!
//! Each parser hands out records one at a time through `next_line` and
//! `next_matching_line`. A [`Line`] proves that a record is current, so views
//! cannot run out of order and never panic. Advancing locates the next record
//! without requiring the caller to inspect a view, and defers field splitting
//! on the lazy path. Configurations with comments or
//! [`BlankRecords::Skip`](crate::config::BlankRecords::Skip) may parse eagerly
//! while locating the next non-skipped record.

use core::marker::PhantomData;
use core::ops::ControlFlow;
#[cfg(any(test, feature = "std"))]
use std::io::Read;

#[cfg(any(test, feature = "serde"))]
use serde::Deserialize;

use crate::encoding::{CsvDecode, CsvDecodeOwned, DecodeSink};
use crate::engine::{Engine, FieldAliases, TypedMapping};
use crate::format::{CsvFormat, Dynamic};
#[cfg(any(test, feature = "std"))]
use crate::stream::adapters::IoReader;
use crate::stream::adapters::SliceReader;
use crate::{ByteRecord, Error, Predicate, Record, TextRecord};
/// The cursor motion and typed-decode hooks a record iterator needs.
///
/// Each parser reaches its next record differently. Record iterators build on
/// this trait once instead of repeating per parser.
pub(crate) trait LineSource {
    /// The compile-time format this source was specialized for.
    type Format: CsvFormat;

    /// Move to the next record, skip records that `predicate` rejects when
    /// present, and report [`ControlFlow::Continue`] when a record is current
    /// or [`ControlFlow::Break`] at end of input.
    fn advance_line(&mut self, predicate: Option<&Predicate>) -> Result<ControlFlow<(), ()>, Error>;

    /// View the record the last successful [`Self::advance_line`] reached.
    fn line_view(&mut self) -> Line<'_, Self::Format>;

    /// Advance under `predicate` and expose the record when one was reached.
    #[inline]
    fn next_line_view(&mut self, predicate: Option<&Predicate>) -> Result<Option<Line<'_, Self::Format>>, Error> {
        match self.advance_line(predicate)? {
            ControlFlow::Continue(()) => Ok(Some(self.line_view())),
            ControlFlow::Break(()) => Ok(None),
        }
    }

    /// Resolve `names` against the header record, once per iterator run.
    ///
    /// `aliases` carries the alternate spellings each name also accepts.
    fn resolve_typed_mapping(&mut self, names: &'static [&'static str], aliases: FieldAliases) -> Result<TypedMapping, Error>;

    /// Decode the current record through a mapping resolved earlier.
    fn decode_through<'record, S>(&'record mut self, mapping: &TypedMapping, sink: S) -> Result<S::Output, Error>
    where
        S: DecodeSink<'record>;
}

/// A record that the parser located and made ready to view.
///
/// Holding a `Line` proves that a record is current. The parser hands out a
/// `Line` only after locating a record, and the `Line` borrows the parser
/// while it lives. The parser cannot advance while any view of the record
/// remains alive. On the lazy path the record is not split into fields until
/// you request a view; when comments or
/// [`BlankRecords::Skip`](crate::config::BlankRecords::Skip) are configured,
/// the parser may already have parsed the record while advancing.
///
/// Every view is repeatable and mixable. The record stays in the window of the
/// parser until you drop the line and advance the parser.
///
/// If a view reports a parse, UTF-8, or native decode error, the parser
/// rejects further advances. A Serde conversion error does not stop the
/// parser. A successful seek clears failure on parsers that support seeking.
///
/// `Line` is intentionally not [`core::panic::UnwindSafe`] because it holds a
/// mutable borrow of the parser engine and failure state. Returned errors and
/// Serde errors follow the rules above, while a panic unwinding across a
/// decode or Serde call does not guarantee a reusable line, parser, or
/// partially updated output beyond Rust memory safety.
///
/// Every parser produces the same `Line` type, so one helper works with all
/// parsers:
///
/// ```
/// use coseva::config::ParseOptions;
/// use coseva::format::{Csv, CsvFormat};
/// use coseva::stream::ByteReader;
/// use coseva::stream::adapters::SliceReader;
/// use coseva::{Error, Line};
///
/// fn first_field<F: CsvFormat>(line: &mut Line<'_, F>) -> Result<Vec<u8>, Error> {
///     Ok(line.record()?.get(0).unwrap_or_default().to_vec())
/// }
///
/// let mut slice = SliceReader::<Csv>::new(b"city\nBoston\n", ParseOptions::new())?;
/// let mut reader = ByteReader::<Csv>::new(ParseOptions::new())?;
/// let mut items = reader.push(b"city\nBoston\n")?;
///
/// let from_slice = first_field(
///     &mut slice
///         .next_line()?
///         .ok_or_else(|| std::io::Error::other("expected slice record"))?,
/// )?;
/// let from_push = first_field(
///     &mut items
///         .next_line()?
///         .ok_or_else(|| std::io::Error::other("expected pushed record"))?,
/// )?;
/// assert!(items.next_line()?.is_none());
/// assert_eq!(from_slice, from_push);
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
pub struct Line<'parser, F = Dynamic> {
    /// The engine holding the span of the located record.
    core: &'parser mut Engine,
    /// The bytes that the spans of the located record point into.
    input: &'parser [u8],
    /// Stream bytes dropped from the front of `input`, added back to the
    /// positions a view reports. Zero for a parser that never drops any.
    consumed: usize,
    /// The failure slot of the producing reader, for readers that record the
    /// first fatal error.
    failure: Option<&'parser mut Option<Error>>,
    /// The compile-time format, if any, the producing parser was built for.
    marker: PhantomData<fn() -> F>,
}

impl<F> core::fmt::Debug for Line<'_, F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Line")
            .field("consumed", &self.consumed)
            .field("input_len", &self.input.len())
            .field("position", &self.core.location(self.input))
            .finish()
    }
}

#[inline]
fn line_fail_with(failure: Option<&mut Option<Error>>, consumed: usize, error: Error) -> Error {
    let rebased = rebase(error, consumed);
    if let Some(slot) = failure {
        return slot.get_or_insert(rebased).clone();
    }
    rebased
}

impl<'parser, F: CsvFormat> Line<'parser, F> {
    /// Build a line over a located record.
    pub(crate) fn new(
        core: &'parser mut Engine,
        input: &'parser [u8],
        consumed: usize,
        failure: Option<&'parser mut Option<Error>>,
    ) -> Self {
        Self {
            core,
            input,
            consumed,
            failure,
            marker: PhantomData,
        }
    }

    /// Record the failure on the producing reader and return the rebased error.
    #[inline]
    fn fail(&mut self, error: Error) -> Error {
        line_fail_with(self.failure.as_deref_mut(), self.consumed, error)
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "single predictable branch on the steady-state Line access path; cloning stays cold"
    )]
    fn check_failed(&self) -> Result<(), Error> {
        if let Some(Some(error)) = self.failure.as_deref() {
            return Err(Self::clone_latched(error));
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn clone_latched(error: &Error) -> Error {
        error.clone()
    }

    /// Borrow the line as a record without copying its fields.
    ///
    /// This is the cheapest way to read a record. Plain fields borrow directly
    /// from the current input buffer or reader refill window without copying or
    /// allocating; fields that require unescaping are copied into reusable
    /// parser scratch storage.
    ///
    /// The returned [`Record`] (and any field slices obtained from it,
    /// including through [`Record::project`]) borrows this line and stays valid
    /// only until you advance the reader. To retain data longer, copy the
    /// needed fields or use [`Self::read_byte_record_into`],
    /// [`Self::read_text_record_into`], or [`Self::decoded`].
    ///
    /// Record byte ranges are absolute positions in the input or stream. They
    /// agree with owned views and [`Error::location`](crate::Error::location).
    ///
    /// # Errors
    ///
    /// Returns a positioned error for malformed input or exceeded limits.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the validated span view must scalarize into borrowed record iteration"
    )]
    pub fn record(&mut self) -> Result<Record<'_>, Error> {
        self.check_failed()?;
        let consumed = self.consumed;
        let failure = self.failure.as_deref_mut();
        match self.core.record::<F>(self.input) {
            Ok(mut record) => {
                record.rebase(consumed);
                Ok(record)
            }
            Err(error) => Err(line_fail_with(failure, consumed, error)),
        }
    }

    /// Step past the line without splitting it into fields. Returns the
    /// starting byte offset and physical line number.
    ///
    /// An index needs only this information per record. If the engine cannot
    /// frame a record directly, it parses the record in full and reports the
    /// exact same error and position as [`Self::record`].
    ///
    /// # Errors
    ///
    /// Returns a positioned error for malformed input or exceeded limits.
    #[cfg(any(test, feature = "index"))]
    #[inline]
    pub(crate) fn locate(mut self) -> Result<(usize, u64), Error> {
        self.check_failed()?;
        let (start, line) = self.core.locate_record::<F>(self.input).map_err(|error| self.fail(error))?;
        Ok((start.saturating_add(self.consumed), line))
    }

    /// Read the line into a reusable owned record.
    ///
    /// If a record must outlive the parser position, use this method to
    /// collect records, send one to another thread, or keep one across reads.
    /// Reuse one [`ByteRecord`] across the loop to avoid steady-state
    /// allocations. This method refills `output` in place when possible,
    /// though a refill may exchange its backing storage and does not guarantee
    /// capacity preservation.
    ///
    /// ```
    /// use coseva::ByteRecord;
    /// use coseva::config::ParseOptions;
    /// use coseva::format::Csv;
    /// use coseva::stream::adapters::SliceReader;
    ///
    /// let mut parser = SliceReader::<Csv>::new(b"city\nBoston\nDenver\n", ParseOptions::new())?;
    /// let mut record = ByteRecord::new();
    ///
    /// let mut line = parser
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected first record"))?;
    /// line.read_byte_record_into(&mut record)?;
    /// assert_eq!(record.get(0), Some(&b"Boston"[..]));
    ///
    /// let mut line = parser
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected second record"))?;
    /// line.read_byte_record_into(&mut record)?;
    /// assert_eq!(record.get(0), Some(&b"Denver"[..]));
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a positioned error for malformed input or exceeded limits.
    #[inline]
    pub fn read_byte_record_into(&mut self, output: &mut ByteRecord) -> Result<(), Error> {
        self.check_failed()?;
        self.core
            .read_byte_record_into::<F>(self.input, output)
            .map_err(|error| self.fail(error))?;
        // #[gamma::skip(cond.always_true, reason = "rebasing a byte range by zero is the identity operation")]
        if self.consumed != 0 {
            rebase_record(output, self.consumed);
        }
        Ok(())
    }

    /// Read the line into a reusable owned UTF-8 record.
    ///
    /// The same reuse rules as [`Self::read_byte_record_into`] apply. This
    /// method rejects fields that are not valid UTF-8, so [`TextRecord`] hands
    /// out `&str` directly.
    ///
    /// ```
    /// use coseva::TextRecord;
    /// use coseva::config::ParseOptions;
    /// use coseva::format::Csv;
    /// use coseva::stream::adapters::SliceReader;
    ///
    /// let mut parser = SliceReader::<Csv>::new("city\nKøbenhavn\n".as_bytes(), ParseOptions::new())?;
    /// let mut record = TextRecord::new();
    ///
    /// let mut line = parser
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected one record"))?;
    /// line.read_text_record_into(&mut record)?;
    /// assert_eq!(record.get(0), Some("København"));
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a parse error or the first invalid UTF-8 field.
    #[inline]
    pub fn read_text_record_into(&mut self, output: &mut TextRecord) -> Result<(), Error> {
        self.check_failed()?;
        self.core
            .read_text_record_into::<F>(self.input, output)
            .map_err(|error| self.fail(error))?;
        // #[gamma::skip(cond.always_true, reason = "rebasing a byte range by zero is the identity operation")]
        if self.consumed != 0 {
            output.rebase_location(self.consumed);
        }
        Ok(())
    }

    /// Decode the line into `T`, which can borrow fields from parser storage.
    ///
    /// Typed projection skips field conversion for omitted columns, while
    /// parsing and any required unescaping still materialize the full CSV
    /// record. Deriving [`CsvDecode`] as shown below requires the `derive`
    /// Cargo feature.
    ///
    /// ```
    /// use coseva::config::ParseOptions;
    /// # #[cfg(feature = "derive")] {
    /// use coseva::encoding::CsvDecode;
    /// use coseva::format::Csv;
    /// use coseva::stream::adapters::SliceReader;
    ///
    /// #[derive(CsvDecode)]
    /// struct City<'row> {
    ///     name: &'row str,
    ///     population: u64,
    /// }
    ///
    /// let mut parser =
    ///     SliceReader::<Csv>::new(b"name,population\nBoston,650706\n", ParseOptions::new())?;
    /// let mut line = parser
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected one record"))?;
    /// let city: City<'_> = line.decoded()?;
    /// assert_eq!(city.name, "Boston");
    /// assert_eq!(city.population, 650_706);
    /// # }
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a parse or typed conversion error.
    #[inline]
    pub fn decoded<'record, T>(&'record mut self) -> Result<T, Error>
    where
        T: CsvDecode<'record>,
    {
        self.check_failed()?;
        let consumed = self.consumed;
        let failure = self.failure.as_deref_mut();
        self.core
            .decoded::<_, F>(self.input)
            .map_err(|error| line_fail_with(failure, consumed, error))
    }

    /// Decode the line into a caller-owned value and reuse its allocations.
    ///
    /// Types deriving [`CsvDecode`] (which requires the `derive` Cargo
    /// feature) decode each field in place. Heap-bearing fields such as
    /// `String` and `Vec<u8>` overwrite existing buffers instead of allocating
    /// per record.
    ///
    /// ```
    /// use coseva::config::ParseOptions;
    /// # #[cfg(feature = "derive")] {
    /// use coseva::encoding::CsvDecode;
    /// use coseva::format::Csv;
    /// use coseva::stream::adapters::SliceReader;
    ///
    /// #[derive(CsvDecode, Default)]
    /// struct City {
    ///     name: String,
    ///     population: u64,
    /// }
    ///
    /// let mut parser = SliceReader::<Csv>::new(
    ///     b"name,population\nBoston,650706\nDenver,715522\n",
    ///     ParseOptions::new(),
    /// )?;
    /// let mut city = City::default();
    ///
    /// let mut line = parser
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected first record"))?;
    /// line.decode_into(&mut city)?;
    /// assert_eq!(city.name, "Boston");
    ///
    /// let mut line = parser
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected second record"))?;
    /// line.decode_into(&mut city)?;
    /// assert_eq!(city.name, "Denver");
    /// # }
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a parse or typed conversion error. If an error occurs, `output`
    /// stays in an unspecified but valid state. Decoding runs in declaration
    /// order and does not roll back earlier fields.
    #[inline]
    pub fn decode_into<T>(&mut self, output: &mut T) -> Result<(), Error>
    where
        T: CsvDecodeOwned,
    {
        self.check_failed()?;
        let consumed = self.consumed;
        let failure = self.failure.as_deref_mut();
        self.core
            .decode_into::<_, F>(self.input, output)
            .map_err(|error| line_fail_with(failure, consumed, error))
    }

    /// Deserialize the line with Serde into a value that can borrow from
    /// parser storage.
    ///
    /// The returned value can contain `&str` or `&[u8]` references into parser
    /// storage, so it cannot outlive the line.
    ///
    /// ```
    /// use coseva::config::ParseOptions;
    /// use coseva::format::Csv;
    /// use coseva::stream::adapters::SliceReader;
    ///
    /// #[derive(serde::Deserialize)]
    /// struct City<'row> {
    ///     name: &'row str,
    ///     population: u64,
    /// }
    ///
    /// let mut parser =
    ///     SliceReader::<Csv>::new(b"name,population\nBoston,650706\n", ParseOptions::new())?;
    /// let mut line = parser
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected one record"))?;
    /// let city: City<'_> = line.deserialized()?;
    /// assert_eq!(city.name, "Boston");
    /// assert_eq!(city.population, 650_706);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error when the record cannot be deserialized into `T`, or
    /// propagates a parse error from the underlying engine.
    #[cfg(any(test, feature = "serde"))]
    #[inline]
    pub fn deserialized<'record, T>(&'record mut self) -> Result<T, Error>
    where
        T: Deserialize<'record>,
    {
        self.check_failed()?;
        let consumed = self.consumed;
        let mut parse_failed = false;
        self.core
            .deserialized_line::<_, F>(self.input, Some(&mut parse_failed))
            .map_err(|error| {
                let rebased = rebase(error, consumed);
                if parse_failed && let Some(slot) = self.failure.as_deref_mut() {
                    return slot.get_or_insert(rebased).clone();
                }
                rebased
            })
    }
}

/// Convert a window-relative error into a stream-relative one.
///
/// Line numbers are already stream-absolute because the engine folded newlines
/// from every dropped prefix into its line base. A parser that never drops a
/// prefix passes zero, so this leaves the error unchanged.
fn rebase(mut error: Error, consumed: usize) -> Error {
    error.rebase_stream_window(consumed);
    error
}

/// Convert the window-relative extent of an owned record into a stream-relative
/// one.
#[inline]
pub(crate) fn rebase_record(record: &mut ByteRecord, consumed: usize) {
    let range = record.byte_range();
    let index = record.index();
    record.set_location(range.start.saturating_add(consumed)..range.end.saturating_add(consumed), index);
}

impl<F: CsvFormat> SliceReader<'_, F> {
    /// Advance to the next record and return a [`Line`] view for it.
    ///
    /// Returns `None` at end of input, and later calls continue to return
    /// `None`. Field parsing stays deferred until a view is requested on the
    /// lazy path, though configurations with comments or
    /// [`BlankRecords::Skip`](crate::config::BlankRecords::Skip) may parse
    /// eagerly while locating the next record.
    ///
    /// # Errors
    ///
    /// Returns a parse error from header discovery or replays an earlier
    /// failure.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "keeps steady-state SliceReader::next_line inline in caller record loops"
    )]
    pub fn next_line(&mut self) -> Result<Option<Line<'_, F>>, Error> {
        self.next_line_fast()
    }

    /// Advance to the next record matching `predicate` and return a [`Line`]
    /// view for it.
    ///
    /// Matches are evaluated against the logical parsed field value (after
    /// unescaping, trimming, and NULL recognition). When the raw bytes of a
    /// record prove it cannot match, the reader skips it without splitting
    /// fields, so rare matches cost very little. Returns `None` when no
    /// matching record remains. See [`Predicate`].
    ///
    /// # When it pays
    ///
    /// This optimization helps selective predicates, not all predicates.
    /// Rejecting a record costs one fifth to one half as much as parsing it.
    /// Accepting a record costs more than [`Self::next_line`] plus manual
    /// testing, because the filter locates the record first. In the measured
    /// slice benchmark workload (`benches/filter.rs`), the break-even point
    /// against a hand-written loop is roughly 65-75% selectivity; below that
    /// threshold pushdown wins, especially when matches are rare, while a
    /// predicate that matches nearly every record costs about `25%` more than
    /// not filtering.
    ///
    /// # Errors
    ///
    /// Returns a parse error from header discovery or from any scanned record,
    /// or replays an earlier failure. Skipping a record never suppresses its
    /// errors. A predicate naming a duplicate header returns
    /// [`ErrorKind::DuplicateHeader`](crate::ErrorKind::DuplicateHeader).
    ///
    /// ```
    /// use coseva::Predicate;
    /// use coseva::config::ParseOptions;
    /// use coseva::format::Csv;
    /// use coseva::stream::adapters::SliceReader;
    ///
    /// let predicate = Predicate::equals("city", "Boston");
    /// let mut parser = SliceReader::<Csv>::new(
    ///     b"city,pop\nBoston,650706\nLondon,8982000\n",
    ///     ParseOptions::new(),
    /// )?;
    /// let mut line = parser
    ///     .next_matching_line(&predicate)?
    ///     .ok_or_else(|| std::io::Error::other("expected a matching record"))?;
    /// assert_eq!(line.record()?.get(1), Some(&b"650706"[..]));
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    #[inline]
    pub fn next_matching_line(&mut self, predicate: &Predicate) -> Result<Option<Line<'_, F>>, Error> {
        self.next_line_view(Some(predicate))
    }
}

#[cfg(any(test, feature = "std"))]
impl<R: Read, F: CsvFormat> IoReader<R, F> {
    /// Advance to the next record and return a [`Line`] view for it.
    ///
    /// Returns `None` at end of input, and later calls continue to return
    /// `None`. Field parsing stays deferred until a view is requested on the
    /// lazy path, though configurations with comments or
    /// [`BlankRecords::Skip`](crate::config::BlankRecords::Skip) may parse
    /// eagerly while locating the next record.
    ///
    /// # Errors
    ///
    /// Returns an I/O, syntax, limit, or width error.
    #[inline]
    pub fn next_line(&mut self) -> Result<Option<Line<'_, F>>, Error> {
        self.next_line_view(None)
    }

    /// Advance to the next record matching `predicate` and return a [`Line`]
    /// view for it.
    ///
    /// Matches are evaluated against the logical parsed field value (after
    /// unescaping, trimming, and NULL recognition). When the raw bytes of a
    /// record prove it cannot match, the reader skips it without splitting
    /// fields, so rare matches cost very little. Returns `None` when no
    /// matching record remains. See [`Predicate`].
    ///
    /// # When it pays
    ///
    /// This optimization helps selective predicates, not all predicates.
    /// Rejecting a record avoids full field splitting, whereas accepting a
    /// record adds a pre-check compared with [`Self::next_line`] plus manual
    /// testing. Prefer pushdown when you expect to reject a large share of
    /// records; when nearly every record matches, filtering in your loop
    /// avoids the extra check.
    ///
    /// # Errors
    ///
    /// Returns an I/O, syntax, limit, or width error. A predicate naming a
    /// duplicate header returns
    /// [`ErrorKind::DuplicateHeader`](crate::ErrorKind::DuplicateHeader).
    #[inline]
    pub fn next_matching_line(&mut self, predicate: &Predicate) -> Result<Option<Line<'_, F>>, Error> {
        self.next_line_view(Some(predicate))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(any(test, feature = "std"))]
    use crate::config::{FormatOptions, ReadBom};
    use crate::config::{Headers, ParseOptions};
    use crate::error::{ErrorKind, Location};

    #[test]
    fn line_errors_rebase_offsets_and_preserve_the_first_failure() {
        let location = Location {
            byte: 3,
            line: 4,
            record: 2,
            field: 1,
        };
        let mut failure = None;
        let first = line_fail_with(Some(&mut failure), 10, Error::new(ErrorKind::UnexpectedQuote, location));
        assert_eq!(first.location().byte, 13);
        assert_eq!(first.location().line, 4);
        assert_eq!(first.location().field, 1);
        let second = line_fail_with(Some(&mut failure), 20, Error::new(ErrorKind::Decode, location));
        assert_eq!(second.kind(), ErrorKind::UnexpectedQuote);
        assert_eq!(second.location(), first.location());
        assert_eq!(failure.unwrap().location(), first.location());
        let unlatched = line_fail_with(None, 20, Error::new(ErrorKind::Decode, location));
        assert_eq!(unlatched.kind(), ErrorKind::Decode);
        assert_eq!(unlatched.location().byte, 23);
    }

    #[test]
    fn cor20_and_cor22_failed_line_rejects_reused_accesses_and_rematerialization() {
        let mut reader = SliceReader::<crate::format::Csv>::new(b"a,b\n", ParseOptions::new().headers(Headers::None)).expect("reader");
        let mut line = reader.next_line().expect("advance").expect("row");
        // Materialize first, then latch a failure on the reader slot.
        assert_eq!(line.record().expect("initial record").get(0), Some(&b"a"[..]));
        let latched = line.fail(Error::new(ErrorKind::Decode, Location::START));
        assert_eq!(latched.kind(), ErrorKind::Decode);
        assert_eq!(line.record().unwrap_err().kind(), ErrorKind::Decode);
        assert_eq!(
            line.read_byte_record_into(&mut ByteRecord::new()).unwrap_err().kind(),
            ErrorKind::Decode
        );
        assert_eq!(
            line.read_text_record_into(&mut TextRecord::new()).unwrap_err().kind(),
            ErrorKind::Decode
        );
        #[cfg(any(test, feature = "serde"))]
        assert_eq!(line.deserialized::<Vec<String>>().unwrap_err().kind(), ErrorKind::Decode);
    }

    #[test]
    fn owned_outputs_rebase_even_a_one_byte_consumed_prefix() {
        for consumed in [0, 1, 17] {
            let mut reader = SliceReader::<crate::format::Csv>::new(b"a,b\n", ParseOptions::new().headers(Headers::None)).expect("reader");
            let mut line = reader.next_line().expect("advance").expect("row");
            line.consumed = consumed;
            let mut bytes = ByteRecord::new();
            line.read_byte_record_into(&mut bytes).expect("byte record");
            assert_eq!(bytes.byte_range(), consumed..consumed + 4);
            let mut text = TextRecord::new();
            line.read_text_record_into(&mut text).expect("text record");
            assert_eq!(text.byte_range(), consumed..consumed + 4);
        }
    }

    #[test]
    fn decode_into_failure_rebases_the_exact_offset_and_latches_it() {
        struct Failing;
        impl<'record> crate::encoding::CsvDecode<'record> for Failing {
            fn csv_decode<R>(_record: &R) -> Result<Self, Error>
            where
                R: crate::encoding::DecodeRecord<'record> + ?Sized,
            {
                Err(Error::new(
                    ErrorKind::Decode,
                    Location {
                        byte: 2,
                        line: 1,
                        record: 0,
                        field: 0,
                    },
                ))
            }

            fn field_names() -> &'static [&'static str] {
                &["a"]
            }
        }

        for consumed in [0, 1, 17] {
            let mut reader = SliceReader::<crate::format::Csv>::new(b"abc\n", ParseOptions::new().headers(Headers::None)).expect("reader");
            let mut line = reader.next_line().expect("advance").expect("row");
            line.consumed = consumed;
            let error = line.decode_into(&mut Failing).expect_err("native decode error");
            assert_eq!(error.location().byte, consumed);
            assert_eq!(reader.failure().map(Error::location), Some(error.location()));
        }
    }

    #[cfg(any(test, feature = "std"))]
    #[test]
    fn line_rejects_bom_and_latches_failure() {
        let bom_data = b"\xEF\xBB\xBFa,b\n1,2\n";
        let mut reader = IoReader::with_options(
            &bom_data[..],
            FormatOptions::CSV.read_bom(ReadBom::Reject),
            ParseOptions::new().headers(Headers::None),
        )
        .unwrap();
        let err = reader.next_line().unwrap_err();
        assert_eq!(err.kind(), ErrorKind::RejectedBom);
        assert_eq!(reader.failure().map(Error::kind), Some(ErrorKind::RejectedBom));
    }

    #[cfg(any(test, feature = "std"))]
    #[test]
    fn line_decode_into_error_finishes_reader_and_latches_failure() {
        struct FailDecode;
        impl<'record> crate::encoding::CsvDecode<'record> for FailDecode {
            fn csv_decode<R>(_record: &R) -> Result<Self, Error>
            where
                R: crate::encoding::DecodeRecord<'record> + ?Sized,
            {
                Err(Error::detailed(ErrorKind::Decode, "decode error"))
            }
            fn field_names() -> &'static [&'static str] {
                &["a"]
            }
        }

        let data = b"not_a_num\n";
        let mut reader_num = IoReader::with_options(&data[..], FormatOptions::CSV, ParseOptions::new().headers(Headers::None)).unwrap();
        let mut line = reader_num.next_line().unwrap().unwrap();
        let mut fail_val = FailDecode;
        assert!(line.decode_into(&mut fail_val).is_err());
        assert!(reader_num.is_done());
        assert_eq!(reader_num.failure().map(Error::kind), Some(ErrorKind::Decode));
    }

    #[test]
    fn line_preserves_auto_traits_independent_of_format_parameter() {
        const fn assert_send_sync_unpin<T: Send + Sync + Unpin>() {}

        fn holders<F>() {
            let _: Option<Line<'_, F>> = None;
        }

        holders::<()>();
        assert_send_sync_unpin::<Line<'_>>();
        assert_send_sync_unpin::<Line<'_, std::rc::Rc<()>>>();
    }

    #[test]
    fn rebasing_changes_only_the_window_relative_byte_and_record() {
        let error = Error::new(
            ErrorKind::UnexpectedQuote,
            Location {
                byte: 3,
                line: 4,
                record: 9,
                field: 2,
            },
        );
        let rebased = rebase(error, 11);
        assert_eq!(
            rebased.location(),
            Location {
                byte: 14,
                line: 4,
                record: 9,
                field: 2,
            }
        );
    }

    #[test]
    fn a_borrowed_byte_reader_chunk_yields_each_record() {
        let mut reader =
            crate::stream::ByteReader::<crate::format::Csv>::new(ParseOptions::new().headers(Headers::None)).expect("valid options");
        let mut items = reader.push(b"a,b\nc,d\n").expect("push");
        assert!(items.borrowed());

        let mut first = items.next_line().expect("advance").expect("first");
        assert_eq!(first.record().expect("record").get(0), Some(&b"a"[..]));
        let mut second = items.next_line().expect("advance").expect("second");
        assert_eq!(second.record().expect("record").get(0), Some(&b"c"[..]));
        assert!(items.next_line().expect("advance").is_none());
    }

    #[test]
    fn line_debug_summarizes_metadata_without_dumping_raw_bytes() {
        let mut reader =
            SliceReader::<crate::format::Csv>::new(b"secret_payload,2\n", ParseOptions::new().headers(Headers::None)).expect("reader");
        let line = reader.next_line().expect("advance").expect("row");
        let formatted = format!("{line:?}");
        assert!(formatted.contains("Line"), "{formatted}");
        assert!(formatted.contains("position:"), "{formatted}");
        assert!(formatted.contains("input_len: 17"), "{formatted}");
        assert!(!formatted.contains("secret_payload"), "{formatted}");
    }
}
