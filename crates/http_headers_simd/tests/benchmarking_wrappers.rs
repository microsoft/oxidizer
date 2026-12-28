// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration coverage for the private benchmarking wrapper API.

use http_headers_simd::benchmarking;

#[test]
fn neon_wrapper_reports_eligibility_and_validation() {
    #[cfg(target_arch = "aarch64")]
    let available = std::arch::is_aarch64_feature_detected!("neon");
    #[cfg(not(target_arch = "aarch64"))]
    let available = false;
    assert_eq!(
        benchmarking::is_simple_uri_path_neon(b"/abcdefghijklmnop"),
        available.then_some(true)
    );
    assert_eq!(
        benchmarking::is_simple_uri_path_neon(b"/abcdef ghijklmnop"),
        available.then_some(false)
    );
    assert_eq!(benchmarking::is_simple_uri_path_neon(b"/short"), None);
}

#[test]
fn range_payload_occupies_every_mask_lane() {
    assert!(benchmarking::scan_byte_range_set_scalar(b"123456789012345-", 0));
    assert!(benchmarking::scan_byte_range_set_scalar(b"bytes=0-", 6));
    assert!(!benchmarking::scan_byte_range_set_scalar(b"bytes=0-", 7));
}

#[test]
fn benchmark_wrappers_report_eligibility() {
    assert!(benchmarking::scan_byte_range_set_scalar(b"bytes=1-2", 6));
    assert_eq!(benchmarking::is_simple_uri_path_sse2(b"relativeaaaaaaaa"), None);
    for length in [15, 16, 17, 32, 33] {
        let mut input = vec![b'a'; length];
        input[0] = b'/';
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            assert_eq!(
                benchmarking::is_simple_uri_path_sse2(&input),
                (length >= 16 && std::is_x86_feature_detected!("sse2")).then_some(true)
            );
            assert_eq!(
                benchmarking::is_simple_uri_path_ssse3(&input),
                (length >= 16 && std::is_x86_feature_detected!("ssse3")).then_some(true)
            );
            assert_eq!(
                benchmarking::is_simple_uri_path_sse42(&input),
                (length >= 16 && std::is_x86_feature_detected!("sse4.2")).then_some(true)
            );
        }
    }
}
