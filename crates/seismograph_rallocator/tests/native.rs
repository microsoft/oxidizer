// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native codec bounds, provenance and publication-control regressions.

#![cfg(not(miri))]
// pure safe native codec bounds and provenance tests are covered natively and under cargo careful; seismograph_rallocator::lib covers Miri.
#![expect(clippy::unwrap_used, reason = "Fixture construction must fail immediately")]

use seismograph_rallocator::native::{
    ClassState, Freshness, GlobalState, LocalState, Observation, ObservationSource, Owner, Ranges, RemoteState, Snapshot,
};
use seismograph_rallocator::{ErrorKind, decode, encode, encode_with_owners, encoded_len, encoded_len_with_owners};

#[test]
fn empty_observation_defaults_and_freshness_labels_preserve_unknown_state() {
    assert_eq!(Observation::default(), Observation::EMPTY);
    for (freshness, label) in [
        (Freshness::Unknown, "unknown / unobserved"),
        (Freshness::IdleInspection, "fresh idle inspection"),
        (Freshness::Current, "contributed this round"),
        (Freshness::PreviousLease, "stale lease"),
        (Freshness::PreviousSession, "stale session"),
        (Freshness::PreviousRound, "older round"),
        (Freshness::NewerThanCapture, "newer than capture"),
    ] {
        assert_eq!(freshness.label(), label);
    }
}

#[test]
fn observation_sources_have_display_labels() {
    assert_eq!(
        [
            ObservationSource::Unobserved,
            ObservationSource::Published,
            ObservationSource::IdleInspection,
            ObservationSource::Busy,
            ObservationSource::Unavailable,
        ]
        .map(ObservationSource::label),
        ["Unobserved", "Published", "Idle inspection", "Busy", "Unavailable"]
    );
    assert_eq!(
        [
            seismograph_rallocator::mimalloc::ObservationSource::Unobserved,
            seismograph_rallocator::mimalloc::ObservationSource::Published,
            seismograph_rallocator::mimalloc::ObservationSource::Busy,
            seismograph_rallocator::mimalloc::ObservationSource::Unavailable,
        ]
        .map(seismograph_rallocator::mimalloc::ObservationSource::label),
        ["Unobserved", "Published", "Busy", "Unavailable"]
    );
}

#[test]
fn inventory_validation_rejects_zero_ids_missing_observations_and_oversized_rows() {
    let mut snapshot = Snapshot {
        owner_count: 1,
        owners_complete: true,
        owners: vec![Owner::default()],
        ..Snapshot::default()
    };
    assert_eq!(encoded_len(&snapshot).unwrap_err().kind(), ErrorKind::DuplicateOwner);
    snapshot.owners[0].id = 1;
    for source in [ObservationSource::Published, ObservationSource::IdleInspection] {
        snapshot.owners[0].source = source;
        assert_eq!(encoded_len(&snapshot).unwrap_err().kind(), ErrorKind::Malformed);
    }
    snapshot.owners[0].source = ObservationSource::IdleInspection;
    snapshot.owners[0].observation = Some(Observation {
        session_id: 1,
        ..Observation::default()
    });
    assert_eq!(encoded_len(&snapshot).unwrap_err().kind(), ErrorKind::Malformed);
    snapshot.owners = vec![Owner::default(); seismograph_rallocator::MAX_OWNERS + 1];
    assert_eq!(encoded_len(&snapshot).unwrap_err().kind(), ErrorKind::LengthOverflow);
}

#[test]
fn decoded_inventory_count_must_agree_with_capture_metadata() {
    let mut encoded = bytes(&fixture());
    encoded[36..44].copy_from_slice(&0_u64.to_le_bytes());
    assert_eq!(decode(&encoded).unwrap_err().kind(), ErrorKind::Malformed);
    let mut encoded = bytes(&fixture());
    encoded[44] = 1;
    assert_eq!(decode(&encoded).unwrap_err().kind(), ErrorKind::Malformed);
}

#[test]
fn idle_observations_reject_each_inconsistent_provenance_field() {
    for (leased, generation, session_id, thread_id) in [(true, 1, 0, 0), (false, 2, 0, 0), (false, 1, 1, 0), (false, 1, 0, 1)] {
        let snapshot = Snapshot {
            owner_count: 1,
            owners_complete: true,
            owners: vec![Owner {
                id: 1,
                generation: 1,
                leased,
                source: ObservationSource::IdleInspection,
                observation: Some(Observation {
                    generation,
                    session_id,
                    thread_id,
                    ..Observation::EMPTY
                }),
            }],
            ..Snapshot::default()
        };
        assert_eq!(encoded_len(&snapshot).unwrap_err().kind(), ErrorKind::Malformed);
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "the maximum inventory exercises the production owner limit and native chunk allocation; native and cargo careful retain the maximum boundary while compact round trips run under Miri"
)]
fn maximum_valid_inventory_round_trips() {
    let snapshot = Snapshot {
        owner_count: seismograph_rallocator::MAX_OWNERS as u64,
        owners_complete: true,
        owners: (1..=seismograph_rallocator::MAX_OWNERS)
            .map(|id| Owner {
                id: id as u64,
                ..Owner::default()
            })
            .collect(),
        ..Snapshot::default()
    };
    assert_eq!(decode(&bytes(&snapshot)).unwrap(), snapshot);
}

#[test]
fn compact_inventory_round_trips() {
    let snapshot = Snapshot {
        owner_count: 2,
        owners_complete: true,
        owners: (1..=2).map(|id| Owner { id, ..Owner::default() }).collect(),
        ..Snapshot::default()
    };
    assert_eq!(decode(&bytes(&snapshot)).unwrap(), snapshot);
}

fn fixture() -> Snapshot {
    let ranges = Ranges {
        counts: core::array::from_fn(|index| index as u64 + 1),
        complete: false,
    };
    let observation = Observation {
        generation: 9,
        session_id: 10,
        round: 11,
        thread_id: 12,
        captured_nanos: 13,
        slabs_complete: false,
        classes: core::array::from_fn(|index| ClassState {
            object_bytes: index as u64 + 14,
            slab_bytes: 15,
            capacity: 16,
            available_slabs: 17,
            empty_slabs: 18,
            observed_slabs: 19,
            fast_nonempty: index % 2 == 0,
        }),
        large: ranges,
        local: LocalState {
            ranges,
            metadata: Ranges::EMPTY,
            requested_bytes: 20,
        },
        remote: RemoteState {
            open_rings: 21,
            open_objects: 22,
            outgoing_lists: 23,
            messages: 24,
            message_objects: 25,
            message_bytes: 26,
            complete: false,
            budget_remaining: 27,
            incoming_front: 28,
            incoming_back: 29,
        },
    };
    Snapshot {
        captured_nanos: 30,
        session_id: 10,
        round: 11,
        owner_count: 5,
        owners_complete: false,
        publication_enabled: true,
        owners: vec![
            Owner {
                id: 1,
                generation: 9,
                leased: true,
                source: ObservationSource::Published,
                observation: Some(observation),
            },
            Owner {
                id: 2,
                generation: 9,
                leased: true,
                source: ObservationSource::Unobserved,
                observation: None,
            },
            Owner {
                id: 3,
                generation: 10,
                leased: false,
                source: ObservationSource::IdleInspection,
                observation: Some(Observation {
                    generation: 10,
                    session_id: 0,
                    thread_id: 0,
                    ..observation
                }),
            },
            Owner {
                id: 4,
                generation: 11,
                leased: true,
                source: ObservationSource::Busy,
                observation: Some(observation),
            },
        ],
        global: GlobalState {
            reserved_bytes: 31,
            ranges,
            pagemap_reserved_bytes: 32,
            local_limit_bytes: 33,
            global_refill_bytes: 34,
        },
    }
}

#[test]
fn codec_rejects_invalid_borrowed_inventory_before_writing() {
    let snapshot = Snapshot {
        owner_count: 1,
        owners_complete: true,
        ..Snapshot::default()
    };
    let owners = [Owner::default()];
    let mut output = [0xa5; 32];
    let error = encode_with_owners(&snapshot, &owners, &mut output).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::DuplicateOwner);
    assert_eq!(output, [0xa5; 32]);
}

#[test]
fn codec_display_propagates_formatter_failure() {
    use std::fmt::Write as _;
    struct Reject;
    impl std::fmt::Write for Reject {
        fn write_str(&mut self, _: &str) -> std::fmt::Result {
            Err(std::fmt::Error)
        }
    }
    let error = decode(&[0; 12]).unwrap_err();
    assert!(write!(&mut Reject, "{error}").is_err());
}

#[test]
fn codec_overwrites_poison_and_preserves_borrowed_fields() {
    let snapshot = fixture();
    let length = encoded_len(&snapshot).unwrap();
    assert_eq!(length, 12122);
    let mut output = vec![0xa5; length];
    assert_eq!(encode(&snapshot, &mut output).unwrap(), length);
    assert_eq!(decode(&output).unwrap(), snapshot);
    assert_eq!(&output[..12], b"RALLOCV4\x05\0\x01\0");
    let metadata = Snapshot {
        owners: Vec::new(),
        ..snapshot
    };
    let mut borrowed = vec![0x5a; length];
    encode_with_owners(&metadata, &snapshot.owners, &mut borrowed).unwrap();
    assert_eq!(borrowed, output);
    for size in [length - 1, length + 1] {
        assert_eq!(encode(&snapshot, &mut vec![0; size]).unwrap_err().kind(), ErrorKind::LengthMismatch);
    }
    let single = bytes(&Snapshot {
        owners: vec![snapshot.owners[0]],
        ..snapshot
    });
    if !cfg!(miri) {
        // Exhaustive byte-by-byte truncation runs natively and under cargo careful;
        // `every_truncation_is_rejected` retains boundary coverage under Miri.
        for end in 0..single.len() {
            assert_eq!(decode(&single[..end]).unwrap_err().kind(), ErrorKind::Truncated, "prefix {end}");
        }
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "1,025-owner chunk-boundary duplicate sweep; native and cargo careful cover stack chunking while duplicate_owners_and_inconsistent_inventory_are_rejected remains under Miri"
)]
fn duplicate_validation_crosses_stack_chunk_boundary() {
    let mut snapshot = Snapshot {
        owner_count: 1025,
        owners_complete: true,
        owners: (1..=1025).map(|id| Owner { id, ..Owner::default() }).collect(),
        ..Snapshot::default()
    };
    encoded_len(&snapshot).unwrap();
    snapshot.owners[1024].id = 1023;
    let error = encoded_len(&snapshot).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::DuplicateOwner);
    assert_eq!(
        error.to_string(),
        "native allocator payload: owner identifiers must be nonzero and unique"
    );
    snapshot.owners[1024].id = 1025;
    snapshot.owners[1].id = 1;
    assert_eq!(encoded_len(&snapshot).unwrap_err().kind(), ErrorKind::DuplicateOwner);
    snapshot.owners = vec![Owner { id: 1, ..Owner::default() }; 2];
    snapshot.owner_count = 2;
    assert_eq!(encoded_len(&snapshot).unwrap_err().kind(), ErrorKind::DuplicateOwner);
}

#[test]
fn codec_errors_have_exact_context() {
    let good = bytes(&fixture());
    for (kind, message) in [
        (ErrorKind::InvalidMagic, "the magic bytes are invalid"),
        (ErrorKind::UnsupportedSchema(9), "schema 9 is unsupported by this decoder"),
        (ErrorKind::Truncated, "the payload ended before all fields were available"),
        (ErrorKind::LengthMismatch, "the buffer length does not match the encoded payload"),
        (
            ErrorKind::LengthOverflow,
            "the inventory count or payload length exceeds the supported limit",
        ),
        (ErrorKind::Malformed, "a field or inventory invariant is invalid"),
    ] {
        let mut invalid = good.clone();
        match kind {
            ErrorKind::InvalidMagic => invalid[0] = 0,
            ErrorKind::UnsupportedSchema(_) => invalid[8..10].copy_from_slice(&9_u16.to_le_bytes()),
            ErrorKind::Truncated => invalid.truncate(11),
            ErrorKind::LengthMismatch => invalid.push(0),
            ErrorKind::LengthOverflow => invalid[46..50].copy_from_slice(&65537_u32.to_le_bytes()),
            ErrorKind::Malformed => invalid[11] = 1,
            ErrorKind::DuplicateOwner | ErrorKind::UnsupportedBackend(_) => unreachable!(),
        }
        let error = decode(&invalid).unwrap_err();
        assert_eq!(error.kind(), kind);
        assert_eq!(error.to_string(), format!("native allocator payload: {message}"));
    }
}

#[test]
fn freshness_compares_zero_and_historical_sessions() {
    let mut snapshot = Snapshot {
        session_id: 0,
        round: 11,
        captured_nanos: 13,
        ..Snapshot::default()
    };
    let mut owner = Owner {
        id: 1,
        generation: 9,
        source: ObservationSource::Published,
        observation: Some(Observation {
            generation: 9,
            round: 11,
            captured_nanos: 13,
            ..Observation::EMPTY
        }),
        ..Owner::default()
    };
    for (observed_session, capture_session, expected) in [
        (0, 0, Freshness::Current),
        (0, 10, Freshness::PreviousSession),
        (10, 0, Freshness::PreviousSession),
        (10, 10, Freshness::Current),
        (10, 11, Freshness::PreviousSession),
        (11, 10, Freshness::PreviousSession),
    ] {
        owner.observation.as_mut().unwrap().session_id = observed_session;
        snapshot.session_id = capture_session;
        assert_eq!(
            owner.freshness(&snapshot),
            expected,
            "observation session {observed_session}, capture session {capture_session}"
        );
    }
}

#[test]
fn unavailable_owner_round_trips_without_inventing_observation() {
    let snapshot = Snapshot {
        owner_count: 1,
        owners_complete: true,
        owners: vec![Owner {
            id: 7,
            source: ObservationSource::Unavailable,
            ..Owner::default()
        }],
        ..Snapshot::default()
    };
    assert_eq!(decode(&bytes(&snapshot)).unwrap(), snapshot);
}

fn bytes(snapshot: &Snapshot) -> Vec<u8> {
    let mut bytes = vec![0; encoded_len(snapshot).unwrap()];
    assert_eq!(encode(snapshot, &mut bytes).unwrap(), bytes.len());
    bytes
}

#[test]
fn all_native_fields_round_trip() {
    let snapshot = fixture();
    assert_eq!(decode(&bytes(&snapshot)).unwrap(), snapshot);
}

#[test]
fn recording_independent_publication_uses_round_and_lease_freshness() {
    let snapshot = Snapshot {
        captured_nanos: 20,
        round: 7,
        ..Snapshot::default()
    };
    let owner = Owner {
        id: 1,
        generation: 3,
        leased: true,
        source: ObservationSource::Published,
        observation: Some(Observation {
            generation: 3,
            round: 7,
            captured_nanos: 10,
            ..Observation::EMPTY
        }),
    };

    assert_eq!(
        (owner.freshness(&snapshot), owner.freshness(&Snapshot { round: 8, ..snapshot })),
        (Freshness::Current, Freshness::PreviousRound)
    );
}

#[test]
fn previous_native_schemas_are_rejected() {
    let mut encoded = bytes(&fixture());
    for version in 0..seismograph_rallocator::source::SCHEMA_VERSION {
        encoded[8..10].copy_from_slice(&version.to_le_bytes());
        assert_eq!(decode(&encoded).unwrap_err().kind(), ErrorKind::UnsupportedSchema(version));
    }
}

#[test]
fn borrowed_rows_override_metadata_vector_and_match_owned_encoding() {
    let snapshot = fixture();
    let expected = bytes(&snapshot);
    let metadata = Snapshot {
        owners: vec![Owner::default()],
        ..snapshot
    };
    let mut output = vec![0; encoded_len_with_owners(&metadata, &snapshot.owners).unwrap()];
    encode_with_owners(&metadata, &snapshot.owners, &mut output).unwrap();
    assert_eq!(output, expected);
}

#[test]
fn borrowed_rows_validate_inventory_counts_and_exact_output_lengths() {
    let mut metadata = fixture();
    let owners = std::mem::take(&mut metadata.owners);
    let length = encoded_len_with_owners(&metadata, &owners).unwrap();
    let mut output = vec![0xa5; length - 1];
    assert_eq!(
        encode_with_owners(&metadata, &owners, &mut output).unwrap_err().kind(),
        ErrorKind::LengthMismatch
    );
    assert!(output.iter().all(|byte| *byte == 0xa5));
    metadata.owners_complete = true;
    assert_eq!(
        encoded_len_with_owners(&metadata, &owners).unwrap_err().kind(),
        ErrorKind::Malformed
    );
    metadata.owners_complete = false;
    metadata.owner_count = 0;
    assert_eq!(
        encoded_len_with_owners(&metadata, &owners).unwrap_err().kind(),
        ErrorKind::Malformed
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "1,025-owner chunk-boundary round-trip; native and cargo careful cover stack chunking while duplicate_owners_and_inconsistent_inventory_are_rejected and borrowed_rows_override_metadata_vector_and_match_owned_encoding remain under Miri"
)]
fn borrowed_duplicate_detection_covers_chunk_boundaries() {
    let metadata = Snapshot {
        owner_count: 1025,
        owners_complete: true,
        ..Snapshot::default()
    };
    let mut owners = (1..=1025).map(|id| Owner { id, ..Owner::default() }).collect::<Vec<_>>();
    let mut output = vec![0; encoded_len_with_owners(&metadata, &owners).unwrap()];
    encode_with_owners(&metadata, &owners, &mut output).unwrap();
    assert_eq!(decode(&output).unwrap().owners, owners);
    owners[1024].id = owners[0].id;
    assert_eq!(
        encoded_len_with_owners(&metadata, &owners).unwrap_err().kind(),
        ErrorKind::DuplicateOwner
    );
}

#[test]
fn zero_source_round_trips_without_inventing_coverage() {
    let snapshot = Snapshot::default();
    assert_eq!(decode(&bytes(&snapshot)).unwrap(), snapshot);
}

#[test]
fn every_truncation_is_rejected() {
    let snapshot = fixture();
    let bytes = bytes(&snapshot);
    #[cfg(not(miri))]
    let lengths = 0..bytes.len();
    #[cfg(miri)]
    let lengths = {
        // Native tests exhaust every byte; Miri retains header and first/last owner-boundary reads.
        let header_end = encoded_len_with_owners(&snapshot, &[]).unwrap();
        let first_owner_end = encoded_len_with_owners(&snapshot, &snapshot.owners[..1]).unwrap();
        let full_end = bytes.len();
        [
            0,
            1,
            11,
            header_end - 1,
            header_end,
            header_end + 1,
            first_owner_end - 1,
            first_owner_end,
            full_end - 1,
        ]
        .into_iter()
    };
    for length in lengths {
        assert!(decode(&bytes[..length]).is_err(), "prefix {length}");
    }
}

#[test]
fn trailing_input_and_wrong_output_lengths_are_rejected() {
    let snapshot = fixture();
    let mut bytes = bytes(&snapshot);
    bytes.push(0);
    assert_eq!(decode(&bytes).unwrap_err().kind(), ErrorKind::LengthMismatch);
    assert_eq!(encode(&snapshot, &mut bytes).unwrap_err().kind(), ErrorKind::LengthMismatch);
    assert_eq!(encode(&snapshot, &mut []).unwrap_err().kind(), ErrorKind::LengthMismatch);
}

#[test]
fn forged_inventory_count_cannot_allocate_unbounded_memory() {
    let mut bytes = bytes(&Snapshot::default());
    bytes[46..50].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(decode(&bytes).unwrap_err().kind(), ErrorKind::LengthOverflow);
}

#[test]
fn strict_flags_schema_reserved_and_source_tags() {
    let original = bytes(&fixture());
    for (offset, value, expected) in [
        (0, 0, ErrorKind::InvalidMagic),
        (8, 1, ErrorKind::UnsupportedSchema(1)),
        (10, 0, ErrorKind::Malformed),
        (44, 2, ErrorKind::Malformed),
        (45, 2, ErrorKind::Malformed),
        (595 + 16, 2, ErrorKind::Malformed),
        (595 + 17, 5, ErrorKind::Malformed),
        (595 + 18, 2, ErrorKind::Malformed),
        (595 + 19 + 40, 2, ErrorKind::Malformed),
        (595 + 19 + 41 + 48, 2, ErrorKind::Malformed),
    ] {
        let mut malformed = original.clone();
        malformed[offset] = value;
        assert_eq!(decode(&malformed).unwrap_err().kind(), expected, "offset {offset}");
    }
}

#[test]
fn malformed_payload_diagnostics_explain_the_rejection() {
    let original = bytes(&fixture());
    let mut invalid_magic = original.clone();
    invalid_magic[0] = 0;
    let mut unsupported_schema = original.clone();
    unsupported_schema[8] = 7;
    let mut invalid_flag = original.clone();
    invalid_flag[44] = 2;
    let mut excessive_count = original.clone();
    excessive_count[46..50].copy_from_slice(&u32::MAX.to_le_bytes());
    let mut zero_owner = original;
    zero_owner[595..603].fill(0);
    let cases = [
        (decode(&invalid_magic).unwrap_err(), "the magic bytes are invalid"),
        (decode(&unsupported_schema).unwrap_err(), "schema 7 is unsupported by this decoder"),
        (decode(&[]).unwrap_err(), "the payload ended before all fields were available"),
        (
            encode(&fixture(), &mut []).unwrap_err(),
            "the buffer length does not match the encoded payload",
        ),
        (
            decode(&excessive_count).unwrap_err(),
            "the inventory count or payload length exceeds the supported limit",
        ),
        (decode(&invalid_flag).unwrap_err(), "a field or inventory invariant is invalid"),
        (decode(&zero_owner).unwrap_err(), "owner identifiers must be nonzero and unique"),
    ];
    for (error, explanation) in cases {
        assert_eq!(error.to_string(), format!("native allocator payload: {explanation}"));
    }
}

#[test]
fn duplicate_owners_and_inconsistent_inventory_are_rejected() {
    let mut snapshot = fixture();
    snapshot.owners.push(snapshot.owners[0]);
    assert_eq!(encoded_len(&snapshot).unwrap_err().kind(), ErrorKind::DuplicateOwner);
    let mut snapshot = fixture();
    snapshot.owners_complete = true;
    assert_eq!(encoded_len(&snapshot).unwrap_err().kind(), ErrorKind::Malformed);
}

#[test]
fn malformed_duplicate_wire_owner_is_rejected() {
    let snapshot = Snapshot {
        owner_count: 2,
        owners_complete: true,
        owners: vec![Owner { id: 1, ..Owner::default() }, Owner { id: 2, ..Owner::default() }],
        ..Snapshot::default()
    };
    let mut bytes = bytes(&snapshot);
    bytes[595 + 19..595 + 27].copy_from_slice(&1_u64.to_le_bytes());
    assert_eq!(decode(&bytes).unwrap_err().kind(), ErrorKind::DuplicateOwner);
}

#[test]
fn unknown_source_cannot_carry_fabricated_zero_observation() {
    let mut snapshot = fixture();
    snapshot.owners[1].observation = Some(Observation::EMPTY);
    assert_eq!(encoded_len(&snapshot).unwrap_err().kind(), ErrorKind::Malformed);
}

#[test]
fn unavailable_slot_round_trips_as_explicit_failure_not_unobserved() {
    let snapshot = Snapshot {
        owner_count: 1,
        owners_complete: true,
        owners: vec![Owner {
            id: 42,
            generation: 1,
            leased: true,
            source: ObservationSource::Unavailable,
            observation: None,
        }],
        ..Snapshot::default()
    };
    assert_eq!(decode(&bytes(&snapshot)).unwrap(), snapshot);
}

#[test]
fn unavailable_slot_rejects_fabricated_observation_in_memory_and_on_wire() {
    let mut snapshot = fixture();
    snapshot.owners[0].source = ObservationSource::Unavailable;
    assert_eq!(encoded_len(&snapshot).unwrap_err().kind(), ErrorKind::Malformed);
    let mut malformed = bytes(&fixture());
    malformed[595 + 17] = 4;
    assert_eq!(decode(&malformed).unwrap_err().kind(), ErrorKind::Malformed);
}

#[test]
fn current_idle_unknown_and_old_lease_are_distinct() {
    let snapshot = fixture();
    assert_eq!(
        snapshot.owners.iter().map(|owner| owner.freshness(&snapshot)).collect::<Vec<_>>(),
        vec![
            Freshness::Current,
            Freshness::Unknown,
            Freshness::IdleInspection,
            Freshness::PreviousLease
        ]
    );
}

#[test]
fn stale_session_round_and_future_are_distinct() {
    let snapshot = fixture();
    let owner = snapshot.owners[0];
    let mut observation = owner.observation.unwrap();
    observation.session_id = 9;
    assert_eq!(
        Owner {
            observation: Some(observation),
            ..owner
        }
        .freshness(&snapshot),
        Freshness::PreviousSession
    );
    observation.session_id = 10;
    observation.round = 10;
    assert_eq!(
        Owner {
            observation: Some(observation),
            ..owner
        }
        .freshness(&snapshot),
        Freshness::PreviousRound
    );
    observation.round = 12;
    assert_eq!(
        Owner {
            observation: Some(observation),
            ..owner
        }
        .freshness(&snapshot),
        Freshness::NewerThanCapture
    );
    observation.round = snapshot.round;
    for (captured_nanos, expected) in [
        (snapshot.captured_nanos, Freshness::Current),
        (snapshot.captured_nanos + 1, Freshness::NewerThanCapture),
    ] {
        observation.captured_nanos = captured_nanos;
        assert_eq!(
            Owner {
                observation: Some(observation),
                ..owner
            }
            .freshness(&snapshot),
            expected
        );
    }
}

#[test]
fn native_capacity_sum_does_not_overflow_u64() {
    let ranges = Ranges {
        counts: [u64::MAX; 64],
        complete: false,
    };
    assert_eq!(ranges.observed_bytes(), u128::from(u64::MAX) * u128::from(u64::MAX));
}

#[test]
fn controls_advance_without_background_work() {
    let round = seismograph_rallocator::native::observation_round();
    assert_eq!(seismograph_rallocator::native::request_observation(), round + 1);
    assert_eq!(seismograph_rallocator::native::observation_round(), round + 1);
    assert_eq!(seismograph_rallocator::native::request_observation(), round + 2);
    assert_eq!(seismograph_rallocator::native::observation_round(), round + 2);
    let before = seismograph_rallocator::native::captured_nanos();
    assert!(seismograph_rallocator::native::captured_nanos() >= before);
    assert!(seismograph_rallocator::native::publication_enabled());
    seismograph_rallocator::native::set_publication_enabled(false);
    assert!(!seismograph_rallocator::native::publication_enabled());
    seismograph_rallocator::native::set_publication_enabled(true);
}
