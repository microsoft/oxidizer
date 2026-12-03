// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::data::CapturedSnapshot;
use super::filter_index::FilterIndex;

pub(super) fn heap_error(model: &seismograph_model::Model) -> Option<String> {
    (model.heaps().native().is_none() && model.heaps().mimalloc().is_none())
        .then(|| "Native allocator source unavailable; container allocation events remain available.".into())
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Phase {
    Read,
    DecodeContainer,
    ReleaseInput,
    DecodeAllocator,
    DecodeRuntime,
    Model,
    AllocationIndex,
    Symbols,
    IndexStacks,
    Ready,
}

/// Validates sources and builds shared model, identity, and stack indexes before
/// Ready. Pane summaries and full task histories are built only on demand.
pub(super) fn prepare(decoded: seismograph::snapshot::DecodedSnapshot) -> Result<Box<CapturedSnapshot>, String> {
    prepare_with_progress(decoded, &mut |_| {})
}

pub(super) fn prepare_with_progress(
    decoded: seismograph::snapshot::DecodedSnapshot,
    progress: &mut impl FnMut(Phase),
) -> Result<Box<CapturedSnapshot>, String> {
    if decoded
        .sources
        .iter()
        .any(|source| source.id == seismograph_rallocator::source::ID || source.id == seismograph_rallocator::source::MIMALLOC_ID)
    {
        progress(Phase::DecodeAllocator);
    }
    if decoded
        .sources
        .iter()
        .any(|source| source.id == seismograph_runtime::snapshot::source::ID)
    {
        progress(Phase::DecodeRuntime);
    }
    progress(Phase::Model);
    let model = seismograph_model::Model::from_snapshot(decoded).map_err(|error| {
        if error.is_invalid_source() {
            error.to_string()
        } else {
            format!("Snapshot model construction failed: {error}")
        }
    })?;
    progress(Phase::AllocationIndex);
    progress(Phase::Symbols);
    let addresses = crate::snapshot_symbols::merge(Vec::new(), model.capture().symbols().to_vec());
    progress(Phase::IndexStacks);
    let filter_index = std::sync::Arc::new(FilterIndex::with_model(model, addresses));
    let capture = filter_index.capture();
    progress(Phase::Ready);
    Ok(capture)
}

#[cfg(test)]
pub(super) fn release_stacks<T: Send>(events: &mut [T], release: impl Fn(&mut T) + Sync) {
    // Large captures own tens of millions of independent stack allocations. Bound
    // reclamation parallelism so freeing them does not monopolize the whole host.
    const MINIMUM_EVENTS: usize = 1_000_000;
    const MAXIMUM_WORKERS: usize = 8;
    if events.len() < MINIMUM_EVENTS {
        return;
    }
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(MAXIMUM_WORKERS);
    let chunk_size = events.len().div_ceil(workers);
    std::thread::scope(|scope| {
        let release = &release;
        release_chunks(events.chunks_mut(chunk_size), |chunk| {
            std::thread::Builder::new()
                .name("seismograph-release".into())
                .spawn_scoped(scope, move || {
                    for event in chunk {
                        release(event);
                    }
                })
                .map(|_| ())
        });
    });
}

#[cfg(test)]
fn release_chunks<T>(chunks: impl Iterator<Item = T>, mut release: impl FnMut(T) -> std::io::Result<()>) {
    for chunk in chunks {
        if release(chunk).is_err() {
            // Any unprocessed stacks remain owned by their events and drop normally.
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::snapshot::{DecodedSnapshot, SourceSnapshot};

    use super::{prepare, release_chunks, release_stacks};

    #[test]
    fn a_capture_without_heap_sources_explains_which_allocation_data_is_available() {
        let capture = prepare(DecodedSnapshot::default()).unwrap();

        let warning = capture.heap_error.as_deref().unwrap();
        assert!(warning.contains("Native allocator source unavailable"), "{warning}");
        assert!(warning.contains("container allocation events remain available"), "{warning}");
    }

    #[test]
    fn invalid_runtime_payload_stops_before_ready_without_opening_a_runtime_view() {
        let mut source = runtime_source();
        source.data.clear();
        let mut ready = false;
        let error = super::prepare_with_progress(
            DecodedSnapshot {
                sources: vec![source],
                ..Default::default()
            },
            &mut |phase| ready |= matches!(phase, super::Phase::Ready),
        )
        .err()
        .unwrap();
        assert!(error.starts_with("invalid runtime source payload:"), "{error}");
        assert!(!ready);
    }

    #[test]
    fn unsupported_runtime_envelopes_are_rejected_before_payload_decoding() {
        for version in 0..12 {
            let mut source = runtime_source();
            source.schema_version = version;
            source.data.clear();
            let error = prepare(DecodedSnapshot {
                sources: vec![source],
                ..DecodedSnapshot::default()
            })
            .err()
            .unwrap();
            assert_eq!(error, format!("unsupported runtime source schema {version}"));
        }
    }

    #[test]
    fn runtime_progress_is_reported_when_other_sources_are_also_present() {
        let unrelated = SourceSnapshot {
            id: seismograph::snapshot::SourceId::new(999),
            name: "unrelated".into(),
            schema_version: 1,
            data: Vec::new(),
        };
        let mut runtime = runtime_source();
        runtime.data.clear();
        let mut phases = Vec::new();

        let error = super::prepare_with_progress(
            DecodedSnapshot {
                sources: vec![unrelated, runtime],
                ..DecodedSnapshot::default()
            },
            &mut |phase| phases.push(phase),
        )
        .err()
        .unwrap();

        assert!(error.starts_with("invalid runtime source payload:"), "{error}");
        assert!(phases.iter().any(|phase| matches!(phase, super::Phase::DecodeRuntime)));
    }

    #[test]
    fn filtering_a_resize_preserves_the_original_thread_lifetime_relationship() {
        use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind, Reallocation};

        use super::super::data::Operation;
        use super::super::filter::{FilterSpec, RuntimeStackMode};

        let allocation = Allocation {
            allocation_id: AllocationId::new(0x8000),
            event_thread_id: EventThreadId::new(1001),
            heap_id: HeapId::new(0),
            heap_kind: HeapKind::General,
            freed_after_heap_release: false,
            address: Address::new(0x8000),
            size: 64,
            alignment: 16,
        };
        let raw = [
            (EventKind::Allocation, EventPayload::Allocation(allocation), 0x100),
            (
                EventKind::Reallocation,
                EventPayload::Reallocation(Reallocation {
                    allocation_id: allocation.allocation_id,
                    heap_id: allocation.heap_id,
                    heap_kind: allocation.heap_kind,
                    old_address: allocation.address,
                    new_address: Address::new(0x9000),
                    old_size: 64,
                    new_size: 4096,
                    alignment: 16,
                }),
                0x200,
            ),
            (
                EventKind::Deallocation,
                EventPayload::Allocation(Allocation {
                    allocation_id: AllocationId::new(0x9000),
                    event_thread_id: EventThreadId::new(1003),
                    address: Address::new(0x9000),
                    size: 4096,
                    ..allocation
                }),
                0x100,
            ),
        ];
        let decoded = DecodedSnapshot {
            events: Events {
                events: raw
                    .into_iter()
                    .enumerate()
                    .map(|(index, (kind, payload, frame))| Event {
                        thread_id: ThreadId::new(index as u64 + 1),
                        sequence: EventSequence::new(1),
                        timestamp: EventTimestamp::from_ticks(index as u64 + 1),
                        kind,
                        payload,
                        call_stack: vec![Address::new(frame)],
                    })
                    .collect(),
                ..Events::default()
            },
            symbols: [(0x100, "app::work"), (0x200, "noise::resize")]
                .map(|(address, name)| seismograph::snapshot::Symbol {
                    address: Address::new(address),
                    name: Some(name.into()),
                    filename: None,
                    line: None,
                    column: None,
                })
                .into(),
            ..DecodedSnapshot::default()
        };

        let original = prepare(decoded).unwrap();
        let participants = |snapshot: &super::super::data::CapturedSnapshot| {
            snapshot
                .model()
                .threads()
                .threads()
                .iter()
                .find(|thread| thread.id() == ThreadId::new(1))
                .unwrap()
                .operations()
                .iter()
                .find(|operation| operation.operation() == Operation::Allocation)
                .unwrap()
                .participants()
                .iter()
                .map(|participant| participant.thread_id().get())
                .collect::<Vec<_>>()
        };
        assert_eq!(participants(&original), [2, 3]);
        let filtered = original
            .filter_index
            .as_ref()
            .unwrap()
            .render(&FilterSpec::parse("crate:app", "", false, RuntimeStackMode::Event).unwrap());

        assert_eq!(participants(&filtered), [3]);
        let allocations = filtered.allocations().unwrap();
        assert_eq!(allocations.records.len(), 2);
        assert_eq!(
            (allocations.hotspots[0].allocations, allocations.hotspots[0].live_allocations),
            (1, 0)
        );
    }

    #[test]
    fn duplicate_native_sources_keep_exact_error_and_decode_progress() {
        let source = || allocator_source(&seismograph_rallocator::native::Snapshot::default());
        let mut phases = Vec::new();
        let result = super::prepare_with_progress(
            DecodedSnapshot {
                sources: vec![source(), source()],
                ..DecodedSnapshot::default()
            },
            &mut |phase| {
                phases.push(format!("{phase:?}"));
            },
        );
        assert_eq!(
            result.err().unwrap(),
            "multiple native allocator sources make the inventory ambiguous"
        );
        assert_eq!(phases, ["DecodeAllocator", "Model"]);
    }

    fn allocator_source(snapshot: &seismograph_rallocator::native::Snapshot) -> SourceSnapshot {
        let mut data = vec![0; seismograph_rallocator::encoded_len(snapshot).unwrap()];
        seismograph_rallocator::encode(snapshot, &mut data).unwrap();
        SourceSnapshot {
            id: seismograph_rallocator::source::ID,
            name: "allocator".into(),
            schema_version: seismograph_rallocator::source::SCHEMA_VERSION,
            data,
        }
    }

    fn runtime_source() -> SourceSnapshot {
        let mut data = b"SEISRUNT".to_vec();
        data.extend_from_slice(&1_u16.to_le_bytes());
        data.extend_from_slice(&seismograph_runtime::snapshot::source::SCHEMA_VERSION.to_le_bytes());
        data.extend_from_slice(&0_u32.to_le_bytes());
        data.extend_from_slice(&0_u32.to_le_bytes());
        SourceSnapshot {
            id: seismograph_runtime::snapshot::source::ID,
            name: "runtime".into(),
            schema_version: seismograph_runtime::snapshot::source::SCHEMA_VERSION,
            data,
        }
    }

    #[test]
    fn allocator_preparation_progress_tracks_each_supported_source_combination() {
        let native = allocator_source(&seismograph_rallocator::native::Snapshot::default());
        let mimalloc = crate::mimalloc_view::fixture::source(&crate::mimalloc_view::fixture::snapshot());
        for (sources, expected_native, expected_mimalloc) in [
            (vec![runtime_source()], false, false),
            (vec![native.clone(), runtime_source()], true, false),
            (vec![mimalloc.clone(), runtime_source()], false, true),
            (vec![native, mimalloc], true, true),
        ] {
            let mut phases = Vec::new();
            let capture = super::prepare_with_progress(
                DecodedSnapshot {
                    sources,
                    ..Default::default()
                },
                &mut |phase| phases.push(phase),
            )
            .unwrap();

            assert_eq!(
                phases.iter().filter(|phase| matches!(phase, super::Phase::DecodeAllocator)).count(),
                usize::from(expected_native || expected_mimalloc)
            );
            assert_eq!(
                (capture.test.native.is_some(), capture.test.mimalloc.is_some()),
                (expected_native, expected_mimalloc)
            );
        }
    }

    #[test]
    fn native_source_and_unknown_inventory_survive_event_filtering() {
        let allocator = seismograph_rallocator::native::Snapshot::default();
        let snapshot = prepare(DecodedSnapshot {
            sources: vec![allocator_source(&allocator)],
            ..Default::default()
        })
        .unwrap();
        assert!(snapshot.native_heaps().is_some());
        assert!(snapshot.allocations().is_some());
        assert!(snapshot.heap_error.is_none());
        assert_eq!(snapshot.test.native.as_deref(), Some(&allocator));
        let filtered = snapshot
            .filter_index
            .as_ref()
            .unwrap()
            .render(&super::super::filter::FilterSpec::default());
        assert!(filtered.native_heaps().is_some());
        assert!(filtered.allocations().is_some());
        assert_eq!(filtered.heap_error, snapshot.heap_error);
        assert_eq!(filtered.test.native, snapshot.test.native);
    }

    fn allocation_capture() -> DecodedSnapshot {
        use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind};
        let operations = [
            (EventKind::Allocation, 1, 0x100, 16),
            (EventKind::Deallocation, 2, 0x100, 32),
            (EventKind::Allocation, 2, 0x100, 16),
            (EventKind::Deallocation, 1, 0x100, 32),
            (EventKind::Deallocation, 2, 0x200, 32),
            (EventKind::Allocation, 1, 0x100, 16),
        ];
        DecodedSnapshot {
            symbols: vec![seismograph::snapshot::Symbol {
                address: Address::new(16),
                name: Some("application::runtime".into()),
                filename: None,
                line: None,
                column: None,
            }],
            events: Events {
                total_events: 6,
                threads: vec![
                    seismograph::recorder::thread::ThreadLog {
                        thread_id: ThreadId::new(1),
                        name: "owner".into(),
                        total_events: 3,
                        lost_events: 0,
                    },
                    seismograph::recorder::thread::ThreadLog {
                        thread_id: ThreadId::new(2),
                        name: "remote".into(),
                        total_events: 3,
                        lost_events: 0,
                    },
                ],
                events: operations
                    .into_iter()
                    .enumerate()
                    .map(|(index, (kind, thread, address, stack))| Event {
                        thread_id: ThreadId::new(thread),
                        sequence: EventSequence::new(index as u64 + 1),
                        timestamp: EventTimestamp::from_ticks(index as u64 + 1),
                        kind,
                        payload: EventPayload::Allocation(Allocation {
                            allocation_id: AllocationId::new(address),
                            event_thread_id: EventThreadId::new(0),
                            heap_id: HeapId::new(0),
                            heap_kind: HeapKind::General,
                            freed_after_heap_release: false,
                            address: Address::new(address),
                            size: 32,
                            alignment: 8,
                        }),
                        call_stack: vec![Address::new(stack)],
                    })
                    .collect(),
                ..Events::default()
            },
            sources: vec![runtime_source()],
            ..DecodedSnapshot::default()
        }
    }

    #[test]
    fn prepared_model_keeps_original_events_metadata_and_sources_across_pane_filters() {
        use super::super::filter::{FilterSpec, RuntimeStackMode};

        let mut decoded = allocation_capture();
        decoded.capture_duration_nanos = 123;
        decoded.events.lost_events = 7;
        decoded.sources.push(SourceSnapshot {
            id: seismograph::snapshot::SourceId::new(999),
            name: "opaque".into(),
            schema_version: 42,
            data: vec![0, 255, 17],
        });
        decoded.sources.sort_by_key(|source| source.id.get());
        let expected_sources = decoded.sources.clone();
        let capture = prepare(decoded).unwrap();
        let filtered = capture
            .filter_index
            .as_ref()
            .unwrap()
            .render(&FilterSpec::parse("crate:application", "", false, RuntimeStackMode::Event).unwrap());

        assert_eq!(filtered.model().selection().events.selected, 3);
        assert_eq!(capture.allocations().unwrap().records.len(), 6);
        assert_eq!(filtered.allocations().unwrap().records.len(), 3);
        assert!(std::sync::Arc::ptr_eq(
            capture.filter_index.as_ref().unwrap(),
            filtered.filter_index.as_ref().unwrap(),
        ));
        drop(capture);
        assert_eq!(
            filtered
                .model()
                .allocations()
                .records()
                .map(|record| record.event_id().get())
                .collect::<Vec<_>>(),
            [0, 2, 5],
        );
        assert_eq!(filtered.model().capture().sources(), expected_sources);
        assert_eq!(
            (
                filtered.model().capture().capture_duration_nanos(),
                filtered.model().capture().events().summary().reported,
                filtered.model().capture().events().summary().lost,
            ),
            (123, Some(6), Some(7)),
        );
        assert_eq!(
            filtered
                .model()
                .threads()
                .get(ThreadId::new(2))
                .and_then(seismograph_model::threads::Thread::name),
            Some("remote"),
        );
        let first = filtered.model().capture().events().iter().next().unwrap();
        assert_eq!(first.stack().unwrap(), [Address::new(16)]);
        assert_eq!(
            filtered
                .model()
                .capture()
                .symbols()
                .iter()
                .find(|symbol| symbol.address == Address::new(16))
                .and_then(|symbol| symbol.name.as_deref()),
            Some("application::runtime"),
        );
    }

    #[test]
    fn model_import_failure_stops_preparation_before_ready() {
        let mut decoded = allocation_capture();
        decoded.events.events[0].kind = EventKind::CacheHit;
        decoded.events.events[0].payload = EventPayload::Allocation(match decoded.events.events[1].payload {
            EventPayload::Allocation(allocation) => allocation,
            _ => unreachable!(),
        });
        let mut phases = Vec::new();
        let error = super::prepare_with_progress(decoded, &mut |phase| phases.push(format!("{phase:?}")))
            .err()
            .unwrap();

        assert_eq!(
            error,
            "Snapshot model construction failed: retained cache event does not contain an object or numeric payload"
        );
        assert_eq!(phases, ["DecodeRuntime", "Model"]);
    }

    #[test]
    fn allocation_records_keep_actors_stacks_orphans_and_repeated_addresses_without_a_native_source() {
        let capture = prepare(allocation_capture()).unwrap();
        let allocations = capture.allocations().unwrap();
        assert_eq!(allocations.records.len(), 6);
        assert!(allocations.records[0].label().contains("owner #1"));
        assert!(allocations.records[1].label().contains("remote #2"));
        assert!(allocations.records[0].label().contains("selection #1"));
        assert!(allocations.records[1].label().contains("selection #1"));
        assert!(allocations.records[2].label().contains("selection #3"));
        assert!(allocations.records[3].label().contains("selection #3"));
        assert!(allocations.records[4].label().contains("selection #5"));
        assert!(allocations.records[4].label().contains("orphan free"));
        assert!(allocations.records[5].label().contains("selection #6"));
        assert_eq!(
            allocations.records[0].stack(super::super::data::AllocationStackFilter::All),
            ["application::runtime"]
        );
        assert!(capture.test.native.is_none());
    }

    #[test]
    fn common_symbols_render_and_filter_allocations_without_a_source() {
        use super::super::data::AllocationStackFilter;
        use super::super::filter::{FilterSpec, RuntimeStackMode};

        let mut decoded = allocation_capture();
        decoded.sources.clear();
        decoded.symbols = vec![
            seismograph::snapshot::Symbol {
                address: Address::new(16),
                name: Some("application::allocate".into()),
                filename: Some("src\\allocate.rs".into()),
                line: Some(9),
                column: None,
            },
            seismograph::snapshot::Symbol {
                address: Address::new(32),
                name: Some("application::release".into()),
                filename: None,
                line: None,
                column: None,
            },
        ];

        let capture = prepare(decoded).unwrap();
        let filtered = capture
            .filter_index
            .as_ref()
            .unwrap()
            .render(&FilterSpec::parse("function:application::allocate", "", false, RuntimeStackMode::Event).unwrap());

        assert_eq!(
            capture.allocations().unwrap().records[0].stack(AllocationStackFilter::All),
            ["application::allocate (allocate.rs:9)"]
        );
        let filtered = filtered.allocations().unwrap();
        assert_eq!(filtered.records.len(), 3);
        assert!(
            filtered
                .records
                .iter()
                .all(|record| { record.stack(AllocationStackFilter::All) == ["application::allocate (allocate.rs:9)"] })
        );
        assert!(capture.test.native.is_none() && capture.test.mimalloc.is_none());
    }

    #[test]
    fn unresolved_common_symbols_preserve_distinct_frame_addresses() {
        use super::super::data::AllocationStackFilter;

        let mut decoded = allocation_capture();
        decoded.sources.clear();
        let unresolved = |address| seismograph::snapshot::Symbol {
            address: Address::new(address),
            name: None,
            filename: None,
            line: None,
            column: None,
        };
        decoded.symbols = vec![unresolved(16), unresolved(32)];

        let capture = prepare(decoded).unwrap();
        let records = &capture.allocations().unwrap().records;

        assert_eq!(
            (
                records[0].stack(AllocationStackFilter::All),
                records[1].stack(AllocationStackFilter::All),
            ),
            (
                ["0x0000000000000010".to_owned()].as_slice(),
                ["0x0000000000000020".to_owned()].as_slice(),
            )
        );
    }

    #[test]
    fn native_coverage_and_original_event_correlations_survive_stack_filters() {
        use super::super::filter::{FilterSpec, RuntimeStackMode};
        let native = crate::native_view::fixture::snapshot();
        let mut decoded = allocation_capture();
        decoded.sources.push(allocator_source(&native));
        let capture = prepare(decoded).unwrap();
        let index = capture.filter_index.as_ref().unwrap();
        let allocations = index.render(&FilterSpec::parse("crate:application", "", false, RuntimeStackMode::Event).unwrap());
        let records = &allocations.allocations().unwrap().records;
        assert_eq!(records.len(), 3);
        assert!(records[0].label().contains("selection #1") && records[0].label().contains("matched"));
        assert!(records[1].label().contains("selection #3") && records[1].label().contains("matched"));
        assert!(records[2].label().contains("selection #6") && records[2].label().contains("unmatched"));
        assert_eq!(allocations.test.native.as_deref(), Some(&native));
        let frees = index.render(&FilterSpec::parse("", "crate:application", true, RuntimeStackMode::Event).unwrap());
        let records = &frees.allocations().unwrap().records;
        assert_eq!(records.len(), 3);
        assert!(!records[0].label().contains("orphan"));
        assert!(!records[1].label().contains("orphan"));
        assert!(records[2].label().contains("orphan free"));
        assert_eq!(frees.test.native.as_deref(), Some(&native));
    }

    #[test]
    fn duplicate_or_malformed_native_source_is_not_silently_replaced() {
        let native = seismograph_rallocator::native::Snapshot::default();
        let mut unsupported = allocator_source(&native);
        unsupported.schema_version = 2;
        assert_eq!(
            prepare(DecodedSnapshot {
                sources: vec![unsupported],
                ..Default::default()
            })
            .err()
            .unwrap(),
            "unsupported allocator source schema 2"
        );
        assert!(
            prepare(DecodedSnapshot {
                sources: vec![allocator_source(&native), allocator_source(&native)],
                ..Default::default()
            })
            .is_err()
        );
        let mut source = allocator_source(&native);
        source.data.pop();
        assert!(
            prepare(DecodedSnapshot {
                sources: vec![source],
                ..Default::default()
            })
            .is_err()
        );
    }

    #[test]
    fn small_event_sets_keep_stacks_for_normal_drop() {
        let mut stacks = vec![vec![1_u64, 2], vec![3]];
        release_stacks(&mut stacks, Vec::clear);
        assert_eq!(stacks, [vec![1, 2], vec![3]]);
    }

    #[test]
    #[cfg_attr(miri, ignore = "million-event parallel release stress test requires native execution")]
    fn event_sets_at_the_parallel_release_threshold_are_released() {
        let mut events = vec![1_u8; 1_000_000];
        release_stacks(&mut events, |event| *event = 0);
        assert_eq!(events, vec![0; 1_000_000]);
    }

    #[test]
    #[cfg_attr(miri, ignore = "million-event parallel release stress test requires native execution")]
    fn large_event_sets_release_every_stack_before_returning() {
        let mut events = vec![1_u8; 1_000_003];
        release_stacks(&mut events, |event| *event = 0);
        assert_eq!(events, vec![0; 1_000_003]);
    }

    #[test]
    fn chunk_release_stops_on_spawn_failure_and_preserves_remaining_events() {
        let mut events = [1, 2, 3, 4];
        release_chunks(events.iter_mut(), |event| {
            if *event == 2 {
                return Err(std::io::ErrorKind::WouldBlock.into());
            }
            *event = 0;
            Ok(())
        });
        assert_eq!(events, [0, 2, 3, 4]);
    }

    #[test]
    #[cfg_attr(coverage_nightly, coverage(off))] // Manual profiling, not an automated test.
    #[ignore = "allocation-reclamation timing probe; run serially on the validation host"]
    fn stack_release_profile() {
        const COUNT: usize = 1_000_000;
        for parallel in [false, true] {
            let mut stacks = (0..COUNT).map(|_| vec![1_u64; 24]).collect::<Vec<_>>();
            let started = std::time::Instant::now();
            if parallel {
                release_stacks(&mut stacks, |stack| drop(std::mem::take(stack)));
                assert!(stacks.iter().all(Vec::is_empty));
            }
            drop(stacks);
            println!("parallel={parallel}: {:.3}s", started.elapsed().as_secs_f64());
        }
    }
}
