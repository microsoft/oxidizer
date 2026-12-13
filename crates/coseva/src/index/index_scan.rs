// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(test)]
use core::cell::Cell;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{self, BufRead, Read};

use coseva_unsafe::bytes;
use xxhash_rust::xxh3::Xxh3;

use super::block::{BLOCK_HEADER_BYTES, BLOCK_RECORDS, BlockHeader, DIRECTORY_ENTRY_BYTES, MAX_ENTRY_BYTES, Widths};
use super::format::{
    CHECKSUM_BYTES, FIXED_HEADER_BYTES, HASH_BYTES, INDEX_DIRECTORY_MISMATCH, IndexHeader, LOCATION_TABLE_LENGTH_MISMATCH, Layout,
    RECORD_OFFSETS_NOT_INCREASING, check_entry, check_first_entry, check_trailer, decode_header, hash_bytes, index_read_error,
    read_index_exact, widen,
};
use crate::{Error, ErrorKind};

#[cfg(test)]
mod survivor_tests;

const DIRECTORY_CACHE_BYTES: usize = 64 << 10;
const INLINE_DIRECTORY_CACHE_ENTRIES: usize = 32;
const STACK_READ_BUF_BYTES: usize = 1536;
const DIR_HASH_BUF_ENTRIES: usize = 64;

#[cfg(test)]
std::thread_local! {
    static FALLBACK_ENTRIES: Cell<usize> = const { Cell::new(0) };
    static DIRECTORY_STORAGE: Cell<(usize, usize)> =
        const { Cell::new((0, 0)) };
    static DIGEST_READ_REQUESTS: Cell<usize> = const { Cell::new(0) };
    static DIRECTORY_SCRATCH_READS: Cell<(usize, usize)> =
        const { Cell::new((0, 0)) };
}

struct KeyedDirHash {
    key: [u8; 16],
    expected: Xxh3,
    buf: [u8; DIR_HASH_BUF_ENTRIES * DIRECTORY_ENTRY_BYTES],
    len: usize,
}

impl KeyedDirHash {
    fn new() -> Self {
        Self::with_state(&RandomState::new())
    }

    fn with_state(state: &impl BuildHasher) -> Self {
        let mut h0 = state.build_hasher();
        h0.write_u64(0);
        let mut h1 = state.build_hasher();
        h1.write_u64(1);
        // #[gamma::skip(literal.int_increment, reason = "the two copied u64 hashes overwrite the complete key")]
        let mut key = [0u8; 16];
        key[..8].copy_from_slice(&h0.finish().to_le_bytes());
        key[8..].copy_from_slice(&h1.finish().to_le_bytes());
        let mut expected = Xxh3::new();
        expected.update(&key);
        Self {
            key,
            expected,
            // #[gamma::skip(literal.int_increment, reason = "push overwrites every hashed entry; finalization hashes only the initialized len-entry prefix")]
            buf: [0; DIR_HASH_BUF_ENTRIES * DIRECTORY_ENTRY_BYTES],
            len: 0,
        }
    }

    #[inline]
    fn push(&mut self, position: u64) {
        let start = self.len * DIRECTORY_ENTRY_BYTES;
        self.buf[start..start + DIRECTORY_ENTRY_BYTES].copy_from_slice(&position.to_le_bytes());
        self.len += 1;
        if self.len == DIR_HASH_BUF_ENTRIES {
            self.expected.update(&self.buf);
            self.len = 0;
        }
    }

    fn finish_expected(&mut self) -> u128 {
        self.expected.update(&self.buf[..self.len * DIRECTORY_ENTRY_BYTES]);
        self.expected.digest128()
    }

    fn stored_hasher(&self) -> Xxh3 {
        let mut stored = Xxh3::new();
        stored.update(&self.key);
        stored
    }
}

/// Fixed-size stack-buffered reader that avoids a heap `BufReader` allocation
/// and stays below the 2 KiB bulk-copy performance cutoff observed on some
/// x86-64 `memcpy` implementations (see `benches/byte_record.rs`).
pub(super) struct StackBufReader<R> {
    inner: R,
    buf: [u8; STACK_READ_BUF_BYTES],
    pos: usize,
    filled: usize,
}

impl<R> StackBufReader<R> {
    #[inline]
    pub(super) const fn new(inner: R) -> Self {
        Self {
            inner,
            buf: [0; STACK_READ_BUF_BYTES],
            pos: 0,
            filled: 0,
        }
    }
}

impl<R: Read> Read for StackBufReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let available = self.fill_buf()?;
        let n = buf.len().min(available.len());
        buf[..n].copy_from_slice(&available[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl<R: Read> BufRead for StackBufReader<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.pos >= self.filled {
            self.pos = 0;
            self.filled = 0;
            self.filled = self.inner.read(&mut self.buf)?;
        }
        Ok(&self.buf[self.pos..self.filled])
    }

    fn consume(&mut self, amount: usize) {
        self.pos = (self.pos + amount).min(self.filled);
    }
}

/// Hash buffered body bytes once, without consuming the prefetched trailer.
struct DigestReader<R> {
    inner: R,
    hasher: Option<Xxh3>,
    oneshot: Option<[u8; HASH_BYTES]>,
    /// Body bytes not yet read from `inner` and submitted to the digest.
    remaining: u64,
    /// Body bytes already hashed into the digest that callers have not yet
    /// consumed; trailer reads require both `remaining` and `pending` to be zero.
    pending: usize,
}

impl<R> DigestReader<R> {
    fn digest(&self) -> [u8; HASH_BYTES] {
        if let Some(digest) = self.oneshot {
            digest
        } else if let Some(hasher) = &self.hasher {
            hasher.digest128().to_le_bytes()
        } else {
            hash_bytes(&[])
        }
    }
}

impl<R: BufRead> Read for DigestReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        #[cfg(test)]
        DIGEST_READ_REQUESTS.set(DIGEST_READ_REQUESTS.get() + 1);
        if buf.is_empty() {
            return Ok(0);
        }
        let available = self.fill_buf()?;
        let count = buf.len().min(available.len());
        buf[..count].copy_from_slice(&available[..count]);
        self.consume(count);
        Ok(count)
    }
}

impl<R: BufRead> BufRead for DigestReader<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.remaining == 0 && self.pending == 0 {
            return Ok(&[]);
        }
        let available = self.inner.fill_buf()?;
        if self.pending == 0 {
            let count = usize::try_from(self.remaining).map_or(available.len(), |remaining| remaining.min(available.len()));
            if {
                // #[gamma::skip(logical.and_remove_right, tag = "equivalent", reason = "a stored one-shot digest implies remaining is zero; pending zero was checked above, so fill_buf already returned")]
                self.hasher.is_none() && self.oneshot.is_none()
            } && widen(count) == self.remaining
            {
                self.oneshot = Some(hash_bytes(&available[..count]));
            } else {
                self.hasher.get_or_insert_with(Xxh3::new).update(&available[..count]);
            }
            self.pending = count;
            self.remaining -= widen(count);
        }
        Ok(&available[..self.pending])
    }

    fn consume(&mut self, amount: usize) {
        self.inner.consume(amount);
        self.pending -= amount;
    }
}

/// A validated index block whose header, packed entries, record count, and
/// canonical widths were verified together by [`IndexScan`].
#[derive(Clone, Copy, Debug)]
pub(super) struct CheckedBlock<'a> {
    header: BlockHeader,
    entries: &'a [u8],
    records: usize,
    canonical: Widths,
}

impl<'a> CheckedBlock<'a> {
    #[inline]
    pub(super) const fn header(self) -> BlockHeader {
        self.header
    }

    #[inline]
    pub(super) const fn entries(self) -> &'a [u8] {
        self.entries
    }

    #[inline]
    pub(super) const fn records(self) -> usize {
        self.records
    }

    #[inline]
    pub(super) const fn canonical(self) -> Widths {
        self.canonical
    }
}

/// Scans and validates a stored index in one sequential pass.
///
/// The pass reads the header, checks every stored position in order, verifies
/// the block directory, and compares the trailer checksums.
///
/// The eager loader keeps the visited positions, and the lazy reader discards
/// them. Both accept the exact same indexes.
pub(super) struct IndexScan<R> {
    reader: DigestReader<R>,
    header: IndexHeader,
    header_checksum: [u8; CHECKSUM_BYTES],
    layout: Layout,
}

impl<R: BufRead> IndexScan<R> {
    /// Read and decode the header at the start of `reader`, which holds a
    /// `file_len`-byte index.
    ///
    /// # Errors
    ///
    /// Returns an I/O error, or [`ErrorKind::InvalidIndex`] for a header or
    /// length that no index has.
    pub(super) fn begin(reader: R, file_len: u64) -> Result<Self, Error> {
        let mut reader = reader;
        let mut stored = [u8::default(); FIXED_HEADER_BYTES];
        read_index_exact(&mut reader, &mut stored)?;
        let header = decode_header(&stored)?;
        let layout = Layout::of(header.count, file_len)?;
        Ok(Self {
            reader: DigestReader {
                inner: reader,
                hasher: None,
                oneshot: None,
                remaining: layout.entries_len,
                pending: 0,
            },
            header,
            header_checksum: hash_bytes(&stored),
            layout,
        })
    }

    pub(super) const fn header(&self) -> &IndexHeader {
        &self.header
    }

    /// The hash of the header bytes, which identifies them exactly.
    pub(super) const fn header_checksum(&self) -> [u8; CHECKSUM_BYTES] {
        self.header_checksum
    }

    pub(super) const fn layout(&self) -> Layout {
        self.layout
    }

    /// Inspect every position in order.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if reading fails. Returns [`ErrorKind::InvalidIndex`]
    /// if positions are out of order, blocks do not fill their length, or the
    /// directory misses a block start.
    pub(super) fn verify_positions(&mut self) -> Result<(), Error> {
        self.checked_blocks(|_| {})
    }
}

#[inline(always)]
#[expect(clippy::inline_always, reason = "avoid a large fallible callback ABI for each packed block")]
pub(super) fn check_block<'a>(
    header: BlockHeader,
    entries: &'a [u8],
    records: usize,
    source_len: u64,
    previous: &mut Option<(u64, u64)>,
) -> Result<CheckedBlock<'a>, Error> {
    let (previous_offset, previous_line) = previous.unzip();
    check_entry(header.offset, header.line, source_len, previous_offset, previous_line)?;
    if header.widths.line() == 0 {
        let delta = match header.widths.offset() {
            1 => increasing_deltas::<1>(entries)?,
            2 => increasing_deltas::<2>(entries)?,
            4 => increasing_deltas::<4>(entries)?,
            _ => increasing_deltas::<8>(entries)?,
        };
        let last = (
            header.offset.checked_add(delta).ok_or_else(position_overflow)?,
            header.line.checked_add(widen(records - 1)).ok_or_else(position_overflow)?,
        );
        check_first_entry(last.0, last.1, source_len)?;
        *previous = Some(last);
        return Ok(CheckedBlock {
            header,
            entries,
            records,
            canonical: Widths::new(delta, None),
        });
    }

    // Strict-subset fast path: every pair here has strictly increasing offset
    // and line deltas, so `line_delta == records - 1` holds if and only if
    // every record advances by one line (making ordinal-line normalization
    // exact). EOF is not a valid record start even when the fast path matches.
    // Wider widths, valid equal-line adjacent records, and errors fall through
    // to the permissive per-entry check below, which accepts valid equal-line
    // blocks and reports exact errors.
    if let Some((off_delta, line_delta)) = check_multiline_deltas(header.widths.offset(), header.widths.line(), entries)
        && let Some(last_offset) = header.offset.checked_add(off_delta)
        && let Some(last_line) = header.line.checked_add(line_delta)
        && last_offset < source_len
    {
        let ordinal_lines = line_delta == widen(records - 1);
        *previous = Some((last_offset, last_line));
        return Ok(CheckedBlock {
            header,
            entries,
            records,
            canonical: Widths::new(off_delta, (!ordinal_lines).then_some(line_delta)),
        });
    }

    let mut last = (header.offset, header.line);
    let mut ordinal_lines = true;
    for (index, encoded) in entries.chunks_exact(header.widths.entry()).enumerate() {
        #[cfg(test)]
        FALLBACK_ENTRIES.set(FALLBACK_ENTRIES.get() + 1);
        let ordinal = index + 1;
        let (offset, line) = header.checked_entry(ordinal, encoded).ok_or_else(position_overflow)?;
        check_entry(offset, line, source_len, Some(last.0), Some(last.1))?;
        last = (offset, line);
        ordinal_lines &= line - header.line == ordinal as u64;
    }
    *previous = Some(last);
    let canonical = Widths::new(last.0 - header.offset, (!ordinal_lines).then_some(last.1 - header.line));
    Ok(CheckedBlock {
        header,
        entries,
        records,
        canonical,
    })
}

#[inline]
fn check_multiline_deltas(off_w: usize, line_w: usize, entries: &[u8]) -> Option<(u64, u64)> {
    match (off_w, line_w) {
        (1, 1) => check_multiline_pairs::<1, 1>(entries),
        (2, 1) => check_multiline_pairs::<2, 1>(entries),
        (2, 2) => check_multiline_pairs::<2, 2>(entries),
        (4, 1) => check_multiline_pairs::<4, 1>(entries),
        (4, 2) => check_multiline_pairs::<4, 2>(entries),
        (4, 4) => check_multiline_pairs::<4, 4>(entries),
        _ => None,
    }
}

#[inline]
fn read_le_const<const W: usize>(bytes: &[u8]) -> u64 {
    // The pair fast paths instantiate only widths 1, 2 and 4; zero extension
    // avoids a separate, unreachable eight-byte decoding arm.
    let mut word = [0; 8];
    word[..W].copy_from_slice(&bytes[..W]);
    u64::from_le_bytes(word)
}

#[inline]
fn check_multiline_pairs<const OFF: usize, const LINE: usize>(entries: &[u8]) -> Option<(u64, u64)> {
    let stride = OFF + LINE;
    let mut prev_off = 0_u64;
    let mut prev_line = 0_u64;
    for chunk in entries.chunks_exact(stride) {
        // #[gamma::skip(range.exclusive_to_inclusive, reason = "LINE is positive, so an extra byte is in bounds; read_le_const consumes only the first OFF bytes")]
        let off = read_le_const::<OFF>(&chunk[..OFF]);
        let line = read_le_const::<LINE>(&chunk[OFF..]);
        if off <= prev_off || line <= prev_line {
            return None;
        }
        prev_off = off;
        prev_line = line;
    }
    Some((prev_off, prev_line))
}

#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "keep packed delta validation and its error result inside the block check"
)]
fn increasing_deltas<const WIDTH: usize>(deltas: &[u8]) -> Result<u64, Error> {
    if deltas.is_empty() {
        return Ok(0);
    }
    if deltas[..WIDTH].iter().any(|&byte| byte != 0) && bytes::increasing_le::<WIDTH>(deltas) {
        let mut last = [0; 8];
        last[..WIDTH].copy_from_slice(&deltas[deltas.len() - WIDTH..]);
        Ok(u64::from_le_bytes(last))
    } else {
        Err(Error::detailed(ErrorKind::InvalidIndex, RECORD_OFFSETS_NOT_INCREASING))
    }
}

fn position_overflow() -> Error {
    Error::detailed(ErrorKind::InvalidIndex, "record position overflows")
}

impl<R: BufRead> IndexScan<R> {
    /// Compare the trailer checksums against all bytes read.
    ///
    /// A successful [`Self::verify_positions`] or [`Self::checked_blocks`] call
    /// must consume the entire body before `finish` is invoked.
    ///
    /// # Errors
    ///
    /// Returns an I/O error, or [`ErrorKind::InvalidIndex`] when body bytes
    /// remain unconsumed or a trailer checksum does not match.
    pub(super) fn finish(self) -> Result<(), Error> {
        if self.reader.remaining != 0 || self.reader.pending != 0 {
            return Err(Error::detailed(ErrorKind::InvalidIndex, LOCATION_TABLE_LENGTH_MISMATCH));
        }

        let entries_digest = self.reader.digest();
        let mut reader = self.reader.inner;
        check_trailer(&mut reader, self.header_checksum, entries_digest)
    }

    /// Fill `output` from the index and hash the read bytes.
    fn read(&mut self, output: &mut [u8]) -> Result<(), Error> {
        read_index_exact(&mut self.reader, output)?;
        Ok(())
    }

    /// Read the blocks, then the directory.
    pub(super) fn checked_blocks(&mut self, visit: impl FnMut(CheckedBlock<'_>)) -> Result<(), Error> {
        // #[gamma::skip(expr.increment, tag = "equivalent", reason = "the 65536-byte budget is divisible by the eight-byte directory entry size; adding one admits no extra entry")]
        self.checked_blocks_with_cache(DIRECTORY_CACHE_BYTES, visit)
    }

    fn checked_blocks_with_cache(&mut self, directory_cache_bytes: usize, visit: impl FnMut(CheckedBlock<'_>)) -> Result<(), Error> {
        self.checked_blocks_with_cache_as::<usize>(directory_cache_bytes, visit)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "keep buffer borrowing, block validation, and directory checks in one pass"
    )]
    fn checked_blocks_with_cache_as<Count: TryFrom<u64>>(
        &mut self,
        directory_cache_bytes: usize,
        mut visit: impl FnMut(CheckedBlock<'_>),
    ) -> Result<(), Error>
    where
        usize: From<Count>,
    {
        #[expect(clippy::large_enum_variant, reason = "inline array avoids a heap allocation for small indexes")]
        enum DirectoryStrategy {
            Inline {
                buf: [u64; INLINE_DIRECTORY_CACHE_ENTRIES],
                len: usize,
            },
            Heap(Vec<u64>),
            // Large directories use a keyed digest instead of unbounded storage.
            Hashed(KeyedDirHash),
        }

        impl DirectoryStrategy {
            #[inline]
            fn push(&mut self, value: u64) {
                match self {
                    Self::Inline { buf, len } => {
                        buf[*len] = value;
                        *len += 1;
                    }
                    Self::Heap(vec) => vec.push(value),
                    Self::Hashed(hasher) => hasher.push(value),
                }
            }
        }

        #[expect(
            clippy::large_enum_variant,
            reason = "inline digest avoids a heap allocation when verifying large directories"
        )]
        enum DirectoryVerifier<'a> {
            Cached { entries: &'a [u64], ordinal: usize },
            Hashed { expected: u128, stored: Xxh3 },
        }

        impl DirectoryVerifier<'_> {
            fn verify_batch(&mut self, batch_bytes: &[u8]) -> Result<(), Error> {
                match self {
                    Self::Cached { entries, ordinal } => {
                        let stored = batch_bytes.as_chunks::<DIRECTORY_ENTRY_BYTES>().0;
                        for &start in stored {
                            if u64::from_le_bytes(start) != entries[*ordinal] {
                                return Err(Error::detailed(ErrorKind::InvalidIndex, INDEX_DIRECTORY_MISMATCH));
                            }
                            *ordinal += 1;
                        }
                    }
                    Self::Hashed { stored, .. } => stored.update(batch_bytes),
                }
                Ok(())
            }

            fn finish(self) -> Result<(), Error> {
                if let Self::Hashed { expected, stored } = self
                    && stored.digest128() != expected
                {
                    return Err(Error::detailed(ErrorKind::InvalidIndex, INDEX_DIRECTORY_MISMATCH));
                }
                Ok(())
            }
        }

        let mismatch = || Error::detailed(ErrorKind::InvalidIndex, LOCATION_TABLE_LENGTH_MISMATCH);
        let count = self.header.count;
        let source_len = self.header.source_len;
        let mut previous = None;
        let blocks = count.div_ceil(BLOCK_RECORDS as u64);
        let mut directory = usize::try_from(blocks)
            .ok()
            .filter(|&count| count <= directory_cache_bytes / DIRECTORY_ENTRY_BYTES)
            .map_or_else(
                || DirectoryStrategy::Hashed(KeyedDirHash::new()),
                |count| {
                    if count <= INLINE_DIRECTORY_CACHE_ENTRIES {
                        DirectoryStrategy::Inline {
                            // #[gamma::skip(literal.int_increment, reason = "push overwrites every element in the len-entry prefix exposed by as_slice")]
                            buf: [0; INLINE_DIRECTORY_CACHE_ENTRIES],
                            len: 0,
                        }
                    } else {
                        DirectoryStrategy::Heap(Vec::with_capacity(count))
                    }
                },
            );
        let mut position: u64 = 0;
        let mut bytes = [u8::default(); BLOCK_HEADER_BYTES + (BLOCK_RECORDS - 1) * MAX_ENTRY_BYTES];
        let mut block: u64 = 0;
        while block < blocks {
            let mut cursor = 0;
            loop {
                let available = match self.reader.fill_buf() {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    result => result.map_err(index_read_error)?,
                };
                while block < blocks {
                    let tail = &available[cursor..];
                    let Some(stored) = tail.first_chunk::<BLOCK_HEADER_BYTES>() else {
                        // #[gamma::skip(loop.break_to_continue, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                        break;
                    };
                    let block_start = position;
                    let header = BlockHeader::decode(stored).map_err(|error| block_corruption_error(block, block_start, &error))?;
                    let remaining = count - block * BLOCK_RECORDS as u64;
                    let records = Count::try_from(remaining).map_or(BLOCK_RECORDS, |remaining| usize::from(remaining).min(BLOCK_RECORDS));
                    let block_len = BLOCK_HEADER_BYTES + (records - 1) * header.widths.entry();
                    let Some(block_bytes) = tail.get(..block_len) else {
                        // #[gamma::skip(loop.break_to_continue, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                        break;
                    };
                    directory.push(position);
                    // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "validated Layout leaves directory and fixed-overhead headroom beyond blocks_len; a block adds at most 1025 bytes, and fewer than 128 blocks cannot approach u64::MAX")]
                    position = position.checked_add(widen(block_len)).ok_or_else(mismatch)?;
                    if position > self.layout.blocks_len {
                        return Err(mismatch());
                    }
                    let entries = &block_bytes[BLOCK_HEADER_BYTES..];
                    let checked = check_block(header, entries, records, source_len, &mut previous)
                        .map_err(|error| block_corruption_error(block, block_start, &error))?;
                    visit(checked);
                    cursor += block_len;
                    block += 1;
                }
                // #[gamma::skip(loop.break_to_continue, loop.delete_break, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                break;
            }
            // #[gamma::skip(cond.always_true, literal.int_increment, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            if cursor != 0 {
                self.reader.consume(cursor);
                continue;
            }
            let block_start = position;
            directory.push(position);
            let remaining = count - block * BLOCK_RECORDS as u64;
            let records = Count::try_from(remaining).map_or(BLOCK_RECORDS, |remaining| usize::from(remaining).min(BLOCK_RECORDS));
            let header = {
                // #[gamma::skip(literal.int_increment, reason = "either header-sized scratch slot fits; decoding copies the header before the subsequent entry read reuses scratch bytes")]
                let stored = &mut bytes.as_chunks_mut::<BLOCK_HEADER_BYTES>().0[0];
                read_index_exact(&mut self.reader, stored)?;
                BlockHeader::decode(stored).map_err(|error| block_corruption_error(block, block_start, &error))?
            };
            let block_len = BLOCK_HEADER_BYTES + (records - 1) * header.widths.entry();
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "validated Layout leaves directory and fixed-overhead headroom beyond blocks_len; a block adds at most 1025 bytes, and fewer than 128 blocks cannot approach u64::MAX")]
            position = position.checked_add(widen(block_len)).ok_or_else(mismatch)?;
            if position > self.layout.blocks_len {
                return Err(mismatch());
            }
            read_index_exact(&mut self.reader, &mut bytes[BLOCK_HEADER_BYTES..block_len])?;
            let entries = &bytes[BLOCK_HEADER_BYTES..block_len];
            let checked = check_block(header, entries, records, source_len, &mut previous)
                .map_err(|error| block_corruption_error(block, block_start, &error))?;
            visit(checked);
            block += 1;
        }

        if position != self.layout.blocks_len {
            return Err(mismatch());
        }
        #[cfg(test)]
        DIRECTORY_STORAGE.set(match &directory {
            DirectoryStrategy::Inline { len, .. } => (0, *len),
            DirectoryStrategy::Heap(entries) => (entries.capacity(), entries.len()),
            DirectoryStrategy::Hashed(_) => (0, 0),
        });
        let mut verifier = match &mut directory {
            DirectoryStrategy::Inline { buf, len } => DirectoryVerifier::Cached {
                entries: &buf[..*len],
                ordinal: 0,
            },
            DirectoryStrategy::Heap(entries) => DirectoryVerifier::Cached {
                entries: entries.as_slice(),
                ordinal: 0,
            },
            DirectoryStrategy::Hashed(hasher) => DirectoryVerifier::Hashed {
                stored: hasher.stored_hasher(),
                expected: hasher.finish_expected(),
            },
        };
        let mut remaining = blocks;
        let batch = bytes.len() / DIRECTORY_ENTRY_BYTES;
        while remaining != 0 {
            let mut consumed = 0;
            loop {
                let available = match self.reader.fill_buf() {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    result => result.map_err(index_read_error)?,
                };
                let avail_count = Count::try_from(remaining).map_or(available.len() / DIRECTORY_ENTRY_BYTES, |remaining| {
                    usize::from(remaining).min(available.len() / DIRECTORY_ENTRY_BYTES)
                });
                // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "with zero entries the slices, chunk loops and hash update are empty; consumed and remaining are unchanged and there is no I/O")]
                if avail_count != 0 {
                    let byte_len = avail_count * DIRECTORY_ENTRY_BYTES;
                    verifier.verify_batch(&available[..byte_len])?;
                    consumed = byte_len;
                    remaining -= widen(avail_count);
                }
                break;
            }
            // #[gamma::skip(cond.always_true, literal.int_increment, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            if consumed != 0 {
                self.reader.consume(consumed);
                continue;
            }
            let count = Count::try_from(remaining).map_or(batch, |remaining| usize::from(remaining).min(batch));
            let chunk = &mut bytes[..count * DIRECTORY_ENTRY_BYTES];
            #[cfg(test)]
            {
                let (calls, largest) = DIRECTORY_SCRATCH_READS.get();
                DIRECTORY_SCRATCH_READS.set((calls + 1, largest.max(chunk.len())));
            }
            self.read(chunk)?;
            verifier.verify_batch(chunk)?;
            remaining -= widen(count);
        }
        verifier.finish()
    }
}

#[cold]
#[inline(never)]
fn block_corruption_error(block: u64, offset: u64, error: &Error) -> Error {
    Error::detailed(error.kind(), format!("index block {block} at offset {offset}: {error}"))
}

#[cfg(test)]
mod tests {
    use std::io::{BufReader, Cursor};

    use super::super::{CsvIndex, IndexOptions};
    use super::*;

    struct InterruptOnce<R> {
        inner: R,
        interrupted: bool,
    }

    impl<R: Read> Read for InterruptOnce<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.inner.read(buf)
        }
    }

    impl<R: BufRead> BufRead for InterruptOnce<R> {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            if !self.interrupted {
                self.interrupted = true;
                return Err(io::ErrorKind::Interrupted.into());
            }
            self.inner.fill_buf()
        }

        fn consume(&mut self, amount: usize) {
            self.inner.consume(amount);
        }
    }

    type TestScan = IndexScan<InterruptOnce<BufReader<Cursor<Vec<u8>>>>>;

    fn stored_index() -> Vec<u8> {
        let index = CsvIndex::build(b"first\nsecond\nthird\n", IndexOptions::default()).expect("build index");
        let mut bytes = Vec::new();
        index.save_to(&mut bytes).expect("encode index");
        bytes
    }

    fn scan(bytes: Vec<u8>, capacity: usize) -> TestScan {
        let len = bytes.len() as u64;
        IndexScan::begin(
            InterruptOnce {
                inner: BufReader::with_capacity(capacity, Cursor::new(bytes)),
                interrupted: false,
            },
            len,
        )
        .expect("read index header")
    }

    #[test]
    fn cached_and_hashed_directories_validate_buffered_and_streamed_blocks() {
        let bytes = stored_index();
        let original = scan(bytes.clone(), 4096);
        let directory = FIXED_HEADER_BYTES + usize::try_from(original.layout.blocks_len).expect("small block table");
        for capacity in [1, BLOCK_HEADER_BYTES + 1, 4096] {
            for cache_bytes in [0, DIRECTORY_CACHE_BYTES] {
                for corruption in 0..4 {
                    let mut bytes = bytes.clone();
                    match corruption {
                        1 => {
                            bytes[FIXED_HEADER_BYTES + BLOCK_HEADER_BYTES - 1] = 0x01;
                        }
                        2 => bytes.insert(directory, 0),
                        3 => bytes[directory] = 1,
                        _ => {}
                    }
                    let mut scan = scan(bytes, capacity);
                    let mut records = 0;
                    let result = scan.checked_blocks_with_cache(cache_bytes, |block| records += block.records());
                    assert!(scan.reader.inner.interrupted);
                    if corruption == 0 {
                        result.expect("valid blocks and directory");
                        assert_eq!(records, 3);
                        scan.finish().expect("matching checksums");
                    } else {
                        let error = result.expect_err("malformed position table");
                        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
                        let expected = if corruption == 3 {
                            INDEX_DIRECTORY_MISMATCH
                        } else {
                            LOCATION_TABLE_LENGTH_MISMATCH
                        };
                        assert_eq!(error.to_string(), expected);
                    }
                }
            }
        }
    }

    #[test]
    fn finishing_before_consuming_the_position_table_is_rejected() {
        let scan = scan(stored_index(), 4096);
        let error = scan.finish().expect_err("unread position table");
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert_eq!(error.to_string(), LOCATION_TABLE_LENGTH_MISMATCH);
    }

    #[test]
    fn ordinal_line_blocks_validate_wide_offsets_without_allocating_large_sources() {
        for delta in [2, u64::from(u8::MAX) + 1, u64::from(u16::MAX) + 1, u64::from(u32::MAX) + 1] {
            let header = BlockHeader {
                offset: 3,
                line: 1,
                widths: Widths::new(delta, None),
            };
            let width = header.widths.offset();
            let entries = [1_u64, delta]
                .into_iter()
                .flat_map(|offset| offset.to_le_bytes().into_iter().take(width))
                .collect::<Vec<_>>();
            let mut previous = None;
            let checked = check_block(header, &entries, 3, delta + 4, &mut previous).expect("increasing wide offsets");
            assert_eq!(checked.canonical(), header.widths);
            assert_eq!(previous, Some((delta + 3, 3)));
        }
    }

    #[test]
    fn buffered_digest_covers_only_the_body_with_small_and_prefetched_reads() {
        let body = b"packed block bytes and directory";
        let trailer = b"checksum trailer";
        let bytes = [body.as_slice(), trailer.as_slice()].concat();
        let mut expected = Xxh3::new();
        expected.update(body);
        for capacity in [1, 3, 8, 128] {
            for read_size in [1, 7, 64] {
                let mut reader = DigestReader {
                    inner: BufReader::with_capacity(capacity, bytes.as_slice()),
                    hasher: None,
                    oneshot: None,
                    remaining: body.len() as u64,
                    pending: 0,
                };
                let mut actual = Vec::new();
                let mut buffer = vec![0; read_size];
                loop {
                    let count = reader.read(&mut buffer).expect("body read");
                    if count == 0 {
                        break;
                    }
                    actual.extend_from_slice(&buffer[..count]);
                }
                assert_eq!(actual, body);
                assert_eq!(reader.digest(), expected.digest128().to_le_bytes());
                assert_eq!(reader.remaining, 0);
                assert_eq!(reader.pending, 0);
                let mut suffix = Vec::new();
                reader.inner.read_to_end(&mut suffix).expect("trailer read");
                assert_eq!(suffix, trailer);
            }
        }
    }

    #[test]
    fn buffered_digest_reports_a_truncated_body() {
        let mut reader = DigestReader {
            inner: BufReader::with_capacity(2, b"short".as_slice()),
            hasher: None,
            oneshot: None,
            remaining: 6,
            pending: 0,
        };
        assert_eq!(reader.read(&mut []).expect("empty read"), 0);
        let mut body = [0; 6];
        assert_eq!(
            reader.read_exact(&mut body).expect_err("missing body byte").kind(),
            io::ErrorKind::UnexpectedEof,
        );
        assert_eq!(reader.remaining, 1);
    }
}
