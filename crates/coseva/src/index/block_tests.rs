// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use coseva_unsafe::buf::WriteBuf;

use super::*;

#[test]
fn headers_preserve_each_byte_of_large_offsets_and_lines() {
    let bytes = [1, 2, 3, 4, 5, 6, 7, 8, 17, 18, 19, 20, 21, 22, 23, 24, 0x43];
    let header = BlockHeader::decode(&bytes).unwrap();
    assert_eq!(header.offset, 0x0807_0605_0403_0201);
    assert_eq!(header.line, 0x1817_1615_1413_1211);
    assert_eq!(header.widths, Widths::new(u64::MAX, Some(u64::MAX)));
    assert_eq!(header.encode(), bytes);

    let mut invalid = bytes;
    invalid[16] = 0x50;
    assert_eq!(BlockHeader::decode(&invalid).unwrap_err().kind(), ErrorKind::InvalidIndex);
}

#[test]
fn both_block_encoders_preserve_width_boundaries_and_nonfinal_maxima() {
    let spans = [
        (0, 1),
        (255, 1),
        (256, 2),
        (65_535, 2),
        (65_536, 4),
        (u64::from(u32::MAX), 4),
        (u64::from(u32::MAX) + 1, 8),
    ];
    for (offset_span, offset_width) in spans {
        for line in core::iter::once(None).chain(spans.map(Some)) {
            let base_offset = 0x0807_0605_0403_0201;
            let base_line = 0x1817_1615_1413_1211;
            let (line_deltas, line_width) = match line {
                None => ([1, 2], 0),
                Some((span, width)) => ([span, 0], width),
            };
            let positions = [
                (base_offset, base_line),
                (base_offset + offset_span, base_line + line_deltas[0]),
                (base_offset, base_line + line_deltas[1]),
            ];
            let mut expected = Vec::new();
            for (offset_delta, line_delta) in [offset_span, 0].into_iter().zip(line_deltas) {
                expected.extend_from_slice(&offset_delta.to_le_bytes()[..offset_width]);
                expected.extend_from_slice(&line_delta.to_le_bytes()[..line_width]);
            }
            let mut pending = PendingBlock::new();
            for (offset, line) in positions {
                assert!(!pending.push(offset, line));
            }
            let mut entries = vec![0xAA];
            let header = pending.encode(&mut entries);
            assert_eq!(pending.len(), 0);
            assert_eq!(header.widths.offset(), offset_width);
            assert_eq!(header.widths.line(), line_width);
            assert_eq!(&entries[1..], expected);
            assert_eq!(header.records(&expected).collect::<Vec<_>>(), positions);

            for (offset, line) in positions {
                pending.push(offset, line);
            }
            let mut out = WriteBuf::<2048>::new();
            out.push(0xAA);
            assert_eq!(pending.encode_into(&mut out), BLOCK_HEADER_BYTES + expected.len());
            assert_eq!(pending.len(), 0);
            let mut stored = vec![0xAA];
            stored.extend_from_slice(&header.encode());
            stored.extend_from_slice(&expected);
            assert_eq!(out.as_slice(), stored);
        }
    }
}

#[test]
fn full_plain_blocks_write_all_four_offset_widths_without_losing_the_prefix() {
    for step in [1, 256, 65_536, 1u64 << 32] {
        let offsets = core::array::from_fn(|i| 0x0807_0605_0403_0201 + i as u64 * step);
        let mut pending = PendingBlock::new();
        for (i, offset) in offsets.iter().copied().enumerate() {
            assert_eq!(pending.push(offset, 13 + i as u64), i == 63);
        }
        let mut entries = Vec::new();
        let header = pending.encode(&mut entries);
        let mut out = WriteBuf::<2048>::new();
        out.extend_from_slice(b"prefix");
        let written = encode_plain_block_into(&offsets, 13, &mut out);
        assert_eq!(written, BLOCK_HEADER_BYTES + entries.len());
        let mut expected = b"prefix".to_vec();
        expected.extend_from_slice(&header.encode());
        expected.extend_from_slice(&entries);
        assert_eq!(out.as_slice(), expected);
        assert_eq!(
            header.records(&entries).collect::<Vec<_>>(),
            offsets
                .into_iter()
                .enumerate()
                .map(|(i, offset)| (offset, 13 + i as u64))
                .collect::<Vec<_>>()
        );
    }
}

#[cfg(any(test, feature = "parallel"))]
#[test]
fn partially_filled_blocks_stitch_only_available_positions_and_discard_stale_entries() {
    let positions = (0..70).map(|record| (100 + record * 300, 9 + record * 2)).collect::<Vec<_>>();
    let mut pending = PendingBlock::new();
    pending.push(7, 3);
    assert_eq!(pending.extend_slice(&positions), 63);
    let expected = core::iter::once((7, 3)).chain(positions[..63].iter().copied()).collect::<Vec<_>>();
    assert_eq!(pending.positions().collect::<Vec<_>>(), expected);
    let mut encoded = Vec::new();
    let header = pending.encode(&mut encoded);
    assert_eq!(header.records(&encoded).collect::<Vec<_>>(), expected);
    assert_eq!(pending.extend_slice(&positions[63..]), 7);
    assert_eq!(pending.positions().collect::<Vec<_>>(), positions[63..]);
    pending.clear();
    pending.push(999, 44);
    assert_eq!(pending.positions().collect::<Vec<_>>(), [(999, 44)]);
    encoded.clear();
    let header = pending.encode(&mut encoded);
    assert_eq!(header.records(&encoded).collect::<Vec<_>>(), [(999, 44)]);
}

#[test]
fn incomplete_width_reads_do_not_use_a_partial_integer() {
    let bytes = 0x0807_0605_0403_0201u64.to_le_bytes();
    for (code, width) in [(0, 1), (1, 2), (2, 4), (3, 8)] {
        for len in 0..width {
            assert_eq!(read_width(&bytes[..len], code), 0);
        }
        assert_eq!(
            read_width(&bytes, code),
            u64::from_le_bytes(core::array::from_fn(|i| if i < width { bytes[i] } else { 0 }))
        );
    }
}

#[test]
fn plain_encoding_matches_pending_encoding_at_exact_delta_width_limits() {
    for span in [255u64, 65_535, u64::from(u32::MAX)] {
        let offsets = core::array::from_fn(|i| 19 + if i == BLOCK_RECORDS - 1 { span } else { i as u64 });
        let mut pending = PendingBlock::new();
        for (i, offset) in offsets.iter().copied().enumerate() {
            pending.push(offset, i as u64 + 7);
        }
        let mut encoded = WriteBuf::<2048>::new();
        let written = pending.encode_into(&mut encoded);
        let mut plain = WriteBuf::<2048>::new();
        assert_eq!(encode_plain_block_into(&offsets, 7, &mut plain), written);
        assert_eq!(plain.as_slice(), encoded.as_slice());
        let bytes: &[u8; BLOCK_HEADER_BYTES] = plain.as_slice()[..BLOCK_HEADER_BYTES].try_into().unwrap();
        let header = BlockHeader::decode(bytes).unwrap();
        assert_eq!(
            header.records(&plain.as_slice()[BLOCK_HEADER_BYTES..]).collect::<Vec<_>>(),
            offsets
                .into_iter()
                .enumerate()
                .map(|(i, offset)| (offset, 7 + i as u64))
                .collect::<Vec<_>>()
        );
    }
}
