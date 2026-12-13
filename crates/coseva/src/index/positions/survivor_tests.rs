// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::array;

use super::*;
#[test]
fn initial_position_tables_reserve_sufficient_capacity_without_regrowth() {
    for (records, blocks, bytes) in [(0, 0, 0), (1, 1, 1), (63, 1, 63), (64, 1, 64), (65, 2, 65), (128, 2, 128)] {
        let mut builder = PositionsBuilder::with_capacity(records, bytes);
        let initial_blocks = builder.positions.blocks.capacity();
        let initial_entries = builder.positions.entries.capacity();
        assert!(initial_blocks >= blocks, "reserved blocks {initial_blocks} < {blocks}");
        assert!(initial_entries >= bytes, "reserved entry bytes {initial_entries} < {bytes}");
        for record in 0..records {
            builder.push(record as u64 * 2, record as u64 + 1);
        }
        builder.flush();
        assert_eq!(builder.positions.blocks.capacity(), initial_blocks, "block table should not grow");
        assert_eq!(builder.positions.entries.capacity(), initial_entries, "entry table should not grow");
        assert_eq!(builder.finish().len(), records);
    }
}

#[test]
fn direct_plain_blocks_match_incremental_packing_at_exact_width_limits() {
    let mut direct = PositionsBuilder::with_capacity(0, 0);
    let mut expected = Vec::new();
    for (block, span) in [255u64, 65_535, u64::from(u32::MAX)].into_iter().enumerate() {
        let base = (block as u64) << 40;
        let first_line = 11 + block as u64 * BLOCK_RECORDS as u64;
        let offsets = array::from_fn(|i| base + if i == BLOCK_RECORDS - 1 { span } else { i as u64 });
        direct.push_plain_block(&offsets, first_line);
        expected.extend(offsets.into_iter().enumerate().map(|(i, offset)| (offset, first_line + i as u64)));
    }
    let direct = direct.finish();
    assert_eq!(direct, expected.iter().copied().collect());
    for (record, position) in expected.into_iter().enumerate() {
        assert_eq!(direct.get(record), Some(position));
    }
}

#[cfg(any(test, feature = "parallel"))]
#[test]
fn stitching_multiple_packed_blocks_accounts_for_their_exact_entry_bytes() {
    let source = (0..BLOCK_RECORDS * 3)
        .map(|record| (record as u64 * 70_000, record as u64 * 300 + 1))
        .collect::<Positions>();
    let expected_bytes = source.blocks().map(|(_, entries)| entries.len()).sum::<usize>();
    assert_eq!(source.entry_bytes(), expected_bytes);
    let mut builder = PositionsBuilder::with_capacity(0, 0);
    assert!(builder.extend_from(&source, 0..3));
    assert_eq!(builder.whole_blocks().entry_bytes(), expected_bytes);
    assert_eq!(builder.finish(), source);
}
