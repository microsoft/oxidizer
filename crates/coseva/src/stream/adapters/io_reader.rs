// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Streaming CSV reader over any [`std::io::Read`] source.

use core::ops::ControlFlow;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use crate::config::{FormatOptions, ParseOptions, ParserSettings};
use crate::encoding::DecodeSink;
use crate::engine::{Advance, FieldAliases, TypedMapping};
use crate::filter::ColumnKind;
use crate::format::{CsvFormat, Dynamic, StaticFormat, validated};
use crate::line::LineSource;
use crate::reclaim::should_reclaim;
use crate::stream::stream_core::{StreamCore, rebase};
use crate::{ByteRecord, Error, ErrorKind, Line, Location, Predicate, TextRecord};

/// Streaming CSV reader over any [`Read`] source.
///
/// `IoReader` wraps a [`Read`] implementation and drives the same streaming
/// core as [`crate::stream::ByteReader`]. It refills a reusable rolling window
/// on demand. Once a fatal error occurs, that error is returned once and later
/// reads return [`ErrorKind::ParserFailed`] until a successful [`Self::seek`],
/// [`Self::seek_raw`], or [`Self::rewind`] clears the failure; call
/// [`Self::failure`] to inspect the original root cause. If a recovery seek
/// fails, it reports its own I/O error without replacing the original cause.
///
/// ```
/// use std::io::Cursor;
///
/// use coseva::config::ParseOptions;
/// use coseva::format::Csv;
/// use coseva::stream::adapters::IoReader;
///
/// let input = Cursor::new(&b"city,population\nBoston,650706\nDenver,715522\n"[..]);
/// let mut reader = IoReader::<_, Csv>::new(input, ParseOptions::new())?;
/// let mut cities = Vec::new();
/// while let Some(mut line) = reader.next_line()? {
///     cities.push(line.record()?.get_str(0)?.unwrap_or_default().to_owned());
/// }
/// assert_eq!(cities, ["Boston", "Denver"]);
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
pub struct IoReader<R, F = Dynamic> {
    input: R,
    stream: StreamCore<F>,
    window: Vec<u8>,
    filled: usize,
    read_size: usize,
    eof: bool,
}

impl<R, F> core::fmt::Debug for IoReader<R, F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("IoReader")
            .field("buffered_bytes", &self.filled)
            .field("read_size", &self.read_size)
            .field("eof", &self.eof)
            .field("failed", &self.stream.is_failed())
            .finish_non_exhaustive()
    }
}

impl<R: Read> IoReader<R, Dynamic> {
    /// Create a streaming reader for an explicit format and parse configuration.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::Configuration`] when `format` or `options` is
    /// invalid.
    pub fn with_options(input: R, format: FormatOptions, options: ParseOptions) -> Result<Self, Error> {
        Self::build(input, format, options)
    }
}

impl<R: Read, F: StaticFormat> IoReader<R, F> {
    /// Create a streaming reader specialized for the compile-time format `F`.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::Configuration`] when `options` is invalid.
    pub fn new(input: R, options: ParseOptions) -> Result<Self, Error> {
        Self::build(input, validated::<F>(), options)
    }
}

impl<R: Read, F: CsvFormat> IoReader<R, F> {
    fn build(input: R, format: FormatOptions, options: ParseOptions) -> Result<Self, Error> {
        let settings = options.into_settings(format)?;
        Self::from_settings(input, settings)
    }

    fn from_settings(input: R, settings: ParserSettings) -> Result<Self, Error> {
        let read_size = settings.buffer_capacity.get();
        let mut window = Vec::new();
        window
            .try_reserve_exact(read_size)
            .map_err(|_reserve_error| Error::detailed(ErrorKind::Configuration, "buffer capacity exceeds available memory"))?;
        window.resize(read_size, 0);
        Ok(Self {
            input,
            stream: StreamCore::new(settings),
            window,
            filled: 0,
            read_size,
            eof: false,
        })
    }

    #[cfg(test)]
    pub(super) fn window_capacity(&self) -> usize {
        self.window.capacity()
    }

    /// Read the next byte record directly into `output` and reuse its storage.
    ///
    /// Returns `Ok(true)` after reading a record, and `Ok(false)` at EOF.
    ///
    /// # Errors
    ///
    /// Returns an I/O, syntax, limit, width, or BOM error.
    pub fn read_byte_record_into(&mut self, output: &mut ByteRecord) -> Result<bool, Error> {
        loop {
            match self.stream.step_read_byte_record(&self.window[..self.filled], self.eof, output)? {
                Advance::Record => return Ok(true),
                Advance::Done => return Ok(false),
                Advance::NeedMore => self.refill()?,
            }
        }
    }

    /// Read the next UTF-8 text record directly into `output` and reuse its
    /// storage.
    ///
    /// Returns `Ok(true)` after reading a record, and `Ok(false)` at EOF.
    ///
    /// # Errors
    ///
    /// Returns an I/O, syntax, UTF-8, limit, width, or BOM error.
    pub fn read_text_record_into(&mut self, output: &mut TextRecord) -> Result<bool, Error> {
        loop {
            match self.stream.step_read_text_record(&self.window[..self.filled], self.eof, output)? {
                Advance::Record => return Ok(true),
                Advance::Done => return Ok(false),
                Advance::NeedMore => self.refill()?,
            }
        }
    }

    fn advance(&mut self) -> Result<bool, Error> {
        loop {
            match self.stream.step_advance(&self.window[..self.filled], self.eof, true)? {
                Advance::Record => return Ok(true),
                Advance::Done => return Ok(false),
                Advance::NeedMore => {
                    if self.filled >= self.read_size {
                        self.stream.core.release_positioned_record();
                    }
                    self.refill()?;
                }
            }
        }
    }

    fn advance_with_filter(&mut self, predicate: &Predicate) -> Result<bool, Error> {
        self.stream.check_failed()?;
        let column = match predicate.column().kind() {
            ColumnKind::Index(index) => {
                self.ensure_headers()?;
                *index
            }
            ColumnKind::Name(name) => {
                self.ensure_headers()?;
                let consumed = self.stream.consumed;
                // Header discovery already consumed and owned the header record.
                match self
                    .stream
                    .core
                    .named_filter_column(&[], name.as_bytes())
                    .map_err(|error| rebase(error, consumed))?
                {
                    Some(column) => column,
                    None => return Ok(false),
                }
            }
        };

        let literal = self.stream.core.skip_literal_for::<F>(predicate);
        loop {
            if let Some(literal) = literal {
                self.stream.skip_to_candidate(&self.window[..self.filled], literal);
            }
            if !self.advance()? {
                return Ok(false);
            }
            if self.stream.matches_current(&self.window[..self.filled], predicate, column)? {
                return Ok(true);
            }
        }
    }

    /// Return the configured or discovered headers.
    ///
    /// # Errors
    ///
    /// Returns an I/O or parse error while discovering first-record headers.
    pub fn headers(&mut self) -> Result<Option<&ByteRecord>, Error> {
        self.ensure_headers()?;
        Ok(self.stream.core.header_record())
    }

    /// Resolve the first column carrying the requested header name.
    ///
    /// # Errors
    ///
    /// Returns an error while discovering first-record headers.
    #[expect(
        clippy::missing_panics_doc,
        reason = "the `expect` cannot fire: `ensure_headers` returned `Ok`, so headers are settled"
    )]
    pub fn header_index(&mut self, name: impl AsRef<[u8]>) -> Result<Option<usize>, Error> {
        self.ensure_headers()?;
        Ok(self
            .stream
            .core
            .header_index(&[], name)
            .expect("headers were initialized by ensure_headers"))
    }

    /// Resolve every duplicate header with the requested name.
    ///
    /// # Errors
    ///
    /// Returns an error while discovering first-record headers.
    pub fn header_indices(&mut self, name: impl AsRef<[u8]>) -> Result<&[usize], Error> {
        self.ensure_headers()?;
        Ok(self.stream.core.settled_header_indices(name))
    }

    /// Return the first fatal error that stopped this reader, if any.
    #[must_use]
    #[inline]
    pub const fn failure(&self) -> Option<&Error> {
        self.stream.failure()
    }

    /// Whether this reader uses discovered or caller-provided headers.
    #[must_use]
    #[inline]
    pub fn has_headers(&self) -> bool {
        self.stream.core.has_headers()
    }

    /// Replace the header record without consuming input.
    #[inline]
    pub fn set_headers(&mut self, headers: ByteRecord) {
        self.stream.set_headers(headers);
    }

    /// Current stream-absolute position.
    #[must_use]
    #[inline]
    pub fn location(&self) -> Location {
        self.stream.location(&self.window[..self.filled])
    }

    /// Return `true` when parsing reaches EOF or stops after an error.
    #[must_use]
    #[inline]
    pub const fn is_done(&self) -> bool {
        self.stream.is_done()
    }

    /// Return a shared borrow of the underlying input.
    #[must_use]
    #[inline]
    pub const fn get_ref(&self) -> &R {
        &self.input
    }

    /// Borrow the underlying input exclusively.
    ///
    /// The caller must not read from it directly.
    #[inline]
    pub const fn get_mut(&mut self) -> &mut R {
        &mut self.input
    }

    /// Consume the reader and return its underlying input.
    ///
    /// Any unread bytes buffered in the internal rolling window are discarded,
    /// and the underlying input is returned at its current stream position
    /// without repositioning.
    #[must_use]
    #[inline]
    pub fn into_inner(self) -> R {
        self.input
    }

    #[cfg(all(test, any(test, feature = "index")))]
    pub(crate) fn line_for_offset(&self, byte: usize) -> u64 {
        self.stream
            .core
            .line_for_offset(&self.window[..self.filled], byte.saturating_sub(self.stream.consumed))
    }

    fn ensure_headers(&mut self) -> Result<(), Error> {
        if self.stream.headers_resolved {
            return self.stream.check_failed();
        }
        loop {
            // #[gamma::skip(cond.always_false, tag = "timeout", reason = "forcing step_headers false keeps refilling and never exits the header loop once EOF is reached")]
            if self.stream.step_headers(&self.window[..self.filled], self.eof)? {
                return Ok(());
            }
            self.refill()?;
        }
    }

    fn resolve_optional_typed_mapping(&mut self, names: &'static [&'static str], aliases: FieldAliases) -> Result<TypedMapping, Error> {
        self.ensure_headers()?;
        self.stream
            .resolve_optional_typed_mapping(&self.window[..self.filled], names, aliases)
    }

    fn decode_with_mapping<'record, S>(&'record mut self, mapping: &TypedMapping, sink: S) -> Result<S::Output, Error>
    where
        S: DecodeSink<'record>,
    {
        self.stream.check_failed()?;
        let consumed = self.stream.consumed;
        let filled = self.filled;
        let core = &mut self.stream.core;
        let failure = &mut self.stream.failure;
        core.decode_with_mapping::<_, F>(&self.window[..filled], mapping, sink)
            .map_err(|error| failure.get_or_insert(rebase(error, consumed)).clone())
    }

    fn compact(&mut self) {
        let anchor = self.stream.core.io_window_anchor();
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "at anchor zero Engine::shift_window returns without work; copying a range onto itself and retaining filled changes no bytes, positions, allocations or I/O")]
        if anchor == 0 {
            return;
        }
        self.stream.shift_window(&self.window[..self.filled], anchor);
        let remaining = self.filled - anchor;
        // #[gamma::skip(cond.always_true, relational.gt_to_ge, reason = "when remaining is zero, anchor equals filled and copy_within copies a valid empty range")]
        if remaining > 0 {
            self.window.copy_within(anchor..self.filled, 0);
        }
        self.filled = remaining;
    }

    #[cold]
    // #[gamma::skip(fn_value.ok, reason = "interrupted campaign: timeout or out of memory")]
    fn refill(&mut self) -> Result<(), Error> {
        // #[gamma::skip(cond.always_true, cond.negate, tag = "timeout", reason = "skipping refills before EOF or refilling after EOF leaves callers looping on NeedMore without progress")]
        if self.eof {
            return Ok(());
        }
        self.compact();
        let keep = self.read_size.saturating_add(self.filled);
        if should_reclaim(self.window.capacity(), keep) {
            self.window.truncate(self.filled);
            self.window.shrink_to(keep);
            self.stream.core.reclaim_scratch();
        }
        let read_size = self.read_size;
        if self.window.len() - self.filled < read_size.div_ceil(2) {
            let want = self.filled.saturating_add(read_size);
            self.window.resize(want, 0);
        }
        let room = self.window.len() - self.filled;
        loop {
            match self.input.read(&mut self.window[self.filled..]) {
                Ok(0) => {
                    // #[gamma::skip(literal.bool_flip, stmt.delete_assign, tag = "timeout", reason = "failing to record EOF keeps callers retrying refill against an exhausted source forever")]
                    self.eof = true;
                    return Ok(());
                }
                Ok(read) if read <= room => {
                    if self.stream.consumed.checked_add(self.filled + read).is_none() {
                        let location = self.location();
                        return Err(self.stream.fail(Error::new(ErrorKind::LocationOverflow, location)));
                    }
                    self.filled += read;
                    return Ok(());
                }
                Ok(_) => {
                    let location = self.location();
                    // #[gamma::skip(result.err_to_ok, tag = "timeout", reason = "returning Ok on an overreporting Read skips advancing filled and leaves callers spinning on NeedMore")]
                    return Err(self.stream.fail(Error::io(
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            "Read implementation returned more bytes than the buffer holds",
                        ),
                        location,
                    )));
                }
                // #[gamma::skip(match_guard.always_true, tag = "timeout", reason = "treating every Read error as Interrupted turns permanent I/O errors into an infinite retry loop")]
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => {
                    let location = self.location();
                    // #[gamma::skip(result.err_to_ok, tag = "timeout", reason = "swallowing a Read error as Ok returns without filling the window and leaves callers spinning")]
                    return Err(self.stream.fail(Error::io(error, location)));
                }
            }
        }
    }

    fn current_line(&mut self) -> Line<'_, F> {
        self.stream.line(&self.window[..self.filled])
    }
}

#[cfg(any(test, feature = "index"))]
impl<R: Read, F: CsvFormat> IoReader<R, F> {
    pub(crate) fn set_start_location(&mut self, location: Location) {
        self.filled = 0;
        self.eof = false;
        self.stream.reset_stream_position(location);
    }
}

impl<R: Read + Seek, F: CsvFormat> IoReader<R, F> {
    /// Seek to a previously observed record boundary.
    ///
    /// Seeking keeps discovered or provided headers and the established
    /// first-record field count. A successful seek clears EOF and any earlier
    /// parse or I/O failure. `location.field` must be zero.
    ///
    /// `seek` uses [`SeekFrom::Start`] and requires an absolute [`Location::byte`].
    /// Initially, byte offsets are relative to where the reader began reading.
    /// If the source started at a nonzero position, see the [`Self::seek_raw`]
    /// example for converting a saved bookmark to an absolute position.
    ///
    /// # Errors
    ///
    /// Returns an error if initial header or field-width discovery fails, or if
    /// `location.field` is nonzero. Also returns an error if the underlying
    /// seek or header re-read fails.
    pub fn seek(&mut self, location: Location) -> Result<(), Error> {
        if location.field != 0 {
            return Err(Error::detailed(
                ErrorKind::Configuration,
                "CSV seek positions must identify a record boundary with field 0",
            )
            .with_field_index(location.field)
            .at(location));
        }
        self.prepare_seek_state()?;
        let previous = self.location();
        let offset = location.byte as u64;
        let actual = self
            .input
            .seek(SeekFrom::Start(offset))
            .map_err(|error| self.fail_seek(Error::io(error, previous)))?;
        if actual != offset {
            let err = Error::io(
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Seek implementation returned an unexpected absolute location",
                ),
                previous,
            );
            return Err(self.fail_seek(err));
        }
        self.restart_at(location)
    }

    /// Reposition to an indexed record boundary, reusing the retained rolling
    /// window when no ordinary seek state work is pending and `location` lies
    /// within the currently buffered bytes.
    #[cfg(any(test, feature = "index"))]
    pub(crate) fn seek_bound(&mut self, location: Location) -> Result<(), Error> {
        let state_ready = location.field == 0
            && !self.stream.is_failed()
            && self.stream.headers_resolved
            && self.stream.bom_resolved
            && (location.byte != 0 || self.stream.preserves_bom())
            && !self.stream.core.needs_first_record_width()
            && !self.stream.core.rediscover_headers_from(location.byte);
        let within_window = location.byte >= self.stream.consumed && location.byte < self.stream.consumed + self.filled;
        if state_ready && within_window {
            self.stream.done = false;
            self.stream.filter_scanned_to = 0;
            self.stream.filter_backoff = 0;
            self.stream
                .core
                .seek_within_window(location.byte - self.stream.consumed, location.line, location.record);
            return Ok(());
        }
        self.seek(location)
    }

    /// Perform a raw seek and restore the supplied logical record location.
    ///
    /// The absolute position reached by `seek_from` must equal `location.byte`.
    /// If reading started after a prefix, add its length to the original
    /// bookmark's byte offset, leaving the line and record unchanged. After
    /// the seek, reported byte offsets are absolute and can be passed directly
    /// to [`Self::seek`] without adding the prefix again.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[cfg(not(feature = "std"))] fn main() {}
    /// # #[cfg(feature = "std")]
    /// # fn main() -> Result<(), coseva::Error> {
    /// use std::io::{Cursor, SeekFrom};
    ///
    /// use coseva::ByteRecord;
    /// use coseva::config::{Headers, ParseOptions};
    /// use coseva::format::Csv;
    /// use coseva::stream::adapters::IoReader;
    ///
    /// let prefix = b"prefix:".len();
    /// let mut input = Cursor::new(b"prefix:first\nsecond\n");
    /// input.set_position(prefix as u64);
    /// let mut reader = IoReader::<_, Csv>::new(input, ParseOptions::new().headers(Headers::None))?;
    /// let mut row = ByteRecord::new();
    /// assert!(reader.read_byte_record_into(&mut row)?);
    /// let mut bookmark = reader.location();
    /// assert_eq!(bookmark.byte, b"first\n".len());
    /// assert!(reader.read_byte_record_into(&mut row)?);
    ///
    /// bookmark.byte += prefix;
    /// reader.seek_raw(SeekFrom::Start(bookmark.byte as u64), bookmark)?;
    /// assert_eq!(reader.location(), bookmark);
    /// assert!(reader.read_byte_record_into(&mut row)?);
    /// assert_eq!(row.get(0), Some(b"second".as_slice()));
    /// let next = reader.location();
    /// assert_eq!((next.line, next.record), (3, 2));
    /// assert_eq!(next.byte, b"prefix:first\nsecond\n".len());
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if initial header or field-width discovery fails, or if
    /// location metadata is inconsistent. Also returns an error if the
    /// underlying seek or header re-read fails.
    pub fn seek_raw(&mut self, seek_from: SeekFrom, location: Location) -> Result<(), Error> {
        if location.field != 0 {
            return Err(Error::detailed(
                ErrorKind::Configuration,
                "CSV seek positions must identify a record boundary with field 0",
            )
            .with_field_index(location.field)
            .at(location));
        }
        self.prepare_seek_state()?;
        let previous = self.location();
        let actual = self
            .input
            .seek(seek_from)
            .map_err(|error| self.fail_seek(Error::io(error, previous)))?;
        if actual != location.byte as u64 {
            let err = Error::io(
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    alloc::format!(
                        "raw seek reached byte {actual}, but location metadata specified byte {}",
                        location.byte
                    ),
                ),
                previous,
            );
            return Err(self.fail_seek(err));
        }
        self.restart_at(location)
    }

    /// Rewind to byte zero and reapply the configured header policy.
    ///
    /// # Errors
    ///
    /// Returns an error when the underlying input cannot seek to byte zero.
    pub fn rewind(&mut self) -> Result<(), Error> {
        let previous = self.location();
        let actual = self
            .input
            .seek(SeekFrom::Start(0))
            .map_err(|error| self.fail_seek(Error::io(error, previous)))?;
        if actual != 0 {
            let err = Error::io(
                io::Error::new(io::ErrorKind::InvalidData, "Seek implementation did not rewind to byte zero"),
                previous,
            );
            return Err(self.fail_seek(err));
        }
        self.filled = 0;
        self.eof = false;
        self.stream.reset_stream_position(Location::START);
        self.stream.core.reset_headers();
        self.stream.headers_resolved = !self.stream.discovers_headers;
        Ok(())
    }

    fn fail_seek(&mut self, error: Error) -> Error {
        if self.stream.is_failed() { error } else { self.stream.fail(error) }
    }

    fn prepare_seek_state(&mut self) -> Result<(), Error> {
        if self.stream.is_failed() {
            if self.stream.headers_resolved && !self.stream.core.needs_first_record_width() {
                return Ok(());
            }
            return self.stream.check_failed();
        }
        self.ensure_headers()?;
        if !self.stream.core.needs_first_record_width() {
            return Ok(());
        }
        if self.advance()? {
            let mut record = ByteRecord::new();
            let consumed = self.stream.consumed;
            let window = &self.window[..self.filled];
            self.stream
                .core
                .read_byte_record_into::<F>(window, &mut record)
                .map_err(|error| self.stream.fail(rebase(error, consumed)))?;
        }
        Ok(())
    }

    fn restart_at(&mut self, location: Location) -> Result<(), Error> {
        self.filled = 0;
        self.eof = false;
        self.stream.reset_stream_position(location);
        if self.stream.core.rediscover_headers_from(location.byte) {
            self.ensure_headers()?;
        }
        Ok(())
    }
}

impl IoReader<File, Dynamic> {
    /// Open a file for an explicit format and parse configuration.
    ///
    /// # Errors
    ///
    /// Returns an error when opening the file fails or the configuration is
    /// invalid.
    pub fn from_path(path: impl AsRef<Path>, format: FormatOptions, options: ParseOptions) -> Result<Self, Error> {
        let settings = options.into_settings(format)?;
        let file = File::open(path).map_err(Error::io_at_start)?;
        Self::from_settings(file, settings)
    }
}

impl<F: StaticFormat> IoReader<File, F> {
    /// Open a file specialized for compile-time format `F`.
    ///
    /// # Errors
    ///
    /// Returns an error when opening the file fails or the configuration is
    /// invalid.
    pub fn new_path(path: impl AsRef<Path>, options: ParseOptions) -> Result<Self, Error> {
        let settings = options.into_settings(validated::<F>())?;
        let file = File::open(path).map_err(Error::io_at_start)?;
        Self::from_settings(file, settings)
    }
}

impl<R: Read, F: CsvFormat> LineSource for IoReader<R, F> {
    type Format = F;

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

    fn line_view(&mut self) -> Line<'_, F> {
        self.current_line()
    }

    fn resolve_typed_mapping(&mut self, names: &'static [&'static str], aliases: FieldAliases) -> Result<TypedMapping, Error> {
        self.resolve_optional_typed_mapping(names, aliases)
    }

    fn decode_through<'record, S>(&'record mut self, mapping: &TypedMapping, sink: S) -> Result<S::Output, Error>
    where
        S: DecodeSink<'record>,
    {
        self.decode_with_mapping(mapping, sink)
    }
}

#[cfg(test)]
mod remediation_tests;
