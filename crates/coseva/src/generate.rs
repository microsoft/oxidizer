// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(all(not(any(test, feature = "std")), not(test)))]
use alloc::vec::Vec;
#[cfg(any(test, feature = "std"))]
use core::num::NonZeroU64;
#[cfg(any(test, feature = "std"))]
use std::fs::File;
#[cfg(any(test, feature = "std"))]
use std::io;
#[cfg(any(test, feature = "std"))]
use std::path::{Path, PathBuf};

#[cfg(any(test, feature = "std"))]
use bytesbuf::mem::GlobalPool;
#[cfg(any(test, feature = "serde"))]
use serde::Serialize;

use crate::Error;
#[cfg(any(test, feature = "std"))]
use crate::ErrorKind;
#[cfg(any(test, feature = "std"))]
use crate::Location;
#[cfg(any(test, feature = "std"))]
use crate::config::WriteBom;
use crate::config::{EmitOptions, FormatOptions};
use crate::encoding::CsvEncode;
use crate::format::{Csv, CsvFormat, Dynamic};
use crate::stream::RecordCore;
#[cfg(any(test, feature = "std"))]
use crate::stream::adapters::{IoWriter, open_append_path};
/// Encode every value from an iterator into a new byte vector.
///
/// This function keeps the whole document in memory because it returns the
/// bytes. Use
#[cfg_attr(
    feature = "std",
    doc = "[`encode_to_writer`] or [`encode_to_path`] for output that should not be held in memory."
)]
#[cfg_attr(
    not(feature = "std"),
    doc = "`encode_to_writer` or `encode_to_path` (requiring the `std` feature) for output that should not be held in memory."
)]
///
/// The encoder writes a header record first from [`CsvEncode::field_names`].
/// To disable the header, use [`EmitOptions::headers`]. Deriving
/// [`CsvEncode`] as shown below requires the `derive` Cargo feature.
///
/// ```
/// # #[cfg(feature = "derive")] {
/// use coseva::config::{EmitOptions, FormatOptions};
/// use coseva::encode_to_vec;
/// use coseva::encoding::CsvEncode;
///
/// #[derive(CsvEncode)]
/// struct City {
///     name: &'static str,
///     pop: u32,
/// }
///
/// let cities = [
///     City {
///         name: "Boston",
///         pop: 650_706,
///     },
///     City {
///         name: "London",
///         pop: 8_982_000,
///     },
/// ];
///
/// assert_eq!(
///     encode_to_vec(cities, FormatOptions::CSV, EmitOptions::new())?,
///     b"name,pop\nBoston,650706\nLondon,8982000\n",
/// );
/// # }
/// # Ok::<(), coseva::Error>(())
/// ```
///
/// # Errors
///
/// Returns a configuration error, or the first typed encoding or field-count
/// error.
pub fn encode_to_vec<T, I>(values: I, format: FormatOptions, options: EmitOptions) -> Result<Vec<u8>, Error>
where
    T: CsvEncode,
    I: IntoIterator<Item = T>,
{
    let write_headers = options.writes_headers();
    // #[gamma::skip(cond.always_false, reason = "Dynamic encodes the exact CSV format identically; this branch only selects static specialization")]
    if format == FormatOptions::CSV {
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "The branch proves the built-in CSV format valid and the initial buffer is empty, so core construction cannot return a configuration or existing-record error")]
        let core = RecordCore::<Csv>::build(Vec::new(), format, options)?;
        encode_into_vec(core, values, write_headers)
    } else {
        let core = RecordCore::<Dynamic>::build(Vec::new(), format, options)?;
        encode_into_vec(core, values, write_headers)
    }
}

/// Drive `values` through a record encoder core and return its bytes.
fn encode_into_vec<F, T, I>(mut core: RecordCore<F>, values: I, write_headers: bool) -> Result<Vec<u8>, Error>
where
    F: CsvFormat,
    T: CsvEncode,
    I: IntoIterator<Item = T>,
{
    if write_headers {
        core.encode_header::<T>()?;
    }
    for value in values {
        core.encode(&value)?;
    }
    Ok(core.into_vec())
}

/// Encode every value from an iterator into `output` and flush it.
///
/// The encoder pulls values one at a time and drains its buffer at the buffer
/// threshold. Resident memory stays flat for any record count. By contrast,
/// [`encode_to_vec`] and the one-shot deserializers keep memory proportional to
/// the input.
///
/// The encoder writes a header record first from [`CsvEncode::field_names`].
/// To disable the header, use [`EmitOptions::headers`]. Deriving
/// [`CsvEncode`] as shown below requires the `derive` Cargo feature.
///
/// ```
/// # #[cfg(feature = "derive")] {
/// use coseva::config::{EmitOptions, FormatOptions};
/// use coseva::encode_to_writer;
/// use coseva::encoding::CsvEncode;
///
/// #[derive(CsvEncode)]
/// struct City {
///     name: &'static str,
///     pop: u32,
/// }
///
/// let cities = [City {
///     name: "Boston",
///     pop: 650_706,
/// }];
/// let mut output = Vec::new();
/// encode_to_writer(&mut output, cities, FormatOptions::CSV, EmitOptions::new())?;
///
/// assert_eq!(output, b"name,pop\nBoston,650706\n");
/// # }
/// # Ok::<(), coseva::Error>(())
/// ```
///
/// # Borrowing the writer
///
/// This function takes `output` by value. If you must keep the writer, pass
#[cfg_attr(feature = "std", doc = "`&mut writer` instead, since `&mut W` implements [`std::io::Write`]")]
#[cfg_attr(
    not(feature = "std"),
    doc = "`&mut writer` instead, since `&mut W` implements [`std::io::Write`](https://doc.rust-lang.org/std/io/trait.Write.html)"
)]
/// wherever `W: Write` does.
///
/// # Errors
///
/// Returns a configuration error, or the first typed encoding, field-count, or
/// I/O error. Because this function writes incrementally, an error can leave a
/// partial document in `output`.
#[cfg(any(test, feature = "std"))]
pub fn encode_to_writer<W, T, I>(output: W, values: I, format: FormatOptions, options: EmitOptions) -> Result<(), Error>
where
    W: io::Write,
    T: CsvEncode,
    I: IntoIterator<Item = T>,
{
    // #[gamma::skip(cond.always_false, reason = "Dynamic encodes the exact CSV format identically; this branch only selects static specialization")]
    if format == FormatOptions::CSV {
        drive_writer::<_, Csv, _, _>(output, values, format, options)
    } else {
        drive_writer::<_, Dynamic, _, _>(output, values, format, options)
    }
}

/// Create a file and encode every value from an iterator into it.
///
/// Resident memory stays flat for any record count, so you can write a file
/// larger than memory in one call.
///
/// Opening `path` creates the file or truncates an existing destination in
/// place; later encoding or I/O failures do not roll back the overwrite. If
/// existing contents must survive a failed run, encode to a temporary path and
/// replace the destination only after encoding succeeds.
///
/// The encoder writes a header record first from [`CsvEncode::field_names`].
/// To disable the header, use [`EmitOptions::headers`]. Deriving
/// [`CsvEncode`] as shown below requires the `derive` Cargo feature.
///
/// ```
/// # #[cfg(feature = "derive")] {
/// use coseva::config::{EmitOptions, FormatOptions};
/// use coseva::encode_to_path;
/// use coseva::encoding::CsvEncode;
///
/// #[derive(CsvEncode)]
/// struct City {
///     name: &'static str,
///     pop: u32,
/// }
///
/// let directory = tempfile::tempdir()?;
/// let path = directory.path().join("cities.csv");
/// let cities = [City {
///     name: "Boston",
///     pop: 650_706,
/// }];
/// encode_to_path(&path, cities, FormatOptions::CSV, EmitOptions::new())?;
///
/// assert_eq!(std::fs::read(&path)?, b"name,pop\nBoston,650706\n");
/// # }
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
///
/// # Errors
///
/// Returns a configuration error or a file-creation error, or the first typed
/// encoding, field-count, or I/O error. Because this function writes
/// incrementally, an error can leave a partial file behind.
#[cfg(any(test, feature = "std"))]
pub fn encode_to_path<P, T, I>(path: P, values: I, format: FormatOptions, options: EmitOptions) -> Result<(), Error>
where
    P: AsRef<Path>,
    T: CsvEncode,
    I: IntoIterator<Item = T>,
{
    format.validate()?;
    options.validate()?;
    let file = File::create(path).map_err(|error| Error::io(error, Location::START))?;
    encode_to_writer(file, values, format, options)
}

#[cfg(any(test, feature = "std"))]
fn flush_core_buffer<W: io::Write>(output: &mut W, buffer: &mut Vec<u8>, chunk_size: usize) -> Result<(), Error> {
    for chunk in buffer.chunks(chunk_size) {
        output.write_all(chunk).map_err(|error| Error::io(error, Location::UNKNOWN))?;
    }
    buffer.clear();
    Ok(())
}

/// Drive `values` through a single staging buffer directly into `output`.
#[cfg(any(test, feature = "std"))]
fn drive_writer<W, F, T, I>(mut output: W, values: I, format: FormatOptions, options: EmitOptions) -> Result<(), Error>
where
    W: io::Write,
    F: CsvFormat,
    T: CsvEncode,
    I: IntoIterator<Item = T>,
{
    options.validate()?;
    let flush_at = options.chunk_size().get();
    let write_headers = options.writes_headers();
    let mut core = RecordCore::<F>::build(Vec::with_capacity(flush_at), format, options)?;
    if write_headers {
        core.encode_header::<T>()?;
    }
    for value in values {
        core.encode(&value)?;
        if core.buffer_mut().len() >= flush_at {
            flush_core_buffer(&mut output, core.buffer_mut(), flush_at)?;
        }
    }
    flush_core_buffer(&mut output, core.buffer_mut(), flush_at)?;
    output.flush().map_err(|error| Error::io(error, Location::UNKNOWN))
}

/// Drive `values` to completion and finalize the sink.
///
/// These entry points exist to finalize the sink automatically. A caller who
/// forgets to flush gets a truncated document, and this helper prevents that.
#[cfg(any(test, feature = "std"))]
fn drive<W, F, T, I>(writer: &mut IoWriter<'_, W, F>, values: I, write_headers: bool) -> Result<(), Error>
where
    W: io::Write,
    F: CsvFormat,
    T: CsvEncode,
    I: IntoIterator<Item = T>,
{
    if write_headers {
        writer.push_header::<T>()?;
    }
    writer.push_encoded_many(values)?;
    writer.finish()
}

/// Serialize every value from an iterator into a new byte vector using Serde.
///
/// This function keeps the whole document in memory because it returns the
/// bytes. If you do not want to hold the output in memory, use
/// [`serialize_to_writer`] or [`serialize_to_path`].
///
/// # Headers
///
/// Serde header names come from the first serialized value rather than from the
/// type. Because of this, an empty iterator produces an empty document instead
/// of a lone header record. By contrast, [`encode_to_vec`] reads header names
/// from [`CsvEncode::field_names`] and writes them even for an empty iterator.
/// A field skipped by `skip_serializing_if` keeps its header column and writes
/// an explicit NULL (see
/// [`crate::stream::adapters::BytesWriter::push_serialized`]). To disable
/// headers, use [`EmitOptions::headers`].
///
/// ```
/// use coseva::config::{EmitOptions, FormatOptions};
/// use coseva::serde::serialize_to_vec;
/// use serde::Serialize;
///
/// #[derive(Serialize)]
/// struct City {
///     name: &'static str,
///     pop: u32,
/// }
///
/// let cities = [
///     City {
///         name: "Boston",
///         pop: 650_706,
///     },
///     City {
///         name: "London",
///         pop: 8_982_000,
///     },
/// ];
///
/// assert_eq!(
///     serialize_to_vec(&cities, FormatOptions::CSV, EmitOptions::new())?,
///     b"name,pop\nBoston,650706\nLondon,8982000\n",
/// );
/// # Ok::<(), coseva::Error>(())
/// ```
///
/// # Errors
///
/// Returns a configuration error, or the first serialization or field-count
/// error.
#[cfg(any(test, feature = "serde"))]
pub fn serialize_to_vec<T, I>(values: I, format: FormatOptions, options: EmitOptions) -> Result<Vec<u8>, Error>
where
    T: Serialize,
    I: IntoIterator<Item = T>,
{
    if format == FormatOptions::CSV {
        let core = RecordCore::<Csv>::build(Vec::new(), format, options)?;
        serialize_into_vec(core, values)
    } else {
        let core = RecordCore::<Dynamic>::build(Vec::new(), format, options)?;
        serialize_into_vec(core, values)
    }
}

/// Serialize `values` through a record encoder core and return its bytes.
#[cfg(any(test, feature = "serde"))]
fn serialize_into_vec<F, T, I>(mut core: RecordCore<F>, values: I) -> Result<Vec<u8>, Error>
where
    F: CsvFormat,
    T: Serialize,
    I: IntoIterator<Item = T>,
{
    for value in values {
        core.serialize(&value)?;
    }
    Ok(core.into_vec())
}

/// Serialize every value from an iterator into `output` using Serde and flush
/// it.
///
/// The encoder pulls values one at a time and drains its buffer at the buffer
/// threshold. Resident memory stays flat for any record count.
///
/// See [`serialize_to_vec`] for how Serde headers differ from the native path.
///
/// ```
/// use coseva::config::{EmitOptions, FormatOptions};
/// use coseva::serde::serialize_to_writer;
/// use serde::Serialize;
///
/// #[derive(Serialize)]
/// struct City {
///     name: &'static str,
///     pop: u32,
/// }
///
/// let cities = [City {
///     name: "Boston",
///     pop: 650_706,
/// }];
/// let mut output = Vec::new();
/// serialize_to_writer(&mut output, &cities, FormatOptions::CSV, EmitOptions::new())?;
///
/// assert_eq!(output, b"name,pop\nBoston,650706\n");
/// # Ok::<(), coseva::Error>(())
/// ```
///
/// # Borrowing the writer
///
/// This function takes `output` by value. If you must keep the writer, pass
#[cfg_attr(feature = "std", doc = "`&mut writer` instead, since `&mut W` implements [`std::io::Write`]")]
#[cfg_attr(
    not(feature = "std"),
    doc = "`&mut writer` instead, since `&mut W` implements [`std::io::Write`](https://doc.rust-lang.org/std/io/trait.Write.html)"
)]
/// wherever `W: Write` does.
///
/// # Errors
///
/// Returns a configuration error, or the first serialization, field-count, or
/// I/O error. Because this function writes incrementally, an error can leave a
/// partial document in `output`.
#[cfg(all(any(test, feature = "std"), any(test, feature = "serde")))]
pub fn serialize_to_writer<W, T, I>(output: W, values: I, format: FormatOptions, options: EmitOptions) -> Result<(), Error>
where
    W: io::Write,
    T: Serialize,
    I: IntoIterator<Item = T>,
{
    if format == FormatOptions::CSV {
        drive_serialized_writer::<_, Csv, _, _>(output, values, format, options)
    } else {
        drive_serialized_writer::<_, Dynamic, _, _>(output, values, format, options)
    }
}

/// Create a file and serialize every value from an iterator into it.
///
/// Resident memory stays flat for any record count, so you can write a file
/// larger than memory in one call.
///
/// Opening `path` creates the file or truncates an existing destination in
/// place; later serialization or I/O failures do not roll back the overwrite.
/// If existing contents must survive a failed run, serialize to a temporary
/// path and replace the destination only after serialization succeeds.
///
/// See [`serialize_to_vec`] for how Serde headers differ from the native path.
///
/// ```
/// use coseva::config::{EmitOptions, FormatOptions};
/// use coseva::serde::serialize_to_path;
/// use serde::Serialize;
///
/// #[derive(Serialize)]
/// struct City {
///     name: &'static str,
///     pop: u32,
/// }
///
/// let directory = tempfile::tempdir()?;
/// let path = directory.path().join("cities.csv");
/// let cities = [City {
///     name: "Boston",
///     pop: 650_706,
/// }];
/// serialize_to_path(&path, &cities, FormatOptions::CSV, EmitOptions::new())?;
///
/// assert_eq!(std::fs::read(&path)?, b"name,pop\nBoston,650706\n");
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
///
/// # Errors
///
/// Returns a configuration error or a file-creation error, or the first
/// serialization, field-count, or I/O error. Because this function writes
/// incrementally, an error can leave a partial file behind.
#[cfg(all(any(test, feature = "std"), any(test, feature = "serde")))]
pub fn serialize_to_path<P, T, I>(path: P, values: I, format: FormatOptions, options: EmitOptions) -> Result<(), Error>
where
    P: AsRef<Path>,
    T: Serialize,
    I: IntoIterator<Item = T>,
{
    format.validate()?;
    options.validate()?;
    let file = File::create(path).map_err(|error| Error::io(error, Location::START))?;
    serialize_to_writer(file, values, format, options)
}

/// Drive `values` through Serde into a single staging buffer flushed directly
/// to `output`.
#[cfg(all(any(test, feature = "std"), any(test, feature = "serde")))]
fn drive_serialized_writer<W, F, T, I>(mut output: W, values: I, format: FormatOptions, options: EmitOptions) -> Result<(), Error>
where
    W: io::Write,
    F: CsvFormat,
    T: Serialize,
    I: IntoIterator<Item = T>,
{
    options.validate()?;
    let flush_at = options.chunk_size().get();
    let mut core = RecordCore::<F>::build(Vec::with_capacity(flush_at), format, options)?;
    for value in values {
        core.serialize(&value)?;
        if core.buffer_mut().len() >= flush_at {
            flush_core_buffer(&mut output, core.buffer_mut(), flush_at)?;
        }
    }
    flush_core_buffer(&mut output, core.buffer_mut(), flush_at)?;
    output.flush().map_err(|error| Error::io(error, Location::UNKNOWN))
}

/// Append every value from an iterator to an existing CSV file.
///
/// This function creates the file when it does not exist. When the file already
/// holds records, the encoder writes no header and no byte-order mark. You can
/// therefore build one document across many runs. If the file holds only a
/// byte-order mark, the encoder skips the mark and still writes the header.
/// Resident memory stays flat for any record count.
#[cfg_attr(
    feature = "std",
    doc = "This opens the file and passes it to [`encode_append_writer`], which takes"
)]
#[cfg_attr(
    not(feature = "std"),
    doc = "This opens the file and passes it to [`encode_append_writer`](https://docs.rs/coseva/latest/coseva/fn.encode_append_writer.html), which takes"
)]
/// any `Read + Write + Seek` stream instead.
///
/// Deriving [`CsvEncode`] as shown below requires the `derive` Cargo feature.
///
/// ```
/// # #[cfg(all(feature = "std", feature = "derive"))] {
/// use coseva::config::{EmitOptions, FormatOptions};
/// use coseva::encoding::CsvEncode;
/// use coseva::{encode_append_path, encode_to_path};
///
/// #[derive(CsvEncode)]
/// struct Event {
///     id: u32,
///     kind: &'static str,
/// }
///
/// let format = FormatOptions::CSV;
/// # let directory = tempfile::tempdir()?;
/// # let path = directory.path().join("events.csv");
///
/// // The first run creates the file and writes its header row.
/// let first = [Event {
///     id: 0,
///     kind: "click",
/// }];
/// encode_to_path(&path, first, format, EmitOptions::new())?;
///
/// // Later runs continue it; no second header row is emitted.
/// let later = [Event {
///     id: 1,
///     kind: "view",
/// }];
/// encode_append_path(&path, later, format, EmitOptions::new())?;
/// # assert_eq!(std::fs::read(path)?, b"id,kind\n0,click\n1,view\n");
/// # }
/// # Ok::<(), coseva::Error>(())
/// ```
///
/// # Errors
///
/// Returns a configuration error or a file-open error. Returns
/// [`ErrorKind::UnterminatedRecord`] when the existing file does not end
/// between two records, or a parse error when it fails under `format`. Also
/// returns the first typed encoding, field-count, or I/O error.
#[cfg(any(test, feature = "std"))]
pub fn encode_append_path<P, T, I>(path: P, values: I, format: FormatOptions, options: EmitOptions) -> Result<(), Error>
where
    P: AsRef<Path>,
    T: CsvEncode,
    I: IntoIterator<Item = T>,
{
    encode_append_writer(open_append_path(path, format, options)?, values, format, options)
}

/// Append every value from an iterator to the CSV document already in
/// `output`.
#[doc = ""]
#[cfg_attr(feature = "std", doc = "This is the generic form of [`encode_append_path`]: it resumes a document")]
#[cfg_attr(
    not(feature = "std"),
    doc = "This is the generic form of [`encode_append_path`](https://docs.rs/coseva/latest/coseva/fn.encode_append_path.html): it resumes a document"
)]
/// on the same terms, from any seekable stream. This function reads `output`
/// from the start to inspect how the document ends, then writes from the end.
/// An empty `output` starts a fresh document. Deriving [`CsvEncode`] as shown
/// below requires the `derive` Cargo feature.
///
/// ```
/// # #[cfg(feature = "derive")] {
/// use std::io::Cursor;
///
/// use coseva::config::{EmitOptions, FormatOptions};
/// use coseva::encode_append_writer;
/// use coseva::encoding::CsvEncode;
///
/// #[derive(CsvEncode)]
/// struct Event {
///     id: u32,
///     kind: &'static str,
/// }
///
/// let mut document = Cursor::new(b"id,kind\n0,click\n".to_vec());
/// let later = [Event {
///     id: 1,
///     kind: "view",
/// }];
/// encode_append_writer(&mut document, later, FormatOptions::CSV, EmitOptions::new())?;
///
/// assert_eq!(document.into_inner(), b"id,kind\n0,click\n1,view\n");
/// # }
/// # Ok::<(), coseva::Error>(())
/// ```
///
/// # Borrowing the stream
///
/// This function takes `output` by value. If you must keep the stream, pass
#[cfg_attr(feature = "std", doc = "`&mut stream` instead, since `&mut W` implements [`std::io::Read`],")]
#[cfg_attr(
    not(feature = "std"),
    doc = "`&mut stream` instead, since `&mut W` implements [`std::io::Read`](https://doc.rust-lang.org/std/io/trait.Read.html),"
)]
#[cfg_attr(feature = "std", doc = "[`std::io::Write`] and [`std::io::Seek`] wherever `W` does.")]
#[cfg_attr(
    not(feature = "std"),
    doc = "[`std::io::Write`](https://doc.rust-lang.org/std/io/trait.Write.html) and [`std::io::Seek`](https://doc.rust-lang.org/std/io/struct.Seek.html) wherever `W` does."
)]
///
/// # Errors
///
/// Returns a configuration error or an I/O error when `output` cannot be read,
/// sought, or written. Returns [`ErrorKind::UnterminatedRecord`] when the
/// existing document does not end between two records, or a parse error when it
/// fails under `format`. Also returns the first typed encoding or field-count
/// error.
#[cfg(any(test, feature = "std"))]
pub fn encode_append_writer<W, T, I>(output: W, values: I, format: FormatOptions, options: EmitOptions) -> Result<(), Error>
where
    W: io::Read + io::Write + io::Seek,
    T: CsvEncode,
    I: IntoIterator<Item = T>,
{
    let write_headers = options.writes_headers();
    let memory = GlobalPool::new();
    // A header belongs only at the start of a document, so resuming one that
    // already has records must not emit a second.
    // #[gamma::skip(cond.always_false, reason = "Dynamic encodes the exact CSV format identically; this branch only selects static specialization")]
    if format == FormatOptions::CSV {
        let (mut writer, resuming) = IoWriter::<W, Csv>::append_resuming(output, format, options, &memory)?;
        drive(&mut writer, values, write_headers && !resuming)
    } else {
        let (mut writer, resuming) = IoWriter::<W>::append_resuming(output, format, options, &memory)?;
        drive(&mut writer, values, write_headers && !resuming)
    }
}

/// Encode every value from an iterator into a numbered sequence of files.
///
/// The encoder calls `namer` with `0`, `1`, `2`, and so on to name each part.
/// `namer` must return a distinct destination path for each part if all parts
/// are to remain available.
/// It starts a new part whenever the next record pushes the current part past
/// `max_bytes`. Each part is a complete CSV document that repeats the
/// configured header record and byte-order mark. You can parse each part on its
/// own without its siblings.
///
/// Returns the paths written, in order. This function creates each file and
/// passes it
#[cfg_attr(feature = "std", doc = "to [`encode_to_segments_with`], which takes any writer instead.")]
#[cfg_attr(
    not(feature = "std"),
    doc = "to [`encode_to_segments_with`](https://docs.rs/coseva/latest/coseva/fn.encode_to_segments_with.html), which takes any writer instead."
)]
/// Opening each path follows symbolic links and overwrites in place. If another
/// process can access these paths, lock them externally.
///
/// # Size bound
///
/// `max_bytes` bounds each part, and each part always holds at least one
/// record. If a single record plus its preamble is larger than `max_bytes`, the
/// encoder writes an oversized part instead of splitting the record. Splitting
/// a record corrupts it. An empty iterator produces one part containing the
/// configured header and byte-order mark,
#[cfg_attr(feature = "std", doc = "if any. Unlike [`encode_to_path`], this can produce a BOM-only part.")]
#[cfg_attr(
    not(feature = "std"),
    doc = "if any. Unlike [`encode_to_path`](https://docs.rs/coseva/latest/coseva/fn.encode_to_path.html), this can produce a BOM-only part."
)]
///
/// Deriving [`CsvEncode`] as shown below requires the `derive` Cargo feature.
///
/// ```
/// # #[cfg(all(feature = "std", feature = "derive"))] {
/// use coseva::config::{EmitOptions, FormatOptions};
/// use coseva::encode_to_segments;
/// use coseva::encoding::CsvEncode;
///
/// #[derive(CsvEncode)]
/// struct Event {
///     id: u32,
///     kind: &'static str,
/// }
///
/// let events = (0..100_000).map(|id| Event { id, kind: "click" });
/// # let directory = tempfile::tempdir()?;
///
/// // As many 4 MiB parts as it takes; you choose the names.
/// let parts = encode_to_segments(
///     4 << 20,
///     events,
///     FormatOptions::CSV,
///     EmitOptions::new(),
///     |part| directory.path().join(format!("events-{part:03}.csv")),
/// )?;
/// println!("wrote {} parts", parts.len());
/// # assert!(!parts.is_empty());
/// # let output = std::fs::read(directory.path().join("events-000.csv"))?;
/// # assert!(output.starts_with(b"id,kind\n0,click\n"));
/// # }
/// # Ok::<(), coseva::Error>(())
/// ```
///
/// # Errors
///
/// Returns a configuration error when `max_bytes` is zero or the configuration
/// is invalid. Also returns a file-creation error, or the first typed encoding,
/// field-count, or I/O error. Because parts are written incrementally, an error
/// can leave earlier parts complete and the current part incomplete.
#[cfg(any(test, feature = "std"))]
pub fn encode_to_segments<N, P, T, I>(
    max_bytes: u64,
    values: I,
    format: FormatOptions,
    options: EmitOptions,
    mut namer: N,
) -> Result<Vec<PathBuf>, Error>
where
    N: FnMut(usize) -> P,
    P: AsRef<Path>,
    T: CsvEncode,
    I: IntoIterator<Item = T>,
{
    let mut paths = Vec::new();
    let create = |index| {
        let path = namer(index).as_ref().to_path_buf();
        let file = File::create(&path)?;
        paths.push(path);
        Ok(file)
    };
    encode_to_segments_with(max_bytes, values, format, options, create)?;
    Ok(paths)
}

/// Encode every value from an iterator into a numbered sequence of writers.
#[doc = ""]
#[cfg_attr(feature = "std", doc = "This is the generic form of [`encode_to_segments`]. `open` is called with")]
#[cfg_attr(
    not(feature = "std"),
    doc = "This is the generic form of [`encode_to_segments`](https://docs.rs/coseva/latest/coseva/fn.encode_to_segments.html). `open` is called with"
)]
/// `0`, `1`, `2`, and so on to supply each part, and the parts split on the
/// same terms. The encoder flushes and drops each completed part before opening
/// the next one, so at most one writer is open at a time.
///
/// Returns the number of parts written. Deriving [`CsvEncode`] as shown below
/// requires the `derive` Cargo feature.
///
/// ```
/// # #[cfg(feature = "derive")] {
/// use std::io;
///
/// use coseva::config::{EmitOptions, FormatOptions};
/// use coseva::encode_to_segments_with;
/// use coseva::encoding::CsvEncode;
///
/// #[derive(CsvEncode)]
/// struct Event {
///     id: u32,
///     kind: &'static str,
/// }
///
/// let events = (0..3).map(|id| Event { id, kind: "click" });
///
/// // Room for three parts in memory; asking for a fourth fails the call.
/// let mut parts = vec![Vec::new(); 3];
/// let mut slots = parts.iter_mut();
/// let open = |_part| slots.next().ok_or_else(|| io::Error::other("out of parts"));
///
/// let written =
///     encode_to_segments_with(24, events, FormatOptions::CSV, EmitOptions::new(), open)?;
/// assert_eq!(written, 2);
/// assert_eq!(parts[0], b"id,kind\n0,click\n1,click\n");
/// assert_eq!(parts[1], b"id,kind\n2,click\n");
/// # }
/// # Ok::<(), coseva::Error>(())
/// ```
///
/// # Errors
///
/// Returns a configuration error when `max_bytes` is zero or the configuration
/// is invalid. Also returns any error from `open`, or the first typed encoding,
/// field-count, or I/O error. Because parts are written incrementally, an error
/// can leave earlier parts complete and the current part incomplete.
#[cfg(any(test, feature = "std"))]
pub fn encode_to_segments_with<W, O, T, I>(
    max_bytes: u64,
    values: I,
    format: FormatOptions,
    options: EmitOptions,
    open: O,
) -> Result<usize, Error>
where
    W: io::Write,
    O: FnMut(usize) -> io::Result<W>,
    T: CsvEncode,
    I: IntoIterator<Item = T>,
{
    format.validate()?;
    let max_bytes = SegmentLimit::new(max_bytes)?;

    // The preamble is written per part, so the core encoder must not splice a
    // byte-order mark of its own; it would land only in the first part.
    let core_format = format.write_bom(WriteBom::Omit);
    // #[gamma::skip(cond.always_false, reason = "Dynamic encodes the exact CSV format identically; this branch only selects static specialization")]
    if core_format == FormatOptions::CSV {
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "format was validated above and changing only write_bom to Omit preserves validity; the empty buffer needs no existing-record validation")]
        let core = RecordCore::<Csv>::build(Vec::new(), core_format, options)?;
        write_segments(core, values, max_bytes, open, format.emits_bom(), options)
    } else {
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "format was validated above and changing only write_bom to Omit preserves validity; the empty buffer needs no existing-record validation")]
        let core = RecordCore::<Dynamic>::build(Vec::new(), core_format, options)?;
        write_segments(core, values, max_bytes, open, format.emits_bom(), options)
    }
}

/// Split `values` across parts through `core` and return the number of parts
/// written.
#[cfg(any(test, feature = "std"))]
fn write_segments<F, T, I, O, W>(
    mut core: RecordCore<F>,
    values: I,
    max_bytes: SegmentLimit,
    mut open: O,
    bom: bool,
    options: EmitOptions,
) -> Result<usize, Error>
where
    F: CsvFormat,
    T: CsvEncode,
    I: IntoIterator<Item = T>,
    O: FnMut(usize) -> io::Result<W>,
    W: io::Write,
{
    let preamble = segment_preamble::<F, T>(&mut core, bom, options)?;
    let threshold = BufferThreshold::from_options(&options);

    let mut parts = 1;
    let mut part = create_segment(&mut open, 0, &preamble)?;
    let mut progress = SegmentProgress::from_preamble(&preamble);

    for value in values {
        let start = core.len();
        core.encode(&value)?;
        let buffered = BufferedSize::from_core(&core);

        if segment_would_overflow(progress, buffered, max_bytes) {
            // Everything before this record still belongs to the part being
            // closed; the record itself opens the next one.
            let closing_part = parts - 1;
            write_segment(&mut part, closing_part, &core.buffer()[..start])?;
            flush_segment(&mut part, closing_part)?;
            drop(part);
            let next_parts = next_segment_count(parts)?;
            part = create_segment(&mut open, parts, &preamble)?;
            parts = next_parts;
            progress = SegmentProgress::from_preamble(&preamble);
            core.buffer_mut().drain(..start);
        }

        progress.has_records = true;
        let buffered = BufferedSize::from_core(&core);
        if buffer_ready(buffered, threshold) {
            progress.written = progress.written.saturating_add(buffered.0);
            write_segment(&mut part, parts - 1, core.buffer())?;
            core.clear();
        }
    }

    let last_part = parts - 1;
    write_segment(&mut part, last_part, core.buffer())?;
    flush_segment(&mut part, last_part)?;
    Ok(parts)
}

#[cfg(any(test, feature = "std"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BufferedSize(u64);

#[cfg(any(test, feature = "std"))]
impl BufferedSize {
    fn from_core<F: CsvFormat>(core: &RecordCore<F>) -> Self {
        Self(core.len() as u64)
    }
}

#[cfg(any(test, feature = "std"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BufferThreshold(u64);

#[cfg(any(test, feature = "std"))]
impl BufferThreshold {
    fn from_options(options: &EmitOptions) -> Self {
        Self(options.chunk_size().get() as u64)
    }
}

#[cfg(any(test, feature = "std"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SegmentLimit(NonZeroU64);

#[cfg(any(test, feature = "std"))]
impl SegmentLimit {
    fn new(max_bytes: u64) -> Result<Self, Error> {
        NonZeroU64::new(max_bytes)
            .map(Self)
            .ok_or_else(|| Error::detailed(ErrorKind::Configuration, "segment size must be greater than zero"))
    }
}

/// Progress of the currently open segment.
///
/// `written` counts the preamble plus bytes already drained to the sink; any
/// bytes still buffered in `RecordCore` remain pending and are passed
/// separately as `BufferedSize`. `has_records` tracks independently whether at
/// least one record has already been committed to this part so an oversized
/// first record never triggers an empty rollover.
#[cfg(any(test, feature = "std"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SegmentProgress {
    written: u64,
    has_records: bool,
}

#[cfg(any(test, feature = "std"))]
impl SegmentProgress {
    fn from_preamble(preamble: &[u8]) -> Self {
        Self {
            written: preamble.len() as u64,
            has_records: false,
        }
    }
}

#[cfg(any(test, feature = "std"))]
fn segment_would_overflow(progress: SegmentProgress, buffered: BufferedSize, max_bytes: SegmentLimit) -> bool {
    progress.has_records && progress.written.saturating_add(buffered.0) > max_bytes.0.get()
}

#[cfg(any(test, feature = "std"))]
fn buffer_ready(buffered: BufferedSize, threshold: BufferThreshold) -> bool {
    buffered.0 >= threshold.0
}

/// Build the shared preamble for each part: the byte-order mark and the header
/// record.
///
/// The data encoder frames the header and hands back its bytes. That encoder
/// then inspects every data record against the header width.
#[cfg(any(test, feature = "std"))]
fn segment_preamble<F: CsvFormat, T: CsvEncode>(core: &mut RecordCore<F>, bom: bool, options: EmitOptions) -> Result<Vec<u8>, Error> {
    let mut preamble = Vec::new();
    if bom {
        preamble.extend_from_slice(b"\xEF\xBB\xBF");
    }
    if options.writes_headers() {
        core.encode_header::<T>()?;
        preamble.extend_from_slice(core.buffer());
        core.clear();
    }
    Ok(preamble)
}

#[cfg(any(test, feature = "std"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SegmentStage {
    Open,
    Preamble,
    Write,
    Flush,
}

#[cfg(any(test, feature = "std"))]
impl core::fmt::Display for SegmentStage {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let label = match self {
            Self::Open => "open",
            Self::Preamble => "preamble write",
            Self::Write => "write",
            Self::Flush => "flush",
        };
        f.write_str(label)
    }
}

#[cfg(any(test, feature = "std"))]
#[derive(Debug)]
struct SegmentIoError {
    part: usize,
    stage: SegmentStage,
    cause: io::Error,
}

#[cfg(any(test, feature = "std"))]
impl core::fmt::Display for SegmentIoError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "segment {} {} failed: {}", self.part, self.stage, self.cause)
    }
}

#[cfg(any(test, feature = "std"))]
impl std::error::Error for SegmentIoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

#[cfg(any(test, feature = "std"))]
#[cold]
#[inline(never)]
fn segment_io_error(part: usize, stage: SegmentStage, cause: io::Error) -> Error {
    let kind = cause.kind();
    Error::io(
        io::Error::new(kind, SegmentIoError { part, stage, cause }),
        crate::Location::UNKNOWN,
    )
}

#[cfg(any(test, feature = "std"))]
fn next_segment_count(parts: usize) -> Result<usize, Error> {
    parts
        .checked_add(1)
        .ok_or_else(|| Error::detailed(ErrorKind::Encode, "segment count overflow"))
}

/// Open the next part and write the shared preamble.
#[cfg(any(test, feature = "std"))]
fn create_segment<O, W>(open: &mut O, index: usize, preamble: &[u8]) -> Result<W, Error>
where
    O: FnMut(usize) -> io::Result<W>,
    W: io::Write,
{
    let mut part = open(index).map_err(|error| segment_io_error(index, SegmentStage::Open, error))?;
    part.write_all(preamble)
        .map_err(|error| segment_io_error(index, SegmentStage::Preamble, error))?;
    Ok(part)
}

/// Write buffered bytes to the current part.
#[cfg(any(test, feature = "std"))]
fn write_segment<W: io::Write>(part: &mut W, index: usize, bytes: &[u8]) -> Result<(), Error> {
    part.write_all(bytes)
        .map_err(|error| segment_io_error(index, SegmentStage::Write, error))
}

/// Flush the current part.
#[cfg(any(test, feature = "std"))]
fn flush_segment<W: io::Write>(part: &mut W, index: usize) -> Result<(), Error> {
    part.flush().map_err(|error| segment_io_error(index, SegmentStage::Flush, error))
}

#[cfg(all(test, any(test, feature = "std")))]
mod tests {
    use core::cell::RefCell;
    use core::iter;
    use core::num::NonZeroUsize;
    use std::rc::Rc;

    use super::*;
    use crate::config::{Headers, ParseOptions, WriteHeaders};
    use crate::encoding::EncodeVisitor;
    use crate::stream::adapters::SliceReader;
    #[cfg(any(test, feature = "serde"))]
    #[test]
    fn serde_generation_rejects_invalid_formats_before_writing() {
        let invalid = FormatOptions::CSV.delimiter(b'"');
        let mut output = Vec::new();
        for error in [
            serialize_to_vec([7], invalid, EmitOptions::new()).unwrap_err(),
            serialize_to_writer(&mut output, [7], invalid, EmitOptions::new()).unwrap_err(),
        ] {
            assert_eq!(error.kind(), ErrorKind::Configuration);
            assert_eq!(error.to_string(), "delimiter and quote must be distinct");
        }
        assert_eq!(output, b"");
    }

    struct StaticRow;

    impl CsvEncode for StaticRow {
        fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
            visitor.visit_field(0, "heading", b"value")
        }

        fn field_names() -> &'static [&'static str] {
            &["heading"]
        }
    }

    #[test]
    fn encode_append_writer_appends_without_headers_across_dialects() {
        for format in [FormatOptions::CSV, FormatOptions::TSV] {
            let mut output = io::Cursor::new(Vec::new());
            encode_append_writer(&mut output, [StaticRow], format, EmitOptions::new().headers(WriteHeaders::None)).unwrap();
            assert_eq!(output.into_inner(), b"value\n");
        }
    }

    #[test]
    fn segment_writing_returns_split_flush_and_drain_errors() {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        enum Op {
            Open(usize),
            Write(usize),
            Flush,
        }

        struct Row;
        impl CsvEncode for Row {
            fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
                visitor.visit_field(0, "value", b"x")
            }

            fn field_names() -> &'static [&'static str] {
                &["value"]
            }
        }

        struct FaultySink {
            fail_write: bool,
            ops: Rc<RefCell<Vec<Op>>>,
        }
        impl io::Write for FaultySink {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.ops.borrow_mut().push(Op::Write(buf.len()));
                if self.fail_write {
                    return Err(io::Error::new(io::ErrorKind::BrokenPipe, "segment write failure"));
                }
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                self.ops.borrow_mut().push(Op::Flush);
                Err(io::Error::new(io::ErrorKind::WriteZero, "segment flush failure"))
            }
        }

        let cases = [
            (
                "split write",
                4,
                8192,
                3,
                true,
                io::ErrorKind::BrokenPipe,
                vec![Op::Open(0), Op::Write(4)],
            ),
            (
                "split flush",
                4,
                8192,
                3,
                false,
                io::ErrorKind::WriteZero,
                vec![Op::Open(0), Op::Write(4), Op::Flush],
            ),
            (
                "chunk-drain write",
                100,
                1,
                1,
                true,
                io::ErrorKind::BrokenPipe,
                vec![Op::Open(0), Op::Write(2)],
            ),
            (
                "final-drain write",
                100,
                8192,
                1,
                true,
                io::ErrorKind::BrokenPipe,
                vec![Op::Open(0), Op::Write(2)],
            ),
        ];

        for (name, limit, chunk_size, count, fail_write, expected_io, expected_ops) in cases {
            let ops = Rc::new(RefCell::new(Vec::new()));
            let options = EmitOptions::new()
                .headers(WriteHeaders::None)
                .output_chunk_size(NonZeroUsize::new(chunk_size).expect("nonzero"));
            let core = RecordCore::<Dynamic>::build(Vec::new(), FormatOptions::CSV, options).expect("valid configuration");
            let error = write_segments(
                core,
                iter::repeat_with(|| Row).take(count),
                SegmentLimit::new(limit).expect("nonzero limit"),
                |part_index| {
                    ops.borrow_mut().push(Op::Open(part_index));
                    Ok(FaultySink {
                        fail_write,
                        ops: Rc::clone(&ops),
                    })
                },
                false,
                options,
            )
            .expect_err("sink failures must be returned");
            assert_eq!(error.kind(), ErrorKind::Io(expected_io), "{name}");
            assert_eq!(*ops.borrow(), expected_ops, "{name}");
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
    )]
    fn segmented_writer_preserves_order_preambles_and_rollover_bounds() {
        const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";

        struct OwnedRow(Vec<u8>);

        impl CsvEncode for OwnedRow {
            fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
                visitor.visit_field(0, "value", &self.0)
            }

            fn field_names() -> &'static [&'static str] {
                &["value"]
            }
        }

        type SharedParts = Rc<RefCell<Vec<Rc<RefCell<Vec<u8>>>>>>;

        struct SharedPart(Rc<RefCell<Vec<u8>>>);

        impl io::Write for SharedPart {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.borrow_mut().extend_from_slice(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        bolero::check!().with_iterations(256).for_each(|input: &[u8]| {
            let max_bytes = u64::from(input.first().copied().unwrap_or(1) % 64) + 1;
            let chunk_size = usize::from(input.get(1).copied().unwrap_or(1) % 64) + 1;
            let with_headers = input.get(2).copied().unwrap_or(0) & 1 != 0;
            let mut cursor = input.get(3..).unwrap_or(&[]);
            let mut rows = Vec::new();
            while !cursor.is_empty() && rows.len() < 16 {
                let len = usize::from(cursor[0] % 25);
                cursor = &cursor[1..];
                let take = len.min(cursor.len());
                let field: Vec<u8> = cursor[..take].iter().map(|&b| ALPHABET[usize::from(b) % ALPHABET.len()]).collect();
                cursor = &cursor[take..];
                rows.push(field);
            }

            let headers = if with_headers { WriteHeaders::Auto } else { WriteHeaders::None };
            let options = EmitOptions::new()
                .headers(headers)
                .output_chunk_size(NonZeroUsize::new(chunk_size).expect("nonzero"));
            let core = RecordCore::<Dynamic>::build(Vec::new(), FormatOptions::CSV, options).expect("valid config");
            let parts: SharedParts = Rc::new(RefCell::new(Vec::new()));
            let count = write_segments(
                core,
                rows.iter().cloned().map(OwnedRow),
                SegmentLimit::new(max_bytes).expect("nonzero limit"),
                |_| {
                    let buffer = Rc::new(RefCell::new(Vec::new()));
                    parts.borrow_mut().push(Rc::clone(&buffer));
                    Ok(SharedPart(buffer))
                },
                false,
                options,
            )
            .expect("in-memory segmentation succeeds");
            let parts = parts.borrow();
            assert_eq!(count, parts.len());

            let parse_headers = if with_headers { Headers::FirstRecord } else { Headers::None };
            let mut decoded = Vec::new();
            for part in parts.iter() {
                let bytes = part.borrow();
                if with_headers {
                    assert!(bytes.starts_with(b"value\n"), "each part must repeat the header preamble");
                }
                let mut reader = SliceReader::with_options(
                    bytes.as_slice(),
                    FormatOptions::CSV,
                    ParseOptions::new().headers(parse_headers.clone()),
                )
                .expect("segment must be valid CSV");
                let mut part_records = 0usize;
                while let Some(mut line) = reader.next_line().expect("segment line parses") {
                    let record = line.record().expect("segment record parses");
                    decoded.push(record.get(0).expect("single column").to_vec());
                    part_records += 1;
                }
                if bytes.len() as u64 > max_bytes {
                    assert!(
                        part_records <= 1,
                        "only the preamble or a single oversized record may exceed max_bytes"
                    );
                }
            }
            assert_eq!(decoded, rows);
        });
    }

    #[test]
    fn writer_generation_propagates_flush_errors() {
        struct FlushFails;

        impl io::Write for FlushFails {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::new(io::ErrorKind::WriteZero, "flush failed"))
            }
        }

        let error = encode_to_writer(FlushFails, [StaticRow], FormatOptions::CSV, EmitOptions::new())
            .expect_err("encode_to_writer must propagate flush errors");
        assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::WriteZero));
        assert_eq!(error.into_io_error().expect("wrapped io error").kind(), io::ErrorKind::WriteZero);

        #[cfg(any(test, feature = "serde"))]
        {
            let error = serialize_to_writer(FlushFails, [7u32], FormatOptions::CSV, EmitOptions::new())
                .expect_err("serialize_to_writer must propagate flush errors");
            assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::WriteZero));
            assert_eq!(error.into_io_error().expect("wrapped io error").kind(), io::ErrorKind::WriteZero);
        }
    }

    #[cfg(any(test, feature = "serde"))]
    #[test]
    fn serde_generation_matches_vector_and_writer_output_across_dialects() {
        #[derive(::serde::Serialize)]
        struct Row {
            value: u32,
            name: &'static str,
        }

        let rows = [Row { value: 7, name: "first" }, Row { value: 9, name: "second" }];
        for (format, expected) in [
            (FormatOptions::CSV, b"value,name\n7,first\n9,second\n".as_slice()),
            (FormatOptions::TSV, b"value\tname\n7\tfirst\n9\tsecond\n".as_slice()),
        ] {
            let bytes = serialize_to_vec(&rows, format, EmitOptions::new()).expect("vector output");
            assert_eq!(bytes, expected);
            let mut output = Vec::new();
            serialize_to_writer(&mut output, &rows, format, EmitOptions::new()).expect("writer output");
            assert_eq!(output, expected);
        }
    }

    #[test]
    fn segment_boundary_helpers_are_exact() {
        #[derive(Clone, Copy)]
        struct Row {
            a: u32,
            b: &'static str,
        }

        impl CsvEncode for Row {
            fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
                visitor.visit_field(0, "a", self.a.to_string().as_bytes())?;
                visitor.visit_field(1, "b", self.b.as_bytes())
            }

            fn field_names() -> &'static [&'static str] {
                &["a", "b"]
            }
        }

        SegmentLimit::new(0).unwrap_err();
        assert_eq!(SegmentLimit::new(12), Ok(SegmentLimit(NonZeroU64::new(12).expect("nonzero"))));
        assert!(!segment_would_overflow(
            SegmentProgress {
                written: 100,
                has_records: false,
            },
            BufferedSize(100),
            SegmentLimit::new(1).expect("nonzero"),
        ));
        let progress = SegmentProgress {
            written: 4,
            has_records: true,
        };
        assert!(!segment_would_overflow(
            progress,
            BufferedSize(8),
            SegmentLimit::new(12).expect("nonzero")
        ));
        assert!(segment_would_overflow(
            progress,
            BufferedSize(9),
            SegmentLimit::new(12).expect("nonzero")
        ));
        assert!(!buffer_ready(BufferedSize(31), BufferThreshold(32)));
        assert!(buffer_ready(BufferedSize(32), BufferThreshold(32)));

        let options = EmitOptions::new().headers(WriteHeaders::None);
        let mut core = RecordCore::<Dynamic>::build(Vec::new(), FormatOptions::CSV, options).expect("the test encoder is valid");
        core.encode(&Row { a: 1, b: "x" }).expect("the test row encodes");
        assert_eq!(BufferedSize::from_core(&core), BufferedSize(4));
        assert_eq!(
            BufferThreshold::from_options(&options),
            BufferThreshold(options.chunk_size().get() as u64),
        );
        assert_eq!(
            SegmentProgress::from_preamble(b"header\n"),
            SegmentProgress {
                written: 7,
                has_records: false,
            },
        );
    }

    #[test]
    fn segment_io_errors_preserve_part_index_stage_and_cause_and_count_overflow_is_checked() {
        use std::error::Error as StdError;

        struct StaticOne;
        impl CsvEncode for StaticOne {
            fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
                visitor.visit_field(0, "a", b"hello")
            }
            fn field_names() -> &'static [&'static str] {
                &["a"]
            }
        }

        struct FailWriter {
            fail_write: bool,
            fail_flush: bool,
            writes: usize,
            fail_on_write: usize,
        }
        impl io::Write for FailWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.writes += 1;
                if self.fail_write && self.writes == self.fail_on_write {
                    return Err(io::Error::new(io::ErrorKind::BrokenPipe, "boom"));
                }
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                if self.fail_flush {
                    return Err(io::Error::new(io::ErrorKind::BrokenPipe, "flush boom"));
                }
                Ok(())
            }
        }

        // Open failure on part 0.
        let open_err = encode_to_segments_with::<Vec<u8>, _, _, _>(16, [StaticOne], FormatOptions::CSV, EmitOptions::new(), |_| {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "cannot open"))
        })
        .unwrap_err();
        assert_eq!(open_err.kind(), ErrorKind::Io(io::ErrorKind::PermissionDenied));
        let open_source = open_err.source().expect("io source");
        assert!(open_source.to_string().contains("segment 0 open failed"));

        // Preamble write failure on part 0.
        let preamble_err = encode_to_segments_with(16, [StaticOne], FormatOptions::CSV, EmitOptions::new(), |_| {
            Ok(FailWriter {
                fail_write: true,
                fail_flush: false,
                writes: 0,
                fail_on_write: 1,
            })
        })
        .unwrap_err();
        assert!(
            preamble_err
                .source()
                .unwrap()
                .to_string()
                .contains("segment 0 preamble write failed")
        );

        // Body write failure on part 0.
        let write_err = encode_to_segments_with(16, [StaticOne], FormatOptions::CSV, EmitOptions::new(), |_| {
            Ok(FailWriter {
                fail_write: true,
                fail_flush: false,
                writes: 0,
                fail_on_write: 2,
            })
        })
        .unwrap_err();
        assert!(write_err.source().unwrap().to_string().contains("segment 0 write failed"));

        // Flush failure on part 0.
        let flush_err = encode_to_segments_with(16, [StaticOne], FormatOptions::CSV, EmitOptions::new(), |_| {
            Ok(FailWriter {
                fail_write: false,
                fail_flush: true,
                writes: 0,
                fail_on_write: 0,
            })
        })
        .unwrap_err();
        let flush_source = flush_err.source().unwrap();
        assert!(flush_source.to_string().contains("segment 0 flush failed"));
        assert!(flush_source.source().is_some());

        // Checked segment count overflow (COR54).
        assert_eq!(next_segment_count(0).unwrap(), 1);
        let overflow = next_segment_count(usize::MAX).unwrap_err();
        assert_eq!(overflow.kind(), ErrorKind::Encode);
    }
}
