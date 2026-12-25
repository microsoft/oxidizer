// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Exercises owned source payloads through the public snapshot API.

use seismograph::snapshot::{self, SnapshotOptions, SourceId, SourceSnapshot};

#[test]
#[cfg_attr(
    miri,
    ignore = "the test writes and reads native filesystem paths to verify output and OS errors; native and cargo careful retain file persistence coverage"
)]
fn snapshot_file_persistence_uses_the_caller_path() {
    use std::error::Error;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("snapshot.bin");
    let encoded = seismograph::snapshot(SnapshotOptions::default()).unwrap();

    encoded.write_file(&path).unwrap();

    assert_eq!(std::fs::read(&path).unwrap(), encoded.as_bytes());

    let missing_parent = directory.path().join("missing").join("snapshot.bin");
    let error = encoded.write_file(&missing_parent).unwrap_err();
    let source = error.source().unwrap().downcast_ref::<std::io::Error>().unwrap();
    assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
    assert_eq!(
        error.to_string(),
        format!("failed to write seismograph snapshot to {}: {source}", missing_parent.display())
    );
}

#[test]
#[cfg(feature = "test-util")]
fn invalid_utf8_source_name_is_rejected() {
    use seismograph::recorder::event::{EventClock, Events};
    use seismograph::snapshot::{DecodedSnapshot, test_util};

    let fixture = {
        let mut updated = DecodedSnapshot::default();
        updated.events = {
            let mut updated = Events::default();
            updated.clock = EventClock::CURRENT;
            updated
        };
        updated.sources = vec![SourceSnapshot::new(SourceId::new(1), "source", 1).data(b"captured".to_vec())];
        updated
    };
    let encoded = test_util::encode(&fixture).unwrap();
    let mut bytes = encoded.as_bytes().to_vec();
    assert_eq!(snapshot::decode(&bytes).unwrap().sources, fixture.sources);

    let mut body = miniz_oxide::inflate::decompress_to_vec_zlib(&bytes[12..]).expect("the valid fixture body must decompress");
    let name_offset = body.windows(b"source".len()).rposition(|value| value == b"source").unwrap();
    body[name_offset] = 0xff;
    bytes.truncate(12);
    bytes.extend_from_slice(&miniz_oxide::deflate::compress_to_vec_zlib(&body, 1));

    assert_eq!(
        snapshot::decode(&bytes).unwrap_err().to_string(),
        "the seismograph snapshot is malformed or unsupported"
    );
}
