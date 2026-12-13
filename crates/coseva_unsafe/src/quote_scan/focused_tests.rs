// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::vec;
#[cfg(all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"))]
use core::cell::Cell;
use core::num::NonZeroUsize;
use core::ops::ControlFlow;

use super::{SegmentEnding, SegmentSummary, summarize_segment, summarize_segment_from_blocks};

#[test]
fn quote_free_block_boundaries_are_unquoted_record_endings() {
    let mut input = [b'a'; 192];
    for at in [0, 64, 128] {
        input[at] = b'\n';
    }
    let expected = reference_summary(&input, b'"', b'\n');
    assert_eq!(expected.unquoted, 3);
    assert_eq!(expected.first_unquoted.unwrap().after.get(), 1);
    assert_eq!(summarize_segment_from_blocks(&input, b'"', b'\n'), expected);
    assert_eq!(summarize_segment(&input, b'"', b'\n'), expected);
    let result = super::scan_portable(&input, b'"', b'\n', false, 0, |blocks, block| {
        assert_eq!(block.inside, 0, "quote-free bytes must all be outside quotes");
        ControlFlow::<(), _>::Continue(blocks + 1)
    });
    assert_eq!(result, ControlFlow::Continue((3, false)));
}

#[cfg(all(target_arch = "aarch64", target_endian = "little", target_feature = "neon"))]
#[test]
fn neon_newline_masks_do_not_classify_the_same_ending_twice() {
    let mut block = [b'a'; 64];
    block[0] = b'\n';
    block[17] = b'"';
    block[63] = b';';
    // `NEON_MASK_COMPARISONS` counts 16-byte `vceqq_u8` lane comparisons
    // (4 lanes per 64-byte block per needle). A `\n` ending reuses the ending
    // mask for line feeds (2 needles = 8 comparisons); any other ending
    // classifies quote, ending, and `\n` separately (3 needles = 12).
    const LANES_PER_BLOCK: usize = 4;
    for (ending, ending_mask, needles) in [(b'\n', 1, 2), (b';', 1_u64 << 63, 3)] {
        super::NEON_MASK_COMPARISONS.with(|count| count.set(0));
        assert_eq!(super::masks_neon(&block, b'"', ending), [1 << 17, ending_mask, 1]);
        assert_eq!(super::NEON_MASK_COMPARISONS.with(Cell::get), needles * LANES_PER_BLOCK);
    }
}

pub(super) fn reference_summary(input: &[u8], quote: u8, ending: u8) -> SegmentSummary {
    let mut summary = SegmentSummary::default();
    for (index, &byte) in input.iter().enumerate() {
        summary.flips ^= byte == quote;
        summary.line_feeds += u64::from(byte == b'\n');
        if byte == ending {
            summary.endings += 1;
            summary.unquoted += u64::from(!summary.flips);
            let first = if summary.flips {
                &mut summary.first_quoted
            } else {
                &mut summary.first_unquoted
            };
            first.get_or_insert(SegmentEnding {
                after: NonZeroUsize::MIN.saturating_add(index),
                line_feeds: summary.line_feeds,
            });
        }
    }
    summary
}

#[test]
fn summaries_use_absolute_offsets_and_inclusive_line_counts() {
    for (quote, ending) in [(b'"', b'\n'), (b'"', b'x'), (b'\'', b'|'), (0, b'\r'), (b'\n', b'|')] {
        for prefix in [0, 1, 31, 32, 63, 64, 65, 127, 128, 255] {
            let mut input = vec![b'a'; prefix];
            input.extend_from_slice(&[b'\n', quote, b'\n', ending, ending, quote, b'\n', ending, quote]);
            input.extend_from_slice(&[b'a'; 130]);
            input.extend_from_slice(&[ending, quote, ending]);
            for len in [prefix, prefix + 1, prefix + 4, prefix + 9, input.len()] {
                let input = &input[..len];
                let expected = reference_summary(input, quote, ending);
                assert_eq!(
                    summarize_segment_from_blocks(input, quote, ending),
                    expected,
                    "from_blocks prefix={prefix} len={len}"
                );
                assert_eq!(summarize_segment(input, quote, ending), expected);
            }
        }
    }
}

#[test]
fn summaries_distinguish_no_endings_quoted_only_and_unquoted_only() {
    for input in [b"".as_slice(), b"plain", b"\"unterminated", b"\"\n\n\"", b"\n\n", b"\"\n\"\n\"\n"] {
        let expected = reference_summary(input, b'"', b'\n');
        assert_eq!(summarize_segment_from_blocks(input, b'"', b'\n'), expected);
        assert_eq!(summarize_segment(input, b'"', b'\n'), expected);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[test]
fn summarize_segment_honors_scoped_avx2_override() {
    let mut input = vec![b'a'; 256];
    for (at, byte) in [(3, b'\n'), (64, b'"'), (90, b'\n'), (127, b'"'), (200, b'\n')] {
        input[at] = byte;
    }
    let expected = reference_summary(&input, b'"', b'\n');
    assert_eq!(summarize_segment(&input, b'"', b'\n'), expected);
    crate::test_support::without_avx2(|| {
        assert!(!super::avx2_clmul_available());
        assert_eq!(summarize_segment(&input, b'"', b'\n'), expected);
    });
}

#[test]
fn scan_propagates_visitor_breaks_from_full_blocks_and_padded_tails() {
    for len in [1, 63, 64, 65, 127, 128, 129] {
        for in_quotes in [false, true] {
            let mut input = vec![b'a'; len];
            input[0] = b'"';
            let blocks = len.div_ceil(super::QUOTE_BLOCK_BYTES);
            for stop in 0..blocks {
                let mut visited = vec![];
                let result = super::scan_portable(&input, b'"', b'\n', in_quotes, 7, |state, block| {
                    visited.push((block.start, block.len));
                    if visited.len() == stop + 1 {
                        ControlFlow::Break((state, block.start))
                    } else {
                        ControlFlow::Continue(state + 3)
                    }
                });
                assert_eq!(result, ControlFlow::Break((7 + stop * 3, stop * 64)));
                assert_eq!(visited.len(), stop + 1);
                assert_eq!(visited[stop], (stop * 64, (len - stop * 64).min(64)));
            }
        }
    }
}
