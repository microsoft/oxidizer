// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(test)]
use core::cell::Cell;
use core::fmt;
use core::ops::Range;

use super::block::{self, BLOCK_RECORDS, BlockHeader, PendingBlock, Widths};
use super::index_scan::CheckedBlock;
#[cfg(test)]
mod survivor_tests;

#[cfg(test)]
std::thread_local! {
    static LAST_BUILDER_RESERVATION: Cell<Option<(usize, usize)>> = const {
        Cell::new(None)
    };
}

#[cfg(test)]
pub(super) fn take_builder_reservation() -> Option<(usize, usize)> {
    LAST_BUILDER_RESERVATION.take()
}

/// Record positions, stored in blocks of [`BLOCK_RECORDS`] records.
///
/// Each block keeps its first record's offset and line whole, and every later
/// record as deltas from them at the narrowest width that holds the block's
/// largest. A record's line is stored only when the block's records do not
/// each begin one line after the last. Short records without quoted line feeds
/// therefore cost about two bytes each rather than sixteen, and a lookup is
/// still constant time: the block is `record / BLOCK_RECORDS`, and the entry
/// sits at a fixed stride within it.
#[derive(Clone, Default, Eq, PartialEq)]
pub(super) struct Positions {
    len: usize,
    blocks: Vec<Block>,
    entries: Vec<u8>,
}

impl fmt::Debug for Positions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Positions")
            .field("len", &self.len)
            .field("blocks", &self.blocks.len())
            .field("entry_bytes", &self.entries.len())
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Block {
    header: BlockHeader,
    start: usize,
}

impl Positions {
    pub(super) const fn len(&self) -> usize {
        self.len
    }

    /// Byte offset and physical line of one record.
    pub(super) fn get(&self, record: usize) -> Option<(u64, u64)> {
        // #[gamma::skip(cond.always_false, relational.ge_to_gt, reason = "only the final block can be partial; an out-of-range record also misses either its block or its encoded entry below")]
        if record >= self.len {
            return None;
        }
        // #[gamma::skip(try.propagate_to_unwrap, reason = "the range guard and ceil(len / BLOCK_RECORDS) stored-block invariant guarantee this block exists")]
        let block = self.blocks.get(record / BLOCK_RECORDS)?;
        let ordinal = record % BLOCK_RECORDS;
        if ordinal == 0 {
            return Some((block.header.offset, block.header.line));
        }
        let width = block.header.widths.entry();
        let start = block.start + (ordinal - 1) * width;
        // #[gamma::skip(try.propagate_to_unwrap, reason = "in-range records have complete entries at their block's fixed validated stride")]
        let encoded = self.entries.get(start..start + width)?;
        Some(block.header.entry(ordinal, encoded))
    }

    /// Every block's header and stored entries, in record order.
    pub(super) fn blocks(&self) -> impl Iterator<Item = (BlockHeader, &[u8])> {
        self.stored(0..self.blocks.len())
    }

    /// The header and stored entries of each block in `blocks`.
    fn stored(&self, blocks: Range<usize>) -> impl Iterator<Item = (BlockHeader, &[u8])> {
        let ends = self
            .blocks
            .get(blocks.start + 1..)
            .unwrap_or_default()
            .iter()
            .map(|block| block.start)
            .chain([self.entries.len()]);
        self.blocks.get(blocks).unwrap_or_default().iter().zip(ends).map(|(block, end)| {
            let entries = self.entries.get(block.start..end).unwrap_or_default();
            (block.header, entries)
        })
    }

    /// Bytes the stored entries take, not counting block headers.
    #[cfg(any(test, feature = "parallel"))]
    pub(super) fn entry_bytes(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn iter(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.blocks().flat_map(|(header, entries)| header.records(entries))
    }

    /// Whether the tables hold no capacity beyond what they store.
    #[cfg(test)]
    pub(super) fn is_tight(&self) -> bool {
        self.blocks.capacity() == self.blocks.len() && self.entries.capacity() == self.entries.len()
    }
}

#[cfg(test)]
impl FromIterator<(u64, u64)> for Positions {
    fn from_iter<I: IntoIterator<Item = (u64, u64)>>(iter: I) -> Self {
        let mut builder = PositionsBuilder::with_capacity(0, 0);
        for (offset, line) in iter {
            builder.push(offset, line);
        }
        builder.finish()
    }
}

/// Collects positions in record order into [`Positions`].
pub(super) struct PositionsBuilder {
    positions: Positions,
    pending: PendingBlock,
}

impl PositionsBuilder {
    /// A builder whose tables hold `records` records whose entries take
    /// `entry_bytes` in all before they grow.
    pub(super) fn with_capacity(records: usize, entry_bytes: usize) -> Self {
        let builder = Self {
            positions: Positions {
                len: 0,
                blocks: Vec::with_capacity(records.div_ceil(BLOCK_RECORDS)),
                entries: Vec::with_capacity(entry_bytes),
            },
            pending: PendingBlock::new(),
        };
        #[cfg(test)]
        LAST_BUILDER_RESERVATION.set(Some((builder.positions.blocks.capacity(), builder.positions.entries.capacity())));
        builder
    }

    #[cfg(any(test, feature = "parallel"))]
    pub(super) const fn len(&self) -> usize {
        self.positions.len + self.pending.len()
    }

    pub(super) fn push(&mut self, offset: u64, line: u64) {
        if self.pending.push(offset, line) {
            self.flush();
        }
    }

    #[cfg(any(test, feature = "parallel"))]
    #[inline]
    pub(super) fn extend_edges(&mut self, mut edges: &[(u64, u64)]) {
        // #[gamma::skip(cond.negate, unary.remove_not, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        while !edges.is_empty() {
            let taken = self.pending.extend_slice(edges);
            // #[gamma::skip(stmt.delete_assign, tag = "outofmem", reason = "written by cargo gamma suppress 2026-12-11")]
            edges = &edges[taken..];
            if self.pending.len() == BLOCK_RECORDS {
                self.flush();
            }
        }
    }

    pub(super) const fn is_block_aligned(&self) -> bool {
        self.pending.len() == 0
    }

    /// Encode a full plain-line block directly without staging in [`PendingBlock`].
    ///
    /// Callers must ensure the builder is block-aligned
    /// ([`Self::is_block_aligned`]), that `offsets` is strictly increasing, and
    /// that each record starts on the next physical line (`first_line + ordinal`).
    #[inline]
    pub(super) fn push_plain_block(&mut self, offsets: &[u64; BLOCK_RECORDS], first_line: u64) {
        debug_assert_eq!(self.pending.len(), 0, "push_plain_block requires a block-aligned builder");
        debug_assert!(
            offsets[BLOCK_RECORDS - 1] >= offsets[0],
            "push_plain_block requires non-decreasing offsets"
        );
        let base = offsets[0];
        let offset_span = offsets[BLOCK_RECORDS - 1] - base;
        let widths = Widths::new(offset_span, None);
        let start = self.positions.entries.len();
        let rest = &offsets[1..];
        match widths.offset() {
            1 => block::store_offsets(&mut self.positions.entries, rest, base, coseva_unsafe::bytes::DeltaWidth::One),
            2 => block::store_offsets(&mut self.positions.entries, rest, base, coseva_unsafe::bytes::DeltaWidth::Two),
            4 => block::store_offsets(&mut self.positions.entries, rest, base, coseva_unsafe::bytes::DeltaWidth::Four),
            _ => block::store_offsets(&mut self.positions.entries, rest, base, coseva_unsafe::bytes::DeltaWidth::Eight),
        }
        self.positions.blocks.push(Block {
            header: BlockHeader {
                offset: base,
                line: first_line,
                widths,
            },
            start,
        });
        self.positions.len += BLOCK_RECORDS;
    }

    /// Append a validated block, preserving canonical packing for equality.
    ///
    /// Callers must ensure the builder is block-aligned and that every block
    /// before the final one contains [`BLOCK_RECORDS`] records; only the final
    /// block may be partial.
    #[inline]
    pub(super) fn append_checked(&mut self, block: CheckedBlock<'_>) {
        debug_assert_eq!(self.pending.len(), 0, "append_checked requires a block-aligned builder");
        debug_assert!(
            self.positions.len.is_multiple_of(BLOCK_RECORDS),
            "only the final appended block may be partial"
        );
        // #[gamma::skip(cond.always_true, reason = "repacking an already canonical validated block produces the same header and entries, only doing extra work")]
        if block.header().widths != block.canonical() {
            self.append_repacked(block.header(), block.entries());
            return;
        }
        let start = self.positions.entries.len();
        self.positions.entries.extend_from_slice(block.entries());
        self.positions.blocks.push(Block {
            header: block.header(),
            start,
        });
        self.positions.len += block.records();
    }

    #[cold]
    #[inline(never)]
    fn append_repacked(&mut self, header: BlockHeader, entries: &[u8]) {
        for (offset, line) in header.records(entries) {
            self.push(offset, line);
        }
    }

    fn flush(&mut self) {
        let records = self.pending.len();
        if records == 0 {
            return;
        }
        let start = self.positions.entries.len();
        let header = self.pending.encode(&mut self.positions.entries);
        self.positions.blocks.push(Block { header, start });
        self.positions.len += records;
    }

    /// Move the positions of a block not yet full onto `edges`.
    #[cfg(any(test, feature = "parallel"))]
    pub(super) fn drain_partial(&mut self, edges: &mut Vec<(u64, u64)>) {
        edges.extend(self.pending.positions());
        self.pending.clear();
    }

    /// Blocks stored so far, not counting one not yet full.
    #[cfg(any(test, feature = "parallel"))]
    pub(super) fn block_count(&self) -> usize {
        self.positions.blocks.len()
    }

    /// Keep only the first `blocks` blocks, dropping any block not yet full.
    ///
    /// Only for a builder whose stored blocks are all whole.
    #[cfg(any(test, feature = "parallel"))]
    pub(super) fn truncate(&mut self, blocks: usize) {
        self.pending.clear();
        if let Some(block) = self.positions.blocks.get(blocks) {
            self.positions.entries.truncate(block.start);
        }
        self.positions.blocks.truncate(blocks);
        self.positions.len = self.positions.blocks.len() * BLOCK_RECORDS;
    }

    /// Append the records of `other`'s whole blocks in `blocks`, reporting
    /// whether they were copied as stored.
    ///
    /// They are copied when this builder's records end on a block boundary,
    /// and decoded and pushed one by one otherwise.
    #[cfg(any(test, feature = "parallel"))]
    pub(super) fn extend_from(&mut self, other: &Positions, blocks: Range<usize>) -> bool {
        if self.pending.len() != 0 {
            for (header, entries) in other.stored(blocks) {
                for (offset, line) in header.records(entries) {
                    self.push(offset, line);
                }
            }
            // #[gamma::skip(return_value.default, reason = "the default bool is exactly the existing false return")]
            return false;
        }
        let stored = other.blocks.get(blocks.clone()).unwrap_or_default();
        let Some(first) = stored.first().map(|block| block.start) else {
            return true;
        };
        let end = other.blocks.get(blocks.end).map_or(other.entries.len(), |block| block.start);
        let base = self.positions.entries.len();
        self.positions
            .entries
            .extend_from_slice(other.entries.get(first..end).unwrap_or_default());
        self.positions.blocks.extend(stored.iter().map(|block| Block {
            header: block.header,
            start: block.start - first + base,
        }));
        self.positions.len += stored.len() * BLOCK_RECORDS;
        true
    }

    /// The positions collected so far, without the trailing block not yet full.
    #[cfg(any(test, feature = "parallel"))]
    pub(super) const fn whole_blocks(&self) -> &Positions {
        &self.positions
    }

    pub(super) fn finish(mut self) -> Positions {
        self.flush();
        // The positions outlive the build, so the slack the final doubling
        // left would be held for as long as they exist.
        self.positions.blocks.shrink_to_fit();
        self.positions.entries.shrink_to_fit();
        self.positions
    }
}

#[cfg(test)]
mod tests {
    use core::array;

    use super::*;
    #[test]
    fn plain_blocks_roundtrip_offsets_in_every_width_without_line_deltas() {
        for step in [1, 1 << 8, 1 << 16, 1_u64 << 32] {
            let offsets = array::from_fn(|index| 17 + index as u64 * step);
            let mut builder = PositionsBuilder::with_capacity(0, 0);
            builder.push_plain_block(&offsets, 37);
            let stored = builder.finish();
            let expected: Vec<_> = offsets
                .iter()
                .enumerate()
                .map(|(index, &offset)| (offset, 37 + index as u64))
                .collect();
            assert_eq!(stored.iter().collect::<Vec<_>>(), expected);
            for (index, &position) in expected.iter().enumerate() {
                assert_eq!(stored.get(index), Some(position));
            }
        }
    }

    fn positions(records: u64) -> Vec<(u64, u64)> {
        (0..records).map(|record| (record * record, 1 + record + record / 3)).collect()
    }

    #[test]
    fn validated_overwide_blocks_are_repacked_to_the_canonical_representation() {
        let header = BlockHeader {
            offset: 100,
            line: 3,
            widths: Widths::new(u64::from(u32::MAX), Some(u64::from(u32::MAX))),
        };
        let mut entries = Vec::new();
        for (offset, line) in [(2_u32, 1_u32), (5, 2), (9, 3)] {
            entries.extend_from_slice(&offset.to_le_bytes());
            entries.extend_from_slice(&line.to_le_bytes());
        }
        let mut builder = PositionsBuilder::with_capacity(0, 0);
        let block = crate::index::index_scan::check_block(header, &entries, 4, 110, &mut None).expect("valid overwide block");
        builder.append_checked(block);
        let expected = [(100, 3), (102, 4), (105, 5), (109, 6)].into_iter().collect::<Positions>();
        assert_eq!(builder.finish(), expected);
    }

    #[test]
    fn every_record_reads_back_across_block_boundaries() {
        for records in [0, 1, 2, 63, 64, 65, 127, 128, 129, 1_000] {
            let expected = positions(records);
            let stored = expected.iter().copied().collect::<Positions>();
            assert_eq!(stored.len(), expected.len());
            assert_eq!(stored.blocks().count(), expected.len().div_ceil(BLOCK_RECORDS));
            assert!(stored.is_tight());
            for (record, &position) in expected.iter().enumerate() {
                assert_eq!(stored.get(record), Some(position), "record {record} of {records}");
            }
            assert_eq!(stored.get(expected.len()), None);
            assert_eq!(stored.iter().collect::<Vec<_>>(), expected);
        }
    }

    #[cfg(any(test, feature = "parallel"))]
    #[test]
    fn whole_blocks_are_copied_only_onto_a_block_boundary() {
        let expected = positions(300);
        let source = expected.iter().copied().collect::<Positions>();

        let mut aligned = PositionsBuilder::with_capacity(0, 0);
        for &(offset, line) in &expected[..64] {
            aligned.push(offset, line);
        }
        assert!(aligned.extend_from(&source, 1..4));
        assert!(aligned.extend_from(&source, 4..4));
        for &(offset, line) in &expected[256..] {
            aligned.push(offset, line);
        }
        assert_eq!(aligned.finish(), source);

        let mut misaligned = PositionsBuilder::with_capacity(0, 0);
        misaligned.push(1, 1);
        assert!(!misaligned.extend_from(&source, 0..2));
        let misaligned = misaligned.finish();
        let mut shifted = vec![(1, 1)];
        shifted.extend_from_slice(&expected[..128]);
        assert_eq!(misaligned, shifted.into_iter().collect());
    }

    #[cfg(any(test, feature = "parallel"))]
    #[test]
    fn truncating_drops_later_blocks_and_the_block_not_yet_full() {
        let expected = positions(150);
        let mut builder = PositionsBuilder::with_capacity(0, 0);
        for &(offset, line) in &expected {
            builder.push(offset, line);
        }
        assert_eq!((builder.len(), builder.block_count()), (150, 2));
        let mut tail = Vec::new();
        builder.drain_partial(&mut tail);
        assert_eq!(tail, expected[128..]);
        assert_eq!(builder.len(), 128);

        builder.push(7, 7);
        builder.truncate(1);
        assert_eq!((builder.len(), builder.block_count()), (64, 1));
        assert_eq!(builder.finish(), expected[..64].iter().copied().collect::<Positions>());
    }

    #[test]
    fn positions_debug_summarizes_without_dumping_entries() {
        let positions: Positions = (0..130_u64).map(|i| (i * 10, i + 1)).collect();
        let debug = format!("{positions:?}");
        assert!(debug.contains("Positions"), "{debug}");
        assert!(debug.contains("len: 130"), "{debug}");
        assert!(debug.contains("blocks: 3"), "{debug}");
        assert!(debug.contains("entry_bytes:"), "{debug}");
    }
}
