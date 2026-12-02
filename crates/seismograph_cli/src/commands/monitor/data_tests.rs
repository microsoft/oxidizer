// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use seismograph::recorder::Policies;
use seismograph::recorder::event::{
    Address as RuntimeAddress, Event as RuntimeEvent, EventClock, EventKind as RuntimeEventKind, EventPayload, EventSequence,
    EventTimestamp, Events, NumericEvent, ObjectId,
};
use seismograph::recorder::io::{IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
use seismograph::recorder::runtime::{RuntimeEvent as RuntimeEventPayload, RuntimeId};
use seismograph::recorder::thread::{ThreadId, ThreadLog};
use seismograph_rallocator::callers::{
    AddressLookup, AddressLookupFields, Callers, CallersFields, Event, EventFields, EventKind, HeapKind,
};

use super::super::runtime_timeline::median_nanos;
use super::*;

#[test]
fn resized_retained_bytes_move_tiers_without_adding_allocation_traffic() {
    let mut snapshot = crate::allocator_view::Snapshot::new();
    snapshot.size_classes.push(crate::allocator_view::SizeClass {
        class_index: 0,
        block_bytes: 64,
        live_allocations: crate::allocator_view::Estimate::default(),
        requested_bytes: crate::allocator_view::Estimate::default(),
        usable_bytes: crate::allocator_view::Estimate::default(),
    });
    let mut allocation = Event::from_fields(EventFields {
        thread_log_id: 1,
        event_thread_id: 1,
        sequence: 1,
        allocation_id: 1,
        kind: EventKind::Allocated,
        heap_id: 0,
        heap_kind: HeapKind::General,
        freed_after_heap_release: false,
        address: 0x1000,
        size: 32,
        align: 8,
        call_stack: vec![0x2000],
    });
    allocation.resized_size = Some(100_000);
    let mut callers = Callers::default();
    callers.events = vec![allocation];
    snapshot.callers = Some(callers);

    let allocations = AllocationSnapshot::from_snapshot(&snapshot);
    let memory = MemorySnapshot::from_snapshot(&snapshot);

    assert_eq!(
        (
            allocations.hotspots[0].allocations,
            allocations.hotspots[0].allocated_bytes,
            allocations.hotspots[0].live_bytes
        ),
        (1, 32, 100_000)
    );
    assert_eq!(
        memory
            .tiers
            .iter()
            .flat_map(|tier| {
                tier.buckets.iter().map(|bucket| {
                    (
                        tier.kind,
                        bucket.allocations,
                        bucket.allocated_bytes,
                        bucket.live_allocations,
                        bucket.live_bytes,
                    )
                })
            })
            .collect::<Vec<_>>(),
        [(MemoryTier::Small, 1, 32, 0, 0), (MemoryTier::Medium, 0, 0, 1, 100_000)]
    );
}

#[test]
fn retained_memory_buckets_preserve_size_alignment_and_live_hotspot_boundaries() {
    let snapshot = crate::allocator_view::Snapshot::new();
    let classes = [64, 128, 4096, 8192].map(|block_bytes| MemorySizeClass {
        block_bytes,
        live_allocations: 0,
        capacity_blocks: 0,
        requested_bytes: 0,
        usable_bytes: 0,
    });
    for (size, align, tier, bucket) in [
        (64, 8, MemoryTier::Small, 64),
        (65, 8, MemoryTier::Small, 128),
        (128, 8, MemoryTier::Small, 128),
        (129, 8, MemoryTier::Small, 4096),
        (1, 64, MemoryTier::Small, 64),
        (1, 65, MemoryTier::Small, 128),
        (1, 4096, MemoryTier::Small, 4096),
        (1, 4097, MemoryTier::Medium, 1),
        (8192, 8, MemoryTier::Small, 8192),
        (8193, 8, MemoryTier::Medium, 14),
        (65536, 8, MemoryTier::Medium, 17),
    ] {
        let allocation = Event::from_fields(EventFields {
            thread_log_id: 1,
            event_thread_id: 1,
            sequence: 1,
            allocation_id: 1,
            kind: EventKind::Allocated,
            heap_id: 1,
            heap_kind: HeapKind::General,
            freed_after_heap_release: false,
            address: 0x1000,
            size,
            align,
            call_stack: vec![0x2000],
        });
        let mut unrelated_free = allocation.clone();
        unrelated_free.kind = EventKind::Deallocated;
        unrelated_free.allocation_id = 2;
        let events = [allocation, unrelated_free];

        let totals = retained_memory_totals(&snapshot, &classes, &HashSet::new(), &events);
        assert_eq!(totals.len(), 1);
        let buckets = &totals[&tier];
        assert_eq!(buckets.len(), 1);
        assert_eq!(
            buckets.keys().copied().collect::<Vec<_>>(),
            [bucket],
            "size {size}, alignment {align}"
        );
        let total = &buckets[&bucket];
        let hotspot = &total.hotspots[events[0].call_stack.as_slice()];
        assert_eq!(
            (
                total.allocations,
                total.allocated_bytes,
                total.live_allocations,
                total.live_bytes,
                hotspot.live_bytes
            ),
            (1, size, 1, size, size),
            "size {size}, alignment {align}"
        );
    }
}

#[test]
fn resize_details_keep_the_actor_origin_storage_and_orphan_evidence_separate() {
    for (address, movement) in [(0x1000, "in place"), (0x2000, "moved")] {
        let mut event = Event::from_fields(EventFields {
            thread_log_id: 11,
            event_thread_id: 22,
            sequence: 7,
            allocation_id: 5,
            kind: EventKind::Reallocated,
            heap_id: 9,
            heap_kind: HeapKind::General,
            freed_after_heap_release: false,
            address,
            size: 64,
            align: 16,
            call_stack: Vec::new(),
        });
        event.reallocation = Some(seismograph_rallocator::callers::Resize {
            old_address: 0x1000,
            old_size: 32,
        });
        let mut snapshot = crate::allocator_view::Snapshot::new();
        snapshot.callers = Some(Callers::from_fields(CallersFields {
            session_id: 0,
            total_events: 1,
            lost_events: 0,
            threads: Vec::new(),
            events: vec![event],
            thread_names: Vec::new(),
        }));

        let allocation = AllocationSnapshot::from_snapshot(&snapshot);
        let record = &allocation.records[0];
        assert_eq!(record.correlation, "orphan resize (no retained allocation)");
        let details = record.details();
        assert!(details[0].contains("actor recorder thread 22") && details[0].contains("sequence 7"));
        assert!(details[1].contains("lifetime #5") && details[1].contains("origin recorder log 11"));
        assert!(details[2].contains(&format!("Address 0x{address:x}")) && details[2].contains("recorded heap key 9"));
        assert!(details[3].contains("correlation keys may repeat"));
        assert!(details[4].contains(&format!("0x1000 / 32 B -> 0x{address:x} / 64 B")) && details[4].contains(movement));
    }
}

#[test]
fn gamma_survivor_allocation_tiers_check_alignment_and_rounded_slice_budget() {
    for (size, align, small, small_align, slice, region, expected) in [
        (0, 0, 1, 4096, 64, 128, MemoryTier::Small),
        (64, 8, 64, 4096, 64, 128, MemoryTier::Small),
        (1, 4096, 4096, 4096, 8192, 16384, MemoryTier::Small),
        (1, 4097, 8192, 4096, 8192, 16384, MemoryTier::Medium),
        (65, 8, 64, 4096, 64, 128, MemoryTier::Medium),
        (128, 8, 64, 4096, 64, 128, MemoryTier::Medium),
        (129, 8, 64, 4096, 64, 128, MemoryTier::Direct),
        (64, 8, 0, 4096, 64, 63, MemoryTier::Direct),
        (65, 8, 0, 4096, 64, 127, MemoryTier::Direct),
        (1, 129, 64, 4096, 128, 256, MemoryTier::Direct),
        (0, 0, 0, 0, 64, 0, MemoryTier::Direct),
    ] {
        assert_eq!(
            allocation_tier(size, align, small, small_align, slice, region),
            expected,
            "{size}/{align}"
        );
    }
    assert_eq!(histogram_bounds(0), (0, 0));
    assert_eq!(histogram_bounds(u64::MAX), (1 << 63, u64::MAX));
}

#[test]
fn gamma_survivor_windows_stack_paths_are_normalized_before_classification() {
    for (filename, primitive, allocation) in [
        (r"C:\SRC\PERFORMABLES\src\sync.rs", true, false),
        (r"C:\SRC\RALLOCATOR\src\alloc.rs", false, true),
        (r"C:\SRC\SEISMOGRAPH\src\lib.rs", true, true),
        (r"C:\RUST\LIBRARY\STD\SRC\thread.rs", true, true),
        (r"C:\SRC\APPLICATION\src\main.rs", false, false),
    ] {
        let lookup = AddressLookup::from_fields(AddressLookupFields {
            address: 1,
            symbol: None,
            filename: Some(filename.into()),
            line: None,
            column: None,
        });
        assert_eq!(is_internal_primitive_frame(Some(&lookup)), primitive, "{filename}");
        assert_eq!(is_internal_allocation_frame(Some(&lookup)), allocation, "{filename}");
    }
}

#[test]
fn gamma_survivor_retained_hotspots_count_only_allocations_and_live_identity_pairs() {
    let snapshot = crate::allocator_view::Snapshot::event_only();
    let classes = [MemorySizeClass {
        block_bytes: 64,
        live_allocations: 0,
        capacity_blocks: 0,
        requested_bytes: 0,
        usable_bytes: 0,
    }];
    let event = |id, kind, size, align| {
        Event::from_fields(EventFields {
            thread_log_id: 1,
            event_thread_id: 2,
            sequence: id,
            allocation_id: id,
            kind,
            heap_id: 1,
            heap_kind: HeapKind::General,
            freed_after_heap_release: false,
            address: 16,
            size,
            align,
            call_stack: vec![42],
        })
    };
    let events = [
        event(1, EventKind::Allocated, 64, 8),
        event(2, EventKind::Allocated, 16, 64),
        event(1, EventKind::Deallocated, 64, 8),
    ];
    let totals = retained_memory_totals(&snapshot, &classes, &HashSet::from([(1, 1)]), &events);
    let bucket = &totals[&MemoryTier::Small][&64];
    assert_eq!(
        (
            bucket.allocations,
            bucket.allocated_bytes,
            bucket.live_allocations,
            bucket.live_bytes
        ),
        (2, 80, 1, 16)
    );
    let hotspot = bucket.hotspots.get(&[42][..]).unwrap();
    assert_eq!(
        (
            hotspot.allocations,
            hotspot.allocated_bytes,
            hotspot.live_allocations,
            hotspot.live_bytes
        ),
        (2, 80, 1, 16)
    );
    assert_eq!(totals.len(), 1);
}

#[test]
fn gamma_survivor_retained_routing_uses_first_topology_and_exact_default_thresholds() {
    let event = |size, align| {
        Event::from_fields(EventFields {
            thread_log_id: 1,
            event_thread_id: 1,
            sequence: 1,
            allocation_id: 1,
            kind: EventKind::Allocated,
            heap_id: 1,
            heap_kind: HeapKind::General,
            freed_after_heap_release: false,
            address: 16,
            size,
            align,
            call_stack: Vec::new(),
        })
    };
    let tier = |snapshot: &crate::allocator_view::Snapshot, classes: &[MemorySizeClass], size, align| {
        let events = [event(size, align)];
        let totals = retained_memory_totals(snapshot, classes, &HashSet::new(), &events);
        assert_eq!(totals.len(), 1);
        *totals.keys().next().unwrap()
    };
    let mut snapshot = crate::allocator_view::Snapshot::event_only();
    for (size, align, expected) in [
        (1, 1, MemoryTier::Medium),
        (1, 65_536, MemoryTier::Medium),
        (1, 65_537, MemoryTier::Direct),
        (1_073_741_824, 8, MemoryTier::Medium),
        (1_073_741_825, 8, MemoryTier::Direct),
    ] {
        assert_eq!(tier(&snapshot, &[], size, align), expected, "{size}/{align}");
    }
    let classes = [MemorySizeClass {
        block_bytes: 8192,
        live_allocations: 0,
        capacity_blocks: 0,
        requested_bytes: 0,
        usable_bytes: 0,
    }];
    assert_eq!(tier(&snapshot, &classes, 4096, 4096), MemoryTier::Small);
    assert_eq!(tier(&snapshot, &classes, 4096, 4097), MemoryTier::Medium);
    snapshot.topology = vec![
        crate::allocator_topology::TopologyRegion {
            region_index: 0,
            base_address: 0,
            region_bytes: 1_073_741_824,
            slice_bytes: 65_536,
            used_bitmap: Vec::new(),
            slices: Vec::new(),
        },
        crate::allocator_topology::TopologyRegion {
            region_index: 1,
            base_address: 0,
            region_bytes: 32_768,
            slice_bytes: 8192,
            used_bitmap: Vec::new(),
            slices: Vec::new(),
        },
    ];
    assert_eq!(tier(&snapshot, &[], 65_536, 65_536), MemoryTier::Medium);
}

#[test]
fn gamma_survivor_io_summary_retains_read_write_kind_counts_and_order() {
    let event = |sequence, timestamp, kind, resource, operation, requested, completed, outcome| RuntimeEvent {
        thread_id: ThreadId::new(1),
        sequence: EventSequence::new(sequence),
        timestamp: EventTimestamp::from_ticks(timestamp),
        kind,
        payload: EventPayload::Io(IoEvent {
            operation_id: IoOperationId::from_raw(operation).unwrap(),
            resource_id: IoResourceId::from_raw(resource).unwrap(),
            buffer_id: None,
            requested_bytes: requested,
            completed_bytes: completed,
            buffer_len: requested,
            buffer_span_count: 1,
            resource_kind: IoResourceKind::File,
            outcome,
        }),
        call_stack: Vec::new(),
    };
    let summary = IoMonitorSnapshot::from_events(&Events {
        total_events: 6,
        events: vec![
            event(1, 1, RuntimeEventKind::IoReadStarted, 1, 1, 10, 0, IoOutcome::Pending),
            event(2, 2, RuntimeEventKind::IoWriteStarted, 1, 2, 20, 0, IoOutcome::Pending),
            event(3, 3, RuntimeEventKind::IoReadFinished, 1, 1, 10, 7, IoOutcome::Success),
            event(4, 4, RuntimeEventKind::IoWriteFinished, 1, 2, 20, 3, IoOutcome::Canceled),
            event(5, 5, RuntimeEventKind::IoWriteFinished, 2, 3, 30, 30, IoOutcome::Success),
            event(6, 6, RuntimeEventKind::IoReadFinished, 2, 4, 5, 5, IoOutcome::Success),
        ],
        ..Events::default()
    });
    assert_eq!(
        summary.resources.iter().map(|resource| resource.resource_id).collect::<Vec<_>>(),
        [2, 1]
    );
    let resource = &summary.resources[1];
    assert_eq!(
        (
            resource.events,
            resource.reads,
            resource.writes,
            resource.requested_bytes,
            resource.completed_bytes,
            resource.canceled
        ),
        (4, 1, 1, 30, 10, 1)
    );
    assert_eq!(
        resource
            .operations
            .iter()
            .map(|operation| (operation.operation_id, operation.kind))
            .collect::<Vec<_>>(),
        [(2, IoOperationKind::Write), (1, IoOperationKind::Read)]
    );
    assert_eq!(
        summary.resources[0]
            .operations
            .iter()
            .map(|operation| operation.kind)
            .collect::<Vec<_>>(),
        [IoOperationKind::Read, IoOperationKind::Write]
    );
}

#[test]
fn gamma_survivor_unclassified_io_operation_does_not_drop_later_classified_operations() {
    let event = |operation, kind| RuntimeEvent {
        thread_id: ThreadId::new(1),
        sequence: EventSequence::new(operation),
        timestamp: EventTimestamp::from_ticks(operation),
        kind,
        payload: EventPayload::Io(IoEvent {
            operation_id: IoOperationId::from_raw(operation).unwrap(),
            resource_id: IoResourceId::from_raw(operation).unwrap(),
            buffer_id: None,
            requested_bytes: 12,
            completed_bytes: 0,
            buffer_len: 12,
            buffer_span_count: 1,
            resource_kind: IoResourceKind::File,
            outcome: IoOutcome::Pending,
        }),
        call_stack: Vec::new(),
    };
    let summary = IoMonitorSnapshot::from_events(&Events {
        events: vec![event(1, RuntimeEventKind::ArcClone), event(2, RuntimeEventKind::IoWriteStarted)],
        ..Events::default()
    });
    let first = summary.resources.iter().find(|resource| resource.resource_id == 1).unwrap();
    let second = summary.resources.iter().find(|resource| resource.resource_id == 2).unwrap();
    assert!(first.operations.is_empty());
    assert_eq!(
        second
            .operations
            .iter()
            .map(|operation| (operation.operation_id, operation.kind))
            .collect::<Vec<_>>(),
        [(2, IoOperationKind::Write)]
    );
}

#[test]
fn model_enum_navigation_and_labels_cover_every_variant() {
    assert_eq!(
        PrimitiveKind::PRIMITIVES.map(|kind| (super::super::formatting::family_label(kind), kind.operations().len())),
        [
            ("Arc", 5),
            ("Mutex", 6),
            ("RwLock", 9),
            ("Barrier", 3),
            ("Condvar", 3),
            ("Notify", 3),
            ("OnceLock / LazyLock", 3),
            ("Channel", 6),
        ]
    );
    assert_eq!(
        [MemoryTier::Small, MemoryTier::Medium, MemoryTier::Direct,].map(|tier| (tier.next(), tier.previous())),
        [
            (MemoryTier::Medium, MemoryTier::Direct),
            (MemoryTier::Direct, MemoryTier::Small),
            (MemoryTier::Small, MemoryTier::Medium),
        ]
    );
    assert_eq!(
        [
            AllocationSort::Allocations,
            AllocationSort::AllocatedBytes,
            AllocationSort::AverageBytes,
            AllocationSort::MaximumBytes,
            AllocationSort::LiveAllocations,
            AllocationSort::LiveBytes,
        ]
        .map(|sort| (sort.next(), sort.previous())),
        [
            (AllocationSort::AllocatedBytes, AllocationSort::LiveBytes),
            (AllocationSort::AverageBytes, AllocationSort::Allocations),
            (AllocationSort::MaximumBytes, AllocationSort::AllocatedBytes),
            (AllocationSort::LiveAllocations, AllocationSort::AverageBytes),
            (AllocationSort::LiveBytes, AllocationSort::MaximumBytes),
            (AllocationSort::Allocations, AllocationSort::LiveAllocations),
        ]
    );
    assert_eq!(
        [
            PrimitiveSort::Events,
            PrimitiveSort::Objects,
            PrimitiveSort::Threads,
            PrimitiveSort::Hotspots,
        ]
        .map(|sort| (sort.next(), sort.previous())),
        [
            (PrimitiveSort::Objects, PrimitiveSort::Hotspots),
            (PrimitiveSort::Threads, PrimitiveSort::Events),
            (PrimitiveSort::Hotspots, PrimitiveSort::Objects),
            (PrimitiveSort::Events, PrimitiveSort::Threads),
        ]
    );
    assert_eq!(
        (AllocationStackFilter::Application.toggle(), AllocationStackFilter::All.toggle()),
        (AllocationStackFilter::All, AllocationStackFilter::Application)
    );
}

#[test]
fn io_and_cache_labels_cover_every_supported_variant() {
    assert_eq!([IoOperationKind::Read.label(), IoOperationKind::Write.label()], ["Read", "Write"]);
    assert_eq!(
        CACHE_EVENT_KINDS.map(cache_event_label),
        [
            "Hit",
            "Miss",
            "Expired",
            "Get error",
            "Inserted",
            "Insert rejected",
            "Insert error",
            "Invalidated",
            "Invalidate error",
            "Cleared",
            "Clear error",
            "Refresh hit",
            "Refresh miss",
            "Refresh error",
            "Evicted",
            "Compute succeeded",
            "Compute failed",
            "Compute returned none",
            "Promotion accepted",
            "Promotion rejected",
            "Promotion failed",
            "Refresh suppressed",
        ]
    );
    assert_eq!(cache_event_label(RuntimeEventKind::MutexAccess), "Unknown");
}

#[test]
fn primitive_operation_metadata_covers_every_variant() {
    let operations = [
        Operation::ArcCreate,
        Operation::ArcClone,
        Operation::ArcDeref,
        Operation::ArcDrop,
        Operation::ArcRelocate,
        Operation::MutexAccess,
        Operation::MutexContention,
        Operation::MutexRelease,
        Operation::RwLockReadAccess,
        Operation::RwLockReadContention,
        Operation::RwLockReadRelease,
        Operation::RwLockWriteAccess,
        Operation::RwLockWriteContention,
        Operation::RwLockWriteRelease,
        Operation::BarrierAccess,
        Operation::BarrierContention,
        Operation::BarrierRelease,
        Operation::CondvarAccess,
        Operation::CondvarContention,
        Operation::CondvarNotify,
        Operation::NotifyAccess,
        Operation::NotifyContention,
        Operation::NotifySignal,
        Operation::OnceAccess,
        Operation::OnceContention,
        Operation::OnceInitialize,
        Operation::ChannelSend,
        Operation::ChannelSendContention,
        Operation::ChannelReceive,
        Operation::ChannelReceiveContention,
        Operation::ChannelClose,
        Operation::ChannelHighWatermark,
        Operation::LockPoisoned,
        Operation::LockPoisonObserved,
        Operation::LockPoisonCleared,
    ];

    assert_eq!(
        operations.map(super::super::formatting::primitive_operation_label),
        [
            "Create",
            "Clone",
            "Deref",
            "Final drop",
            "Relocate",
            "Acquisition",
            "Contention",
            "Release",
            "Read acquisition",
            "Read contention",
            "Read release",
            "Write acquisition",
            "Write contention",
            "Write release",
            "Completed wait",
            "Blocked wait",
            "Generation release",
            "Completed wait",
            "Blocked wait",
            "Notification",
            "Completed wait",
            "No immediate permit",
            "Notification",
            "Access",
            "Contention",
            "Initialization",
            "Send",
            "Send contention",
            "Receive",
            "Receive wait (empty)",
            "Close",
            "High watermark",
            "Poisoned",
            "Poison observed",
            "Poison cleared",
        ]
    );
    assert_eq!(
        (
            Operation::MutexContention.is_contention(),
            Operation::ArcClone.is_contention(),
            Operation::LockPoisoned.is_lock_poison(),
            Operation::ArcClone.is_lock_poison(),
        ),
        (true, false, true, false)
    );
    for kind in PrimitiveKind::PRIMITIVES {
        for operation in operations {
            let _ = kind.identifies(operation.event_kind());
        }
    }
}

#[test]
fn thread_operation_metadata_covers_every_variant() {
    for kind in Operation::ALL {
        assert!(!super::super::formatting::operation_label(kind).is_empty());
        assert!(!super::super::thread_ui::relationship_label(kind).is_empty());
        for related in Operation::ALL {
            let _ = kind.is_related(related.event_kind());
        }
    }
    assert_eq!(super::super::formatting::operation_label(Operation::Allocation), "Allocation");
    assert_eq!(
        super::super::formatting::operation_label(Operation::ChannelHighWatermark),
        "Channel high watermark"
    );
    assert_eq!(
        super::super::thread_ui::relationship_label(Operation::Allocation),
        "Threads that resized or deallocated these allocations"
    );
    assert_eq!(
        super::super::thread_ui::relationship_label(Operation::MutexAccess),
        "Threads (including self) observed on the same Mutex objects"
    );
    assert_eq!(
        (
            Operation::MutexContention.is_contention(),
            Operation::ArcClone.is_contention(),
            Operation::Allocation.is_allocation(),
            Operation::ArcClone.is_allocation(),
            Operation::ArcClone.is_related(RuntimeEventKind::ArcDeref),
            Operation::ArcClone.is_related(RuntimeEventKind::MutexAccess),
        ),
        (true, false, true, false, true, false)
    );
}

#[test]
fn identical_thread_stacks_are_counted() {
    let events = [
        RuntimeEvent {
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(1),
            timestamp: EventTimestamp::from_ticks(1),
            kind: RuntimeEventKind::ArcClone,
            payload: EventPayload::Object(ObjectId::new(7)),
            call_stack: vec![RuntimeAddress::new(0x1000)],
        },
        RuntimeEvent {
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(2),
            timestamp: EventTimestamp::from_ticks(2),
            kind: RuntimeEventKind::ArcClone,
            payload: EventPayload::Object(ObjectId::new(7)),
            call_stack: vec![RuntimeAddress::new(0x1000)],
        },
    ];

    assert_eq!(
        thread_stacks(events.iter(), Operation::ArcClone, &mut ThreadStacks::new(&[])),
        ThreadStackSet::One(ThreadStack {
            count: 2,
            frames: Arc::new(ThreadFrames {
                application: vec!["0x0000000000001000".into()],
                complete: vec!["0x0000000000001000".into()],
            }),
        })
    );
}

#[test]
fn empty_thread_events_have_no_representative_stack() {
    let stacks = thread_stacks(std::iter::empty(), Operation::ArcClone, &mut ThreadStacks::new(&[]));
    assert_eq!((stacks.first(), &stacks), (None, &ThreadStackSet::Empty));
}

#[test]
fn compact_stack_sets_preserve_the_first_stack_and_order() {
    let stack = |count| ThreadStack {
        count,
        frames: Arc::new(ThreadFrames {
            application: vec!["application::run".into()],
            complete: vec!["application::run".into()],
        }),
    };
    let first = stack(3);
    let second = stack(1);
    let empty = ThreadStackSet::from(Vec::new());
    let one = ThreadStackSet::from(vec![first.clone()]);
    let many = ThreadStackSet::from(vec![first.clone(), second.clone()]);
    assert_eq!(
        (empty, one, many.first(), &many),
        (
            ThreadStackSet::Empty,
            ThreadStackSet::One(first.clone()),
            Some(&first),
            &ThreadStackSet::Many(vec![first.clone(), second]),
        ),
    );
}

#[test]
fn unrelated_operations_on_the_same_object_do_not_link_threads() {
    let events = Events {
        events: [RuntimeEventKind::ArcClone, RuntimeEventKind::MutexAccess]
            .into_iter()
            .enumerate()
            .map(|(index, kind)| RuntimeEvent {
                thread_id: ThreadId::new(u64::try_from(index).unwrap() + 1),
                sequence: EventSequence::new(1),
                timestamp: EventTimestamp::from_ticks(1),
                kind,
                payload: EventPayload::Object(ObjectId::new(7)),
                call_stack: Vec::new(),
            })
            .collect(),
        ..Default::default()
    };
    let snapshot = ThreadSnapshot::from_events(&events, &[]);
    let operations = snapshot
        .threads
        .iter()
        .flat_map(|thread| &thread.operations)
        .filter(|operation| operation.events > 0)
        .map(|operation| (operation.events, operation.objects, operation.participants.len()))
        .collect::<Vec<_>>();
    assert_eq!(operations, [(1, 1, 1), (1, 1, 1)]);
    for thread in &snapshot.threads {
        assert!(
            thread
                .operations
                .iter()
                .flat_map(|operation| &operation.participants)
                .all(|participant| { participant.thread_id == thread.thread_id })
        );
    }
}

#[test]
fn stack_formatting_filters_internal_frames_and_handles_missing_metadata() {
    let lookups = [
        AddressLookup::from_fields(AddressLookupFields {
            address: 1,
            symbol: Some("<std::alloc::allocate>".into()),
            filename: None,
            line: None,
            column: None,
        }),
        AddressLookup::from_fields(AddressLookupFields {
            address: 2,
            symbol: Some("app::run".into()),
            filename: Some(r"C:\src\app.rs".into()),
            line: Some(7),
            column: None,
        }),
        AddressLookup::from_fields(AddressLookupFields {
            address: 3,
            symbol: None,
            filename: Some(r"C:\src\file.rs".into()),
            line: None,
            column: None,
        }),
    ];
    let lookups = lookups.iter().map(|lookup| (lookup.address, lookup)).collect::<HashMap<_, _>>();

    assert_eq!(
        (
            hotspot_stack(&[1, 2], &lookups, AllocationStackFilter::Application),
            primitive_stack(&[1], &lookups, AllocationStackFilter::Application),
            hotspot_stack(&[1], &lookups, AllocationStackFilter::Application),
            hotspot_stack(&[4], &lookups, AllocationStackFilter::Application),
            format_hotspot_frame(3, lookups.get(&3).copied()),
            format_hotspot_frame(4, None),
        ),
        (
            vec!["app::run (app.rs:7)".to_owned()],
            vec!["No application frames after filtering".to_owned()],
            vec!["No application frames after filtering".to_owned()],
            vec!["0x0000000000000004".to_owned()],
            "0x0000000000000003 (file.rs)".to_owned(),
            "0x0000000000000004".to_owned(),
        )
    );
}

#[test]
#[cfg_attr(miri, ignore = "quadratic differential stress test requires native execution")]
fn thread_object_index_matches_reference_for_every_operation_and_event_order() {
    let mut events = Vec::new();
    for object in 1..=16 {
        for thread in 1..=4 {
            for (index, kind) in Operation::ALL.into_iter().enumerate() {
                for repetition in 0..=(index % 3) {
                    events.push(RuntimeEvent {
                        thread_id: ThreadId::new(thread),
                        sequence: EventSequence::new(u64::try_from(events.len()).unwrap()),
                        timestamp: EventTimestamp::from_ticks(1),
                        kind: kind.event_kind(),
                        payload: EventPayload::Object(ObjectId::new(object)),
                        call_stack: vec![RuntimeAddress::new(0x1000 + u64::try_from(repetition % 2).unwrap())],
                    });
                }
            }
        }
    }
    let mut decoded = Events {
        events,
        threads: vec![ThreadLog {
            thread_id: ThreadId::new(99),
            name: "empty thread".into(),
            total_events: 12,
            lost_events: 5,
        }],
        ..Default::default()
    };
    let canonical = |mut snapshot: ThreadSnapshot| {
        for object in snapshot
            .threads
            .iter_mut()
            .flat_map(|thread| &mut thread.operations)
            .flat_map(|operation| &mut operation.participants)
            .flat_map(|participant| &mut participant.objects)
        {
            for stacks in [&mut object.selected_stacks, &mut object.related_stacks] {
                if let ThreadStackSet::Many(stacks) = stacks {
                    stacks.sort_unstable_by(|left, right| {
                        left.count
                            .cmp(&right.count)
                            .then_with(|| left.frames.complete.cmp(&right.frames.complete))
                    });
                }
            }
        }
        snapshot
    };
    for _ in 0..2 {
        assert_eq!(
            canonical(ThreadSnapshot::from_events(&decoded, &[])),
            canonical(ThreadSnapshot::from_events_reference(&decoded, &[])),
        );
        decoded.events.reverse();
    }
}

#[test]
fn thread_summary_shares_formatted_stacks_across_objects() {
    let object_count = if cfg!(miri) { 32 } else { 2_000 };
    let events = Events {
        events: (1..=object_count)
            .flat_map(|object| {
                [1, 2].map(|thread| RuntimeEvent {
                    thread_id: ThreadId::new(thread),
                    sequence: EventSequence::new(object),
                    timestamp: EventTimestamp::from_ticks(object),
                    kind: RuntimeEventKind::ArcClone,
                    payload: EventPayload::Object(ObjectId::new(object)),
                    call_stack: vec![RuntimeAddress::new(0x1000)],
                })
            })
            .collect(),
        ..Default::default()
    };
    let snapshot = ThreadSnapshot::from_events(&events, &[]);
    for thread in &snapshot.threads {
        let operation = thread
            .operations
            .iter()
            .find(|operation| operation.kind == Operation::ArcClone)
            .unwrap();
        let objects = &operation.participants[0].objects;
        assert_eq!(
            (operation.events, operation.objects, objects.len()),
            (object_count, object_count, usize::try_from(object_count).unwrap())
        );
        let first = objects.first().unwrap().selected_stack().unwrap();
        let last = objects.last().unwrap().related_stack().unwrap();
        assert!(Arc::ptr_eq(&first.frames, &last.frames));
    }
}

#[test]
fn thread_snapshot_hides_monitor_internal_threads() {
    let events = Events {
        threads: vec![
            ThreadLog {
                thread_id: ThreadId::new(1),
                name: "arty-async-0".into(),
                total_events: 1,
                ..ThreadLog::default()
            },
            ThreadLog {
                thread_id: ThreadId::new(2),
                name: "seismograph-monitor-client".into(),
                total_events: 1,
                ..ThreadLog::default()
            },
        ],
        events: [1_u64, 2]
            .map(|thread| RuntimeEvent {
                thread_id: ThreadId::new(thread),
                sequence: EventSequence::new(1),
                timestamp: EventTimestamp::from_ticks(1),
                kind: RuntimeEventKind::ArcClone,
                payload: EventPayload::Object(ObjectId::new(thread)),
                call_stack: Vec::new(),
            })
            .to_vec(),
        ..Events::default()
    };

    let snapshot = ThreadSnapshot::from_events(&events, &[]);

    assert_eq!(snapshot.hidden_internal_threads, 1);
    assert_eq!(
        snapshot
            .threads
            .iter()
            .map(|thread| (thread.name.as_str(), thread.retained_events))
            .collect::<Vec<_>>(),
        [("arty-async-0", 1)]
    );
}

#[test]
fn allocation_routing_and_histogram_bounds_cover_edges() {
    assert_eq!(
        (
            allocation_tier(1, 1, 64, 4_096, 65_536, 1 << 30),
            allocation_tier(65, 1, 64, 4_096, 65_536, 1 << 30),
            allocation_tier(1, 65_537, 64, 4_096, 65_536, 1 << 30),
            histogram_bucket(0),
            histogram_bucket(1),
            histogram_bounds(0),
            histogram_bounds(1),
            histogram_bounds(64),
        ),
        (
            MemoryTier::Small,
            MemoryTier::Medium,
            MemoryTier::Direct,
            0,
            1,
            (0, 0),
            (1, 1),
            (1 << 63, u64::MAX),
        )
    );
}

#[test]
fn sorting_helpers_cover_every_column_and_direction() {
    let operations = PrimitiveGroup {
        kind: PrimitiveKind::Arc,
        events: 0,
        objects: 0,
        contentions: 0,
        operations: vec![
            PrimitiveOperation {
                kind: Operation::ArcClone,
                events: 1,
                objects: 2,
                threads: 3,
                hotspots: vec![PrimitiveHotspot {
                    count: 1,
                    application_stack: Vec::new(),
                    complete_stack: Vec::new(),
                }],
            },
            PrimitiveOperation {
                kind: Operation::ArcDeref,
                events: 2,
                objects: 3,
                threads: 4,
                hotspots: vec![
                    PrimitiveHotspot {
                        count: 1,
                        application_stack: Vec::new(),
                        complete_stack: Vec::new(),
                    },
                    PrimitiveHotspot {
                        count: 1,
                        application_stack: Vec::new(),
                        complete_stack: Vec::new(),
                    },
                ],
            },
        ],
    };
    for sort in [
        PrimitiveSort::Events,
        PrimitiveSort::Objects,
        PrimitiveSort::Threads,
        PrimitiveSort::Hotspots,
    ] {
        assert_eq!(operations.sorted_operations(sort, false)[0].kind, Operation::ArcClone);
        assert_eq!(operations.sorted_operations(sort, true)[0].kind, Operation::ArcDeref);
    }

    let hotspot = |allocations, allocated_bytes, live_allocations, live_bytes| AllocationHotspot {
        allocations,
        allocated_bytes,
        max_allocation_bytes: allocated_bytes.checked_div(allocations).unwrap_or_default(),
        live_allocations,
        live_bytes,
        application_stack: Vec::new(),
        complete_stack: Vec::new(),
    };
    let allocations = AllocationSnapshot {
        records: Vec::new(),
        thread_count: 0,
        total_events: 0,
        retained_events: 0,
        lost_events: 0,
        hotspots: vec![hotspot(1, 10, 1, 10), hotspot(2, 40, 2, 40)],
    };
    for sort in [
        AllocationSort::Allocations,
        AllocationSort::AllocatedBytes,
        AllocationSort::AverageBytes,
        AllocationSort::MaximumBytes,
        AllocationSort::LiveAllocations,
        AllocationSort::LiveBytes,
    ] {
        assert_eq!(allocations.sorted_hotspots(sort, false)[0].allocations, 1);
        assert_eq!(allocations.sorted_hotspots(sort, true)[0].allocations, 2);
    }
    assert_eq!((average_bytes(&hotspot(0, 10, 0, 0)), average_bytes(&hotspot(4, 10, 0, 0))), (0, 2));
}

#[test]
fn snapshot_accessors_cover_empty_and_populated_stacks() {
    let allocation = AllocationHotspot {
        allocations: 1,
        allocated_bytes: 1,
        max_allocation_bytes: 1,
        live_allocations: 1,
        live_bytes: 1,
        application_stack: vec!["app".into()],
        complete_stack: vec!["internal".into(), "app".into()],
    };
    let primitive = PrimitiveHotspot {
        count: 1,
        application_stack: Vec::new(),
        complete_stack: vec!["internal".into()],
    };
    let object = ThreadObject {
        object_id: 1,
        selected_events: 2,
        related_events: 3,
        selected_stacks: ThreadStackSet::One(ThreadStack {
            count: 1,
            frames: Arc::new(ThreadFrames {
                application: vec!["selected".into()],
                complete: vec!["selected-all".into()],
            }),
        }),
        related_stacks: ThreadStackSet::Empty,
    };

    assert_eq!(
        (
            allocation.location(AllocationStackFilter::Application),
            allocation.stack(AllocationStackFilter::All),
            primitive.location(AllocationStackFilter::Application),
            primitive.stack(AllocationStackFilter::All),
            object.hotness(),
            object.selected_stack().unwrap().stack(AllocationStackFilter::Application),
            object.related_stack(),
        ),
        (
            "app",
            &["internal".to_owned(), "app".to_owned()][..],
            "Backtraces disabled",
            &["internal".to_owned()][..],
            5,
            &["selected".to_owned()][..],
            None,
        )
    );
}

#[test]
fn retained_memory_totals_handle_missing_inputs() {
    let snapshot = crate::allocator_view::Snapshot::new();
    assert!(retained_memory_totals(&snapshot, &[], &HashSet::new(), &[]).is_empty());
}

#[test]
fn median_handles_skewed_odd_samples() {
    assert_eq!(median_nanos(&mut [100, 1, 2]), Some(2));
}

#[test]
fn median_rounds_even_samples_down() {
    assert_eq!(median_nanos(&mut [100, 4, 1, 3]), Some(3));
}

#[test]
fn median_distinguishes_absent_and_zero_samples() {
    assert_eq!(
        [median_nanos(&mut []), median_nanos(&mut [0]), median_nanos(&mut [0, 0])],
        [None, Some(0), Some(0)]
    );
}

#[test]
fn median_handles_maximum_samples_without_overflow() {
    assert_eq!(
        [
            median_nanos(&mut [u64::MAX]),
            median_nanos(&mut [u64::MAX, u64::MAX]),
            median_nanos(&mut [u64::MAX, u64::MAX - 1]),
            median_nanos(&mut [u64::MAX, 0]),
        ],
        [Some(u64::MAX), Some(u64::MAX), Some(u64::MAX - 1), Some(u64::MAX / 2)]
    );
}

#[test]
fn allocation_snapshot_without_callers_and_unmatched_deallocation_is_empty() {
    let mut snapshot = crate::allocator_view::Snapshot::new();
    assert_eq!(
        AllocationSnapshot::from_snapshot(&snapshot),
        AllocationSnapshot {
            records: Vec::new(),
            thread_count: 0,
            total_events: 0,
            retained_events: 0,
            lost_events: 0,
            hotspots: Vec::new(),
        }
    );

    let mut event = Event::default();
    event.kind = EventKind::Deallocated;
    snapshot.callers = Some(Callers::from_fields(CallersFields {
        session_id: 0,
        total_events: 1,
        lost_events: 0,
        threads: Vec::new(),
        events: vec![event],
        thread_names: Vec::new(),
    }));
    assert!(AllocationSnapshot::from_snapshot(&snapshot).hotspots.is_empty());
}

#[test]
fn memory_bucket_ranks_equal_counts_by_allocated_bytes() {
    let mut total = MemoryBucketTotal::default();
    total.hotspots.insert(
        &[1],
        MemoryHotspotTotal {
            allocations: 1,
            allocated_bytes: 10,
            ..MemoryHotspotTotal::default()
        },
    );
    total.hotspots.insert(
        &[2],
        MemoryHotspotTotal {
            allocations: 1,
            allocated_bytes: 20,
            ..MemoryHotspotTotal::default()
        },
    );

    assert_eq!(memory_bucket(1, 2, total, &HashMap::new()).hotspots[0].allocated_bytes, 20);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the single assertion compares the complete memory snapshot fixture"
)]
fn memory_snapshot_summarizes_regions_and_slices() {
    let mut snapshot = crate::allocator_view::Snapshot::new();
    snapshot.stats.live_bytes = 10;
    snapshot.stats.peak_live_bytes = 20;
    snapshot.stats.mapped_bytes = 30;
    snapshot.stats.allocations = 40;
    snapshot.regions.push(crate::allocator_view::Region {
        reserved_bytes: 1_024,
        used_slices: 3,
        free_slices: 13,
        ..crate::allocator_view::Region::default()
    });
    let mut topology = crate::allocator_topology::TopologyRegion {
        slice_bytes: 64 * 1024,
        ..crate::allocator_topology::TopologyRegion::default()
    };
    for kind in [
        crate::allocator_topology::SliceKind::Small,
        crate::allocator_topology::SliceKind::Medium,
        crate::allocator_topology::SliceKind::Medium,
        crate::allocator_topology::SliceKind::Bump,
        crate::allocator_topology::SliceKind::Unknown,
        crate::allocator_topology::SliceKind::Unknown,
    ] {
        let mut slice = crate::allocator_topology::Slice {
            kind,
            ..crate::allocator_topology::Slice::default()
        };
        if kind == crate::allocator_topology::SliceKind::Small {
            slice.segments.push(crate::allocator_topology::Segment {
                index: 0,
                class_index: 2,
                context: false,
                live_blocks: 0,
                usable_blocks: 100,
                utilization_tracked: false,
            });
        }
        if kind == crate::allocator_topology::SliceKind::Medium {
            slice.span_slices = 2;
            slice.requested_bytes = 80_000;
            slice.usable_bytes = 96_000;
        }
        topology.slices.push(slice);
    }
    snapshot.topology.push(topology);
    snapshot.size_classes.push(crate::allocator_view::SizeClass {
        class_index: 2,
        block_bytes: 64,
        live_allocations: crate::allocator_view::Estimate {
            value: 25,
            lower_bound: 24,
            upper_bound: 26,
        },
        requested_bytes: crate::allocator_view::Estimate {
            value: 1_200,
            lower_bound: 1_100,
            upper_bound: 1_300,
        },
        usable_bytes: crate::allocator_view::Estimate {
            value: 1_600,
            lower_bound: 1_536,
            upper_bound: 1_664,
        },
    });

    assert_eq!(
        MemorySnapshot::from_snapshot(&snapshot),
        MemorySnapshot {
            live_bytes: 10,
            peak_live_bytes: 20,
            peak_live_bytes_scope: crate::allocator_view::PeakLiveBytesScope::Unavailable,
            mapped_bytes: 30,
            allocations: 40,
            reserved_bytes: 1_024,
            used_slices: 3,
            free_slices: 13,
            slice_bytes: 64 * 1024,
            small_slices: 1,
            medium_slices: 2,
            bump_slices: 1,
            unknown_slices: 2,
            regions: vec![MemoryRegion {
                index: 0,
                reserved_bytes: 1_024,
                used_slices: 3,
                free_slices: 13,
            }],
            size_classes: vec![MemorySizeClass {
                block_bytes: 64,
                live_allocations: 25,
                capacity_blocks: 100,
                requested_bytes: 1_200,
                usable_bytes: 1_600,
            }],
            medium_allocations: MediumAllocations {
                count: 2,
                requested_bytes: 160_000,
                usable_bytes: 192_000,
                span_slices: 4,
                largest_requested_bytes: 80_000,
            },
            tiers: vec![
                MemoryTierData {
                    kind: MemoryTier::Small,
                    current_allocations: 25,
                    current_bytes: 1_200,
                    buckets: vec![MemoryBucket {
                        lower_bytes: 1,
                        upper_bytes: 64,
                        allocations: 0,
                        allocated_bytes: 0,
                        live_allocations: 0,
                        live_bytes: 0,
                        topology_live_allocations: Some(25),
                        capacity_blocks: Some(100),
                        requested_bytes: Some(1_200),
                        usable_bytes: Some(1_600),
                        hotspots: Vec::new(),
                    }],
                },
                MemoryTierData {
                    kind: MemoryTier::Medium,
                    current_allocations: 2,
                    current_bytes: 160_000,
                    buckets: Vec::new(),
                },
                MemoryTierData {
                    kind: MemoryTier::Direct,
                    current_allocations: 0,
                    current_bytes: 0,
                    buckets: Vec::new(),
                },
            ],
        }
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the single assertion covers every retained allocation routing boundary"
)]
fn memory_snapshot_groups_retained_allocations_by_routing_shape() {
    let mut snapshot = crate::allocator_view::Snapshot::new();
    snapshot.size_classes.push(crate::allocator_view::SizeClass {
        class_index: 0,
        block_bytes: 64,
        live_allocations: crate::allocator_view::Estimate::default(),
        requested_bytes: crate::allocator_view::Estimate::default(),
        usable_bytes: crate::allocator_view::Estimate::default(),
    });
    snapshot.size_classes.push(crate::allocator_view::SizeClass {
        class_index: 1,
        block_bytes: 4_096,
        live_allocations: crate::allocator_view::Estimate::default(),
        requested_bytes: crate::allocator_view::Estimate::default(),
        usable_bytes: crate::allocator_view::Estimate::default(),
    });
    let event = |allocation_id, size, align, address| {
        Event::from_fields(EventFields {
            thread_log_id: 1,
            event_thread_id: 1,
            sequence: allocation_id,
            allocation_id,
            kind: EventKind::Allocated,
            heap_id: 1,
            heap_kind: HeapKind::General,
            freed_after_heap_release: false,
            address: allocation_id * 16,
            size,
            align,
            call_stack: vec![address],
        })
    };
    snapshot.callers = Some(Callers::from_fields(CallersFields {
        session_id: 1,
        total_events: 7,
        lost_events: 0,
        threads: Vec::new(),
        events: vec![
            event(1, 32, 8, 0x1000),
            event(2, 100_000, 8, 0x2000),
            event(3, 32, 128 * 1024, 0x3000),
            event(4, 2_000, 2_048, 0x1000),
            event(5, 64, 65_540, 0x3000),
            event(6, 3_000_000, 8, 0x2000),
            event(7, 2_048, 8_192, 0x2000),
        ],
        thread_names: Vec::new(),
    }));
    snapshot.addresses = [("app::small", 0x1000), ("app::medium", 0x2000), ("app::direct", 0x3000)]
        .into_iter()
        .map(|(symbol, address)| {
            AddressLookup::from_fields(AddressLookupFields {
                address,
                symbol: Some(symbol.into()),
                filename: None,
                line: None,
                column: None,
            })
        })
        .collect();

    let memory = MemorySnapshot::from_snapshot(&snapshot);

    assert_eq!(
        memory
            .tiers
            .iter()
            .map(|tier| {
                (
                    tier.kind,
                    tier.buckets
                        .iter()
                        .map(|bucket| {
                            (
                                bucket.lower_bytes,
                                bucket.upper_bytes,
                                bucket.allocations,
                                bucket.allocated_bytes,
                                bucket.live_allocations,
                                bucket.live_bytes,
                                bucket.hotspots[0].location(AllocationStackFilter::Application),
                            )
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>(),
        vec![
            (
                MemoryTier::Small,
                vec![(1, 64, 1, 32, 1, 32, "app::small"), (65, 4_096, 1, 2_000, 1, 2_000, "app::small"),],
            ),
            (
                MemoryTier::Medium,
                vec![
                    (2_048, 4_095, 1, 2_048, 1, 2_048, "app::medium"),
                    (65_536, 131_071, 1, 100_000, 1, 100_000, "app::medium"),
                    (2_097_152, 4_194_303, 1, 3_000_000, 1, 3_000_000, "app::medium"),
                ],
            ),
            (
                MemoryTier::Direct,
                vec![(32, 63, 1, 32, 1, 32, "app::direct"), (64, 127, 1, 64, 1, 64, "app::direct"),],
            ),
        ]
    );
}

#[test]
fn every_internal_frame_marker_is_filtered_independently() {
    let lookup = |symbol: Option<&str>, filename: Option<&str>| {
        AddressLookup::from_fields(AddressLookupFields {
            address: 1,
            symbol: symbol.map(str::to_owned),
            filename: filename.map(str::to_owned),
            line: None,
            column: None,
        })
    };
    let primitive_symbols = [
        "performables::operation",
        "seismograph::record",
        "seismograph::recorder::try_record",
        "std::thread::spawn",
        "alloc::vec::Vec",
        "core::option::Option",
        "backtrace::trace",
    ];
    let primitive_files = [
        "/repo/performables/src/lib.rs",
        "/repo/seismograph/src/lib.rs",
        "/rust/library/std/src/thread.rs",
        "/rust/library/alloc/src/vec.rs",
        "/rust/library/core/src/option.rs",
    ];
    let allocation_symbols = [
        "rallocator::allocate",
        "seismograph::record",
        "seismograph::recorder::try_record",
        "seismograph_rallocator::capture",
        "std::alloc::alloc",
        "alloc::alloc::alloc",
        "core::ptr::write",
    ];
    let allocation_files = [
        "/repo/rallocator/src/lib.rs",
        "/repo/seismograph/src/lib.rs",
        "/repo/seismograph_rallocator/src/lib.rs",
        "/rust/library/std/src/alloc.rs",
        "/rust/library/alloc/src/alloc.rs",
        "/rust/library/core/src/ptr.rs",
    ];

    assert_eq!(
        (
            primitive_symbols.map(|symbol| is_internal_primitive_frame(Some(&lookup(Some(symbol), None)))),
            primitive_files.map(|filename| is_internal_primitive_frame(Some(&lookup(None, Some(filename))))),
            allocation_symbols.map(|symbol| is_internal_allocation_frame(Some(&lookup(Some(symbol), None)))),
            allocation_files.map(|filename| is_internal_allocation_frame(Some(&lookup(None, Some(filename))))),
            is_internal_primitive_frame(Some(&lookup(Some("app::run"), Some("/repo/app.rs")))),
            is_internal_allocation_frame(Some(&lookup(Some("app::run"), Some("/repo/app.rs")))),
        ),
        ([true; 7], [true; 5], [true; 7], [true; 6], false, false)
    );
}

#[test]
fn allocation_liveness_pairs_remote_frees_before_allocations_by_owner_and_id() {
    let mut snapshot = crate::allocator_view::Snapshot::new();
    let event = |owner, thread, sequence, kind, size, stack| {
        Event::from_fields(EventFields {
            thread_log_id: owner,
            event_thread_id: thread,
            sequence,
            allocation_id: 7,
            kind,
            heap_id: 1,
            heap_kind: HeapKind::General,
            freed_after_heap_release: false,
            address: 0x1000,
            size,
            align: 8,
            call_stack: vec![stack],
        })
    };
    snapshot.callers = Some(Callers::from_fields(CallersFields {
        session_id: 1,
        total_events: 3,
        lost_events: 0,
        threads: Vec::new(),
        events: vec![
            event(1, 2, 1, EventKind::Deallocated, 65_536, 0x3000),
            event(1, 1, 100, EventKind::Allocated, 65_536, 0x1000),
            event(2, 2, 100, EventKind::Allocated, 32, 0x2000),
        ],
        thread_names: Vec::new(),
    }));
    let allocations = AllocationSnapshot::from_snapshot(&snapshot);
    assert_eq!(
        allocations
            .hotspots
            .iter()
            .map(|hotspot| (hotspot.allocated_bytes, hotspot.live_allocations, hotspot.live_bytes))
            .collect::<Vec<_>>(),
        [(65_536, 0, 0), (32, 1, 32)],
    );
}

#[test]
fn allocation_snapshot_ranks_hotspots_by_count_then_bytes() {
    let mut snapshot = crate::allocator_view::Snapshot::new();
    let event = |allocation_id, kind, size, call_stack| {
        Event::from_fields(EventFields {
            thread_log_id: 1,
            event_thread_id: 1,
            sequence: allocation_id,
            allocation_id,
            kind,
            heap_id: 1,
            heap_kind: HeapKind::General,
            freed_after_heap_release: false,
            address: allocation_id * 16,
            size,
            align: 8,
            call_stack,
        })
    };
    snapshot.callers = Some(Callers::from_fields(CallersFields {
        session_id: 7,
        total_events: 4,
        lost_events: 0,
        threads: Vec::new(),
        events: vec![
            event(1, EventKind::Allocated, 64, vec![0x3000, 0x1000]),
            event(2, EventKind::Allocated, 32, vec![0x3000, 0x1000]),
            event(1, EventKind::Deallocated, 64, Vec::new()),
            event(3, EventKind::Allocated, 4_096, vec![0x2000]),
        ],
        thread_names: Vec::new(),
    }));
    snapshot.addresses.push(AddressLookup::from_fields(AddressLookupFields {
        address: 0x1000,
        symbol: Some("app::small_allocations".into()),
        filename: Some(r"C:\src\app.rs".into()),
        line: Some(42),
        column: None,
    }));
    snapshot.addresses.push(AddressLookup::from_fields(AddressLookupFields {
        address: 0x2000,
        symbol: Some("app::large_allocation".into()),
        filename: Some(r"C:\src\large.rs".into()),
        line: Some(9),
        column: None,
    }));
    snapshot.addresses.push(AddressLookup::from_fields(AddressLookupFields {
        address: 0x3000,
        symbol: Some("rallocator::allocator::allocate".into()),
        filename: Some(r"C:\src\rallocator\src\allocator.rs".into()),
        line: Some(100),
        column: None,
    }));

    let mut actual = AllocationSnapshot::from_snapshot(&snapshot);
    assert_eq!(
        actual.records.iter().map(|record| record.operation).collect::<Vec<_>>(),
        ["alloc", "alloc", "free", "alloc"]
    );
    actual.records.clear();
    assert_eq!(
        actual,
        AllocationSnapshot {
            records: Vec::new(),
            thread_count: 0,
            total_events: 4,
            retained_events: 4,
            lost_events: 0,
            hotspots: vec![
                AllocationHotspot {
                    allocations: 2,
                    allocated_bytes: 96,
                    max_allocation_bytes: 64,
                    live_allocations: 1,
                    live_bytes: 32,
                    application_stack: vec!["app::small_allocations (app.rs:42)".into()],
                    complete_stack: vec![
                        "rallocator::allocator::allocate (allocator.rs:100)".into(),
                        "app::small_allocations (app.rs:42)".into(),
                    ],
                },
                AllocationHotspot {
                    allocations: 1,
                    allocated_bytes: 4_096,
                    max_allocation_bytes: 4_096,
                    live_allocations: 1,
                    live_bytes: 4_096,
                    application_stack: vec!["app::large_allocation (large.rs:9)".into()],
                    complete_stack: vec!["app::large_allocation (large.rs:9)".into()],
                },
            ],
        }
    );
}

#[test]
fn primitive_snapshot_aggregates_operations_and_application_stacks() {
    let event = |thread, sequence, object, kind, stack: Vec<u64>| RuntimeEvent {
        thread_id: ThreadId::new(thread),
        sequence: EventSequence::new(sequence),
        timestamp: EventTimestamp::from_ticks(sequence),
        kind,
        payload: EventPayload::Object(ObjectId::new(object)),
        call_stack: stack.into_iter().map(RuntimeAddress::new).collect(),
    };
    let events = vec![
        event(1, 1, 42, RuntimeEventKind::ArcDeref, vec![0x3000, 0x1000]),
        event(2, 1, 42, RuntimeEventKind::ArcDeref, vec![0x3000, 0x1000]),
        event(1, 2, 43, RuntimeEventKind::ArcClone, vec![0x2000]),
    ];
    let addresses = vec![
        AddressLookup::from_fields(AddressLookupFields {
            address: 0x1000,
            symbol: Some("app::read_shared".into()),
            filename: Some(r"C:\src\app.rs".into()),
            line: Some(10),
            column: None,
        }),
        AddressLookup::from_fields(AddressLookupFields {
            address: 0x2000,
            symbol: Some("app::clone_shared".into()),
            filename: Some(r"C:\src\app.rs".into()),
            line: Some(20),
            column: None,
        }),
        AddressLookup::from_fields(AddressLookupFields {
            address: 0x3000,
            symbol: Some("performables::arc::Arc::deref".into()),
            filename: Some(r"C:\src\performables\src\arc\mod.rs".into()),
            line: Some(708),
            column: None,
        }),
    ];

    let snapshot = PrimitiveSnapshot::from_events(3, 0, &events, &addresses);

    assert_eq!(
        snapshot.groups[0],
        PrimitiveGroup {
            kind: PrimitiveKind::Arc,
            events: 3,
            objects: 2,
            contentions: 0,
            operations: vec![
                PrimitiveOperation {
                    kind: Operation::ArcCreate,
                    events: 0,
                    objects: 0,
                    threads: 0,
                    hotspots: Vec::new(),
                },
                PrimitiveOperation {
                    kind: Operation::ArcClone,
                    events: 1,
                    objects: 1,
                    threads: 1,
                    hotspots: vec![PrimitiveHotspot {
                        count: 1,
                        application_stack: vec!["app::clone_shared (app.rs:20)".into()],
                        complete_stack: vec!["app::clone_shared (app.rs:20)".into()],
                    }],
                },
                PrimitiveOperation {
                    kind: Operation::ArcDeref,
                    events: 2,
                    objects: 1,
                    threads: 2,
                    hotspots: vec![PrimitiveHotspot {
                        count: 2,
                        application_stack: vec!["app::read_shared (app.rs:10)".into()],
                        complete_stack: vec![
                            "performables::arc::Arc::deref (mod.rs:708)".into(),
                            "app::read_shared (app.rs:10)".into(),
                        ],
                    }],
                },
                PrimitiveOperation {
                    kind: Operation::ArcDrop,
                    events: 0,
                    objects: 0,
                    threads: 0,
                    hotspots: Vec::new(),
                },
                PrimitiveOperation {
                    kind: Operation::ArcRelocate,
                    events: 0,
                    objects: 0,
                    threads: 0,
                    hotspots: Vec::new(),
                },
            ],
        }
    );
}

#[test]
fn primitive_snapshot_counts_contentions_by_type() {
    let event = |sequence, object, kind| RuntimeEvent {
        thread_id: ThreadId::new(1),
        sequence: EventSequence::new(sequence),
        timestamp: EventTimestamp::from_ticks(sequence),
        kind,
        payload: EventPayload::Object(ObjectId::new(object)),
        call_stack: Vec::new(),
    };
    let events = vec![
        event(1, 10, RuntimeEventKind::MutexContention),
        event(2, 10, RuntimeEventKind::MutexContention),
        event(3, 20, RuntimeEventKind::RwLockReadContention),
        event(4, 20, RuntimeEventKind::RwLockWriteContention),
        event(5, 20, RuntimeEventKind::RwLockReadAccess),
    ];

    let snapshot = PrimitiveSnapshot::from_events(5, 0, &events, &[]);

    assert_eq!(
        snapshot
            .groups
            .iter()
            .map(|group| (group.kind, group.contentions))
            .collect::<Vec<_>>(),
        vec![(PrimitiveKind::RwLock, 2), (PrimitiveKind::Mutex, 2)]
    );
}

#[test]
fn primitive_snapshot_omits_empty_types_and_operations() {
    let event = RuntimeEvent {
        thread_id: ThreadId::new(1),
        sequence: EventSequence::new(1),
        timestamp: EventTimestamp::from_ticks(1),
        kind: RuntimeEventKind::MutexContention,
        payload: EventPayload::Object(ObjectId::new(10)),
        call_stack: Vec::new(),
    };

    let snapshot = PrimitiveSnapshot::from_events(1, 0, &[event], &[]);

    assert_eq!(snapshot.groups.len(), 1);
    assert_eq!(snapshot.groups[0].kind, PrimitiveKind::Mutex);
    assert_eq!(
        snapshot.groups[0]
            .sorted_operations(PrimitiveSort::Events, true)
            .iter()
            .map(|operation| operation.kind)
            .collect::<Vec<_>>(),
        [Operation::MutexContention]
    );
}

#[test]
fn channel_receive_waits_remain_visible_without_counting_as_contention() {
    let events = [RuntimeEventKind::ChannelReceiveContention, RuntimeEventKind::ChannelSendContention]
        .into_iter()
        .map(|kind| RuntimeEvent {
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(1),
            timestamp: EventTimestamp::from_ticks(1),
            kind,
            payload: EventPayload::Object(ObjectId::new(7)),
            call_stack: Vec::new(),
        })
        .collect::<Vec<_>>();
    let snapshot = PrimitiveSnapshot::from_events(2, 0, &events, &[]);
    let channel = snapshot.groups.iter().find(|group| group.kind == PrimitiveKind::Channel).unwrap();
    let receive = channel
        .operations
        .iter()
        .find(|operation| operation.kind == Operation::ChannelReceiveContention)
        .unwrap();
    assert_eq!(
        (channel.events, channel.contentions, receive.events, receive.kind.is_contention()),
        (2, 1, 1, false)
    );
    assert!(!Operation::ChannelReceiveContention.is_contention());
    assert!(Operation::ChannelSendContention.is_contention());
}

#[test]
fn thread_snapshot_links_same_thread_allocations_and_channels() {
    use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind as RecordedHeapKind};

    let events = [
        (10, RuntimeEventKind::Allocation),
        (10, RuntimeEventKind::Deallocation),
        (20, RuntimeEventKind::ChannelSend),
        (20, RuntimeEventKind::ChannelReceive),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (object, kind))| RuntimeEvent {
        thread_id: ThreadId::new(1),
        sequence: EventSequence::new(u64::try_from(index).unwrap()),
        timestamp: EventTimestamp::from_ticks(1),
        kind,
        payload: if matches!(kind, RuntimeEventKind::Allocation | RuntimeEventKind::Deallocation) {
            EventPayload::Allocation(Allocation {
                allocation_id: AllocationId::new(object),
                event_thread_id: EventThreadId::new(0),
                heap_id: HeapId::new(0),
                heap_kind: RecordedHeapKind::General,
                freed_after_heap_release: false,
                address: RuntimeAddress::new(0x1000),
                size: 64,
                alignment: 8,
            })
        } else {
            EventPayload::Object(ObjectId::new(object))
        },
        call_stack: vec![RuntimeAddress::new(0x1000)],
    })
    .collect();
    let decoded = Events {
        events,
        ..Events::default()
    };
    let snapshot = ThreadSnapshot::from_events(&decoded, &[]);
    let prepared = super::super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot {
        events: decoded,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(*prepared.threads(), snapshot);
    let interactions = snapshot.threads[0]
        .operations
        .iter()
        .filter(|operation| operation.events > 0)
        .map(|operation| {
            let participant = &operation.participants[0];
            let object = &participant.objects[0];
            (
                operation.kind,
                participant.thread_id,
                object.object_id,
                object.selected_events,
                object.related_events,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        interactions,
        [
            (Operation::Allocation, 1, 10, 1, 1),
            (Operation::Deallocation, 1, 10, 1, 1),
            (Operation::ChannelSend, 1, 20, 1, 2),
            (Operation::ChannelReceive, 1, 20, 1, 2),
        ]
    );
}

#[test]
fn lock_poison_events_correlate_with_their_lock_object_group() {
    let event = |sequence, object, kind| RuntimeEvent {
        thread_id: ThreadId::new(1),
        sequence: EventSequence::new(sequence),
        timestamp: EventTimestamp::from_ticks(sequence),
        kind,
        payload: EventPayload::Object(ObjectId::new(object)),
        call_stack: Vec::new(),
    };
    let events = vec![
        event(1, 10, RuntimeEventKind::MutexAccess),
        event(2, 10, RuntimeEventKind::LockPoisoned),
        event(3, 20, RuntimeEventKind::RwLockWriteAccess),
        event(4, 20, RuntimeEventKind::LockPoisonObserved),
    ];

    let snapshot = PrimitiveSnapshot::from_events(4, 0, &events, &[]);
    let mutex = snapshot.groups.iter().find(|group| group.kind == PrimitiveKind::Mutex).unwrap();
    let rw_lock = snapshot.groups.iter().find(|group| group.kind == PrimitiveKind::RwLock).unwrap();
    let mutex_poisoned = mutex
        .operations
        .iter()
        .find(|operation| operation.kind == Operation::LockPoisoned)
        .unwrap();
    let mutex_observed = mutex
        .operations
        .iter()
        .find(|operation| operation.kind == Operation::LockPoisonObserved)
        .unwrap();
    let rw_poisoned = rw_lock
        .operations
        .iter()
        .find(|operation| operation.kind == Operation::LockPoisoned)
        .unwrap();
    let rw_observed = rw_lock
        .operations
        .iter()
        .find(|operation| operation.kind == Operation::LockPoisonObserved)
        .unwrap();

    assert_eq!(
        (
            mutex.objects,
            mutex_poisoned.events,
            mutex_observed.events,
            rw_lock.objects,
            rw_poisoned.events,
            rw_observed.events,
        ),
        (1, 1, 0, 1, 0, 1)
    );
}

fn io_and_cache_events() -> Events {
    let event = |sequence, timestamp, kind, payload| RuntimeEvent {
        thread_id: ThreadId::new(7),
        sequence: EventSequence::new(sequence),
        timestamp: EventTimestamp::from_ticks(timestamp),
        kind,
        payload,
        call_stack: Vec::new(),
    };
    let io = |operation, resource, requested, completed, outcome| {
        EventPayload::Io(IoEvent {
            operation_id: IoOperationId::from_raw(operation).unwrap(),
            resource_id: IoResourceId::from_raw(resource).unwrap(),
            buffer_id: None,
            requested_bytes: requested,
            completed_bytes: completed,
            buffer_len: requested,
            buffer_span_count: 1,
            resource_kind: if resource == 1 {
                IoResourceKind::File
            } else {
                IoResourceKind::TcpStream
            },
            outcome,
        })
    };
    let cache = |tier, fallback| {
        EventPayload::Numeric(NumericEvent {
            object_id: ObjectId::new(tier),
            value: u64::from(fallback),
        })
    };
    Events {
        clock: EventClock::ProcessMonotonic,
        total_events: 10,
        lost_events: 1,
        recording: Policies::default(),
        threads: Vec::new(),
        events: vec![
            event(1, 10, RuntimeEventKind::IoReadStarted, io(1, 1, 100, 0, IoOutcome::Pending)),
            event(2, 30, RuntimeEventKind::IoReadFinished, io(1, 1, 100, 80, IoOutcome::Success)),
            event(3, 20, RuntimeEventKind::IoWriteStarted, io(2, 2, 50, 0, IoOutcome::Pending)),
            event(4, 40, RuntimeEventKind::IoWriteFinished, io(2, 2, 50, 0, IoOutcome::Error)),
            event(5, 50, RuntimeEventKind::CacheHit, cache(10, false)),
            event(6, 60, RuntimeEventKind::CacheMiss, cache(10, false)),
            event(7, 70, RuntimeEventKind::CacheGetError, cache(10, false)),
            event(8, 80, RuntimeEventKind::CacheRefreshHit, cache(20, true)),
            event(9, 90, RuntimeEventKind::MutexAccess, io(3, 1, 1, 0, IoOutcome::Pending)),
            event(
                10,
                100,
                RuntimeEventKind::CacheHit,
                EventPayload::Runtime(RuntimeEventPayload {
                    runtime_id: RuntimeId::from_raw(1).unwrap(),
                    worker_id: None,
                    type_id: None,
                    subject_id: 0,
                    related_id: 0,
                    value_0: 0,
                    value_1: 0,
                }),
            ),
        ],
    }
}

#[test]
fn io_and_cache_snapshots_aggregate_resources_operations_and_outcomes() {
    let events = io_and_cache_events();
    let io = IoMonitorSnapshot::from_events(&events);
    let cache = CacheMonitorSnapshot::from_events(&events);

    assert_eq!(
        (
            io.total_events,
            io.retained_events,
            io.lost_events,
            io.resources
                .iter()
                .map(|resource| (
                    resource.resource_id,
                    resource.reads,
                    resource.writes,
                    resource.completed_bytes,
                    resource.errors,
                    resource.operations[0].duration_nanos,
                ))
                .collect::<Vec<_>>(),
            cache.total_events,
            cache.retained_events,
            cache.lost_events,
            cache
                .tiers
                .iter()
                .map(|tier| (tier.tier_id, tier.fallback, tier.events, tier.hits, tier.misses, tier.errors))
                .collect::<Vec<_>>(),
        ),
        (
            10,
            5,
            1,
            vec![(1, 1, 0, 80, 0, Some(20)), (2, 0, 1, 0, 1, Some(20))],
            10,
            4,
            1,
            vec![(10, false, 3, 1, 1, 1), (20, true, 1, 1, 0, 0)],
        )
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the lifetime-source fixture keeps worker, task, and retained-event metrics together"
)]
fn thread_snapshot_links_cross_thread_object_activity() {
    let event = |thread, sequence, object, kind, address| RuntimeEvent {
        thread_id: ThreadId::new(thread),
        sequence: EventSequence::new(sequence),
        timestamp: EventTimestamp::from_ticks(sequence),
        kind,
        payload: EventPayload::Object(ObjectId::new(object)),
        call_stack: vec![RuntimeAddress::new(address)],
    };
    let decoded = seismograph::snapshot::DecodedSnapshot {
        symbols: Vec::new(),
        capture_duration_nanos: 0,
        events: Events {
            clock: EventClock::ProcessMonotonic,
            total_events: 8,
            lost_events: 0,
            recording: Policies::default(),
            threads: vec![
                ThreadLog {
                    thread_id: ThreadId::new(1),
                    total_events: 2,
                    lost_events: 0,
                    name: "producer".into(),
                },
                ThreadLog {
                    thread_id: ThreadId::new(2),
                    total_events: 2,
                    lost_events: 0,
                    name: "consumer".into(),
                },
                ThreadLog {
                    thread_id: ThreadId::new(3),
                    total_events: 2,
                    lost_events: 0,
                    name: "waiter".into(),
                },
            ],
            events: vec![
                event(1, 1, 100, RuntimeEventKind::Allocation, 0x1000),
                event(2, 1, 100, RuntimeEventKind::Deallocation, 0x2000),
                event(3, 1, 200, RuntimeEventKind::MutexContention, 0x3000),
                event(2, 2, 200, RuntimeEventKind::MutexAccess, 0x4000),
                event(1, 2, 300, RuntimeEventKind::ArcClone, 0x5000),
                event(3, 2, 300, RuntimeEventKind::ArcDeref, 0x6000),
                event(1, 3, 101, RuntimeEventKind::Allocation, 0x1000),
                event(2, 3, 101, RuntimeEventKind::Deallocation, 0x2000),
            ],
        },
        sources: Vec::new(),
    };
    let addresses = vec![
        AddressLookup::from_fields(AddressLookupFields {
            address: 0x1000,
            symbol: Some("app::allocate".into()),
            filename: Some("producer.rs".into()),
            line: Some(10),
            column: None,
        }),
        AddressLookup::from_fields(AddressLookupFields {
            address: 0x2000,
            symbol: Some("app::free".into()),
            filename: Some("consumer.rs".into()),
            line: Some(20),
            column: None,
        }),
    ];

    let snapshot = ThreadSnapshot::from_events(&decoded.events, &addresses);
    let operation = |thread: usize, kind| {
        snapshot.threads[thread]
            .operations
            .iter()
            .find(|operation| operation.kind == kind)
            .unwrap()
            .participants
            .iter()
            .find(|participant| participant.thread_id != snapshot.threads[thread].thread_id)
            .unwrap()
    };
    let allocation = operation(0, Operation::Allocation);
    let contention = operation(2, Operation::MutexContention);
    let arc = operation(0, Operation::ArcClone);
    let allocated_object = allocation.objects.iter().find(|object| object.object_id == 100).unwrap();

    assert_eq!(
        (
            snapshot.threads.iter().map(|thread| thread.thread_id).collect::<Vec<_>>(),
            (
                allocation.thread_id,
                allocated_object.object_id,
                allocated_object.selected_events,
                allocated_object.related_events,
            ),
            allocated_object
                .selected_stack()
                .unwrap()
                .stack(AllocationStackFilter::Application)
                .to_vec(),
            allocated_object
                .related_stack()
                .unwrap()
                .stack(AllocationStackFilter::Application)
                .to_vec(),
            allocated_object.selected_stack().unwrap().count,
            (contention.thread_id, contention.objects[0].object_id),
            (arc.thread_id, arc.objects[0].object_id),
        ),
        (
            vec![1, 2, 3],
            (2, 100, 1, 1),
            vec!["app::allocate (producer.rs:10)".to_owned()],
            vec!["app::free (consumer.rs:20)".to_owned()],
            1,
            (2, 200),
            (3, 300),
        )
    );
}
