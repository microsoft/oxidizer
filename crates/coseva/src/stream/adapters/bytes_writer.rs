// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! In-memory CSV writer collecting output into pooled
//! [`BytesView`](https://docs.rs/bytesbuf/latest/bytesbuf/struct.BytesView.html)
//! / `Vec<u8>` / `String`.

#[cfg(not(any(test, feature = "std")))]
use alloc::string::String;
#[cfg(not(any(test, feature = "std")))]
use alloc::vec::Vec;
use core::{any, fmt};

use bytesbuf::mem::Memory;
use bytesbuf::{BytesBuf, BytesView};
#[cfg(any(test, feature = "serde"))]
use serde::Serialize;

use crate::config::{EmitOptions, FormatOptions};
use crate::encoding::CsvEncode;
use crate::format::{CsvFormat, Dynamic, StaticFormat};
use crate::stream::record_writer::{PendingRecord, RecordWriter, WriterChunks};
use crate::{ByteRecord, Error, ErrorKind, Location, TextRecord};

/// A writer that collects encoded CSV in memory.
///
/// `BytesWriter` wraps [`RecordWriter`] and drains each chunk into a pooled
/// [`BytesBuf`](https://docs.rs/bytesbuf/latest/bytesbuf/struct.BytesBuf.html).
/// After you push all records, call [`Self::finish_bytes`],
/// [`Self::finish_vec`], or [`Self::finish_string`].
///
/// Panic unwinding is not a general safe-recovery guarantee for arbitrary
/// [`Memory`](https://docs.rs/bytesbuf/latest/bytesbuf/mem/trait.Memory.html)
/// providers; drop the writer rather than reusing it after catching a panic.
///
/// # Examples
///
/// ```
/// use bytesbuf::mem::GlobalPool;
/// use coseva::config::EmitOptions;
/// use coseva::format::Csv;
/// use coseva::stream::adapters::BytesWriter;
///
/// let memory = GlobalPool::new();
/// let mut writer = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
/// writer.push(["city", "pop"])?;
/// writer.push(["Boston", "650706"])?;
/// assert_eq!(writer.finish_string()?, "city,pop\nBoston,650706\n");
/// # Ok::<(), coseva::Error>(())
/// ```
#[must_use = "push CSV records and call finish_bytes, finish_vec, or finish_string to obtain their output"]
pub struct BytesWriter<'m, F = Dynamic> {
    writer: RecordWriter<'m, F>,
    collected: BytesBuf,
}

impl<F> core::fmt::Debug for BytesWriter<'_, F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("BytesWriter")
            .field("collected_bytes", &self.collected.len())
            .field("pending_bytes", &self.writer.pending_bytes())
            .field("finished", &self.writer.is_finished())
            .field("failed", &self.writer.is_failed())
            .finish_non_exhaustive()
    }
}

impl<'m> BytesWriter<'m, Dynamic> {
    /// Create a writer for an explicit format and emit configuration.
    ///
    /// # Errors
    ///
    /// Returns a configuration error when `format` or `options` is invalid.
    pub fn with_options(format: FormatOptions, options: EmitOptions, memory: &'m (dyn Memory + Sync)) -> Result<Self, Error> {
        Ok(Self {
            writer: RecordWriter::with_options(format, options, memory)?,
            collected: BytesBuf::new(),
        })
    }
}

impl<'m, F: StaticFormat> BytesWriter<'m, F> {
    /// Create a writer specialized for compile-time format `F`.
    ///
    /// # Errors
    ///
    /// Returns an error when `options` is invalid.
    pub fn new(options: EmitOptions, memory: &'m (dyn Memory + Sync)) -> Result<Self, Error> {
        Ok(Self {
            writer: RecordWriter::new(options, memory)?,
            collected: BytesBuf::new(),
        })
    }
}

impl<'m, F: CsvFormat> BytesWriter<'m, F> {
    /// Return the first fatal error that stopped this writer, if any.
    #[must_use]
    #[inline]
    pub const fn failure(&self) -> Option<&Error> {
        self.writer.failure()
    }

    /// Encode and collect one record.
    ///
    /// # Errors
    ///
    /// Returns a quoting or field-count error, or replays an earlier failure.
    pub fn push<I, T>(&mut self, fields: I) -> Result<(), Error>
    where
        I: IntoIterator<Item = T>,
        T: AsRef<[u8]>,
    {
        let chunks = self.writer.push(fields)?;
        drain_chunks(chunks, &mut self.collected);
        Ok(())
    }

    /// Encode and collect one record from byte slices.
    ///
    /// # Errors
    ///
    /// Returns a quoting or field-count error, or replays an earlier failure.
    pub fn push_slices(&mut self, fields: &[&[u8]]) -> Result<(), Error> {
        let chunks = self.writer.push_slices(fields)?;
        drain_chunks(chunks, &mut self.collected);
        Ok(())
    }

    /// Encode and collect one nullable record.
    ///
    /// # Errors
    ///
    /// Returns a quoting, null-encoding, or field-count error.
    pub fn push_nullable<I, T>(&mut self, fields: I) -> Result<(), Error>
    where
        I: IntoIterator<Item = Option<T>>,
        T: AsRef<[u8]>,
    {
        let chunks = self.writer.push_nullable(fields)?;
        drain_chunks(chunks, &mut self.collected);
        Ok(())
    }

    /// Encode and collect one [`ByteRecord`].
    ///
    /// # Errors
    ///
    /// Returns a quoting or field-count error.
    pub fn push_byte_record(&mut self, record: &ByteRecord) -> Result<(), Error> {
        let chunks = self.writer.push_byte_record(record)?;
        drain_chunks(chunks, &mut self.collected);
        Ok(())
    }

    /// Encode and collect one [`TextRecord`].
    ///
    /// # Errors
    ///
    /// Returns a quoting or field-count error.
    pub fn push_text_record(&mut self, record: &TextRecord) -> Result<(), Error> {
        let chunks = self.writer.push_text_record(record)?;
        drain_chunks(chunks, &mut self.collected);
        Ok(())
    }

    /// Encode and collect the static header row declared by `T`.
    ///
    /// # Errors
    ///
    /// Returns a quoting or field-count error.
    pub fn push_header<T: CsvEncode>(&mut self) -> Result<(), Error> {
        let chunks = self.writer.push_header::<T>()?;
        drain_chunks(chunks, &mut self.collected);
        Ok(())
    }

    /// Encode and collect one [`CsvEncode`] value.
    ///
    /// # Errors
    ///
    /// Returns a typed encoding or field-count error.
    pub fn push_encoded<T: CsvEncode>(&mut self, value: &T) -> Result<(), Error> {
        let chunks = self.writer.push_encoded(value)?;
        drain_chunks(chunks, &mut self.collected);
        Ok(())
    }

    /// Encode and collect every [`CsvEncode`] value in `values`.
    ///
    /// # Errors
    ///
    /// Returns the first encoding or field-count error encountered.
    pub fn push_encoded_many<T, I>(&mut self, values: I) -> Result<(), Error>
    where
        T: CsvEncode,
        I: IntoIterator<Item = T>,
    {
        for value in values {
            self.push_encoded(&value)?;
        }
        Ok(())
    }

    /// Serialize and collect one Serde value.
    ///
    /// When [`WriteHeaders::Auto`](crate::config::WriteHeaders::Auto) is set,
    /// only the first successfully serialized value consumes automatic header
    /// generation, writing a header only when that value is a named struct.
    /// Ordinary non-Serde pushes do not consume that opportunity, so serialize
    /// the intended struct first or configure
    /// [`WriteHeaders::None`](crate::config::WriteHeaders::None) when mixing
    /// manual headers or non-Serde pushes.
    ///
    /// # Errors
    ///
    /// Returns a serialization, record-frame, or field-count error.
    #[cfg(any(test, feature = "serde"))]
    pub fn push_serialized<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        let chunks = self.writer.push_serialized(value)?;
        drain_chunks(chunks, &mut self.collected);
        Ok(())
    }

    /// Start a field-at-a-time record builder.
    ///
    /// Dropping the guard without calling [`PendingBytesRecord::finish`]
    /// discards the partial record without affecting earlier records.
    ///
    /// # Errors
    ///
    /// Replays an earlier latched error.
    pub fn begin_record(&mut self) -> Result<PendingBytesRecord<'_, 'm, F>, Error> {
        let pending = self.writer.begin_record()?;
        Ok(PendingBytesRecord {
            pending,
            collected: &mut self.collected,
        })
    }

    /// Finalize the document and return the collected bytes as a
    /// [`BytesView`](https://docs.rs/bytesbuf/latest/bytesbuf/struct.BytesView.html).
    ///
    /// # Errors
    ///
    /// Replays an earlier latched error.
    pub fn finish_bytes(mut self) -> Result<BytesView, Error> {
        if let Some(tail) = self.writer.finish()? {
            self.collected.put_bytes(tail);
        }
        let len = self.collected.len();
        Ok(self.collected.consume(len))
    }

    /// Finalize the document and return the collected bytes as a contiguous
    /// `Vec<u8>`.
    ///
    /// # Errors
    ///
    /// Replays an earlier latched error.
    pub fn finish_vec(self) -> Result<Vec<u8>, Error> {
        Ok(self.finish_bytes()?.to_vec())
    }

    /// Finalize the document and return the collected UTF-8 output as a
    /// `String`.
    ///
    /// # Errors
    ///
    /// Replays an earlier latched error, or returns [`ErrorKind::InvalidUtf8`]
    /// if the emitted bytes are not valid UTF-8.
    pub fn finish_string(self) -> Result<String, Error> {
        let bytes = self.finish_vec()?;
        String::from_utf8(bytes).map_err(|err| Error::new(ErrorKind::InvalidUtf8(err.utf8_error()), Location::START))
    }
}

fn drain_chunks<F: CsvFormat>(chunks: WriterChunks<'_, '_, F>, collected: &mut BytesBuf) {
    for chunk in chunks {
        collected.put_bytes(chunk);
    }
}

/// Field-at-a-time record builder over [`BytesWriter`].
pub struct PendingBytesRecord<'a, 'm, F = Dynamic> {
    pending: PendingRecord<'a, 'm, F>,
    collected: &'a mut BytesBuf,
}

impl<F: CsvFormat> fmt::Debug for PendingBytesRecord<'_, '_, F> {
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

impl<F: CsvFormat> PendingBytesRecord<'_, '_, F> {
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

    /// Commit the pending record into the [`BytesWriter`].
    ///
    /// # Errors
    ///
    /// Returns a quoting or field-count error.
    pub fn finish(self) -> Result<(), Error> {
        let chunks = self.pending.finish()?;
        drain_chunks(chunks, self.collected);
        Ok(())
    }
}

#[cfg(all(test, any(test, feature = "std")))]
mod remediation_tests;
