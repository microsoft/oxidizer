// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! URI backend oracle checks across selected vector boundaries.

use http_headers_simd::benchmarking::{is_simple_uri_path_sse2, is_simple_uri_path_sse42, is_simple_uri_path_ssse3};
use http_headers_simd::is_simple_uri_path;
use http_headers_simd_testing::{lane_bytes, lanes};

#[test]
#[cfg_attr(
    miri,
    ignore = "exhaustive lane-by-byte URI backend mutation sweep; http_headers_simd unit tests cover x86 URI kernels under Miri"
)]
fn uri_backends_match_rfc_grammar_at_selected_vector_boundaries() {
    for length in [16, 17, 23, 24, 31, 32, 33, 47, 48, 49, 63, 64, 65, 79, 80] {
        for lane in lanes(length).filter(|lane| *lane != 0) {
            let mut input = vec![b'a'; length];
            input[0] = b'/';
            for byte in lane_bytes(length, lane) {
                input[lane] = byte;
                let allowed = byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/?#".contains(&byte);
                let expected = allowed && !(lane == 1 && byte == b'/');
                assert_eq!(is_simple_uri_path(&input), expected, "{length}/{lane}/{byte}");
                for actual in [
                    is_simple_uri_path_sse2(&input),
                    is_simple_uri_path_ssse3(&input),
                    is_simple_uri_path_sse42(&input),
                ]
                .into_iter()
                .flatten()
                {
                    assert_eq!(actual, expected, "{length}/{lane}/{byte}");
                }
            }
            input[lane] = b'#';
            if lane + 1 < length {
                input[length - 1] = b'#';
                assert!(!is_simple_uri_path(&input));
                for actual in [
                    is_simple_uri_path_sse2(&input),
                    is_simple_uri_path_ssse3(&input),
                    is_simple_uri_path_sse42(&input),
                ]
                .into_iter()
                .flatten()
                {
                    assert!(!actual, "{length}/{lane}");
                }
            }
        }
    }
}
