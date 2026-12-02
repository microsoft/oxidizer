// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public backend-specific heap inventory contracts.

#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

mod snapshots;

use seismograph::recorder::thread::ThreadId;
use seismograph::snapshot::{DecodedSnapshot, SourceSnapshot};
use seismograph_model::Model;
use seismograph_rallocator::snapshot::{self, BackendState, Header, Snapshot};
use seismograph_rallocator::{mimalloc, native, snmalloc, source};

fn source_snapshot(id: seismograph::snapshot::SourceId, value: &Snapshot) -> SourceSnapshot {
    let mut data = vec![0; snapshot::encoded_len(value).unwrap()];
    snapshot::encode(value, &mut data).unwrap();
    SourceSnapshot {
        id,
        name: "allocator".into(),
        schema_version: snapshot::SCHEMA_VERSION,
        data,
    }
}

fn native_snapshot() -> Snapshot {
    let mut global = native::GlobalState {
        reserved_bytes: u64::MAX,
        pagemap_reserved_bytes: 17,
        ..native::GlobalState::default()
    };
    global.ranges.counts[63] = u64::MAX;
    Snapshot {
        header: Header {
            owner_count: 1,
            owners_complete: true,
            publication_enabled: true,
            ..Header::default()
        },
        backend: BackendState::Snmalloc(snmalloc::State {
            owners: vec![native::Owner {
                id: 1,
                generation: 1,
                leased: true,
                source: native::ObservationSource::Unobserved,
                observation: None,
            }],
            global,
        }),
    }
}

fn mimalloc_snapshot() -> Snapshot {
    Snapshot {
        header: Header {
            owner_count: 1,
            owners_complete: true,
            ..Header::default()
        },
        backend: BackendState::Mimalloc(mimalloc::State {
            owners: vec![mimalloc::Owner {
                id: 2,
                active: true,
                source: mimalloc::ObservationSource::Unobserved,
                observation: None,
            }],
            global: mimalloc::GlobalState {
                reserved_bytes: u64::MAX,
                os_reserved_bytes: u64::MAX,
                ..mimalloc::GlobalState::default()
            },
        }),
    }
}

#[test]
fn missing_empty_and_distinct_backend_sources_remain_distinct() {
    let missing = Model::from_snapshot(DecodedSnapshot::default()).unwrap();
    assert!(missing.heaps().native().is_none());
    assert!(missing.heaps().mimalloc().is_none());

    let empty = Snapshot {
        header: Header::default(),
        backend: BackendState::Snmalloc(snmalloc::State::default()),
    };
    let empty = Model::from_snapshot(DecodedSnapshot {
        sources: vec![source_snapshot(source::ID, &empty)],
        ..DecodedSnapshot::default()
    })
    .unwrap();
    assert!(empty.heaps().native().is_some());
    assert!(empty.heaps().native().unwrap().owners().is_empty());

    let both = Model::from_snapshot(DecodedSnapshot {
        sources: vec![
            source_snapshot(source::ID, &native_snapshot()),
            source_snapshot(source::MIMALLOC_ID, &mimalloc_snapshot()),
        ],
        ..DecodedSnapshot::default()
    })
    .unwrap();
    let native = both.heaps().native().unwrap();
    let mimalloc = both.heaps().mimalloc().unwrap();
    snapshots::assert_debug_snapshot!(
        "heap_domains",
        (
            native.summary(),
            native.global(),
            native.owners(),
            mimalloc.summary(),
            mimalloc.global(),
            mimalloc.owners(),
        )
    );
    assert_eq!(native.owners()[0].id(), 1);
    assert_eq!(mimalloc.owners()[0].id(), 2);
    assert_eq!(native.summary().reserved_bytes(), u64::MAX);
    assert_eq!(mimalloc.summary().os_reserved_bytes(), u128::from(u64::MAX) * 2);
    assert_eq!(native.summary().cached_range_bytes(), u128::from(u64::MAX) << 63);
    assert_eq!(both.capture().sources().len(), 2);
}

#[test]
fn owner_wrappers_keep_freshness_and_normalize_recorder_threads() {
    let observation = |generation, thread_id| native::Observation {
        generation,
        thread_id,
        ..native::Observation::EMPTY
    };
    let native = Snapshot {
        header: Header {
            owner_count: 2,
            owners_complete: true,
            ..Header::default()
        },
        backend: BackendState::Snmalloc(snmalloc::State {
            owners: vec![
                native::Owner {
                    id: 1,
                    generation: 2,
                    leased: false,
                    source: native::ObservationSource::IdleInspection,
                    observation: Some(observation(2, 0)),
                },
                native::Owner {
                    id: 2,
                    generation: 3,
                    leased: true,
                    source: native::ObservationSource::Published,
                    observation: Some(observation(3, 7)),
                },
            ],
            global: native::GlobalState::default(),
        }),
    };
    let mimalloc = Snapshot {
        header: Header {
            owner_count: 1,
            owners_complete: true,
            ..Header::default()
        },
        backend: BackendState::Mimalloc(mimalloc::State {
            owners: vec![mimalloc::Owner {
                id: 3,
                active: false,
                source: mimalloc::ObservationSource::Published,
                observation: Some(mimalloc::Observation {
                    thread_id: 9,
                    ..mimalloc::Observation::EMPTY
                }),
            }],
            global: mimalloc::GlobalState::default(),
        }),
    };
    let model = Model::from_snapshot(DecodedSnapshot {
        sources: vec![
            source_snapshot(source::ID, &native),
            source_snapshot(source::MIMALLOC_ID, &mimalloc),
        ],
        ..DecodedSnapshot::default()
    })
    .unwrap();
    let native = model.heaps().native().unwrap();
    let mimalloc = model.heaps().mimalloc().unwrap();

    assert_eq!(
        native
            .owners()
            .iter()
            .map(|owner| (owner.freshness(), owner.observation().unwrap().thread_id()))
            .collect::<Vec<_>>(),
        [
            (native::Freshness::IdleInspection, None),
            (native::Freshness::Current, Some(ThreadId::new(7))),
        ]
    );
    assert_eq!((native.summary().current_owners(), native.summary().stale_owners()), (1, 0));
    assert_eq!(native.owners()[1].observation().unwrap().classes().len(), native::CLASS_COUNT);
    let owner = &mimalloc.owners()[0];
    assert_eq!(
        (
            owner.freshness(),
            owner.observation().unwrap().thread_id(),
            owner.observation().unwrap().classes().len(),
            mimalloc.summary().exited_owners(),
        ),
        (native::Freshness::PreviousLease, Some(ThreadId::new(9)), mimalloc::CLASS_COUNT, 1)
    );
}

#[test]
fn allocator_source_failures_are_explicit_and_keep_codec_causes() {
    let native = source_snapshot(source::ID, &native_snapshot());
    let duplicate = Model::from_snapshot(DecodedSnapshot {
        sources: vec![native.clone(), native.clone()],
        ..DecodedSnapshot::default()
    })
    .unwrap_err();
    assert!(duplicate.to_string().contains("multiple native allocator sources"));

    let mismatch = Model::from_snapshot(DecodedSnapshot {
        sources: vec![source_snapshot(source::ID, &mimalloc_snapshot())],
        ..DecodedSnapshot::default()
    })
    .unwrap_err();
    assert!(
        mismatch
            .to_string()
            .contains("native allocator source contains a mimalloc allocator payload")
    );

    let mut unsupported = native.clone();
    unsupported.schema_version = snapshot::SCHEMA_VERSION - 1;
    let unsupported = Model::from_snapshot(DecodedSnapshot {
        sources: vec![unsupported],
        ..DecodedSnapshot::default()
    })
    .unwrap_err();
    assert!(unsupported.to_string().contains("unsupported allocator source schema"));

    let mut malformed = native;
    malformed.data.pop();
    let malformed = Model::from_snapshot(DecodedSnapshot {
        sources: vec![malformed],
        ..DecodedSnapshot::default()
    })
    .unwrap_err();
    assert!(malformed.to_string().contains("invalid allocator source payload"));
    assert!(std::error::Error::source(&malformed).is_some());
}
