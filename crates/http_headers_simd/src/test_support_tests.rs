// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::test_support::{BYTE_BOUNDARIES, lanes, probe_bytes, probe_lanes};

#[test]
fn configured_lanes_match_the_selected_probe_policy() {
    assert!(lanes(65).eq(probe_lanes(65, cfg!(miri))));
}

#[test]
fn native_probes_keep_every_byte_in_every_lane() {
    for length in [16, 17, 31, 32, 33, 48, 49] {
        assert!(probe_lanes(length, false).eq(0..length));
        for lane in 0..length {
            assert!(probe_bytes(length, lane, false).eq(u8::MIN..=u8::MAX));
        }
    }
}

#[test]
fn reduced_probes_keep_byte_classes_and_vector_boundaries() {
    assert!(probe_lanes(1, true).eq([0]));
    assert!(probe_lanes(17, true).eq([0, 15, 16]));
    assert!(probe_lanes(65, true).eq([0, 15, 16, 31, 32, 63, 64]));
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
