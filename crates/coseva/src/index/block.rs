// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::iter;

use super::*;

#[cfg(test)]
#[path = "block_tests.rs"]
mod survivor_tests;

/// Records per block of stored positions.
pub(super) const BLOCK_RECORDS: usize = 64;
/// Byte size of a stored block header: base offset, base line, then widths.
pub(super) const BLOCK_HEADER_BYTES: usize = 17;
/// Bytes of one block-directory entry: where the block begins.
pub(super) const DIRECTORY_ENTRY_BYTES: usize = 8;
/// Most bytes one stored entry can take: an 8-byte offset and 8-byte line.
pub(super) const MAX_ENTRY_BYTES: usize = 16;

/// Byte widths that each entry after the first in a block stores.
///
/// The low two bits pick the width of the offset delta: 1, 2, 4, or 8 bytes.
/// Bits four to six pick the width of the line delta. Zero means the record
/// begins on the line predicted by its ordinal in the block and stores no
/// line delta. Values 1 to 4 mean 1, 2, 4, or 8 bytes. Every other bit is
/// zero.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Widths(u8);

impl Widths {
    pub(super) fn new(offset_span: u64, line_span: Option<u64>) -> Self {
        let line = line_span.map_or(0, |span| width_code(span) + 1);
        Self(width_code(offset_span) | (line << 4))
    }

    #[inline]
    pub(super) fn decode(byte: u8) -> Result<Self, Error> {
        if byte & 0x0C != 0 || byte >> 4 > 4 {
            return Err(Error::detailed(ErrorKind::InvalidIndex, INDEX_BLOCK_WIDTHS_INVALID));
        }
        Ok(Self(byte))
    }

    pub(super) const fn offset(self) -> usize {
        1 << (self.0 & 0x03)
    }

    pub(super) const fn line(self) -> usize {
        match self.0 >> 4 {
            0 => 0,
            code => 1 << (code - 1),
        }
    }

    /// Bytes each stored entry takes.
    pub(super) const fn entry(self) -> usize {
        self.offset() + self.line()
    }
}

/// Bytes each entry takes in a block of `record_len`-byte records that each
/// begin one line after the last.
pub(super) fn entry_bytes_for(record_len: u64) -> usize {
    Widths::new(record_len.saturating_mul(BLOCK_RECORDS as u64 - 1), None).entry()
}

/// Where `record` falls within its block.
pub(super) fn block_ordinal(record: u64) -> usize {
    usize::try_from(record % BLOCK_RECORDS as u64).unwrap_or_default()
}

/// The code for the narrowest of 1, 2, 4 and 8 bytes that holds `span`.
const fn width_code(span: u64) -> u8 {
    match span {
        0..=0xFF => 0,
        0x100..=0xFFFF => 1,
        0x1_0000..=0xFFFF_FFFF => 2,
        _ => 3,
    }
}

/// Reads a little-endian unsigned integer from the front of `bytes`. Width
/// `code` picks 1, 2, 4, or 8 bytes, or zero if `bytes` is shorter.
fn read_width(bytes: &[u8], code: u8) -> u64 {
    match code {
        0 => bytes.first().copied().map_or(0, u64::from),
        1 => bytes.first_chunk().map_or(0, |word| u64::from(u16::from_le_bytes(*word))),
        2 => bytes.first_chunk().map_or(0, |word| u64::from(u32::from_le_bytes(*word))),
        _ => bytes.first_chunk().map_or(0, |word| u64::from_le_bytes(*word)),
    }
}

/// Store each of `offsets` as its `WIDTH`-byte delta from `base`.
pub(super) fn store_offsets<const WIDTH: usize>(stored: &mut Vec<u8>, offsets: &[u64], base: u64) {
    // #[gamma::skip(literal.int_increment, reason = "a zero secondary width never reads or subtracts the secondary base")]
    let unused_line_base = 0;
    coseva_unsafe::bytes::append_le_delta_pairs(stored, offsets, base, WIDTH, &[], unused_line_base, 0);
}

/// The first position of a block, and the widths of every entry after it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct BlockHeader {
    pub(super) offset: u64,
    pub(super) line: u64,
    pub(super) widths: Widths,
}

impl BlockHeader {
    pub(super) fn encode(self) -> [u8; BLOCK_HEADER_BYTES] {
        // #[gamma::skip(literal.int_increment, reason = "both u64 fields and the widths byte overwrite the entire array")]
        let mut encoded = [0; BLOCK_HEADER_BYTES];
        encoded[..8].copy_from_slice(&self.offset.to_le_bytes());
        encoded[8..16].copy_from_slice(&self.line.to_le_bytes());
        encoded[16] = self.widths.0;
        encoded
    }

    #[inline]
    pub(super) fn decode(encoded: &[u8; BLOCK_HEADER_BYTES]) -> Result<Self, Error> {
        let offset = u64::from_le_bytes([
            encoded[0], encoded[1], encoded[2], encoded[3], encoded[4], encoded[5], encoded[6], encoded[7],
        ]);
        let line = u64::from_le_bytes([
            encoded[8],
            encoded[9],
            encoded[10],
            encoded[11],
            encoded[12],
            encoded[13],
            encoded[14],
            encoded[15],
        ]);
        Ok(Self {
            offset,
            line,
            widths: Widths::decode(encoded[16])?,
        })
    }

    /// Computes the position of the record `ordinal` places after the first
    /// record in the block from its stored entry.
    ///
    /// This method round-trips deltas from in-memory packing and permits
    /// wrapping. Call `checked_entry` for untrusted index bytes.
    pub(super) fn entry(self, ordinal: usize, encoded: &[u8]) -> (u64, u64) {
        let (offset, line) = self.deltas(ordinal, encoded);
        (self.offset.wrapping_add(offset), self.line.wrapping_add(line))
    }

    pub(super) fn checked_entry(self, ordinal: usize, encoded: &[u8]) -> Option<(u64, u64)> {
        let (offset, line) = self.deltas(ordinal, encoded);
        Some((self.offset.checked_add(offset)?, self.line.checked_add(line)?))
    }

    fn deltas(self, ordinal: usize, encoded: &[u8]) -> (u64, u64) {
        let Widths(code) = self.widths;
        let offset = read_width(encoded, code & 0x03);
        let line = match code >> 4 {
            0 => ordinal as u64,
            line => read_width(encoded.get(self.widths.offset()..).unwrap_or_default(), line - 1),
        };
        (offset, line)
    }

    /// Every position of the block whose later entries are `entries`.
    pub(super) fn records(self, entries: &[u8]) -> impl Iterator<Item = (u64, u64)> + '_ {
        let later = entries
            .chunks_exact(self.widths.entry())
            .enumerate()
            .map(move |(ordinal, encoded)| self.entry(ordinal + 1, encoded));
        iter::once((self.offset, self.line)).chain(later)
    }
}

/// Positions waiting to be stored as one block.
pub(super) struct PendingBlock {
    offsets: [u64; BLOCK_RECORDS],
    lines: [u64; BLOCK_RECORDS],
    len: usize,
}

#[cfg(test)]
std::thread_local! {
    static PENDING_POSITION_COPIES: core::cell::Cell<usize> = const {
        core::cell::Cell::new(0)
    };
}

#[cfg(test)]
pub(super) fn take_pending_position_copies() -> usize {
    PENDING_POSITION_COPIES.with(|count| count.replace(0))
}

impl PendingBlock {
    #[inline]
    pub(super) const fn new() -> Self {
        Self {
            offsets: [0; BLOCK_RECORDS],
            lines: [0; BLOCK_RECORDS],
            len: 0,
        }
    }

    pub(super) const fn len(&self) -> usize {
        self.len
    }

    #[cfg(any(test, feature = "parallel"))]
    pub(super) const fn clear(&mut self) {
        self.len = 0;
    }

    /// Add one position and return whether the block is now full.
    pub(super) fn push(&mut self, offset: u64, line: u64) -> bool {
        self.offsets[self.len] = offset;
        self.lines[self.len] = line;
        #[cfg(test)]
        PENDING_POSITION_COPIES.with(|count| count.set(count.get() + 1));
        self.len += 1;
        self.len == BLOCK_RECORDS
    }

    #[cfg(any(test, feature = "parallel"))]
    #[inline]
    // #[gamma::skip(fn_value.zero, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    pub(super) fn extend_slice(&mut self, edges: &[(u64, u64)]) -> usize {
        let space = BLOCK_RECORDS - self.len;
        // #[gamma::skip(expr.decrement, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        let take = space.min(edges.len());
        let start = self.len;
        let dst_off = &mut self.offsets[start..start + take];
        let dst_line = &mut self.lines[start..start + take];
        for i in 0..take {
            let (off, line) = edges[i];
            dst_off[i] = off;
            dst_line[i] = line;
        }
        self.len = start + take;
        // #[gamma::skip(expr.decrement, tag = "outofmem", reason = "written by cargo gamma suppress 2026-12-11")]
        take
    }

    #[cfg(any(test, feature = "parallel"))]
    pub(super) fn positions(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.offsets[..self.len].iter().copied().zip(self.lines[..self.len].iter().copied())
    }

    /// Append every entry after the first to `entries`, empty the block, and
    /// return the header that decodes them.
    ///
    /// The block must not be empty.
    pub(super) fn encode(&mut self, entries: &mut Vec<u8>) -> BlockHeader {
        let n = self.len;
        let (offsets, lines) = (&self.offsets[..n], &self.lines[..n]);
        let (offset, line) = (offsets[0], lines[0]);
        // #[gamma::skip(literal.int_increment, reason = "zero and one select the same minimum delta width")]
        let mut offset_span = 0u64;
        // #[gamma::skip(literal.int_increment, reason = "zero and one select the same minimum delta width")]
        let mut line_span = 0u64;
        let mut ordinal = true;
        // #[gamma::skip(literal.int_decrement, reason = "including the base adds only zero deltas and ordinal zero, leaving maxima and ordinal status unchanged")]
        for i in 1..n {
            let doff = offsets[i].wrapping_sub(offset);
            // #[gamma::skip(relational.gt_to_ge, reason = "assigning an equal maximum leaves the maximum unchanged")]
            if doff > offset_span {
                offset_span = doff;
            }
            let dline = lines[i].wrapping_sub(line);
            // #[gamma::skip(relational.gt_to_ge, reason = "assigning an equal maximum leaves the maximum unchanged")]
            if dline > line_span {
                line_span = dline;
            }
            ordinal &= dline == i as u64;
        }
        let widths = Widths::new(offset_span, (!ordinal).then_some(line_span));
        let (offsets, lines) = (&offsets[1..], &lines[1..]);
        match (ordinal, widths.offset()) {
            (true, 1) => store_offsets::<1>(entries, offsets, offset),
            (true, 2) => store_offsets::<2>(entries, offsets, offset),
            (true, 4) => store_offsets::<4>(entries, offsets, offset),
            (true, _) => store_offsets::<8>(entries, offsets, offset),
            (false, split) => coseva_unsafe::bytes::append_le_delta_pairs(entries, offsets, offset, split, lines, line, widths.line()),
        }
        self.len = 0;
        BlockHeader { offset, line, widths }
    }

    /// Encode this block (header + entries) directly into `out`, empty the
    /// block, and return the total bytes written.
    ///
    /// `out` must have at least `BLOCK_HEADER_BYTES + (BLOCK_RECORDS - 1) * MAX_ENTRY_BYTES`
    /// remaining bytes.
    pub(super) fn encode_into<const N: usize>(&mut self, out: &mut coseva_unsafe::buf::WriteBuf<N>) -> usize {
        let start_len = out.len();
        let n = self.len;
        let (offsets, lines) = (&self.offsets[..n], &self.lines[..n]);
        let (offset, line) = (offsets[0], lines[0]);
        // #[gamma::skip(literal.int_increment, reason = "zero and one select the same minimum delta width")]
        let mut offset_span = 0u64;
        // #[gamma::skip(literal.int_increment, reason = "zero and one select the same minimum delta width")]
        let mut line_span = 0u64;
        let mut ordinal = true;
        // #[gamma::skip(literal.int_decrement, reason = "including the base adds only zero deltas and ordinal zero, leaving maxima and ordinal status unchanged")]
        for i in 1..n {
            let doff = offsets[i].wrapping_sub(offset);
            // #[gamma::skip(relational.gt_to_ge, reason = "assigning an equal maximum leaves the maximum unchanged")]
            if doff > offset_span {
                offset_span = doff;
            }
            let dline = lines[i].wrapping_sub(line);
            // #[gamma::skip(relational.gt_to_ge, reason = "assigning an equal maximum leaves the maximum unchanged")]
            if dline > line_span {
                line_span = dline;
            }
            ordinal &= dline == i as u64;
        }
        let widths = Widths::new(offset_span, (!ordinal).then_some(line_span));
        let header = BlockHeader { offset, line, widths };
        out.extend_from_slice(&header.encode());
        let (rest_offsets, rest_lines) = (&offsets[1..], &lines[1..]);
        // #[gamma::skip(cond.always_false, reason = "ordinal widths have zero line bytes, so the general loop writes exactly the same offset deltas")]
        if ordinal {
            // #[gamma::skip(call_result.default, reason = "write_le_deltas returns unit; replacing only its result preserves its writes")]
            write_le_deltas(out, rest_offsets, offset, widths.offset());
        } else {
            let off_w = widths.offset();
            let line_w = widths.line();
            for (&next_off, &next_line) in rest_offsets.iter().zip(rest_lines.iter()) {
                let d_off = next_off.wrapping_sub(offset).to_le_bytes();
                out.extend_from_slice(&d_off[..off_w]);
                let d_line = next_line.wrapping_sub(line).to_le_bytes();
                out.extend_from_slice(&d_line[..line_w]);
            }
        }
        self.len = 0;
        out.len() - start_len
    }
}

/// Encode a full plain-line block directly into `out` and return the byte count.
///
/// The block holds `BLOCK_RECORDS` increasing offsets with ordinal lines.
pub(super) fn encode_plain_block_into<const N: usize>(
    offsets: &[u64; BLOCK_RECORDS],
    first_line: u64,
    out: &mut coseva_unsafe::buf::WriteBuf<N>,
) -> usize {
    let start_len = out.len();
    let base = offsets[0];
    let offset_span = offsets[BLOCK_RECORDS - 1].wrapping_sub(base);
    let widths = Widths::new(offset_span, None);
    let header = BlockHeader {
        offset: base,
        line: first_line,
        widths,
    };
    out.extend_from_slice(&header.encode());
    // #[gamma::skip(call_result.default, reason = "write_le_deltas returns unit; replacing only its result preserves its writes")]
    write_le_deltas(out, &offsets[1..], base, widths.offset());
    out.len() - start_len
}

#[inline]
fn write_le_deltas<const N: usize>(out: &mut coseva_unsafe::buf::WriteBuf<N>, offsets: &[u64], base: u64, width: usize) {
    match width {
        1 => {
            for &next in offsets {
                out.push(next.wrapping_sub(base).to_le_bytes()[0]);
            }
        }
        2 => {
            for &next in offsets {
                out.extend_from_slice(&next.wrapping_sub(base).to_le_bytes()[..2]);
            }
        }
        4 => {
            for &next in offsets {
                out.extend_from_slice(&next.wrapping_sub(base).to_le_bytes()[..4]);
            }
        }
        _ => {
            for &next in offsets {
                out.extend_from_slice(&next.wrapping_sub(base).to_le_bytes());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_entry_rejects_offset_and_line_overflow() {
        let header = BlockHeader {
            offset: u64::MAX - 1,
            line: u64::MAX - 1,
            widths: Widths::new(1, Some(1)),
        };
        assert_eq!(header.checked_entry(1, &[1, 1]), Some((u64::MAX, u64::MAX)));
        assert_eq!(header.checked_entry(1, &[2, 1]), None);
        assert_eq!(header.checked_entry(1, &[1, 2]), None);
    }

    fn round_trip(positions: &[(u64, u64)]) -> (BlockHeader, Vec<u8>) {
        let mut block = PendingBlock::new();
        for &(offset, line) in positions {
            block.push(offset, line);
        }
        let mut entries = Vec::new();
        let header = block.encode(&mut entries);
        assert_eq!(block.len(), 0, "encoding empties the block");
        assert_eq!(entries.len(), (positions.len() - 1) * header.widths.entry());
        let decoded = BlockHeader::decode(&header.encode()).expect("a stored header decodes");
        assert_eq!(decoded, header);
        assert_eq!(decoded.records(&entries).collect::<Vec<_>>(), positions, "positions {positions:?}");
        (header, entries)
    }

    #[test]
    fn a_block_stores_the_narrowest_widths_that_hold_its_deltas() {
        let ordinal = (0..64).map(|record| (2 * record, record + 1)).collect::<Vec<_>>();
        assert_eq!(round_trip(&ordinal).0.widths, Widths(0x00));

        let wide = (0..64).map(|record| (100 + 300 * record, 7 + record)).collect::<Vec<_>>();
        assert_eq!(round_trip(&wide).0.widths, Widths(0x01));

        // Quoted line feeds move every later record down a line.
        let multiline = (0..64).map(|record| (4 * record, 2 * record + 1)).collect::<Vec<_>>();
        assert_eq!(round_trip(&multiline).0.widths, Widths(0x10));

        // Records ended by a bare carriage return share a line.
        let shared = (0..64).map(|record| (record, 1)).collect::<Vec<_>>();
        assert_eq!(round_trip(&shared).0.widths, Widths(0x10));

        let huge = [(0, 1), (1 << 40, 1 << 20), (u64::MAX, u64::MAX)];
        assert_eq!(round_trip(&huge).0.widths, Widths(0x43));

        let single = [(u64::MAX, u64::MAX)];
        let (header, entries) = round_trip(&single);
        assert_eq!(entries, [] as [u8; 0]);
        assert_eq!(header.encode()[..16], [0xFF; 16]);
    }

    #[test]
    fn values_that_do_not_increase_still_round_trip() {
        round_trip(&[(10, 5), (3, 2), (10, 5), (0, 0)]);
        round_trip(&[(u64::MAX, 3), (0, u64::MAX), (1, 0)]);
    }

    #[test]
    fn widths_outside_the_encoding_are_rejected() {
        for byte in [0x04, 0x08, 0x0C, 0x50, 0x80, 0xFF] {
            let error = Widths::decode(byte).expect_err("an unused width bit");
            assert_eq!(error.kind(), ErrorKind::InvalidIndex);
            assert!(error.to_string().contains(INDEX_BLOCK_WIDTHS_INVALID), "{error}");
        }
        for (byte, offset, line) in [(0x00, 1, 0), (0x03, 8, 0), (0x12, 4, 1), (0x41, 2, 8)] {
            let widths = Widths::decode(byte).expect("a valid widths byte");
            assert_eq!((widths.offset(), widths.line()), (offset, line));
        }
    }

    #[test]
    fn entry_bytes_follow_the_offset_span_of_a_whole_block() {
        assert_eq!(entry_bytes_for(4), 1);
        assert_eq!(entry_bytes_for(5), 2);
        assert_eq!(entry_bytes_for(1_040), 2);
        assert_eq!(entry_bytes_for(1_041), 4);
        assert_eq!(entry_bytes_for(u64::MAX), 8);
    }
}
