// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Snapshot source registration behavior.
//!
//! This target requires a clean process-wide source registry because this test asserts
//! the complete decoded source list. Keep it isolated from tests that register other
//! sources; serial execution cannot undo a persistent source registration.

use seismograph::snapshot::{self, SnapshotContext, SnapshotOptions, Source, SourceData, SourceId, SourceSnapshot};

static SOURCE: Source = Source::new(SourceId::new(1), "source", 1, capture);
static ANOTHER_SOURCE: Source = Source::new(SourceId::new(2), "another source", 2, capture);

fn capture(_context: SnapshotContext<'_>) -> Result<SourceData, seismograph::Error> {
    SourceData::copy_from(b"captured")
}

#[test]
fn each_registered_source_is_captured_once_even_if_registered_again() {
    snapshot::register_source(&SOURCE);
    snapshot::register_source(&ANOTHER_SOURCE);
    snapshot::register_source(&SOURCE);
    let encoded = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    let mut decoded = std::thread::spawn(move || snapshot::decode(encoded.as_bytes()).unwrap())
        .join()
        .unwrap();
    decoded.sources.sort_unstable_by_key(|source| source.id.get());
    assert_eq!(
        decoded.sources,
        [
            SourceSnapshot::new(SourceId::new(1), "source", 1).data(b"captured".to_vec()),
            SourceSnapshot::new(SourceId::new(2), "another source", 2).data(b"captured".to_vec()),
        ]
    );
}
