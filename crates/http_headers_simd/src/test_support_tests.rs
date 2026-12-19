// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::test_support::{BYTE_BOUNDARIES, case_partners, lanes, probe_bytes, probe_lanes, reduce_miri_probes};

fn assert_lanes(length: usize, reduced: bool, expected: &[usize]) {
    let mut actual = probe_lanes(length, reduced).collect::<std::vec::Vec<_>>();
    actual.sort_unstable();
    assert_eq!(actual, expected);
}

#[cfg(all(miri, not(anvil_miri_exhaustive)))]
#[test]
fn configured_pr_miri_uses_reduced_probe_policy() {
    assert!(reduce_miri_probes());
    let mut actual = lanes(66).collect::<std::vec::Vec<_>>();
    actual.sort_unstable();
    assert_eq!(actual, [0, 15, 16, 31, 32, 63, 64, 65]);
    assert_eq!(case_partners(b'A').count(), 5);
}

#[cfg(any(not(miri), anvil_miri_exhaustive))]
#[test]
fn configured_exhaustive_mode_uses_full_probe_policy() {
    assert!(!reduce_miri_probes());
    let mut actual = lanes(65).collect::<std::vec::Vec<_>>();
    actual.sort_unstable();
    assert_eq!(actual, (0..65).collect::<std::vec::Vec<_>>());
    assert_eq!(case_partners(b'A').count(), 256);
}

#[test]
#[cfg_attr(
    all(miri, not(anvil_miri_exhaustive)),
    ignore = "test-helper verification for native exhaustive probes; runs natively and under cargo careful"
)]
fn native_probes_keep_every_byte_in_every_lane() {
    for length in [16, 17, 31, 32, 33, 48, 49] {
        assert_lanes(length, false, &(0..length).collect::<std::vec::Vec<_>>());
        for lane in 0..length {
            assert!(probe_bytes(length, lane, false).eq(u8::MIN..=u8::MAX));
        }
    }
}

#[test]
#[cfg_attr(
    all(miri, not(anvil_miri_exhaustive)),
    ignore = "test-helper verification for reduced probe tables; runs natively and under cargo careful"
)]
fn reduced_probes_keep_byte_classes_and_vector_boundaries() {
    assert_lanes(1, true, &[0]);
    assert_lanes(17, true, &[0, 15, 16]);
    assert_lanes(66, true, &[0, 15, 16, 31, 32, 63, 64, 65]);
    for length in [16, 17, 31, 32, 33, 48, 49] {
        for lane in 0..length {
            let probes: std::vec::Vec<_> = probe_bytes(length, lane, true).collect();
            assert!(BYTE_BOUNDARIES.iter().all(|byte| probes.contains(byte)));
        }
    }
    for length in [32, 33] {
        for lane in [0, 15, 16, 31] {
            assert!(probe_bytes(length, lane, true).eq(u8::MIN..=u8::MAX));
        }
        for lane in [0, 15] {
            assert!(probe_bytes(16, lane, true).eq(u8::MIN..=u8::MAX));
        }
    }
    assert!(probe_bytes(33, 32, true).eq(u8::MIN..=u8::MAX));
    assert!(probe_bytes(33, 1, true).count() < 256);
}
