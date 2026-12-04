// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Disabled runtime source-registration contract.

#[test]
fn building_a_disabled_runtime_does_not_add_a_snapshot_source() {
    let _runtime = seismograph_runtime::Runtime::disabled("disabled-source");

    let encoded = seismograph::snapshot(seismograph::snapshot::SnapshotOptions::new()).unwrap();
    let decoded = seismograph::snapshot::decode(encoded.as_bytes()).unwrap();

    assert!(
        decoded
            .sources
            .iter()
            .all(|source| source.id != seismograph_runtime::snapshot::source::ID)
    );
}
