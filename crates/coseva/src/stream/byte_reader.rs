// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Sans-I/O chunked CSV reader.
//!
//! [`ByteReader`] consumes caller-supplied byte chunks without holding an I/O
//! source. Each [`ByteReader::push`] call returns a [`ReaderItems`] operation.
//! Drain it through `Ok(None)`, `Ok(false)`, or a fatal error. Dropping an
//! unfinished operation cancels the reader with [`ErrorKind::Cancelled`].
//! [`ByteReader::finish`] consumes the reader and returns a final
//! [`ReaderItems`] operation that flushes any trailing record at EOF.

#[cfg(not(any(test, feature = "std")))]
use alloc::boxed::Box;
#[cfg(not(any(test, feature = "std")))]
use alloc::vec::Vec;
use core::mem;
use core::num::NonZeroUsize;

use coseva_unsafe::bytes;

use crate::config::{FormatOptions, ParseOptions, ParserSettings};
use crate::engine::{Advance, Engine};
use crate::filter::ColumnKind;
use crate::format::{CsvFormat, Dynamic, StaticFormat, validated};
use crate::search::find1;
use crate::stream::stream_core::{StreamCore, rebase};
use crate::{ByteRecord, Error, ErrorKind, Line, Location, Predicate, TextRecord};

/// Initial absorption stride when assembling a record across chunk boundaries.
const ABSORB_STRIDE: usize = 64;

/// Maximum spare capacity retained in the boundary window after settling a chunk.
///
/// Bounding retained slack limits idle memory kept after an outlier chunk
/// without forcing repeated reallocations when small partial records cross
/// chunk boundaries. This is a tunable heuristic rather than an external
/// contract.
const MAX_RETAINED_SLACK: usize = 64 * 1024;

/// What one absorption step into `window` accomplished.
enum Absorbed {
    /// No chunk bytes remained to absorb.
    Drained,
    /// Bytes up to a record terminator or the window bound were copied.
    Boundary,
    /// The entire remaining chunk contained no record terminator.
    Interior,
}

/// Sans-I/O chunked CSV reader.
///
/// Feed bytes one chunk at a time with [`Self::push`] and drain every returned
/// [`ReaderItems`] operation through `None`. When you reach the end of the
/// byte stream, call [`Self::finish`] to consume the reader and drain any
/// final unterminated record.
///
/// The reader reads whole records inside a pushed chunk directly from caller
/// memory without copying. It buffers only records split across a chunk
/// boundary. [`Limits::max_record_bytes`](crate::config::Limits::max_record_bytes)
/// bounds that buffer.
///
/// If you drop a [`ReaderItems`] operation before `Ok(None)`, `Ok(false)`, or
/// a fatal error, the reader cancels with [`ErrorKind::Cancelled`]. A
/// recoverable [`ErrorKind::DuplicateHeader`] error from
/// [`ReaderItems::next_matching_line`] leaves the operation active. The reader
/// records its first fatal error. Once that error is returned, [`Self::failure`]
/// retains the original root cause and every later call returns
/// [`ErrorKind::ParserFailed`] until you call [`Self::reset`] or
/// [`Self::seek_to`].
///
/// `finish` takes `self` by value, so the compiler rejects pushes after
/// [`Self::finish`]:
///
/// ```compile_fail
/// use coseva::config::ParseOptions;
/// use coseva::format::Csv;
/// use coseva::stream::ByteReader;
///
/// let mut reader = ByteReader::<Csv>::new(ParseOptions::new()).unwrap();
/// let _done = reader.finish().unwrap();
/// let _again = reader.push(b"a,b\n");
/// ```
///
/// # Examples
///
/// ```
/// use coseva::config::ParseOptions;
/// use coseva::format::Csv;
/// use coseva::stream::ByteReader;
///
/// let mut reader = ByteReader::<Csv>::new(ParseOptions::new())?;
/// let mut rows = Vec::new();
///
/// for chunk in [b"city,pop\nBos".as_slice(), b"ton,650706\nDenver,715522"] {
///     let mut items = reader.push(chunk)?;
///     while let Some(mut line) = items.next_line()? {
///         rows.push(line.record()?.get_str(0)?.unwrap_or_default().to_owned());
///     }
/// }
///
/// let mut tail = reader.finish()?;
/// while let Some(mut line) = tail.next_line()? {
///     rows.push(line.record()?.get_str(0)?.unwrap_or_default().to_owned());
/// }
/// assert_eq!(rows, ["Boston", "Denver"]);
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
pub struct ByteReader<F = Dynamic> {
    stream: StreamCore<F>,
    /// Retained bytes of an incomplete record straddling a chunk boundary.
    window: Vec<u8>,
    /// Length of `window` where the engine already reported `NeedMore` at
    /// offset zero, or `None` when no refusal is cached. This avoids
    /// re-parsing until new bytes arrive.
    need_more_len: Option<NonZeroUsize>,
    /// Guard detecting a forgotten [`ReaderItems`] operation.
    active: bool,
    /// Whether [`Self::finish`] marked the stream at EOF.
    finished: bool,
    #[cfg(test)]
    boundary_work: (usize, usize),
}

impl<F> core::fmt::Debug for ByteReader<F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ByteReader")
            .field("buffered_bytes", &self.window.len())
            .field("active", &self.active)
            .field("finished", &self.finished)
            .field("failed", &self.stream.is_failed())
            .finish_non_exhaustive()
    }
}

impl Default for ByteReader<Dynamic> {
    fn default() -> Self {
        let settings = ParseOptions::new()
            .into_settings(FormatOptions::CSV)
            .expect("default CSV options are valid");
        Self::from_settings(settings)
    }
}

impl ByteReader<Dynamic> {
    /// Create a chunked reader for an explicit format and parse configuration.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::Configuration`] when `format` or `options`
    /// is invalid.
    pub fn with_options(format: FormatOptions, options: ParseOptions) -> Result<Self, Error> {
        let settings = options.into_settings(format)?;
        Ok(Self::from_settings(settings))
    }
}

impl<F: StaticFormat> ByteReader<F> {
    /// Create a chunked reader specialized for compile-time format `F`.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::Configuration`] when `options` is invalid.
    pub fn new(options: ParseOptions) -> Result<Self, Error> {
        let settings = options.into_settings(validated::<F>())?;
        Ok(Self::from_settings(settings))
    }
}

impl<F: CsvFormat> ByteReader<F> {
    fn from_settings(settings: ParserSettings) -> Self {
        Self {
            stream: StreamCore::new(settings),
            window: Vec::new(),
            need_more_len: None,
            active: false,
            finished: false,
            #[cfg(test)]
            boundary_work: (0, 0),
        }
    }

    /// Return saturating byte counts searched and copied while assembling chunk boundaries.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn boundary_work(&self) -> (usize, usize) {
        self.boundary_work
    }

    /// Supply the next chunk of input bytes.
    ///
    /// Returns a [`ReaderItems`] operation that drains every complete record
    /// in the chunk. Drain it through `Ok(None)`, `Ok(false)`, or a fatal
    /// error before dropping it; dropping an unfinished operation cancels the
    /// reader with [`ErrorKind::Cancelled`]. A recoverable
    /// [`ErrorKind::DuplicateHeader`] error leaves the operation active.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::Cancelled`] once if an earlier operation was dropped
    /// before draining, or [`ErrorKind::ParserFailed`] on subsequent calls after
    /// any failure (call [`Self::failure`] to inspect the original root cause).
    pub fn push<B: AsRef<[u8]>>(&mut self, bytes: B) -> Result<ReaderItems<'_, B, F>, Error> {
        if self.active {
            self.stream.cancel(&self.window);
        }
        self.stream.check_failed()?;
        self.active = true;
        let borrowed = self.window.is_empty();
        // check_failed above already establishes the failure guard.
        let direct_text = borrowed && self.stream.headers_resolved && self.stream.bom_resolved;
        Ok(ReaderItems {
            session: Session::Borrowed(self),
            bytes,
            absorbed: 0,
            stride: 0,
            borrowed,
            direct_text,
            finalizing: false,
            done: false,
        })
    }

    /// Declare end of input and consume the reader.
    ///
    /// Returns a final [`ReaderItems`] operation that drains any trailing
    /// record buffered from earlier chunks.
    ///
    /// Pushing additional bytes after `finish` fails to compile because
    /// `finish` takes `self` by value:
    ///
    /// ```compile_fail,E0382
    /// use coseva::stream::ByteReader;
    ///
    /// let mut reader = ByteReader::default();
    /// let _tail = reader.finish().unwrap();
    /// let _again = reader.push(b"extra\n");
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::Cancelled`] once if an earlier operation was dropped
    /// before draining, or [`ErrorKind::ParserFailed`] on subsequent calls after
    /// any failure (call [`Self::failure`] to inspect the original root cause).
    pub fn finish<'a>(mut self) -> Result<ReaderItems<'a, [u8; 0], F>, Error>
    where
        F: 'a,
    {
        if self.active {
            self.stream.cancel(&self.window);
        }
        self.stream.check_failed()?;
        self.finished = true;
        self.active = true;
        Ok(ReaderItems {
            session: Session::Owned(Box::new(self)),
            bytes: [],
            absorbed: 0,
            stride: 0,
            borrowed: false,
            direct_text: false,
            finalizing: true,
            done: false,
        })
    }

    /// Reset the reader to the start of a new stream.
    ///
    /// Keeps the format, configuration, and internal window allocation.
    pub fn reset(&mut self) {
        self.stream.reset();
        self.window.clear();
        self.need_more_len = None;
        self.active = false;
        self.finished = false;
    }

    /// Reposition the reader to a previously observed record boundary.
    ///
    /// Returns the byte offset where the caller must push bytes next. Seeking
    /// keeps discovered or configured headers and any established first-record
    /// width. It clears buffered bytes, EOF, and any prior failure, including
    /// cancellation from dropping [`ReaderItems`] before draining it.
    /// `location.field` must be zero.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::Configuration`] when `location.field != 0`, or
    /// [`ErrorKind::Cancelled`] when a forgotten [`ReaderItems`] operation is
    /// still active. Call [`Self::reset`] to recover from a forgotten operation.
    pub fn seek_to(&mut self, location: Location) -> Result<usize, Error> {
        if self.active {
            self.stream.cancel(&self.window);
            return Err(self.stream.failure().cloned().unwrap_or_else(|| Error::cancelled(self.location())));
        }
        let offset = self.stream.prepare_seek(location)?;
        self.window.clear();
        self.need_more_len = None;
        self.finished = false;
        Ok(offset)
    }
}

impl<F> ByteReader<F> {
    /// Return the first fatal error that stopped this reader, if any.
    #[must_use]
    #[inline]
    pub const fn failure(&self) -> Option<&Error> {
        self.stream.failure()
    }

    /// Return the configured or discovered headers, if already settled.
    #[must_use]
    pub fn headers(&self) -> Option<&ByteRecord> {
        if !self.stream.headers_settled() {
            return None;
        }
        self.stream.core.header_record()
    }

    /// Return the first column index carrying `name` after headers settle.
    #[must_use]
    pub fn header_index(&self, name: impl AsRef<[u8]>) -> Option<usize> {
        let name = name.as_ref();
        self.headers()?.iter().position(|field| field == name)
    }

    /// Return all column indices carrying `name`.
    ///
    /// Returns an empty slice when headers are not settled or do not contain
    /// `name`.
    #[must_use]
    pub fn header_indices(&mut self, name: impl AsRef<[u8]>) -> &[usize] {
        if
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "unsettled discovery also leaves Engine::headers_initialized false, so settled_header_indices immediately returns [] without lookup, mutation, errors, or allocation")]
        !self.stream.headers_settled() {
            return &[];
        }
        self.stream.core.settled_header_indices(name)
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
        self.stream.location(&self.window)
    }

    /// Return `true` when parsing reaches EOF or stops after an error.
    #[must_use]
    #[inline]
    pub const fn is_done(&self) -> bool {
        self.stream.is_done()
    }
}

#[derive(Debug)]
enum Session<'a, F> {
    Borrowed(&'a mut ByteReader<F>),
    Owned(Box<ByteReader<F>>),
    /// Placeholder used only while transferring an owned reader out of
    /// [`ReaderItems::into_reset_reader`].
    Taken,
}

impl<F> Session<'_, F> {
    #[inline]
    fn get(&self) -> &ByteReader<F> {
        match self {
            Self::Borrowed(reader) => reader,
            Self::Owned(reader) => reader,
            Self::Taken => unreachable!("session already taken"),
        }
    }

    #[inline]
    fn get_mut(&mut self) -> &mut ByteReader<F> {
        match self {
            Self::Borrowed(reader) => reader,
            Self::Owned(reader) => reader,
            Self::Taken => unreachable!("session already taken"),
        }
    }
}

/// Active drain operation returned by [`ByteReader::push`] or
/// [`ByteReader::finish`].
///
/// Drain records with [`Self::next_line`], [`Self::next_matching_line`],
/// [`Self::read_byte_record_into`], or [`Self::read_text_record_into`] until
/// the call returns `Ok(None)`, `Ok(false)`, or a fatal `Err`. Dropping an
/// unfinished operation cancels the underlying [`ByteReader`] with
/// [`ErrorKind::Cancelled`]. A recoverable [`ErrorKind::DuplicateHeader`]
/// error from [`Self::next_matching_line`] does not finish the operation;
/// continue draining with another predicate or an unfiltered read before
/// dropping.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent drain-operation flags kept inline on the hot path"
)]
#[must_use = "drain the operation through None, false, or a fatal error to avoid cancelling the reader"]
pub struct ReaderItems<'a, B, F = Dynamic> {
    session: Session<'a, F>,
    bytes: B,
    /// Bytes of `bytes` already copied into `window`, or start of the borrowed
    /// slice once `borrowed` is true.
    absorbed: usize,
    /// Next geometric scan stride when absorbing across a record boundary.
    stride: usize,
    /// Whether records currently come directly from `bytes[absorbed..]` rather
    /// than `reader.window`.
    borrowed: bool,
    /// Whether the borrowed text fast path can skip stream-level guards.
    direct_text: bool,
    /// Whether this operation came from [`ByteReader::finish`].
    finalizing: bool,
    /// Whether this operation reached `None` or a fatal error.
    done: bool,
}

impl<B, F> core::fmt::Debug for ReaderItems<'_, B, F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let reader = self.session.get();
        f.debug_struct("ReaderItems")
            .field("buffered_bytes", &reader.window.len())
            .field("absorbed", &self.absorbed)
            .field("borrowed", &self.borrowed)
            .field("finalizing", &self.finalizing)
            .field("done", &self.done)
            .field("failed", &reader.stream.is_failed())
            .finish_non_exhaustive()
    }
}

impl<B: AsRef<[u8]>, F: CsvFormat> ReaderItems<'_, B, F> {
    /// Move to the next complete record in this chunk without splitting it into
    /// fields.
    ///
    /// Returns `Ok(None)` when no complete record remains in this chunk, or at
    /// EOF for [`ByteReader::finish`]. Any partial trailing record moves into
    /// the internal buffer of the reader.
    ///
    /// # Errors
    ///
    /// Returns a positioned error for malformed input, rejected BOM, or
    /// exceeded limits, or [`ErrorKind::ParserFailed`] if an earlier call
    /// already failed the reader.
    pub fn next_line(&mut self) -> Result<Option<Line<'_, F>>, Error> {
        if self.done {
            self.session.get_mut().stream.check_failed()?;
            return Ok(None);
        }
        if
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "the absorbing driver immediately dispatches borrowed input to the same step_advance(region, finalizing, false); both paths inspect AsRef once to advance and once to construct a line or settle, use the same buffer, and complete or fail with identical state, errors, order, and allocation effects")]
        self.borrowed {
            self.next_borrowed_line()
        } else {
            self.next_absorbing_line()
        }
    }

    /// Move to the next complete record in this chunk that satisfies
    /// `predicate`.
    ///
    /// Skips non-matching records without constructing a [`Line`]. Returns
    /// `Ok(None)` when no matching record remains in this chunk, and buffers
    /// any trailing partial record in the reader.
    ///
    /// # Errors
    ///
    /// Returns a positioned error for malformed input, rejected BOM, duplicate
    /// header name, or exceeded limits. [`ErrorKind::DuplicateHeader`] is
    /// recoverable and leaves this operation active, so you must still drain
    /// through `Ok(None)`, `Ok(false)`, or a fatal error before dropping.
    pub fn next_matching_line(&mut self, predicate: &Predicate) -> Result<Option<Line<'_, F>>, Error> {
        if self.done {
            self.session.get_mut().stream.check_failed()?;
            return Ok(None);
        }
        let matched = match self.advance_with_filter(predicate) {
            Ok(matched) => matched,
            Err(error) if error.kind() == ErrorKind::DuplicateHeader => return Err(error),
            Err(error) => {
                self.finish_failed();
                return Err(error);
            }
        };
        if !matched {
            self.complete_operation()?;
            return Ok(None);
        }
        let input = self.bytes.as_ref();
        let reader = self.session.get_mut();
        let buffer = if self.borrowed {
            &input[self.absorbed..]
        } else {
            reader.window.as_slice()
        };
        Ok(Some(reader.stream.line(buffer)))
    }

    /// Read the next complete byte record in this chunk directly into `output`.
    ///
    /// Returns `Ok(true)` after writing a record into `output`, and
    /// `Ok(false)` when no complete record remains in this chunk.
    ///
    /// # Errors
    ///
    /// Returns a positioned error for malformed input, rejected BOM, or
    /// exceeded limits.
    #[inline]
    pub fn read_byte_record_into(&mut self, output: &mut ByteRecord) -> Result<bool, Error> {
        self.read_record_into(output, Self::read_borrowed_byte_record, Self::read_absorbing_byte_record)
    }

    /// Read the next complete UTF-8 text record in this chunk directly into
    /// `output`.
    ///
    /// Returns `Ok(true)` after writing a record into `output`, and
    /// `Ok(false)` when no complete record remains in this chunk.
    ///
    /// # Errors
    ///
    /// Returns a positioned error for malformed input, invalid UTF-8, rejected
    /// BOM, or exceeded limits.
    #[inline]
    pub fn read_text_record_into(&mut self, output: &mut TextRecord) -> Result<bool, Error> {
        self.read_record_into(output, Self::read_borrowed_text_record, Self::read_absorbing_text_record)
    }

    #[inline]
    fn read_record_into<T, Borrowed, Absorbing>(&mut self, output: &mut T, borrowed: Borrowed, absorbing: Absorbing) -> Result<bool, Error>
    where
        Borrowed: FnOnce(&mut Self, &mut T) -> Result<bool, Error>,
        Absorbing: FnOnce(&mut Self, &mut T) -> Result<bool, Error>,
    {
        if self.done {
            self.session.get_mut().stream.check_failed()?;
            return Ok(false);
        }
        let found = if self.borrowed {
            borrowed(self, output)
        } else {
            absorbing(self, output)
        };
        match found {
            Ok(true) => Ok(true),
            Ok(false) => {
                self.complete_operation()?;
                Ok(false)
            }
            Err(error) => {
                self.finish_failed();
                Err(error)
            }
        }
    }

    /// Recover and reset the owned [`ByteReader`] after draining a
    /// [`ByteReader::finish`] operation to completion.
    ///
    /// Returns `None` for a borrowed [`ByteReader::push`] operation or when
    /// the caller did not drain the operation through `Ok(None)`, `Ok(false)`,
    /// or a fatal error.
    #[must_use]
    pub fn into_reset_reader(mut self) -> Option<ByteReader<F>> {
        if !self.done {
            return None;
        }
        match mem::replace(&mut self.session, Session::Taken) {
            Session::Owned(mut reader) => {
                reader.reset();
                Some(*reader)
            }
            Session::Borrowed(reader) => {
                self.session = Session::Borrowed(reader);
                None
            }
            Session::Taken => None,
        }
    }

    /// Whether this operation reads zero-copy from the chunk slice of the
    /// caller rather than from the internal boundary window.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn borrowed(&self) -> bool {
        self.borrowed
    }

    #[inline]
    fn next_borrowed_line(&mut self) -> Result<Option<Line<'_, F>>, Error> {
        let input = self.bytes.as_ref();
        let region = &input[self.absorbed..];
        let at_eof = self.finalizing;
        let outcome = self
            .session
            .get_mut()
            .stream
            .step_advance(region, at_eof, false)
            .map(|advance| matches!(advance, Advance::Record));
        self.line_after_advance(outcome)
    }

    fn next_absorbing_line(&mut self) -> Result<Option<Line<'_, F>>, Error> {
        let outcome = self.advance_absorbing();
        self.line_after_advance(outcome)
    }

    fn line_after_advance(&mut self, outcome: Result<bool, Error>) -> Result<Option<Line<'_, F>>, Error> {
        let found = match outcome {
            Ok(found) => found,
            Err(error) => {
                self.finish_failed();
                return Err(error);
            }
        };
        if !found {
            self.complete_operation()?;
            return Ok(None);
        }
        let input = self.bytes.as_ref();
        let reader = self.session.get_mut();
        let buffer = if self.borrowed {
            &input[self.absorbed..]
        } else {
            reader.window.as_slice()
        };
        Ok(Some(reader.stream.line(buffer)))
    }

    #[inline]
    fn read_borrowed_byte_record(&mut self, output: &mut ByteRecord) -> Result<bool, Error> {
        let region = &self.bytes.as_ref()[self.absorbed..];
        let at_eof = self.finalizing;
        match self.session.get_mut().stream.step_read_byte_record(region, at_eof, output)? {
            Advance::Record => Ok(true),
            Advance::NeedMore | Advance::Done => Ok(false),
        }
    }

    fn read_absorbing_byte_record(&mut self, output: &mut ByteRecord) -> Result<bool, Error> {
        self.drive_absorbing(output, Self::read_borrowed_byte_record, StreamCore::step_read_byte_record)
    }

    #[inline]
    fn read_borrowed_text_record(&mut self, output: &mut TextRecord) -> Result<bool, Error> {
        self.read_borrowed_text_record_with(
            output,
            |stream, region, at_eof, output| stream.core.read_window_text::<F>(region, at_eof, output),
            StreamCore::step_read_text_record,
        )
    }

    #[inline]
    fn read_borrowed_text_record_with<Direct, Guarded>(
        &mut self,
        output: &mut TextRecord,
        direct: Direct,
        guarded: Guarded,
    ) -> Result<bool, Error>
    where
        Direct: FnOnce(&mut StreamCore<F>, &[u8], bool, &mut TextRecord) -> Result<Advance, Error>,
        Guarded: FnOnce(&mut StreamCore<F>, &[u8], bool, &mut TextRecord) -> Result<Advance, Error>,
    {
        let region = &self.bytes.as_ref()[self.absorbed..];
        let at_eof = self.finalizing;
        let reader = self.session.get_mut();
        if self.direct_text {
            reader.stream.check_failed()?;
            match direct(&mut reader.stream, region, at_eof, output) {
                Ok(outcome) => {
                    if matches!(outcome, Advance::Record) {
                        reader.stream.core.finish_line_fold(region);
                        output.rebase_location(reader.stream.consumed);
                        return Ok(true);
                    }
                    assert!(
                        matches!(outcome, Advance::NeedMore),
                        "borrowed direct steps return Record or NeedMore before EOF"
                    );
                    return Ok(false);
                }
                Err(error) => {
                    let consumed = reader.stream.consumed;
                    return Err(reader.stream.fail(rebase(error, consumed)));
                }
            }
        }
        let result = guarded(&mut reader.stream, region, at_eof, output)?;
        self.direct_text = reader.stream.headers_resolved && reader.stream.bom_resolved;
        match result {
            Advance::Record => Ok(true),
            Advance::NeedMore | Advance::Done => Ok(false),
        }
    }

    fn read_absorbing_text_record(&mut self, output: &mut TextRecord) -> Result<bool, Error> {
        self.drive_absorbing(output, Self::read_borrowed_text_record, StreamCore::step_read_text_record)
    }

    fn advance_absorbing(&mut self) -> Result<bool, Error> {
        self.drive_absorbing(
            &mut (),
            |this, ()| {
                let region = &this.bytes.as_ref()[this.absorbed..];
                let at_eof = this.finalizing;
                match this.session.get_mut().stream.step_advance(region, at_eof, false)? {
                    Advance::Record => Ok(true),
                    Advance::NeedMore | Advance::Done => Ok(false),
                }
            },
            |stream, window, at_eof, ()| stream.step_advance(window, at_eof, false),
        )
    }

    #[inline]
    fn drive_absorbing<T, BorrowedStep, WindowStep>(
        &mut self,
        target: &mut T,
        mut borrowed_step: BorrowedStep,
        mut window_step: WindowStep,
    ) -> Result<bool, Error>
    where
        BorrowedStep: FnMut(&mut Self, &mut T) -> Result<bool, Error>,
        WindowStep: FnMut(&mut StreamCore<F>, &[u8], bool, &mut T) -> Result<Advance, Error>,
    {
        loop {
            if
            // #[gamma::skip(cond.always_false, reason = "interrupted campaign: timeout or out of memory")]
            self.borrowed {
                return borrowed_step(self, target);
            }
            let at_eof = self.finalizing;
            let reader = self.session.get_mut();
            let outcome = if {
                // #[gamma::skip(logical.and_remove_right, tag = "equivalent", reason = "an unchanged cached refusal is installed only for a zero-based data checkpoint; Record and compaction clear it, absorption changes window length, and unresolved headers cannot advance on unchanged non-EOF bytes, so the remaining length equality implies offset zero; no parser call, state, order, error, or resource effect changes")]
                !at_eof && reader.stream.core.byte_offset() == 0
            } && reader.need_more_len.is_some_and(|len| len.get() == reader.window.len())
            {
                Advance::NeedMore
            } else {
                window_step(&mut reader.stream, &reader.window, at_eof, target)?
            };
            match outcome {
                Advance::Record => {
                    self.session.get_mut().need_more_len = None;
                    return Ok(true);
                }
                Advance::Done => return Ok(false),
                Advance::NeedMore => {
                    assert!(!at_eof, "window steps return Record, Done, or an error at EOF");
                    if !self.refill_after_need_more()? {
                        return Ok(false);
                    }
                }
            }
        }
    }

    /// Compact, transition to borrowed mode, or absorb more bytes after a
    /// `NeedMore` window step.
    ///
    /// Returns `Ok(true)` when the caller should retry its window step and
    /// `Ok(false)` when no further progress is possible in this chunk.
    fn refill_after_need_more(&mut self) -> Result<bool, Error> {
        self.compact_ignored_prefix();
        if self.pending_window_bytes() <= self.absorbed {
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "excluded because the mutation timed out and has not been classified as equivalent")]
            self.enter_borrowed();
            return Ok(true);
        }
        match self.absorb()? {
            Absorbed::Drained => Ok(false),
            Absorbed::Boundary => Ok(true),
            Absorbed::Interior => Ok(self.session.get().stream.has_comment()),
        }
    }

    fn advance_with_filter(&mut self, predicate: &Predicate) -> Result<bool, Error> {
        self.session.get_mut().stream.check_failed()?;
        let column = match predicate.column().kind() {
            ColumnKind::Index(index) => *index,
            ColumnKind::Name(name) => {
                if !self.settle_filter_column(name.as_bytes())? {
                    return Ok(false);
                }
                let Some(column) = self.session.get().stream.core.cached_filter_column(name.as_bytes()) else {
                    // Drain remaining records cleanly without matching any,
                    // still validating syntax/limits as SliceReader does.
                    while
                    // #[gamma::skip(cond.negate, reason = "interrupted campaign: timeout or out of memory")]
                    self.advance_any()? {}
                    return Ok(false);
                };
                column
            }
        };

        let literal = self.session.get().stream.core.skip_literal_for::<F>(predicate);
        let mut pending: Option<usize> = None;

        loop {
            if let Some(lit) = literal
                && self.borrowed
            {
                let region = &self.bytes.as_ref()[self.absorbed..];
                self.session.get_mut().stream.core.skip_toward_literal(region, lit, &mut pending);
            } else if let Some(lit) = literal {
                let reader = self.session.get_mut();
                reader.stream.skip_to_candidate(&reader.window, lit);
            }

            if !self.advance_any()? {
                return Ok(false);
            }

            let input = self.bytes.as_ref();
            let reader = self.session.get_mut();
            let buffer = if self.borrowed {
                &input[self.absorbed..]
            } else {
                reader.window.as_slice()
            };
            if reader.stream.matches_current(buffer, predicate, column)? {
                return Ok(true);
            }
        }
    }

    #[inline]
    fn advance_any(&mut self) -> Result<bool, Error> {
        if
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "advance_absorbing immediately dispatches borrowed input to the same step_advance(region, finalizing, false), with the same single AsRef inspection and no allocation, state, ordering, or error changes")]
        self.borrowed {
            let region = &self.bytes.as_ref()[self.absorbed..];
            let at_eof = self.finalizing;
            match self.session.get_mut().stream.step_advance(region, at_eof, false)? {
                Advance::Record => Ok(true),
                Advance::NeedMore | Advance::Done => Ok(false),
            }
        } else {
            self.advance_absorbing()
        }
    }

    fn settle_filter_column(&mut self, name: &[u8]) -> Result<bool, Error> {
        self.settle_filter_column_with(name, Engine::resolve_named_filter_column)
    }

    fn settle_filter_column_with<Resolve>(&mut self, name: &[u8], resolve: Resolve) -> Result<bool, Error>
    where
        Resolve: FnOnce(&mut crate::engine::Engine, &[u8], &[u8]) -> Result<Option<usize>, Error>,
    {
        if !self.session.get().stream.headers_settled() && !self.settle_headers()? {
            return Ok(false);
        }
        if self.session.get().stream.core.cached_filter_column(name).is_none() {
            let input = self.bytes.as_ref();
            let reader = self.session.get_mut();
            let buffer = if self.borrowed {
                &input[self.absorbed..]
            } else {
                reader.window.as_slice()
            };
            let consumed = reader.stream.consumed;
            resolve(&mut reader.stream.core, buffer, name).map_err(|error| {
                let error = rebase(error, consumed);
                if
                // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "production entry has passed stream.check_failed and settled discovery; Engine cannot be failed, ensure_headers is already initialized or disabled, and named resolution can then fail only with DuplicateHeader; no failure latching or resource effect is omitted")]
                error.kind() == ErrorKind::DuplicateHeader {
                    error
                } else {
                    reader.stream.fail(error)
                }
            })?;
        }
        Ok(true)
    }

    #[cold]
    fn settle_headers(&mut self) -> Result<bool, Error> {
        self.drive_headers(StreamCore::step_headers)
    }

    fn drive_headers<Step>(&mut self, mut step: Step) -> Result<bool, Error>
    where
        Step: FnMut(&mut StreamCore<F>, &[u8], bool) -> Result<bool, Error>,
    {
        loop {
            if
            // #[gamma::skip(cond.always_false, cond.negate, reason = "interrupted campaign: timeout or out of memory")]
            self.borrowed {
                let region = &self.bytes.as_ref()[self.absorbed..];
                let at_eof = self.finalizing;
                return step(&mut self.session.get_mut().stream, region, at_eof);
            }
            let at_eof = self.finalizing;
            let reader = self.session.get_mut();
            if step(&mut reader.stream, &reader.window, at_eof)? {
                return Ok(true);
            }
            assert!(!at_eof, "header discovery completes or returns an error at EOF");
            if !self.refill_after_need_more()? {
                return Ok(false);
            }
        }
    }

    /// Copy more bytes from `self.bytes[self.absorbed..]` into `reader.window`.
    #[inline]
    fn absorb(&mut self) -> Result<Absorbed, Error> {
        let rest = &self.bytes.as_ref()[self.absorbed..];
        if
        // #[gamma::skip(cond.always_false, reason = "interrupted campaign: timeout or out of memory")]
        rest.is_empty() {
            return Ok(Absorbed::Drained);
        }
        let pending = self.pending_window_bytes();
        let reader = self.session.get_mut();
        let room = reader.stream.window_bound().saturating_sub(pending);
        // #[gamma::skip(cond.always_false, tag = "timeout", reason = "excluded because the mutation timed out and has not been classified as equivalent")]
        if room == 0 {
            let window = mem::take(&mut reader.window);
            let error = reader.stream.oversized_record_error(&window);
            reader.window = window;
            return Err(error);
        }

        let scanned_whole = self.stride == 0;
        let (scanned, unscanned) = match rest.get(..self.stride) {
            Some(scanned) => (scanned, &rest[self.stride..]),
            None => (rest, &[][..]),
        };
        let scan_from = scanned.len();
        let terminator = reader.stream.core.record_terminator();
        let found = find1(terminator, unscanned);
        let tail_len = reader.stream.core.record_ending_tail_len();
        let tail_from = reader.window.len().saturating_sub(tail_len);
        let straddling = reader.window[tail_from..].contains(&terminator);
        let available = rest.len();
        let boundary = found.map_or(available, |at| scan_from.saturating_add(at).saturating_add(2).min(available));
        let take = boundary.min(room);
        #[cfg(test)]
        {
            reader.boundary_work.0 = reader
                .boundary_work
                .0
                .saturating_add(unscanned.len().saturating_add(reader.window.len() - tail_from));
            reader.boundary_work.1 = reader.boundary_work.1.saturating_add(take);
        }
        self.stride = self.stride.saturating_mul(2).max(ABSORB_STRIDE);
        bytes::append_short(&mut reader.window, &rest[..take]);
        self.absorbed = self.absorbed.saturating_add(take);
        if scanned_whole && found.is_none() && take == rest.len() && !straddling {
            Ok(Absorbed::Interior)
        } else {
            Ok(Absorbed::Boundary)
        }
    }

    #[inline]
    fn pending_window_bytes(&self) -> usize {
        let reader = self.session.get();
        reader.window.len().saturating_sub(reader.stream.core.byte_offset())
    }

    fn compact_ignored_prefix(&mut self) {
        let reader = self.session.get_mut();
        let Some(prefix) = reader.stream.core.ignored_prefix() else {
            return;
        };
        if
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "zero ignored-prefix checkpoints have no positioned record and None refusal: ignored retries never cache data, a prior yielded record cleared the cache, and positive compaction already cleared it; release and shifting/draining zero are no-ops, and reassigning None changes no state, error, order, or allocation")]
        prefix == 0 {
            return;
        }
        // #[gamma::skip(stmt.delete_call, tag = "equivalent", reason = "production callers reach compaction only after NeedMore: comment-enabled record retries use rewind_chunk, which already clears positioned/staged records; unresolved-header retries have never yielded a data record and restore an unpositioned cursor; this release therefore changes no cursor, staged state, errors, ordering, or resources")]
        reader.stream.core.release_positioned_record();
        reader.stream.shift_window(&reader.window, prefix);
        reader.window.drain(..prefix);
        reader.need_more_len = None;
    }

    /// Clear the boundary buffer without releasing its allocation, then read
    /// the rest of the chunk directly from the caller's bytes.
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "excluded because the mutation timed out and has not been classified as equivalent")]
    fn enter_borrowed(&mut self) {
        let leftover = self.pending_window_bytes();
        let reader = self.session.get_mut();
        reader.stream.core.release_positioned_record();
        let parsed = reader.window.len().saturating_sub(leftover);
        reader.stream.shift_window(&reader.window, parsed);
        reader.window.clear();
        // #[gamma::skip(stmt.delete_assign, tag = "equivalent", reason = "a cached zero-based data refusal retains an old nonempty prefix: NeedMore rewinds to zero, so pending exceeds absorbed and cannot hand off; Record or positive ignored-prefix compaction clears the cache first; header/BOM waits install no data refusal, and literal skips cannot consume a cached row (plain flexible incomplete rows have no ending; quotes and violated limits veto skipping); thus the cache is already None here and this assignment preserves even Debug-visible state, outputs, errors, ordering, and allocation")]
        reader.need_more_len = None;
        self.absorbed = self.absorbed.saturating_sub(leftover);
        // #[gamma::skip(literal.bool_flip, stmt.delete_assign, tag = "timeout", reason = "excluded because the mutation timed out and has not been classified as equivalent")]
        self.borrowed = true;
        self.direct_text = {
            // #[gamma::skip(logical.and_remove_right, tag = "equivalent", reason = "enter_borrowed follows a successful step with pending bytes <= absorbed; an unresolved BOM retains its original nonempty prefix with offset zero, so pending = original prefix + absorbed > absorbed and cannot enter; all other successful steps resolved BOM before consuming/compacting bytes, preserving this flag and all resource/error/state effects")]
            reader.stream.headers_resolved && reader.stream.bom_resolved
        };
    }

    /// Settle the trailing partial record into `reader.window` and mark the
    /// operation complete.
    fn complete_operation(&mut self) -> Result<(), Error> {
        if self.done {
            return Ok(());
        }
        let result = self.settle();
        self.done = true;
        self.session.get_mut().active = false;
        result
    }

    #[inline]
    fn finish_failed(&mut self) {
        self.done = true;
        let reader = self.session.get_mut();
        reader.stream.core.release_positioned_record();
        reader.active = false;
    }

    fn settle(&mut self) -> Result<(), Error> {
        if self.borrowed {
            let input = self.bytes.as_ref();
            let buffer = &input[self.absorbed..];
            let reader = self.session.get_mut();
            reader.stream.core.release_positioned_record();
            let anchor = reader.stream.core.window_anchor();
            debug_assert!(anchor <= buffer.len(), "window anchor must lie within borrowed chunk");
            reader.stream.shift_window(buffer, anchor);
            // #[gamma::skip(stmt.delete_call, tag = "equivalent", reason = "borrowed push starts only with an empty window, and enter_borrowed clears it; successful settlement is the only code that fills it and immediately ends borrowing, while failed settlement ends the operation, so this clear acts only on an empty Vec and preserves capacity")]
            reader.window.clear();
            let tail = &buffer[anchor..];
            let bound = reader.stream.window_bound();
            if tail.len() > bound {
                reader.window.extend_from_slice(&tail[..bound]);
                let window = mem::take(&mut reader.window);
                let error = reader.stream.oversized_record_error(&window);
                reader.window = window;
                return Err(error);
            }
            reader.window.extend_from_slice(tail);
            reader.need_more_len = if
            // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "data checkpoints are seeded only at record starts below input.len; shifting an empty tail crosses every such start and clears the checkpoint, while ignored checkpoints are not data; empty tail therefore implies no data checkpoint and removing its guard preserves None, errors, order, and allocations")]
            !tail.is_empty() && reader.stream.core.has_data_checkpoint_at(0) {
                NonZeroUsize::new(tail.len())
            } else {
                None
            };
            // #[gamma::skip(call_result.default, tag = "equivalent", reason = "reclaim_to_len returns unit; default_after still executes the identical reclamation and returns unit")]
            reclaim_to_len(&mut reader.window);
            reader.stream.core.reclaim_scratch();
            self.absorbed = input.len();
            self.borrowed = false;
        } else {
            let reader = self.session.get_mut();
            reader.stream.core.release_positioned_record();
            let anchor = reader.stream.core.window_anchor();
            if
            // #[gamma::skip(cond.always_true, relational.gt_to_ge, tag = "equivalent", reason = "at anchor zero Engine::shift_window returns before state changes, consumed saturating_add(0) is unchanged, and draining ..0 leaves bytes and allocation unchanged")]
            anchor > 0 {
                reader.stream.shift_window(&reader.window, anchor);
                reader.window.drain(..anchor);
            }
            reader.need_more_len = if
            // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "a data checkpoint retains bytes from its record start; draining the whole window crosses that start and clears it, and no checkpoint is seeded for empty input; an empty window therefore has no data checkpoint, so removing the empty guard preserves None and all state/resource effects")]
            !reader.window.is_empty() && reader.stream.core.has_data_checkpoint_at(0) {
                NonZeroUsize::new(reader.window.len())
            } else {
                None
            };
            reclaim_to_len(&mut reader.window);
            reader.stream.core.reclaim_scratch();
        }
        Ok(())
    }
}

impl<B: AsRef<[u8]>, F> ReaderItems<'_, B, F> {
    /// Return the configured or discovered headers, if settled.
    #[must_use]
    #[inline]
    pub fn headers(&self) -> Option<&ByteRecord> {
        self.session.get().headers()
    }

    /// Return the first column index carrying `name` after headers settle.
    #[must_use]
    #[inline]
    pub fn header_index(&self, name: impl AsRef<[u8]>) -> Option<usize> {
        self.session.get().header_index(name)
    }

    /// Return all column indices carrying `name`.
    ///
    /// Returns an empty slice when headers are not settled or do not contain
    /// `name`.
    #[must_use]
    #[inline]
    pub fn header_indices(&mut self, name: impl AsRef<[u8]>) -> &[usize] {
        self.session.get_mut().header_indices(name)
    }

    /// Current stream-absolute position.
    #[must_use]
    pub fn location(&self) -> Location {
        let reader = self.session.get();
        let buffer = if self.borrowed {
            &self.bytes.as_ref()[self.absorbed..]
        } else {
            reader.window.as_slice()
        };
        reader.stream.location(buffer)
    }

    /// Return the first fatal error of the reader, if any.
    #[must_use]
    #[inline]
    pub fn failure(&self) -> Option<&Error> {
        self.session.get().failure()
    }
}

impl<B, F> Drop for ReaderItems<'_, B, F> {
    fn drop(&mut self) {
        if matches!(self.session, Session::Taken) {
            return;
        }
        let borrowed = self.borrowed;
        let done = self.done;
        let reader = self.session.get_mut();
        if !done {
            if borrowed {
                reader.stream.cancel_detached();
            } else {
                reader.stream.cancel(reader.window.as_slice());
            }
            reader.stream.core.release_positioned_record();
        }
        reader.active = false;
    }
}

/// Whether `capacity` leaves excessive spare bytes above `len` after settling.
///
/// An empty drained window uses the fixed slack budget so idle memory after an
/// outlier row is released promptly. A live unfinished tail additionally keeps
/// proportional [`crate::reclaim::should_reclaim`] growth headroom so
/// incrementally pushed large records avoid alternating reserve/shrink
/// thrashing.
fn should_reclaim_slack(capacity: usize, len: usize) -> bool {
    capacity.saturating_sub(len) > MAX_RETAINED_SLACK && (len == 0 || crate::reclaim::should_reclaim(capacity, len))
}

/// Trim oversized boundary buffer capacity after settling a chunk.
fn reclaim_to_len(buffer: &mut Vec<u8>) {
    if should_reclaim_slack(buffer.capacity(), buffer.len()) {
        buffer.shrink_to(buffer.len());
    }
}

#[cfg(all(test, any(test, feature = "std")))]
mod remediation_tests;
