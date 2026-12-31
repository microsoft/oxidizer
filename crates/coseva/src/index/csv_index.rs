// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(all(any(test, feature = "parallel"), any(test, feature = "benchmarking")))]
use core::any::type_name;
#[cfg(test)]
use core::cell::{Cell, RefCell};
#[cfg(all(any(test, feature = "parallel"), any(test, feature = "benchmarking")))]
use core::fmt;
#[cfg(any(test, feature = "parallel"))]
use core::ops::Range;
#[cfg(any(test, feature = "parallel"))]
use core::sync::atomic::{AtomicUsize, Ordering};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
#[cfg(test)]
use std::panic;
use std::path::Path;
#[cfg(test)]
use std::sync::{Arc, Barrier};
#[cfg(any(test, feature = "parallel"))]
use std::thread;

use coseva_unsafe::search;
use coseva_unsafe::span::Span;

#[cfg(any(test, feature = "parallel"))]
use super::block::block_ordinal;
use super::block::{BLOCK_HEADER_BYTES, BLOCK_RECORDS, MAX_ENTRY_BYTES, entry_bytes_for};
use super::csv_index_reader::CsvIndexReader;
use super::entry_writer::{EntryWriter, save_index_to};
use super::format::{
    FIXED_HEADER_BYTES, HASH_BYTES, HashingReader, IndexHeader, READ_OVERRAN_BUFFER, RECORD_COUNT_NOT_USIZE, RECORD_OFFSET_NOT_USIZE,
    Trust, encode_header, entry_location, hash_bytes, io_parser_at, narrow, record_out_of_range, require_empty_index, validate_identity,
    widen,
};
use super::generate::bind_distinct_destinations;
use super::index_options::IndexOptions;
use super::index_scan::{IndexScan, StackBufReader};
use super::positions::{Positions, PositionsBuilder};
use super::replacement::Replacement;
#[cfg(any(test, feature = "parallel"))]
use crate::config::Escape;
use crate::config::{BlankRecords, Dialect, FormatOptions, Headers, Limits, Nulls, ParseOptions, ReadBom, Syntax, Whitespace};
#[cfg(any(test, feature = "parallel"))]
use crate::error::ErrorKind;
use crate::error::{Error, Location};
use crate::format::Dynamic;
#[cfg(feature = "parallel")]
use crate::parallel::available_worker_count;
#[cfg(any(test, feature = "parallel"))]
use crate::parallel::split::{Boundary, Splits};
#[cfg(any(test, feature = "parallel"))]
use crate::parallel::unordered::{NO_FAILURE, PanicFence, fence};
#[cfg(any(test, feature = "parallel"))]
use crate::parallel::{join_worker, spawn_worker};
use crate::search::count1;
use crate::stream::adapters::{IoReader, SliceReader};
#[cfg(test)]
mod survivor_tests;

#[cfg(test)]
std::thread_local! {
    static INDEX_PARSED_ROWS: Cell<usize> = const {
        Cell::new(0)
    };
    static INDEX_PARSER_WORK: Cell<(usize, usize)> = const {
        Cell::new((0, 0))
    };
    static INDEX_OFFSET_ADDITIONS: Cell<usize> = const {
        Cell::new(0)
    };
    static INDEX_PLAIN_SCANS: Cell<usize> = const {
        Cell::new(0)
    };
    static INDEX_HEAP_READ_CAPACITY: Cell<Option<usize>> = const {
        Cell::new(None)
    };
}

#[cfg(test)]
fn record_index_parsed_row() {
    INDEX_PARSED_ROWS.with(|count| count.set(count.get() + 1));
}

#[cfg(test)]
fn check_index_progress<T: Copy + Ord>(previous: &mut Option<T>, current: T) {
    assert!(
        previous.is_none_or(|before| current > before),
        "each continued index scan must consume input"
    );
    *previous = Some(current);
}

/// Largest entry count that an eager index load pre-sizes its tables for.
///
/// The entry count in an index header is untrusted. Pre-sizing to an untrusted
/// count lets a fake header commit large memory before loading rejects it.
/// Above this cap, tables grow as entries arrive and bound memory to real
/// bytes. At most 16 bytes per entry, this cap stays at or below 16 MiB. That
/// sits above typical pre-sized indexes and far below sparse-file claims.
const MAX_EAGER_ENTRY_RESERVE: usize = 1 << 20;
/// Document size where splitting an index build across threads pays off.
///
/// Indexing records only where each record begins, so it does far less work per
/// byte than a full parse. That shifts the break-even point for boundary
/// discovery and worker threads higher. Builds below 8 MiB stay serial.
#[cfg(any(test, feature = "parallel"))]
const PARALLEL_INDEX_THRESHOLD_BYTES: usize = 8 << 20;
/// Chunks to cut per worker when the index build runs in parallel.
///
/// Giving more chunks than workers lets a fast worker take extra chunks so
/// slow chunks do not stall the build. Each chunk costs one parser seek and
/// one stitch piece, which can require decoding and re-storing its blocks.
#[cfg(any(test, feature = "parallel"))]
const INDEX_CHUNKS_PER_THREAD: usize = 16;

fn visit_io_positions<R: Read>(reader: &mut IoReader<R>, mut visit: impl FnMut(usize, u64) -> Result<(), Error>) -> Result<(), Error> {
    #[cfg(test)]
    let mut previous = None;
    while let Some(line) = reader.next_line()? {
        let (start, physical) = line.locate()?;
        #[cfg(test)]
        {
            check_index_progress(&mut previous, start);
            record_index_parsed_row();
        }
        visit(start, physical)?;
    }
    Ok(())
}

/// A record-offset index that lets you seek straight to any record.
///
/// CSV has no record index, so reaching record four million normally requires
/// scanning from the start. You cannot seek to a newline and trust it, because
/// that newline can sit inside a quoted field. Build an index with one scan
/// and optionally save it beside the file. Every later lookup avoids parsing
/// preceding records. For repeated lookups in the same in-memory source, call
/// [`Self::bind`] once and reuse [`BoundSource::parser_at`] so the full-source
/// identity hash is paid once rather than on every seek. This pays off for
/// files read many times, such as report tools, page-based UIs, or out-of-order
/// row samplers.
///
/// The index binds to the exact source bytes. Call [`Self::validate_source`] or
/// [`Self::validate_reader`] to detect a file that changed underneath it.
///
/// Records follow the raw document order, so record 0 is the header row when
/// the document has one.
///
/// ```
/// use coseva::index::{CsvIndex, IndexOptions};
///
/// let source = b"city,population\nBoston,650706\nDenver,715522\n";
/// let index = CsvIndex::build(source, IndexOptions::default())?;
///
/// assert_eq!(index.len(), 3);
///
/// // Jump straight to the second data record.
/// let mut parser = index.parser_at(source, 2)?;
/// let mut line = parser
///     .next_line()?
///     .ok_or_else(|| std::io::Error::other("expected record 2"))?;
/// assert_eq!(line.record()?.get_str(0)?, Some("Denver"));
///
/// // The index still describes these bytes.
/// assert!(index.validate_source(source).is_ok());
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
///
/// For a source larger than memory, call [`crate::index::create_path`] to
/// build without holding the document. Use [`CsvIndexReader`] to look up
/// positions without holding the index.
#[derive(Clone, Eq, PartialEq)]
pub struct CsvIndex {
    source_len: u64,
    source_hash: [u8; HASH_BYTES],
    format: FormatOptions,
    limits: Limits,
    positions: Positions,
}

impl core::fmt::Debug for CsvIndex {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CsvIndex")
            .field("source_len", &self.source_len)
            .field("records", &self.positions.len())
            .field("format", &self.format)
            .field("limits", &self.limits)
            .field("positions", &self.positions)
            .finish_non_exhaustive()
    }
}

impl CsvIndex {
    /// Build an index for an in-memory source.
    ///
    /// ```
    /// use coseva::index::{CsvIndex, IndexOptions};
    ///
    /// let source = b"city,population\nBoston,650706\nDenver,715522\n";
    /// let index = CsvIndex::build(source, IndexOptions::default())?;
    ///
    /// // Jump straight to record 2 (the second data row) and confirm it's the right one.
    /// let mut parser = index.parser_at(source, 2)?;
    /// let mut line = parser
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected record 2"))?;
    /// assert_eq!(line.record()?.get_str(0)?, Some("Denver"));
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the first CSV syntax or resource-limit error, or an I/O error
    /// if a parallel build cannot start a thread.
    pub fn build(source: impl AsRef<[u8]>, options: IndexOptions) -> Result<Self, Error> {
        let source = source.as_ref();
        let (positions, source_hash) = build_positions(source, options)?;
        Ok(Self {
            source_len: widen(source.len()),
            source_hash,
            format: options.format,
            limits: options.limits,
            positions,
        })
    }

    /// Build an index and persist it to a path, as [`Self::save`] does.
    ///
    /// ```
    /// use coseva::index::{CsvIndex, IndexOptions};
    ///
    /// let directory = tempfile::tempdir()?;
    /// let source_path = directory.path().join("cities.csv");
    /// let index_path = directory.path().join("cities.idx");
    /// std::fs::write(
    ///     &source_path,
    ///     b"city,population\nBoston,650706\nDenver,715522\n",
    /// )?;
    ///
    /// let index = CsvIndex::build_path(&source_path, &index_path, IndexOptions::default())?;
    ///
    /// // Jump straight to record 2 (the second data row) and confirm it's the right one.
    /// let mut parser = index.parser_at_path(&source_path, 2)?;
    /// let mut line = parser
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected record 2"))?;
    /// assert_eq!(line.record()?.get_str(0)?, Some("Denver"));
    ///
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a configuration error when `source_path` and `index_path` name
    /// the same file, or a source-reading, parse, or index-writing error.
    pub fn build_path(source_path: impl AsRef<Path>, index_path: impl AsRef<Path>, options: IndexOptions) -> Result<Self, Error> {
        let bound = bind_distinct_destinations(source_path.as_ref(), index_path.as_ref())?;
        let source = File::open(&bound.source).map_err(Error::io_at_start)?;
        let estimated_len = source.metadata().map_or(0, |meta| usize::try_from(meta.len()).unwrap_or(0));
        let mut positions = positions_for(estimated_len / 64, estimated_len);
        let (source_len, source_hash) = scan_stream_positions(source, options, &mut positions)?;
        let index = Self {
            source_len,
            source_hash,
            format: options.format,
            limits: options.limits,
            positions: positions.finish(),
        };
        index.save_in(&bound.index_directory, &bound.index_name)?;
        Ok(index)
    }

    /// Number of indexed records.
    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.positions.len()
    }

    /// Whether no records were indexed.
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.positions.len() == 0
    }

    /// CSV format used while indexing.
    #[inline]
    #[must_use]
    pub const fn format(&self) -> FormatOptions {
        self.format
    }

    /// Parsing limits a parser created from this index enforces.
    ///
    /// These are the limits the index was built with or, for a loaded index,
    /// the stored limits after the cap applied while loading.
    #[inline]
    #[must_use]
    pub const fn limits(&self) -> Limits {
        self.limits
    }

    /// Byte offset of one zero-based record.
    #[must_use]
    pub fn record_offset(&self, record: usize) -> Option<u64> {
        self.positions.get(record).map(|(offset, _)| offset)
    }

    /// One-based physical line of one zero-based record.
    #[must_use]
    pub fn record_line(&self, record: usize) -> Option<u64> {
        self.positions.get(record).map(|(_, line)| line)
    }

    /// Make sure that this index still matches `source`.
    ///
    /// An index binds to the exact source bytes. Test any index loaded from
    /// disk before using it. Otherwise, a changed file will silently yield the
    /// wrong records.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::SourceMismatch`] when the length or content of
    /// `source` differs from the indexed bytes.
    pub fn validate_source(&self, source: impl AsRef<[u8]>) -> Result<(), Error> {
        let source = source.as_ref();
        let actual_len = u64::try_from(source.len()).unwrap_or(u64::MAX);
        if actual_len != self.source_len {
            return Err(super::format::source_length_mismatch(self.source_len, actual_len));
        }
        if hash_bytes(source) != self.source_hash {
            return Err(super::format::source_digest_mismatch());
        }
        Ok(())
    }

    /// Create a slice parser starting at one indexed record.
    ///
    /// The returned parser uses the indexed format and treats all records as
    /// data, avoiding parsing any preceding records. Because it spans the whole
    /// source and seeks forward, its byte, line, and record counters stay
    /// absolute against the file. The first record carries index `record`, not
    /// zero.
    ///
    /// This one-shot method validates the length and content hash of the entire
    /// `source` on every call. When seeking repeatedly in the same unchanged
    /// source, call [`Self::bind`] once and reuse [`BoundSource::parser_at`] to
    /// avoid rehashing `source` on each lookup.
    ///
    /// ```
    /// use coseva::index::{CsvIndex, IndexOptions};
    ///
    /// let source = b"city,population\nBoston,650706\nDenver,715522\nAustin,961855\n";
    /// let index = CsvIndex::build(source, IndexOptions::default())?;
    ///
    /// // Skip directly to record 3, without scanning records 0 through 2.
    /// let mut parser = index.parser_at(source, 3)?;
    /// let mut line = parser
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected record 3"))?;
    /// let record = line.record()?;
    /// assert_eq!(record.index(), 3);
    /// assert_eq!(record.get_str(0)?, Some("Austin"));
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error for a source mismatch, out-of-range record, or invalid
    /// reconstructed parser configuration.
    pub fn parser_at<'source, S: AsRef<[u8]> + ?Sized>(&self, source: &'source S, record: usize) -> Result<SliceReader<'source>, Error> {
        let source = source.as_ref();
        self.validate_source(source)?;
        self.parser_at_validated(source, record)
    }

    /// Bind this index to `source` and test its identity once.
    ///
    /// [`Self::parser_at`] tests `source` and returns a parser in one call.
    /// That works well for a single seek, but it rehashes `source` on every
    /// seek. When reading many records from one source, test identity once
    /// with this method and reuse the returned [`BoundSource`]. Each
    /// [`BoundSource::parser_at`] call then costs only one location lookup and
    /// one parser setup. That cost stays flat regardless of source size or seek
    /// count.
    ///
    /// ```
    /// use coseva::index::{CsvIndex, IndexOptions};
    ///
    /// let source = b"city,population\nBoston,650706\nDenver,715522\nAustin,961855\n";
    /// let index = CsvIndex::build(source, IndexOptions::default())?;
    /// let bound = index.bind(source)?;
    ///
    /// // Every seek below reuses the identity check `bind` already paid for.
    /// for record in 1..index.len() {
    ///     let mut parser = bound.parser_at(record)?;
    ///     let mut line = parser
    ///         .next_line()?
    ///         .ok_or_else(|| std::io::Error::other("expected indexed record"))?;
    ///     assert_eq!(line.record()?.index(), record as u64);
    /// }
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::SourceMismatch`] when the length or content of
    /// `source` differs from the indexed bytes.
    pub fn bind<'index, 'source, S: AsRef<[u8]> + ?Sized>(&'index self, source: &'source S) -> Result<BoundSource<'index, 'source>, Error> {
        let source = source.as_ref();
        self.validate_source(source)?;
        Ok(BoundSource { index: self, source })
    }

    /// Create a slice parser starting at one indexed record without testing
    /// `source` against this index.
    ///
    /// [`Self::parser_at`] calls this after testing `source`.
    /// [`BoundSource::parser_at`] calls this after [`Self::bind`] already
    /// tested `source`.
    fn parser_at_validated<'source>(&self, source: &'source [u8], record: usize) -> Result<SliceReader<'source>, Error> {
        let location = self.location_at(record)?;
        // The parser spans the whole source and starts directly at `location`,
        // keeping byte, line, and record counters absolute against the file.
        SliceReader::build_at_indexed(source, self.format, self.limits, location)
    }
}

/// Build an index in constant memory and stream it straight to `index`.
///
/// Unlike [`CsvIndex::build_path`], this function holds no location table in
/// memory. It writes record positions to `index` during discovery, so memory
/// stays constant regardless of record count. The returned [`CsvIndexReader`]
/// reads positions from `index` on demand for large sources.
///
/// `index` must be empty and support overwriting bytes after a seek, such as
/// a new `Cursor<Vec<u8>>` or a truncated file opened without append mode.
/// This function overwrites `index` from offset 0 and rejects a non-empty
/// `index` before reading `source`. On success, `index` holds the complete
/// index and sits at its end. On failure, the contents of `index` are
/// unspecified.
///
/// ```
/// use coseva::index::{CsvIndex, IndexOptions};
///
/// let source = &b"city,population\nBoston,650706\nDenver,715522\n"[..];
/// let index = std::io::Cursor::new(Vec::new());
/// let mut reader = coseva::index::create(source, index, IndexOptions::default())?;
///
/// // Jump straight to record 2 (the second data row) and confirm it's the right one.
/// let mut parser = reader.parser_at_reader(std::io::Cursor::new(source), 2)?;
/// let mut line = parser
///     .next_line()?
///     .ok_or_else(|| std::io::Error::other("expected record 2"))?;
/// assert_eq!(line.record()?.get_str(0)?, Some("Denver"));
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
///
/// # Borrowing the reader and writer
///
/// This function takes `source` and `index` by value, and the returned reader
/// returns `index` through [`CsvIndexReader::into_inner`]. A caller that must
/// keep either can pass `&mut reader`, because `&mut R` implements [`Read`],
/// [`Write`], and [`Seek`] wherever `R` does.
///
/// # Errors
///
/// Returns [`ErrorKind::Configuration`] when `index` is not empty, or a
/// source-reading, parse, or index-writing error.
pub fn create<R: Read, W: Read + Write + Seek>(source: R, index: W, options: IndexOptions) -> Result<CsvIndexReader<W>, Error> {
    let mut index = index;
    require_empty_index(&mut index)?;
    EntryWriter::with_stack(index, |mut writer| {
        let (source_len, source_hash) = scan_stream_positions(source, options, &mut writer)?;
        let count = writer.count();
        let header_bytes = encode_header(source_len, source_hash, options.format, options.limits, count);
        let (index, layout, header_checksum) = writer.finish_with_meta(&header_bytes)?;
        let header = IndexHeader {
            source_len,
            source_hash,
            format: options.format,
            limits: options.limits,
            count,
        };
        Ok(CsvIndexReader::from_trusted(index, header, layout, header_checksum))
    })
}

/// Build an index for a file in constant memory and save it to a path.
///
/// This is the constant-memory counterpart to [`CsvIndex::build_path`], which
/// builds the full location table in memory before saving. It returns a
/// [`CsvIndexReader`] over the new file so lookups read positions from disk.
/// Like [`CsvIndex::save`], it writes a temporary file beside `index_path` and
/// renames it only after writing finishes.
///
/// ```
/// use coseva::index::{CsvIndex, IndexOptions};
///
/// let directory = tempfile::tempdir()?;
/// let source_path = directory.path().join("cities.csv");
/// let index_path = directory.path().join("cities.idx");
/// std::fs::write(
///     &source_path,
///     b"city,population\nBoston,650706\nDenver,715522\n",
/// )?;
///
/// let mut index = coseva::index::create_path(&source_path, &index_path, IndexOptions::default())?;
///
/// // Jump straight to record 2 (the second data row) and confirm it's the right one.
/// let mut parser = index.parser_at_path(&source_path, 2)?;
/// let mut line = parser
///     .next_line()?
///     .ok_or_else(|| std::io::Error::other("expected record 2"))?;
/// assert_eq!(line.record()?.get_str(0)?, Some("Denver"));
///
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
///
/// # Errors
///
/// Returns a configuration error when `source_path` and `index_path` name
/// the same file, or a source-reading, parse, or index-writing error.
pub fn create_path(
    source_path: impl AsRef<Path>,
    index_path: impl AsRef<Path>,
    options: IndexOptions,
) -> Result<CsvIndexReader<File>, Error> {
    let bound = bind_distinct_destinations(source_path.as_ref(), index_path.as_ref())?;
    let source = File::open(&bound.source).map_err(Error::io_at_start)?;
    let mut replacement = Replacement::begin_in(&bound.index_directory, &bound.index_name)?;
    let reader = create(source, replacement.file_mut(), options)?.with_reader(());
    let file = replacement.commit_into_file()?;
    Ok(reader.with_reader(file))
}

impl CsvIndex {
    /// Make sure that this index matches the bytes produced by `source`.
    ///
    /// This method reads and hashes `source` once, so it can test a huge file
    /// without holding it in memory.
    ///
    /// This method takes `source` by value. If you must keep the reader to
    /// parse it next, pass `&mut reader` and seek it back to the start. That
    /// works because `&mut R` implements [`Read`] wherever `R: Read` does.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::SourceMismatch`] when length or content differs,
    /// or an I/O error when the source cannot be read.
    pub fn validate_reader(&self, source: impl Read) -> Result<(), Error> {
        validate_identity(source, self.source_len, self.source_hash)
    }

    /// Create an [`IoReader`] starting at one indexed record.
    ///
    /// This is the I/O counterpart to [`Self::parser_at`]. It seeks `source`
    /// instead of holding it in memory, so you can read random records in a
    /// file larger than RAM. Like [`Self::parser_at`], the byte, line, and
    /// record counters stay absolute against the file.
    ///
    /// This method tests only the source length, because hashing the whole
    /// source on every seek defeats random access. Call
    /// [`Self::validate_reader`] once beforehand to test the full source
    /// identity.
    ///
    /// ```
    /// use coseva::index::{CsvIndex, IndexOptions};
    ///
    /// let source = b"city,population\nBoston,650706\nDenver,715522\n";
    /// let index = CsvIndex::build(source, IndexOptions::default())?;
    ///
    /// // Jump straight to record 2 (the second data row) and confirm it's the right one.
    /// let mut parser = index.parser_at_reader(std::io::Cursor::new(source), 2)?;
    /// let mut line = parser
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected record 2"))?;
    /// assert_eq!(line.record()?.get_str(0)?, Some("Denver"));
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// # Borrowing the reader
    ///
    /// `source` is taken by value, and [`IoReader::into_inner`] hands it back.
    /// A caller that must keep the reader can pass `&mut reader`, since
    /// `&mut R` implements [`Read`] and [`Seek`] wherever `R` does.
    ///
    /// # Errors
    ///
    /// Returns an error for a source-length mismatch, an out-of-range record,
    /// an invalid reconstructed parser configuration, or a failed seek.
    pub fn parser_at_reader<R: Read + Seek>(&self, source: R, record: usize) -> Result<IoReader<R>, Error> {
        let location = self.location_at(record)?;
        io_parser_at(source, self.source_len, self.format, self.limits, location)
    }

    /// Open a file and create an [`IoReader`] at one indexed record.
    ///
    /// This method tests only the length of the file against the index. It
    /// opens the file fresh each time, so testing it first with
    /// [`Self::validate_reader`] leaves a window where the file can change. To
    /// close that window, open the file once, test it, and pass the same handle
    /// to [`Self::parser_at_reader`]. This still does not detect in-place edits
    /// to the open file.
    ///
    /// ```
    /// use coseva::index::{CsvIndex, IndexOptions};
    ///
    /// let directory = tempfile::tempdir()?;
    /// let source_path = directory.path().join("cities.csv");
    /// std::fs::write(
    ///     &source_path,
    ///     b"city,population\nBoston,650706\nDenver,715522\n",
    /// )?;
    ///
    /// let source = std::fs::read(&source_path)?;
    /// let index = CsvIndex::build(&source, IndexOptions::default())?;
    ///
    /// // Jump straight to record 2 (the second data row) and confirm it's the right one.
    /// let mut parser = index.parser_at_path(&source_path, 2)?;
    /// let mut line = parser
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected record 2"))?;
    /// assert_eq!(line.record()?.get_str(0)?, Some("Denver"));
    ///
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be opened, for a source-length
    /// mismatch, or for an out-of-range record.
    pub fn parser_at_path(&self, source_path: impl AsRef<Path>, record: usize) -> Result<IoReader<File>, Error> {
        let source = File::open(source_path).map_err(Error::io_at_start)?;
        self.parser_at_reader(source, record)
    }

    /// Resolve one record to a bounds-tested absolute parser location.
    fn location_at(&self, record: usize) -> Result<Location, Error> {
        let (offset, line) = self.positions.get(record).ok_or_else(|| record_out_of_range(record))?;
        entry_location(offset, line, self.source_len, record)
    }

    /// Save this index to `path` and replace any existing file there.
    ///
    /// This method writes to a new file in the same directory first. On Unix,
    /// only the owner can read or write that file. It syncs the file and
    /// renames it over `path`. That replaces any existing link instead of
    /// following it. Readers of `path` see either the old file or the whole new
    /// index. If writing fails, `path` stays unchanged; dropping the
    /// uncommitted replacement attempts to remove its temporary file and
    /// ignores removal errors.
    ///
    /// ```
    /// use coseva::index::{CsvIndex, IndexOptions};
    ///
    /// let source = b"city,population\nBoston,650706\nDenver,715522\n";
    /// let index = CsvIndex::build(source, IndexOptions::default())?;
    ///
    /// let directory = tempfile::tempdir()?;
    /// let path = directory.path().join("cities.idx");
    /// index.save(&path)?;
    /// assert_eq!(CsvIndex::load(&path)?, index);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the complete index cannot be written.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), Error> {
        Self::save_with(path.as_ref(), |file| self.save_to(file))
    }

    fn save_with(path: &Path, write: impl FnOnce(&mut File) -> Result<(), Error>) -> Result<(), Error> {
        let mut replacement = Replacement::begin(path)?;
        write(replacement.file_mut())?;
        replacement.commit()
    }

    fn save_in(&self, directory: &Path, name: &OsStr) -> Result<(), Error> {
        let mut replacement = Replacement::begin_in(directory, name)?;
        self.save_to(replacement.file_mut())?;
        replacement.commit()
    }

    /// Write the persisted form of this index to `writer`.
    ///
    /// Unlike [`Self::save`], this write is not atomic. If it fails, `writer`
    /// can hold part of an index, which loading rejects.
    ///
    /// ```
    /// use coseva::index::{CsvIndex, IndexOptions};
    ///
    /// let source = b"city,population\nBoston,650706\nDenver,715522\n";
    /// let index = CsvIndex::build(source, IndexOptions::default())?;
    ///
    /// let mut stored = Vec::new();
    /// index.save_to(&mut stored)?;
    /// assert_eq!(CsvIndex::load_from(std::io::Cursor::new(stored))?, index);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// `writer` is taken by value. A caller that must keep the writer can pass
    /// `&mut writer` instead, since `&mut W` implements [`Write`] wherever
    /// `W: Write` does.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the complete index cannot be written.
    pub fn save_to(&self, writer: impl Write) -> Result<(), Error> {
        let header = self.encode_header(widen(self.positions.len()));
        save_index_to(writer, &header, &self.positions)
    }

    /// Load and inspect a persisted index.
    ///
    /// Loading reads the whole index and tests its checksums. Only load an
    /// index from a trusted source, or rebuild it locally. Checksums catch
    /// accidental damage, not deliberate tampering; format and limit checks
    /// bound parsing behavior, but do not authenticate the file or prove that
    /// stored record positions are valid. This method accepts any stored format
    /// and caps stored limits at [`Limits::DEFAULT`]. A created parser never
    /// exceeds default limits. Use [`Self::load_with_options`] to require a
    /// format or choose a different cap.
    ///
    /// ```
    /// use std::fs::File;
    /// use std::io::Seek as _;
    ///
    /// use coseva::index::{CsvIndex, IndexOptions};
    ///
    /// let directory = tempfile::tempdir()?;
    /// let source_path = directory.path().join("cities.csv");
    /// let index_path = directory.path().join("cities.idx");
    /// std::fs::write(
    ///     &source_path,
    ///     b"city,population\nBoston,650706\nDenver,715522\n",
    /// )?;
    /// CsvIndex::build_path(&source_path, &index_path, IndexOptions::default())?;
    ///
    /// // Later, possibly in another process: load the index, validate the open
    /// // CSV handle once, rewind it, and seek without reopening the path.
    /// // Reusing one handle avoids reopening a replaced path, though it does
    /// // not guard against later in-place edits; keeping full validation
    /// // separate avoids rehashing the CSV on subsequent seeks.
    /// let index = CsvIndex::load(&index_path)?;
    /// let mut source = File::open(&source_path)?;
    /// index.validate_reader(&mut source)?;
    /// source.rewind()?;
    /// let mut parser = index.parser_at_reader(source, 2)?;
    /// let mut line = parser
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected record 2"))?;
    /// assert_eq!(line.record()?.get_str(0)?, Some("Denver"));
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// The `indexed` example program (`crates/coseva/examples/indexed.rs`)
    /// builds, saves, and loads an index over a larger file.
    ///
    /// # Errors
    ///
    /// Returns an I/O, version, truncation, overflow, or checksum error.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, Error> {
        let file = File::open(path)?;
        Self::load_from(file)
    }

    /// Load and inspect an index stored in `reader`, like [`Self::load`] does
    /// for a path.
    ///
    /// This method reads `reader` from start to end through a buffer.
    ///
    /// ```
    /// use std::io::Cursor;
    ///
    /// use coseva::index::{CsvIndex, IndexOptions};
    ///
    /// let source = b"city,population\nBoston,650706\nDenver,715522\n";
    /// let mut stored = Vec::new();
    /// CsvIndex::build(source, IndexOptions::default())?.save_to(&mut stored)?;
    ///
    /// let index = CsvIndex::load_from(Cursor::new(stored))?;
    /// assert_eq!(index.len(), 3);
    /// index.validate_source(source)?;
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// `reader` is taken by value. A caller that must keep the reader can pass
    /// `&mut reader` instead, since `&mut R` implements [`Read`] and [`Seek`]
    /// wherever `R` does.
    ///
    /// # Errors
    ///
    /// Returns an I/O, version, truncation, overflow, or checksum error.
    pub fn load_from(reader: impl Read + Seek) -> Result<Self, Error> {
        Self::decode(reader, Trust::DEFAULT)
    }

    /// Load an index with the expected format and caller-selected limit caps.
    ///
    /// Whereas [`Self::load`] and [`Self::load_from`] accept any stored format
    /// and cap stored limits at [`Limits::DEFAULT`], this method requires the
    /// format in `options` and lowers each stored limit to the matching
    /// caller-supplied limit in `options`, so [`Self::limits`] never exceeds
    /// them.
    ///
    /// ```
    /// use coseva::ErrorKind;
    /// use coseva::config::{FormatOptions, Limits};
    /// use coseva::index::{CsvIndex, IndexOptions};
    ///
    /// let source = b"city,population\nBoston,650706\n";
    /// let index = CsvIndex::build(source, IndexOptions::default())?;
    /// let mut stored = Vec::new();
    /// index.save_to(&mut stored)?;
    ///
    /// let options = IndexOptions::new()
    ///     .format(FormatOptions::CSV)
    ///     .limits(Limits::new(1024, 1024, 4));
    /// let loaded = CsvIndex::load_with_options(std::io::Cursor::new(&stored), options)?;
    /// assert_eq!(loaded.limits(), Limits::new(1024, 1024, 4));
    ///
    /// let options = IndexOptions::new().format(FormatOptions::TSV);
    /// let error = CsvIndex::load_with_options(std::io::Cursor::new(&stored), options)
    ///     .expect_err("a CSV index is not a TSV index");
    /// assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// `reader` is taken by value. A caller that must keep the reader can pass
    /// `&mut reader` instead, since `&mut R` implements [`Read`] and [`Seek`]
    /// wherever `R` does.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidIndex`] when the stored format is not the
    /// one in `options`, or an I/O, version, truncation, overflow, or
    /// checksum error.
    pub fn load_with_options(reader: impl Read + Seek, options: IndexOptions) -> Result<Self, Error> {
        Self::decode(reader, Trust::exact(options))
    }

    fn encode_header(&self, count: u64) -> [u8; FIXED_HEADER_BYTES] {
        encode_header(self.source_len, self.source_hash, self.format, self.limits, count)
    }

    fn decode(reader: impl Read + Seek, trust: Trust) -> Result<Self, Error> {
        let mut reader = reader;
        let file_len = reader.seek(SeekFrom::End(0))?;
        reader.rewind()?;
        // Heuristic buffering crossover: indexes up to 4096 bytes fit in a
        // single `StackBufReader` read with no heap buffer allocation, whereas
        // larger indexes switch to a heuristic 16 KiB `BufReader` (above std's
        // 8 KiB default) to amortize read syscalls across multi-block scans
        // while keeping temporary decode buffer memory modest.
        if file_len > 4096 {
            let mut buf_reader = BufReader::with_capacity(16 * 1024, reader);
            #[cfg(test)]
            INDEX_HEAP_READ_CAPACITY.set(Some(buf_reader.capacity()));
            Self::decode_buffered::<usize>(&mut buf_reader, file_len, trust)
        } else {
            let mut buf_reader = StackBufReader::new(reader);
            #[cfg(test)]
            INDEX_HEAP_READ_CAPACITY.set(None);
            Self::decode_buffered::<usize>(&mut buf_reader, file_len, trust)
        }
    }

    fn decode_buffered<Count: TryFrom<u64>>(buf_reader: &mut impl BufRead, file_len: u64, trust: Trust) -> Result<Self, Error>
    where
        usize: From<Count>,
    {
        let mut scan = IndexScan::begin(buf_reader, file_len)?;
        let header = *scan.header();
        let limits = trust.limits(&header)?;
        let count = usize::from(narrow::<Count>(header.count, RECORD_COUNT_NOT_USIZE)?);
        // The count is untrusted and has been checked only against the index
        // file's *logical* length, which a sparse file can inflate far beyond
        // the bytes it actually stores. Pre-sizing to the full count would let
        // such a file commit memory proportional to a length it cannot back,
        // so the eager reservation is capped and the tables grow from there as
        // entries are genuinely read.
        let reserve = eager_reserve(count);
        let headers = widen(count.div_ceil(BLOCK_RECORDS) * BLOCK_HEADER_BYTES);
        let stored = scan.layout().blocks_len.saturating_sub(headers);
        let entry_bytes = usize::try_from(stored)
            .unwrap_or(
                // #[gamma::skip(expr.decrement, tag = "equivalent", reason = "both usize::MAX and MAX-1 exceed the at-most-16-MiB eager entry cap applied immediately afterward on supported 32/64-bit targets")]
                usize::MAX,
            )
            .min(reserve.saturating_mul(MAX_ENTRY_BYTES));
        let mut positions = PositionsBuilder::with_capacity(reserve, entry_bytes);
        scan.checked_blocks(|block| {
            positions.append_checked(block);
        })?;
        scan.finish()?;
        Ok(Self {
            source_len: header.source_len,
            source_hash: header.source_hash,
            format: header.format,
            limits,
            positions: positions.finish(),
        })
    }
}

// Test-only overrides of `PARALLEL_INDEX_THRESHOLD_BYTES` and the reported CPU
// count, so a test can drive the dispatch below through the public
// `CsvIndex::build` without an 8 MiB fixture or hardware-dependent core count.
// Production code always reads the constant and hardware query; these seams
// only exist under `#[cfg(test)]`, mirroring `TEST_MAX_OFFSET` in
// `engine::framing`.
#[cfg(all(test, any(test, feature = "parallel")))]
std::thread_local! {
    static TEST_PARALLEL_INDEX_THRESHOLD: Cell<Option<usize>> =
        const { Cell::new(None) };
    static TEST_PARALLEL_INDEX_CPUS: Cell<Option<usize>> =
        const { Cell::new(None) };
}

#[cfg(any(test, feature = "parallel"))]
fn parallel_index_threshold() -> usize {
    #[cfg(test)]
    {
        TEST_PARALLEL_INDEX_THRESHOLD
            .with(Cell::get)
            .unwrap_or(PARALLEL_INDEX_THRESHOLD_BYTES)
    }
    #[cfg(not(test))]
    {
        PARALLEL_INDEX_THRESHOLD_BYTES
    }
}

#[cfg(feature = "parallel")]
fn parallel_available_cpus() -> usize {
    #[cfg(test)]
    if let Some(cpus) = TEST_PARALLEL_INDEX_CPUS.with(Cell::get) {
        return cpus;
    }
    available_worker_count().get()
}

// One thread gains nothing from the parallel builder: it still pays for the
// boundary pass and the chunk merge, so a single CPU builds serially.
#[cfg(any(test, feature = "parallel"))]
fn parallel_threads(source_len: usize, format: FormatOptions, available: impl FnOnce() -> usize) -> Option<usize> {
    if source_len < parallel_index_threshold() || !parallel_index_supported(format) {
        return None;
    }
    let threads = available();
    (threads > 1).then_some(threads)
}

/// Build the record positions and the source digest.
fn build_positions(source: &[u8], options: IndexOptions) -> Result<(Positions, [u8; HASH_BYTES]), Error> {
    #[cfg(feature = "parallel")]
    if let Some(threads) = parallel_threads(source.len(), options.format, parallel_available_cpus) {
        match build_positions_parallel(source, options, threads) {
            Ok(result) => return Ok(result),
            Err(error) if matches!(error.kind(), ErrorKind::Io(_)) => {}
            Err(error) => return Err(error),
        }
    }

    let positions = build_positions_serial(source, options)?;
    Ok((positions, hash_bytes(source)))
}

/// Return the quote byte if `options` matches the plain single-byte
/// newline-terminated format.
///
/// In that format, the scanner frames any unquoted record up to 4096 bytes
/// without splitting fields.
fn fast_plain_index_quote(options: IndexOptions) -> Option<u8> {
    let format = options.format;
    if options.limits != Limits::DEFAULT
        || format.trim != Whitespace::NONE
        || format.blank_records != BlankRecords::Preserve
        || format.syntax != Syntax::Strict
        || format.skip_initial_space
        || format.nulls != Nulls::None
    {
        return None;
    }
    match format.dialect {
        Dialect::CSV | Dialect::TSV | Dialect::SEMICOLON | Dialect::PIPE => Some(format.dialect.quote),
        _ => None,
    }
}

fn build_positions_serial(source: &[u8], options: IndexOptions) -> Result<Positions, Error> {
    build_positions_serial_with_bound(source, options, Span::MAX_OFFSET)
}

fn build_positions_serial_with_bound(source: &[u8], options: IndexOptions, max_offset: usize) -> Result<Positions, Error> {
    if let Some(quote) = fast_plain_index_quote(options)
        && source.len() <= max_offset
        && !source.starts_with(b"\xEF\xBB\xBF")
    {
        return build_positions_serial_fast(source, options, quote);
    }
    let mut reader = SliceReader::with_options(
        source,
        options.format,
        ParseOptions::new().headers(Headers::None).limits(options.limits),
    )?;
    let mut positions = positions_for(build_entry_estimate(source, options.format), source.len());
    while let Some(line) =
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "unheaded flexible readers start unfailed; each prior line was located successfully or the loop returned, so advance only positions and all record errors occur in locate")]
        reader.next_line()?
    {
        let (start, physical) = line.locate()?;
        #[cfg(test)]
        record_index_parsed_row();
        positions.push(widen(start), physical);
    }
    Ok(positions.finish())
}

fn build_positions_serial_fast(source: &[u8], options: IndexOptions, quote: u8) -> Result<Positions, Error> {
    const PLAIN_FRAME_MAX: usize = 4 * 1024;
    let mut positions = positions_for(build_entry_estimate(source, options.format), source.len());
    let mut reader: Option<SliceReader<'_>> = None;
    let mut pos = 0_usize;
    let mut line = 1_u64;
    let mut record = 0_u64;
    // #[gamma::skip(literal.int_increment, reason = "the scanner overwrites every element in the returned written-entry prefix before it is read")]
    let mut batch = [0_u64; BLOCK_RECORDS];

    #[cfg(test)]
    let mut previous = None;
    while pos < source.len() {
        #[cfg(test)]
        {
            check_index_progress(&mut previous, pos);
            INDEX_PLAIN_SCANS.set(INDEX_PLAIN_SCANS.get() + 1);
        }
        let (written, next_pos) = search::scan_plain_record_starts(source, pos, quote, PLAIN_FRAME_MAX, &mut batch);
        if written == BLOCK_RECORDS && positions.is_block_aligned() {
            positions.push_plain_block(&batch, line);
            line += BLOCK_RECORDS as u64;
            record += BLOCK_RECORDS as u64;
            pos = next_pos;
            continue;
        }
        if
        // #[gamma::skip(cond.always_true, relational.gt_to_ge, tag = "equivalent", reason = "at zero the batch loop is empty, the scanner leaves next_pos equal to pos, and adding zero to record changes no state, allocation or parser work")]
        written > 0 {
            for &offset in &batch[..written] {
                positions.push(offset, line);
                line += 1;
            }
            record += written as u64;
            pos = next_pos;
            if written == BLOCK_RECORDS {
                continue;
            }
        }
        if pos >= source.len() {
            // #[gamma::skip(loop.break_to_continue, tag = "equivalent", reason = "pos is at EOF, so continue immediately fails the enclosing pos < source.len condition without another scan")]
            break;
        }
        let parser = match &mut reader {
            Some(parser) => parser,
            slot => {
                #[cfg(test)]
                INDEX_PARSER_WORK.with(|work| {
                    let (builds, seeks) = work.get();
                    work.set((builds + 1, seeks));
                });
                slot.insert(
                    // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "the only production caller proves a default-limits plain dialect, valid settings and absence of an initial BOM before entering this helper")]
                    SliceReader::with_options(
                        source,
                        options.format,
                        ParseOptions::new().headers(Headers::None).limits(options.limits),
                    )?,
                )
            }
        };
        #[cfg(test)]
        INDEX_PARSER_WORK.with(|work| {
            let (builds, seeks) = work.get();
            work.set((builds, seeks + 1));
        });
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "the scanner supplies a bounded byte offset and field zero; this unheaded flexible reader has no fallible header or width discovery")]
        parser.seek(Location {
            byte: pos,
            line,
            record,
            field: 0,
        })?;
        let row = parser
            .next_line()?
            .expect("the scanner seeks a complete record boundary before source EOF");
        let (start, physical) = row.locate()?;
        #[cfg(test)]
        record_index_parsed_row();
        positions.push(widen(start), physical);
        let loc = parser.location();
        pos = loc.byte;
        line = loc.line;
        record = loc.record;
    }
    Ok(positions.finish())
}

struct PrefixedReader<'a, R> {
    prefix: &'a [u8],
    rest: R,
}

impl<R: Read> Read for PrefixedReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.prefix.is_empty() {
            let n = buf.len().min(self.prefix.len());
            buf[..n].copy_from_slice(&self.prefix[..n]);
            self.prefix = &self.prefix[n..];
            return Ok(n);
        }
        self.rest.read(buf)
    }
}

fn fill_stream_chunk<R: Read>(source: &mut R, buf: &mut [u8], valid: &mut usize) -> Result<bool, Error> {
    while *valid < buf.len() {
        match source.read(&mut buf[*valid..]) {
            Ok(0) => return Ok(true),
            Ok(n) => {
                if n > buf.len() - *valid {
                    return Err(Error::from(io::Error::new(io::ErrorKind::InvalidData, READ_OVERRAN_BUFFER)));
                }
                *valid += n;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(Error::from(error)),
        }
    }
    Ok(false)
}

trait StreamPositionSink {
    fn push_plain_block(&mut self, offsets: &[u64; BLOCK_RECORDS], first_line: u64) -> Result<(), Error>;
    fn push_row(&mut self, offset: u64, line: u64) -> Result<(), Error>;
}

impl StreamPositionSink for PositionsBuilder {
    fn push_plain_block(&mut self, offsets: &[u64; BLOCK_RECORDS], first_line: u64) -> Result<(), Error> {
        if self.is_block_aligned() {
            Self::push_plain_block(self, offsets, first_line);
        } else {
            for (i, &offset) in offsets.iter().enumerate() {
                self.push(offset, first_line + widen(i));
            }
        }
        Ok(())
    }

    fn push_row(&mut self, offset: u64, line: u64) -> Result<(), Error> {
        self.push(offset, line);
        Ok(())
    }
}

impl<W: Write> StreamPositionSink for EntryWriter<'_, W> {
    fn push_plain_block(&mut self, offsets: &[u64; BLOCK_RECORDS], first_line: u64) -> Result<(), Error> {
        if self.is_block_aligned() {
            EntryWriter::push_plain_block(self, offsets, first_line)
        } else {
            for (i, &offset) in offsets.iter().enumerate() {
                self.push(offset, first_line + widen(i))?;
            }
            Ok(())
        }
    }

    fn push_row(&mut self, offset: u64, line: u64) -> Result<(), Error> {
        self.push(offset, line)
    }
}

fn scan_stream_positions<R: Read, S: StreamPositionSink>(
    source: R,
    options: IndexOptions,
    sink: &mut S,
) -> Result<(u64, [u8; HASH_BYTES]), Error> {
    if let Some(quote) = fast_plain_index_quote(options) {
        visit_stream_positions_fast(source, options, quote, sink)
    } else {
        let source = HashingReader::new(source);
        let mut reader = IoReader::with_options(
            source,
            options.format,
            ParseOptions::new().headers(Headers::None).limits(options.limits),
        )?;
        visit_io_positions(&mut reader, |start, physical| sink.push_row(widen(start), physical))?;
        let source = reader.into_inner();
        Ok((source.len, source.hasher.digest128().to_le_bytes()))
    }
}

fn visit_stream_positions_fast<R: Read, S: StreamPositionSink>(
    source: R,
    options: IndexOptions,
    quote: u8,
    sink: &mut S,
) -> Result<(u64, [u8; HASH_BYTES]), Error> {
    visit_stream_positions_with_offset::<usize, _, _>(source, options, quote, sink)
}

#[expect(
    clippy::too_many_lines,
    reason = "keep chunked SIMD scanning, one-shot small-input fast path, and exact IoReader handoff together"
)]
fn visit_stream_positions_with_offset<Offset: TryFrom<u64>, R: Read, S: StreamPositionSink>(
    mut source: R,
    options: IndexOptions,
    quote: u8,
    sink: &mut S,
) -> Result<(u64, [u8; HASH_BYTES]), Error>
where
    usize: From<Offset>,
{
    const CHUNK_BYTES: usize = 1536;
    const PLAIN_FRAME_MAX: usize = 4 * 1024;
    options.format.validate()?;

    // #[gamma::skip(literal.int_increment, reason = "only the valid-byte prefix is inspected, and reads or copy_within overwrite every byte in that prefix")]
    let mut buf = [0u8; CHUNK_BYTES];
    let mut valid = 0usize;
    let mut eof = fill_stream_chunk(&mut source, &mut buf, &mut valid)?;
    // #[gamma::skip(literal.int_increment, reason = "the scanner overwrites every element in the returned written-entry prefix before it is read")]
    let mut batch = [0_u64; BLOCK_RECORDS];

    if eof {
        let slice = &buf[..valid];
        let digest = hash_bytes(slice);
        let total_len = widen(valid);
        if slice.starts_with(b"\xEF\xBB\xBF") {
            #[cfg(test)]
            INDEX_PARSER_WORK.with(|work| work.set((work.get().0 + 1, work.get().1)));
            let mut reader = SliceReader::with_options(
                slice,
                options.format,
                ParseOptions::new().headers(Headers::None).limits(options.limits),
            )?;
            while let Some(row) =
                // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "BOM rejection was checked by construction; unheaded flexible advancement has no untouched prior row because every yielded row is located before continuing")]
                reader.next_line()?
            {
                let (start, physical) = row.locate()?;
                #[cfg(test)]
                record_index_parsed_row();
                sink.push_row(widen(start), physical)?;
            }
            return Ok((total_len, digest));
        }
        let mut pos = 0usize;
        let mut line = 1u64;
        let mut record = 0u64;
        #[cfg(test)]
        let mut previous = None;
        while pos < slice.len() {
            #[cfg(test)]
            {
                check_index_progress(&mut previous, pos);
                INDEX_PLAIN_SCANS.set(INDEX_PLAIN_SCANS.get() + 1);
            }
            let (written, next_pos) = search::scan_plain_record_starts(
                slice,
                pos,
                quote,
                // #[gamma::skip(expr.decrement, expr.increment, tag = "equivalent", reason = "the input slice fits the 1536-byte fixed buffer, so frame limits 4095, 4096, and 4097 cannot change any scan result, work, or allocation")]
                PLAIN_FRAME_MAX,
                &mut batch,
            );
            if written == BLOCK_RECORDS {
                sink.push_plain_block(&batch, line)?;
                line += BLOCK_RECORDS as u64;
                record += BLOCK_RECORDS as u64;
                pos = next_pos;
                continue;
            }
            if
            // #[gamma::skip(cond.always_true, relational.gt_to_ge, tag = "equivalent", reason = "at zero the batch loop is empty, next_pos equals pos, and record increases by zero; no sink, allocation or parser work changes")]
            written > 0 {
                for &offset in &batch[..written] {
                    sink.push_row(offset, line)?;
                    line += 1;
                }
                record += written as u64;
                pos = next_pos;
            }
            if pos >= slice.len() {
                // #[gamma::skip(loop.break_to_continue, tag = "equivalent", reason = "continue immediately fails pos < slice.len without another scan, allocation, source read or sink call")]
                break;
            }
            #[cfg(test)]
            INDEX_PARSER_WORK.with(|work| work.set((work.get().0 + 1, work.get().1)));
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "the format was validated, production callers proved default limits, BOM is preserved, and the scanner supplies a bounded field-zero location")]
            let mut parser = SliceReader::<Dynamic>::build_at(
                slice,
                options.format.read_bom(ReadBom::Preserve),
                ParseOptions::new().headers(Headers::None).limits(options.limits),
                Location {
                    byte: pos,
                    line,
                    record,
                    field: 0,
                },
            )?;
            while let Some(row) =
                // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "the fresh unheaded flexible reader and each successfully located previous row leave advance with no fallible settlement or header work")]
                parser.next_line()?
            {
                let (start, physical) = row.locate()?;
                #[cfg(test)]
                record_index_parsed_row();
                sink.push_row(widen(start), physical)?;
            }
            break;
        }
        return Ok((total_len, digest));
    }

    let mut source = HashingReader::new(source);
    source.len = widen(valid);
    source.hasher.update(&buf[..valid]);

    let mut base_offset = 0u64;
    let mut line = 1u64;
    let mut record = 0u64;

    #[cfg(test)]
    let mut previous_base = None;
    loop {
        #[cfg(test)]
        check_index_progress(&mut previous_base, base_offset);
        if base_offset == 0 && buf[..valid].starts_with(b"\xEF\xBB\xBF") {
            let prefixed = PrefixedReader {
                prefix: &buf[..valid],
                rest: source,
            };
            #[cfg(test)]
            INDEX_PARSER_WORK.with(|work| work.set((work.get().0 + 1, work.get().1)));
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "the format was validated and production fast-path callers proved default limits; IoReader checks a rejected BOM during reading, not construction")]
            let mut reader = IoReader::with_options(
                prefixed,
                options.format,
                ParseOptions::new().headers(Headers::None).limits(options.limits),
            )?;
            visit_io_positions(&mut reader, |start, physical| sink.push_row(widen(start), physical))?;
            let source = reader.into_inner().rest;
            return Ok((source.len, source.hasher.digest128().to_le_bytes()));
        }

        let safe_end = if eof {
            valid
        } else {
            buf[..valid].iter().rposition(|&b| b == b'\n').map_or(0, |nl| nl + 1)
        };
        let mut cursor = 0usize;
        if
        // #[gamma::skip(cond.always_true, relational.gt_to_ge, tag = "equivalent", reason = "when safe_end is zero, the body only forms an empty slice and the cursor < safe_end loop performs no work; no source read, sink call, allocation, or parser work changes")]
        safe_end > 0 {
            let scan_slice = &buf[..safe_end];
            #[cfg(test)]
            let mut previous = None;
            while cursor < safe_end {
                #[cfg(test)]
                {
                    check_index_progress(&mut previous, cursor);
                    INDEX_PLAIN_SCANS.set(INDEX_PLAIN_SCANS.get() + 1);
                }
                let (written, next_pos) = search::scan_plain_record_starts(
                    scan_slice,
                    cursor,
                    quote,
                    // #[gamma::skip(expr.decrement, expr.increment, tag = "equivalent", reason = "scan_slice fits the 1536-byte fixed buffer, so frame limits 4095, 4096, and 4097 cannot change any scan result, work, or allocation")]
                    PLAIN_FRAME_MAX,
                    &mut batch,
                );
                if written == BLOCK_RECORDS {
                    if base_offset != 0 {
                        for entry in &mut batch {
                            *entry += base_offset;
                            #[cfg(test)]
                            INDEX_OFFSET_ADDITIONS.with(|count| count.set(count.get() + 1));
                        }
                    }
                    sink.push_plain_block(&batch, line)?;
                    line += BLOCK_RECORDS as u64;
                    record += BLOCK_RECORDS as u64;
                    cursor = next_pos;
                    continue;
                }
                if
                // #[gamma::skip(cond.always_true, relational.gt_to_ge, tag = "equivalent", reason = "at zero the empty batch makes no sink calls, next_pos equals cursor, and record increases by zero; no resource or parser work changes")]
                written > 0 {
                    for &rel in &batch[..written] {
                        sink.push_row(base_offset + rel, line)?;
                        line += 1;
                    }
                    record += written as u64;
                    cursor = next_pos;
                }
                if
                // #[gamma::skip(cond.always_true, relational.lt_to_le, tag = "equivalent", reason = "the scanner bounds cursor by safe_end; at equality the next while condition already exits without another iteration, so taking this break changes no source reads, sink calls, allocations, or parser work")]
                cursor < safe_end {
                    break;
                }
            }
        }

        // Handoff invariant: the plain scanner yields whenever it stops before
        // `safe_end` (on a quote, oversized record, or non-plain syntax) or
        // when a non-EOF chunk contains no newline (`safe_end == 0`). Note
        // that `safe_end` marks only the last `'\n'` in `buf`, not a verified
        // record boundary, whereas `cursor` is always at a verified record
        // start. `HashingReader` already hashed every byte in `buf[..valid]`
        // when filling it, so `PrefixedReader` must replay the complete unread
        // suffix `&buf[cursor..valid]` without reading or hashing it again.
        if cursor < safe_end || (safe_end == 0 && !eof) {
            let handoff_byte = usize::from(narrow::<Offset>(base_offset + widen(cursor), RECORD_OFFSET_NOT_USIZE)?);
            // Any initial BOM already took the dedicated handoff above.
            let format = options.format.read_bom(ReadBom::Preserve);
            let prefixed = PrefixedReader {
                prefix: &buf[cursor..valid],
                rest: source,
            };
            #[cfg(test)]
            INDEX_PARSER_WORK.with(|work| work.set((work.get().0 + 1, work.get().1)));
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "the validated format with preserved BOM and default production fast-path limits always constructs; actual I/O and parse failures occur when visiting positions")]
            let mut reader = IoReader::with_options(prefixed, format, ParseOptions::new().headers(Headers::None).limits(options.limits))?;
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "at handoff byte zero line/record are 1/0, and resetting the fresh unheaded BOM-preserving reader to that same start changes no state, allocations or I/O")]
            if handoff_byte != 0 {
                reader.set_start_location(Location {
                    byte: handoff_byte,
                    line,
                    record,
                    field: {
                        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "set_start_location resets only byte, line and record; field is ignored by reset_stream_position")]
                        0
                    },
                });
            }
            visit_io_positions(&mut reader, |start, physical| sink.push_row(widen(start), physical))?;
            let source = reader.into_inner().rest;
            return Ok((source.len, source.hasher.digest128().to_le_bytes()));
        }

        if eof {
            break;
        }
        let leftover = valid - safe_end;
        buf.copy_within(safe_end..valid, 0);
        base_offset += widen(safe_end);
        valid = leftover;
        eof = fill_stream_chunk(&mut source, &mut buf, &mut valid)?;
    }

    Ok((source.len, source.hasher.digest128().to_le_bytes()))
}

// Test-only probes of the last parallel build the current thread drove. Only
// the driving thread writes them, so tests running concurrently on other
// threads cannot overwrite what a test reads after its own build.
#[cfg(all(test, any(test, feature = "parallel")))]
std::thread_local! {
    /// Chunks actually handed to [`locate_chunk`], for the test that shows a
    /// failed build stops rather than indexing the rest of the document.
    static CHUNKS_PARSED: Cell<usize> = const { Cell::new(0) };
    static LAST_PARALLEL_REQUESTED_THREADS: Cell<usize> = const { Cell::new(0) };
    static LAST_PARALLEL_CHUNKS: Cell<usize> = const { Cell::new(0) };
    static LAST_PARALLEL_WORKERS: Cell<usize> = const { Cell::new(0) };
    static LAST_PARALLEL_SPAWNED: Cell<usize> = const { Cell::new(0) };
    static LAST_PARALLEL_DECODED: Cell<usize> = const { Cell::new(0) };
    static LAST_PARALLEL_EDGE_CAPACITY: Cell<usize> = const { Cell::new(0) };
    static LAST_PARALLEL_SCANNER_REACHED: Cell<usize> = const { Cell::new(0) };
    static LAST_PARALLEL_WORKER_FAILURES: Cell<usize> = const { Cell::new(0) };
    static TEST_INDEX_SCANNER_PANIC: Cell<bool> = const { Cell::new(false) };
    static TEST_INDEX_CHUNK_RENDEZVOUS: RefCell<Option<Arc<Barrier>>> = const { RefCell::new(None) };
    #[cfg(any(test, feature = "benchmarking"))]
    static LAST_BENCHMARK_PIECES: Cell<usize> = const { Cell::new(0) };
}

#[cfg(all(test, any(test, feature = "parallel")))]
#[derive(Debug)]
struct InjectedIndexPanic;

#[cfg(any(test, feature = "parallel"))]
fn abandon_index_scan(splits: &Splits<'_>) {
    splits.abandon();
}

#[cfg(all(test, any(test, feature = "parallel"), any(test, feature = "benchmarking")))]
pub(crate) fn benchmark_work_for_testing() -> (usize, usize) {
    (LAST_PARALLEL_SPAWNED.get(), LAST_BENCHMARK_PIECES.get())
}

/// Positions that a worker collected for one chunk.
///
/// Records before the first block boundary (head) and after the last block
/// boundary (tail) cannot form a block alone. The worker keeps those records
/// whole in its edge list. Every block between them is stored complete and
/// ready to copy.
#[cfg(any(test, feature = "parallel"))]
struct ChunkPiece {
    index: usize,
    head: Range<usize>,
    blocks: Range<usize>,
    tail: Range<usize>,
}

/// Everything one worker of a parallel build indexed, and the earliest
/// failure it saw.
#[cfg(any(test, feature = "parallel"))]
struct WorkerPositions {
    blocks: PositionsBuilder,
    edges: Vec<(u64, u64)>,
    pieces: Vec<ChunkPiece>,
    failure: Option<(usize, Error)>,
    /// Chunks this worker handed to [`locate_chunk`].
    #[cfg(test)]
    parsed: usize,
}

/// How much one worker of a parallel build reserves up front.
#[cfg(any(test, feature = "parallel"))]
#[derive(Clone, Copy, Default)]
struct WorkerShare {
    records: usize,
    entry_bytes: usize,
    chunks: usize,
}

#[cfg(any(test, feature = "parallel"))]
impl WorkerPositions {
    fn new(share: WorkerShare) -> Self {
        Self {
            blocks: PositionsBuilder::with_capacity(share.records, share.records.saturating_mul(share.entry_bytes)),
            edges: Vec::with_capacity(share.chunks.saturating_mul(2 * (BLOCK_RECORDS - 1))),
            pieces: Vec::with_capacity(share.chunks),
            failure: None,
            #[cfg(test)]
            parsed: 0,
        }
    }

    /// Drop everything collected past `edges` edges and `blocks` blocks.
    fn truncate(&mut self, edges: usize, blocks: usize) {
        self.edges.truncate(edges);
        self.blocks.truncate(blocks);
    }
}

/// Compute the up-front reservation per worker for `threads` workers over
/// `splits` of a `source_len`-byte source.
///
/// Before the scan reaches the end, it estimates remaining records using the
/// average length of records numbered so far.
#[cfg(any(test, feature = "parallel"))]
fn worker_share(source_len: usize, splits: &Splits<'_>, threads: usize) -> WorkerShare {
    let start = splits.start();
    let chunks = splits.most_chunks();
    let (reached_byte, reached_record) = splits.reached();
    let numbered = usize::try_from(reached_record.saturating_sub(start.record)).unwrap_or(
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "numbered records cannot exceed the source byte count represented by usize, so this conversion fallback is unreachable")]
        0,
    );
    let record_len = reached_byte.saturating_sub(start.byte).checked_div(numbered).unwrap_or(0);
    let records = if reached_byte >= source_len {
        numbered
    } else {
        source_len.saturating_sub(start.byte).checked_div(record_len).unwrap_or(0)
    };
    let threads = threads.min(chunks).max(1);
    let per_worker = records.div_ceil(threads);
    WorkerShare {
        records: per_worker + per_worker / 8,
        entry_bytes: entry_bytes_for(widen(record_len)),
        chunks: chunks.div_ceil(threads) + 1,
    }
}

#[cfg(any(test, feature = "parallel"))]
const fn chunk_is_blocked(start: usize, failure: usize) -> bool {
    start >= failure
}

#[cfg(any(test, feature = "parallel"))]
fn failure_barrier() -> AtomicUsize {
    AtomicUsize::new(NO_FAILURE)
}

#[cfg(any(test, feature = "parallel"))]
fn keep_earliest_failure(earliest: &mut Option<(usize, Error)>, error: Error) {
    if earliest.as_ref().is_none_or(|(offset, _)| error.location().byte < *offset) {
        *earliest = Some((error.location().byte, error));
    }
}

// Test-only skew added to the record number of every chunk boundary after
// the first, so a test can force each chunk's blocks out of line with the
// finished index and the stitch to decode them. A build hands the calling
// thread's skew on to its workers.
#[cfg(all(test, any(test, feature = "parallel")))]
std::thread_local! {
    static TEST_BOUNDARY_RECORD_SKEW: Cell<u64> = const { Cell::new(0) };
}

#[cfg(all(test, any(test, feature = "parallel")))]
fn skew_boundary_record(index: usize, start: Boundary) -> Boundary {
    if index == 0 {
        return start;
    }
    Boundary {
        record: start.record.saturating_add(TEST_BOUNDARY_RECORD_SKEW.with(Cell::get)),
        ..start
    }
}

#[cfg(all(not(test), any(test, feature = "parallel")))]
const fn skew_boundary_record(_index: usize, start: Boundary) -> Boundary {
    start
}

#[cfg(any(test, feature = "parallel"))]
fn earliest_worker_failure(workers: &mut [WorkerPositions]) -> Option<Error> {
    let mut earliest: Option<(usize, Error)> = Option::default();
    for worker in workers {
        if let Some((_, error)) = worker.failure.take() {
            // #[gamma::skip(call_result.default, reason = "keep_earliest_failure returns unit; replacing only its result preserves its mutation of earliest")]
            keep_earliest_failure(&mut earliest, error);
        }
    }
    earliest.map(|(_, error)| error)
}

/// Index `source` on up to `threads` workers.
///
/// Allocations scale with the worker count rather than the record count:
/// thread setup for the boundary scan and workers, plus each worker's parser
/// and position tables. See the `Building in parallel` notes in
/// `crates/coseva/benches/index.rs` for measured figures.
#[cfg(any(test, feature = "parallel"))]
fn build_positions_parallel(source: &[u8], options: IndexOptions, threads: usize) -> Result<(Positions, [u8; HASH_BYTES]), Error> {
    build_positions_parallel_checked(source, options, threads, |_| {})
}

#[cfg(any(test, feature = "parallel"))]
fn build_positions_parallel_checked(
    source: &[u8],
    options: IndexOptions,
    threads: usize,
    on_refusal: impl FnOnce(&Splits<'_>),
) -> Result<(Positions, [u8; HASH_BYTES]), Error> {
    #[cfg(test)]
    LAST_PARALLEL_REQUESTED_THREADS.set(threads);
    let start = Boundary::from(index_parser(source, options)?.location());

    let splits = Splits::new(source, options.format.dialect, start, threads * INDEX_CHUNKS_PER_THREAD);
    // `next` only allocates unique chunk ordinals, so `Ordering::Relaxed`
    // suffices; boundary publication and visibility synchronize separately
    // inside `Splits::chunk`.
    let next = AtomicUsize::new(0);
    // The earliest failure any worker has seen. A chunk beginning at or after
    // it holds only records later than the error that will be reported, so
    // indexing it is work whose result is thrown away — and on a malformed
    // document that is the whole rest of the file, on every thread.
    // `Ordering::Relaxed` suffices because `barrier` is only a best-effort
    // pruning hint; exact earliest-error selection runs after `thread::scope`
    // joins every worker.
    let barrier = failure_barrier();
    #[cfg(test)]
    let skew = TEST_BOUNDARY_RECORD_SKEW.with(Cell::get);
    #[cfg(test)]
    let rendezvous = TEST_INDEX_CHUNK_RENDEZVOUS.with(|cell| cell.borrow_mut().take());
    #[cfg(test)]
    let scanner_reached = AtomicUsize::new(0);

    let (mut workers, source_hash) = thread::scope(|scope| {
        #[cfg(test)]
        let scanner_panic = TEST_INDEX_SCANNER_PANIC.replace(false);
        let scan_splits = &splits;
        #[cfg(test)]
        let scanner_reached_ref = &scanner_reached;
        let scanner = spawn_worker(scope, move || {
            #[cfg(test)]
            if scanner_panic {
                panic::panic_any(InjectedIndexPanic);
            }
            scan_splits.scan();
            #[cfg(test)]
            scanner_reached_ref.store(scan_splits.reached().0, Ordering::Relaxed);
        })?;
        let mut handles = Vec::new();
        let mut refused = None;
        for _ in splits.first_chunks(threads.max(1)) {
            let (next, barrier, splits) = (&next, &barrier, &splits);
            #[cfg(test)]
            let rendezvous = rendezvous.clone();
            let spawned = spawn_worker(scope, move || {
                #[cfg(test)]
                TEST_BOUNDARY_RECORD_SKEW.with(|cell| cell.set(skew));
                #[cfg(test)]
                TEST_INDEX_CHUNK_RENDEZVOUS.with(|cell| *cell.borrow_mut() = rendezvous);
                let _stop_siblings = PanicFence(barrier);
                index_chunks(source, options, splits, next, barrier, threads)
            });
            match spawned {
                Ok(handle) => handles.push(handle),
                Err(error) => {
                    // The workers already started then find no further chunk.
                    // #[gamma::skip(call_result.default, tag = "equivalent", reason = "abandon_index_scan returns unit; replacing only its result preserves the actual abandonment")]
                    abandon_index_scan(splits);
                    on_refusal(splits);
                    refused = Some(error);
                    // #[gamma::skip(loop.break_to_continue, loop.delete_break, tag = "equivalent", reason = "abandon makes every subsequent first_chunks iterator predicate false before any further spawn, parse or source work")]
                    break;
                }
            }
        }
        #[cfg(test)]
        LAST_PARALLEL_SPAWNED.set(handles.len());

        // The digest cannot be split across chunks, so the calling thread
        // computes it while the workers index.
        let source_hash = refused.map_or_else(|| Ok(hash_bytes(source)), Err);
        let workers = handles.into_iter().map(join_worker).collect::<Vec<_>>();
        join_worker(scanner);
        #[cfg(test)]
        LAST_PARALLEL_SCANNER_REACHED.set(scanner_reached.load(Ordering::Relaxed));
        source_hash.map(|source_hash| (workers, source_hash))
    })?;
    #[cfg(test)]
    {
        LAST_PARALLEL_CHUNKS.set(splits.chunk_count());
        LAST_PARALLEL_WORKERS.set(workers.len());
        CHUNKS_PARSED.set(workers.iter().map(|worker| worker.parsed).sum());
        LAST_PARALLEL_EDGE_CAPACITY.set(workers.iter().map(|worker| worker.edges.capacity()).sum());
        LAST_PARALLEL_WORKER_FAILURES.set(workers.iter().filter(|worker| worker.failure.is_some()).count());
    }

    if let Some(error) = earliest_worker_failure(&mut workers) {
        return Err(error);
    }
    // #[gamma::skip(expr.increment, tag = "equivalent", reason = "only entry_bytes is read; that field depends solely on the reached sample, not the source_len or threads arguments, and neither increment can overflow on a successful build")]
    let entry_bytes = worker_share(source.len(), &splits, threads).entry_bytes;
    let positions = stitch_positions(&workers, entry_bytes);
    Ok((positions, source_hash))
}

/// Join all worker pieces into the finished positions in chunk order.
///
/// Stitching copies stored blocks directly when prior records end on a block
/// boundary. That holds whenever the boundary scan numbered the chunk
/// accurately. Otherwise, the stitch pass decodes and stores those blocks
/// again.
#[cfg(any(test, feature = "parallel"))]
fn stitch_positions(workers: &[WorkerPositions], entry_bytes: usize) -> Positions {
    let mut pieces = workers
        .iter()
        .flat_map(|worker| worker.pieces.iter().map(move |piece| (worker, piece)))
        .collect::<Vec<_>>();
    pieces.sort_unstable_by_key(|(_, piece)| piece.index);
    let (records, bytes) = workers.iter().fold((0, 0), |(records, bytes), worker| {
        (
            records + worker.blocks.len() + worker.edges.len(),
            bytes + worker.blocks.whole_blocks().entry_bytes() + worker.edges.len() * entry_bytes,
        )
    });
    let mut positions = PositionsBuilder::with_capacity(records, bytes);
    #[cfg(test)]
    let mut decoded = 0;
    for (worker, piece) in pieces {
        let edges = |range: &Range<usize>| worker.edges.get(range.clone()).unwrap_or_default();
        positions.extend_edges(edges(&piece.head));
        let copied = positions.extend_from(worker.blocks.whole_blocks(), piece.blocks.clone());
        #[cfg(test)]
        {
            decoded += usize::from(!copied && !piece.blocks.is_empty());
        }
        #[cfg(not(test))]
        {
            _ = copied;
        }
        positions.extend_edges(edges(&piece.tail));
    }
    #[cfg(test)]
    LAST_PARALLEL_DECODED.set(decoded);
    positions.finish()
}

/// Output of one worker from a parallel index build of a default-format source,
/// ready for [`stitch_positions`].
#[cfg(all(any(test, feature = "parallel"), any(test, feature = "benchmarking")))]
pub(crate) struct BenchmarkStitch {
    workers: Vec<WorkerPositions>,
    entry_bytes: usize,
}

#[cfg(all(any(test, feature = "parallel"), any(test, feature = "benchmarking")))]
impl fmt::Debug for BenchmarkStitch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let full = type_name::<Self>();
        let name = full.rsplit_once("::").map_or(full, |(_, tail)| tail);
        f.debug_struct(name)
            .field("workers", &self.workers.len())
            .field("entry_bytes", &self.entry_bytes)
            .finish_non_exhaustive()
    }
}

/// Index `source` in `chunks` chunks on the calling thread as a single worker.
///
/// This mirrors a parallel build so the stitch input does not depend on thread
/// scheduling.
#[cfg(all(any(test, feature = "parallel"), any(test, feature = "benchmarking")))]
pub(crate) fn benchmark_stitch_input(source: &[u8], chunks: usize) -> Result<BenchmarkStitch, Error> {
    let options = IndexOptions::default();
    // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "benchmark options are fixed valid defaults with BOM detection; parser construction performs no record parsing")]
    let start = Boundary::from(index_parser(source, options)?.location());
    let splits = Splits::new(source, options.format.dialect, start, chunks);
    splits.scan();
    let mut worker = index_chunks(
        source,
        options,
        &splits,
        &AtomicUsize::new(0),
        &failure_barrier(),
        // #[gamma::skip(literal.int_decrement, tag = "equivalent", reason = "index_chunks uses threads only for worker_share, which clamps both zero and one to one worker")]
        1,
    );
    if let Some((_, error)) = worker.failure.take() {
        return Err(error);
    }
    #[cfg(test)]
    LAST_BENCHMARK_PIECES.set(worker.pieces.len());
    Ok(BenchmarkStitch {
        workers: vec![worker],
        entry_bytes: {
            // #[gamma::skip(expr.increment, literal.int_decrement, literal.int_increment, tag = "equivalent", reason = "only entry_bytes is used; it depends solely on the reached byte/record sample, not source_len or the worker count")]
            worker_share(source.len(), &splits, 1).entry_bytes
        },
    })
}

/// Stitch a [`benchmark_stitch_input`] and return the finished entry bytes.
#[cfg(all(any(test, feature = "parallel"), any(test, feature = "benchmarking")))]
pub(crate) fn benchmark_stitch(input: &BenchmarkStitch) -> usize {
    stitch_positions(&input.workers, input.entry_bytes).entry_bytes()
}

/// Digest `source` as every index build does.
#[cfg(any(test, feature = "benchmarking"))]
pub(crate) fn benchmark_hash(source: &[u8]) -> [u8; HASH_BYTES] {
    hash_bytes(source)
}

#[cfg(all(any(test, feature = "parallel"), any(test, feature = "benchmarking")))]
pub(crate) fn benchmark_build(source: &[u8], threads: usize) -> Result<usize, Error> {
    build_positions_parallel(source, IndexOptions::default(), threads).map(|(positions, _)| positions.len())
}

/// Run one worker in a parallel build and index each claimed chunk into whole
/// blocks and edges.
///
/// Up to `threads` workers can share the chunks. After claiming a chunk, the
/// worker reserves capacity based on current scan progress.
#[cfg(any(test, feature = "parallel"))]
fn index_chunks(
    source: &[u8],
    options: IndexOptions,
    splits: &Splits<'_>,
    next: &AtomicUsize,
    barrier: &AtomicUsize,
    threads: usize,
) -> WorkerPositions {
    let mut worker = WorkerPositions::new(WorkerShare::default());
    let mut reserved = false;
    let mut parser = match index_parser(source, options) {
        Ok(parser) => parser,
        Err(error) => {
            fence(barrier, error.location().byte);
            // #[gamma::skip(call_result.default, reason = "the helper returns unit and still records the failure before its result is replaced")]
            keep_earliest_failure(&mut worker.failure, error);
            return worker;
        }
    };
    loop {
        // #[gamma::skip(literal.int_decrement, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        let index = next.fetch_add(1, Ordering::Relaxed);
        let Some((start, end)) = splits.chunk(index) else {
            return worker;
        };
        let start = skew_boundary_record(index, start);
        if chunk_is_blocked(start.byte, barrier.load(Ordering::Relaxed)) {
            continue;
        }
        #[cfg(test)]
        if index < 2
            && let Some(rendezvous) = TEST_INDEX_CHUNK_RENDEZVOUS.with(|cell| cell.borrow().clone())
        {
            rendezvous.wait();
        }
        if !reserved {
            // Nothing is indexed yet, so the worker can be replaced outright.
            worker = WorkerPositions::new(worker_share(source.len(), splits, threads));
            reserved = true;
        }
        #[cfg(test)]
        {
            worker.parsed += 1;
        }
        let end = end.unwrap_or(source.len());
        let lead = (BLOCK_RECORDS - block_ordinal(start.record)) % BLOCK_RECORDS;
        let (head, blocks) = (worker.edges.len(), worker.blocks.block_count());
        let outcome = match locate_chunk(&mut parser, start, end, lead, &mut worker) {
            Ok(true) => Ok(()),
            // A record ran past the chunk's end, so the chunk is indexed again
            // over only its own bytes, as a serial build of them would.
            Ok(false) => {
                worker.truncate(head, blocks);
                index_parser(&source[..end], options)
                    .and_then(|mut parser| locate_chunk(&mut parser, start, end, lead, &mut worker).map(drop))
            }
            Err(error) => Err(error),
        };
        match outcome {
            Ok(()) => {
                let tail = worker.edges.len();
                worker.blocks.drain_partial(&mut worker.edges);
                worker.pieces.push(ChunkPiece {
                    index,
                    head: head..tail,
                    blocks: blocks..worker.blocks.block_count(),
                    tail: tail..worker.edges.len(),
                });
            }
            Err(error) => {
                worker.truncate(head, blocks);
                fence(barrier, error.location().byte);
                // #[gamma::skip(call_result.default, reason = "the helper returns unit and still records the failure before its result is replaced")]
                keep_earliest_failure(&mut worker.failure, error);
            }
        }
    }
}

/// Index the records in one chunk from `start` to `end` and return whether the
/// last record ended at `end`.
///
/// The first `lead` records go to the edge list of the worker, so the rest
/// begin on a block boundary of the finished index.
#[cfg(any(test, feature = "parallel"))]
fn locate_chunk(
    parser: &mut SliceReader<'_>,
    start: Boundary,
    end: usize,
    lead: usize,
    worker: &mut WorkerPositions,
) -> Result<bool, Error> {
    // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "all callers supply an actual split boundary within the parser slice, field zero, and unheaded flexible settings with no discovery to fail")]
    parser.seek(start.into())?;
    let mut lead = lead;
    while parser.byte_offset() < end {
        let Some(line) =
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "the boundary seek reset failure state, headers are settled, and every preceding line was located successfully or this function returned")]
            parser.next_line()?
        else {
            // #[gamma::skip(loop.break_to_continue, tag = "equivalent", reason = "loop entry is before a bounded chunk end; with no comments, preserved blanks and settled headers, positioning cannot return EOF before that end")]
            break;
        };
        let (start, physical) = line.locate()?;
        if lead == 0 {
            worker.blocks.push(widen(start), physical);
        } else {
            lead -= 1;
            worker.edges.push((widen(start), physical));
        }
    }
    Ok(parser.byte_offset() == end)
}

#[cfg(any(test, feature = "parallel"))]
fn index_parser(source: &[u8], options: IndexOptions) -> Result<SliceReader<'_>, Error> {
    SliceReader::with_options(
        source,
        options.format,
        ParseOptions::new().headers(Headers::None).limits(options.limits),
    )
}

#[cfg(any(test, feature = "parallel"))]
fn parallel_index_supported(format: FormatOptions) -> bool {
    format.dialect.comment.is_none()
        && format.dialect.escape == Escape::DoubleQuote
        && !format.dialect.multibyte()
        && format.syntax.quoting_enabled()
        && !format.syntax.permits_unquoted_quotes()
        && format.blank_records != BlankRecords::Skip
}

/// Document size at which `build` begins estimating its table capacity.
///
/// The slack that doubling leaves is a fraction of the index, so it only
/// matters once the index itself does. Keeping small documents off the estimate
/// keeps the cheapest index path free of the counting scan entirely.
const BUILD_ESTIMATE_THRESHOLD: usize = 1024 * 1024;

/// Smallest mean record size that makes an estimate worth acting on.
///
/// Record endings inside quoted fields count like real endings, so a dense
/// quoted document looks like very short records. Above this density, the
/// builder ignores the count and lets tables grow instead of committing excess
/// memory.
const MIN_ESTIMATED_RECORD_BYTES: usize = 8;

/// Estimates how many entries an in-memory document will index for up-front
/// reservation in `build`.
///
/// Doubling both tables from empty leaves up to half the final capacity as
/// slack at peak. Peak memory bounds large document builds.
///
/// Counting record endings adds a second pass, so `build` runs it only above
/// [`BUILD_ESTIMATE_THRESHOLD`] where saved slack outweighs the scan. Prefix
/// sampling was tested and rejected. When early records are shorter than the
/// document mean, a prefix projection overshoots to the same capacity as
/// doubling and saves nothing.
///
/// The count can only overshoot the true record count, never undershoot it, so
/// the reservation avoids regrowth. Neither direction affects correctness. The
/// density limit caps the estimate at
/// `source.len() / MIN_ESTIMATED_RECORD_BYTES` entries with two-byte deltas.
/// The tables reserve at most one third of the in-memory source size, and a
/// short estimate resumes doubling. [`MAX_EAGER_ENTRY_RESERVE`] guards
/// untrusted headers and does not apply here, because capping causes doubling
/// and shrinking.
fn build_entry_estimate(source: &[u8], format: FormatOptions) -> usize {
    if source.len() < BUILD_ESTIMATE_THRESHOLD {
        // #[gamma::skip(return_value.default, reason = "the default usize is exactly the existing zero return")]
        return 0;
    }
    let terminator = format.dialect.record_ending.byte();
    let mut endings = count1(terminator, source);
    if !source.ends_with(&[terminator]) {
        endings = endings.saturating_add(1);
    }
    if source.len() / endings < MIN_ESTIMATED_RECORD_BYTES {
        // #[gamma::skip(return_value.default, reason = "the default usize is exactly the existing zero return")]
        return 0;
    }
    endings
}

fn eager_reserve(count: usize) -> usize {
    count.min(MAX_EAGER_ENTRY_RESERVE)
}

/// A builder sized for `records` records spread evenly over `source_len`
/// bytes.
fn positions_for(records: usize, source_len: usize) -> PositionsBuilder {
    // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "division fails only for zero records, which reserves zero entries; fallback lengths zero and one also select the same one-byte delta width")]
    let record_len = source_len.checked_div(records).unwrap_or(0);
    let entries = records - records.div_ceil(BLOCK_RECORDS);
    PositionsBuilder::with_capacity(records, entries.saturating_mul(entry_bytes_for(widen(record_len))))
}

/// A source bound to a [`CsvIndex`] after one identity test.
///
/// [`CsvIndex::bind`] returns this value. Every [`Self::parser_at`] call skips
/// the source hash that [`CsvIndex::parser_at`] repeats, because `bind` already
/// proved that `source` matches the indexed bytes and the borrowed slice stays
/// unchanged for its lifetime.
#[derive(Clone, Copy)]
pub struct BoundSource<'index, 'source> {
    index: &'index CsvIndex,
    source: &'source [u8],
}

impl core::fmt::Debug for BoundSource<'_, '_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("BoundSource")
            .field("index", self.index)
            .field("source_len", &self.source.len())
            .finish_non_exhaustive()
    }
}

impl<'source> BoundSource<'_, 'source> {
    /// Create a slice parser starting at one indexed record.
    ///
    /// This matches [`CsvIndex::parser_at`], except [`CsvIndex::bind`] already
    /// tested `source`. Each call costs only a location lookup and parser
    /// setup, never another pass over `source`.
    ///
    /// # Errors
    ///
    /// Returns an error for an out-of-range record or invalid reconstructed
    /// parser configuration.
    pub fn parser_at(&self, record: usize) -> Result<SliceReader<'source>, Error> {
        self.index.parser_at_validated(self.source, record)
    }

    /// Reposition an existing slice parser to `record` without reallocating
    /// its internal buffers.
    ///
    /// Create the initial parser with [`Self::parser_at`] and pass it here on
    /// subsequent seeks to reuse its scratch and span storage.
    ///
    /// # Errors
    ///
    /// Returns an error for an out-of-range record or if `parser` cannot seek
    /// to the indexed location.
    pub fn seek_parser(&self, parser: &mut SliceReader<'source>, record: usize) -> Result<(), Error> {
        let location = self.index.location_at(record)?;
        parser.seek(location)
    }
}

#[cfg(test)]
mod tests {
    use core::iter;
    use core::ops::Deref;
    use core::panic::{RefUnwindSafe, UnwindSafe};
    use core::sync::atomic::AtomicUsize;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Barrier};
    use std::{fs, io, thread};

    use super::super::format::{INDEX_BLOCK_WIDTHS_INVALID, INDEX_DIRECTORY_MISMATCH, LOCATION_TABLE_LENGTH_MISMATCH};
    use super::{BoundSource, CsvIndex, ErrorKind, hash_bytes};
    #[cfg(any(test, feature = "parallel"))]
    use super::{
        Boundary, CHUNKS_PARSED, INDEX_CHUNKS_PER_THREAD, LAST_PARALLEL_WORKER_FAILURES, Ordering, Splits, TEST_BOUNDARY_RECORD_SKEW,
        TEST_INDEX_CHUNK_RENDEZVOUS, build_positions_parallel, build_positions_serial,
    };
    #[cfg(feature = "parallel")]
    use super::{TEST_PARALLEL_INDEX_CPUS, TEST_PARALLEL_INDEX_THRESHOLD};
    #[cfg(any(test, feature = "parallel"))]
    use crate::config::{BlankRecords, Escape, Recovery, Syntax};
    use crate::config::{FormatOptions, Limits, RecordEnding};
    use crate::index::IndexOptions;
    #[cfg(any(test, feature = "parallel"))]
    use crate::parallel::SPAWNS_BEFORE_REFUSAL;
    #[cfg(any(test, feature = "parallel"))]
    use crate::{Error, Location};

    #[test]
    fn csv_index_and_bound_source_are_unwind_safe() {
        fn assert_unwind_safe<T: UnwindSafe + RefUnwindSafe>() {}

        assert_unwind_safe::<CsvIndex>();
        assert_unwind_safe::<BoundSource<'static, 'static>>();
    }

    #[cfg(any(test, feature = "parallel"))]
    #[test]
    fn unsupported_parallel_dialects_preserve_serial_positions() {
        let cases: &[(FormatOptions, &[u8])] = &[
            (FormatOptions::COMMENTED_CSV, b"# ignored\na,b\n# between\nc,d\n"),
            (FormatOptions::CSV.blank_records(BlankRecords::Skip), b"a,b\n\nc,d\n"),
            (FormatOptions::BACKSLASH_CSV, b"a,\"b\\\"c\"\nd,e\n"),
            (FormatOptions::MYSQL, b"a\\tb\tc\n\\N\tvalue\n"),
        ];
        for &(format, record) in cases {
            let source = record.repeat(200);
            let options = IndexOptions::new().format(format);
            let expected = build_positions_serial(&source, options).unwrap();
            assert_eq!(super::parallel_threads(usize::MAX, format, || 4), None);
            let built = CsvIndex::build(&source, options).unwrap();
            assert_eq!(built.positions, expected, "{format:?}");
            assert_eq!(built.source_hash, hash_bytes(&source));
        }
    }

    struct ScratchPath {
        path: PathBuf,
        _directory: tempfile::TempDir,
    }

    impl AsRef<Path> for ScratchPath {
        fn as_ref(&self) -> &Path {
            &self.path
        }
    }

    impl Deref for ScratchPath {
        type Target = Path;

        fn deref(&self) -> &Self::Target {
            &self.path
        }
    }

    /// A unique scratch path whose parent directory is removed on drop.
    fn scratch_path(name: &str) -> ScratchPath {
        let directory = tempfile::Builder::new()
            .prefix("coseva-csv-index")
            .tempdir()
            .expect("temporary directory");
        ScratchPath {
            path: directory.path().join(name),
            _directory: directory,
        }
    }

    /// A `CsvIndex` claiming a record in a source with no bytes at all. Only
    /// hand construction, available to this in-crate test module, can produce
    /// such a value.
    fn invalid_empty_source_index() -> CsvIndex {
        CsvIndex {
            source_len: 0,
            source_hash: hash_bytes(b""),
            format: FormatOptions::CSV,
            limits: Limits::DEFAULT,
            positions: iter::once((0, 1)).collect(),
        }
    }

    /// A `CsvIndex` with an impossible format where the delimiter and quote
    /// bytes match.
    ///
    /// The dialect rules reject that format during `build`. Only hand
    /// construction in this test module can create it, so tests can exercise
    /// the reconstruction paths in `parser_at` and `parser_at_reader`.
    fn invalid_format_index() -> CsvIndex {
        CsvIndex {
            source_len: 1,
            source_hash: hash_bytes(b"x"),
            format: FormatOptions::CSV.delimiter(b'"'),
            limits: Limits::DEFAULT,
            positions: iter::once((0, 1)).collect(),
        }
    }

    fn encode_test_index(source_len: u64, entries: &[(u64, u64)]) -> Vec<u8> {
        let header = super::encode_header(
            source_len,
            [7; super::HASH_BYTES],
            FormatOptions::CSV,
            Limits::DEFAULT,
            entries.len() as u64,
        );
        let positions = entries.iter().copied().collect::<super::Positions>();
        let mut bytes = Vec::new();
        super::save_index_to(&mut bytes, &header, &positions).expect("encode index");
        bytes
    }

    #[test]
    #[cfg(all(any(test, feature = "parallel"), any(test, feature = "benchmarking")))]
    fn benchmark_index_phases_match_the_finished_serial_index() {
        use core::fmt::Write as _;

        use crate::benchmark::{index_build, index_hash, index_stitch, index_stitch_input, parallel_boundaries};

        let mut source = String::new();
        let rows = if cfg!(miri) { 256 } else { 4096 };
        for row in 0..rows {
            writeln!(source, "{row},\"first\nsecond\"").expect("write fixture");
        }
        for source in [b"".as_slice(), b"header\n\"a\nb\"\nlast\n", source.as_bytes()] {
            let expected = CsvIndex::build(source, IndexOptions::default()).expect("serial index");
            assert_eq!(index_hash(source), hash_bytes(source));
            for chunks in [1, 3, 17] {
                let input = index_stitch_input(source, chunks).expect("worker output");
                assert_eq!(index_stitch(&input), expected.positions.entry_bytes());
                assert!(!format!("{input:?}").is_empty());
                let (actual_chunks, records) = parallel_boundaries(source, chunks);
                assert_eq!(records, expected.len() as u64);
                assert!(actual_chunks <= chunks);
            }
            for threads in [0, 1, 2] {
                assert_eq!(index_build(source, threads).expect("parallel index"), expected.len());
            }
        }

        let source = b"bad\"value\n";
        let expected = CsvIndex::build(source, IndexOptions::default()).expect_err("malformed CSV");
        assert_eq!(index_stitch_input(source, 3).expect_err("malformed worker input"), expected);
    }

    #[test]
    fn streamed_position_collection_advances_its_line_origin() {
        let source = super::HashingReader::new(&b"a\nb\nc\n"[..]);
        let mut reader = crate::stream::adapters::IoReader::with_options(
            source,
            FormatOptions::CSV,
            crate::config::ParseOptions::new().headers(crate::config::Headers::None),
        )
        .expect("parser");
        let mut positions = Vec::new();
        super::visit_io_positions(&mut reader, |offset, line| {
            positions.push((offset, line));
            Ok(())
        })
        .expect("positions");
        assert_eq!(positions, [(0, 1), (2, 2), (4, 3)]);
        assert_eq!(
            reader.line_for_offset(0),
            3,
            "the final record must become the parser's line-counting origin"
        );
    }

    /// `save` buffers writes, so write calls grow with byte size instead of
    /// record count.
    ///
    /// The layout stores blocks of one base position and narrow deltas,
    /// followed by the block directory.
    #[test]
    fn save_writes_blocks_and_their_directory_through_one_buffer() {
        struct CountingWriter {
            bytes: Vec<u8>,
            writes: usize,
        }

        impl io::Write for CountingWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.writes += 1;
                self.bytes.extend_from_slice(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let records: u64 = 10_000;
        let source = b"x\n".repeat(10_000);
        let index = CsvIndex::build(&source, IndexOptions::default()).expect("index");
        let mut writer = CountingWriter {
            bytes: Vec::new(),
            writes: 0,
        };
        index.save_to(&mut writer).expect("write");

        let header = index.encode_header(records);
        let mut entries = Vec::new();
        let mut directory = Vec::new();
        for first in (0..records).step_by(64) {
            directory.extend_from_slice(&(entries.len() as u64).to_le_bytes());
            entries.extend_from_slice(&(2 * first).to_le_bytes());
            entries.extend_from_slice(&(first + 1).to_le_bytes());
            // One-byte offset deltas; every line is its ordinal's, so none is stored.
            entries.push(0x00);
            for ordinal in 1..64.min(records - first) {
                entries.push(u8::try_from(2 * ordinal).expect("a delta within a block"));
            }
        }
        entries.extend_from_slice(&directory);
        let mut expected = header.to_vec();
        expected.extend_from_slice(&entries);
        expected.extend_from_slice(&hash_bytes(&[hash_bytes(&header), hash_bytes(&entries)].concat()));
        expected.extend_from_slice(&hash_bytes(&header));
        assert_eq!(writer.bytes, expected);
        // 13,893 bytes leave an 8 KiB buffer in two writes; unbuffered,
        // they took three per block and three more.
        assert_eq!(expected.len(), 13_893);
        assert_eq!(writer.writes, 2);
    }

    #[test]
    fn eager_table_planning_and_estimation_are_exact() {
        assert_eq!(super::eager_reserve(0), 0);
        assert_eq!(super::eager_reserve(super::MAX_EAGER_ENTRY_RESERVE), super::MAX_EAGER_ENTRY_RESERVE);
        assert_eq!(
            super::eager_reserve(super::MAX_EAGER_ENTRY_RESERVE + 1),
            super::MAX_EAGER_ENTRY_RESERVE
        );

        let small = vec![b'a'; super::BUILD_ESTIMATE_THRESHOLD - 1];
        assert_eq!(super::build_entry_estimate(&small, FormatOptions::CSV), 0);

        let dense = vec![b'\n'; super::BUILD_ESTIMATE_THRESHOLD];
        assert_eq!(super::build_entry_estimate(&dense, FormatOptions::CSV), 0);

        let no_ending = vec![b'a'; super::BUILD_ESTIMATE_THRESHOLD];
        assert_eq!(super::build_entry_estimate(&no_ending, FormatOptions::CSV), 1);

        let mut ending = no_ending.clone();
        *ending.last_mut().expect("nonempty") = b'\n';
        assert_eq!(super::build_entry_estimate(&ending, FormatOptions::CSV), 1);

        let mut starts_only = no_ending;
        starts_only[0] = b'\n';
        assert_eq!(super::build_entry_estimate(&starts_only, FormatOptions::CSV), 2);

        let mut boundary_density = vec![b'a'; super::BUILD_ESTIMATE_THRESHOLD];
        for at in (7..boundary_density.len()).step_by(super::MIN_ESTIMATED_RECORD_BYTES) {
            boundary_density[at] = b'\n';
        }
        assert_eq!(
            super::build_entry_estimate(&boundary_density, FormatOptions::CSV),
            boundary_density.len() / super::MIN_ESTIMATED_RECORD_BYTES
        );

        let mut past_header_cap = vec![b'a'; (super::MAX_EAGER_ENTRY_RESERVE + 1) * super::MIN_ESTIMATED_RECORD_BYTES];
        for at in (7..past_header_cap.len()).step_by(super::MIN_ESTIMATED_RECORD_BYTES) {
            past_header_cap[at] = b'\n';
        }
        assert_eq!(
            super::build_entry_estimate(&past_header_cap, FormatOptions::CSV),
            super::MAX_EAGER_ENTRY_RESERVE + 1
        );
    }

    #[test]
    fn eager_decoder_preserves_entries_and_rejects_exact_malformed_shapes() {
        let valid = encode_test_index(4, &[(0, 1), (1, 2), (3, 3)]);
        let loaded = CsvIndex::load_from(io::Cursor::new(valid)).expect("valid test index");
        assert_eq!(loaded.positions.iter().collect::<Vec<_>>(), [(0, 1), (1, 2), (3, 3)]);
        assert!(loaded.positions.is_tight());

        let duplicate = encode_test_index(4, &[(0, 1), (0, 2)]);
        let error = CsvIndex::load_from(io::Cursor::new(duplicate)).expect_err("duplicate offsets are invalid");
        assert!(error.to_string().contains("record offsets are not strictly increasing"), "{error}");

        let decreasing = encode_test_index(4, &[(0, 2), (2, 1)]);
        let error = CsvIndex::load_from(io::Cursor::new(decreasing)).expect_err("decreasing lines are invalid");
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert!(error.to_string().contains("record position overflows"), "{error}");

        let mut wrong_len = encode_test_index(4, &[(0, 1)]);
        wrong_len.push(0xAA);
        let error = CsvIndex::load_from(io::Cursor::new(wrong_len)).expect_err("trailing bytes are invalid");
        assert!(error.to_string().contains("location table length does not match"), "{error}");
    }

    /// 130 records of `x\n` are stored as three blocks of 80, 80 and 18
    /// bytes, then a directory of 0, 80 and 160. Each corruption below keeps
    /// both checksums valid, so only the structure can reject it.
    #[test]
    fn loading_rejects_blocks_that_disagree_with_their_directory_or_length() {
        const WIDTHS: [usize; 3] = [109, 189, 269];
        const DIRECTORY: usize = 271;
        let source = b"x\n".repeat(130);
        let index = CsvIndex::build(&source, IndexOptions::default()).expect("index");
        let mut stored = Vec::new();
        index.save_to(&mut stored).expect("write");
        assert_eq!(stored.len(), DIRECTORY + 3 * 8 + 32);

        let load = |change: &dyn Fn(&mut Vec<u8>)| {
            let mut bytes = stored.clone();
            change(&mut bytes);
            let end = bytes.len() - 32;
            let entries = hash_bytes(
                &[
                    hash_bytes(&bytes[..super::FIXED_HEADER_BYTES]),
                    hash_bytes(&bytes[super::FIXED_HEADER_BYTES..end]),
                ]
                .concat(),
            );
            bytes[end..end + 16].copy_from_slice(&entries);
            CsvIndex::load_from(io::Cursor::new(bytes))
        };
        let rejects = |change: &dyn Fn(&mut Vec<u8>), detail: &str| {
            let error = load(change).expect_err(detail);
            assert_eq!(error.kind(), ErrorKind::InvalidIndex);
            assert!(error.to_string().contains(detail), "{error}");
        };

        assert_eq!(load(&|_| {}).expect("an untouched index loads"), index);
        rejects(&|bytes| bytes[DIRECTORY + 8] = 81, INDEX_DIRECTORY_MISMATCH);
        rejects(&|bytes| bytes[WIDTHS[1]] = 0x04, INDEX_BLOCK_WIDTHS_INVALID);
        // Two-byte deltas would carry the last block one byte into the
        // directory.
        rejects(&|bytes| bytes[WIDTHS[2]] = 0x01, LOCATION_TABLE_LENGTH_MISMATCH);
        // A stored line delta of zero puts the last record on its
        // predecessor's line, as a bare carriage return would.
        let shared = load(&|bytes| {
            bytes[WIDTHS[2]] = 0x10;
            bytes.insert(WIDTHS[2] + 2, 0);
        })
        .expect("stored line deltas load");
        assert_eq!(shared.record_line(129), Some(129));
        assert_eq!(shared.record_offset(129), Some(258));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
    )]
    fn path_building_rejects_invalid_parser_configuration_before_writing_an_index() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.csv");
        let index = directory.path().join("index.bin");
        fs::write(&source, b"a\n").unwrap();
        let options = IndexOptions {
            format: FormatOptions::CSV.delimiter(b'"'),
            ..IndexOptions::default()
        };
        assert_eq!(
            CsvIndex::build_path(&source, &index, options)
                .expect_err("invalid delimiter")
                .kind(),
            ErrorKind::Configuration,
        );
        assert!(!index.exists());
        let built = CsvIndex::build_path(&source, &index, IndexOptions::default()).unwrap();
        assert_eq!(built.len(), 1);
        let saved = fs::read(&index).unwrap();
        fs::write(&source, b"\"unfinished").unwrap();
        CsvIndex::build_path(&source, &index, IndexOptions::default()).expect_err("malformed source");
        assert_eq!(fs::read(&index).unwrap(), saved);
        fs::write(&source, b"a\n").unwrap();
        let directory_path = directory.path().to_path_buf();
        CsvIndex::build_path(&source, &directory_path, IndexOptions::default()).expect_err("a directory cannot store the index");
        let absent = source.with_extension("absent");
        CsvIndex::build_path(&absent, &index, IndexOptions::default()).expect_err("the source does not exist");
    }

    #[test]
    fn validated_parser_construction_still_reports_a_rejected_seek() {
        let mut index = CsvIndex::build(b"first\nsecond\n", IndexOptions::default()).unwrap();
        let valid = index.parser_at_validated(b"first\nsecond\n", 1).unwrap();
        assert_eq!(valid.location().byte, 6);
        let error = index
            .parser_at_validated(b"x", 1)
            .expect_err("the supplied slice no longer reaches the indexed position");
        assert_eq!(error.kind(), ErrorKind::Configuration);
        assert_eq!(error.to_string(), "CSV seek positions must lie within the input");
        index.format = FormatOptions::CSV.delimiter(b'"');
        assert_eq!(
            index.parser_at_validated(b"first\nsecond\n", 0).unwrap_err().kind(),
            ErrorKind::Configuration
        );
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
    )]
    fn build_path_reclaims_final_position_table_slack() {
        let source_path = scratch_path("capacity-source");
        let index_path = scratch_path("capacity-index");
        let mut source = String::new();
        for record in 0..65 {
            use std::fmt::Write as _;
            writeln!(source, "{record},value").expect("write source");
        }
        fs::write(&source_path, source).expect("write source file");
        let index = CsvIndex::build_path(&source_path, &index_path, crate::index::IndexOptions::default()).expect("streamed index");
        assert!(index.positions.is_tight());
        fs::remove_file(source_path).expect("remove source");
        fs::remove_file(index_path).expect("remove index");
    }

    #[cfg(any(test, feature = "parallel"))]
    #[test]
    fn parallel_failure_barrier_starts_clear_and_blocks_at_or_after_offset() {
        assert!(super::chunk_is_blocked(7, 7));
        assert!(super::chunk_is_blocked(8, 7));
        assert!(!super::chunk_is_blocked(6, 7));
        assert_eq!(
            super::failure_barrier().load(Ordering::Relaxed),
            super::NO_FAILURE,
            "no failure is published initially"
        );
    }

    #[cfg(any(test, feature = "parallel"))]
    #[test]
    fn parallel_index_format_eligibility_rejects_every_unsupported_setting() {
        assert!(super::parallel_index_supported(FormatOptions::CSV));
        assert!(!super::parallel_index_supported(FormatOptions::CSV.comment(Some(b'#'))));
        assert!(!super::parallel_index_supported(
            FormatOptions::CSV.escape(Escape::Backslash(b'\\'))
        ));
        assert!(!super::parallel_index_supported(
            FormatOptions::CSV.syntax(Syntax::Compatible(Recovery::NONE))
        ));
        assert!(!super::parallel_index_supported(
            FormatOptions::CSV.syntax(Syntax::Compatible(
                Recovery::NONE
                    .union(crate::config::Recovery::QUOTING)
                    .union(crate::config::Recovery::UNQUOTED_QUOTES)
            ))
        ));
        assert!(!super::parallel_index_supported(
            FormatOptions::CSV.blank_records(BlankRecords::Skip)
        ));
        #[cfg(any(test, feature = "multibyte"))]
        assert!(!super::parallel_index_supported(FormatOptions::CSV.delimiter_sequence(b"||")));
    }

    #[cfg(any(test, feature = "parallel"))]
    #[test]
    fn parallel_thread_dispatch_enforces_threshold_format_and_cpu_count() {
        super::TEST_PARALLEL_INDEX_THRESHOLD.with(|threshold| threshold.set(None));
        assert_eq!(super::parallel_index_threshold(), super::PARALLEL_INDEX_THRESHOLD_BYTES);
        super::TEST_PARALLEL_INDEX_THRESHOLD.with(|threshold| threshold.set(Some(17)));
        assert_eq!(
            super::parallel_threads(16, FormatOptions::CSV, || panic!("small inputs do not query CPUs")),
            None
        );
        assert_eq!(super::parallel_threads(17, FormatOptions::CSV, || 2), Some(2));
        assert_eq!(super::parallel_threads(18, FormatOptions::CSV, || 2), Some(2));
        assert_eq!(super::parallel_threads(17, FormatOptions::CSV, || 1), None);
        assert_eq!(
            super::parallel_threads(18, FormatOptions::CSV.comment(Some(b'#')), || panic!(
                "unsupported formats do not query CPUs"
            )),
            None
        );
        super::TEST_PARALLEL_INDEX_THRESHOLD.with(|threshold| threshold.set(None));
    }

    #[cfg(any(test, feature = "parallel"))]
    #[test]
    fn parallel_failure_selection_keeps_the_first_error_at_the_earliest_byte() {
        fn error_at(byte: usize, kind: ErrorKind) -> Error {
            Error::new(
                kind,
                Location {
                    byte,
                    line: 1,
                    record: 0,
                    field: 0,
                },
            )
        }

        let mut earliest = None;
        super::keep_earliest_failure(&mut earliest, error_at(5, ErrorKind::InvalidIndex));
        super::keep_earliest_failure(&mut earliest, error_at(6, ErrorKind::SourceMismatch));
        assert_eq!(earliest.as_ref().expect("first error retained").1.kind(), ErrorKind::InvalidIndex);

        super::keep_earliest_failure(&mut earliest, error_at(5, ErrorKind::TooManyFields { limit: 2 }));
        assert_eq!(
            earliest.as_ref().expect("equal-position error retained").1.kind(),
            ErrorKind::InvalidIndex
        );

        super::keep_earliest_failure(&mut earliest, error_at(4, ErrorKind::FieldTooLarge { limit: 3 }));
        assert_eq!(
            earliest.as_ref().expect("earlier error replaces").1.kind(),
            ErrorKind::FieldTooLarge { limit: 3 }
        );

        // Exercise the production driver reduction directly with two worker
        // results arriving in reverse byte order.
        let mut later_worker = super::WorkerPositions::new(super::WorkerShare::default());
        later_worker.failure = Some((12, error_at(12, ErrorKind::SourceMismatch)));
        let mut earlier_worker = super::WorkerPositions::new(super::WorkerShare::default());
        earlier_worker.failure = Some((4, error_at(4, ErrorKind::FieldTooLarge { limit: 3 })));
        let mut workers = [later_worker, earlier_worker];
        let reduced = super::earliest_worker_failure(&mut workers).expect("driver reduction must select an error");
        assert_eq!(reduced.kind(), ErrorKind::FieldTooLarge { limit: 3 });
        assert_eq!(reduced.location().byte, 4);
    }

    #[cfg(any(test, feature = "parallel"))]
    #[test]
    fn parallel_builder_clamps_chunks_to_the_source_and_leaves_no_slack() {
        let source = b"a,b\nc,d\n";
        let (positions, hash) = build_positions_parallel(source, IndexOptions::default(), 8).expect("eight requested threads build");
        assert_eq!(positions.iter().collect::<Vec<_>>(), [(0, 1), (4, 2)]);
        assert_eq!(hash, hash_bytes(source));
        let chunks = super::LAST_PARALLEL_CHUNKS.get();
        assert!(chunks < 8, "the tiny source must expose chunk-count clamping");
        assert_eq!(super::LAST_PARALLEL_REQUESTED_THREADS.get(), 8);
        assert_eq!(super::LAST_PARALLEL_WORKERS.get(), chunks);
        assert_eq!(super::LAST_PARALLEL_SPAWNED.get(), chunks);

        let mut chunked = Vec::with_capacity(271 * 4_096);
        for _ in 0..271 {
            chunked.resize(chunked.len() + 4_095, b'a');
            chunked.push(b'\n');
        }
        let (positions, _) = build_positions_parallel(&chunked, IndexOptions::default(), 1).expect("chunked probe builds");
        assert_eq!(super::LAST_PARALLEL_CHUNKS.get(), 16);
        assert_eq!(positions.len(), 271);
        assert!(positions.is_tight());
        assert!(
            positions
                .iter()
                .zip(0..)
                .all(|(position, record)| position == (record * 4_096, record + 1))
        );
    }

    #[test]
    fn load_rejects_offsets_for_an_empty_source() {
        let mut stored = Vec::new();
        invalid_empty_source_index().save_to(&mut stored).expect("test index should save");
        let error = CsvIndex::load_from(io::Cursor::new(stored)).expect_err("a malformed index must be rejected");
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    }

    #[test]
    fn reader_at_defensively_checks_offsets_before_slicing() {
        assert_eq!(
            invalid_empty_source_index()
                .parser_at(b"", 0)
                .expect_err("a malformed index must be rejected")
                .kind(),
            ErrorKind::InvalidIndex,
        );
    }

    #[test]
    fn parser_at_propagates_an_invalid_reconstructed_dialect() {
        // `parser_at` only validates length and hash before rebuilding a
        // parser from the stored format; a dialect that could never survive
        // `build` must still surface as a configuration error rather than
        // panic or silently succeed.
        let index = invalid_format_index();
        let error = index.parser_at(b"x", 0).expect_err("an invalid dialect must be rejected");
        assert_eq!(error.kind(), ErrorKind::Configuration);
    }

    /// An index is built once and kept, so any slack from the final doubling
    /// stays for its lifetime. A record count just past a power of two is the
    /// worst case, where `Vec` doubles to roughly twice the needed size.
    #[test]
    fn building_an_index_leaves_no_spare_capacity() {
        const RECORDS: usize = 65;

        let mut source = String::new();
        for record in 0..RECORDS {
            use std::fmt::Write as _;
            writeln!(source, "field{record},other{record}").expect("writing to a String");
        }

        let index =
            CsvIndex::build(source.as_bytes(), crate::index::IndexOptions::default()).expect("the generated document is well formed");

        assert_eq!(index.len(), RECORDS);
        assert!(
            index.positions.is_tight(),
            "positions kept spare capacity for the life of the index"
        );
    }

    /// Start offset and physical line of every record, or the first error, as
    /// reported by a full parse.
    fn parsed_positions(source: &[u8], options: IndexOptions) -> Result<(Vec<u64>, Vec<u64>), crate::Error> {
        let mut parser = crate::stream::adapters::SliceReader::with_options(
            source,
            options.format,
            crate::config::ParseOptions::new()
                .headers(crate::config::Headers::None)
                .limits(options.limits),
        )?;
        let (mut offsets, mut lines) = (Vec::new(), Vec::new());
        while let Some(mut line) = parser.next_line()? {
            let start = line.record()?.byte_range().start;
            offsets.push(start as u64);
            lines.push(1 + super::widen(super::count1(b'\n', &source[..start])));
        }
        Ok((offsets, lines))
    }

    #[test]
    fn index_positions_match_a_full_parse_of_every_record() {
        let mut mixed = b"a,b\n\"q\nq\",x\nc,d\r\ne\rf,g\n\nh,i\n".to_vec();
        mixed.extend_from_slice(&[b'z'; 5000]);
        mixed.extend_from_slice(b"\nj,k\n\"l\",m\nn,o\np,q\n\"r\n\nr\"\ns,t");
        let mut with_bom = b"\xEF\xBB\xBF".to_vec();
        with_bom.extend_from_slice(&mixed);
        let mut long_tail = b"a,b\n".to_vec();
        long_tail.extend_from_slice(&[b'y'; 5000]);
        let sources: [&[u8]; 11] = [
            &mixed,
            &with_bom,
            &long_tail,
            b"a,b\nc,d\n\"x\"y,b\ne,f\n",
            b"a,b\nc,\"d\n",
            b"a,b\n\"x\ny\",z\nw\"v,u\nt,s\n",
            b"\n\n\na\n",
            b"#c\na,b\n#d\nc,d\n",
            b"a,b\r\nc,d\ne,f\r\n",
            b"a\\\nb,c\nd,e\n",
            b"a,b\nabcdefghijk,l\nc,d\n",
        ];
        let formats = [
            FormatOptions::CSV,
            FormatOptions::TSV,
            FormatOptions::COMMENTED_CSV,
            FormatOptions::BACKSLASH_CSV,
            FormatOptions::CSV.record_ending(RecordEnding::CrLf),
        ];
        let limits = [
            Limits::DEFAULT,
            Limits {
                max_record_bytes: 8,
                ..Limits::DEFAULT
            },
        ];
        for source in sources {
            for format in formats {
                for limits in limits {
                    let options = IndexOptions { format, limits };
                    let expected = parsed_positions(source, options);
                    let actual =
                        super::build_positions_serial(source, options).map(|positions| positions.iter().unzip::<_, _, Vec<_>, Vec<_>>());
                    let failure = |error: &crate::Error| (error.kind(), error.location());
                    assert_eq!(
                        actual.as_ref().map_err(failure),
                        expected.as_ref().map_err(failure),
                        "{format:?} {limits:?} {:?}",
                        source.escape_ascii().to_string()
                    );
                }
            }
        }
    }

    #[cfg(any(test, feature = "parallel"))]
    #[test]
    fn parallel_build_positions_match_serial_build() {
        let cases: &[(&[u8], IndexOptions)] = &[
            (b"", IndexOptions::default()),
            (b"a,b\nc,d\n", IndexOptions::default()),
            (b"a,b\n\"x\nnext\",\"y\nz\"\nlast,row", IndexOptions::default()),
            (
                b"a,b\r\n\"x\r\nnext\",\"y\nz\"\r\nlast,row\r\n",
                IndexOptions {
                    format: FormatOptions::RFC4180,
                    limits: Limits::DEFAULT,
                },
            ),
            (b"a,b\nc,d", IndexOptions::default()),
            (
                b"a,b|x\ny,\"p|q\"|\"r\nr|\",s\n|t,\"u\"\"v\"",
                IndexOptions {
                    format: FormatOptions::CSV.record_ending(RecordEnding::Byte(b'|')),
                    limits: Limits::DEFAULT,
                },
            ),
            (
                b"a,b\nx\"y,'p\nq'\n'r''\ns',t\"\nu,''\n",
                IndexOptions {
                    format: FormatOptions::CSV.quote(b'\''),
                    limits: Limits::DEFAULT,
                },
            ),
            (
                b"a,'b|c'|x\ny\"z,'p''q|\n'|r,s|'t|'",
                IndexOptions {
                    format: FormatOptions::CSV.quote(b'\'').record_ending(RecordEnding::Byte(b'|')),
                    limits: Limits::DEFAULT,
                },
            ),
        ];

        for &(source, options) in cases {
            let serial = CsvIndex::build(source, options).expect("serial index builds");
            let (positions, hash) = build_positions_parallel(source, options, 4).expect("parallel positions build");
            assert_eq!(hash, serial.source_hash, "digest for {source:?}");
            assert_eq!(positions, serial.positions, "positions for {source:?}");
        }
    }

    /// If thread creation fails during a parallel build, the build returns an
    /// I/O error instead of panicking.
    ///
    /// This holds whether refusal hits the boundary scan, the first worker, or
    /// a later worker.
    #[cfg(any(test, feature = "parallel"))]
    #[test]
    fn a_parallel_build_reports_a_refused_thread() {
        let source = "7,x\n".repeat(if cfg!(miri) { 256 } else { 4_000 });
        let options = IndexOptions::default();

        for allowed in [0, 1, 3] {
            SPAWNS_BEFORE_REFUSAL.set(Some(allowed));
            let error = build_positions_parallel(source.as_bytes(), options, 4).expect_err("the refusal is reported");
            assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::WouldBlock), "after {allowed} spawns");
        }
        SPAWNS_BEFORE_REFUSAL.set(None);
    }

    /// Record numbers from the boundary scan only pick where blocks begin in
    /// each chunk. When those numbers are wrong, the blocks misalign with the
    /// finished index and must be decoded and stored again.
    #[cfg(any(test, feature = "parallel"))]
    #[test]
    fn a_parallel_build_decodes_blocks_its_boundary_scan_misnumbered() {
        let mut source = Vec::new();
        // Every chunk needs a complete block after its unaligned prefix.
        let records = if cfg!(miri) { 6_144 } else { 16_384 };
        let threads = if cfg!(miri) { 2 } else { 3 };
        for record in 0..records {
            if record % 2 == 0 {
                source.extend_from_slice(b"plain,a\n");
            } else {
                source.extend_from_slice(b"\"q\nq\",b\n");
            }
        }
        source.extend_from_slice(b"tail");
        let options = IndexOptions::default();
        let expected = build_positions_serial(&source, options).expect("serial positions build");

        for skew in [0, 1, 63, 64] {
            TEST_BOUNDARY_RECORD_SKEW.with(|cell| cell.set(skew));
            let built = build_positions_parallel(&source, options, threads);
            TEST_BOUNDARY_RECORD_SKEW.with(|cell| cell.set(0));
            let (positions, _) = built.expect("parallel positions build");
            let decoded = super::LAST_PARALLEL_DECODED.get();
            let chunks = super::LAST_PARALLEL_CHUNKS.get();

            assert_eq!(positions, expected, "positions with skew {skew}");
            assert!(positions.is_tight(), "skew {skew}");
            assert!(chunks > 1, "the document must split");
            let expected_decoded = if skew % 64 == 0 { 0 } else { chunks - 1 };
            assert_eq!(decoded, expected_decoded, "decoded with skew {skew}");
        }
    }

    /// The last record in a chunk must end exactly at the chunk boundary.
    /// Otherwise, a boundary that is not a record start lets the prior record
    /// spill into the next chunk. Records before the first block boundary stay
    /// separate from the chunk blocks.
    #[cfg(any(test, feature = "parallel"))]
    #[test]
    fn a_chunk_rejects_a_record_that_runs_past_its_end() {
        let source = b"\"a\nb\",c\nd\n";
        let options = IndexOptions::default();
        let mut parser = super::index_parser(source, options).expect("parser");
        let start = super::Boundary::from(parser.location());
        let mut worker = super::WorkerPositions::new(super::WorkerShare {
            records: 0,
            entry_bytes: 0,
            chunks: 0,
        });
        let mut locate = |parser: &mut crate::stream::adapters::SliceReader<'_>, end| {
            worker.truncate(0, 0);
            let ended = super::locate_chunk(parser, start, end, 1, &mut worker).expect("the records are well formed");
            let mut tail = Vec::new();
            worker.blocks.drain_partial(&mut tail);
            (ended, worker.edges.clone(), tail)
        };

        assert_eq!(locate(&mut parser, 3), (false, vec![(0, 1)], vec![]));
        assert_eq!(locate(&mut parser, 8), (true, vec![(0, 1)], vec![]));
        assert_eq!(locate(&mut parser, 10), (true, vec![(0, 1)], vec![(8, 3)]));
        assert_eq!(locate(&mut parser, 9), (false, vec![(0, 1)], vec![(8, 3)]));
    }

    #[cfg(any(test, feature = "parallel"))]
    #[test]
    fn index_workers_reject_invalid_configuration_and_retry_overlapping_chunks() {
        let source = b"\"a\nb\",c\nd\n";
        let start = super::Boundary {
            byte: 0,
            line: 1,
            record: 0,
        };
        let cut = super::Boundary {
            byte: 3,
            line: 2,
            record: 1,
        };
        let splits = super::Splits::from_boundaries(source, &[start, cut]);
        for invalid_configuration in [false, true] {
            let mut options = IndexOptions::default();
            if invalid_configuration {
                options.format = options.format.delimiter(b'"');
            }
            let expected = if invalid_configuration {
                super::index_parser(source, options).expect_err("invalid delimiter")
            } else {
                build_positions_serial(&source[..cut.byte], options).expect_err("the published boundary splits a quoted record")
            };
            let next = super::AtomicUsize::new(0);
            let barrier = super::failure_barrier();
            let worker = super::index_chunks(source, options, &splits, &next, &barrier, 1);
            let (_, error) = worker.failure.expect("worker reports the failure");
            assert_eq!(error.kind(), expected.kind());
            assert_eq!(error.location(), expected.location());
            assert_eq!(barrier.load(Ordering::Relaxed), expected.location().byte);
            assert_eq!(worker.edges, []);
            assert!(worker.pieces.is_empty());
        }
    }

    #[cfg(any(test, feature = "parallel"))]
    #[test]
    fn locating_a_chunk_finishes_after_skipping_trailing_blank_records() {
        let source = b"a\n\n";
        let mut options = IndexOptions::default();
        options.format = options.format.blank_records(crate::config::BlankRecords::Skip);
        let mut parser = super::index_parser(source, options).expect("skip blank records");
        let mut worker = super::WorkerPositions::new(super::WorkerShare::default());
        assert!(
            super::locate_chunk(
                &mut parser,
                super::Boundary {
                    byte: 0,
                    line: 1,
                    record: 0
                },
                source.len(),
                1,
                &mut worker,
            )
            .expect("the chunk ends after the skipped blank")
        );
        assert_eq!(worker.edges, [(0, 1)]);
        assert_eq!(parser.byte_offset(), source.len());
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn build_positions_propagates_non_io_parallel_error() {
        let mut source = vec![b'a'; super::PARALLEL_INDEX_THRESHOLD_BYTES + 64];
        for chunk in source.chunks_mut(16) {
            if let Some(last) = chunk.last_mut() {
                *last = b'\n';
            }
        }
        // Inject an unclosed quote near the start so parallel indexing fails with a parse error.
        source[0] = b'"';
        let err = super::build_positions(&source, IndexOptions::default()).unwrap_err();
        assert!(matches!(err.kind(), ErrorKind::FieldTooLarge { .. }), "unexpected error: {err}");
    }

    #[cfg(any(test, feature = "parallel"))]
    #[test]
    fn parallel_build_positions_match_serial_across_many_chunks() {
        // Small inputs split into only two or three chunks, so they never place
        // a boundary in the interior of a long quoted run. This document is
        // large enough that the split lands repeatedly inside multi-line quoted
        // fields, which is where a boundary scan is most likely to desynchronize.
        let mut source = Vec::new();
        let records = if cfg!(miri) { 256 } else { 4096 };
        for record in 0..records {
            match record % 4 {
                0 => source.extend_from_slice(b"plain,field,value\n"),
                1 => source.extend_from_slice(b"\"quoted\nspanning\nlines\",b,c\n"),
                2 => source.extend_from_slice(b"\"has \"\"escaped\"\" quotes\",b,c\r\n"),
                _ => source.extend_from_slice(b"x,\"y\r\nz\",\"w,v\"\n"),
            }
        }
        // Exercise the unterminated-final-record path at scale too.
        source.extend_from_slice(b"tail,without,terminator");

        let options = IndexOptions::default();
        let serial = CsvIndex::build(&source, options).expect("serial index builds");
        for threads in [2, 3, 8] {
            let (positions, _) = build_positions_parallel(&source, options, threads).expect("parallel positions build");
            assert_eq!(positions, serial.positions, "positions with {threads} threads");
        }
    }

    /// Drives the public `CsvIndex::build` through parallel dispatch.
    ///
    /// Other parallel tests call `build_positions_parallel` directly, so they
    /// skip the size threshold, format predicate, and core-count guard. A
    /// silent fallback to serial builds still leaves those tests green. This
    /// test overrides both the threshold and reported CPU count instead of
    /// building an 8 MiB fixture or depending on host cores, and inspects
    /// `CHUNKS_PARSED` to prove which builder ran.
    #[cfg(feature = "parallel")]
    #[test]
    fn csv_index_build_reaches_the_parallel_builder_through_the_public_api() {
        let mut source = Vec::new();
        let records = if cfg!(miri) { 256_u32 } else { 8_192 };
        for record in 0..records {
            source.extend_from_slice(format!("{record},{record},{record}\n").as_bytes());
        }
        let options = IndexOptions::default();
        let expected = build_positions_serial(&source, options).expect("serial positions build");

        // Exercise the hardware query path with no CPU-count override installed.
        TEST_PARALLEL_INDEX_CPUS.with(|cpus| cpus.set(None));
        assert!(super::parallel_available_cpus() >= 1);

        // One byte below the threshold must stay serial even with multiple CPUs.
        TEST_PARALLEL_INDEX_THRESHOLD.with(|threshold| threshold.set(Some(source.len())));
        TEST_PARALLEL_INDEX_CPUS.with(|cpus| cpus.set(Some(2)));
        CHUNKS_PARSED.set(0);
        let below = CsvIndex::build(&source[..source.len() - 1], options).expect("shorter index builds");
        let below_parsed = CHUNKS_PARSED.get();

        // Exactly at the threshold with one reported CPU must stay serial.
        TEST_PARALLEL_INDEX_CPUS.with(|cpus| cpus.set(Some(1)));
        CHUNKS_PARSED.set(0);
        let single_cpu = CsvIndex::build(&source, options).expect("single-CPU index builds");
        let single_cpu_parsed = CHUNKS_PARSED.get();

        // Exactly at the threshold with multiple reported CPUs must engage the
        // parallel builder.
        let requested = 2;
        TEST_PARALLEL_INDEX_CPUS.with(|cpus| cpus.set(Some(requested)));
        CHUNKS_PARSED.set(0);
        let index = CsvIndex::build(&source, options).expect("index builds");
        let parsed = CHUNKS_PARSED.get();
        let chunks = super::LAST_PARALLEL_CHUNKS.get();
        let workers = requested.min(chunks).max(1);

        // A dialect the parallel splitter cannot handle must stay serial even
        // above the threshold, which is what the support predicate is for.
        let commented = IndexOptions {
            format: FormatOptions::COMMENTED_CSV,
            limits: Limits::DEFAULT,
        };
        CHUNKS_PARSED.set(0);
        let commented_index = CsvIndex::build(&source, commented).expect("index builds");
        let commented_parsed = CHUNKS_PARSED.get();
        TEST_PARALLEL_INDEX_THRESHOLD.with(|threshold| threshold.set(None));
        TEST_PARALLEL_INDEX_CPUS.with(|cpus| cpus.set(None));

        assert_eq!(below_parsed, 0, "a document one byte below the threshold must stay serial");
        assert_eq!(single_cpu_parsed, 0, "a single CPU must build serially");
        assert!(
            parsed > 0,
            "a document at the threshold with multiple CPUs must reach the parallel builder, but no chunk was parsed"
        );
        assert_eq!(super::LAST_PARALLEL_REQUESTED_THREADS.get(), requested);
        assert_eq!(super::LAST_PARALLEL_WORKERS.get(), workers);
        assert_eq!(super::LAST_PARALLEL_SPAWNED.get(), workers);
        assert_eq!(super::LAST_PARALLEL_DECODED.get(), 0);
        assert_eq!(
            commented_parsed, 0,
            "a commented dialect must stay serial: the parallel splitter cannot handle it"
        );

        // Reaching the parallel builder is worth nothing if it disagrees.
        assert_eq!(below.positions, expected);
        assert_eq!(single_cpu.positions, expected);
        assert_eq!(index.positions, expected);
        assert!(index.positions.is_tight());
        assert_eq!(commented_index.positions, expected);
    }

    /// Checks serial/parallel error parity on input with malformed records in
    /// multiple distinct chunks.
    ///
    /// A test-only rendezvous after the failure-fence check ensures both
    /// workers enter their respective malformed chunks and supply distinct
    /// errors to the driver reduction path before assertions run.
    #[cfg(any(test, feature = "parallel"))]
    #[test]
    fn parallel_build_matches_serial_error_with_malformed_records_in_multiple_chunks() {
        // Fixed-width 14-byte rows give deterministic chunk placement across
        // 32 chunks for two threads, so `records / 64` lands inside chunk 0
        // and `records * 3 / 64` lands inside chunk 1.
        let records = if cfg!(miri) { 256_u32 } else { 32_000 };
        let malformed_at = [records / 64, records * 3 / 64];
        let mut source = Vec::with_capacity(records as usize * 14);
        let mut malformed_bytes = Vec::with_capacity(2);
        for record in 0..records {
            if malformed_at.contains(&record) {
                malformed_bytes.push(source.len());
                source.extend_from_slice(b"\"x\"y,bbbbbbbb\n");
            } else {
                source.extend_from_slice(format!("{record:06},{record:06}\n").as_bytes());
            }
        }

        let options = IndexOptions::default();
        let probe = Splits::new(
            &source,
            options.format.dialect,
            Boundary {
                byte: 0,
                line: 1,
                record: 0,
            },
            2 * INDEX_CHUNKS_PER_THREAD,
        );
        probe.scan();
        let (chunk0_start, chunk0_end) = probe.chunk(0).expect("chunk 0");
        let (chunk1_start, chunk1_end) = probe.chunk(1).expect("chunk 1");
        assert!(malformed_bytes[0] >= chunk0_start.byte && malformed_bytes[0] < chunk0_end.unwrap_or(source.len()));
        assert!(malformed_bytes[1] >= chunk1_start.byte && malformed_bytes[1] < chunk1_end.unwrap_or(source.len()));

        let expected = build_positions_serial(&source, options).expect_err("the document contains malformed records");
        TEST_INDEX_CHUNK_RENDEZVOUS.with(|cell| *cell.borrow_mut() = Some(Arc::new(Barrier::new(2))));
        let actual = build_positions_parallel(&source, options, 2).expect_err("the document contains malformed records");

        assert_eq!(
            LAST_PARALLEL_WORKER_FAILURES.get(),
            2,
            "both workers must parse their malformed chunk and supply errors"
        );
        assert_eq!(actual.kind(), expected.kind());
        assert_eq!(
            actual.location(),
            expected.location(),
            "parallel indexing with malformed records in multiple chunks must match the serial error"
        );
    }

    #[test]
    fn source_mismatch_distinguishes_length_and_digest_failures() {
        let index = CsvIndex::build(b"a,b\n1,2\n", IndexOptions::default()).unwrap();
        let len_err = index.validate_source(b"a,b\n").unwrap_err();
        assert_eq!(len_err.kind(), ErrorKind::SourceMismatch);
        let len_src = std::error::Error::source(&len_err).unwrap().to_string();
        assert!(len_src.contains("length"), "{len_src}");

        let digest_err = index.validate_source(b"a,b\n9,9\n").unwrap_err();
        assert_eq!(digest_err.kind(), ErrorKind::SourceMismatch);
        let digest_src = std::error::Error::source(&digest_err).unwrap().to_string();
        assert!(digest_src.contains("digest"), "{digest_src}");
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn build_positions_falls_back_to_serial_when_worker_spawn_fails() {
        let mut source = Vec::new();
        for record in 0..512_u32 {
            source.extend_from_slice(format!("{record},{record}\n").as_bytes());
        }
        TEST_PARALLEL_INDEX_THRESHOLD.with(|threshold| threshold.set(Some(64)));
        TEST_PARALLEL_INDEX_CPUS.with(|cpus| cpus.set(Some(2)));
        SPAWNS_BEFORE_REFUSAL.set(Some(0));
        let index = CsvIndex::build(&source, IndexOptions::default()).expect("serial fallback succeeds");
        SPAWNS_BEFORE_REFUSAL.set(None);
        TEST_PARALLEL_INDEX_THRESHOLD.with(|threshold| threshold.set(None));
        TEST_PARALLEL_INDEX_CPUS.with(|cpus| cpus.set(None));
        assert_eq!(index.len(), 512);
    }

    /// Places the malformation deep in the document, outside the first chunk.
    /// The worker that hits it does not start at byte zero. A failure in chunk
    /// zero hides chunk-local offset bugs and bugs where the driver keeps the
    /// last error instead of the earliest.
    ///
    /// Every thread count re-splits the document, so the failing record lands
    /// at a different position within its chunk each time.
    #[cfg(any(test, feature = "parallel"))]
    #[test]
    fn a_failed_parallel_build_reports_the_same_error_as_a_serial_one() {
        let mut source = Vec::new();
        let records = if cfg!(miri) { 256_u32 } else { 20_000 };
        for record in 0..records {
            source.extend_from_slice(format!("{record},{record},{record}\n").as_bytes());
        }
        // An unexpected quote after a closing quote: malformed on every
        // dialect the parallel splitter accepts.
        source.extend_from_slice(b"\"x\"y,b,c\n");
        for record in 0..records {
            source.extend_from_slice(format!("{record},{record},{record}\n").as_bytes());
        }

        let options = IndexOptions::default();
        let expected = build_positions_serial(&source, options).expect_err("the document contains a malformed record");

        for threads in [2, 3, 4, 8] {
            let actual = build_positions_parallel(&source, options, threads).expect_err("the document contains a malformed record");
            assert_eq!(actual.kind(), expected.kind(), "error kind with {threads} threads");
            assert_eq!(actual.location(), expected.location(), "error location with {threads} threads");
        }
    }

    // A worker that fails publishes the error byte. Each worker checks that
    // published failure position when it begins a newly claimed chunk and skips
    // chunks starting at or after it; chunks already being processed can
    // finish. Without that fence a malformed record in the first chunk still
    // costs a full scan of the document on every thread. The count of chunks
    // actually parsed is the direct evidence, because wall clock is not
    // deterministic.
    #[cfg(any(test, feature = "parallel"))]
    #[test]
    fn a_failed_index_worker_blocks_remaining_parallel_work() {
        // Enough records that the split produces every one of the
        // `threads * INDEX_CHUNKS_PER_THREAD` chunks it asks for.
        let mut source = Vec::new();
        source.extend_from_slice(b"\"x\"y,b,c\n");
        let records = if cfg!(miri) { 256 } else { 200_000 };
        for record in 0..records {
            source.extend_from_slice(format!("{record},{record},{record}\n").as_bytes());
        }

        let threads = 4;
        let options = IndexOptions::default();

        let start = Boundary::from(super::index_parser(&source, options).unwrap().location());
        let splits = Splits::new(&source, options.format.dialect, start, threads * INDEX_CHUNKS_PER_THREAD);
        splits.scan();
        let next = AtomicUsize::new(0);
        let barrier = super::failure_barrier();

        // Publish the actual failure before other workers run, independent of scheduling.
        let first = super::index_chunks(&source, options, &splits, &next, &barrier, threads);
        let (_, error) = first.failure.unwrap();

        assert_eq!(error.location().byte, 3, "the earliest failure is reported");
        assert_eq!(first.parsed, 1, "the failing worker must not parse later chunks");
        assert_eq!(barrier.load(Ordering::Relaxed), 3);

        let total = threads * INDEX_CHUNKS_PER_THREAD;
        assert_eq!(splits.chunk_count(), total);
        next.store(1, Ordering::Relaxed);
        thread::scope(|scope| {
            let workers = (1..threads)
                .map(|_| scope.spawn(|| super::index_chunks(&source, options, &splits, &next, &barrier, threads)))
                .collect::<Vec<_>>();
            for worker in workers {
                let worker = worker.join().unwrap();
                assert_eq!(worker.parsed, 0, "other workers must observe the published failure");
                assert!(worker.failure.is_none());
            }
        });

        // The same document without the malformed record still indexes in
        // full, so the fence costs nothing on a valid document.
        CHUNKS_PARSED.set(0);
        let (positions, _) = build_positions_parallel(&source[9..], options, threads).unwrap();
        assert_eq!(positions.len(), records);
        assert_eq!(CHUNKS_PARSED.get(), total, "a valid document must still be parsed chunk for chunk");
    }

    #[test]
    fn parser_at_reader_propagates_an_invalid_reconstructed_dialect() {
        // The streaming counterpart of the test above: `parser_at_reader`
        // reconstructs a `IoReader` from the same stored format, so it
        // must reject the invalid dialect the same way.
        let index = invalid_format_index();
        let error = index
            .parser_at_reader(io::Cursor::new(b"x".to_vec()), 0)
            .expect_err("an invalid dialect must be rejected");
        assert_eq!(error.kind(), ErrorKind::Configuration);
    }
}
