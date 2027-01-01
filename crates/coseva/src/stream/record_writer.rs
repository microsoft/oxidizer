// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Sans-I/O chunked CSV writer.
//!
//! [`RecordWriter`] encodes CSV records into pooled
//! [`BytesView`](https://docs.rs/bytesbuf/latest/bytesbuf/struct.BytesView.html)
//! chunks allocated from a caller-provided
//! [`bytesbuf::mem::Memory`](https://docs.rs/bytesbuf/latest/bytesbuf/mem/trait.Memory.html)
//! without performing I/O. Every record push returns a [`WriterChunks`]
//! iterator that yields any complete chunks of `output_chunk_size` bytes.
//! Dropping [`WriterChunks`] before it yields `None` cancels the writer with
//! [`ErrorKind::Cancelled`]. [`RecordWriter::finish`] consumes the writer and
//! returns the final partial chunk, if any.

#[cfg(not(any(test, feature = "std")))]
use alloc::vec::Vec;
#[cfg(test)]
use core::cell::Cell;
use core::iter::FusedIterator;
use core::marker::PhantomData;
use core::{any, fmt, mem};

use bytesbuf::BytesView;
use bytesbuf::mem::Memory;
use coseva_unsafe::{bytes, storage};
#[cfg(any(test, feature = "serde"))]
use serde::Serialize;

use crate::config::{Dialect, EmitOptions, FieldCount, FormatOptions, Headers, Nulls, ParseOptions, Quoting, WriteBom};
#[cfg(any(test, feature = "index"))]
use crate::emit::CountedSink;
use crate::emit::{
    DirectEncodeFormat, DirectEncodeVisitor, emit_nullable_record, emit_record, fmt_dialect, fmt_nulls, validate_field_count,
    write_csv_record_slices, write_dialect,
};
#[cfg(any(test, feature = "serde"))]
use crate::emit::{SerdeHeaderState, emit_nullable_record_runtime, fmt_quoting};
use crate::encoding::CsvEncode;
use crate::format::{Csv, CsvFormat, Dynamic, StaticFormat, same_format, validated};
use crate::reclaim::reclaim;
#[cfg(any(test, feature = "serde"))]
use crate::serde::{serialize_direct, serialize_direct_with_headers};
use crate::stream::adapters::SliceReader;
use crate::stream::chunk_buffer::ChunkBuffer;
use crate::{ByteRecord, Error, ErrorKind, Location, TextRecord};
#[cfg(test)]
std::thread_local! {
    static CSV_STORAGE_APPENDS: Cell<usize> = const { Cell::new(0) };
}

fn reclaim_live<T>(buffer: &mut Vec<T>) {
    let live = buffer.len();
    reclaim(buffer, live);
}

/// Guard framing one record into `buffer`. Dropping rolls back on panic or
/// error.
struct RecordFrame<'buffer> {
    buffer: &'buffer mut Vec<u8>,
    start: usize,
}

impl<'buffer> RecordFrame<'buffer> {
    fn open(buffer: &'buffer mut Vec<u8>) -> Self {
        let start = buffer.len();
        Self { buffer, start }
    }

    const fn buffer(&mut self) -> &mut Vec<u8> {
        self.buffer
    }

    fn close(self) -> usize {
        let start = self.start;
        mem::forget(self);
        start
    }
}

impl Drop for RecordFrame<'_> {
    fn drop(&mut self) {
        self.buffer.truncate(self.start);
    }
}

/// Shared single-buffer CSV encoder core.
///
/// Used as the staging encoder inside [`RecordWriter`] and directly by
/// [`crate::encode_to_vec`] / [`crate::encode_to_segments`].
#[derive(Debug)]
pub(crate) struct RecordCore<F = Dynamic> {
    buffer: Vec<u8>,
    direct_format: DirectEncodeFormat,
    bom: WriteBom,
    field_count: FieldCount,
    expected_fields: Option<usize>,
    started: bool,
    #[cfg(any(test, feature = "serde"))]
    serde_headers: SerdeHeaderState,
    #[cfg(any(test, feature = "serde"))]
    serde_header: ByteRecord,
    #[cfg(any(test, feature = "serde"))]
    serde_scratch: Vec<u8>,
    format: PhantomData<fn() -> F>,
}

impl<F: CsvFormat> RecordCore<F> {
    pub(crate) fn build(buffer: Vec<u8>, format: FormatOptions, options: EmitOptions) -> Result<Self, Error> {
        format.validate()?;
        let expected_fields = Self::existing_field_count(&buffer, format, options)?;
        let mut core = Self::from_config(
            buffer,
            write_dialect(format),
            format.quoting,
            format.write_bom,
            format.nulls,
            options.field_count_policy(),
            options.writes_headers(),
        );
        core.expected_fields = expected_fields;
        Ok(core)
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the static format must fold before selecting the non-null encoding path"
    )]
    fn fmt_dialect(&self) -> Dialect {
        fmt_dialect::<F>(self.direct_format.dialect())
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the static format must fold before selecting the non-null encoding path"
    )]
    fn fmt_nulls(&self) -> Nulls {
        fmt_nulls::<F>(self.direct_format.nulls())
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining folds the static WriteBom::Omit branch away at every commit call site"
    )]
    // #[gamma::skip(parameter.default_shadow, tag = "equivalent", reason = "the first successful commit has start zero; all later commits are already started and never read this sole value parameter")]
    fn commit(&mut self, start: usize) {
        if !self.started {
            // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "A static Omit format also has bom Omit: the cold fallback performs the same started assignment without splicing, allocating, or scanning")]
            if matches!(F::OPTIONS, Some(format) if matches!(format.write_bom, WriteBom::Omit)) {
                self.started = true;
            } else {
                self.commit_with_bom(start);
            }
        }
    }

    #[cold]
    // #[gamma::skip(parameter.default_shadow, tag = "equivalent", reason = "Only the first successful commit reaches this helper, whose record starts at byte zero; later commits never call it")]
    fn commit_with_bom(&mut self, start: usize) {
        self.started = true;
        if self.bom == WriteBom::Emit {
            debug_assert_eq!(start, 0, "the document opens on the first committed record");
            self.buffer.splice(0..0, b"\xEF\xBB\xBF".iter().copied());
        }
    }

    fn finish_record(&mut self, start: usize, encoded: Result<usize, Error>) -> Result<(), Error> {
        let field_count = match encoded {
            Ok(field_count) => field_count,
            Err(error) => {
                self.rollback(start);
                return Err(error);
            }
        };
        if let Err(error) = validate_field_count(self.field_count, &mut self.expected_fields, field_count) {
            self.rollback(start);
            return Err(error);
        }
        self.commit(start);
        Ok(())
    }

    fn emit_record<I, T>(&mut self, fields: I) -> Result<(), Error>
    where
        I: IntoIterator<Item = T>,
        T: AsRef<[u8]>,
    {
        let plain = self.fmt_nulls() == Nulls::None && !self.fmt_dialect().escape.escapes_unquoted();
        let mut frame = RecordFrame::open(&mut self.buffer);
        let encoded = if plain {
            emit_record::<F, _, _, _>(frame.buffer(), self.direct_format.dialect(), self.direct_format.quoting(), fields)
        } else {
            emit_nullable_record::<F, _, _, _>(
                frame.buffer(),
                self.direct_format.dialect(),
                self.direct_format.quoting(),
                self.direct_format.nulls(),
                fields.into_iter().map(Some),
            )
        };
        let start = frame.close();
        self.finish_record(start, encoded)
    }

    fn emit_slices(&mut self, fields: &[&[u8]]) -> Result<(), Error> {
        let emit: fn(&mut Self, &[&[u8]]) -> Result<(), Error> = const {
            if matches!(F::OPTIONS, Some(options) if same_format(options, FormatOptions::CSV)) {
                Self::emit_csv_slices
            } else {
                |core, fields| core.emit_record(fields.iter().copied())
            }
        };
        emit(self, fields)
    }

    fn emit_csv_slices(&mut self, fields: &[&[u8]]) -> Result<(), Error> {
        validate_field_count(self.field_count, &mut self.expected_fields, fields.len())?;
        let start = self.buffer.len();
        write_csv_record_slices(&mut self.buffer, fields)?;
        // #[gamma::skip(expr.increment, tag = "equivalent", reason = "emit_slices selects this helper only for static CSV with BOM omitted; commit never reads its start argument for that format")]
        self.commit(start);
        Ok(())
    }

    fn emit_nullable_record<I, T>(&mut self, fields: I) -> Result<(), Error>
    where
        I: IntoIterator<Item = Option<T>>,
        T: AsRef<[u8]>,
    {
        let mut frame = RecordFrame::open(&mut self.buffer);
        let encoded = emit_nullable_record::<F, _, _, _>(
            frame.buffer(),
            self.direct_format.dialect(),
            self.direct_format.quoting(),
            self.direct_format.nulls(),
            fields,
        );
        let start = frame.close();
        self.finish_record(start, encoded)
    }

    fn emit_csv_storage(&mut self, storage: &storage::RecordStorage) -> Result<(), Error> {
        validate_field_count(self.field_count, &mut self.expected_fields, storage.len())?;
        let start = self.buffer.len();
        #[cfg(test)]
        CSV_STORAGE_APPENDS.with(|count| count.set(count.get() + 1));
        bytes::append_csv_storage(&mut self.buffer, storage);
        self.commit(start);
        Ok(())
    }

    fn emit_byte_record(&mut self, record: &ByteRecord) -> Result<(), Error> {
        if record.null_aware() {
            self.emit_nullable_record((0..record.len()).map(|index| {
                if record.is_null(index) == Some(true) {
                    None
                } else {
                    record.get(index)
                }
            }))
        } else if
        // #[gamma::skip(logical.or_remove_left, tag = "equivalent", reason = "Static CSV construction also sets csv_necessary in direct_format, so removing its redundant constant term preserves the same native append, errors, and allocations")]
        const { matches!(F::OPTIONS, Some(options) if same_format(options, FormatOptions::CSV)) }
            || self.direct_format.csv_necessary()
        {
            self.emit_csv_storage(&record.storage)
        } else {
            self.emit_record(record.iter())
        }
    }

    fn emit_text_record(&mut self, record: &TextRecord) -> Result<(), Error> {
        if record.null_aware() {
            self.emit_nullable_record((0..record.len()).map(|index| {
                if record.is_null(index) == Some(true) {
                    None
                } else {
                    record.get(index).map(str::as_bytes)
                }
            }))
        } else if
        // #[gamma::skip(logical.or_remove_left, tag = "equivalent", reason = "Static CSV construction also sets csv_necessary in direct_format, so removing its redundant constant term preserves the same native append, errors, and allocations")]
        const { matches!(F::OPTIONS, Some(options) if same_format(options, FormatOptions::CSV)) }
            || self.direct_format.csv_necessary()
        {
            self.emit_csv_storage(record.storage())
        } else {
            self.emit_record(record.iter())
        }
    }

    #[cfg(any(test, feature = "std"))]
    pub(crate) const fn buffer_mut(&mut self) -> &mut Vec<u8> {
        &mut self.buffer
    }

    pub(crate) fn into_vec(self) -> Vec<u8> {
        self.buffer
    }

    pub(crate) fn encode_header<T: CsvEncode>(&mut self) -> Result<(), Error> {
        self.emit_record(T::field_names())
    }

    pub(crate) fn encode<T: CsvEncode>(&mut self, value: &T) -> Result<(), Error> {
        let mut frame = RecordFrame::open(&mut self.buffer);
        let result = if const { F::OPTIONS.is_none() } && self.direct_format.csv_necessary() {
            let mut visitor = DirectEncodeVisitor::<Csv, _>::new(frame.buffer(), self.direct_format);
            value.csv_encode(&mut visitor).map(|()| visitor.finish())
        } else {
            let mut visitor = DirectEncodeVisitor::<F, _>::new(frame.buffer(), self.direct_format);
            value.csv_encode(&mut visitor).map(|()| visitor.finish())
        };
        let start = frame.close();
        self.finish_record(start, result)
    }

    #[cfg(any(test, feature = "index"))]
    pub(crate) fn encode_counted<T: CsvEncode>(&mut self, value: &T) -> Result<(usize, u64), Error> {
        let mut frame = RecordFrame::open(&mut self.buffer);
        let mut sink = CountedSink {
            buffer: frame.buffer(),
            newlines: 0,
        };
        let result = if const { F::OPTIONS.is_none() } && self.direct_format.csv_necessary() {
            let mut visitor = DirectEncodeVisitor::<Csv, _>::new(&mut sink, self.direct_format);
            value.csv_encode(&mut visitor).map(|()| visitor.finish())
        } else {
            let mut visitor = DirectEncodeVisitor::<F, _>::new(&mut sink, self.direct_format);
            value.csv_encode(&mut visitor).map(|()| visitor.finish())
        };
        let newlines = sink.newlines;
        let start = frame.close();
        let fields = result.inspect_err(|_| self.rollback(start))?;
        self.finish_record(start, Ok(fields))?;
        Ok((fields, newlines))
    }

    fn begin_pending_record(&self) -> usize {
        self.buffer.len()
    }

    fn write_pending_field(&mut self, field_count: &mut usize, only_empty: &mut bool, field: &[u8]) -> Result<(), Error> {
        let mut visitor = DirectEncodeVisitor::<F, Vec<u8>>::resume(
            &mut self.buffer,
            self.direct_format,
            // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "this visitor only writes a field and returns state; record_start is read only by finish, which is never invoked here")]
            0,
            *field_count,
            *only_empty,
        );
        let result = visitor.write_field(field);
        (*field_count, *only_empty) = visitor.state();
        result
    }

    fn write_pending_null(&mut self, field_count: &mut usize, only_empty: &mut bool) {
        let mut visitor = DirectEncodeVisitor::<F, Vec<u8>>::resume(
            &mut self.buffer,
            self.direct_format,
            // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "this visitor only writes a NULL field and returns state; record_start is read only by finish, which is never invoked here")]
            0,
            *field_count,
            *only_empty,
        );
        visitor.write_null_field();
        (*field_count, *only_empty) = visitor.state();
    }

    fn finish_pending_record(
        &mut self,
        start: usize,
        field_count: usize,
        only_empty: bool,
        deferred_error: Option<Error>,
    ) -> Result<(), Error> {
        if let Some(error) = deferred_error {
            self.rollback(start);
            return Err(error);
        }
        let visitor = DirectEncodeVisitor::<F, Vec<u8>>::resume(&mut self.buffer, self.direct_format, start, field_count, only_empty);
        let fields = visitor.finish();
        self.finish_record(start, Ok(fields))
    }

    #[cfg(any(test, feature = "serde"))]
    pub(crate) fn serialize<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        if self.serde_headers == SerdeHeaderState::Pending {
            self.serialize_first_with_headers(value)
        } else {
            let allow_nested = self.serde_headers == SerdeHeaderState::Disabled;
            self.serialize_direct_record(value, allow_nested)
        }
    }

    #[cfg(any(test, feature = "serde"))]
    fn serialize_direct_record<T: Serialize + ?Sized>(&mut self, value: &T, allow_nested: bool) -> Result<(), Error> {
        let mut scratch = mem::take(&mut self.serde_scratch);
        let mut frame = RecordFrame::open(&mut self.buffer);
        let encoded = if const { F::OPTIONS.is_none() } && self.direct_format.csv_necessary() {
            serialize_direct::<T, Csv, _>(value, frame.buffer(), self.direct_format, &mut scratch, allow_nested)
        } else {
            serialize_direct::<T, F, _>(value, frame.buffer(), self.direct_format, &mut scratch, allow_nested)
        };
        let start = frame.close();
        self.serde_scratch = scratch;
        self.finish_record(start, encoded)
    }

    #[cfg(any(test, feature = "serde"))]
    fn serialize_first_with_headers<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        let mut scratch = mem::take(&mut self.serde_scratch);
        let mut headers = mem::take(&mut self.serde_header);
        let mut frame = RecordFrame::open(&mut self.buffer);
        let outcome = serialize_direct_with_headers::<T, F, _>(value, frame.buffer(), self.direct_format, &mut scratch, &mut headers);
        let start = frame.close();
        self.serde_scratch = scratch;
        let result = self.commit_first_with_headers(start, &headers, outcome);
        self.serde_header = headers;
        if result.is_ok() {
            self.serde_headers = SerdeHeaderState::Written;
        }
        result
    }

    #[cfg(any(test, feature = "serde"))]
    fn commit_first_with_headers(
        &mut self,
        start: usize,
        headers: &ByteRecord,
        outcome: Result<(bool, usize), Error>,
    ) -> Result<(), Error> {
        let (named, data_count) = match outcome {
            Ok(pair) => pair,
            Err(error) => {
                self.rollback(start);
                return Err(error);
            }
        };
        let mut expected = self.expected_fields;
        if named {
            let mut header_bytes = Vec::new();
            let header_count = match emit_nullable_record_runtime(
                &mut header_bytes,
                fmt_dialect::<F>(self.direct_format.dialect()),
                fmt_quoting::<F>(self.direct_format.quoting()),
                fmt_nulls::<F>(self.direct_format.nulls()),
                headers.iter().map(Some),
            ) {
                Ok(count) => count,
                Err(error) => {
                    self.rollback(start);
                    return Err(error);
                }
            };
            if let Err(error) = validate_field_count(self.field_count, &mut expected, header_count) {
                self.rollback(start);
                return Err(error);
            }
            self.buffer.splice(start..start, header_bytes);
        } else if let Err(error) = validate_field_count(self.field_count, &mut expected, data_count) {
            self.rollback(start);
            return Err(error);
        }
        self.expected_fields = expected;
        self.commit(start);
        Ok(())
    }
}

impl<F> RecordCore<F> {
    fn from_config(
        buffer: Vec<u8>,
        dialect: Dialect,
        quoting: Quoting,
        bom: WriteBom,
        nulls: Nulls,
        field_count: FieldCount,
        #[cfg_attr(
            not(any(test, feature = "serde")),
            expect(unused_variables, reason = "header state is tracked only for Serde")
        )]
        has_headers: bool,
    ) -> Self {
        let started = !buffer.is_empty();
        let direct_format = DirectEncodeFormat::new(dialect, quoting, nulls);
        Self {
            buffer,
            direct_format,
            bom,
            field_count,
            expected_fields: None,
            started,
            format: PhantomData,
            #[cfg(any(test, feature = "serde"))]
            serde_headers: if !has_headers {
                SerdeHeaderState::Disabled
            } else if started {
                SerdeHeaderState::Written
            } else {
                SerdeHeaderState::Pending
            },
            #[cfg(any(test, feature = "serde"))]
            serde_header: ByteRecord::new(),
            #[cfg(any(test, feature = "serde"))]
            serde_scratch: Vec::new(),
        }
    }

    fn existing_field_count(buffer: &[u8], format: FormatOptions, options: EmitOptions) -> Result<Option<usize>, Error> {
        match (buffer.is_empty(), options.field_count_policy()) {
            (_, FieldCount::Flexible | FieldCount::Exact(_)) | (true, FieldCount::MatchFirst) => {
                return Ok(None);
            }
            (false, FieldCount::MatchFirst) => {}
        }
        let parse_options = ParseOptions::new().headers(Headers::None);
        let mut reader = SliceReader::<Dynamic>::build(buffer, format, parse_options)?;
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "Construction already rejects BOM and configuration errors; with no headers, flexible width, and no previous line, this first lazy next_line only positions and record below performs validation")]
        match reader.next_line()? {
            Some(mut line) => Ok(Some(line.record()?.len())),
            None => Ok(None),
        }
    }

    #[cfg(any(test, feature = "std"))]
    const fn set_expected_fields(&mut self, expected_fields: Option<usize>) {
        self.expected_fields = expected_fields;
    }

    #[cfg(any(test, feature = "std"))]
    const fn mark_started(&mut self) {
        self.started = true;
    }

    pub(crate) fn buffer(&self) -> &[u8] {
        &self.buffer
    }

    #[cfg(any(test, feature = "std"))]
    pub(crate) const fn len(&self) -> usize {
        self.buffer.len()
    }

    #[cfg(any(test, feature = "std"))]
    pub(crate) fn clear(&mut self) {
        self.buffer.clear();
        self.reclaim_staging();
    }

    fn reclaim_staging(&mut self) {
        reclaim_live(&mut self.buffer);
        self.reclaim_scratch();
    }

    fn clear_staging(&mut self) {
        self.buffer.clear();
    }

    fn rollback(&mut self, start: usize) {
        self.buffer.truncate(start);
    }

    #[cfg(any(test, feature = "serde"))]
    fn reclaim_scratch(&mut self) {
        reclaim_live(&mut self.serde_scratch);
        self.serde_header.reclaim();
    }

    #[cfg(not(any(test, feature = "serde")))]
    #[expect(
        clippy::unused_self,
        clippy::needless_pass_by_ref_mut,
        reason = "no-op stub matching the serde build's method signature"
    )]
    const fn reclaim_scratch(&mut self) {}
}

/// Sans-I/O chunked CSV writer.
#[doc = ""]
#[cfg_attr(
    any(test, feature = "serde"),
    doc = "Feed records with [`Self::push`], [`Self::push_byte_record`], [`Self::push_text_record`], [`Self::push_encoded`], [`Self::push_serialized`], or [`Self::begin_record`]."
)]
#[cfg_attr(
    not(any(test, feature = "serde")),
    doc = "Feed records with [`Self::push`], [`Self::push_byte_record`], [`Self::push_text_record`], [`Self::push_encoded`], `push_serialized` (with the `serde` feature), or [`Self::begin_record`]."
)]
/// Each push appends the encoded record to the buffered byte stream and
/// returns a [`WriterChunks`] iterator that yields every complete
/// [`EmitOptions::output_chunk_size`] chunk currently available. Chunks are
/// byte-sized rather than record-aligned, so a chunk may split a record or
/// span multiple records. Drain the iterator through `None` before dropping
/// it. If you drop it early, the writer cancels with
/// [`ErrorKind::Cancelled`](crate::ErrorKind::Cancelled).
///
/// Call [`Self::flush`] to emit a partial buffered chunk without closing the
/// document. Call [`Self::finish`] to consume the writer and return the final
/// chunk.
///
/// `finish` takes `self` by value, so the compiler rejects pushes after
/// [`Self::finish`]:
///
/// ```compile_fail
/// use bytesbuf::mem::GlobalPool;
/// use coseva::config::EmitOptions;
/// use coseva::format::Csv;
/// use coseva::stream::RecordWriter;
///
/// let memory = GlobalPool::new();
/// let mut writer = RecordWriter::<Csv>::new(EmitOptions::new(), &memory).unwrap();
/// let _tail = writer.finish().unwrap();
/// let _again = writer.push(["a", "b"]);
/// ```
///
/// # Examples
///
/// ```
/// use bytesbuf::mem::GlobalPool;
/// use coseva::config::EmitOptions;
/// use coseva::format::Csv;
/// use coseva::stream::RecordWriter;
///
/// let memory = GlobalPool::new();
/// let mut writer = RecordWriter::<Csv>::new(EmitOptions::new(), &memory)?;
/// let mut out = Vec::new();
///
/// for row in [["city", "pop"], ["Boston", "650706"]] {
///     for chunk in writer.push(row)? {
///         out.extend_from_slice(&chunk.to_vec());
///     }
/// }
/// if let Some(tail) = writer.finish()? {
///     out.extend_from_slice(&tail.to_vec());
/// }
/// assert_eq!(out, b"city,pop\nBoston,650706\n");
/// # Ok::<(), coseva::Error>(())
/// ```
pub struct RecordWriter<'m, F = Dynamic> {
    core: RecordCore<F>,
    chunks: ChunkBuffer<'m>,
    failure: Option<Error>,
    active: bool,
    finished: bool,
}

impl<F> RecordWriter<'_, F> {
    pub(super) fn pending_bytes(&self) -> usize {
        self.core.buffer().len() + self.chunks.buffered_bytes()
    }

    pub(super) const fn is_failed(&self) -> bool {
        self.failure.is_some()
    }
}

impl<F> core::fmt::Debug for RecordWriter<'_, F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RecordWriter")
            .field("pending_bytes", &self.pending_bytes())
            .field("active", &self.active)
            .field("finished", &self.finished)
            .field("failed", &self.is_failed())
            .finish_non_exhaustive()
    }
}

impl<'m> RecordWriter<'m, Dynamic> {
    /// Create a chunked writer for an explicit format and emit configuration.
    ///
    /// Allocates output buffers from `memory`.
    ///
    /// # Errors
    ///
    /// Returns a configuration error when `format` or `options` is invalid.
    #[inline]
    pub fn with_options(format: FormatOptions, options: EmitOptions, memory: &'m (dyn Memory + Sync)) -> Result<Self, Error> {
        Self::build(format, options, memory)
    }
}

impl<'m, F: StaticFormat> RecordWriter<'m, F> {
    /// Create a chunked writer specialized for compile-time format `F`.
    ///
    /// Allocates output buffers from `memory`.
    ///
    /// # Errors
    ///
    /// Returns an error when `options` is invalid.
    #[inline]
    pub fn new(options: EmitOptions, memory: &'m (dyn Memory + Sync)) -> Result<Self, Error> {
        Self::build(validated::<F>(), options, memory)
    }
}

impl<'m, F: CsvFormat> RecordWriter<'m, F> {
    pub(super) fn build(format: FormatOptions, options: EmitOptions, memory: &'m (dyn Memory + Sync)) -> Result<Self, Error> {
        options.validate()?;
        let chunk_size = options.chunk_size();
        let core = RecordCore::build(Vec::new(), format, options)?;
        Ok(Self {
            core,
            chunks: ChunkBuffer::new(memory, chunk_size),
            failure: None,
            active: false,
            finished: false,
        })
    }

    /// Encode one record and return an iterator over any full chunks produced.
    ///
    /// # Errors
    ///
    /// Returns an error when a field violates the quoting or field-count
    /// policy, or replays an earlier latched error.
    #[inline]
    pub fn push<I, T>(&mut self, fields: I) -> Result<WriterChunks<'_, 'm, F>, Error>
    where
        I: IntoIterator<Item = T>,
        T: AsRef<[u8]>,
    {
        self.push_with(|core| core.emit_record(fields))
    }

    /// Encode one record from byte slices and return an iterator over any full
    /// chunks produced.
    ///
    /// # Errors
    ///
    /// Returns an error when a field violates the quoting or field-count
    /// policy, or replays an earlier latched error.
    #[inline]
    pub fn push_slices(&mut self, fields: &[&[u8]]) -> Result<WriterChunks<'_, 'm, F>, Error> {
        self.push_with(|core| core.emit_slices(fields))
    }

    /// Encode one nullable record and return an iterator over any full chunks
    /// produced.
    ///
    /// # Errors
    ///
    /// Returns an error when a field cannot be represented or violates the
    /// field-count policy, or replays an earlier latched error.
    #[inline]
    pub fn push_nullable<I, T>(&mut self, fields: I) -> Result<WriterChunks<'_, 'm, F>, Error>
    where
        I: IntoIterator<Item = Option<T>>,
        T: AsRef<[u8]>,
    {
        self.push_with(|core| core.emit_nullable_record(fields))
    }

    /// Encode one [`ByteRecord`] and return an iterator over any full chunks
    /// produced.
    ///
    /// # Errors
    ///
    /// Returns an error when a field violates the quoting or field-count
    /// policy, or replays an earlier latched error.
    #[inline]
    pub fn push_byte_record(&mut self, record: &ByteRecord) -> Result<WriterChunks<'_, 'm, F>, Error> {
        self.push_with(|core| core.emit_byte_record(record))
    }

    /// Encode one [`TextRecord`] and return an iterator over any full chunks
    /// produced.
    ///
    /// # Errors
    ///
    /// Returns an error when a field violates the quoting or field-count
    /// policy, or replays an earlier latched error.
    #[inline]
    pub fn push_text_record(&mut self, record: &TextRecord) -> Result<WriterChunks<'_, 'm, F>, Error> {
        self.push_with(|core| core.emit_text_record(record))
    }

    /// Encode the static header row declared by `T`.
    ///
    /// # Errors
    ///
    /// Returns an error when a header name violates the quoting or field-count
    /// policy, or replays an earlier latched error.
    #[inline]
    pub fn push_header<T: CsvEncode>(&mut self) -> Result<WriterChunks<'_, 'm, F>, Error> {
        self.push_with(RecordCore::encode_header::<T>)
    }

    /// Encode one [`CsvEncode`] value and return an iterator over any full
    /// chunks produced.
    ///
    /// # Errors
    ///
    /// Returns a typed encoding or field-count error, or replays an earlier
    /// latched error.
    #[inline]
    pub fn push_encoded<T: CsvEncode>(&mut self, value: &T) -> Result<WriterChunks<'_, 'm, F>, Error> {
        self.push_with(|core| core.encode(value))
    }

    /// Serialize one Serde value and return an iterator over any full chunks
    /// produced.
    ///
    /// When [`WriteHeaders::Auto`](crate::config::WriteHeaders::Auto) is set,
    /// only the first successfully serialized value consumes automatic header
    /// generation, writing a header row before the data row only when that
    /// value is a named struct. Ordinary non-Serde pushes (including manual
    /// header rows) do not consume that opportunity, so serialize the intended
    /// struct first or configure
    /// [`WriteHeaders::None`](crate::config::WriteHeaders::None) when mixing
    /// manual headers or non-Serde pushes.
    ///
    /// # Errors
    ///
    /// Returns a serialization, record-frame, or field-count error, or replays
    /// an earlier latched error.
    #[cfg(any(test, feature = "serde"))]
    #[inline]
    pub fn push_serialized<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<WriterChunks<'_, 'm, F>, Error> {
        self.push_with(|core| core.serialize(value))
    }

    fn push_with<Emit>(&mut self, emit: Emit) -> Result<WriterChunks<'_, 'm, F>, Error>
    where
        Emit: FnOnce(&mut RecordCore<F>) -> Result<(), Error>,
    {
        self.prepare_push()?;
        let result = emit(&mut self.core);
        self.finish_push(result)
    }

    /// Start a field-at-a-time record builder.
    ///
    /// Dropping the returned [`PendingRecord`] without calling
    /// [`PendingRecord::finish`] rolls back all fields written to it without
    /// canceling the writer.
    ///
    /// # Errors
    ///
    /// Replays an earlier latched error or returns [`ErrorKind::Cancelled`](crate::ErrorKind::Cancelled)
    /// if a previous [`WriterChunks`] iterator was forgotten.
    pub fn begin_record(&mut self) -> Result<PendingRecord<'_, 'm, F>, Error> {
        self.prepare_push()?;
        Ok(PendingRecord::new(self))
    }

    /// Flush all currently buffered bytes as a single
    /// [`BytesView`](https://docs.rs/bytesbuf/latest/bytesbuf/struct.BytesView.html)
    /// without closing the document.
    ///
    /// Returns `Ok(None)` when no bytes are buffered.
    ///
    /// # Errors
    ///
    /// Replays an earlier latched error or returns [`ErrorKind::Cancelled`](crate::ErrorKind::Cancelled)
    /// if a previous [`WriterChunks`] iterator was forgotten.
    pub fn flush(&mut self) -> Result<Option<BytesView>, Error> {
        self.prepare_push()?;
        self.core.reclaim_staging();
        Ok(self.chunks.take_all())
    }

    /// Finalize the document, consume the writer, and return any remaining
    /// buffered bytes.
    ///
    /// Pushing additional records after `finish` fails to compile because
    /// `finish` takes `self` by value:
    ///
    /// ```compile_fail,E0382
    /// use bytesbuf::mem::GlobalPool;
    /// use coseva::config::EmitOptions;
    /// use coseva::format::Csv;
    /// use coseva::stream::RecordWriter;
    ///
    /// let memory = GlobalPool::new();
    /// let mut writer = RecordWriter::<Csv>::new(EmitOptions::new(), &memory).unwrap();
    /// let _tail = writer.finish().unwrap();
    /// let _again = writer.push(["a", "b"]);
    /// ```
    ///
    /// # Errors
    ///
    /// Replays an earlier latched error or returns [`ErrorKind::Cancelled`](crate::ErrorKind::Cancelled)
    /// if a previous [`WriterChunks`] iterator was forgotten.
    #[inline]
    pub fn finish(mut self) -> Result<Option<BytesView>, Error> {
        self.finish_in_place()
    }

    pub(super) fn finish_in_place(&mut self) -> Result<Option<BytesView>, Error> {
        if self.active {
            self.core.clear_staging();
            self.cancel();
        }
        self.check_failed()?;
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "After finishing, pushes are rejected, chunks are empty, and scratch reclamation is idempotent; another finish changes no state or allocation and returns None")]
        if self.finished {
            return Ok(None);
        }
        self.finished = true;
        self.core.reclaim_staging();
        Ok(self.chunks.take_all())
    }

    fn take_full_chunk(&mut self) -> Option<BytesView> {
        self.chunks.take_full_chunk()
    }

    #[cfg(any(test, feature = "std"))]
    pub(super) const fn set_expected_fields(&mut self, expected_fields: Option<usize>) {
        self.core.set_expected_fields(expected_fields);
    }

    #[cfg(any(test, feature = "std"))]
    pub(super) fn mark_started(&mut self) {
        self.core.mark_started();
    }

    fn prepare_push(&mut self) -> Result<(), Error> {
        if self.active {
            self.core.clear_staging();
            self.cancel();
        }
        self.check_failed()?;
        if self.finished {
            return Err(Error::detailed(ErrorKind::Configuration, "cannot push records after finish"));
        }
        Ok(())
    }

    fn finish_push(&mut self, result: Result<(), Error>) -> Result<WriterChunks<'_, 'm, F>, Error> {
        match result {
            Ok(()) => {
                struct PoisonOnUnwind<'a, 'm, F> {
                    writer: &'a mut RecordWriter<'m, F>,
                    committed: bool,
                }
                impl<F> Drop for PoisonOnUnwind<'_, '_, F> {
                    fn drop(&mut self) {
                        if !self.committed {
                            self.writer.core.clear_staging();
                            self.writer.cancel();
                        }
                    }
                }
                let mut guard = PoisonOnUnwind {
                    writer: self,
                    committed: false,
                };
                guard.writer.chunks.put_slice(guard.writer.core.buffer());
                guard.writer.core.clear_staging();
                guard.committed = true;
                drop(guard);
                self.active = true;
                Ok(WriterChunks { writer: self, done: false })
            }
            Err(error) => {
                // #[gamma::skip(stmt.delete_call, tag = "equivalent", reason = "Every encoding entrypoint rolls back its failed frame to the initially empty staging buffer before finish_push; clearing that empty vector neither reallocates nor changes the preserved document state")]
                self.core.clear_staging();
                Err(error)
            }
        }
    }
}

impl<F> RecordWriter<'_, F> {
    /// Return the first fatal error that stopped this writer, if any.
    #[must_use]
    #[inline]
    pub const fn failure(&self) -> Option<&Error> {
        self.failure.as_ref()
    }

    /// Return `true` if [`Self::finish`] finalized the writer.
    #[must_use]
    #[inline]
    pub const fn is_finished(&self) -> bool {
        self.finished
    }

    pub(super) fn check_failed(&self) -> Result<(), Error> {
        match &self.failure {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }

    fn cancel(&mut self) {
        self.failure = Some(Error::cancelled(Location::START));
    }
}

/// Iterator over complete
/// [`BytesView`](https://docs.rs/bytesbuf/latest/bytesbuf/struct.BytesView.html)
/// chunks produced by a [`RecordWriter`] push.
///
/// Drain this iterator until `next()` returns `None`. Dropping it before it
/// returns `None` cancels the underlying [`RecordWriter`] with
/// [`ErrorKind::Cancelled`](crate::ErrorKind::Cancelled).
#[must_use = "drain the chunk iterator through None to avoid cancelling the writer"]
pub struct WriterChunks<'a, 'm, F = Dynamic> {
    writer: &'a mut RecordWriter<'m, F>,
    done: bool,
}

impl<F> core::fmt::Debug for WriterChunks<'_, '_, F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("WriterChunks")
            .field("pending_bytes", &self.writer.pending_bytes())
            .field("done", &self.done)
            .field("failed", &self.writer.is_failed())
            .finish_non_exhaustive()
    }
}

impl<F: CsvFormat> Iterator for WriterChunks<'_, '_, F> {
    type Item = BytesView;

    fn next(&mut self) -> Option<Self::Item> {
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "done is set only after no full chunk remains and clears active; the held exclusive borrow of the writer prevents new output, so another empty length probe and identical flag assignments are no-ops")]
        if self.done {
            return None;
        }
        if let Some(chunk) = self.writer.take_full_chunk() {
            return Some(chunk);
        }
        self.done = true;
        self.writer.active = false;
        None
    }
}

impl<F: CsvFormat> FusedIterator for WriterChunks<'_, '_, F> {}

impl<F> Drop for WriterChunks<'_, '_, F> {
    fn drop(&mut self) {
        if !self.done {
            self.writer.cancel();
        }
        self.writer.active = false;
    }
}

/// Field-at-a-time record builder over [`RecordWriter`].
///
/// The builder stages fields until you call [`Self::finish`]. If you drop this
/// guard without calling `finish`, it rolls back all staged fields without
/// committing anything or canceling the writer.
pub struct PendingRecord<'a, 'm, F = Dynamic> {
    /// Target writer holding the staging buffer, taken by [`Self::finish`] so
    /// [`Drop`] skips rollback after commit.
    writer: Option<&'a mut RecordWriter<'m, F>>,
    /// Staging buffer length at [`RecordWriter::begin_record`], used for
    /// rollback and single-empty-field fixup.
    start: usize,
    field_count: usize,
    /// Whether the sole staged field so far was a non-null empty string, which
    /// requires empty quotes if no second field arrives.
    only_field_was_non_null_empty: bool,
    deferred_error: Option<Error>,
}

impl<F: CsvFormat> fmt::Debug for PendingRecord<'_, '_, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = any::type_name::<Self>()
            .split('<')
            .next()
            .expect("split on a string slice always yields at least one segment")
            .rsplit("::")
            .next()
            .expect("rsplit on a string slice always yields at least one segment");
        f.debug_struct(name).field("pending_fields", &self.field_count).finish()
    }
}

impl<'a, 'm, F: CsvFormat> PendingRecord<'a, 'm, F> {
    fn new(writer: &'a mut RecordWriter<'m, F>) -> Self {
        let start = writer.core.begin_pending_record();
        writer.active = true;
        Self {
            writer: Some(writer),
            start,
            field_count: 0,
            only_field_was_non_null_empty: false,
            deferred_error: None,
        }
    }

    /// Append one field to the pending record.
    ///
    /// # Errors
    ///
    /// Currently infallible. Quoting and field-count errors surface from
    /// [`Self::finish`].
    #[inline]
    #[expect(
        clippy::unnecessary_wraps,
        reason = "preserve the fallible field-writing API while deferring errors until finish"
    )]
    #[expect(
        clippy::missing_panics_doc,
        reason = "construction stores the writer and only finish can remove it while consuming self"
    )]
    pub fn write_field(&mut self, field: impl AsRef<[u8]>) -> Result<(), Error> {
        if self.deferred_error.is_some() {
            self.field_count += 1;
            return Ok(());
        }
        let writer = self
            .writer
            .as_deref_mut()
            .expect("the writer exists until finish consumes the pending record");
        if let Err(error) = writer
            .core
            .write_pending_field(&mut self.field_count, &mut self.only_field_was_non_null_empty, field.as_ref())
        {
            self.deferred_error = Some(error);
        }
        Ok(())
    }

    /// Append an explicit NULL field to the pending record.
    ///
    /// # Errors
    ///
    /// Currently infallible.
    #[inline]
    #[expect(
        clippy::unnecessary_wraps,
        reason = "preserve the fallible field-writing API while deferring validation until finish"
    )]
    #[expect(
        clippy::missing_panics_doc,
        reason = "construction stores the writer and only finish can remove it while consuming self"
    )]
    pub fn write_null(&mut self) -> Result<(), Error> {
        if self.deferred_error.is_some() {
            self.field_count += 1;
            return Ok(());
        }
        let writer = self
            .writer
            .as_deref_mut()
            .expect("the writer exists until finish consumes the pending record");
        writer
            .core
            .write_pending_null(&mut self.field_count, &mut self.only_field_was_non_null_empty);
        Ok(())
    }

    /// Commit the pending record and return any full output chunks produced.
    ///
    /// # Errors
    ///
    /// Returns a quoting or field-count error and rolls back the pending
    /// record.
    #[expect(
        clippy::missing_panics_doc,
        reason = "construction stores the writer and finish consumes self before removing it"
    )]
    pub fn finish(mut self) -> Result<WriterChunks<'a, 'm, F>, Error> {
        let start = self.start;
        let field_count = self.field_count;
        let only_empty = self.only_field_was_non_null_empty;
        let deferred = self.deferred_error.take();
        let writer = self
            .writer
            .take()
            .expect("the writer exists until finish consumes the pending record");
        writer.active = false;
        let result = writer.core.finish_pending_record(start, field_count, only_empty, deferred);
        writer.finish_push(result)
    }
}

impl<F> Drop for PendingRecord<'_, '_, F> {
    fn drop(&mut self) {
        if let Some(writer) = self.writer.as_deref_mut() {
            writer.core.rollback(self.start);
            writer.active = false;
        }
    }
}

#[cfg(all(test, any(test, feature = "std")))]
mod remediation_tests;

#[cfg(all(test, any(test, feature = "serde")))]
mod tests {
    use super::*;
    use crate::config::BlankRecords;

    #[test]
    fn ignored_existing_records_do_not_establish_the_append_width() {
        let options = EmitOptions::new().field_count(FieldCount::MatchFirst);
        let format = FormatOptions::CSV.blank_records(BlankRecords::Skip);
        let mut core = RecordCore::<Dynamic>::build(b"\n".to_vec(), format, options).unwrap();
        core.emit_record(["left", "right"]).unwrap();
        assert_eq!(core.buffer(), b"\nleft,right\n");
        assert!(core.emit_record(["wrong-width"]).is_err());
        assert_eq!(core.buffer(), b"\nleft,right\n");
        core.emit_record(["next", "row"]).unwrap();
        assert_eq!(core.buffer(), b"\nleft,right\nnext,row\n");
    }

    #[test]
    fn first_serialized_header_failures_rollback_only_the_pending_record() {
        let prefix = b"committed\n";
        let mut headers = ByteRecord::new();
        headers.push_field("bad,header");
        for case in 0..4 {
            let mut core = RecordCore::<Dynamic>::from_config(
                prefix.to_vec(),
                Dialect::CSV,
                if case == 1 { Quoting::Never } else { Quoting::Necessary },
                WriteBom::Omit,
                Nulls::None,
                FieldCount::Exact(2),
                true,
            );
            core.expected_fields = Some(2);
            core.buffer.extend_from_slice(b"partial\n");
            let outcome = if case == 0 {
                Err(Error::detailed(ErrorKind::Serde, "serialization failed"))
            } else {
                Ok((case != 3, 1))
            };
            let error = core
                .commit_first_with_headers(prefix.len(), &headers, outcome)
                .expect_err("the first record cannot be committed");
            assert_eq!(core.buffer(), prefix);
            assert_eq!(core.expected_fields, Some(2));
            assert_eq!(
                error.kind(),
                match case {
                    0 => ErrorKind::Serde,
                    1 => ErrorKind::Encode,
                    _ => ErrorKind::FieldCountMismatch { expected: 2, actual: 1 },
                }
            );
        }
    }

    #[test]
    fn first_unnamed_serialized_record_latches_the_field_count() {
        let mut core = RecordCore::<Dynamic>::from_config(
            b"prefix\n".to_vec(),
            Dialect::CSV,
            Quoting::Necessary,
            WriteBom::Omit,
            Nulls::None,
            FieldCount::MatchFirst,
            true,
        );
        let start = core.buffer.len();
        core.buffer.extend_from_slice(b"a,b\n");
        core.commit_first_with_headers(start, &ByteRecord::new(), Ok((false, 2)))
            .expect("valid unnamed record");
        assert_eq!(core.buffer(), b"prefix\na,b\n");
        assert_eq!(core.expected_fields, Some(2));
    }
}
