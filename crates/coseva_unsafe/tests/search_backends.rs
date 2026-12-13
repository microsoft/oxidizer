// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Search results across native and fallback backends.

use coseva_unsafe::search::{Literal, scan_skip_span};
use coseva_unsafe::test_support::without_x86_features;

#[test]
fn short_literals_match_across_vector_lanes_and_reject_false_candidates() {
    let needle = b"abcaabc";
    let run = || {
        for alignment in [0, 1, 15, 31] {
            for position in [0, 1, 31, 32, 33, 63, 64, 65, 95, 96, 97, 127, 128, 129, 191, 257] {
                for changed in 0..needle.len() {
                    let mut allocation = vec![b'x'; 512 + alignment];
                    let input = &mut allocation[alignment..];
                    if position >= needle.len() {
                        input[..needle.len()].copy_from_slice(needle);
                        input[changed] = b'?';
                    }
                    input[position..position + needle.len()].copy_from_slice(needle);
                    let expected = input.windows(needle.len()).position(|candidate| candidate == needle);
                    assert_eq!(expected, Some(position));
                    assert_eq!(
                        Literal::new(needle.as_slice()).find(input),
                        expected,
                        "alignment={alignment} position={position}"
                    );
                }
            }
        }
    };
    run();
    without_x86_features(u8::MAX, run);
}

#[test]
fn skipped_quote_free_spans_count_every_terminator_and_report_the_last_offset() {
    let run = || {
        for length in [31, 32, 33, 63, 64, 65, 127, 128, 129, 257] {
            let mut input = vec![b'x'; length];
            for position in [0, 15, 16, 31, 32, 63, 64, 95, 96, 127, 128, 256] {
                if position < length {
                    input[position] = b'\n';
                }
            }
            let ends: Vec<_> = input
                .iter()
                .enumerate()
                .filter_map(|(index, &byte)| (byte == b'\n').then_some(index))
                .collect();
            assert_eq!(scan_skip_span(&input, b'"', b'\n'), Some((ends.len(), ends.last().copied())));
            for position in [0, 15, 31, 32, 63, 64, length - 1] {
                if position < length {
                    let previous = input[position];
                    input[position] = b'"';
                    assert_eq!(scan_skip_span(&input, b'"', b'\n'), None, "length={length} position={position}");
                    input[position] = previous;
                }
            }
        }
    };
    run();
    without_x86_features(u8::MAX, run);
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    without_x86_features(coseva_unsafe::search::X86_FEAT_POPCNT, run);
}

#[cfg(feature = "benchmarking")]
#[test]
fn structural_block_counts_decrease_after_each_consumed_match() {
    use coseva_unsafe::search::StructuralBlocks;

    let mut input = vec![b'x'; 129];
    for (position, byte) in [(0, b','), (17, b'"'), (31, b'\n'), (32, b','), (63, b'"'), (64, b'\n'), (128, b',')] {
        input[position] = byte;
    }
    let expected: Vec<_> = input
        .iter()
        .enumerate()
        .filter_map(|(index, &byte)| (index >= 17 && b",\"\n".contains(&byte)).then_some((index, byte)))
        .collect();
    let mut found = Vec::new();
    for mut block in StructuralBlocks::resume(&input, b',', b'"', b'\n', 17) {
        let initial = block.count();
        let mut consumed = 0;
        while let Some(found_match) = block.next_match() {
            found.push(found_match);
            consumed += 1;
            assert_eq!(block.count(), initial - consumed);
        }
        assert_eq!(block.count(), 0);
        assert!(block.next_offset().is_none());
    }
    assert_eq!(found, expected);
}
