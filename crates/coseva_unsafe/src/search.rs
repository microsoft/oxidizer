// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Byte-search and structural-mask kernels.

/// Builds a SIMD vector by listing every lane of `block` in ascending order.
///
/// The `setr`-flavoured intrinsics take their lanes in memory order and accept
/// plain integers rather than a pointer, so a whole block can be loaded without
/// `unsafe`. LLVM recognizes the pattern and folds it back into the single
/// unaligned load it would have emitted for `_mm256_loadu_si256`, so this costs
/// nothing; it merely removes the raw pointer and the readability proof that
/// came with it.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
macro_rules! lanes {
    ($intrinsic:path, $block:expr, $($index:literal),+ $(,)?) => {
        $intrinsic($($block[$index].cast_signed()),+)
    };
}

mod byte_search;
mod literal;
mod structural_blocks;

#[cfg(all(test, any(target_arch = "x86", target_arch = "x86_64")))]
use byte_search::X86_FEAT_INIT;
#[cfg(all(test, target_arch = "x86_64", target_feature = "sse2"))]
use byte_search::contains_any;
#[cfg(all(test, target_arch = "x86_64"))]
use byte_search::cpuid_features;
#[cfg(all(test, target_arch = "aarch64", target_feature = "neon"))]
use byte_search::find_neon;
#[cfg(target_arch = "x86_64")]
pub(crate) use byte_search::pack_bytes_bmi2;
#[cfg(test)]
use byte_search::{
    NEAR_PROBE_BYTES, PLAIN_SCAN_BYTES, count1_portable, count1_scalar, find_short_swar, matches_fast, scan_plain_record_starts_scalar,
    scan_skip_span_scalar,
};
pub use byte_search::{
    SkipSpanSummary, contains_any3, contains_any4, count1, count3, count3_scalar, find1, find1_near, find2, find2_near, find3, find3_near,
    find4, find4_near, rfind1, scan_plain_record_starts, scan_skip_span,
};
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub use byte_search::{
    X86_FEAT_AVX2, X86_FEAT_BMI1, X86_FEAT_BMI2, X86_FEAT_PCLMULQDQ, X86_FEAT_POPCNT, avx2_available, x86_features, x86_has_all,
};
#[cfg(target_arch = "x86_64")]
pub use byte_search::{bmi1_available, bmi2_available, pclmulqdq_available, popcnt_available};
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub(crate) use byte_search::{byte_mask_avx2, byte_pair_masks_avx2, csv_masks_ascii_avx2, csv_masks_avx2, csv_masks_words_avx2};
#[cfg(all(test, target_arch = "x86_64"))]
use byte_search::{contains_any_avx2, contains_any_sse2, find_avx2, find_sse2_short};
#[cfg(test)]
use literal::{
    BYTE_RANK, LITERAL_WORK, SUFFIX_COMPARISONS, TWO_WAY_COMPARISONS, TWO_WAY_MIN_NEEDLE_BYTES, TwoWay, bytes_eq_long, find_short,
    maximal_suffix, rare_byte_offset, short_bytes_eq,
};
pub use literal::{Literal, bytes_eq, find_literal};
#[cfg(all(test, target_arch = "x86_64"))]
use literal::{find_short_avx2, find_short_avx2_pair};
#[cfg(test)]
use structural_blocks::STRUCTURAL_BLOCK_BYTES;
pub use structural_blocks::{StructuralBlock, StructuralBlocks};

#[cfg(test)]
pub(crate) use crate::test_support;

#[cfg(test)]
mod focused_tests;

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;
    use core::fmt;

    use super::{
        Literal, NEAR_PROBE_BYTES, STRUCTURAL_BLOCK_BYTES, StructuralBlock, StructuralBlocks, TWO_WAY_MIN_NEEDLE_BYTES, count1,
        count1_portable, find_literal, find1, find1_near, find2, find2_near, find3, find3_near, find4, find4_near, rfind1,
    };

    #[test]
    fn native_and_portable_counts_and_block_masks_match_scalar_oracles() {
        let input: Vec<u8> = (0..129).map(|i| if i % 7 == 0 { b',' } else { b'x' }).collect();
        let check = || {
            for len in [0, 1, 31, 32, 33, 64, 129] {
                for needle in *b",xz" {
                    assert_eq!(
                        count1(needle, &input[..len]),
                        input[..len].iter().fold(0, |count, &byte| count + usize::from(byte == needle)),
                    );
                }
            }
            let blocks = StructuralBlocks::new(&input, b',', b'"', b'\n');
            let expected = input[..32]
                .iter()
                .enumerate()
                .fold(0, |mask, (i, &byte)| mask | (u32::from(matches!(byte, b',' | b'"' | b'\n')) << i));
            assert_eq!(blocks.block_mask(&input, 32), expected);
        };
        check();
        super::test_support::without_avx2(check);
    }

    #[test]
    fn prepared_literal_diagnostics_do_not_emit_control_bytes() {
        let literal = Literal::new(b"SECRET_LITERAL_XYZ\n\x1b\xff".as_slice());
        assert_eq!(literal.find(b"xSECRET_LITERAL_XYZ\n\x1b\xffy"), Some(1));
        let shown = alloc::format!("{literal:?}");
        assert!(shown.contains("Literal"));
        assert!(shown.contains("len: 21"));
        assert!(!shown.contains("SECRET_LITERAL_XYZ"));
        assert!(!shown.contains("10, 27, 255"));
        assert!(!shown.contains(['\n', '\x1b', '\u{fffd}']));
    }

    #[test]
    fn structural_blocks_debug_summarizes_metadata_without_input_bytes() {
        let input = b"SECRET_SEARCH_PAYLOAD,second_field\n";
        let mut blocks = StructuralBlocks::new(input, b',', b'"', b'\n');
        let iter_debug = alloc::format!("{blocks:?}");
        assert!(iter_debug.contains("StructuralBlocks"));
        assert!(iter_debug.contains(&alloc::format!("input_len: {}", input.len())));
        assert!(iter_debug.contains("next_block: 0"));
        assert!(!iter_debug.contains("SECRET_SEARCH_PAYLOAD"));
        assert!(!iter_debug.contains("83, 69, 67"));

        let block = blocks.next().expect("input contains structural bytes");
        let entry_debug = alloc::format!("{block:?}");
        assert!(entry_debug.contains("StructuralBlock"));
        assert!(entry_debug.contains(&alloc::format!("input_len: {}", input.len())));
        assert!(entry_debug.contains("start: 0"));
        assert!(!entry_debug.contains("SECRET_SEARCH_PAYLOAD"));
        assert!(!entry_debug.contains("83, 69, 67"));
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn cpuid_mapping_respects_leaf_availability_and_os_vector_state() {
        use super::{X86_FEAT_AVX2, X86_FEAT_BMI1, X86_FEAT_BMI2, X86_FEAT_INIT, X86_FEAT_PCLMULQDQ, X86_FEAT_POPCNT, cpuid_features};

        let scalar = (1 << 1) | (1 << 23);
        let vector = (1 << 27) | (1 << 28);
        let extended = (1 << 3) | (1 << 5) | (1 << 8);
        let non_avx = X86_FEAT_INIT | X86_FEAT_PCLMULQDQ | X86_FEAT_POPCNT | X86_FEAT_BMI1 | X86_FEAT_BMI2;
        for (leaf1, leaf7, ymm, expected) in [
            (0, None, false, X86_FEAT_INIT),
            (1 << 1, None, false, X86_FEAT_INIT | X86_FEAT_PCLMULQDQ),
            (1 << 23, None, false, X86_FEAT_INIT | X86_FEAT_POPCNT),
            (0, Some(1 << 3), false, X86_FEAT_INIT | X86_FEAT_BMI1),
            (0, Some(1 << 8), false, X86_FEAT_INIT | X86_FEAT_BMI2),
            (vector, Some(1 << 5), true, X86_FEAT_INIT | X86_FEAT_AVX2),
            (vector, Some(1 << 5), false, X86_FEAT_INIT),
            (scalar | vector, Some(extended), true, non_avx | X86_FEAT_AVX2),
            (scalar | vector, Some(extended), false, non_avx),
            (scalar | vector, None, true, X86_FEAT_INIT | X86_FEAT_PCLMULQDQ | X86_FEAT_POPCNT),
            (0, Some(0), false, X86_FEAT_INIT),
        ] {
            assert_eq!(
                cpuid_features(leaf1, leaf7, ymm),
                expected,
                "leaf1={leaf1:x} leaf7={leaf7:?} ymm={ymm}"
            );
        }
    }

    #[cfg(all(target_arch = "x86_64", feature = "std"))]
    #[test]
    fn direct_cpuid_x86_features_match_std_detect() {
        let feats = super::x86_features();
        assert_eq!((feats & super::X86_FEAT_AVX2) != 0, std::is_x86_feature_detected!("avx2"),);
        assert_eq!((feats & super::X86_FEAT_BMI1) != 0, std::is_x86_feature_detected!("bmi1"),);
        assert_eq!((feats & super::X86_FEAT_BMI2) != 0, std::is_x86_feature_detected!("bmi2"),);
        assert_eq!((feats & super::X86_FEAT_POPCNT) != 0, std::is_x86_feature_detected!("popcnt"),);
        assert_eq!((feats & super::X86_FEAT_PCLMULQDQ) != 0, std::is_x86_feature_detected!("pclmulqdq"),);
    }

    #[cfg(all(target_arch = "x86_64", not(feature = "std")))]
    #[test]
    fn no_std_x86_features_match_compile_time_target_features() {
        let feats = super::x86_features();
        assert_ne!(feats & super::X86_FEAT_INIT, 0);
        assert_eq!((feats & super::X86_FEAT_AVX2) != 0, cfg!(target_feature = "avx2"));
        assert_eq!((feats & super::X86_FEAT_BMI1) != 0, cfg!(target_feature = "bmi1"));
        assert_eq!((feats & super::X86_FEAT_BMI2) != 0, cfg!(target_feature = "bmi2"));
        assert_eq!((feats & super::X86_FEAT_POPCNT) != 0, cfg!(target_feature = "popcnt"));
        assert_eq!((feats & super::X86_FEAT_PCLMULQDQ) != 0, cfg!(target_feature = "pclmulqdq"));
    }

    #[test]
    fn bytes_eq_matches_slice_equality_for_all_short_and_long_lengths() {
        for len in 0_u8..=33 {
            let left: Vec<u8> = (0..len).map(|i| i.wrapping_mul(17).wrapping_add(3)).collect();
            let mut right = left.clone();
            assert!(super::bytes_eq(&left, &right));
            for diff_at in 0..usize::from(len) {
                right[diff_at] ^= 0x01;
                assert!(!super::bytes_eq(&left, &right), "len={len} diff_at={diff_at}");
                right[diff_at] ^= 0x01;
            }
            if len > 0 {
                assert!(!super::bytes_eq(&left, &right[..usize::from(len) - 1]));
            }
        }
    }

    /// Deterministic xorshift generator so the differential tests are
    /// reproducible without pulling in a dependency.
    struct Rng(u64);

    impl Rng {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn byte_from(&mut self, alphabet: &[u8]) -> u8 {
            let slot = usize::try_from(self.next_u64() % alphabet.len() as u64).expect("a value reduced modulo the length fits usize");
            alphabet[slot]
        }
    }

    #[expect(
        clippy::naive_bytecount,
        reason = "this is the trivial reference the SIMD count is differentially checked against"
    )]
    fn naive_count1(needle: u8, input: &[u8]) -> usize {
        input.iter().filter(|&&byte| byte == needle).count()
    }

    fn naive_find1(needle: u8, input: &[u8]) -> Option<usize> {
        input.iter().position(|&byte| byte == needle)
    }

    fn naive_find_literal(needle: &[u8], input: &[u8]) -> Option<usize> {
        if needle.is_empty() {
            return Some(0);
        }
        if needle.len() > input.len() {
            return None;
        }
        (0..=input.len() - needle.len()).find(|&start| input[start..].starts_with(needle))
    }

    /// Lengths clustered around the 32-byte block boundary catch tail
    /// off-by-ones, which are the classic scanning-primitive defect.
    const INTERESTING_LENGTHS: &[usize] = &[0, 1, 2, 7, 8, 9, 15, 16, 17, 31, 32, 33, 47, 48, 49, 63, 64, 65, 95, 96, 97];

    #[test]
    fn primitives_match_naive_over_random_inputs() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        // A small alphabet makes the needles land frequently, including in the
        // partial trailing block that the tail path handles separately.
        let alphabet = b"ab\n,\"";
        for &len in INTERESTING_LENGTHS {
            for _ in 0..if cfg!(miri) { 2 } else { 64 } {
                let input: Vec<u8> = (0..len).map(|_| rng.byte_from(alphabet)).collect();
                for &needle in b"ab\n,\"z" {
                    assert_eq!(
                        count1(needle, &input),
                        naive_count1(needle, &input),
                        "count1 needle {needle} len {len} input {input:?}"
                    );
                    assert_eq!(
                        count1_portable(needle, &input),
                        naive_count1(needle, &input),
                        "count1_portable needle {needle} len {len} input {input:?}"
                    );
                    assert_eq!(
                        find1(needle, &input),
                        naive_find1(needle, &input),
                        "find1 needle {needle} len {len} input {input:?}"
                    );
                    assert_eq!(
                        find1_near(needle, &input),
                        naive_find1(needle, &input),
                        "find1_near needle {needle} len {len} input {input:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn count1_handles_every_full_block_and_tail_offset() {
        for len in 0..=STRUCTURAL_BLOCK_BYTES * 3 {
            let mut input = vec![b'x'; len];
            assert_eq!(count1(b'a', &input), 0, "length {len}");

            for at in 0..len {
                input[at] = b'a';
                assert_eq!(count1(b'a', &input), 1, "length {len}, offset {at}");
                input[at] = b'x';
            }

            input.fill(b'a');
            assert_eq!(count1(b'a', &input), len, "dense length {len}");
        }
    }

    #[test]
    fn count_scalar_does_not_borrow_across_adjacent_xor_one_bytes() {
        let input = [0x05, 0x58, b'\n', b'\n' ^ 1, 0x02, 0xe8, 0x2f, 0x16];
        assert_eq!(super::count1_scalar(b'\n', &input), 1);
        assert_eq!(count1(b'\n', &input), 1);
        assert_eq!(super::count3_scalar(b',', b'"', b'\n', &input), 1);
        assert_eq!(super::count3(b',', b'"', b'\n', &input), 1);
    }

    #[test]
    fn find2_find3_and_find4_match_naive() {
        let mut rng = Rng(0x1234_5678_9ABC_DEF0);
        let alphabet = b"abcde";
        for &len in INTERESTING_LENGTHS {
            for _ in 0..if cfg!(miri) { 2 } else { 64 } {
                let input: Vec<u8> = (0..len).map(|_| rng.byte_from(alphabet)).collect();
                let naive2 = input.iter().position(|&b| b == b'a' || b == b'c');
                assert_eq!(find2(b'a', b'c', &input), naive2, "find2 len {len}");
                assert_eq!(find2_near(b'a', b'c', &input), naive2, "find2_near len {len}");
                let naive3 = input.iter().position(|&b| b == b'a' || b == b'c' || b == b'e');
                assert_eq!(find3(b'a', b'c', b'e', &input), naive3, "find3 len {len}");
                assert_eq!(find3_near(b'a', b'c', b'e', &input), naive3, "find3_near len {len}");
                let naive4 = input.iter().position(|&b| b == b'a' || b == b'c' || b == b'd' || b == b'e');
                assert_eq!(find4(b'a', b'c', b'd', b'e', &input), naive4, "find4 len {len}");
                assert_eq!(find4_near(b'a', b'c', b'd', b'e', &input), naive4, "find4_near len {len}");
            }
        }
    }

    /// Runs every byte-set search over `input` with the needle set `b"abcd"`
    /// and checks each against a byte-at-a-time oracle.
    fn assert_byte_set_searches_match_naive(input: &[u8], context: &dyn fmt::Debug) {
        let mut naive = [None; 4];
        for (at, &byte) in input.iter().enumerate().rev() {
            if let Some(slot) = b"abcd".iter().position(|&needle| needle == byte) {
                naive[slot..].fill(Some(at));
            }
        }
        let [one, two, three, four] = naive;
        assert_eq!(find1(b'a', input), one, "find1 {context:?}");
        assert_eq!(find1_near(b'a', input), one, "find1_near {context:?}");
        assert_eq!(find2(b'a', b'b', input), two, "find2 {context:?}");
        assert_eq!(find2_near(b'a', b'b', input), two, "find2_near {context:?}");
        assert_eq!(find3(b'a', b'b', b'c', input), three, "find3 {context:?}");
        assert_eq!(find3_near(b'a', b'b', b'c', input), three, "find3_near {context:?}");
        assert_eq!(find4(b'a', b'b', b'c', b'd', input), four, "find4 {context:?}");
        assert_eq!(find4_near(b'a', b'b', b'c', b'd', input), four, "find4_near {context:?}");
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if super::avx2_available() {
            // SAFETY: Runtime detection proved AVX2 support.
            let direct = unsafe { super::find_avx2::<4>(input, b'a', b'b', b'c', b'd') };
            assert_eq!(direct, four, "find_avx2 {context:?}");
        }
    }

    /// Lengths past the `_near` probe plus three vector widths, so the probe,
    /// whole blocks and the overlapping final block are all reached.
    const BYTE_SET_MAX_LEN: usize = NEAR_PROBE_BYTES + 3 * 32 + 1;

    fn retain_scan_boundary(value: usize, maximum: usize) -> bool {
        !cfg!(miri)
            || [
                0,
                1,
                2,
                3,
                7,
                8,
                9,
                15,
                16,
                17,
                31,
                32,
                33,
                63,
                64,
                65,
                127,
                128,
                129,
                511,
                512,
                513,
                2047,
                2048,
                2049,
                NEAR_PROBE_BYTES.saturating_sub(1),
                NEAR_PROBE_BYTES,
                NEAR_PROBE_BYTES + 1,
                maximum.saturating_sub(1),
                maximum,
            ]
            .contains(&value)
    }

    #[test]
    fn byte_set_searches_find_one_hit_at_every_position_length_and_alignment() {
        let mut buffer = [b'x'; BYTE_SET_MAX_LEN + 32];
        for start in (0..32).filter(|start| !cfg!(miri) || [0, 1, 15, 16, 31].contains(start)) {
            for len in (0..=BYTE_SET_MAX_LEN).filter(|len| retain_scan_boundary(*len, BYTE_SET_MAX_LEN)) {
                let input = &mut buffer[start..start + len];
                assert_byte_set_searches_match_naive(input, &(start, len, "absent"));
                for hit in (0..len).filter(|hit| retain_scan_boundary(*hit, len.saturating_sub(1))) {
                    let needle = b"abcd"[hit % 4];
                    input[hit] = needle;
                    assert_byte_set_searches_match_naive(input, &(start, len, hit));
                    let last = len - 1;
                    input[last] = b'a';
                    assert_byte_set_searches_match_naive(input, &(start, len, hit, "decoy"));
                    input[last] = b'x';
                    input[hit] = b'x';
                }
            }
        }
    }

    #[test]
    fn byte_set_searches_match_naive_over_random_sparse_inputs() {
        let mut rng = Rng(0x0DDB_A11C_AFE5_EED5);
        let mut buffer = [0; BYTE_SET_MAX_LEN + 32];
        for _ in 0..if cfg!(miri) { 128 } else { 4096 } {
            let start = usize::try_from(rng.next_u64() % 32).expect("below 32 fits usize");
            let len = usize::try_from(rng.next_u64() % (BYTE_SET_MAX_LEN as u64 + 1)).expect("a bounded length fits usize");
            for byte in &mut buffer {
                // Roughly one byte in 64 is a needle, so most inputs reach the
                // vector blocks and some reach the final block before a hit.
                *byte = if rng.next_u64().is_multiple_of(64) {
                    rng.byte_from(b"abcd")
                } else {
                    rng.byte_from(b"efghxyz,\"\n\r\x00\xff")
                };
            }
            let input = &buffer[start..start + len];
            assert_byte_set_searches_match_naive(input, &input);
        }
    }

    #[test]
    fn find_literal_matches_naive() {
        let mut rng = Rng(0xDEAD_BEEF_CAFE_F00D);
        let alphabet = b"ab";
        for &len in INTERESTING_LENGTHS {
            for _ in 0..if cfg!(miri) { 2 } else { 64 } {
                let input: Vec<u8> = (0..len).map(|_| rng.byte_from(alphabet)).collect();
                for needle in [b"".as_slice(), b"a", b"b", b"ab", b"ba", b"aa", b"abab", b"abba", b"aaaa"] {
                    assert_eq!(
                        find_literal(needle, &input),
                        naive_find_literal(needle, &input),
                        "needle {needle:?} len {len} input {input:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn find_literal_matches_naive_for_generated_shapes_and_offsets() {
        let mut rng = Rng(0xA076_1D64_78BD_642F);
        let alphabet = b"abcd";
        for haystack_len in 0..=160 {
            for needle_len in 0..=haystack_len.min(24) + 1 {
                let input: Vec<u8> = (0..haystack_len).map(|_| rng.byte_from(alphabet)).collect();
                let needle: Vec<u8> = (0..needle_len).map(|_| rng.byte_from(alphabet)).collect();
                let expected = naive_find_literal(&needle, &input);
                assert_eq!(find_literal(&needle, &input), expected, "needle {needle:?}, input {input:?}");
                assert_eq!(
                    Literal::new(needle.as_slice()).find(&input),
                    expected,
                    "prepared needle {needle:?}, input {input:?}"
                );
            }
        }

        for needle in [b"ababaca".as_slice(), b"aaabaaaaab", b"abcabdabca", b"baaaaaaaab", b"cabcaabcab"] {
            for match_at in [0usize, 1, 7, 31, 32, 63, 96] {
                let mut input = vec![b'x'; match_at + needle.len() + 17];
                input[match_at..match_at + needle.len()].copy_from_slice(needle);
                assert_eq!(find_literal(needle, &input), Some(match_at));
            }
        }
    }

    /// Needles on both sides of the two-way threshold, placed at every position
    /// of every input length up to past three vector widths, at every
    /// alignment, among copies of their final byte that the rest of the needle
    /// rejects.
    #[test]
    fn find_literal_finds_needles_at_every_position_length_and_alignment() {
        let mut buffer = [b'x'; BYTE_SET_MAX_LEN + 32];
        for needle_len in [2, 3, 7, 8, 9, 12] {
            let needle = &b"abcdefghijkl"[..needle_len];
            let literal = Literal::new(needle);
            let last = needle[needle_len - 1];
            let decoy = |at: usize| if at.is_multiple_of(3) { last } else { b'x' };
            for start in (0..32).filter(|start| !cfg!(miri) || [0, 1, 15, 16, 31].contains(start)) {
                for len in (0..=BYTE_SET_MAX_LEN).filter(|len| retain_scan_boundary(*len, BYTE_SET_MAX_LEN)) {
                    let input = &mut buffer[start..start + len];
                    for (at, byte) in input.iter_mut().enumerate() {
                        *byte = decoy(at);
                    }
                    assert_eq!(find_literal(needle, input), None, "{needle:?} {start} {len}");
                    assert_eq!(literal.find(input), None, "{needle:?} {start} {len}");
                    let candidate_count = (len + 1).saturating_sub(needle_len);
                    for hit in (0..candidate_count).filter(|hit| retain_scan_boundary(*hit, candidate_count.saturating_sub(1))) {
                        input[hit..hit + needle_len].copy_from_slice(needle);
                        let context = (needle, start, len, hit);
                        assert_eq!(find_literal(needle, input), Some(hit), "{context:?}");
                        assert_eq!(literal.find(input), Some(hit), "{context:?}");
                        for (at, byte) in input.iter_mut().enumerate().skip(hit).take(needle_len) {
                            *byte = decoy(at);
                        }
                    }
                }
            }
        }
    }

    /// The short search at every anchor offset, not only the one the rank
    /// picks, against the naive oracle for every needle and haystack over a
    /// small alphabet.
    #[test]
    fn find_short_matches_naive_at_every_anchor() {
        let max_needle_len = TWO_WAY_MIN_NEEDLE_BYTES.min(5);
        let max_haystack_len = if cfg!(miri) { max_needle_len } else { 9 };
        let haystacks_by_len: Vec<Vec<Vec<u8>>> = (0..=max_haystack_len).map(|len| all_strings(b"ab", len)).collect();
        for needle_len in 2..max_needle_len {
            let limit = if cfg!(miri) { needle_len + 1 } else { 9 };
            for needle in all_strings(b"ab", needle_len) {
                for haystacks in &haystacks_by_len[needle_len..=limit] {
                    for haystack in haystacks {
                        let expected = naive_find_literal(&needle, haystack);
                        for anchor in 0..needle_len {
                            assert_eq!(
                                super::find_short(&needle, anchor, haystack),
                                expected,
                                "needle {needle:?} anchor {anchor} haystack {haystack:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// Every byte string of a given length over `alphabet`, generated in
    /// lexicographic order. Small enough lengths make this genuinely
    /// exhaustive rather than sampled, covering every short periodic shape
    /// and possible match offset.
    fn all_strings(alphabet: &[u8], len: usize) -> Vec<Vec<u8>> {
        let mut all = vec![Vec::new()];
        for _ in 0..len {
            let mut next = Vec::with_capacity(all.len() * alphabet.len());
            for prefix in &all {
                for &byte in alphabet {
                    let mut s = prefix.clone();
                    s.push(byte);
                    next.push(s);
                }
            }
            all = next;
        }
        all
    }

    /// Exhaustively checks `find_literal` against the naive oracle for every
    /// needle of up to 6 bytes over `{a, b}` against every haystack of up to
    /// 10 bytes over `{a, b}`, and every needle of up to 4 bytes over
    /// `{a, b, c}` against every haystack of up to 7 bytes over `{a, b, c}`.
    /// These needles are all shorter than `TWO_WAY_MIN_NEEDLE_BYTES`, so this
    /// covers the empty, one-byte, and short-needle paths only. The two-way
    /// path is covered by
    /// `find_literal_matches_naive_exhaustively_for_two_way_needles`.
    #[test]
    fn find_literal_matches_naive_exhaustively_for_small_inputs() {
        let populations = if cfg!(miri) {
            [(b"ab".as_slice(), 6, 4), (b"abc".as_slice(), 4, 3)]
        } else {
            [(b"ab".as_slice(), 10, 6), (b"abc".as_slice(), 7, 4)]
        };
        for (alphabet, max_haystack_len, max_needle_len) in populations {
            let haystacks_by_len: Vec<Vec<Vec<u8>>> = (0..=max_haystack_len).map(|len| all_strings(alphabet, len)).collect();
            let needles_by_len: Vec<Vec<Vec<u8>>> = (0..=max_needle_len).map(|len| all_strings(alphabet, len)).collect();
            for needles in &needles_by_len {
                for needle in needles {
                    for haystacks in &haystacks_by_len {
                        for haystack in haystacks {
                            assert_eq!(
                                find_literal(needle, haystack),
                                naive_find_literal(needle, haystack),
                                "needle {needle:?} haystack {haystack:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// Exhaustively checks `find_literal` and `Literal::find` against the
    /// naive oracle for every needle of `TWO_WAY_MIN_NEEDLE_BYTES` bytes over
    /// `{a, b}` against every haystack over `{a, b}` that is up to four bytes
    /// longer. Every such needle takes the two-way path, and this covers every
    /// critical factorization a two-symbol needle of that length can have.
    /// Longer needles and haystacks are sampled by the tests below instead,
    /// because enumerating them is too slow for an unoptimized test build.
    #[test]
    fn find_literal_matches_naive_exhaustively_for_two_way_needles() {
        let needle_len = TWO_WAY_MIN_NEEDLE_BYTES;
        let extra_bytes = if cfg!(miri) { 1 } else { 4 };
        let haystacks: Vec<Vec<u8>> = (needle_len..=needle_len + extra_bytes)
            .flat_map(|len| all_strings(b"ab", len))
            .collect();
        for (index, needle) in all_strings(b"ab", needle_len).into_iter().enumerate() {
            if cfg!(miri) && ![0, 1, 17, 85, 136, 170, 254, 255].contains(&index) {
                continue;
            }
            let prepared = Literal::new(needle.as_slice());
            for haystack in &haystacks {
                let expected = naive_find_literal(&needle, haystack);
                assert_eq!(find_literal(&needle, haystack), expected, "needle {needle:?} haystack {haystack:?}");
                assert_eq!(
                    prepared.find(haystack),
                    expected,
                    "prepared needle {needle:?} haystack {haystack:?}"
                );
            }
        }
    }

    /// Two-way needles whose match is lost if `maximal_suffix` treats an equal
    /// byte as smaller in either comparison order, which moves the critical
    /// position.
    #[test]
    fn find_literal_finds_needles_that_need_a_strict_maximal_suffix_order() {
        let cases: [(&[u8], &[u8], usize); 2] = [(b"aabaaaaa", b"bbbabbbaaabaaaaa", 8), (b"aaabaaab", b"aababaaabaaabababbaabb", 5)];
        for (needle, haystack, expected) in cases {
            assert_eq!(naive_find_literal(needle, haystack), Some(expected));
            assert_eq!(
                find_literal(needle, haystack),
                Some(expected),
                "needle {needle:?} haystack {haystack:?}"
            );
            assert_eq!(
                Literal::new(needle).find(haystack),
                Some(expected),
                "prepared needle {needle:?} haystack {haystack:?}"
            );
        }
    }

    /// Checks reference equivalence for periodic needles and critical-position
    /// splits over long repetitive haystacks where most candidate offsets
    /// share a long prefix with the needle before failing.
    #[test]
    fn find_literal_matches_naive_for_periodic_needles_over_repetition() {
        let needles: [&[u8]; 10] = [
            b"aab",
            b"aba",
            b"abab",
            b"ababab",
            b"aabaa",
            b"aaaab",
            b"aaaaa",
            b"abcabc",
            b"abcabcabc",
            b"aaaaaaaaab", // classic naive-worst-case shape: long run, rare tail byte
        ];
        for &len in INTERESTING_LENGTHS {
            for repeat_unit in [b"a".as_slice(), b"ab", b"aab", b"abc"] {
                let haystack: Vec<u8> = repeat_unit.iter().copied().cycle().take(len).collect();
                for &needle in &needles {
                    let expected = naive_find_literal(needle, &haystack);
                    assert_eq!(
                        find_literal(needle, &haystack),
                        expected,
                        "needle {needle:?} unit {repeat_unit:?} len {len}"
                    );
                    assert_eq!(
                        Literal::new(needle).find(&haystack),
                        expected,
                        "prepared needle {needle:?} unit {repeat_unit:?} len {len}"
                    );
                }
            }
        }
    }

    /// Two-way needles that repeat a short unit, sometimes with one byte
    /// changed, against random haystacks over a slightly larger alphabet: the
    /// shapes where a shift by the period carries a partial match forward and
    /// a later skip to the next anchor byte must discard it.
    #[test]
    fn find_literal_matches_naive_for_near_periodic_needles() {
        let mut rng = Rng(0x0123_4567_89AB_CDEF);
        let mut random_below = |bound: usize| usize::try_from(rng.next_u64() % bound as u64).expect("a bounded value fits usize");
        let mut bytes = Rng(0xFEDC_BA98_7654_3210);
        for _ in 0..if cfg!(miri) { 256 } else { 20_000 } {
            let unit_len = 1 + random_below(4);
            let needle_len = TWO_WAY_MIN_NEEDLE_BYTES + random_below(8);
            let haystack_len = needle_len + random_below(24);
            let unit: Vec<u8> = (0..unit_len).map(|_| bytes.byte_from(b"ab")).collect();
            let mut needle: Vec<u8> = unit.iter().copied().cycle().take(needle_len).collect();
            if random_below(2) == 0 {
                needle[random_below(needle_len)] = bytes.byte_from(b"abc");
            }
            let haystack: Vec<u8> = (0..haystack_len).map(|_| bytes.byte_from(b"abc")).collect();
            let expected = naive_find_literal(&needle, &haystack);
            assert_eq!(
                find_literal(&needle, &haystack),
                expected,
                "needle {needle:?} haystack {haystack:?}"
            );
            assert_eq!(
                Literal::new(needle.as_slice()).find(&haystack),
                expected,
                "prepared needle {needle:?} haystack {haystack:?}"
            );
        }
    }

    /// High byte values (including negatives if ever reinterpreted as `i8`)
    /// exercise the same signed/unsigned pitfalls the SIMD scan's
    /// `cast_signed` conversions already guard against, this time through
    /// the two-way engine's anchor and comparison paths.
    #[test]
    fn find_literal_matches_naive_for_non_ascii_bytes() {
        let mut rng = Rng(0x1357_9BDF_2468_ACE0);
        let alphabet: &[u8] = &[0x00, 0x7F, 0x80, 0xC3, 0xFF];
        for &len in INTERESTING_LENGTHS {
            for _ in 0..if cfg!(miri) { 2 } else { 32 } {
                let input: Vec<u8> = (0..len).map(|_| rng.byte_from(alphabet)).collect();
                for needle_len in 0..=5 {
                    let needle: Vec<u8> = (0..needle_len).map(|_| rng.byte_from(alphabet)).collect();
                    assert_eq!(
                        find_literal(&needle, &input),
                        naive_find_literal(&needle, &input),
                        "needle {needle:?} len {len} input {input:?}"
                    );
                }
            }
        }
    }

    /// Checks absence, tail-match, and exact leftmost-match correctness for a
    /// common-prefix / rare-tail needle on a long repetitive haystack
    /// (throughput and regression timing live in
    /// `crates/coseva/benches/literal_search.rs`).
    #[test]
    fn find_literal_stays_fast_on_adversarial_repetition() {
        let length = if cfg!(miri) { 4096 } else { 1_000_000 };
        let haystack_absent = vec![b'a'; length];
        let needle = [b"a".repeat(49), b"z".to_vec()].concat();
        assert_eq!(find_literal(&needle, &haystack_absent), None);

        let mut haystack_present = vec![b'a'; length];
        let match_at = haystack_present.len() - needle.len();
        haystack_present[match_at..].copy_from_slice(&needle);
        assert_eq!(find_literal(&needle, &haystack_present), Some(match_at));

        // A single early, otherwise-invisible match embedded well before the
        // tail must still be the one reported (leftmost match, not just "a
        // match exists").
        let early = if cfg!(miri) { 121 } else { 12345 };
        let late = length - 1000;
        let mut haystack_early = vec![b'a'; length];
        haystack_early[early..early + needle.len()].copy_from_slice(&needle);
        haystack_early[late..late + needle.len()].copy_from_slice(&needle);
        assert_eq!(find_literal(&needle, &haystack_early), Some(early));
    }

    /// `rfind1` searches backwards in widening windows, so a needle further
    /// back than the initial window must still be found, and an input with no
    /// needle at all must widen all the way to the front before giving up.
    #[test]
    fn rfind1_widens_its_window_past_the_first_pass() {
        // Past 128 bytes (one widening), past 512 (two), and past 2048 (three).
        for distance in [200usize, 700, 3000] {
            let mut input = vec![b'.'; distance];
            input[0] = b'x';
            assert_eq!(rfind1(b'x', &input), Some(0), "a needle {distance} bytes back must be found");
            assert_eq!(
                rfind1(b'y', &input),
                None,
                "widening must terminate at the front of a {distance}-byte input"
            );
        }
    }

    /// `rfind1` widens its scan window from 128 bytes by factors of four, and
    /// each widening scans only the newly exposed prefix. A byte dropped at one
    /// of those seams would be invisible to any input shorter than the initial
    /// window, so this walks a single needle across every offset of inputs that
    /// span one, two, and three widenings, plus the exact clamp to `0`.
    #[test]
    fn rfind1_finds_a_needle_at_every_offset_across_widenings() {
        for len in [129usize, 512, 513, 640, 1400, 2049] {
            for at in (0..len).filter(|at| retain_scan_boundary(*at, len - 1)) {
                let mut input = vec![b'.'; len];
                input[at] = b'x';
                assert_eq!(rfind1(b'x', &input), Some(at), "needle at offset {at} of {len} must not be skipped");
            }
        }
    }

    /// The same widening path, checked against the naive scan on inputs dense
    /// with matches, so the *last* occurrence is what comes back rather than
    /// merely some occurrence.
    #[test]
    fn rfind1_matches_naive_past_the_initial_window() {
        let mut rng = Rng(0x2545_F491_4F6C_DD1D);
        let alphabet = b"abc";
        for len in [129usize, 512, 513, 640, 1400, 2049] {
            for _ in 0..if cfg!(miri) { 2 } else { 16 } {
                let input: Vec<u8> = (0..len).map(|_| rng.byte_from(alphabet)).collect();
                for needle in *b"abz" {
                    assert_eq!(
                        rfind1(needle, &input),
                        input.iter().rposition(|&byte| byte == needle),
                        "rfind1 needle {needle} len {len}"
                    );
                }
            }
        }
    }

    #[test]
    fn rfind1_matches_naive() {
        let mut rng = Rng(0x0F0F_0F0F_1111_2222);
        let alphabet = b"abc";
        for &len in INTERESTING_LENGTHS {
            for _ in 0..if cfg!(miri) { 2 } else { 64 } {
                let input: Vec<u8> = (0..len).map(|_| rng.byte_from(alphabet)).collect();
                for needle in *b"abz" {
                    assert_eq!(
                        rfind1(needle, &input),
                        input.iter().rposition(|&byte| byte == needle),
                        "rfind1 needle {needle} len {len} input {input:?}"
                    );
                }
            }
        }
    }

    fn structural_offsets(input: &[u8], first: u8, second: u8, third: u8) -> Vec<usize> {
        let mut offsets = Vec::new();
        for mut block in StructuralBlocks::new(input, first, second, third) {
            while let Some(offset) = block.next_offset() {
                offsets.push(offset);
            }
        }
        offsets
    }

    #[test]
    fn finds_bytes_at_every_block_boundary() {
        for len in 0..=96 {
            let mut input = vec![b'x'; len];
            assert_eq!(find1(b'a', &input), None);
            assert_eq!(find2(b'a', b'b', &input), None);
            assert_eq!(find3_near(b'a', b'b', b'c', &input), None);

            for at in 0..len {
                input[at] = b'a';
                assert_eq!(find1(b'a', &input), Some(at));
                assert_eq!(find2(b'b', b'a', &input), Some(at));
                assert_eq!(find3_near(b'b', b'c', b'a', &input), Some(at));
                input[at] = b'x';
            }
        }
    }

    #[test]
    fn structural_blocks_match_scalar_search() {
        for len in 0usize..=128 {
            let input: Vec<_> = (0..len)
                .map(|index| u8::try_from((index * 37 + len * 11) % 251).expect("value is reduced modulo 251"))
                .collect();
            let expected: Vec<_> = input
                .iter()
                .enumerate()
                .filter_map(|(index, &byte)| (byte == 3 || byte == 71 || byte == 199).then_some(index))
                .collect();
            assert_eq!(structural_offsets(&input, 3, 71, 199), expected);
        }
    }

    #[test]
    fn structural_blocks_find_every_position_and_tail_length() {
        for len in 0usize..=96 {
            let mut input = vec![b'x'; len];
            assert_eq!(structural_offsets(&input, b',', b'"', b'\n'), [] as [usize; 0]);

            for at in 0..len {
                for needle in *b",\"\n" {
                    input[at] = needle;
                    assert_eq!(
                        structural_offsets(&input, b',', b'"', b'\n'),
                        [at],
                        "length {len}, offset {at}, needle {needle}"
                    );
                    input[at] = b'x';
                }
            }
        }
    }

    #[test]
    fn structural_blocks_preserve_dense_offsets() {
        for len in 0usize..=96 {
            let input: Vec<_> = (0..len).map(|index| b",\"\n"[index % 3]).collect();
            assert_eq!(structural_offsets(&input, b',', b'"', b'\n'), (0..len).collect::<Vec<_>>());
        }
    }

    #[test]
    fn structural_search_resume_and_next_match() {
        let input = b"0,2,4,6,8,10,12,14,16,18,20,22,24,26,28,30,32,34,36,38,40,42,44,46,48,50";
        let mut search = StructuralBlocks::new(input, b',', b'"', b'\n');
        let mut first_block = search.next().expect("the structural input contains commas in its first block");

        let mut matches = Vec::new();
        while let Some(m) = first_block.next_match() {
            matches.push(m);
        }
        assert_ne!(matches, [] as [(usize, u8); 0]);
        assert_eq!(first_block.next_match(), None);

        let mut resumed = StructuralBlocks::resume(input, b',', b'"', b'\n', 5);
        let mut resumed_block = resumed
            .next()
            .expect("the resumed structural scan has comma matches after offset 5");
        let (first_offset, byte) = resumed_block
            .next_match()
            .expect("the resumed block contains a comma after offset 5");
        assert!(first_offset >= 5);
        assert_eq!(byte, b',');

        let mut adjacent = StructuralBlock {
            input: b",\"",
            start: 0,
            mask: 0b11,
        };
        assert_eq!(adjacent.next_match(), Some((0, b',')));
        assert_eq!(adjacent.next_match(), Some((1, b'"')));
        assert_eq!(adjacent.next_match(), None);
    }

    #[test]
    fn structural_resume_and_mask_progress_are_exact() {
        let mut input = [b'x'; STRUCTURAL_BLOCK_BYTES * 2 + 1];
        for offset in [0usize, 7, 31, 32, 47, 63, 64] {
            input[offset] = b',';
        }

        let mut search = StructuralBlocks::new(&input, b',', b'"', b'\n');
        let mut first = search.next().expect("first block has matches");
        assert_eq!(first.matches(), 3);
        assert_eq!(
            [first.next_offset(), first.next_offset(), first.next_offset()],
            [Some(0), Some(7), Some(31)]
        );
        assert_eq!(first.next_offset(), None);

        let mut resumed = StructuralBlocks::resume(&input, b',', b'"', b'\n', 31);
        let mut block = resumed.next().expect("resumed block retains offset 31");
        assert_eq!(block.next_match(), Some((31, b',')));
        assert_eq!(block.next_match(), None);

        let second = resumed.next().expect("second whole block has matches");
        assert_eq!(second.matches(), 3);

        let mut tail = resumed.next().expect("one-byte tail has a match");
        assert_eq!(tail.next_offset(), Some(STRUCTURAL_BLOCK_BYTES * 2));
        assert_eq!(tail.next_offset(), None);
        assert!(resumed.next().is_none());

        let mut empty = StructuralBlock {
            input: &input,
            start: 0,
            mask: 0,
        };
        assert_eq!(empty.next_offset(), None);
        assert_eq!(empty.next_match(), None);

        let no_matches = [b'x'; STRUCTURAL_BLOCK_BYTES * 2 + 1];
        assert!(StructuralBlocks::new(&no_matches, b',', b'"', b'\n').next().is_none());

        let mut boundary = [b'x'; STRUCTURAL_BLOCK_BYTES];
        boundary[30] = b',';
        boundary[31] = b',';
        let mut resumed = StructuralBlocks::resume(&boundary, b',', b'"', b'\n', 31);
        let mut block = resumed.next().expect("offset 31 remains");
        assert_eq!(block.next_offset(), Some(31));
        assert_eq!(block.next_offset(), None);
    }
}
