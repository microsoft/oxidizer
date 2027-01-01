// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use super::IndexOptions;
use super::block::{BLOCK_HEADER_BYTES, BLOCK_RECORDS, BlockHeader, DIRECTORY_ENTRY_BYTES, MAX_ENTRY_BYTES, block_ordinal};
use super::format::{
    CHECKSUM_BYTES, FIXED_HEADER_BYTES, HASH_BYTES, INDEX_CHANGED, INDEX_DIRECTORY_MISMATCH, IndexHeader, LOCATION_TABLE_LENGTH_MISMATCH,
    Layout, RECORD_COUNT_NOT_USIZE, Trust, check_first_entry, decode_header, entry_location, entry_location_as, hash_bytes,
    index_io_parser, index_seek, io_parser_at, narrow, read_index_exact, record_out_of_range, validate_identity, widen,
};
use super::index_scan::{IndexScan, StackBufReader};
use crate::config::{FormatOptions, Limits};
use crate::stream::adapters::IoReader;
use crate::{Error, ErrorKind, Location};

#[cfg(test)]
mod survivor_tests;

/// Lazily read record positions held in a persisted index.
///
/// [`CsvIndex`] materializes the whole location table, which costs a few bytes
/// per record and grows with the source. A `CsvIndexReader` keeps the index on
/// disk and reads one position per lookup instead. Random access over a source
/// with billions of records needs only constant memory. A lookup reads three
/// small pieces: the block entry from a fixed-size directory, the first
/// position of the block, and the record entry.
///
/// Opening inspects the header and overall length. Before creating its first
/// parser, a reader [inspects](Self::verify) the whole index once and reads
/// every position. A parser's initial position is therefore based on the index
/// as last inspected by [`Self::verify`]; callers must keep the index
/// unchanged while continuing to use the reader, or call [`Self::verify`]
/// again to revalidate it. A reader from [`crate::index::create`] or
/// [`crate::index::generate`] just wrote its index and skips that initial pass.
///
/// That inspection checks only the index bytes at that time, not the CSV
/// source. Lookups read the index again each time, so later edits to the index
/// go undetected until another [`Self::verify`] call. Use
/// [`Self::validate_reader`] separately to verify the CSV source's content and
/// length against the index. The checksums are unkeyed, so they catch
/// accidental damage but not deliberate edits. See [`CsvIndex::load`] for what
/// an untrusted index can still choose.
///
/// [`CsvIndex`]: crate::index::CsvIndex
/// [`CsvIndex::load`]: crate::index::CsvIndex::load
///
/// ```
/// use coseva::index::CsvIndexReader;
///
/// # let directory = tempfile::tempdir()?;
/// # let source = directory.path().join("data.csv");
/// # let index = directory.path().join("data.idx");
/// # std::fs::write(&source, b"value\n0\n1\n2\n3\n4\n")?;
/// # coseva::index::create_path(&source, &index, Default::default())?;
/// let mut reader = CsvIndexReader::open(&index)?;
/// assert!(reader.record_offset(4)?.is_some());
///
/// let mut parser = reader.parser_at_path(&source, 4)?;
/// let mut line = parser
///     .next_line()?
///     .ok_or_else(|| std::io::Error::other("expected indexed record"))?;
/// let record = line.record()?;
/// assert_eq!(record.index(), 4);
/// assert_eq!(record.get(0), Some(b"3".as_slice()));
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CsvIndexReader<R> {
    index: R,
    source_len: u64,
    source_hash: [u8; HASH_BYTES],
    format: FormatOptions,
    limits: Limits,
    count: u64,
    layout: Layout,
    header_checksum: [u8; CHECKSUM_BYTES],
    verified: bool,
}

impl<R> CsvIndexReader<R> {
    pub(super) fn with_reader<R2>(self, index: R2) -> CsvIndexReader<R2> {
        CsvIndexReader {
            index,
            source_len: self.source_len,
            source_hash: self.source_hash,
            format: self.format,
            limits: self.limits,
            count: self.count,
            layout: self.layout,
            header_checksum: self.header_checksum,
            verified: self.verified,
        }
    }
}

impl CsvIndexReader<File> {
    /// Open a persisted index for lazy lookups.
    ///
    /// ```
    /// use coseva::index::{CsvIndex, CsvIndexReader, IndexOptions};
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
    /// let mut reader = CsvIndexReader::open(&index_path)?;
    /// assert_eq!(reader.len(), 3);
    ///
    /// // Jump straight to record 2 (the second data row) and confirm it's the right one.
    /// let mut parser = reader.parser_at_path(&source_path, 2)?;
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
    /// Returns an I/O, version, truncation, or overflow error.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        let index = File::open(path)?;
        Self::decode_at_start(index, Trust::DEFAULT)
    }
}

impl<R: Read + Seek> CsvIndexReader<R> {
    /// Read the header of an index and prepare it for lazy lookups.
    ///
    /// This accepts any format that the index stores and caps its limits at
    /// [`Limits::DEFAULT`], like [`CsvIndex::load`]. Use [`Self::with_options`]
    /// to require a format or choose a different cap.
    ///
    /// [`CsvIndex::load`]: crate::index::CsvIndex::load
    ///
    /// ```
    /// use std::io::Cursor;
    ///
    /// use coseva::index::{CsvIndex, CsvIndexReader, IndexOptions};
    ///
    /// let source = &b"city,population\nBoston,650706\nDenver,715522\n"[..];
    /// let mut reader =
    ///     coseva::index::create(source, Cursor::new(Vec::new()), IndexOptions::default())?;
    /// let bytes = reader.into_inner().into_inner();
    ///
    /// let mut reader = CsvIndexReader::new(Cursor::new(bytes))?;
    /// assert_eq!(reader.len(), 3);
    ///
    /// // Jump straight to record 2 (the second data row) and confirm it's the right one.
    /// let mut parser = reader.parser_at_reader(Cursor::new(source), 2)?;
    /// let mut line = parser
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected record 2"))?;
    /// assert_eq!(line.record()?.get_str(0)?, Some("Denver"));
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// # Borrowing the reader
    ///
    /// This method takes `index` by value, and [`into_inner`](Self::into_inner)
    /// returns it. A caller that must keep the reader can pass `&mut reader`,
    /// because `&mut R` implements [`Read`] wherever `R: Read` does.
    ///
    /// # Errors
    ///
    /// Returns an I/O, version, truncation, or overflow error.
    pub fn new(index: R) -> Result<Self, Error> {
        Self::decode(index, Trust::DEFAULT)
    }

    /// Open an index with the expected format and limit caps.
    ///
    /// Loading lowers each stored limit to the matching limit in `options`, so
    /// [`Self::limits`] never exceeds them.
    ///
    /// This method takes `index` by value, and [`into_inner`](Self::into_inner)
    /// returns it. A caller that must keep the reader can pass `&mut reader`,
    /// because `&mut R` implements [`Read`] and [`Seek`] wherever `R` does.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidIndex`] when the stored format differs from
    /// `options`, or an I/O, version, truncation, or overflow error.
    pub fn with_options(index: R, options: IndexOptions) -> Result<Self, Error> {
        Self::decode(index, Trust::exact(options))
    }

    /// Create a reader over an index that this process just wrote.
    ///
    /// This reader skips the initial full scan before creating a parser.
    pub(super) const fn from_trusted(index: R, header: IndexHeader, layout: Layout, header_checksum: [u8; CHECKSUM_BYTES]) -> Self {
        Self {
            index,
            source_len: header.source_len,
            source_hash: header.source_hash,
            format: header.format,
            limits: header.limits,
            count: header.count,
            layout,
            header_checksum,
            verified: true,
        }
    }

    fn decode(index: R, trust: Trust) -> Result<Self, Error> {
        let mut index = index;
        index_seek(&mut index, SeekFrom::Start(0))?;
        Self::decode_at_start(index, trust)
    }

    fn decode_at_start(mut index: R, trust: Trust) -> Result<Self, Error> {
        let mut stored = [u8::default(); FIXED_HEADER_BYTES];
        read_index_exact(&mut index, &mut stored)?;
        let header = decode_header(&stored)?;
        let limits = trust.limits(&header)?;
        let actual_len = index_seek(&mut index, SeekFrom::End(0))?;
        let layout = Layout::of(header.count, actual_len)?;
        let mut reader = Self {
            index,
            source_len: header.source_len,
            source_hash: header.source_hash,
            format: header.format,
            limits,
            count: header.count,
            layout,
            header_checksum: hash_bytes(&stored),
            verified: false,
        };
        reader.check_blocks_end()?;
        Ok(reader)
    }

    /// Number of indexed records.
    #[inline]
    #[must_use]
    pub const fn len(&self) -> u64 {
        self.count
    }

    /// Whether no records were indexed.
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// CSV format used while indexing.
    #[inline]
    #[must_use]
    pub const fn format(&self) -> FormatOptions {
        self.format
    }

    /// Parsing limits after applying any caps from opening the index.
    #[inline]
    #[must_use]
    pub const fn limits(&self) -> Limits {
        self.limits
    }

    /// Length in bytes of the source this index was built from.
    #[inline]
    #[must_use]
    pub const fn source_len(&self) -> u64 {
        self.source_len
    }

    /// Byte offset of one zero-based record, read from the index on demand.
    ///
    /// This method tests only this one position against the length of the
    /// source. Call [`Self::verify`] first to inspect the whole index.
    ///
    /// # Errors
    ///
    /// Returns an I/O error, or [`ErrorKind::InvalidIndex`] when the stored
    /// position is not consistent with the indexed source.
    pub fn record_offset(&mut self, record: usize) -> Result<Option<u64>, Error> {
        Ok(self.entry(record)?.map(|(offset, _line)| offset))
    }

    /// One-based physical line of one zero-based record.
    ///
    /// # Errors
    ///
    /// Returns an I/O error, or [`ErrorKind::InvalidIndex`] when the stored
    /// position is not consistent with the indexed source.
    pub fn record_line(&mut self, record: usize) -> Result<Option<u64>, Error> {
        Ok(self.entry(record)?.map(|(_offset, line)| line))
    }

    /// Absolute parser location of one zero-based record.
    ///
    /// # Errors
    ///
    /// Returns an I/O error, [`ErrorKind::RecordOutOfRange`], or
    /// [`ErrorKind::InvalidIndex`] for an inconsistent stored position.
    pub fn location(&mut self, record: usize) -> Result<Location, Error> {
        let (offset, line) = self.entry(record)?.ok_or_else(|| record_out_of_range(record))?;
        entry_location(offset, line, self.source_len, record)
    }

    /// Make sure that this index matches the bytes produced by `source`.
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

    /// Inspect the whole index for integrity.
    ///
    /// One pass tests the checksums, position order, and directory entries.
    /// A reader inspects itself before creating its first parser. Call this
    /// only to test an index sooner or test it again.
    ///
    /// ```
    /// use std::io::Cursor;
    ///
    /// use coseva::ErrorKind;
    /// use coseva::index::{CsvIndex, CsvIndexReader, IndexOptions};
    ///
    /// let source = b"city,population\nBoston,650706\nDenver,715522\n";
    /// let mut stored = Vec::new();
    /// CsvIndex::build(source, IndexOptions::default())?.save_to(&mut stored)?;
    ///
    /// let mut reader = CsvIndexReader::new(Cursor::new(stored.clone()))?;
    /// reader.verify()?;
    ///
    /// // Opening reads little more than the header, so damage at the end of
    /// // the index is only found by verifying it.
    /// let last = stored.len() - 1;
    /// stored[last] ^= 1;
    /// let mut damaged = CsvIndexReader::new(Cursor::new(stored))?;
    /// let Err(error) = damaged.verify() else {
    ///     return Err(std::io::Error::other("expected the damage to be found").into());
    /// };
    /// assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an I/O error, or [`ErrorKind::InvalidIndex`] when the index is
    /// damaged or its header changed after opening.
    pub fn verify(&mut self) -> Result<(), Error> {
        self.verified = false;
        let len = index_seek(&mut self.index, SeekFrom::End(0))?;
        index_seek(&mut self.index, SeekFrom::Start(0))?;
        let mut buf_reader = StackBufReader::new(&mut self.index);
        let mut scan = IndexScan::begin(&mut buf_reader, len)?;
        if scan.header_checksum() != self.header_checksum || scan.layout() != self.layout {
            return Err(Error::detailed(ErrorKind::InvalidIndex, INDEX_CHANGED));
        }
        scan.verify_positions()?;
        scan.finish()?;
        self.verified = true;
        Ok(())
    }

    /// Create an [`IoReader`] starting at one indexed record.
    ///
    /// Before creating its first parser, the reader [inspects](Self::verify)
    /// the whole index once. This method tests only the source length. Call
    /// [`Self::validate_reader`] once beforehand to test the full source
    /// identity.
    ///
    /// ```
    /// use std::io::Cursor;
    ///
    /// use coseva::index::{CsvIndex, IndexOptions};
    ///
    /// let source = &b"city,population\nBoston,650706\nDenver,715522\n"[..];
    /// let mut reader =
    ///     coseva::index::create(source, Cursor::new(Vec::new()), IndexOptions::default())?;
    ///
    /// // Jump straight to record 2 (the second data row) and confirm it's the right one.
    /// let mut parser = reader.parser_at_reader(Cursor::new(source), 2)?;
    /// let mut line = parser
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected record 2"))?;
    /// assert_eq!(line.record()?.get_str(0)?, Some("Denver"));
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// `source` is taken by value, and [`IoReader::into_inner`] hands it back.
    /// A caller that must keep the reader can pass `&mut reader`, since
    /// `&mut S` implements [`Read`] and [`Seek`] wherever `S` does.
    ///
    /// # Errors
    ///
    /// Returns an error for an index that fails inspection, a source-length
    /// mismatch, an out-of-range record, an invalid reconstructed parser
    /// configuration, or a failed seek.
    pub fn parser_at_reader<S: Read + Seek>(&mut self, source: S, record: usize) -> Result<IoReader<S>, Error> {
        if !self.verified {
            self.verify()?;
        }
        let location = self.location(record)?;
        io_parser_at(source, self.source_len, self.format, self.limits, location)
    }

    /// Bind an unchanged source and index for repeated seeks.
    ///
    /// The binding reuses one parser buffer and caches the most recently
    /// accessed index block. Keep both inputs unchanged while bound. Unlike
    /// [`Self::parser_at_reader`], a cached lookup does not reread the block or
    /// inspect the source length again. If you need to test the source content
    /// as well as its length, call [`Self::validate_reader`] first.
    ///
    /// # Errors
    ///
    /// Returns an error if index inspection fails, the source length does
    /// not match, or the source cannot open as a parser.
    pub fn bind_reader<S: Read + Seek>(&mut self, source: S) -> Result<BoundReader<'_, R, S>, Error> {
        if !self.verified {
            self.verify()?;
        }
        let parser = index_io_parser(source, self.source_len, self.format, self.limits)?;
        Ok(BoundReader {
            reader: self,
            parser,
            block: None,
        })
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
    /// let index_path = directory.path().join("cities.idx");
    /// std::fs::write(
    ///     &source_path,
    ///     b"city,population\nBoston,650706\nDenver,715522\n",
    /// )?;
    ///
    /// let mut reader =
    ///     coseva::index::create_path(&source_path, &index_path, IndexOptions::default())?;
    ///
    /// // Jump straight to record 2 (the second data row) and confirm it's the right one.
    /// let mut parser = reader.parser_at_path(&source_path, 2)?;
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
    /// Returns an error when the file cannot open, the index fails inspection,
    /// the source length mismatches, or the record is out of range.
    pub fn parser_at_path(&mut self, source_path: impl AsRef<Path>, record: usize) -> Result<IoReader<File>, Error> {
        let source = File::open(source_path).map_err(Error::io_at_start)?;
        self.parser_at_reader(source, record)
    }
}

/// A persistent index and source bound for repeated record seeks.
///
/// Create this with [`CsvIndexReader::bind_reader`].
///
/// `BoundReader` is intentionally not [`core::panic::UnwindSafe`] because it
/// holds a mutable reference to its [`CsvIndexReader`] alongside cached block
/// and parser state; do not assume a binding can be resumed after an I/O
/// implementation unwinds.
#[derive(Debug)]
pub struct BoundReader<'index, R, S> {
    reader: &'index mut CsvIndexReader<R>,
    parser: IoReader<S>,
    block: Option<CachedBlock>,
}

struct CachedBlock {
    number: u64,
    header: BlockHeader,
    entries: [u8; (BLOCK_RECORDS - 1) * MAX_ENTRY_BYTES],
}

impl core::fmt::Debug for CachedBlock {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CachedBlock")
            .field("number", &self.number)
            .field("header", &self.header)
            .field("entries_capacity", &self.entries.len())
            .finish_non_exhaustive()
    }
}

impl<R: Read + Seek, S: Read + Seek> BoundReader<'_, R, S> {
    /// Reuse the parser from the start of `record`.
    ///
    /// # Errors
    ///
    /// Returns an error for an out-of-range record, an invalid stored position,
    /// or a failed read or seek.
    #[inline]
    pub fn parser_at(&mut self, record: usize) -> Result<&mut IoReader<S>, Error> {
        self.parser_at_as::<usize>(record)
    }

    fn parser_at_as<Offset: TryFrom<u64>>(&mut self, record: usize) -> Result<&mut IoReader<S>, Error>
    where
        usize: From<Offset>,
    {
        let number = widen(record);
        if number >= self.reader.count {
            return Err(record_out_of_range(record));
        }
        let block = number / BLOCK_RECORDS as u64;
        let block = match &mut self.block {
            Some(cached) if cached.number == block => cached,
            slot => Self::load_block_into(self.reader, block, slot)?,
        };
        let ordinal = block_ordinal(number);
        let header = block.header;
        let (offset, line) = if ordinal == 0 {
            (header.offset, header.line)
        } else {
            let width = header.widths.entry();
            let end = ordinal * width;
            header
                .checked_entry(ordinal, &block.entries[end - width..end])
                .ok_or_else(|| Error::detailed(ErrorKind::InvalidIndex, "record position overflows"))?
        };
        check_first_entry(offset, line, self.reader.source_len)?;
        let location = entry_location_as::<Offset>(offset, line, self.reader.source_len, record)?;
        self.parser.seek_bound(location)?;
        Ok(&mut self.parser)
    }

    fn load_block_into<'a>(
        reader: &mut CsvIndexReader<R>,
        block: u64,
        slot: &'a mut Option<CachedBlock>,
    ) -> Result<&'a CachedBlock, Error> {
        let mismatch = || Error::detailed(ErrorKind::InvalidIndex, INDEX_DIRECTORY_MISMATCH);
        let position = reader.block_position(block)?.ok_or_else(mismatch)?;
        let header = reader.block_header(position)?;
        let first = block * BLOCK_RECORDS as u64;
        let records = (reader.count - first).min(BLOCK_RECORDS as u64);
        // #[gamma::skip(try.propagate_to_unwrap, reason = "the range-checked block contains between one and BLOCK_RECORDS records, so records - 1 is at most 63 on every supported target")]
        let len = narrow::<usize>(records - 1, RECORD_COUNT_NOT_USIZE)? * header.widths.entry();
        if position
            .checked_add(widen(BLOCK_HEADER_BYTES + len))
            .is_none_or(|end| end > reader.layout.blocks_len)
        {
            return Err(mismatch());
        }
        let cached = slot.get_or_insert_with(|| CachedBlock {
            number: u64::MAX,
            header,
            // #[gamma::skip(literal.int_increment, reason = "read_index_exact overwrites all len bytes; range-checked lookups never access the unused array suffix")]
            entries: [0; (BLOCK_RECORDS - 1) * MAX_ENTRY_BYTES],
        });
        cached.number = u64::MAX;
        read_index_exact(&mut reader.index, &mut cached.entries[..len])?;
        cached.header = header;
        cached.number = block;
        Ok(cached)
    }

    /// End the binding and recover the source reader.
    #[inline]
    pub fn into_inner(self) -> S {
        self.parser.into_inner()
    }
}

impl<R: Read + Seek> CsvIndexReader<R> {
    /// Consume this reader and hand back the underlying index.
    #[inline]
    pub fn into_inner(self) -> R {
        self.index
    }

    /// Read one stored position and test it against the indexed source.
    fn entry(&mut self, record: usize) -> Result<Option<(u64, u64)>, Error> {
        // `usize` is never wider than `u64` on any supported target.
        let record = widen(record);
        if record >= self.count {
            return Ok(None);
        }
        let (offset, line) = self.block_entry(record)?;
        check_first_entry(offset, line, self.source_len)?;
        Ok(Some((offset, line)))
    }

    /// Make sure that the last block ends where the directory begins.
    ///
    /// The file length alone cannot prove this when block widths are unknown.
    fn check_blocks_end(&mut self) -> Result<(), Error> {
        let Some(last) = self.count.div_ceil(BLOCK_RECORDS as u64).checked_sub(1) else {
            return Ok(());
        };
        let mismatch = || Error::detailed(ErrorKind::InvalidIndex, LOCATION_TABLE_LENGTH_MISMATCH);
        let position = self.block_position(last)?.ok_or_else(mismatch)?;
        let header = self.block_header(position)?;
        let records = self.count - last * BLOCK_RECORDS as u64;
        let end = position.checked_add(BLOCK_HEADER_BYTES as u64 + (records - 1) * widen(header.widths.entry()));
        if end != Some(self.layout.blocks_len) {
            return Err(mismatch());
        }
        Ok(())
    }

    /// Read the byte offset of one block from the directory.
    ///
    /// Returns `None` when the stored offset leaves no room for a block header
    /// within the block table.
    fn block_position(&mut self, block: u64) -> Result<Option<u64>, Error> {
        // `new` proved the directory lies within the index, so neither sum can
        // overflow.
        let slot = block
            .checked_mul(DIRECTORY_ENTRY_BYTES as u64)
            .and_then(|offset| offset.checked_add(self.layout.blocks_len))
            .and_then(|offset| offset.checked_add(FIXED_HEADER_BYTES as u64))
            .ok_or_else(|| Error::detailed(ErrorKind::InvalidIndex, INDEX_DIRECTORY_MISMATCH))?;
        index_seek(&mut self.index, SeekFrom::Start(slot))?;
        let mut stored = [u8::default(); 8];
        read_index_exact(&mut self.index, &mut stored)?;
        let position = u64::from_le_bytes(stored);
        Ok((position <= self.layout.blocks_len - BLOCK_HEADER_BYTES as u64).then_some(position))
    }

    /// The header of the block `position` bytes into the blocks.
    fn block_header(&mut self, position: u64) -> Result<BlockHeader, Error> {
        let blocks_start = FIXED_HEADER_BYTES as u64;
        index_seek(&mut self.index, SeekFrom::Start(blocks_start + position))?;
        let mut stored = [u8::default(); BLOCK_HEADER_BYTES];
        read_index_exact(&mut self.index, &mut stored)?;
        BlockHeader::decode(&stored)
    }

    /// Read the stored offset and line of one record.
    ///
    /// Reads the block offset from the directory, decodes the block header, and
    /// reads the record's delta entry when its ordinal is non-zero.
    fn block_entry(&mut self, record: u64) -> Result<(u64, u64), Error> {
        let blocks_start = FIXED_HEADER_BYTES as u64;
        let block = record / BLOCK_RECORDS as u64;
        let ordinal = block_ordinal(record);
        let past_blocks = || Error::detailed(ErrorKind::InvalidIndex, INDEX_DIRECTORY_MISMATCH);
        let position = self.block_position(block)?.ok_or_else(past_blocks)?;
        let header = self.block_header(position)?;
        if ordinal == 0 {
            return Ok((header.offset, header.line));
        }
        let width = header.widths.entry();
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "Layout bounds blocks_len by 1025 bytes per block and reserves eight directory bytes per block plus fixed overhead; whether there are fewer than 128 blocks or at least 128, every accepted position has over 1009 bytes of u64 headroom")]
        let start = position
            .checked_add(widen(BLOCK_HEADER_BYTES + (ordinal - 1) * width))
            .ok_or_else(past_blocks)?;
        if start.checked_add(widen(width)).is_none_or(|end| end > self.layout.blocks_len) {
            return Err(past_blocks());
        }
        let mut encoded = [u8::default(); MAX_ENTRY_BYTES];
        let encoded = &mut encoded[..width];
        // `block_header` leaves the cursor at the start of the first delta, so
        // ordinal 1 reuses that position and later ordinals seek explicitly.
        if ordinal > 1 {
            index_seek(&mut self.index, SeekFrom::Start(blocks_start + start))?;
        }
        read_index_exact(&mut self.index, encoded)?;
        header
            .checked_entry(ordinal, encoded)
            .ok_or_else(|| Error::detailed(ErrorKind::InvalidIndex, "record position overflows"))
    }
}

#[cfg(test)]
mod tests {
    use core::marker::PhantomData;
    use core::panic::{RefUnwindSafe, UnwindSafe};
    use std::io::Cursor;

    use super::super::format::INDEX_BLOCK_WIDTHS_INVALID;
    use super::*;

    fn index_bytes(source: &[u8]) -> Vec<u8> {
        crate::index::create(Cursor::new(source), Cursor::new(Vec::new()), IndexOptions::default())
            .expect("index creation")
            .into_inner()
            .into_inner()
    }

    #[test]
    fn streaming_index_readers_preserve_their_unwind_safety_contracts() {
        const fn assert_unwind_safe<T: UnwindSafe + RefUnwindSafe>() {}

        trait Fallback {
            const IS_UNWIND_SAFE: bool = false;
        }
        impl<T> Fallback for Probe<T> {}

        struct Probe<T>(PhantomData<T>);
        impl<T: UnwindSafe> Probe<T> {
            const IS_UNWIND_SAFE: bool = true;
        }

        assert_unwind_safe::<CsvIndexReader<Cursor<Vec<u8>>>>();
        const {
            assert!(Probe::<CsvIndexReader<Cursor<Vec<u8>>>>::IS_UNWIND_SAFE);
            assert!(!Probe::<BoundReader<'static, Cursor<Vec<u8>>, Cursor<Vec<u8>>>>::IS_UNWIND_SAFE);
        }
    }

    #[test]
    fn overflowing_directory_slots_are_rejected_without_seeking() {
        let mut reader = CsvIndexReader::new(Cursor::new(index_bytes(b"a\n"))).unwrap();
        let before = reader.index.position();
        let error = reader.block_position(u64::MAX).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert_eq!(error.to_string(), INDEX_DIRECTORY_MISMATCH);
        assert_eq!(reader.index.position(), before);
    }

    #[test]
    fn binding_an_already_verified_empty_index_succeeds() {
        let mut empty = CsvIndexReader::new(Cursor::new(index_bytes(b""))).expect("empty index");
        empty.verify().expect("verify an empty index");
        let bound = empty
            .bind_reader(Cursor::new(Vec::new()))
            .expect("bind an already verified empty index");
        assert_eq!(bound.into_inner().into_inner(), b"");
    }

    #[test]
    fn verify_rejects_a_header_changed_after_opening() {
        let mut changed = CsvIndexReader::new(Cursor::new(index_bytes(b"a\n"))).expect("index header");
        changed.verify().expect("initial verification succeeds");
        assert!(changed.verified);
        changed.index.get_mut()[8 + 4 + 8] ^= 0x80;
        let error = changed.verify().expect_err("the header changed after opening");
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert_eq!(error.to_string(), INDEX_CHANGED);
        assert!(!changed.verified);
    }

    #[test]
    fn bound_lookups_reject_changed_blocks_before_seeking_the_source() {
        let source = b"first\nsecond\n";
        for overflow in [false, true] {
            let mut reader = CsvIndexReader::new(Cursor::new(index_bytes(source))).expect("index header");
            let mut bound = reader.bind_reader(Cursor::new(source.to_vec())).expect("verified binding");
            assert_eq!(bound.parser_at(0).expect("first record").location().byte, 0);
            assert_eq!(bound.parser_at(1).expect("cached block").location().byte, 6);
            assert_eq!(
                bound.parser_at(2).expect_err("past the last record").kind(),
                ErrorKind::RecordOutOfRange { record: 2 },
            );
            bound.block = None;
            let bytes = bound.reader.index.get_mut();
            if overflow {
                bytes[FIXED_HEADER_BYTES..FIXED_HEADER_BYTES + 8].copy_from_slice(&u64::MAX.to_le_bytes());
            } else {
                bytes[FIXED_HEADER_BYTES + BLOCK_HEADER_BYTES - 1] = 0x03;
            }
            let before = bound.parser.location();
            let error = bound.parser_at(1).expect_err("changed index block");
            assert_eq!(error.kind(), ErrorKind::InvalidIndex);
            assert_eq!(
                error.to_string(),
                if overflow {
                    "record position overflows"
                } else {
                    INDEX_DIRECTORY_MISMATCH
                }
            );
            assert_eq!(bound.parser.location(), before);
        }
    }

    #[test]
    fn reader_reports_exact_length_and_checksum_failures() {
        let bytes = index_bytes(b"a,b\nc,d\n");

        let mut wrong_len = bytes.clone();
        wrong_len.push(0xAA);
        let error = CsvIndexReader::new(Cursor::new(wrong_len)).expect_err("trailing bytes must be rejected");
        assert!(error.to_string().contains("location table length does not match"), "{error}");

        let mut bad_entries = bytes.clone();
        let entries_checksum = bad_entries.len() - 2 * CHECKSUM_BYTES;
        bad_entries[entries_checksum] ^= 0x80;
        let mut reader = CsvIndexReader::new(Cursor::new(bad_entries)).expect("length is valid");
        let error = reader.verify().expect_err("entries checksum must be checked");
        assert!(error.to_string().contains("index entries checksum does not match"), "{error}");

        let mut bad_header = bytes;
        let last = bad_header.len() - 1;
        bad_header[last] ^= 0x80;
        let mut reader = CsvIndexReader::new(Cursor::new(bad_header)).expect("length is valid");
        let error = reader.verify().expect_err("header checksum must be checked");
        assert!(error.to_string().contains("index header checksum does not match"), "{error}");
    }

    /// 130 records of `x\n` are stored as three blocks of 80, 80 and 18
    /// bytes, then a directory of 0, 80 and 160.
    #[test]
    fn a_lookup_rejects_a_directory_entry_that_leaves_its_block_no_room() {
        const WIDTHS: [usize; 3] = [109, 189, 269];
        const DIRECTORY: usize = 271;
        let bytes = index_bytes(&b"x\n".repeat(130));
        let lookup = |change: &dyn Fn(&mut Vec<u8>), record: usize| {
            let mut bytes = bytes.clone();
            change(&mut bytes);
            CsvIndexReader::new(Cursor::new(bytes))?.record_line(record)
        };
        let rejects = |change: &dyn Fn(&mut Vec<u8>), record: usize, detail: &str| {
            let error = lookup(change, record).expect_err(detail);
            assert_eq!(error.kind(), ErrorKind::InvalidIndex);
            assert!(error.to_string().contains(detail), "{error}");
        };

        for (record, line) in [(0, 1), (63, 64), (64, 65), (127, 128), (128, 129), (129, 130)] {
            assert_eq!(lookup(&|_| {}, record).expect("lookup"), Some(line));
        }
        rejects(&|bytes| bytes[DIRECTORY + 8] = 162, 64, INDEX_DIRECTORY_MISMATCH);
        // The header fits, but the last entry would run past the blocks.
        rejects(&|bytes| bytes[DIRECTORY + 8] = 150, 127, INDEX_DIRECTORY_MISMATCH);
        rejects(&|bytes| bytes[WIDTHS[1]] = 0x04, 64, INDEX_BLOCK_WIDTHS_INVALID);
        // Opening checks that the last block ends where the directory begins.
        rejects(&|bytes| bytes[WIDTHS[2]] = 0x01, 0, LOCATION_TABLE_LENGTH_MISMATCH);
        rejects(&|bytes| bytes[DIRECTORY + 16] = 170, 0, LOCATION_TABLE_LENGTH_MISMATCH);
        rejects(&|bytes| bytes[DIRECTORY + 16] = 159, 0, LOCATION_TABLE_LENGTH_MISMATCH);
    }
}
