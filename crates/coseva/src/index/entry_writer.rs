// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(test)]
use core::cell::Cell;
use std::io::{Read, Seek, SeekFrom, Write};

use coseva_unsafe::write_buf::WriteBuf;

use super::block::{
    BLOCK_HEADER_BYTES, BLOCK_RECORDS, DIRECTORY_ENTRY_BYTES, MAX_ENTRY_BYTES, PendingBlock, Widths, encode_plain_block_into,
};
use super::format::{
    CHECKSUM_BYTES, FIXED_HEADER_BYTES, INDEX_LENGTH_OVERFLOW, INDEX_TRUNCATED, Layout, TOO_MANY_RECORDS, TRAILER_BYTES, Xxh3,
    finish_index, hash_bytes, index_seek, read_index_exact, trailer_checksums, widen,
};
use super::positions::Positions;
use crate::{Error, ErrorKind};
#[cfg(test)]
mod survivor_tests;

#[cfg(test)]
std::thread_local! {
    static DIRECTORY_READ_ALLOCATION: Cell<(usize, usize)> = const {
        Cell::new((0, 0))
    };
    static DIRECTORY_READ_PTR: Cell<usize> = const {
        Cell::new(0)
    };
}

/// Most bytes of stored blocks read back at once while the directory is
/// appended.
const DIRECTORY_READ_BYTES: usize = 64 << 10;
const DIRECTORY_BUFFER_BYTES: usize = 64 << 10;
const WRITE_BUFFER_BYTES: usize = 8192;
const MAX_BLOCK_BYTES: usize = BLOCK_HEADER_BYTES + (BLOCK_RECORDS - 1) * MAX_ENTRY_BYTES;
const INLINE_DIRECTORY_BYTES: usize = 32 * DIRECTORY_ENTRY_BYTES;

#[expect(clippy::large_enum_variant, reason = "inline buffer avoids a heap allocation for small indexes")]
pub(super) enum DirectoryCache {
    Inline(WriteBuf<INLINE_DIRECTORY_BYTES>),
    Heap(Vec<u8>),
}

impl DirectoryCache {
    #[inline]
    const fn new() -> Self {
        Self::Inline(WriteBuf::new())
    }

    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Inline(buf) => buf.as_slice(),
            Self::Heap(vec) => vec.as_slice(),
        }
    }

    fn push(&mut self, offset: u64) -> bool {
        let bytes = offset.to_le_bytes();
        match self {
            Self::Inline(buf) => {
                // #[gamma::skip(cond.always_false, relational.ge_to_gt, reason = "promoting to the heap earlier copies the same offsets and preserves the separate DIRECTORY_BUFFER_BYTES limit")]
                if buf.remaining() >= DIRECTORY_ENTRY_BYTES {
                    buf.extend_from_slice(&bytes);
                } else {
                    // #[gamma::skip(arith.mul_to_add, arith.mul_to_div, literal.int_decrement, literal.int_increment, literal.int_to_zero, reason = "these small initial capacities affect only reservation; extending copies and grows to fit all offsets")]
                    let mut vec = Vec::with_capacity(INLINE_DIRECTORY_BYTES * 2);
                    vec.extend_from_slice(buf.as_slice());
                    vec.extend_from_slice(&bytes);
                    *self = Self::Heap(vec);
                }
                true
            }
            Self::Heap(vec) => {
                if vec.len() < DIRECTORY_BUFFER_BYTES {
                    vec.extend_from_slice(&bytes);
                    true
                } else {
                    false
                }
            }
        }
    }
}

/// Streams record positions into an index in constant memory as discovery runs.
///
/// The writer encodes each full block into a bounded stack buffer and flushes
/// it when full. It caches block offsets in a bounded in-memory directory
/// (inline for small indexes, promoted to the heap up to
/// `DIRECTORY_BUFFER_BYTES`), and falls back to reading stored blocks back in
/// fixed-size windows during [`Self::finish_with_meta`] if the index exceeds
/// that cache.
pub(super) struct EntryWriter<'a, W: Write> {
    index: W,
    buf: &'a mut WriteBuf<WRITE_BUFFER_BYTES>,
    flushed: bool,
    hasher: Option<Xxh3>,
    pending: PendingBlock,
    directory: Option<DirectoryCache>,
    readback: Option<Vec<u8>>,
    count: u64,
    blocks_len: u64,
}

impl<W: Write> EntryWriter<'_, W> {
    /// Begin an index in an empty `index` behind a placeholder header with an
    /// in-place stack buffer.
    #[inline]
    pub(super) fn with_stack<R>(index: W, f: impl FnOnce(EntryWriter<'_, W>) -> R) -> R {
        WriteBuf::<WRITE_BUFFER_BYTES>::with_stack(FIXED_HEADER_BYTES, |buf| {
            f(EntryWriter {
                index,
                buf,
                flushed: false,
                hasher: None,
                pending: PendingBlock::new(),
                directory: Some(DirectoryCache::new()),
                readback: None,
                count: 0,
                blocks_len: 0,
            })
        })
    }

    /// Records written so far.
    pub(super) const fn count(&self) -> u64 {
        self.count
    }

    /// Whether no partial block is currently buffered.
    pub(super) const fn is_block_aligned(&self) -> bool {
        self.pending.len() == 0
    }

    /// Store the position of the next record.
    pub(super) fn push(&mut self, offset: u64, line: u64) -> Result<(), Error> {
        self.count = self
            .count
            .checked_add(1)
            .ok_or_else(|| Error::detailed(ErrorKind::InvalidIndex, TOO_MANY_RECORDS))?;
        if self.pending.push(offset, line) {
            self.write_block()?;
        }
        Ok(())
    }

    /// Store a full block of plain single-line record starts directly.
    pub(super) fn push_plain_block(&mut self, offsets: &[u64; BLOCK_RECORDS], first_line: u64) -> Result<(), Error> {
        debug_assert_eq!(self.pending.len(), 0, "push_plain_block requires a block-aligned writer");
        self.count = self
            .count
            .checked_add(BLOCK_RECORDS as u64)
            .ok_or_else(|| Error::detailed(ErrorKind::InvalidIndex, TOO_MANY_RECORDS))?;
        self.record_directory_entry();
        if self.buf.remaining() < MAX_BLOCK_BYTES {
            self.flush_buffer()?;
        }
        let written = encode_plain_block_into(offsets, first_line, self.buf);
        self.blocks_len += widen(written);
        Ok(())
    }

    fn record_directory_entry(&mut self) {
        if let Some(directory) = &mut self.directory
            && !directory.push(self.blocks_len)
            && let Some(DirectoryCache::Heap(vec)) = self.directory.take()
        {
            self.readback = Some(vec);
        }
    }

    fn flush_buffer(&mut self) -> Result<(), Error> {
        if !self.flushed {
            let entry_bytes = self.buf.as_slice();
            let hasher = self.hasher.get_or_insert_with(Xxh3::new);
            hasher.update(entry_bytes);
            self.buf.fill_prefix(&[0u8; FIXED_HEADER_BYTES]);
            self.index.write_all(self.buf.as_slice())?;
            self.flushed = true;
            self.buf.clear();
        // #[gamma::skip(cond.always_true, reason = "hashing and write_all on an empty slice consume no bytes, and clearing an empty buffer is idempotent")]
        } else if !self.buf.is_empty() {
            let hasher = self.hasher.get_or_insert_with(Xxh3::new);
            hasher.update(self.buf.as_slice());
            self.index.write_all(self.buf.as_slice())?;
            self.buf.clear();
        }
        Ok(())
    }

    fn write_block(&mut self) -> Result<(), Error> {
        if self.pending.len() == 0 {
            return Ok(());
        }
        self.record_directory_entry();
        if self.buf.remaining() < MAX_BLOCK_BYTES {
            self.flush_buffer()?;
        }
        let written = self.pending.encode_into(self.buf);
        self.blocks_len += widen(written);
        Ok(())
    }
}

impl<W: Read + Write + Seek> EntryWriter<'_, W> {
    /// Finalize the index and return the underlying writer.
    ///
    /// Writes the trailing partial block, block directory, `header`, and both
    /// trailer checksums.
    #[cfg(test)]
    pub(super) fn finish(self, header: &[u8]) -> Result<W, Error> {
        let (index, _, _) = self.finish_with_meta(header)?;
        Ok(index)
    }

    /// Finalize the index and return the writer, layout, and header checksum.
    ///
    /// Writes the trailing partial block, block directory, `header`, and both
    /// trailer checksums so trusted readers can open the index without
    /// rereading it.
    pub(super) fn finish_with_meta(mut self, header: &[u8]) -> Result<(W, Layout, [u8; CHECKSUM_BYTES]), Error> {
        self.write_block()?;
        if !self.flushed
            && let Some(directory) = &self.directory
        {
            let dir_bytes = directory.as_slice();
            if self.buf.remaining() >= dir_bytes.len() + TRAILER_BYTES {
                let entries_len = self.blocks_len + widen(dir_bytes.len());
                self.buf.extend_from_slice(dir_bytes);
                let entries_digest = hash_bytes(self.buf.as_slice());
                let [entries_checksum, header_checksum] = trailer_checksums(header, entries_digest);
                self.buf.extend_from_slice(&entries_checksum);
                self.buf.extend_from_slice(&header_checksum);
                self.buf.fill_prefix(header);
                self.index.write_all(self.buf.as_slice())?;
                self.index.flush()?;
                let layout = Layout {
                    entries_len,
                    blocks_len: self.blocks_len,
                };
                return Ok((self.index, layout, header_checksum));
            }
        }

        self.flush_buffer()?;
        let mut hasher = self.hasher.take().unwrap_or_else(Xxh3::new);
        let directory_len = match self.directory.take() {
            Some(directory) => {
                let bytes = directory.as_slice();
                hasher.update(bytes);
                self.index.write_all(bytes)?;
                widen(bytes.len())
            }
            None => append_directory(&mut self.index, self.blocks_len, self.count, &mut hasher, self.readback.take())?,
        };
        let entries_len = self
            .blocks_len
            .checked_add(directory_len)
            .ok_or_else(|| Error::detailed(ErrorKind::InvalidIndex, INDEX_LENGTH_OVERFLOW))?;
        let entries_digest = hasher.digest128().to_le_bytes();
        finish_index(&mut self.index, header, entries_len, entries_digest)?;
        let header_checksum = hash_bytes(header);
        let layout = Layout {
            entries_len,
            blocks_len: self.blocks_len,
        };
        Ok((self.index, layout, header_checksum))
    }
}

/// Write a complete persisted index through one uninitialized stack buffer.
///
/// Writes `header`, blocks, directory, and trailer. Small indexes avoid heap
/// allocations and zero-initialization overhead, and hash in one AVX2 pass.
pub(super) fn save_index_to(mut writer: impl Write, header: &[u8; FIXED_HEADER_BYTES], positions: &Positions) -> Result<(), Error> {
    let mut buf = WriteBuf::<WRITE_BUFFER_BYTES>::new();
    buf.extend_from_slice(header);
    let mut flushed = false;
    let mut hasher: Option<Xxh3> = None;

    let mut push = |bytes: &[u8]| -> Result<(), Error> {
        if bytes.len() <= buf.remaining() {
            buf.extend_from_slice(bytes);
            return Ok(());
        }
        let slice = buf.as_slice();
        let h = hasher.get_or_insert_with(Xxh3::new);
        h.update(if flushed { slice } else { &slice[FIXED_HEADER_BYTES..] });
        writer.write_all(slice)?;
        flushed = true;
        buf.clear();
        // Every push is a 17-byte header, at most 1008 entry bytes, or an
        // 8-byte directory offset, so it fits the emptied 8192-byte buffer.
        buf.extend_from_slice(bytes);
        Ok(())
    };

    for (block_header, entries) in positions.blocks() {
        push(&block_header.encode())?;
        push(entries)?;
    }
    let mut position: u64 = 0;
    for (_, entries) in positions.blocks() {
        push(&position.to_le_bytes())?;
        position += widen(BLOCK_HEADER_BYTES + entries.len());
    }

    let entries_digest = if flushed {
        let h = hasher.get_or_insert_with(Xxh3::new);
        h.update(buf.as_slice());
        h.digest128().to_le_bytes()
    } else {
        hash_bytes(&buf.as_slice()[FIXED_HEADER_BYTES..])
    };
    let [entries_checksum, header_checksum] = trailer_checksums(header, entries_digest);
    if buf.remaining() >= TRAILER_BYTES {
        buf.extend_from_slice(&entries_checksum);
        buf.extend_from_slice(&header_checksum);
        writer.write_all(buf.as_slice())?;
    } else {
        writer.write_all(buf.as_slice())?;
        // #[gamma::skip(literal.int_increment, reason = "the two checksums overwrite both halves of the trailer")]
        let mut trailer = [0u8; TRAILER_BYTES];
        trailer[..CHECKSUM_BYTES].copy_from_slice(&entries_checksum);
        trailer[CHECKSUM_BYTES..].copy_from_slice(&header_checksum);
        writer.write_all(&trailer)?;
    }
    Ok(writer.flush()?)
}

/// Read back the blocks of a `count`-record index (`blocks_len` bytes) to
/// append the block directory.
///
/// Returns the byte count appended.
fn append_directory(
    index: &mut (impl Read + Write + Seek),
    blocks_len: u64,
    count: u64,
    hasher: &mut Xxh3,
    scratch: Option<Vec<u8>>,
) -> Result<u64, Error> {
    let blocks = count.div_ceil(BLOCK_RECORDS as u64);
    let read_len = usize::try_from(blocks_len.min(DIRECTORY_READ_BYTES as u64)).unwrap_or_default();
    let mut stored = match scratch {
        Some(mut buf) => {
            buf.resize(read_len, 0);
            buf
        }
        None => vec![0; read_len],
    };
    #[cfg(test)]
    DIRECTORY_READ_ALLOCATION.with(|allocation| allocation.set((stored.len(), stored.capacity())));
    #[cfg(test)]
    DIRECTORY_READ_PTR.with(|ptr| ptr.set(stored.as_ptr() as usize));
    let mut directory = Vec::new();
    let mut position: u64 = 0;
    let mut block: u64 = 0;
    while block < blocks {
        let available = usize::try_from(blocks_len.saturating_sub(position)).map_or(stored.len(), |left| left.min(stored.len()));
        let stored = &mut stored[..available];
        index_seek(index, SeekFrom::Start(FIXED_HEADER_BYTES as u64 + position))?;
        read_index_exact(index, stored)?;
        directory.clear();
        let mut cursor = 0;
        while
        // #[gamma::skip(logical.and_remove_left, relational.lt_to_le, tag = "equivalent", reason = "the trusted writer's window contains only serialized block bytes; after the last block cursor reaches or passes the extent, so the complete-header bound already prevents another iteration, read, allocation, or directory entry")]
        block < blocks && cursor + BLOCK_HEADER_BYTES <= available {
            let widths = Widths::decode(stored[cursor + BLOCK_HEADER_BYTES - 1])?;
            directory.extend_from_slice(&(position + widen(cursor)).to_le_bytes());
            // Only the final block can be partial; its advanced cursor is never read again.
            cursor += BLOCK_HEADER_BYTES + (BLOCK_RECORDS - 1) * widths.entry();
            block += 1;
        }
        // #[gamma::skip(cond.always_false, literal.int_increment, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        if cursor == 0 {
            return Err(Error::detailed(ErrorKind::InvalidIndex, INDEX_TRUNCATED));
        }
        position += widen(cursor);
        index_seek(index, SeekFrom::End(0))?;
        hasher.update(&directory);
        index.write_all(&directory)?;
    }
    Ok(blocks * DIRECTORY_ENTRY_BYTES as u64)
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::rc::Rc;

    use super::*;
    use crate::config::{FormatOptions, Limits};
    use crate::index::CsvIndexReader;
    use crate::index::format::{HASH_BYTES, encode_header};

    #[test]
    fn finalization_rejects_an_overflowing_document_extent() {
        EntryWriter::with_stack(io::Cursor::new(Vec::new()), |mut entries| {
            entries.flushed = true;
            entries.blocks_len = u64::MAX;
            let header = encode_header(0, [0; HASH_BYTES], FormatOptions::CSV, Limits::DEFAULT, 0);
            let error = entries.finish(&header).expect_err("the header would overflow the stored extent");
            assert_eq!(error.kind(), ErrorKind::InvalidIndex);
            assert_eq!(error.to_string(), INDEX_LENGTH_OVERFLOW);
        });
    }

    #[test]
    fn an_uncached_directory_finishes_with_matching_positions_and_checksums() {
        let source = b"a\nb\nc\n";
        let index = EntryWriter::with_stack(io::Cursor::new(Vec::new()), |mut entries| {
            entries.directory = None;
            for (offset, line) in [(0, 1), (2, 2), (4, 3)] {
                entries.push(offset, line).expect("record position");
            }
            let mut hash = Xxh3::new();
            hash.update(source);
            let header = encode_header(
                source.len() as u64,
                hash.digest128().to_le_bytes(),
                FormatOptions::CSV,
                Limits::DEFAULT,
                3,
            );
            entries.finish(&header).expect("rebuild the directory")
        });
        let mut reader = CsvIndexReader::new(index).expect("read the index");
        reader.verify().expect("positions and checksums match");
        reader.validate_reader(source.as_slice()).expect("source hash");
        assert_eq!(reader.len(), 3);
    }

    #[test]
    fn directory_readback_reports_late_io_failures_and_truncation() {
        struct Sink {
            inner: io::Cursor<Vec<u8>>,
            reads: Rc<Cell<usize>>,
            truncate: bool,
        }

        impl Read for Sink {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let reads = self.reads.get() + 1;
                self.reads.set(reads);
                if reads >= 2 {
                    if self.truncate {
                        return Ok(0);
                    }
                    return Err(io::ErrorKind::Other.into());
                }
                let limit = if cfg!(miri) { buf.len().min(BLOCK_HEADER_BYTES) } else { buf.len() };
                self.inner.read(&mut buf[..limit])
            }
        }

        impl Write for Sink {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.inner.write(buf)
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        impl Seek for Sink {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                self.inner.seek(pos)
            }
        }

        // Partial reads reach the same late-read errors without exhausting the directory cache under Miri.
        let records = if cfg!(miri) {
            BLOCK_RECORDS + 1
        } else {
            DIRECTORY_BUFFER_BYTES / DIRECTORY_ENTRY_BYTES * BLOCK_RECORDS + BLOCK_RECORDS + 1
        };
        for truncate in [false, true] {
            let reads = Rc::new(Cell::new(0));
            let sink = Sink {
                inner: io::Cursor::new(Vec::new()),
                reads: Rc::clone(&reads),
                truncate,
            };
            EntryWriter::with_stack(sink, |mut writer| {
                if cfg!(miri) {
                    writer.directory = None;
                }
                for record in 0..records as u64 {
                    writer.push(record << 33, record + 1).unwrap();
                }
                writer.write_block().unwrap();
                assert!(cfg!(miri) || writer.blocks_len > DIRECTORY_READ_BYTES as u64);
                assert!(writer.directory.is_none());
                let header = encode_header(1, [0; HASH_BYTES], FormatOptions::CSV, Limits::DEFAULT, records as u64);
                let error = writer.finish(&header).err().expect("readback must fail");
                assert_eq!(reads.get(), 2);
                let expected = if truncate {
                    ErrorKind::InvalidIndex
                } else {
                    ErrorKind::Io(io::ErrorKind::Other)
                };
                assert_eq!(error.kind(), expected);
            });
        }
    }

    #[test]
    fn directory_readback_rejects_an_incomplete_block_header() {
        let mut index = io::Cursor::new(vec![0; FIXED_HEADER_BYTES + BLOCK_HEADER_BYTES - 1]);
        let error = append_directory(&mut index, (BLOCK_HEADER_BYTES - 1) as u64, 1, &mut Xxh3::new(), None).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert!(error.to_string().contains(INDEX_TRUNCATED));
    }

    #[test]
    #[cfg_attr(miri, ignore = "exhausting the 64 KiB directory cache takes 524,289 records; covered natively")]
    fn spilled_directory_cache_reuses_its_heap_buffer_for_readback() {
        let records = ((DIRECTORY_BUFFER_BYTES / DIRECTORY_ENTRY_BYTES + 1) * BLOCK_RECORDS) as u64;
        let positions = || (0..records).map(|record| (record * 2, record + 1));
        let header = encode_header(records * 2, [0; HASH_BYTES], FormatOptions::CSV, Limits::DEFAULT, records);

        let mut cached_ptr = 0;
        let streamed = EntryWriter::with_stack(io::Cursor::new(Vec::new()), |mut writer| {
            let full_cache_records = (DIRECTORY_BUFFER_BYTES / DIRECTORY_ENTRY_BYTES * BLOCK_RECORDS) as u64;
            for (offset, line) in positions().take(usize::try_from(full_cache_records).unwrap()) {
                writer.push(offset, line).unwrap();
            }
            if let Some(DirectoryCache::Heap(vec)) = &writer.directory {
                cached_ptr = vec.as_ptr() as usize;
                assert_eq!(vec.len(), DIRECTORY_BUFFER_BYTES);
            } else {
                panic!("directory cache should be promoted to heap at 64 KiB");
            }
            for (offset, line) in positions().skip(usize::try_from(full_cache_records).unwrap()) {
                writer.push(offset, line).unwrap();
            }
            assert!(writer.directory.is_none());
            assert_eq!(writer.readback.as_ref().map(|vec| vec.as_ptr() as usize), Some(cached_ptr));
            writer.finish(&header).unwrap().into_inner()
        });

        assert_ne!(cached_ptr, 0);
        assert_eq!(DIRECTORY_READ_PTR.with(Cell::get), cached_ptr);
        let mut whole = Vec::new();
        let stored = positions().collect::<Positions>();
        save_index_to(&mut whole, &header, &stored).unwrap();
        assert_eq!(streamed, whole);
    }

    /// Wide offsets make the blocks outgrow one read of the directory pass,
    /// so the directory rebuilt from them must cross reads to match.
    #[test]
    fn a_streamed_index_matches_one_written_whole() {
        // Direct directory tests retain cache exhaustion and read-buffer boundaries under Miri.
        let over_buffer = if cfg!(miri) {
            2 * BLOCK_RECORDS + 1
        } else {
            DIRECTORY_BUFFER_BYTES / DIRECTORY_ENTRY_BYTES * BLOCK_RECORDS + 1
        };
        for records in [0, 1, 64, 65, widen(over_buffer)] {
            let positions = || (0..records).map(|record| (record << 33, record + 1));
            let header = encode_header(1, [0; HASH_BYTES], FormatOptions::CSV, Limits::DEFAULT, records);

            let streamed = EntryWriter::with_stack(io::Cursor::new(Vec::new()), |mut writer| {
                for (offset, line) in positions() {
                    writer.push(offset, line).expect("push");
                }
                assert_eq!(writer.count(), records);
                writer.finish(&header).expect("finish").into_inner()
            });

            let mut whole = Vec::new();
            let stored = positions().collect::<Positions>();
            save_index_to(&mut whole, &header, &stored).expect("write");
            assert_eq!(streamed, whole, "{records} records");
        }
    }
}
