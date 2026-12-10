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
mod tests {
    use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::snapshot::{DecodedSnapshot, SourceSnapshot};

    use super::prepare;

    #[test]
    fn a_capture_without_heap_sources_explains_which_allocation_data_is_available() {
        let capture = prepare(DecodedSnapshot::default()).unwrap();

        assert_eq!(
            capture.heap_error.as_deref(),
            Some("Native allocator source unavailable; container allocation events remain available.")
        );
    }

    #[test]
    fn invalid_runtime_payload_stops_before_ready_without_opening_a_runtime_view() {
        let mut source = runtime_source();
        source.data.clear();
        let mut ready = false;
        let error = super::prepare_with_progress(
            {
                let mut value = DecodedSnapshot::new();
                value.sources = vec![source];
                value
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
            let error = prepare({
                let mut updated = DecodedSnapshot::default();
                updated.sources = vec![source];
                updated
            })
            .err()
            .unwrap();
            assert_eq!(error, format!("unsupported runtime source schema {version}"));
        }
    }

    #[test]
    fn runtime_progress_is_reported_when_other_sources_are_also_present() {
        let unrelated = SourceSnapshot::new(seismograph::snapshot::SourceId::new(999), "unrelated", 1);
        let mut runtime = runtime_source();
        runtime.data.clear();
        let mut phases = Vec::new();

        let error = super::prepare_with_progress(
            {
                let mut value = DecodedSnapshot::new();
                value.sources = vec![unrelated, runtime];
                value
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
        use seismograph_model::operations::Operation;

        use super::super::filter::{FilterSpec, RuntimeStackMode};

        let allocation = Allocation::new(
            AllocationId::new(0x8000),
            EventThreadId::new(1001),
            HeapId::new(0),
            HeapKind::General,
            Address::new(0x8000),
        )
        .size(64)
        .alignment(16);
        let raw = [
            (EventKind::Allocation, EventPayload::Allocation(allocation), 0x100),
            (
                EventKind::Reallocation,
                EventPayload::Reallocation(Reallocation::from_allocation(allocation, Address::new(0x9000)).new_size(4096)),
                0x200,
            ),
            (
                EventKind::Deallocation,
                EventPayload::Allocation({
                    let mut updated = allocation;
                    updated.allocation_id = AllocationId::new(0x9000);
                    updated.event_thread_id = EventThreadId::new(1003);
                    updated.address = Address::new(0x9000);
                    updated.size = 4096;
                    updated
                }),
                0x100,
            ),
        ];
        let decoded = {
            let mut updated = DecodedSnapshot::default();
            updated.events = {
                let mut updated = Events::default();
                updated.events = raw
                    .into_iter()
                    .enumerate()
                    .map(|(index, (kind, payload, frame))| {
                        Event::new(ThreadId::new(index as u64 + 1), EventSequence::new(1), kind, payload)
                            .timestamp(EventTimestamp::from_ticks(index as u64 + 1))
                            .call_stack(vec![Address::new(frame)])
                    })
                    .collect();
                updated
            };
            updated.symbols = [(0x100, "app::work"), (0x200, "noise::resize")]
                .map(|(address, name)| {
                    let mut updated = seismograph::snapshot::Symbol::new(Address::new(address));
                    updated.name = Some(name.into());
                    updated
                })
                .into();
            updated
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
        let allocations = filtered.model().allocations();
        assert_eq!(allocations.records().len(), 2);
        assert_eq!(
            (
                allocations.hotspots()[0].allocations(),
                allocations.hotspots()[0].live_allocations(),
            ),
            (1, 0)
        );
    }

    #[test]
    fn duplicate_native_sources_keep_exact_error_and_decode_progress() {
        let source = || allocator_source(&seismograph_rallocator::native::Snapshot::default());
        let mut phases = Vec::new();
        let result = super::prepare_with_progress(
            {
                let mut updated = DecodedSnapshot::default();
                updated.sources = vec![source(), source()];
                updated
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
        SourceSnapshot::new(
            seismograph_rallocator::source::ID,
            "allocator",
            seismograph_rallocator::source::SCHEMA_VERSION,
        )
        .data(data)
    }

    fn runtime_source() -> SourceSnapshot {
        let data = seismograph_runtime::snapshot::encode(&seismograph_runtime::snapshot::Snapshot::new()).unwrap();
        SourceSnapshot::new(
            seismograph_runtime::snapshot::source::ID,
            "runtime",
            seismograph_runtime::snapshot::source::SCHEMA_VERSION,
        )
        .data(data)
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
                {
                    let mut updated = DecodedSnapshot::default();
                    updated.sources = sources;
                    updated
                },
                &mut |phase| phases.push(phase),
            )
            .unwrap();

            assert_eq!(
                phases.iter().filter(|phase| matches!(phase, super::Phase::DecodeAllocator)).count(),
                usize::from(expected_native || expected_mimalloc)
            );
            assert_eq!(
                (capture.native_heaps().is_some(), capture.mimalloc_heaps().is_some()),
                (expected_native, expected_mimalloc)
            );
        }
    }

    #[test]
    fn native_source_and_unknown_inventory_survive_event_filtering() {
        let allocator = seismograph_rallocator::native::Snapshot::default();
        let snapshot = prepare({
            let mut updated = DecodedSnapshot::default();
            updated.sources = vec![allocator_source(&allocator)];
            updated
        })
        .unwrap();
        assert!(snapshot.native_heaps().is_some());
        assert!(snapshot.heap_error.is_none());
        assert_eq!(
            snapshot.native_heaps().unwrap().summary().source().session_id(),
            allocator.session_id
        );
        let filtered = snapshot
            .filter_index
            .as_ref()
            .unwrap()
            .render(&super::super::filter::FilterSpec::default());
        assert!(filtered.native_heaps().is_some());
        assert_eq!(filtered.heap_error, snapshot.heap_error);
        assert_eq!(
            filtered.native_heaps().unwrap().summary().source().session_id(),
            allocator.session_id
        );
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
        {
            let mut updated = DecodedSnapshot::default();
            updated.symbols = vec![{
                let mut updated = seismograph::snapshot::Symbol::new(Address::new(16));
                updated.name = Some("application::runtime".into());
                updated
            }];
            updated.events = {
                let mut updated = Events::default();
                updated.total_events = 6;
                updated.threads = vec![
                    seismograph::recorder::thread::ThreadLog::new(ThreadId::new(1))
                        .name("owner")
                        .total_events(3),
                    seismograph::recorder::thread::ThreadLog::new(ThreadId::new(2))
                        .name("remote")
                        .total_events(3),
                ];
                updated.events = operations
                    .into_iter()
                    .enumerate()
                    .map(|(index, (kind, thread, address, stack))| {
                        Event::new(
                            ThreadId::new(thread),
                            EventSequence::new(index as u64 + 1),
                            kind,
                            EventPayload::Allocation(
                                Allocation::new(
                                    AllocationId::new(address),
                                    EventThreadId::new(0),
                                    HeapId::new(0),
                                    HeapKind::General,
                                    Address::new(address),
                                )
                                .size(32)
                                .alignment(8),
                            ),
                        )
                        .timestamp(EventTimestamp::from_ticks(index as u64 + 1))
                        .call_stack(vec![Address::new(stack)])
                    })
                    .collect();
                updated
            };
            updated.sources = vec![runtime_source()];
            updated
        }
    }

    #[test]
    fn prepared_model_keeps_original_events_metadata_and_sources_across_pane_filters() {
        use super::super::filter::{FilterSpec, RuntimeStackMode};

        let mut decoded = allocation_capture();
        decoded.capture_duration = std::time::Duration::from_nanos(123);
        decoded.events.lost_events = 7;
        decoded
            .sources
            .push(SourceSnapshot::new(seismograph::snapshot::SourceId::new(999), "opaque", 42).data(vec![0, 255, 17]));
        decoded.sources.sort_by_key(|source| source.id.get());
        let expected_sources = decoded.sources.clone();
        let capture = prepare(decoded).unwrap();
        let filtered = capture
            .filter_index
            .as_ref()
            .unwrap()
            .render(&FilterSpec::parse("crate:application", "", false, RuntimeStackMode::Event).unwrap());

        assert_eq!(filtered.model().selection().events.selected, 3);
        assert_eq!(capture.model().allocations().records().len(), 6);
        assert_eq!(filtered.model().allocations().records().len(), 3);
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
        let records = capture.model().allocations().records().collect::<Vec<_>>();
        assert_eq!(records.len(), 6);
        assert_eq!((records[0].actor_name(), records[0].actor_thread_id().get()), (Some("owner"), 1));
        assert_eq!((records[1].actor_name(), records[1].actor_thread_id().get()), (Some("remote"), 2));
        assert_eq!(records[0].lifetime_id().get(), 1);
        assert_eq!(records[1].lifetime_id().get(), 1);
        assert_eq!(records[2].lifetime_id().get(), 3);
        assert_eq!(records[3].lifetime_id().get(), 3);
        assert_eq!(records[4].lifetime_id().get(), 5);
        assert!(!records[4].allocation_recorded());
        assert_eq!(records[5].lifetime_id().get(), 6);
        let stack = capture
            .model()
            .capture()
            .stack(&records[0].call_site().stack_id().unwrap())
            .unwrap();
        let index = capture.filter_index.as_ref().unwrap();
        let addresses = stack.iter().map(|address| address.get()).collect::<Vec<_>>();
        assert_eq!(
            super::super::data::filtered_stack_with(
                &addresses,
                |address| index.lookup_address(address),
                super::super::data::AllocationStackFilter::All,
                true,
            ),
            ["application::runtime"]
        );
        assert!(capture.native_heaps().is_none());
    }

    #[test]
    fn common_symbols_render_and_filter_allocations_without_a_source() {
        use super::super::data::AllocationStackFilter;
        use super::super::filter::{FilterSpec, RuntimeStackMode};

        let mut decoded = allocation_capture();
        decoded.sources.clear();
        decoded.symbols = vec![
            {
                let mut updated = seismograph::snapshot::Symbol::new(Address::new(16));
                updated.name = Some("application::allocate".into());
                updated.filename = Some("src\\allocate.rs".into());
                updated.line = Some(9);
                updated
            },
            {
                let mut updated = seismograph::snapshot::Symbol::new(Address::new(32));
                updated.name = Some("application::release".into());
                updated
            },
        ];

        let capture = prepare(decoded).unwrap();
        let filtered = capture
            .filter_index
            .as_ref()
            .unwrap()
            .render(&FilterSpec::parse("function:application::allocate", "", false, RuntimeStackMode::Event).unwrap());

        let record_stack = |snapshot: &super::super::data::CapturedSnapshot, record: &seismograph_model::allocations::Record| {
            let stack = snapshot.model().capture().stack(&record.call_site().stack_id().unwrap()).unwrap();
            let index = snapshot.filter_index.as_ref().unwrap();
            let addresses = stack.iter().map(|address| address.get()).collect::<Vec<_>>();
            super::super::data::filtered_stack_with(
                &addresses,
                |address| index.lookup_address(address),
                AllocationStackFilter::All,
                true,
            )
        };
        let first = capture.model().allocations().records().next().unwrap();
        assert_eq!(record_stack(&capture, first), ["application::allocate (allocate.rs:9)"]);
        let filtered_records = filtered.model().allocations().records().collect::<Vec<_>>();
        assert_eq!(filtered_records.len(), 3);
        assert!(
            filtered_records
                .iter()
                .all(|record| record_stack(&filtered, record) == ["application::allocate (allocate.rs:9)"])
        );
        assert!(capture.native_heaps().is_none() && capture.mimalloc_heaps().is_none());
    }

    #[test]
    fn unresolved_common_symbols_preserve_distinct_frame_addresses() {
        use super::super::data::AllocationStackFilter;

        let mut decoded = allocation_capture();
        decoded.sources.clear();
        let unresolved = |address| seismograph::snapshot::Symbol::new(Address::new(address));
        decoded.symbols = vec![unresolved(16), unresolved(32)];

        let capture = prepare(decoded).unwrap();
        let records = capture.model().allocations().records().collect::<Vec<_>>();
        let index = capture.filter_index.as_ref().unwrap();
        let format = |record: &seismograph_model::allocations::Record| {
            let addresses = capture
                .model()
                .capture()
                .stack(&record.call_site().stack_id().unwrap())
                .unwrap()
                .iter()
                .map(|address| address.get())
                .collect::<Vec<_>>();
            super::super::data::filtered_stack_with(
                &addresses,
                |address| index.lookup_address(address),
                AllocationStackFilter::All,
                true,
            )
        };

        assert_eq!(
            (format(records[0]), format(records[1])),
            (vec!["0x0000000000000010".to_owned()], vec!["0x0000000000000020".to_owned()],)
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
        let records = allocations.model().allocations().records().collect::<Vec<_>>();
        assert_eq!(records.len(), 3);
        assert_eq!(
            records
                .iter()
                .map(|record| (record.lifetime_id().get(), record.allocation_recorded(), record.deallocated()))
                .collect::<Vec<_>>(),
            [(1, true, true), (3, true, true), (6, true, false)]
        );
        assert_eq!(
            allocations.native_heaps().unwrap().summary().source().session_id(),
            native.session_id
        );
        let frees = index.render(&FilterSpec::parse("", "crate:application", true, RuntimeStackMode::Event).unwrap());
        let records = frees.model().allocations().records().collect::<Vec<_>>();
        assert_eq!(records.len(), 3);
        assert_eq!(
            records
                .iter()
                .map(|record| (record.lifetime_id().get(), record.allocation_recorded()))
                .collect::<Vec<_>>(),
            [(1, true), (3, true), (5, false)]
        );
        assert_eq!(frees.native_heaps().unwrap().summary().source().session_id(), native.session_id);
    }

    #[test]
    fn unsupported_or_malformed_native_source_is_rejected() {
        let native = seismograph_rallocator::native::Snapshot::default();
        let mut unsupported = allocator_source(&native);
        unsupported.schema_version = 2;
        assert_eq!(
            prepare({
                let mut updated = DecodedSnapshot::default();
                updated.sources = vec![unsupported];
                updated
            })
            .err()
            .unwrap(),
            "unsupported allocator source schema 2"
        );
        let mut source = allocator_source(&native);
        source.data.pop();
        assert!(
            prepare({
                let mut updated = DecodedSnapshot::default();
                updated.sources = vec![source];
                updated
            })
            .is_err()
        );
    }
}
