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
    SourceSnapshot::new(id, "allocator", snapshot::SCHEMA_VERSION).data(data)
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
    let empty = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.sources = vec![source_snapshot(source::ID, &empty)];
        value
    })
    .unwrap();
    assert!(empty.heaps().native().is_some());
    assert!(empty.heaps().native().unwrap().owners().is_empty());

    let both = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.sources = vec![
            source_snapshot(source::ID, &native_snapshot()),
            source_snapshot(source::MIMALLOC_ID, &mimalloc_snapshot()),
        ];
        value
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
    assert_eq!(
        (native.summary().reserved_bytes(), native.summary().pagemap_reserved_bytes()),
        (u64::MAX, 17)
    );
    assert_eq!(mimalloc.summary().os_reserved_bytes(), u128::from(u64::MAX) * 2);
    assert_eq!(native.summary().cached_range_bytes(), u128::from(u64::MAX) << 63);
    assert_eq!(both.capture().sources().len(), 2);
}

#[test]
fn owner_wrappers_keep_freshness_and_normalize_recorder_threads() {
    let observation = |generation, thread_id| native::Observation {
        generation,
        thread_id,
        slabs_complete: true,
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
                    session_id: 5,
                    round: 6,
                    thread_id: 9,
                    captured_nanos: 7,
                    pages_complete: true,
                    free_lists_complete: true,
                    ..mimalloc::Observation::EMPTY
                }),
            }],
            global: mimalloc::GlobalState::default(),
        }),
    };
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.sources = vec![
            source_snapshot(source::ID, &native),
            source_snapshot(source::MIMALLOC_ID, &mimalloc),
        ];
        value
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
    let native_observation = native.owners()[1].observation().unwrap();
    assert!(native_observation.slabs_complete());
    assert_eq!(native_observation.classes().len(), native::CLASS_COUNT);
    let owner = &mimalloc.owners()[0];
    let observation = owner.observation().unwrap();
    assert_eq!(
        (
            owner.freshness(),
            observation.thread_id(),
            observation.classes().len(),
            mimalloc.summary().exited_owners(),
        ),
        (native::Freshness::PreviousLease, Some(ThreadId::new(9)), mimalloc::CLASS_COUNT, 1)
    );
    assert_eq!(
        (observation.session_id(), observation.round(), observation.captured_nanos()),
        (5, 6, 7)
    );
    assert!(observation.pages_complete());
    assert!(observation.free_lists_complete());
}

#[test]
fn incomplete_native_inventory_keeps_busy_stale_evidence_but_not_as_a_current_owner() {
    let snapshot = Snapshot {
        header: Header {
            captured_nanos: 80,
            session_id: 7,
            round: 12,
            owner_count: 5,
            owners_complete: false,
            publication_enabled: true,
        },
        backend: BackendState::Snmalloc(snmalloc::State {
            owners: vec![
                native::Owner {
                    id: 1,
                    generation: 5,
                    leased: true,
                    source: native::ObservationSource::Busy,
                    observation: Some(native::Observation {
                        generation: 3,
                        session_id: 6,
                        round: 11,
                        thread_id: 27,
                        captured_nanos: 50,
                        slabs_complete: false,
                        ..native::Observation::EMPTY
                    }),
                },
                native::Owner {
                    id: 2,
                    generation: 4,
                    leased: false,
                    source: native::ObservationSource::Unavailable,
                    observation: None,
                },
            ],
            global: native::GlobalState::default(),
        }),
    };
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.sources = vec![source_snapshot(source::ID, &snapshot)];
        value
    })
    .unwrap();
    let heap = model.heaps().native().unwrap();
    let summary = heap.summary();
    let source = summary.source();
    assert_eq!(
        (source.reported_owners(), source.retained_owners(), source.owners_complete()),
        (5, 2, false)
    );
    assert_eq!(
        (summary.leased_owners(), summary.observed_owners(), summary.current_owners()),
        (1, 1, 0)
    );
    assert_eq!(
        (summary.stale_owners(), summary.busy_owners(), summary.unavailable_owners()),
        (1, 1, 1)
    );
    let owner = &heap.owners()[0];
    let previous = owner.observation().unwrap();
    assert_eq!(
        (owner.freshness(), owner.generation(), previous.generation()),
        (native::Freshness::PreviousLease, 5, 3)
    );
    assert_eq!((source.session_id(), source.round(), source.captured_nanos()), (7, 12, 80));
    assert_eq!((previous.session_id(), previous.round(), previous.captured_nanos()), (6, 11, 50));
    assert_eq!(previous.thread_id(), Some(ThreadId::new(27)));
    assert!(!previous.slabs_complete());
    assert!(heap.owners()[1].observation().is_none());
}

#[test]
fn mimalloc_summary_counts_current_busy_unobserved_and_unavailable_owners() {
    let snapshot = Snapshot {
        header: Header {
            session_id: 10,
            round: 20,
            owner_count: 4,
            owners_complete: true,
            ..Header::default()
        },
        backend: BackendState::Mimalloc(mimalloc::State {
            owners: vec![
                mimalloc::Owner {
                    id: 1,
                    active: true,
                    source: mimalloc::ObservationSource::Published,
                    observation: Some(mimalloc::Observation {
                        session_id: 10,
                        round: 20,
                        pages_complete: false,
                        free_lists_complete: false,
                        ..mimalloc::Observation::EMPTY
                    }),
                },
                mimalloc::Owner {
                    id: 2,
                    active: true,
                    source: mimalloc::ObservationSource::Busy,
                    observation: None,
                },
                mimalloc::Owner {
                    id: 3,
                    active: true,
                    source: mimalloc::ObservationSource::Unobserved,
                    observation: None,
                },
                mimalloc::Owner {
                    id: 4,
                    active: true,
                    source: mimalloc::ObservationSource::Unavailable,
                    observation: None,
                },
            ],
            global: mimalloc::GlobalState::default(),
        }),
    };
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.sources = vec![source_snapshot(source::MIMALLOC_ID, &snapshot)];
        value
    })
    .unwrap();
    let summary = model.heaps().mimalloc().unwrap().summary();
    assert_eq!(
        (
            summary.active_owners(),
            summary.exited_owners(),
            summary.current_owners(),
            summary.busy_owners(),
            summary.unobserved_owners(),
            summary.unavailable_owners(),
        ),
        (4, 0, 1, 1, 1, 1)
    );
    let observation = model.heaps().mimalloc().unwrap().owners()[0].observation().unwrap();
    assert!(!observation.pages_complete());
    assert!(!observation.free_lists_complete());
}

#[test]
fn allocator_source_failures_are_explicit_and_keep_codec_causes() {
    let native = source_snapshot(source::ID, &native_snapshot());
    let duplicate = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.sources = vec![native.clone(), native.clone()];
        value
    })
    .unwrap_err();
    assert!(duplicate.to_string().contains("multiple native allocator sources"));

    let mismatch = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.sources = vec![source_snapshot(source::ID, &mimalloc_snapshot())];
        value
    })
    .unwrap_err();
    assert!(
        mismatch
            .to_string()
            .contains("native allocator source contains a mimalloc allocator payload")
    );
    let mismatch = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.sources = vec![source_snapshot(source::MIMALLOC_ID, &native_snapshot())];
        value
    })
    .unwrap_err();
    assert!(
        mismatch
            .to_string()
            .contains("mimalloc source contains a snmalloc allocator payload")
    );

    let mimalloc = source_snapshot(source::MIMALLOC_ID, &mimalloc_snapshot());
    let duplicate = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.sources = vec![mimalloc.clone(), mimalloc.clone()];
        value
    })
    .unwrap_err();
    assert!(duplicate.to_string().contains("multiple mimalloc sources"));

    let mut unsupported = native.clone();
    unsupported.schema_version = snapshot::SCHEMA_VERSION - 1;
    let unsupported = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.sources = vec![unsupported];
        value
    })
    .unwrap_err();
    assert!(unsupported.to_string().contains("unsupported allocator source schema"));

    let mut malformed = native;
    malformed.data.pop();
    let malformed = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.sources = vec![malformed];
        value
    })
    .unwrap_err();
    assert!(malformed.to_string().contains("invalid allocator source payload"));
    assert!(std::error::Error::source(&malformed).is_some());

    let mut malformed = mimalloc;
    malformed.data.pop();
    let malformed = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.sources = vec![malformed];
        value
    })
    .unwrap_err();
    assert!(malformed.to_string().contains("invalid allocator source payload"));
    assert!(std::error::Error::source(&malformed).is_some());
}

#[test]
fn runtime_source_validation_and_unknown_sources_preserve_sibling_heaps() {
    let runtime_source = |data: Vec<u8>| {
        SourceSnapshot::new(
            seismograph_runtime::snapshot::source::ID,
            "runtime",
            seismograph_runtime::snapshot::source::SCHEMA_VERSION,
        )
        .data(data)
    };
    let empty_runtime_payload = || seismograph_runtime::snapshot::encode(&seismograph_runtime::snapshot::Snapshot::new()).unwrap();

    let unsupported = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.sources = vec![SourceSnapshot::new(seismograph_runtime::snapshot::source::ID, "runtime", u16::MAX)];
        value
    })
    .unwrap_err();
    assert!(unsupported.to_string().contains("unsupported runtime source schema 65535"));

    let valid_runtime = runtime_source(empty_runtime_payload());
    let duplicate = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.sources = vec![valid_runtime.clone(), valid_runtime.clone()];
        value
    })
    .unwrap_err();
    assert!(
        duplicate
            .to_string()
            .contains("multiple runtime sources make the capture ambiguous")
    );

    let malformed = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.sources = vec![runtime_source(Vec::new())];
        value
    })
    .unwrap_err();
    assert!(malformed.to_string().contains("invalid runtime source payload"));

    let unknown = SourceSnapshot::new(seismograph::snapshot::SourceId::new(42), "unknown", 0);
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.sources = vec![valid_runtime, unknown, source_snapshot(source::ID, &native_snapshot())];
        value
    })
    .unwrap();
    assert!(model.heaps().native().is_some());
    assert!(model.heaps().mimalloc().is_none());
}
