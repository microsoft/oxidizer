// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::vec;
use alloc::vec::Vec;
use core::cell::Cell;

use super::*;
use crate::test_support::without_x86_features;

#[test]
fn maximal_suffix_reads_each_transition_once_for_strictly_ordered_bytes() {
    for len in [8_u8, 16, 64] {
        let ascending: Vec<_> = (0..len).collect();
        let descending: Vec<_> = ascending.iter().rev().copied().collect();
        for (needle, reverse, position) in [
            (&ascending, false, ascending.len() - 1),
            (&ascending, true, 0),
            (&descending, false, 0),
            (&descending, true, descending.len() - 1),
        ] {
            SUFFIX_COMPARISONS.with(|count| count.set(0));
            assert_eq!(
                maximal_suffix(needle, reverse),
                (position, if position == 0 { needle.len() } else { 1 })
            );
            assert_eq!(SUFFIX_COMPARISONS.with(Cell::get), needle.len() - 1);
        }
    }
}

#[test]
fn swar_short_search_preserves_tail_lanes_and_rejects_borrowed_false_matches() {
    for len in 9..16 {
        let empty = vec![0; len];
        assert_eq!(find_short_swar::<1>(&empty, 255, 0, 0, 0), None);
        for at in 8..len {
            let mut input = empty.clone();
            input[at] = 255;
            assert_eq!(find_short_swar::<1>(&input, 255, 0, 0, 0), Some(at));
        }
    }
}

#[test]
fn maximal_suffix_bounds_work_after_a_long_periodic_prefix_changes_order() {
    for last in [0, 255] {
        let mut needle = b"ab".repeat(64);
        needle.push(last);
        for reverse in [false, true] {
            let ordered: Vec<_> = needle.iter().map(|&byte| if reverse { !byte } else { byte }).collect();
            let expected = (0..needle.len())
                .max_by(|&left, &right| ordered[left..].cmp(&ordered[right..]))
                .unwrap();
            SUFFIX_COMPARISONS.with(|count| count.set(0));
            assert_eq!(maximal_suffix(&needle, reverse).0, expected);
            assert!((1..=2 * needle.len()).contains(&SUFFIX_COMPARISONS.with(Cell::get)));
        }
    }
}

#[test]
fn literal_dispatch_preserves_single_word_scalar_and_wide_work_boundaries() {
    let base = b"ABCDEFGHIJKLMNOP";
    for width in [2, 3, 4, 5, 8, 9] {
        let needle = &base[..width];
        let literal = Literal::new(needle);
        for candidates in [1, 2, 15, 16, 17] {
            let input_len = width + candidates - 1;
            let mut input = vec![b'x'; input_len];
            assert_eq!(literal.find(&input), None, "absent width={width}, candidates={candidates}");

            let mut positions = vec![0, candidates - 1];
            if candidates > 2 {
                positions.push(candidates / 2);
            }
            for hit in positions {
                input.fill(b'x');
                // Place a decoy anchor byte before the real match when room exists.
                if hit > 0 {
                    input[hit - 1 + literal.anchor] = literal.anchor_byte;
                }
                input[hit..hit + width].copy_from_slice(needle);
                assert_eq!(literal.find(&input), Some(hit), "hit={hit}, width={width}, candidates={candidates}");
            }
        }
    }
}

#[test]
fn maximal_suffix_matches_lexicographic_suffix_order_and_its_least_period() {
    // Exhaustively check lengths 2..=9 across both ASCII (`b'a'`, `b'z'`) and
    // high-bit (`b'a'`, `0xff`) two-symbol alphabets so signed/unsigned byte
    // comparisons and all short Two-Way periods are covered in one oracle.
    for len in 2..=9 {
        let hi_bytes: &[u8] = if len == 9 { &[0xff] } else { &[b'z', 0xff] };
        for &hi in hi_bytes {
            for bits in 0..1_usize << len {
                let needle: Vec<_> = (0..len).map(|index| if bits & (1 << index) == 0 { b'a' } else { hi }).collect();
                for reverse in [false, true] {
                    let ordered: Vec<_> = needle.iter().map(|&byte| if reverse { !byte } else { byte }).collect();
                    let position = (0..len).max_by(|&left, &right| ordered[left..].cmp(&ordered[right..])).unwrap();
                    let suffix = &needle[position..];
                    let period = (1..=suffix.len())
                        .find(|&period| suffix[period..] == suffix[..suffix.len() - period])
                        .unwrap();
                    assert_eq!(
                        maximal_suffix(&needle, reverse),
                        (position, period),
                        "needle={needle:?}, reverse={reverse}"
                    );
                }
                if hi == 0xff && matches!(len, 2 | 3 | 7 | 8 | 9) {
                    let mut input: Vec<_> = needle.iter().rev().copied().collect();
                    input.extend_from_slice(&needle);
                    let expected = input.windows(len).position(|candidate| candidate == needle);
                    assert_eq!(
                        TwoWay::with_anchor(&needle, len - 1).find(&needle, &input),
                        expected,
                        "needle={needle:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn two_way_search_bounds_sparse_anchor_work_and_reuses_verified_periodic_overlap() {
    for len in [16, 32, 64] {
        // 1) Period-2 needle (`ab...`): corrupt offsets 0 and 2 so the first two
        //    aligned candidates fail in the left half after matching the right
        //    half; `memory` reuses the verified periodic overlap so total byte
        //    comparisons stay within `len + 2` (rather than re-reading `len`
        //    bytes per shift).
        let needle = b"ab".repeat(len / 2);
        let mut periodic = needle.clone();
        periodic[0] = b'x';
        periodic[2] = b'y';
        periodic.extend_from_slice(b"abab");
        periodic.extend_from_slice(&[b'x'; 32]);
        TWO_WAY_COMPARISONS.with(|comparisons| comparisons.set(0));
        assert_eq!(Literal::new(needle.as_slice()).find(&periodic), Some(4));
        assert!((1..=len + 2).contains(&TWO_WAY_COMPARISONS.with(Cell::get)), "periodic len={len}");

        // 2) Same periodic shape with the real match broken at `len + 3` and a
        //    near-miss tail at `2 * len + 1` to ensure absence does not falsely
        //    carry `memory` across a reset.
        let mut broken = periodic.clone();
        broken.resize(2 * len + 3, b'x');
        broken[len + 3] = b'x';
        broken[2 * len + 1..].copy_from_slice(b"ab");
        assert!(!broken.windows(len).any(|candidate| candidate == needle));
        assert_eq!(Literal::new(needle.as_slice()).find(&broken), None);

        // 3) Period-4 needle (`abcd...`): corrupt left-half bytes 2 and 6 so two
        //    consecutive period-4 shifts reuse `memory` and hit at offset 8
        //    within `len + 2` comparisons.
        let four = b"abcd".repeat(len / 4);
        let mut near = four.clone();
        near[2] = b'x';
        near[6] = b'y';
        near.extend_from_slice(b"abcdabcd");
        near.extend_from_slice(&[b'x'; 32]);
        TWO_WAY_COMPARISONS.with(|comparisons| comparisons.set(0));
        assert_eq!(Literal::new(four.as_slice()).find(&near), Some(8));
        assert!(
            (1..=len + 2).contains(&TWO_WAY_COMPARISONS.with(Cell::get)),
            "left mismatch len={len}"
        );

        // 4) Non-periodic needle (`xaaa...`) against all-`a` haystack: `short_period`
        //    is false, so each shift jumps by `max(crit_pos, len - crit_pos) + 1`
        //    and total comparisons stay within `absent.len()`.
        let mut nonperiodic = vec![b'a'; len];
        nonperiodic[0] = b'x';
        let absent = vec![b'a'; 2 * len - 1];
        let search = TwoWay::with_anchor(&nonperiodic, len - 1);
        TWO_WAY_COMPARISONS.with(|comparisons| comparisons.set(0));
        assert_eq!(search.find(&nonperiodic, &absent), None);
        assert!(
            (1..=absent.len()).contains(&TWO_WAY_COMPARISONS.with(Cell::get)),
            "long-period len={len}"
        );

        // 5) Sparse anchor: one decoy `b` at `len - 1` inside 512 `x` bytes
        //    before the real match at 512; `find1` skips the filler in SIMD so
        //    Two-Way compares only the decoy and real match (`< 1.5 * len`).
        let mut sparse = vec![b'x'; 512];
        sparse[len - 1] = b'b';
        sparse.extend_from_slice(&needle);
        TWO_WAY_COMPARISONS.with(|comparisons| comparisons.set(0));
        assert_eq!(Literal::new(needle.as_slice()).find(&sparse), Some(512));
        assert!(TWO_WAY_COMPARISONS.with(Cell::get) < len + len / 2, "sparse len={len}");
    }
}

#[test]
fn plain_scan_stops_reading_at_the_requested_record_budget_and_never_reads_past_eof() {
    let mut input = b"good\n".to_vec();
    input.extend_from_slice(&[b'x'; 32]);
    input.push(b'\n');
    for limit in [0, 1, 7, 8, 9] {
        let mut offsets = [u64::MAX; 4];
        PLAIN_SCAN_BYTES.with(|reads| reads.set(0));
        assert_eq!(scan_plain_record_starts_scalar(&input, 5, b'"', limit, &mut offsets), (0, 5));
        assert_eq!(offsets, [u64::MAX; 4]);
        assert!(PLAIN_SCAN_BYTES.with(Cell::get) <= limit + 1, "limit={limit}");
    }
    for start in [input.len(), input.len() + 1, usize::MAX] {
        let mut offsets = [u64::MAX; 4];
        PLAIN_SCAN_BYTES.with(|reads| reads.set(0));
        assert_eq!(scan_plain_record_starts(&input, start, b'"', 8, &mut offsets), (0, start));
        assert_eq!(offsets, [u64::MAX; 4]);
        assert_eq!(PLAIN_SCAN_BYTES.with(Cell::get), 0);
    }
}

#[test]
fn one_shot_search_avoids_factorization_after_a_first_match_or_an_exhausted_candidate() {
    let rare = (0_u8..=255).min_by_key(|&byte| BYTE_RANK[usize::from(byte)]).unwrap();
    let common = (0_u8..=255).max_by_key(|&byte| BYTE_RANK[usize::from(byte)]).unwrap();
    for len in [8, 9, 16, 31, 64] {
        let mut needle = vec![common; len];
        needle[len - 1] = rare;
        let mut input = vec![common; 64];
        input.extend_from_slice(&needle);
        LITERAL_WORK.with(|work| work.set((0, 0)));
        assert_eq!(find_literal(&needle, &input), Some(64));
        assert_eq!(LITERAL_WORK.with(|work| work.get().1), 0);
        let mut absent = needle.clone();
        absent[0] = rare;
        LITERAL_WORK.with(|work| work.set((0, 0)));
        assert_eq!(find_literal(&needle, &absent), None);
        assert_eq!(LITERAL_WORK.with(|work| work.get().1), 0);
    }
}

#[test]
fn wide_literal_search_checks_the_last_candidate_after_a_penultimate_near_hit() {
    for len in [8, 9, 16, 31, 32, 64] {
        let mut needle = vec![b'#'; len];
        needle[len - 2..].fill(b'!');
        for prefix in [16, 64, 128] {
            let mut input = vec![b'x'; prefix];
            input.extend_from_slice(&needle);
            assert_eq!(find_literal(&needle, &input), Some(prefix));
            assert_eq!(Literal::new(needle.as_slice()).find(&input), Some(prefix));
        }
    }
}

#[test]
fn short_search_uses_the_ranked_anchor_to_bound_full_candidate_verifications() {
    let threshold = TWO_WAY_MIN_NEEDLE_BYTES;
    let len = (threshold - 1).min(5);
    if len < 2 {
        return;
    }
    let rare = (0_u8..=255).min_by_key(|&byte| BYTE_RANK[usize::from(byte)]).unwrap();
    let common = (0_u8..=255).max_by_key(|&byte| BYTE_RANK[usize::from(byte)]).unwrap();
    let mut needle = vec![common; len];
    needle[len - 1] = rare;
    for prefix in [3, 8, 31, 32, 64, 129] {
        let mut input = vec![common; prefix];
        input.extend_from_slice(&needle);
        let budget = if prefix >= needle.len() {
            input[0] = rare;
            input[needle.len() - 1] = rare;
            2
        } else {
            1
        };
        LITERAL_WORK.with(|work| work.set((0, 0)));
        assert_eq!(find_short(&needle, len - 1, &input), Some(prefix));
        let verifications = LITERAL_WORK.with(|work| work.get().0);
        assert!(verifications <= budget, "prefix={prefix}, verifications={verifications}");
        LITERAL_WORK.with(|work| work.set((0, 0)));
        assert_eq!(find_literal(&needle, &input), Some(prefix));
        let (verifications, factorizations) = LITERAL_WORK.with(Cell::get);
        assert!(verifications <= budget, "prefix={prefix}, verifications={verifications}");
        assert_eq!(factorizations, 0, "short one-shot searches need no factorization");
        if len != 2 && len != 4 {
            let literal = Literal::new(needle.as_slice());
            LITERAL_WORK.with(|work| work.set((0, 0)));
            assert_eq!(literal.find(&input), Some(prefix));
            assert!(LITERAL_WORK.with(|work| work.get().0) <= budget, "prepared prefix={prefix}");
        }
    }
}

#[test]
fn literal_factorization_is_paid_once_and_only_above_the_configured_threshold() {
    let threshold = TWO_WAY_MIN_NEEDLE_BYTES;
    for len in [threshold - 1, threshold, threshold + 1] {
        let needle = vec![b'!'; len];
        let mut input = vec![b'!'; len + 3];
        input[0] = b'?';
        let expected = usize::from(len >= threshold);
        LITERAL_WORK.with(|work| work.set((0, 0)));
        assert_eq!(find_literal(&needle, &input), Some(1));
        assert_eq!(LITERAL_WORK.with(|work| work.get().1), expected, "len={len}");
        LITERAL_WORK.with(|work| work.set((0, 0)));
        let literal = Literal::new(needle.as_slice());
        assert_eq!(LITERAL_WORK.with(|work| work.get().1), expected, "len={len}");
        LITERAL_WORK.with(|work| work.set((0, 0)));
        for _ in 0..3 {
            assert_eq!(literal.find(&input), Some(1));
        }
        assert_eq!(LITERAL_WORK.with(|work| work.get().1), 0);
    }
}

#[test]
fn reverse_search_returns_the_last_hit_when_several_vector_blocks_and_the_tail_match() {
    for len in [31, 32, 33, 63, 64, 65, 95, 96, 97, 129, 257] {
        let mut input = vec![b'x'; len];
        for last in 0..len {
            input[last] = b'!';
            assert_eq!(rfind1(b'!', &input), Some(last), "len={len}, last={last}");
        }
    }
}

#[test]
fn rare_anchor_selection_obeys_the_exact_rank_margin_and_last_tie() {
    for margin in [31, 32, 33] {
        let (rare, common) = (0_u8..=255)
            .flat_map(|rare| (0_u8..=255).map(move |common| (rare, common)))
            .find(|&(rare, common)| BYTE_RANK[usize::from(common)].checked_sub(BYTE_RANK[usize::from(rare)]) == Some(margin))
            .expect("the ranking contains this margin");
        let needle = [common, rare, common, rare, common];
        let expected = if margin < 32 { 4 } else { 3 };
        assert_eq!(rare_byte_offset(&needle), expected, "margin={margin}");
        let literal = Literal::new(needle.as_slice());
        assert_eq!(literal.anchor, expected, "margin={margin}");
        let mut input = vec![common; 67];
        input.extend_from_slice(&needle);
        check_literal_search(&needle, &input);
    }
}

#[test]
fn two_way_search_rejects_long_near_matches_when_the_ranked_anchor_is_a_common_byte() {
    for len in [8, 9, 15, 16, 17, 31, 32, 63, 64, 65] {
        for (different, common) in [(b'c', b'a'), (b'a', b'c'), (1, 2)] {
            for position in [0, 1, len / 2, len - 2] {
                let mut needle = vec![common; len];
                needle[position] = different;
                let mut input = vec![common; len * 4];
                check_literal_search(&needle, &input);
                input.extend_from_slice(&needle);
                check_literal_search(&needle, &input);
                input[len - 1] = different;
                check_literal_search(&needle, &input);
            }
        }
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[test]
fn neon_search_handles_small_inputs_and_each_of_four_needles_without_a_dispatch_precondition() {
    fn check<const NEEDLES: usize>(input: &[u8], needles: [u8; 4]) {
        let [first, second, third, fourth] = needles;
        let expected = input.iter().position(|byte| needles[..NEEDLES].contains(byte));
        assert_eq!(
            find_neon::<NEEDLES>(input, first, second, third, fourth),
            expected,
            "needles={:?}, input={input:?}",
            &needles[..NEEDLES]
        );
    }

    for len in [0, 1, 7, 8, 15, 16, 17, 31, 32, 33, 63, 64, 65, 97, 129] {
        for needles in [*b"!?|~", [0, 1, 0x80, 0xff], [0xff; 4]] {
            let mut input = vec![b'x'; len];
            for position in 0..=len {
                for needle in needles {
                    if position < len {
                        input[position] = needle;
                    }
                    check::<1>(&input, needles);
                    check::<2>(&input, needles);
                    check::<3>(&input, needles);
                    check::<4>(&input, needles);
                    if position < len {
                        input[position] = b'x';
                    }
                }
            }
        }
    }
}

#[test]
fn short_literal_verification_checks_every_byte_including_overlapping_load_tails() {
    let bytes: Vec<_> = (0_u8..96).map(|i| i.wrapping_mul(37)).collect();
    for alignment in [0, 1, 3, 7] {
        for len in 0..=65 {
            let left = &bytes[alignment..alignment + len];
            let mut right = left.to_vec();
            assert!(short_bytes_eq(left, &right));
            assert!(bytes_eq(left, &right));
            assert!(bytes_eq_long(left, &right));
            for index in 0..len {
                right[index] ^= 0x80;
                assert!(!short_bytes_eq(left, &right), "len={len} index={index}");
                assert!(!bytes_eq(left, &right), "len={len} index={index}");
                assert!(!bytes_eq_long(left, &right), "len={len} index={index}");
                right[index] ^= 0x80;
            }
        }
    }
}

#[test]
fn contains_and_three_byte_counts_match_membership_in_every_lane() {
    for len in [0, 1, 2, 3, 4, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 129] {
        for needles in [[0, 1, 2, 3], *b",\"\n\r", [0xff, 0x80, 0xff, 0x80]] {
            let mut input = vec![b'x'; len];
            for position in 0..=len {
                for needle in needles {
                    if position < len {
                        input[position] = needle;
                    }
                    let first_three = input.iter().filter(|b| needles[..3].contains(b)).count();
                    assert_eq!(count3(needles[0], needles[1], needles[2], &input), first_three);
                    assert_eq!(count3_scalar(needles[0], needles[1], needles[2], &input), first_three);
                    assert_eq!(contains_any3(needles[0], needles[1], needles[2], &input), first_three != 0);
                    assert_eq!(
                        contains_any4(needles[0], needles[1], needles[2], needles[3], &input),
                        input.iter().any(|b| needles.contains(b))
                    );
                    if position < len {
                        input[position] = b'x';
                    }
                }
            }
        }
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[test]
fn vector_contains_backends_agree_with_scalar_membership_at_every_tail_width() {
    fn check<const NEEDLES: usize>(input: &[u8], needles: [u8; 4]) {
        let [first, second, third, fourth] = needles;
        let expected = input.iter().any(|byte| needles[..NEEDLES].contains(byte));
        assert_eq!(contains_any::<NEEDLES>(input, first, second, third, fourth), expected);
        assert_eq!(
            // SAFETY: SSE2 is guaranteed by the target. The short scanner also accepts smaller slices.
            unsafe { find_sse2_short::<NEEDLES>(input, first, second, third, fourth) },
            input.iter().position(|byte| needles[..NEEDLES].contains(byte))
        );
        if input.len() >= 16 {
            assert_eq!(
                // SAFETY: SSE2 is guaranteed by the target and the input has at least 16 bytes.
                unsafe { contains_any_sse2::<NEEDLES>(input, first, second, third, fourth) },
                expected
            );
        }
        if input.len() >= 32 && avx2_available() {
            assert_eq!(
                // SAFETY: AVX2 was detected and the input has at least 32 bytes.
                unsafe { contains_any_avx2::<NEEDLES>(input, first, second, third, fourth) },
                expected
            );
        }
    }

    for len in 0_usize..=65 {
        for needles in [*b",\"\n\r", [0, 63, 64, 255]] {
            let mut input = vec![b'x'; len];
            for position in [0, len / 2, len.saturating_sub(1), len] {
                for needle in needles {
                    if position < len {
                        input[position] = needle;
                    }
                    check::<1>(&input, needles);
                    check::<2>(&input, needles);
                    check::<3>(&input, needles);
                    check::<4>(&input, needles);
                    if position < len {
                        input[position] = b'x';
                    }
                }
            }
        }
    }
}

#[test]
fn byte_membership_masks_ignore_unused_needles_and_reject_bytes_outside_the_mask() {
    fn check<const NEEDLES: usize>(needles: [u8; 4]) {
        let [first, second, third, fourth] = needles;
        for byte in u8::MIN..=u8::MAX {
            assert_eq!(
                matches_fast::<NEEDLES>(byte, first, second, third, fourth),
                needles[..NEEDLES].contains(&byte),
                "byte={byte} needles={needles:?} count={NEEDLES}"
            );
        }
    }
    for needles in [*b",\"\n\r", [0, 63, 64, 255], [0, 1, 2, 63]] {
        check::<1>(needles);
        check::<2>(needles);
        check::<3>(needles);
        check::<4>(needles);
    }
}

#[test]
fn dense_three_byte_counts_do_not_double_count_overlapping_needles_or_overflow_batches() {
    for len in [7, 8, 15, 16, 31, 32, 127, 128, 129, 7679, 7680, 7681, 16385] {
        let input: Vec<_> = b",\"\nx".iter().copied().cycle().take(len).collect();
        for [first, second, third] in [*b",\"\n", *b",,,", *b"xx\n"] {
            let expected = input.iter().filter(|&&b| b == first || b == second || b == third).count();
            assert_eq!(count3(first, second, third, &input), expected);
            assert_eq!(count3_scalar(first, second, third, &input), expected);
        }
    }
}

fn expected_skip_span(positions: &[usize]) -> SkipSpanSummary {
    match positions.last().copied() {
        Some(last_offset) => SkipSpanSummary::Terminators {
            count: core::num::NonZeroUsize::new(positions.len()).expect("non-empty positions"),
            last_offset,
        },
        None => SkipSpanSummary::NoTerminators,
    }
}

#[test]
fn skipped_span_scans_count_endings_but_refuse_quotes_anywhere() {
    for len in [128, 129, 255, 256, 257] {
        assert_eq!(scan_skip_span(&vec![b'x'; len], b'"', b'\n'), Some(SkipSpanSummary::NoTerminators));
    }
    for len in [0, 1, 15, 16, 17, 31, 32, 33, 63, 64, 65, 129, 257] {
        let mut input: Vec<_> = b"x\nx|".iter().copied().cycle().take(len).collect();
        for ending in [b'\n', b'|', 0] {
            let positions: Vec<_> = input.iter().enumerate().filter_map(|(i, &b)| (b == ending).then_some(i)).collect();
            let expected = Some(expected_skip_span(&positions));
            assert_eq!(scan_skip_span(&input, b'"', ending), expected);
            assert_eq!(scan_skip_span_scalar(&input, b'"', ending), expected);
            for index in 0..len {
                let old = input[index];
                input[index] = b'"';
                assert_eq!(scan_skip_span(&input, b'"', ending), None);
                assert_eq!(scan_skip_span_scalar(&input, b'"', ending), None);
                input[index] = old;
            }
        }
    }
}

fn record_starts(input: &[u8], start: usize, max_len: usize, capacity: usize) -> (Vec<u64>, usize) {
    let mut starts = Vec::new();
    let mut next = start;
    for record in input[start.min(input.len())..].split_inclusive(|&b| b == b'\n') {
        if starts.len() == capacity || record.len() > max_len || record.contains(&b'"') || !record.ends_with(b"\n") {
            break;
        }
        starts.push(next as u64);
        next += record.len();
    }
    (starts, next)
}

#[test]
fn record_start_batches_stop_at_the_first_unsupported_record_without_clobbering_output() {
    for payload in [
        b"a\nbb\nccc\n".as_slice(),
        b"a\n\"quoted\"\nnext\n",
        b"a\nunterminated",
        b"\n\nx\r\nlast\n",
        b"a\n012345678901234567890123456789012345678901234567890123456789012345\nx\n",
        b"a\n\"quoted\"\nnext record with enough bytes to enter the vector scanner\n",
        b"a\na\na\na\na\na\na\na\na\na\na\na\na\na\na\na\nxyz\n",
    ] {
        for prefix in [0, 1, 31, 32, 63, 64] {
            let mut input = vec![b'p'; prefix];
            input.extend_from_slice(payload);
            for max_len in [0, 1, 2, 3, 4, 64, 65, 100] {
                for capacity in [0, 1, 2, 3, 4, 5, 17] {
                    let (expected, next) = record_starts(&input, prefix, max_len, capacity);
                    let mut out = vec![u64::MAX; capacity + 2];
                    let result = scan_plain_record_starts(&input, prefix, b'"', max_len, &mut out[1..=capacity]);
                    assert_eq!(result, (expected.len(), next));
                    assert_eq!(&out[1..=expected.len()], expected);
                    assert!(out[expected.len() + 1..].iter().all(|&b| b == u64::MAX));
                    assert_eq!(out[0], u64::MAX);
                    if capacity != 0 {
                        let mut scalar = vec![u64::MAX; capacity];
                        assert_eq!(scan_plain_record_starts_scalar(&input, prefix, b'"', max_len, &mut scalar), result);
                        assert_eq!(&scalar[..expected.len()], expected);
                    }
                }
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn avx2_literal_backends_reject_false_anchors_in_each_vector_lane_and_final_tail() {
    if !avx2_available() {
        return;
    }
    let needle = b"abc";
    for len in [35, 36, 47, 63, 64, 65, 161, 162, 193, 194, 201, 260] {
        for at in [0, 31, 32, 63, 64, 95, 96, 127, 128, 159, 160, len - needle.len()] {
            if at + needle.len() > len {
                continue;
            }
            for matched in [false, true] {
                let mut input = vec![b'x'; len];
                input[at..at + 3].copy_from_slice(b"axc");
                if matched {
                    input.extend_from_slice(needle);
                }
                let expected = input.windows(needle.len()).position(|candidate| candidate == needle);
                // SAFETY: AVX2 was detected. Both kernels have at least 32 complete candidates and a valid anchor.
                assert_eq!(unsafe { find_short_avx2(needle, 0, &input) }, expected);
                // SAFETY: the same CPU and input bounds apply to the two-anchor backend.
                assert_eq!(unsafe { find_short_avx2_pair(needle, 0, &input, 0) }, expected);
            }
        }
    }
}

fn check_literal_search(needle: &[u8], input: &[u8]) {
    let expected = if needle.is_empty() {
        Some(0)
    } else {
        input.windows(needle.len()).position(|window| window == needle)
    };
    assert_eq!(find_literal(needle, input), expected, "needle={needle:?} input={input:?}");
    assert_eq!(Literal::new(needle).find(input), expected, "needle={needle:?} input={input:?}");
}

#[test]
fn literal_search_rejects_false_anchor_candidates_and_finds_overlapping_short_matches() {
    for len in 0..=9 {
        let needle: Vec<_> = b"abababaz".iter().copied().cycle().take(len).collect();
        for prefix in 0..=35 {
            let mut input: Vec<_> = b"azab".iter().copied().cycle().take(prefix).collect();
            check_literal_search(&needle, &input);
            input.extend_from_slice(&needle);
            input.extend_from_slice(b"azababaz");
            check_literal_search(&needle, &input);
            for index in prefix..prefix + len {
                input[index] ^= 0x80;
                check_literal_search(&needle, &input);
                input[index] ^= 0x80;
            }
        }
    }
}

#[test]
fn two_way_literal_search_handles_periodic_memory_and_nonperiodic_factorizations() {
    for needle in [
        b"abababababababab".as_slice(),
        b"aaaaaaaaab",
        b"baaaaaaaaa",
        b"abcabcabcabcabc",
        b"abacabadabacabae",
        b"\xff\0aaaaaa\xff\0",
    ] {
        for len in [0, 7, 8, 15, 16, 31, 32, 63, 64, 127, 256, 513] {
            let mut input: Vec<_> = needle.iter().copied().cycle().take(len).collect();
            for byte in input.iter_mut().step_by(needle.len()) {
                *byte ^= 1;
            }
            check_literal_search(needle, &input);
            input.extend_from_slice(needle);
            check_literal_search(needle, &input);
            input.extend_from_slice(needle);
            check_literal_search(needle, &input);
        }
    }
}

#[test]
fn byte_searches_respect_slice_bounds_first_last_and_duplicate_needles() {
    for len in [0, 1, 2, 7, 8, 15, 16, 17, 31, 32, 33, 63, 64, 65, 129] {
        for alignment in [0, 1, 7] {
            let mut backing = vec![b'!'; len + alignment + 1];
            let input = &mut backing[alignment..alignment + len];
            input.fill(b'x');
            for position in 0..=len {
                if position < len {
                    input[position] = b'!';
                }
                let expected = input.iter().position(|&b| b == b'!');
                assert_eq!(find1(b'!', input), expected);
                assert_eq!(find1_near(b'!', input), expected);
                assert_eq!(rfind1(b'!', input), input.iter().rposition(|&b| b == b'!'));
                assert_eq!(count1(b'!', input), usize::from(position < len));
                for [a, b, c] in [*b"!?!", *b"?!?", *b"!!!"] {
                    let expected = input.iter().position(|v| [a, b, c].contains(v));
                    assert_eq!(find2(a, b, input), input.iter().position(|v| [a, b].contains(v)));
                    assert_eq!(find2_near(a, b, input), input.iter().position(|v| [a, b].contains(v)));
                    assert_eq!(find3(a, b, c, input), expected);
                    assert_eq!(find3_near(a, b, c, input), expected);
                }
                if position < len {
                    input[position] = b'x';
                }
            }
        }
    }
}

#[test]
fn byte_equality_rejects_length_mismatches_and_differences_in_long_tails() {
    let input: Vec<_> = (0_u8..=255).cycle().take(1025).collect();
    for len in [0, 1, 2, 3, 7, 8, 15, 16, 31, 32, 63, 64, 65, 127, 256, 1024] {
        let left = &input[..len];
        let mut right = left.to_vec();
        assert!(bytes_eq(left, &right));
        assert!(!bytes_eq(left, &input[..=len]));
        for i in 0..len {
            right[i] ^= 1;
            assert!(!bytes_eq(left, &right), "len={len} index={i}");
            right[i] ^= 1;
        }
    }
}

#[test]
fn prepared_literals_choose_rare_anchors_with_margin_and_late_tie_breaking() {
    for (needle, anchor) in [
        (b"".as_slice(), 0),
        (b"x", 0),
        (b"Boston", 0),
        (b"osto", 3),
        (b"  \x01 ", 2),
        (b"\x01 \x01 ", 2),
        (b"\xff\x01\xff\x01\xff", 3),
        (b"\x01\x02\x03 ", 2),
    ] {
        assert_eq!(rare_byte_offset(needle), anchor, "{needle:?}");
        let literal = Literal::new(needle);
        assert_eq!(literal.anchor, anchor);
        assert_eq!(literal.anchor_byte, needle.get(anchor).copied().unwrap_or(0));
        if needle.len() >= 2 && needle.len() < TWO_WAY_MIN_NEEDLE_BYTES {
            for position in 0..=40 {
                let mut input = vec![b' '; position + needle.len() + 2];
                input[position..position + needle.len()].copy_from_slice(needle);
                let expected = input.windows(needle.len()).position(|field| field == needle);
                for candidate_anchor in 0..needle.len() {
                    assert_eq!(find_short(needle, candidate_anchor, &input), expected);
                }
            }
        }
    }
}

#[test]
fn two_way_kernel_matches_reference_even_when_dispatch_would_use_a_short_search() {
    let alphabet = *b"abz";
    for len in 2..=7 {
        for mut code in 0..3_usize.pow(len) {
            let mut needle = vec![0; len as usize];
            for byte in &mut needle {
                *byte = alphabet[code % 3];
                code /= 3;
            }
            let anchor = rare_byte_offset(&needle);
            let kernel = TwoWay::with_anchor(&needle, anchor);
            for prefix in [0, 1, 7, 16, 33] {
                let mut input: Vec<_> = needle.iter().copied().cycle().take(prefix).collect();
                input.extend_from_slice(b"azbbaz");
                input.extend_from_slice(&needle);
                for corrupt in [false, true] {
                    let mut candidate = input.clone();
                    if corrupt {
                        for byte in candidate.iter_mut().step_by(2) {
                            *byte ^= 1;
                        }
                    }
                    let expected = candidate.windows(needle.len()).position(|s| s == needle);
                    assert_eq!(kernel.find(&needle, &candidate), expected, "needle={needle:?} input={candidate:?}");
                }
            }
        }
    }
}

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
            assert_eq!(scan_skip_span(&input, b'"', b'\n'), Some(expected_skip_span(&ends)));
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
    without_x86_features(X86_FEAT_POPCNT, run);
}

#[test]
fn structural_block_counts_decrease_after_each_consumed_match() {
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

#[test]
fn structural_blocks_resume_near_usize_max_returns_none_without_overflow() {
    let input = [b'x'; 128];
    let mut blocks = StructuralBlocks::resume(&input, b',', b'"', b'\n', usize::MAX - 8);
    assert!(blocks.next().is_none());
}
