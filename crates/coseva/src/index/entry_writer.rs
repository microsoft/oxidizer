// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use coseva_unsafe::buf::WriteBuf;

use super::*;

#[cfg(test)]
#[path = "entry_writer_tests.rs"]
mod survivor_tests;

#[cfg(test)]
std::thread_local! {
    static DIRECTORY_READ_ALLOCATION: core::cell::Cell<(usize, usize)> = const {
        core::cell::Cell::new((0, 0))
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
/// The writer stores each full block right away. The block directory must
/// follow the last block. Keeping that directory in memory grows with the
/// source size, so [`Self::finish`] reads the blocks back to rebuild it.
pub(super) struct EntryWriter<'a, W: Write> {
    index: W,
    buf: &'a mut WriteBuf<WRITE_BUFFER_BYTES>,
    flushed: bool,
    hasher: Option<Xxh3>,
    pending: PendingBlock,
    directory: Option<DirectoryCache>,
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
                count: 0,
                blocks_len: 0,
            })
        })
    }

    /// Hand back the underlying index writer after finalization.
    #[inline]
    pub(super) fn into_inner(self) -> W {
        self.index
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
        debug_assert_eq!(self.pending.len(), 0);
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
        {
            self.directory = None;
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
    /// Store the last block, the block directory, `header` and both trailer
    /// checksums, and hand the finished index back.
    #[cfg(test)]
    pub(super) fn finish(mut self, header: &[u8]) -> Result<W, Error> {
        self.finish_with_meta(header)?;
        Ok(self.into_inner())
    }

    /// Store the last block, the block directory, `header`, and both trailer
    /// checksums.
    ///
    /// Returns the layout and header checksum so trusted readers do not reread
    /// the written index.
    pub(super) fn finish_with_meta(&mut self, header: &[u8]) -> Result<(Layout, [u8; CHECKSUM_BYTES]), Error> {
        self.write_block()?;
        if !self.flushed
            && let Some(directory) = &self.directory
        {
            let dir_bytes = directory.as_slice();
            let dir_len = widen(dir_bytes.len());
            let entries_len = self
                .blocks_len
                .checked_add(dir_len)
                .ok_or_else(|| Error::detailed(ErrorKind::InvalidIndex, INDEX_LENGTH_OVERFLOW))?;
            let total_check = (FIXED_HEADER_BYTES as u64).checked_add(entries_len).and_then(|n| {
                n.checked_add(
                    // #[gamma::skip(expr.increment, tag = "equivalent", reason = "this unflushed branch holds all blocks in the 8192-byte buffer and a bounded cached directory; adding one to the trailer size cannot make its small total overflow u64, and the computed total is used only for that overflow check")]
                    TRAILER_BYTES as u64,
                )
            });
            if total_check.is_none() {
                return Err(Error::detailed(ErrorKind::InvalidIndex, INDEX_LENGTH_OVERFLOW));
            }
            if self.buf.remaining() >= dir_bytes.len() + TRAILER_BYTES {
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
                return Ok((layout, header_checksum));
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
            None => append_directory(&mut self.index, self.blocks_len, self.count, &mut hasher)?,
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
        Ok((layout, header_checksum))
    }
}

/// Write a complete persisted index (`header`, blocks, directory, and trailer)
/// through one uninitialized stack buffer.
///
/// Small indexes avoid heap allocations and zero-initialization overhead, and
/// hash in one AVX2 pass.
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
fn append_directory(index: &mut (impl Read + Write + Seek), blocks_len: u64, count: u64, hasher: &mut Xxh3) -> Result<u64, Error> {
    let blocks = count.div_ceil(BLOCK_RECORDS as u64);
    let read_len = usize::try_from(blocks_len.min(DIRECTORY_READ_BYTES as u64)).unwrap_or_default();
    let mut stored = vec![0; read_len];
    #[cfg(test)]
    DIRECTORY_READ_ALLOCATION.with(|allocation| allocation.set((stored.len(), stored.capacity())));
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
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;

    #[test]
    fn finalization_rejects_an_overflowing_document_extent() {
        EntryWriter::with_stack(io::Cursor::new(Vec::new()), |mut entries| {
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
        let error = append_directory(&mut index, (BLOCK_HEADER_BYTES - 1) as u64, 1, &mut Xxh3::new()).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert!(error.to_string().contains(INDEX_TRUNCATED));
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
            let positions = (0..records).map(|record| (record << 33, record + 1)).collect::<Vec<_>>();
            let header = encode_header(1, [0; HASH_BYTES], FormatOptions::CSV, Limits::DEFAULT, records);

            let streamed = EntryWriter::with_stack(io::Cursor::new(Vec::new()), |mut writer| {
                for &(offset, line) in &positions {
                    writer.push(offset, line).expect("push");
                }
                assert_eq!(writer.count(), records);
                writer.finish(&header).expect("finish").into_inner()
            });

            let mut whole = Vec::new();
            let stored = positions.iter().copied().collect::<Positions>();
            save_index_to(&mut whole, &header, &stored).expect("write");
            assert_eq!(streamed, whole, "{records} records");
        }
    }

    #[test]
    fn a_record_past_the_largest_count_is_rejected() {
        EntryWriter::with_stack(io::Cursor::new(Vec::new()), |mut writer| {
            writer.count = u64::MAX;
            let error = writer.push(0, 1).expect_err("the count would overflow");
            assert!(error.to_string().contains(TOO_MANY_RECORDS), "{error}");
        });
    }
}
