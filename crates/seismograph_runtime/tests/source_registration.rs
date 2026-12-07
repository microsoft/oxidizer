// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime source registration contract.

#[test]
fn building_a_registered_runtime_adds_its_snapshot_source() {
    let _runtime = seismograph_runtime::Runtime::builder("registered-source").build();

    let encoded = seismograph::snapshot(seismograph::snapshot::SnapshotOptions::new()).unwrap();
    let decoded = seismograph::snapshot::decode(encoded.as_bytes()).unwrap();

    assert!(
        decoded
            .sources
            .iter()
            .any(|source| source.id == seismograph_runtime::snapshot::source::ID)
    );
}
