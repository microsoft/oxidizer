// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Isolated cold-cache concurrency test for `x86_features()`.
//!
//! Because this file compiles into its own integration test binary with a
//! single test, `X86_FEATURE_CACHE` starts at `0` (uninitialized) when the
//! worker threads release from the barrier.

#![cfg(all(any(target_arch = "x86", target_arch = "x86_64"), feature = "std"))]

use std::sync::{Arc, Barrier};
use std::thread;

use coseva_unsafe::search::{X86_FEAT_AVX2, X86_FEAT_BMI1, X86_FEAT_BMI2, X86_FEAT_PCLMULQDQ, X86_FEAT_POPCNT, x86_features};

#[test]
fn concurrent_cold_cache_x86_feature_detection_is_consistent() {
    const THREADS: usize = 8;
    let barrier = Arc::new(Barrier::new(THREADS));
    let handles: Vec<_> = (0..THREADS)
        .map(|_| {
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                barrier.wait();
                x86_features()
            })
        })
        .collect();

    let mut results = Vec::with_capacity(THREADS);
    for handle in handles {
        results.push(handle.join().expect("feature detection thread should not panic"));
    }

    let first = results[0];
    assert_ne!(first, 0, "initialized x86 feature cache must be non-zero");
    for &mask in &results[1..] {
        assert_eq!(mask, first, "all threads must observe the exact same feature mask");
    }
    assert_eq!(x86_features(), first, "subsequent cached reads must match");
    assert_eq!((first & X86_FEAT_AVX2) != 0, std::is_x86_feature_detected!("avx2"));
    assert_eq!((first & X86_FEAT_BMI1) != 0, std::is_x86_feature_detected!("bmi1"));
    assert_eq!((first & X86_FEAT_BMI2) != 0, std::is_x86_feature_detected!("bmi2"));
    assert_eq!((first & X86_FEAT_POPCNT) != 0, std::is_x86_feature_detected!("popcnt"));
    assert_eq!((first & X86_FEAT_PCLMULQDQ) != 0, std::is_x86_feature_detected!("pclmulqdq"));
}
