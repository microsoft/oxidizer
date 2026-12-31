// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Streaming CSV writer over any [`std::io::Write`] destination.

#[cfg(test)]
use core::cell::Cell;
use core::cmp::Ordering;
use core::{any, fmt, mem};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use bytesbuf::mem::Memory;
use bytesbuf::{BytesBuf, BytesView};
#[cfg(any(test, feature = "serde"))]
use serde::Serialize;

use crate::config::{
    Dialect, EmitOptions, Escape, FieldCount, FormatOptions, Headers, ParseOptions, ReadBom, RecordEnding, Tail, WriteBom, WriteHeaders,
};
use crate::encoding::CsvEncode;
use crate::engine::BOM;
use crate::format::{CsvFormat, Dynamic, StaticFormat, validated};
use crate::stream::adapters::IoReader;
use crate::stream::record_writer::{PendingRecord, RecordWriter, WriterChunks};
use crate::{ByteRecord, Error, ErrorKind, Location, TextRecord};
#[cfg(test)]
std::thread_local! {
    static PENDING_VIEW_REPACKS: Cell<usize> = const {
        Cell::new(0)
    };
    static APPEND_SCAN_CAPACITY: Cell<usize> = const { Cell::new(0) };
}

/// Error returned by [`IoWriter`] record-push methods and
/// [`PendingIoRecord::finish`].
///
/// Distinguishes failures that occurred before the pushed record was accepted
/// into the writer from destination I/O errors that occurred after the record
/// was encoded and queued in [`IoWriter::pending`].
///
/// - [`IoPushError::BeforeAccept`]: the record was **not** accepted. If
///   [`Self::is_io`] is `true`, a destination error occurred while draining
///   previously pending bytes; call [`IoWriter::flush`] and then retry pushing
///   the record. Otherwise, a permanent CSV error stopped the writer.
/// - [`IoPushError::AfterAccept`]: the record **was** encoded and accepted,
///   then writing full chunks to the destination failed with a recoverable I/O
///   error. Do **not** retry pushing the record; drain the unwritten suffix
///   with [`IoWriter::flush`] or [`IoWriter::finish`].
///
/// Converts into [`Error`] via `From<IoPushError>` so callers that do not need
/// per-row retry recovery can propagate it with `?` into `Result<_, Error>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IoPushError {
    /// Failure occurred before the pushed record was accepted into the writer.
    BeforeAccept(Error),
    /// Destination I/O error occurred after the pushed record was accepted.
    AfterAccept(Error),
}

impl IoPushError {
    /// Return `true` if the pushed record was already accepted into the writer.
    #[must_use]
    #[inline]
    pub const fn record_accepted(&self) -> bool {
        matches!(self, Self::AfterAccept(_))
    }

    /// Borrow the underlying [`Error`].
    #[must_use]
    #[inline]
    pub const fn error(&self) -> &Error {
        match self {
            Self::BeforeAccept(error) | Self::AfterAccept(error) => error,
        }
    }

    /// Consume this error and return the underlying [`Error`].
    #[must_use]
    #[inline]
    pub fn into_error(self) -> Error {
        match self {
            Self::BeforeAccept(error) | Self::AfterAccept(error) => error,
        }
    }

    /// Return `true` if the underlying error is a destination I/O failure.
    #[must_use]
    #[inline]
    pub fn is_io(&self) -> bool {
        self.error().is_io()
    }
}

impl fmt::Display for IoPushError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BeforeAccept(error) => write!(f, "write failed before accepting record: {error}"),
            Self::AfterAccept(error) => write!(f, "write failed after accepting record: {error}"),
        }
    }
}

impl core::error::Error for IoPushError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        Some(self.error())
    }
}

impl From<IoPushError> for Error {
    #[inline]
    fn from(error: IoPushError) -> Self {
        error.into_error()
    }
}

/// Streaming CSV writer over any [`Write`] destination.
///
/// `IoWriter` wraps [`RecordWriter`] and writes full output chunks to `W`.
///
/// Permanent CSV format errors stop the writer and appear in
/// [`Self::failure`]. Destination I/O errors are recoverable. Unwritten bytes
/// stay in [`Self::pending`]. Call [`Self::flush`] or [`Self::finish`] again
/// to write only the unwritten suffix without duplicating bytes.
///
/// Push methods return [`IoPushError`] so callers can distinguish the two
/// destination I/O failure windows:
///
/// 1. **[`IoPushError::BeforeAccept`]**: if [`Self::pending`] is non-empty when
///    the push starts, `IoWriter` tries to drain those earlier bytes before
///    encoding the new record. A destination error here leaves the new record
///    not encoded — call [`Self::flush`] to drain earlier bytes and then retry
///    the push. Permanent CSV errors also report `BeforeAccept` with
///    `is_io() == false`.
/// 2. **[`IoPushError::AfterAccept`]**: once the new record is encoded and
///    queued behind any buffered bytes, a destination error while draining full
///    chunks leaves the new record already accepted in the writer and its
///    unwritten suffix in [`Self::pending`] — recover with [`Self::flush`] or
///    [`Self::finish`] without replaying the push.
///
/// `IoPushError` implements `From<IoPushError> for Error`, so callers returning
/// `Result<_, Error>` can propagate push errors directly with `?`.
///
/// Panic unwinding is not a general safe-recovery guarantee for arbitrary
/// [`Memory`](https://docs.rs/bytesbuf/latest/bytesbuf/mem/trait.Memory.html)
/// providers or destination writers: retry applies to returned I/O errors,
/// and sink progress is unknowable after a panic.
///
/// When you finish writing records, call [`Self::finish`] to flush remaining
/// bytes and close the document. Then call [`Self::into_inner`] to recover
/// `W`.
///
/// # Examples
///
/// ```
/// use bytesbuf::mem::GlobalPool;
/// use coseva::config::EmitOptions;
/// use coseva::format::Csv;
/// use coseva::stream::adapters::IoWriter;
///
/// let memory = GlobalPool::new();
/// let mut writer = IoWriter::<_, Csv>::new(Vec::new(), EmitOptions::new(), &memory)?;
/// writer.push(["city", "pop"])?;
/// writer.push(["Boston", "650706"])?;
/// writer.finish()?;
/// let out = writer.into_inner().map_err(|_| "writer did not finish")?;
/// assert_eq!(out, b"city,pop\nBoston,650706\n");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[must_use = "call finish to flush buffered CSV output to the destination"]
pub struct IoWriter<'m, W, F = Dynamic> {
    writer: RecordWriter<'m, F>,
    output: W,
    /// Unwritten bytes remaining from full chunks or `flush`/`finish`.
    pending: BytesView,
    /// Scratch buffer used to concatenate new chunks behind existing `pending`.
    pending_buf: BytesBuf,
    /// Whether `finish` flushed all pending bytes and `output`.
    completed: bool,
}

impl<W, F> core::fmt::Debug for IoWriter<'_, W, F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("IoWriter")
            .field("pending_bytes", &(self.pending.len() + self.writer.pending_bytes()))
            .field("completed", &self.completed)
            .field("failed", &self.writer.is_failed())
            .finish_non_exhaustive()
    }
}

impl<'m, W: Write> IoWriter<'m, W, Dynamic> {
    /// Create a streaming writer for an explicit format and emit configuration.
    ///
    /// # Errors
    ///
    /// Returns a configuration error when `format` or `options` is invalid.
    pub fn with_options(output: W, format: FormatOptions, options: EmitOptions, memory: &'m (dyn Memory + Sync)) -> Result<Self, Error> {
        Self::build(output, format, options, memory)
    }
}

impl<'m, W: Write, F: StaticFormat> IoWriter<'m, W, F> {
    /// Create a streaming writer specialized for compile-time format `F`.
    ///
    /// # Errors
    ///
    /// Returns an error when `options` is invalid.
    pub fn new(output: W, options: EmitOptions, memory: &'m (dyn Memory + Sync)) -> Result<Self, Error> {
        Self::build(output, validated::<F>(), options, memory)
    }
}

impl<'m, W: Write, F: CsvFormat> IoWriter<'m, W, F> {
    fn build(output: W, format: FormatOptions, options: EmitOptions, memory: &'m (dyn Memory + Sync)) -> Result<Self, Error> {
        let writer = RecordWriter::build(format, options, memory)?;
        Ok(Self {
            writer,
            output,
            pending: BytesView::new(),
            pending_buf: BytesBuf::new(),
            completed: false,
        })
    }

    /// Return the first permanent CSV failure, if any.
    ///
    /// Transient destination I/O errors are recoverable via [`Self::flush`] or
    /// [`Self::finish`] and do not set `failure()`.
    #[must_use]
    #[inline]
    pub const fn failure(&self) -> Option<&Error> {
        self.writer.failure()
    }

    /// Return a shared borrow of the underlying destination.
    #[must_use]
    #[inline]
    pub const fn get_ref(&self) -> &W {
        &self.output
    }

    /// Borrow the underlying destination exclusively.
    #[inline]
    pub const fn get_mut(&mut self) -> &mut W {
        &mut self.output
    }

    /// Unwritten bytes waiting to be drained to the destination.
    #[must_use]
    #[inline]
    pub const fn pending(&self) -> &BytesView {
        &self.pending
    }

    /// Encode one record and write any full output chunks to the destination.
    ///
    /// See [`IoPushError`] for pre-accept and post-accept destination I/O
    /// failure recovery semantics.
    ///
    /// # Errors
    ///
    /// Returns [`IoPushError::BeforeAccept`] for quoting, field-count, or
    /// pre-encode drain I/O errors, or [`IoPushError::AfterAccept`] when
    /// draining after accepting the record fails with an I/O error.
    #[inline]
    pub fn push<I, T>(&mut self, fields: I) -> Result<(), IoPushError>
    where
        I: IntoIterator<Item = T>,
        T: AsRef<[u8]>,
    {
        self.write_with(|writer| writer.push(fields))
    }

    /// Encode one record from byte slices.
    ///
    /// See [`IoPushError`] for destination I/O failure recovery semantics.
    ///
    /// # Errors
    ///
    /// Returns a quoting, field-count, or destination I/O error wrapped in
    /// [`IoPushError`].
    #[inline]
    pub fn push_slices(&mut self, fields: &[&[u8]]) -> Result<(), IoPushError> {
        self.write_with(|writer| writer.push_slices(fields))
    }

    /// Encode one nullable record.
    ///
    /// See [`IoPushError`] for destination I/O failure recovery semantics.
    ///
    /// # Errors
    ///
    /// Returns a quoting, null-encoding, field-count, or destination I/O error
    /// wrapped in [`IoPushError`].
    #[inline]
    pub fn push_nullable<I, T>(&mut self, fields: I) -> Result<(), IoPushError>
    where
        I: IntoIterator<Item = Option<T>>,
        T: AsRef<[u8]>,
    {
        self.write_with(|writer| writer.push_nullable(fields))
    }

    /// Encode one [`ByteRecord`].
    ///
    /// See [`IoPushError`] for destination I/O failure recovery semantics.
    ///
    /// # Errors
    ///
    /// Returns a quoting, field-count, or destination I/O error wrapped in
    /// [`IoPushError`].
    #[inline]
    pub fn push_byte_record(&mut self, record: &ByteRecord) -> Result<(), IoPushError> {
        self.write_with(|writer| writer.push_byte_record(record))
    }

    /// Encode one [`TextRecord`].
    ///
    /// See [`IoPushError`] for destination I/O failure recovery semantics.
    ///
    /// # Errors
    ///
    /// Returns a quoting, field-count, or destination I/O error wrapped in
    /// [`IoPushError`].
    #[inline]
    pub fn push_text_record(&mut self, record: &TextRecord) -> Result<(), IoPushError> {
        self.write_with(|writer| writer.push_text_record(record))
    }

    /// Encode the static header row declared by `T`.
    ///
    /// See [`IoPushError`] for destination I/O failure recovery semantics.
    ///
    /// # Errors
    ///
    /// Returns a quoting, field-count, or destination I/O error wrapped in
    /// [`IoPushError`].
    #[inline]
    pub fn push_header<T: CsvEncode>(&mut self) -> Result<(), IoPushError> {
        self.write_with(RecordWriter::push_header::<T>)
    }

    /// Encode one [`CsvEncode`] value.
    ///
    /// See [`IoPushError`] for destination I/O failure recovery semantics.
    ///
    /// # Errors
    ///
    /// Returns a typed encoding, field-count, or destination I/O error wrapped
    /// in [`IoPushError`].
    #[inline]
    pub fn push_encoded<T: CsvEncode>(&mut self, value: &T) -> Result<(), IoPushError> {
        self.write_with(|writer| writer.push_encoded(value))
    }

    /// Encode every [`CsvEncode`] value in `values`.
    ///
    /// On failure, this method stops at the first error and does not report
    /// how many earlier records in `values` were already accepted. Call
    /// [`Self::push_encoded`] per record when you need per-record progress
    /// tracking or retry control.
    ///
    /// # Errors
    ///
    /// Returns the first encoding, field-count, or destination I/O error
    /// wrapped in [`IoPushError`].
    pub fn push_encoded_many<T, I>(&mut self, values: I) -> Result<(), IoPushError>
    where
        T: CsvEncode,
        I: IntoIterator<Item = T>,
    {
        for value in values {
            self.push_encoded(&value)?;
        }
        Ok(())
    }

    /// Serialize one Serde value.
    ///
    /// See [`RecordWriter::push_serialized`] for automatic header rules and
    /// [`IoPushError`] for destination I/O failure recovery semantics.
    ///
    /// # Errors
    ///
    /// Returns a serialization, record-frame, field-count, or destination I/O
    /// error wrapped in [`IoPushError`].
    #[cfg(any(test, feature = "serde"))]
    #[inline]
    pub fn push_serialized<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), IoPushError> {
        self.write_with(|writer| writer.push_serialized(value))
    }

    fn write_with<Push>(&mut self, push: Push) -> Result<(), IoPushError>
    where
        Push: for<'w> FnOnce(&'w mut RecordWriter<'m, F>) -> Result<WriterChunks<'w, 'm, F>, Error>,
    {
        self.prepare_write().map_err(IoPushError::BeforeAccept)?;
        let chunks = push(&mut self.writer).map_err(IoPushError::BeforeAccept)?;
        enqueue_pending_chunks(&mut self.pending, &mut self.pending_buf, chunks);
        self.drain_pending().map_err(IoPushError::AfterAccept)
    }

    /// Start a field-at-a-time record builder.
    ///
    /// Dropping the guard without calling [`PendingIoRecord::finish`] discards
    /// the partial record without writing anything.
    ///
    /// # Errors
    ///
    /// Returns an earlier permanent error or a destination error while draining
    /// previously buffered bytes.
    pub fn begin_record(&mut self) -> Result<PendingIoRecord<'_, 'm, W, F>, Error> {
        self.prepare_write()?;
        let pending = self.writer.begin_record()?;
        Ok(PendingIoRecord {
            pending,
            output: &mut self.output,
            pending_bytes: &mut self.pending,
            pending_buf: &mut self.pending_buf,
        })
    }

    /// Write all buffered bytes to the destination and flush it without
    /// closing the document.
    ///
    /// Retries cleanly after a temporary destination I/O error without writing
    /// any byte twice.
    ///
    /// # Errors
    ///
    /// Returns any permanent CSV failure or a destination I/O error.
    pub fn flush(&mut self) -> Result<(), Error> {
        self.writer.check_failed()?;
        if !self.writer.is_finished()
            && let Some(tail) = self.writer.flush()?
        {
            self.enqueue_chunk(tail);
        }
        self.drain_pending()?;
        flush_sink(&mut self.output)
    }

    /// Finalize the document, write all remaining buffered bytes, and flush
    /// the destination.
    ///
    /// Borrows `&mut self` so the caller keeps the writer after a destination
    /// error. Call `finish()` again to drain the unwritten suffix. Calling
    /// `finish()` again after success does nothing.
    ///
    /// # Errors
    ///
    /// Returns any permanent CSV failure or a destination I/O error.
    pub fn finish(&mut self) -> Result<(), Error> {
        if self.completed {
            return Ok(());
        }
        self.writer.check_failed()?;
        if let Some(tail) = self.writer.finish_in_place()? {
            self.enqueue_chunk(tail);
        }
        self.drain_pending()?;
        flush_sink(&mut self.output)?;
        self.completed = true;
        Ok(())
    }

    /// Return the destination after [`Self::finish`] succeeds.
    ///
    /// If [`Self::finish`] did not succeed yet, this returns `Err(self)`.
    ///
    /// # Errors
    ///
    /// Returns `Err(self)` when the writer is not finished flushing cleanly.
    #[inline]
    #[expect(clippy::result_large_err, reason = "returns the writer unchanged so callers can retry finish")]
    pub fn into_inner(self) -> Result<W, Self> {
        if self.completed { Ok(self.output) } else { Err(self) }
    }

    /// Consume the writer and return the destination immediately without
    /// flushing buffered bytes.
    #[must_use]
    #[inline]
    pub fn into_inner_unflushed(self) -> W {
        self.output
    }

    fn prepare_write(&mut self) -> Result<(), Error> {
        self.writer.check_failed()?;
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "draining an empty pending view enters no write loop, performs no I/O or allocation, and returns Ok")]
        if !self.pending.is_empty() {
            self.drain_pending()?;
        }
        Ok(())
    }

    fn enqueue_chunk(&mut self, chunk: BytesView) {
        enqueue_pending(&mut self.pending, &mut self.pending_buf, chunk);
    }

    fn drain_pending(&mut self) -> Result<(), Error> {
        write_pending(&mut self.output, &mut self.pending)
    }
}

fn enqueue_pending(pending: &mut BytesView, pending_buf: &mut BytesBuf, chunk: BytesView) {
    if chunk.is_empty() {
        return;
    }
    if pending.is_empty() {
        *pending = chunk;
        return;
    }
    let existing = mem::take(pending);
    #[cfg(test)]
    PENDING_VIEW_REPACKS.with(|count| count.set(count.get() + 1));
    pending_buf.put_bytes(existing);
    pending_buf.put_bytes(chunk);
    let len = pending_buf.len();
    *pending = pending_buf.consume(len);
}

#[inline]
fn enqueue_pending_chunks<I>(pending: &mut BytesView, pending_buf: &mut BytesBuf, chunks: I)
where
    I: IntoIterator<Item = BytesView>,
{
    let mut chunks = chunks.into_iter();
    let Some(first) = chunks.next() else {
        return;
    };
    enqueue_nonempty_chunks(pending, pending_buf, first, chunks);
}

#[cold]
fn enqueue_nonempty_chunks<I>(pending: &mut BytesView, pending_buf: &mut BytesBuf, first: BytesView, rest: I)
where
    I: Iterator<Item = BytesView>,
{
    let mut staged = false;
    for chunk in core::iter::once(first).chain(rest) {
        if chunk.is_empty() {
            continue;
        }
        if !staged && pending.is_empty() {
            *pending = chunk;
            continue;
        }
        if !staged {
            let existing = mem::take(pending);
            #[cfg(test)]
            PENDING_VIEW_REPACKS.with(|count| count.set(count.get() + 1));
            pending_buf.put_bytes(existing);
            staged = true;
        }
        pending_buf.put_bytes(chunk);
    }
    if staged {
        let len = pending_buf.len();
        *pending = pending_buf.consume(len);
    }
}

fn write_pending<W: Write>(output: &mut W, pending: &mut BytesView) -> Result<(), Error> {
    while !pending.is_empty() {
        let slice = pending.first_slice();
        match output.write(slice) {
            Ok(0) => {
                return Err(Error::io(
                    io::Error::new(io::ErrorKind::WriteZero, "failed to write CSV bytes to destination"),
                    Location::UNKNOWN,
                ));
            }
            Ok(written) => {
                let advance = written.min(slice.len());
                pending.advance(advance);
            }
            // #[gamma::skip(match_guard.always_true, match_guard.negate, relational.eq_to_ne, tag = "timeout", reason = "treating non-Interrupted write errors as retryable spins forever on a failing destination")]
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(Error::io(error, Location::UNKNOWN)),
        }
    }
    Ok(())
}

fn flush_sink<W: Write>(output: &mut W) -> Result<(), Error> {
    loop {
        match output.flush() {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(Error::io(error, Location::UNKNOWN)),
        }
    }
}

/// Field-at-a-time record builder over [`IoWriter`].
pub struct PendingIoRecord<'a, 'm, W, F = Dynamic> {
    pending: PendingRecord<'a, 'm, F>,
    output: &'a mut W,
    pending_bytes: &'a mut BytesView,
    pending_buf: &'a mut BytesBuf,
}

impl<W, F: CsvFormat> fmt::Debug for PendingIoRecord<'_, '_, W, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = any::type_name::<Self>()
            .split('<')
            .next()
            .expect("split on a string slice always yields at least one segment")
            .rsplit("::")
            .next()
            .expect("rsplit on a string slice always yields at least one segment");
        f.debug_struct(name).field("pending", &self.pending).finish()
    }
}

impl<W: Write, F: CsvFormat> PendingIoRecord<'_, '_, W, F> {
    /// Append one field to the pending record.
    ///
    /// # Errors
    ///
    /// Currently infallible. Quoting and field-count errors surface from
    /// [`Self::finish`].
    #[inline]
    pub fn write_field(&mut self, field: impl AsRef<[u8]>) -> Result<(), Error> {
        self.pending.write_field(field)
    }

    /// Append an explicit NULL field to the pending record.
    ///
    /// # Errors
    ///
    /// Currently infallible.
    #[inline]
    pub fn write_null(&mut self) -> Result<(), Error> {
        self.pending.write_null()
    }

    /// Commit the pending record and write any full chunks to the destination.
    ///
    /// # Errors
    ///
    /// Returns [`IoPushError::BeforeAccept`] for quoting or field-count errors,
    /// or [`IoPushError::AfterAccept`] for destination I/O errors after the
    /// record was accepted.
    pub fn finish(self) -> Result<(), IoPushError> {
        let chunks = self.pending.finish().map_err(IoPushError::BeforeAccept)?;
        enqueue_pending_chunks(self.pending_bytes, self.pending_buf, chunks);
        write_pending(self.output, self.pending_bytes).map_err(IoPushError::AfterAccept)
    }
}

impl<'m, W: Read + Write + Seek, F: CsvFormat> IoWriter<'m, W, F> {
    /// Resume an existing document in `output` and report whether it already
    /// holds at least one record.
    pub(crate) fn append_resuming(
        mut output: W,
        format: FormatOptions,
        options: EmitOptions,
        memory: &'m (dyn Memory + Sync),
    ) -> Result<(Self, bool), Error> {
        format.validate()?;
        let state = document_state_for(&mut output, format)?;
        let write_bom = if state == DocumentState::Empty {
            format.write_bom
        } else {
            WriteBom::Omit
        };
        let resuming = matches!(state, DocumentState::Started(Some(_)));
        let expected_fields = match (state, options.field_count_policy()) {
            (DocumentState::Started(fields), FieldCount::MatchFirst) => fields,
            _ => None,
        };
        output.seek(SeekFrom::End(0)).map_err(|error| Error::io(error, Location::UNKNOWN))?;
        let adjusted_format = format.write_bom(write_bom);
        let adjusted_options = options.headers(if options.writes_headers() && !resuming {
            WriteHeaders::Auto
        } else {
            WriteHeaders::None
        });
        let mut writer = Self::build(output, adjusted_format, adjusted_options, memory)?;
        writer.writer.set_expected_fields(expected_fields);
        if state != DocumentState::Empty {
            writer.writer.mark_started();
        }
        Ok((writer, resuming))
    }
}

impl<'m, W: Read + Write + Seek> IoWriter<'m, W, Dynamic> {
    /// Append to an existing seekable CSV stream with an explicit format and
    /// emit configuration.
    ///
    /// Makes sure that the existing content ends cleanly on a record boundary.
    /// Suppresses a duplicate BOM or header and keeps the `MatchFirst` width.
    ///
    /// # Errors
    ///
    /// Returns a configuration, parse, I/O, or
    /// [`ErrorKind::UnterminatedRecord`] error.
    pub fn append(output: W, format: FormatOptions, options: EmitOptions, memory: &'m (dyn Memory + Sync)) -> Result<Self, Error> {
        Self::append_resuming(output, format, options, memory).map(|(writer, _)| writer)
    }
}

impl<'m, W: Read + Write + Seek, F: StaticFormat> IoWriter<'m, W, F> {
    /// Append to an existing seekable CSV stream specialized for format `F`.
    ///
    /// # Errors
    ///
    /// Returns a configuration, parse, I/O, or
    /// [`ErrorKind::UnterminatedRecord`] error.
    pub fn new_append(output: W, options: EmitOptions, memory: &'m (dyn Memory + Sync)) -> Result<Self, Error> {
        Self::append_resuming(output, validated::<F>(), options, memory).map(|(writer, _)| writer)
    }
}

impl<'m> IoWriter<'m, File, Dynamic> {
    /// Create a file and build a writer for an explicit format and emit
    /// configuration.
    ///
    /// # Errors
    ///
    /// Returns a configuration or I/O error.
    pub fn create_path(
        path: impl AsRef<Path>,
        format: FormatOptions,
        options: EmitOptions,
        memory: &'m (dyn Memory + Sync),
    ) -> Result<Self, Error> {
        format.validate()?;
        options.validate()?;
        let file = File::create(path).map_err(|error| Error::io(error, Location::START))?;
        Self::build(file, format, options, memory)
    }

    /// Open (or create) a file and build a writer that appends to it.
    ///
    /// # Errors
    ///
    /// Returns a configuration, I/O, parse, or
    /// [`ErrorKind::UnterminatedRecord`] error.
    pub fn append_path(
        path: impl AsRef<Path>,
        format: FormatOptions,
        options: EmitOptions,
        memory: &'m (dyn Memory + Sync),
    ) -> Result<Self, Error> {
        let file = open_append_path(path, format, options)?;
        Self::append(file, format, options, memory)
    }
}

impl<'m, F: StaticFormat> IoWriter<'m, File, F> {
    /// Create a file and build a writer specialized for format `F`.
    ///
    /// # Errors
    ///
    /// Returns a configuration or I/O error.
    pub fn new_path(path: impl AsRef<Path>, options: EmitOptions, memory: &'m (dyn Memory + Sync)) -> Result<Self, Error> {
        let format = validated::<F>();
        options.validate()?;
        let file = File::create(path).map_err(|error| Error::io(error, Location::START))?;
        Self::build(file, format, options, memory)
    }

    /// Open (or create) a file and build an appending writer specialized for
    /// format `F`.
    ///
    /// # Errors
    ///
    /// Returns a configuration, I/O, parse, or
    /// [`ErrorKind::UnterminatedRecord`] error.
    pub fn new_append_path(path: impl AsRef<Path>, options: EmitOptions, memory: &'m (dyn Memory + Sync)) -> Result<Self, Error> {
        let format = validated::<F>();
        let file = open_append_path(path, format, options)?;
        Self::new_append(file, options, memory)
    }
}

pub(crate) fn open_append_path(path: impl AsRef<Path>, format: FormatOptions, options: EmitOptions) -> Result<File, Error> {
    format.validate()?;
    options.validate()?;
    OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(path)
        .map_err(|error| Error::io(error, Location::START))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DocumentState {
    Empty,
    Started(Option<usize>),
}

const APPEND_SCAN_BUFFER_BYTES: usize = 64 * 1024;

fn document_state_for<S: Read + Seek>(file: &mut S, format: FormatOptions) -> Result<DocumentState, Error> {
    let dialect = format.dialect;
    let len = file.seek(SeekFrom::End(0)).map_err(|error| Error::io(error, Location::UNKNOWN))?;
    if usize::try_from(len).ok().and_then(|len| len.checked_add(1)).is_none() {
        return Err(Error::new(ErrorKind::LocationOverflow, Location::UNKNOWN));
    }
    if len == 0 {
        return Ok(DocumentState::Empty);
    }

    let unterminated = || Error::new(ErrorKind::UnterminatedRecord, Location::UNKNOWN);
    let tail = dialect.ending_tail();
    let mut expected = [
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "every byte in the compared expected prefix is overwritten by CR, the terminator and the configured tail")]
        0;
        Tail::MAX + 2
    ];
    expected[0] = b'\r';
    expected[1] = dialect.record_ending.byte();
    expected[2..2 + tail.as_slice().len()].copy_from_slice(tail.as_slice());
    let start = usize::from(dialect.record_ending != RecordEnding::CrLf);
    let expected = &expected[start..2 + tail.as_slice().len()];
    let needed = expected.len();
    if len.cmp(&(BOM.len() as u64)) == Ordering::Equal && !matches!(format.read_bom, ReadBom::Preserve) {
        file.seek(SeekFrom::Start(0)).map_err(|error| Error::io(error, Location::START))?;
        let mut head = [
            // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "read_exact overwrites every compared BOM byte or returns before comparison")]
            0;
            BOM.len()
        ];
        file.read_exact(&mut head).map_err(|error| Error::io(error, Location::START))?;
        if head == BOM {
            if matches!(format.read_bom, ReadBom::Reject) {
                return Err(Error::new(ErrorKind::RejectedBom, Location::START));
            }
            return Ok(DocumentState::Started(None));
        }
    }

    if len < needed as u64 {
        return Err(unterminated());
    }

    file.seek(SeekFrom::Start(len - needed as u64))
        .map_err(|error| Error::io(error, Location::UNKNOWN))?;
    let mut tail_bytes = [
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "read_exact overwrites the entire needed prefix or returns before any tail comparison")]
        0;
        Tail::MAX + 2
    ];
    file.read_exact(&mut tail_bytes[..needed])
        .map_err(|error| Error::io(error, Location::UNKNOWN))?;
    if tail_bytes[..needed] != *expected {
        return Err(unterminated());
    }
    ends_between_records(file, format, len, tail_bytes[needed - 1])?.ok_or_else(unterminated)
}

fn ends_between_records<S: Read + Seek>(file: &mut S, format: FormatOptions, len: u64, last: u8) -> Result<Option<DocumentState>, Error> {
    file.seek(SeekFrom::Start(0)).map_err(|error| Error::io(error, Location::START))?;
    // Append one non-structural probe byte only in memory; the file ends cleanly
    // between records if and only if parsing recognizes a new record starting at `len`.
    let end = [last, field_start_byte(format.dialect)];
    let source = file.by_ref().take(len.saturating_sub(1)).chain(end.as_slice());
    let options = append_scan_options(len);
    let reader = IoReader::<_, Dynamic>::with_options(source, format, options)?;
    #[cfg(test)]
    APPEND_SCAN_CAPACITY.set(reader.window_capacity());
    inspect_existing_records(reader, len)
}

fn append_scan_options(len: u64) -> ParseOptions {
    #[cfg(target_pointer_width = "64")]
    let len = usize::try_from(len).unwrap_or_default();
    #[cfg(not(target_pointer_width = "64"))]
    let len = usize::try_from(len).unwrap_or(APPEND_SCAN_BUFFER_BYTES);
    let buf_cap = len.saturating_add(64).clamp(256, APPEND_SCAN_BUFFER_BYTES);
    ParseOptions::new().headers(Headers::None).buffer_capacity(buf_cap)
}

fn inspect_existing_records<R: Read, F: CsvFormat>(mut reader: IoReader<R, F>, len: u64) -> Result<Option<DocumentState>, Error> {
    let mut first_fields = None;
    loop {
        let next = reader.next_line().and_then(|line| {
            line.map(|mut line| {
                let record = line.record()?;
                Ok((record.byte_range().start, record.len()))
            })
            .transpose()
        });
        match next {
            Ok(Some((start, _))) if u64::try_from(start) == Ok(len) => {
                return Ok(Some(DocumentState::Started(first_fields)));
            }
            Ok(Some((_, fields))) => {
                first_fields.get_or_insert(fields);
            }
            Ok(None) => return Ok(None),
            Err(error) if error.kind() == ErrorKind::UnterminatedQuotedField => return Ok(None),
            Err(error) => return Err(error),
        }
    }
}

fn field_start_byte(dialect: Dialect) -> u8 {
    let escape = match dialect.escape {
        Escape::DoubleQuote => None,
        Escape::Backslash(byte) | Escape::Unquoted(byte) => Some(byte),
        // #[gamma::skip(option.some_to_none, reason = "the Mysql escape is backslash, outside the lowercase a..=z candidate range")]
        Escape::Mysql => Some(
            // #[gamma::skip(literal.byte_to_distinct, literal.byte_to_nul, tag = "equivalent", reason = "backslash, the generated x replacement, and NUL are all outside a..=e; the other four structural exclusions guarantee the selected lowercase byte lies in a..=e")]
            b'\\',
        ),
    };
    // #[gamma::skip(collection.reverse_array, reason = "this array is used only for contains membership; reversing it cannot change the selected byte")]
    let structural = [
        Some(dialect.delimiter),
        Some(dialect.quote),
        Some(dialect.record_ending.byte()),
        escape,
        dialect.comment,
    ];
    // #[gamma::skip(range.inclusive_to_exclusive, reason = "five structural exclusions leave at least one of a..=f available, so z is never reached")]
    let candidate = (b'a'
        ..=
        // #[gamma::skip(literal.byte_to_distinct, tag = "equivalent", reason = "at most five structural exclusions place the first free lowercase byte at or below f, so an upper bound of x selects the same byte")]
        b'z')
        .find(|byte| !structural.contains(&Some(*byte)));
    // #[gamma::skip(fallback.unwrap_or_to_default, literal.byte_to_distinct, literal.byte_to_nul, tag = "equivalent", reason = "26 lowercase candidates and at most five exclusions guarantee Some; this fallback is unreachable")]
    candidate.unwrap_or(b'a')
}

#[cfg(test)]
mod remediation_tests;

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    struct FaultySource {
        input: Cursor<Vec<u8>>,
        seek_calls: usize,
        read_calls: usize,
        fail_seek: Option<usize>,
        fail_read: Option<usize>,
        reported_len: Option<u64>,
    }

    impl FaultySource {
        fn new(input: &[u8]) -> Self {
            Self {
                input: Cursor::new(input.to_vec()),
                seek_calls: 0,
                read_calls: 0,
                fail_seek: None,
                fail_read: None,
                reported_len: None,
            }
        }
    }

    impl Read for FaultySource {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let call = self.read_calls;
            self.read_calls += 1;
            if self.fail_read == Some(call) {
                return Err(io::Error::other("injected read failure"));
            }
            self.input.read(buf)
        }
    }

    impl Seek for FaultySource {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            let call = self.seek_calls;
            self.seek_calls += 1;
            if self.fail_seek == Some(call) {
                return Err(io::Error::other("injected seek failure"));
            }
            if pos == SeekFrom::End(0)
                && let Some(len) = self.reported_len
            {
                return Ok(len);
            }
            self.input.seek(pos)
        }
    }

    #[test]
    fn append_inspection_propagates_head_tail_and_scan_io_failures() {
        for (input, fail_seek, fail_read, location) in [
            (BOM, Some(1), None, Location::START),
            (BOM, None, Some(0), Location::START),
            (b"a\n".as_slice(), Some(1), None, Location::UNKNOWN),
            (b"a\n".as_slice(), None, Some(0), Location::UNKNOWN),
            (b"a\n".as_slice(), Some(2), None, Location::START),
        ] {
            let mut source = FaultySource::new(input);
            source.fail_seek = fail_seek;
            source.fail_read = fail_read;
            let error = document_state_for(&mut source, FormatOptions::CSV).expect_err("append inspection must return the I/O error");
            assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::Other));
            assert_eq!(error.location(), location);
        }
    }

    #[test]
    fn append_inspection_rejects_an_unrepresentable_file_length() {
        let mut source = FaultySource::new(b"");
        source.reported_len = Some(u64::MAX);
        let error = document_state_for(&mut source, FormatOptions::CSV).expect_err("length plus lookahead cannot fit");
        assert_eq!(error.kind(), ErrorKind::LocationOverflow);
        assert_eq!(source.seek_calls, 1);
        assert_eq!(source.read_calls, 0);
    }

    #[test]
    #[cfg(any(test, feature = "multibyte"))]
    fn append_inspection_requires_the_complete_multibyte_ending() {
        let format = FormatOptions::CSV.record_ending_sequence(b"<E>;");
        for input in [b"value<E>;".as_slice(), b"<E>;"] {
            assert!(matches!(
                document_state_for(&mut Cursor::new(input), format).expect("record boundary"),
                DocumentState::Started(_)
            ));
        }
        for input in [b"value<x>;".as_slice(), b"value<Ex;", b">;", b"value<E>"] {
            let error = document_state_for(&mut Cursor::new(input), format).expect_err("not a complete record ending");
            assert_eq!(error.kind(), ErrorKind::UnterminatedRecord);
        }
    }

    #[test]
    fn append_inspection_honors_read_bom_reject_on_bom_only_and_non_empty_targets() {
        let format = FormatOptions::CSV.read_bom(ReadBom::Reject);
        for input in [b"\xEF\xBB\xBF".as_slice(), b"\xEF\xBB\xBFa,b\n".as_slice()] {
            let error = document_state_for(&mut Cursor::new(input), format).expect_err("ReadBom::Reject must reject BOM targets");
            assert_eq!(error.kind(), ErrorKind::RejectedBom);
            assert_eq!(error.location(), Location::START);
        }
    }
}
