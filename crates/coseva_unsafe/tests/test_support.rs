// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Scoped CPU-feature override behavior.

#![cfg(any(target_arch = "x86", target_arch = "x86_64"))]

use coseva_unsafe::search::{X86_FEAT_AVX2, x86_features};
use coseva_unsafe::test_support::{without_avx2, without_x86_features};
#[cfg(target_arch = "x86_64")]
use coseva_unsafe::xxh3::Avx2Xxh3;

#[cfg(target_arch = "x86_64")]
#[test]
#[should_panic(expected = "AVX2 must be available to construct Avx2Xxh3")]
fn direct_hasher_construction_rejects_a_cpu_without_avx2() {
    without_avx2(Avx2Xxh3::new);
}

#[cfg(target_arch = "x86_64")]
#[test]
#[should_panic(expected = "AVX2 must be available to construct Avx2Xxh3")]
fn default_hasher_construction_rejects_a_cpu_without_avx2() {
    without_avx2(Avx2Xxh3::default);
}

#[test]
fn feature_masks_nest_without_affecting_other_threads() {
    let original = x86_features();
    without_avx2(|| {
        assert_eq!(x86_features(), original & !X86_FEAT_AVX2);
        without_x86_features(u8::MAX, || {
            assert_eq!(x86_features(), 0);
            assert_eq!(std::thread::spawn(x86_features).join().unwrap(), original);
        });
        assert_eq!(x86_features(), original & !X86_FEAT_AVX2);
    });
    assert_eq!(x86_features(), original);
}

#[test]
fn a_panicking_feature_scope_restores_the_previous_mask() {
    let original = x86_features();
    let failure = std::panic::catch_unwind(|| {
        without_x86_features(u8::MAX, || {
            assert_eq!(x86_features(), 0);
            panic!("scope exit");
        });
    });
    assert_eq!(failure.unwrap_err().downcast_ref::<&str>(), Some(&"scope exit"));
    assert_eq!(x86_features(), original);
}
