// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration coverage for the private test utility exports of `http_headers_simd`.

use http_headers_simd::{Backend, backend, backend_for, simd_threshold};

#[test]
fn test_util_exports_backend_queries_and_thresholds() {
    let active = backend();
    let threshold = simd_threshold();
    // Match the architecture-specific shared cutoff documented by `simd_threshold`.
    let expected_threshold = if cfg!(any(target_arch = "x86", target_arch = "x86_64")) {
        16
    } else {
        32
    };
    assert_eq!(threshold, expected_threshold);

    // Below threshold, `backend_for` always falls back to scalar.
    assert_eq!(backend_for(0), Backend::Scalar);
    assert_eq!(backend_for(threshold.saturating_sub(1)), Backend::Scalar);

    // At and above threshold, `backend_for` reports the active backend.
    assert_eq!(backend_for(threshold), active);
    assert_eq!(backend_for(threshold + 64), active);

    // `Backend` implements Copy and Eq.
    let copied = active;
    assert_eq!(copied, active);
}
