// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Coverage for the `benchmarking`-gated primitives exposed by [`coseva::benchmark`].
//!
//! These wrappers exist so the benchmark harnesses can time individual engine
//! primitives in isolation. They are still shipped code, so they get the same
//! behavioral testing as the rest of the crate.

use coseva::benchmark::{
    dispatch_arm, escape_double_quote, needs_csv_quotes, needs_quotes, needs_quotes_blocks, needs_quotes_words, scan_scalar, scan_selected,
    unquoted_escape,
};
use coseva::config::RecordEnding;

/// Builds an input long enough to drive the vectorized scanner through several
/// full blocks plus a partial trailing one.
fn long_input() -> Vec<u8> {
    let mut input = Vec::new();
    for row in 0..37 {
        for column in 0..5 {
            if column > 0 {
                input.push(b',');
            }
            if row % 3 == 0 {
                input.push(b'"');
                input.extend_from_slice(b"quoted");
                input.push(b'"');
            } else {
                input.extend_from_slice(b"plain");
            }
        }
        input.push(b'\n');
    }
    input
}

#[test]
#[cfg(feature = "parallel")]
fn boundary_benchmark_honors_requested_chunking_without_changing_record_counts() {
    use std::collections::BTreeSet;

    use coseva::benchmark::parallel_boundaries;

    let rows = 127_usize;
    let input = b"a\n".repeat(rows);
    for wanted in [1_usize, 2, 3, 7, 128] {
        let stride = input.len().div_ceil(wanted);
        let mut starts = BTreeSet::from([0]);
        for target in (stride..input.len()).step_by(stride) {
            let start = target.div_ceil(2) * 2;
            if start < input.len() {
                starts.insert(start);
            }
        }
        assert_eq!(
            parallel_boundaries(&input, wanted),
            (starts.len(), u64::try_from(rows).expect("row count")),
            "wanted {wanted}"
        );
    }
}

#[test]
fn scan_scalar_counts_every_structural_byte() {
    assert_eq!(scan_scalar(b"a,b\n\"c\"", b',', b'"', b'\n'), 4);
}

#[test]
fn scan_scalar_counts_nothing_in_input_without_structural_bytes() {
    assert_eq!(scan_scalar(b"abcdef", b',', b'"', b'\n'), 0);
}

#[test]
fn scan_scalar_counts_nothing_in_empty_input() {
    assert_eq!(scan_scalar(b"", b',', b'"', b'\n'), 0);
}

#[test]
fn scan_scalar_honors_a_custom_structural_alphabet() {
    assert_eq!(scan_scalar(b"a;b'c\rd,e", b';', b'\'', b'\r'), 3);
}

#[test]
fn scan_selected_agrees_with_scan_scalar() {
    let input = long_input();
    assert_eq!(scan_selected(&input, b',', b'"', b'\n'), scan_scalar(&input, b',', b'"', b'\n'));
}

#[test]
fn scan_selected_agrees_with_scan_scalar_on_custom_structurals() {
    let mut input = long_input();
    for byte in &mut input {
        match *byte {
            b',' => *byte = b';',
            b'"' => *byte = b'\'',
            b'\n' => *byte = b'\r',
            _ => {}
        }
    }

    assert_eq!(scan_selected(&input, b';', b'\'', b'\r'), scan_scalar(&input, b';', b'\'', b'\r'));
}

#[test]
fn scan_selected_agrees_with_scan_scalar_at_every_input_length() {
    let input = long_input();
    for length in 0..input.len() {
        if cfg!(miri) && length > 129 && length + 65 < input.len() {
            continue;
        }
        let prefix = &input[..length];
        assert_eq!(
            scan_selected(prefix, b',', b'"', b'\n'),
            scan_scalar(prefix, b',', b'"', b'\n'),
            "scanners disagree on a {length}-byte prefix"
        );
    }
}

/// Every record ending the quoting predicate distinguishes: `Newline` and
/// `CrLf` both scan for `\n` and `\r`, a `Byte` ending scans for itself alone.
const ENDINGS: [RecordEnding; 3] = [RecordEnding::Newline, RecordEnding::CrLf, RecordEnding::Byte(b';')];

/// The bytes that force quoting under `ending`, so a test can assert both that
/// each one is caught and that nothing else is.
fn structural_bytes(ending: RecordEnding) -> Vec<u8> {
    let mut bytes = vec![b',', b'"'];
    match ending {
        RecordEnding::Newline | RecordEnding::CrLf => bytes.extend_from_slice(b"\n\r"),
        RecordEnding::Byte(byte) => bytes.push(byte),
    }
    bytes
}

#[test]
fn the_dispatch_arm_names_the_kernels_it_reports_reachable() {
    let arm = dispatch_arm();
    assert_eq!(
        arm.name(),
        match (arm.avx2(), arm.bmi2(), arm.neon()) {
            (_, _, true) => "neon",
            (true, true, false) => "avx2+bmi2",
            (true, false, false) => "avx2",
            (false, _, false) => "scalar",
        }
    );
    // BMI2 without AVX2 reaches no kernel this crate has, so it must not be
    // reported as a distinct arm; a gate keyed on the name would otherwise
    // treat two identical configurations as different.
    assert!(matches!(arm.name(), "avx2+bmi2" | "avx2" | "neon" | "scalar"));
    assert_eq!(
        arm.neon(),
        cfg!(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))
    );
}

#[test]
fn the_dispatch_arm_agrees_with_the_scanner_it_describes() {
    // Verify that `dispatch_arm()` matches runtime CPU feature detection on
    // this target and that `scan_selected` agrees with `scan_scalar` on both
    // short tail inputs and multi-block (>64-byte) inputs that enter the SIMD
    // block loop when available.
    let short = b"a,b,c\nd,e,f\n";
    let multi_block = b"col1,\"quoted,field\",col3,col4\n".repeat(8);
    for input in [short.as_slice(), multi_block.as_slice()] {
        assert_eq!(scan_selected(input, b',', b'"', b'\n'), scan_scalar(input, b',', b'"', b'\n'));
    }

    let arm = dispatch_arm();
    #[cfg(target_arch = "x86_64")]
    {
        assert_eq!(arm.avx2(), std::arch::is_x86_feature_detected!("avx2"));
        assert_eq!(arm.bmi2(), std::arch::is_x86_feature_detected!("bmi2"));
        assert!(!arm.neon());
    }
    #[cfg(target_arch = "x86")]
    {
        assert_eq!(arm.avx2(), std::arch::is_x86_feature_detected!("avx2"));
        assert!(!arm.bmi2());
        assert!(!arm.neon());
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        assert!(!arm.avx2());
        assert!(!arm.bmi2());
        assert_eq!(arm.name(), if arm.neon() { "neon" } else { "scalar" });
    }
}

#[test]
fn needs_quotes_leaves_a_plain_field_unquoted() {
    for ending in ENDINGS {
        assert!(!needs_quotes(ending, b"plain"), "{ending:?}");
        assert!(!needs_quotes(ending, b""), "{ending:?}");
    }
}

#[test]
fn needs_quotes_requires_quoting_for_structural_bytes() {
    for ending in ENDINGS {
        for structural in structural_bytes(ending) {
            let field = [b'a', structural, b'b'];
            assert!(needs_quotes(ending, &field), "{structural:?} under {ending:?}");
        }
    }
}

#[test]
fn a_byte_record_ending_does_not_quote_for_a_newline() {
    // The three-needle arm exists precisely because a `Byte` ending has no
    // interest in `\n` or `\r`, and quoting for them would be wrong rather
    // than merely wasteful.
    let ending = RecordEnding::Byte(b';');
    assert!(!needs_quotes(ending, b"a\nb"));
    assert!(!needs_quotes(ending, b"a\rb"));
    assert!(!needs_quotes(ending, &[b'\n'; 64]));
    assert!(needs_quotes(ending, b"a;b"));
}

#[test]
fn needs_quotes_finds_a_structural_byte_at_every_position_and_width() {
    // The quoting scan hands whole SIMD blocks to the vectorized searcher and
    // sweeps the leftover bytes with a word-at-a-time loop. A seam between
    // those two passes would silently leave a field unquoted, so every offset
    // either side of a block boundary is checked explicitly.
    //
    // Both arms are checked at every width, not just at the widths the
    // threshold would pick them at. Each is correct everywhere -- that is what
    // lets `benches/needs_quotes.rs` price them against each other at one
    // width -- so a change that moved the threshold must not be able to expose
    // an arm that was only ever right on its own side of it.
    type Scan = fn(RecordEnding, &[u8]) -> bool;
    let scans: [(&str, Scan); 3] = [
        ("dispatch", needs_quotes),
        ("blocks", needs_quotes_blocks),
        ("words", needs_quotes_words),
    ];

    for ending in ENDINGS {
        let structurals = structural_bytes(ending);
        for width in 0..200_usize {
            if cfg!(miri) && ![0, 1, 7, 8, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129, 199].contains(&width) {
                continue;
            }
            let mut field = vec![b'x'; width];
            if ending == RecordEnding::Newline {
                assert!(!needs_csv_quotes(&field), "clean CSV field of {width} bytes");
            }
            for (name, scan) in scans {
                assert!(!scan(ending, &field), "{name}: clean field of {width} bytes");

                for &structural in &structurals {
                    for at in 0..width {
                        field[at] = structural;
                        assert!(
                            scan(ending, &field),
                            "{name}: {structural:?} at {at} of {width} bytes under {ending:?}"
                        );
                        if ending == RecordEnding::Newline {
                            assert!(needs_csv_quotes(&field), "CSV: {structural:?} at {at} of {width} bytes");
                        }
                        field[at] = b'x';
                    }
                }
            }
        }
    }
}

#[test]
fn unquoted_escape_preserves_prefixes_and_matches_scalar_oracle() {
    for width in [0, 1, 7, 8, 31, 32, 63, 64, 127, 128, 129, 255, 256] {
        let sparse = b"\\],-\"\x23\n\x0b\r\x0c";
        for field in [
            vec![b'x'; width],
            sparse.iter().copied().chain(std::iter::repeat(b'x')).take(width).collect(),
            vec![b','; width],
        ] {
            let mut expected = b"prefix:".to_vec();
            for &byte in &field {
                if b"\\,\"\n\r".contains(&byte) {
                    expected.push(b'\\');
                }
                expected.push(byte);
            }
            let mut actual = b"prefix:".to_vec();
            unquoted_escape(&mut actual, &field);
            assert_eq!(actual, expected, "field: {field:?}");
        }
    }
}

#[test]
fn escape_double_quote_reports_the_encoded_length_of_each_repetition() {
    // `a"b` encodes as `"a""b"`, which is six bytes.
    assert_eq!(escape_double_quote(b"a\"b", 1), 6);
    assert_eq!(escape_double_quote(b"a\"b", 3), 18);
}

#[test]
fn escape_double_quote_still_wraps_a_field_needing_no_escaping() {
    assert_eq!(escape_double_quote(b"plain", 1), 7);
    assert_eq!(escape_double_quote(b"", 1), 2);
}

#[test]
fn escape_double_quote_encodes_nothing_for_zero_repetitions() {
    assert_eq!(escape_double_quote(b"a\"b", 0), 0);
}
