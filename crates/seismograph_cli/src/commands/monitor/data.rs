// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(test)]
use std::collections::BTreeMap;
use std::collections::{HashMap, HashSet};
#[cfg(test)]
use std::sync::LazyLock;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Instant, SystemTime};

#[cfg(test)]
use seismograph::recorder::event::{Event, EventKind};
#[cfg(test)]
pub(super) use seismograph_model::operations::Family as PrimitiveKind;
#[cfg(test)]
pub(super) use seismograph_model::operations::Operation;

pub(super) use super::runtime::RuntimeTaskSummary;

#[cfg(test)]
#[path = "data_test_support.rs"]
mod test_support;

pub(super) struct CapturedSnapshot {
    pub(super) model: seismograph_model::Model,
    #[cfg(test)]
    pub(super) test: TestState,
    pub(super) heap_error: Option<String>,
    pub(super) hotspots: OnceLock<Result<seismograph_model::hotspot::Report, String>>,
    pub(super) metadata: CaptureMetadata,
    pub(super) captured_at: Option<SystemTime>,
    pub(super) captured_instant: Option<Instant>,
    pub(super) filter_index: Option<Arc<super::filter_index::FilterIndex>>,
    pub(super) ui: UiQueries,
}

#[cfg(test)]
pub(super) struct TestState {
    pub(super) native: Option<Arc<seismograph_rallocator::native::Snapshot>>,
    pub(super) mimalloc: Option<Arc<seismograph_rallocator::snapshot::Snapshot>>,
    pub(super) allocations: OnceLock<Option<AllocationSnapshot>>,
    pub(super) primitives: OnceLock<PrimitiveSnapshot>,
    pub(super) io: OnceLock<IoMonitorSnapshot>,
    pub(super) cache: OnceLock<CacheMonitorSnapshot>,
    pub(super) threads: OnceLock<ThreadSnapshot>,
    pub(super) selection: Option<super::filter_index::Selection>,
}

#[derive(Default)]
pub(super) struct UiQueries {
    pub(super) allocations: Mutex<super::allocation_ui::Queries>,
    pub(super) cache: Mutex<super::cache_ui::Queries>,
    pub(super) io: Mutex<super::io_ui::Queries>,
    pub(super) primitives: Mutex<super::primitive_ui::Queries>,
    pub(super) threads: Mutex<super::thread_ui::Queries>,
    pub(super) runtime: Mutex<super::runtime_model_ui::Queries>,
    pub(super) task_history: Mutex<super::task_events_model_ui::Queries>,
}

#[derive(Default)]
pub(super) struct CaptureMetadata {
    pub(super) allocation_counters: Option<AllocationCounters>,
}

pub(super) struct AllocationCounters {
    pub(super) thread_count: u64,
    pub(super) total_events: u64,
    pub(super) retained_events: u64,
    pub(super) lost_events: u64,
}

impl CapturedSnapshot {
    pub(super) const fn model(&self) -> &seismograph_model::Model {
        &self.model
    }

    pub(super) fn native_heaps(&self) -> Option<&seismograph_model::heaps::NativeHeapModel> {
        self.model.heaps().native()
    }

    pub(super) fn mimalloc_heaps(&self) -> Option<&seismograph_model::heaps::MimallocModel> {
        self.model.heaps().mimalloc()
    }

    pub(super) fn source_total_events(&self) -> u64 {
        // #[gamma::skip(literal.int_increment, tag = "unreachable", reason = "Model construction always stores reported as Some(total_events) for both full and filtered captures.")]
        self.model.capture().events().summary().reported.unwrap_or(0)
    }

    pub(super) fn source_lost_events(&self) -> u64 {
        // #[gamma::skip(literal.int_increment, tag = "unreachable", reason = "Model construction always stores lost as Some(lost_events) for both full and filtered captures.")]
        self.model.capture().events().summary().lost.unwrap_or(0)
    }

    pub(super) fn visible_thread_count(&self) -> usize {
        let hidden = self
            .model
            .capture()
            .thread_logs()
            .iter()
            .filter(|thread| thread.name.starts_with("seismograph-monitor"))
            .map(|thread| thread.thread_id)
            .collect::<HashSet<_>>();
        self.model
            .threads()
            .threads()
            .iter()
            .filter(|thread| !hidden.contains(&thread.id()))
            .count()
    }

    pub(super) fn hotspots(&self) -> Result<&seismograph_model::hotspot::Report, &str> {
        self.hotspots
            .get_or_init(|| Ok(seismograph_model::hotspot::Analyzer::default().analyze(self.model())))
            .as_ref()
            .map_err(String::as_str)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct IoMonitorSnapshot {
    pub(super) total_events: u64,
    pub(super) retained_events: u64,
    pub(super) lost_events: u64,
    pub(super) resources: Vec<IoResourceSummary>,
}

#[cfg(test)]
impl IoMonitorSnapshot {
    #[expect(
        clippy::too_many_lines,
        reason = "I/O start and finish events are paired in one ordered pass so partial retained operations remain explicit"
    )]
    pub(super) fn from_events(events: &seismograph::recorder::event::Events) -> Self {
        use seismograph::recorder::io::IoOutcome;

        #[derive(Default)]
        struct ResourceBuilder {
            kind: Option<seismograph::recorder::io::IoResourceKind>,
            events: u64,
            reads: u64,
            writes: u64,
            completed: u64,
            errors: u64,
            canceled: u64,
            requested_bytes: u64,
            completed_bytes: u64,
        }

        #[derive(Default)]
        struct OperationBuilder {
            resource_id: u64,
            resource_kind: Option<seismograph::recorder::io::IoResourceKind>,
            kind: Option<IoOperationKind>,
            thread_id: u64,
            buffer_id: Option<u64>,
            requested_bytes: u64,
            completed_bytes: u64,
            buffer_len: u64,
            buffer_span_count: u32,
            outcome: Option<IoOutcome>,
            started_at: Option<u64>,
            finished_at: Option<u64>,
        }

        let mut resources = BTreeMap::<u64, ResourceBuilder>::new();
        let mut operations = BTreeMap::<u64, OperationBuilder>::new();
        let mut retained_events = 0_u64;
        for event in &events.events {
            let Some(io) = event.io() else {
                continue;
            };
            retained_events = retained_events.saturating_add(1);
            let resource_id = io.resource_id.get();
            let resource = resources.entry(resource_id).or_default();
            resource.kind = Some(io.resource_kind);
            resource.events = resource.events.saturating_add(1);

            let operation = operations.entry(io.operation_id.get()).or_default();
            operation.resource_id = resource_id;
            operation.resource_kind = Some(io.resource_kind);
            operation.thread_id = event.thread_id.get();
            operation.buffer_id = io.buffer_id.map(seismograph::recorder::io::BufferId::get);
            operation.requested_bytes = io.requested_bytes;
            operation.completed_bytes = io.completed_bytes;
            operation.buffer_len = io.buffer_len;
            operation.buffer_span_count = io.buffer_span_count;
            operation.outcome = Some(io.outcome);

            match event.kind {
                EventKind::IoReadStarted => {
                    resource.reads = resource.reads.saturating_add(1);
                    resource.requested_bytes = resource.requested_bytes.saturating_add(io.requested_bytes);
                    operation.kind = Some(IoOperationKind::Read);
                    operation.started_at = Some(event.timestamp.ticks());
                }
                EventKind::IoWriteStarted => {
                    resource.writes = resource.writes.saturating_add(1);
                    resource.requested_bytes = resource.requested_bytes.saturating_add(io.requested_bytes);
                    operation.kind = Some(IoOperationKind::Write);
                    operation.started_at = Some(event.timestamp.ticks());
                }
                EventKind::IoReadFinished | EventKind::IoWriteFinished => {
                    operation.kind = Some(if event.kind == EventKind::IoReadFinished {
                        IoOperationKind::Read
                    } else {
                        IoOperationKind::Write
                    });
                    operation.finished_at = Some(event.timestamp.ticks());
                    resource.completed = resource.completed.saturating_add(1);
                    resource.completed_bytes = resource.completed_bytes.saturating_add(io.completed_bytes);
                    resource.errors = resource.errors.saturating_add(u64::from(io.outcome == IoOutcome::Error));
                    resource.canceled = resource.canceled.saturating_add(u64::from(io.outcome == IoOutcome::Canceled));
                }
                _ => {}
            }
        }

        let mut operations_by_resource = BTreeMap::<u64, Vec<IoOperationSummary>>::new();
        for (operation_id, operation) in operations {
            let Some(kind) = operation.kind else {
                continue;
            };
            let resource_kind = operation
                .resource_kind
                .expect("resource kind is stored whenever an I/O operation builder is created");
            let outcome = operation
                .outcome
                .expect("outcome is stored whenever an I/O operation builder is created");
            operations_by_resource
                .entry(operation.resource_id)
                .or_default()
                .push(IoOperationSummary {
                    operation_id,
                    kind,
                    thread_id: operation.thread_id,
                    buffer_id: operation.buffer_id,
                    requested_bytes: operation.requested_bytes,
                    completed_bytes: operation.completed_bytes,
                    buffer_len: operation.buffer_len,
                    buffer_span_count: operation.buffer_span_count,
                    resource_kind,
                    outcome,
                    duration_nanos: operation
                        .started_at
                        .zip(operation.finished_at)
                        .map(|(started, finished)| finished.saturating_sub(started)),
                    timestamp: operation.finished_at.or(operation.started_at).unwrap_or_default(),
                });
        }
        for operations in operations_by_resource.values_mut() {
            operations.sort_unstable_by_key(|operation| std::cmp::Reverse((operation.timestamp, operation.operation_id)));
        }

        let mut resources = resources
            .into_iter()
            .filter_map(|(resource_id, resource)| {
                Some(IoResourceSummary {
                    resource_id,
                    kind: resource.kind?,
                    events: resource.events,
                    reads: resource.reads,
                    writes: resource.writes,
                    completed: resource.completed,
                    errors: resource.errors,
                    canceled: resource.canceled,
                    requested_bytes: resource.requested_bytes,
                    completed_bytes: resource.completed_bytes,
                    operations: operations_by_resource.remove(&resource_id).unwrap_or_default(),
                })
            })
            .collect::<Vec<_>>();
        resources.sort_unstable_by_key(|resource| std::cmp::Reverse((resource.completed_bytes, resource.events, resource.resource_id)));

        Self {
            total_events: events.total_events,
            retained_events,
            lost_events: events.lost_events,
            resources,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct IoResourceSummary {
    pub(super) resource_id: u64,
    pub(super) kind: seismograph::recorder::io::IoResourceKind,
    pub(super) events: u64,
    pub(super) reads: u64,
    pub(super) writes: u64,
    pub(super) completed: u64,
    pub(super) errors: u64,
    pub(super) canceled: u64,
    pub(super) requested_bytes: u64,
    pub(super) completed_bytes: u64,
    pub(super) operations: Vec<IoOperationSummary>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct IoOperationSummary {
    pub(super) operation_id: u64,
    pub(super) kind: IoOperationKind,
    pub(super) thread_id: u64,
    pub(super) buffer_id: Option<u64>,
    pub(super) requested_bytes: u64,
    pub(super) completed_bytes: u64,
    pub(super) buffer_len: u64,
    pub(super) buffer_span_count: u32,
    pub(super) resource_kind: seismograph::recorder::io::IoResourceKind,
    pub(super) outcome: seismograph::recorder::io::IoOutcome,
    pub(super) duration_nanos: Option<u64>,
    pub(super) timestamp: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) enum IoOperationKind {
    Read,
    Write,
}

#[cfg(test)]
impl IoOperationKind {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Read => "Read",
            Self::Write => "Write",
        }
    }
}

#[cfg(test)]
pub(super) const CACHE_EVENT_KINDS: [seismograph::recorder::event::EventKind; 22] = {
    [
        EventKind::CacheHit,
        EventKind::CacheMiss,
        EventKind::CacheExpired,
        EventKind::CacheGetError,
        EventKind::CacheInserted,
        EventKind::CacheInsertRejected,
        EventKind::CacheInsertError,
        EventKind::CacheInvalidated,
        EventKind::CacheInvalidateError,
        EventKind::CacheCleared,
        EventKind::CacheClearError,
        EventKind::CacheRefreshHit,
        EventKind::CacheRefreshMiss,
        EventKind::CacheRefreshError,
        EventKind::CacheEvicted,
        EventKind::CacheComputeSucceeded,
        EventKind::CacheComputeFailed,
        EventKind::CacheComputeReturnedNone,
        EventKind::CachePromotionAccepted,
        EventKind::CachePromotionRejected,
        EventKind::CachePromotionFailed,
        EventKind::CacheRefreshSuppressed,
    ]
};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct CacheMonitorSnapshot {
    pub(super) total_events: u64,
    pub(super) retained_events: u64,
    pub(super) lost_events: u64,
    pub(super) tiers: Vec<CacheTierSummary>,
}

#[cfg(test)]
impl CacheMonitorSnapshot {
    pub(super) fn from_events(events: &seismograph::recorder::event::Events) -> Self {
        #[derive(Default)]
        struct TierBuilder {
            counts: [u64; CACHE_EVENT_KINDS.len()],
        }

        let mut tiers = BTreeMap::<(u64, bool), TierBuilder>::new();
        let mut retained_events = 0_u64;
        for event in &events.events {
            let Some(index) = CACHE_EVENT_KINDS.iter().position(|kind| *kind == event.kind) else {
                continue;
            };
            let Some(tier_id) = event.object_id().map(seismograph::recorder::event::ObjectId::get) else {
                continue;
            };
            let fallback = event.measurement().is_some_and(|value| value != 0);
            let tier = tiers.entry((tier_id, fallback)).or_default();
            tier.counts[index] = tier.counts[index].saturating_add(1);
            retained_events = retained_events.saturating_add(1);
        }

        let mut tiers = tiers
            .into_iter()
            .map(|((tier_id, fallback), tier)| {
                let count = |kind| {
                    CACHE_EVENT_KINDS
                        .iter()
                        .position(|candidate| *candidate == kind)
                        .map_or(0, |index| tier.counts[index])
                };
                let operations = CACHE_EVENT_KINDS
                    .into_iter()
                    .zip(tier.counts)
                    .filter_map(|(kind, events)| (events != 0).then_some(CacheOperationSummary { kind, events }))
                    .collect::<Vec<_>>();
                CacheTierSummary {
                    tier_id,
                    fallback,
                    events: operations.iter().map(|operation| operation.events).sum(),
                    hits: count(EventKind::CacheHit).saturating_add(count(EventKind::CacheRefreshHit)),
                    misses: count(EventKind::CacheMiss)
                        .saturating_add(count(EventKind::CacheExpired))
                        .saturating_add(count(EventKind::CacheRefreshMiss))
                        .saturating_add(count(EventKind::CacheComputeReturnedNone)),
                    errors: count(EventKind::CacheGetError)
                        .saturating_add(count(EventKind::CacheInsertError))
                        .saturating_add(count(EventKind::CacheInvalidateError))
                        .saturating_add(count(EventKind::CacheClearError))
                        .saturating_add(count(EventKind::CacheRefreshError))
                        .saturating_add(count(EventKind::CacheComputeFailed))
                        .saturating_add(count(EventKind::CachePromotionFailed)),
                    operations,
                }
            })
            .collect::<Vec<_>>();
        tiers.sort_unstable_by_key(|tier| std::cmp::Reverse((tier.events, tier.tier_id, tier.fallback)));

        Self {
            total_events: events.total_events,
            retained_events,
            lost_events: events.lost_events,
            tiers,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct CacheTierSummary {
    pub(super) tier_id: u64,
    pub(super) fallback: bool,
    pub(super) events: u64,
    pub(super) hits: u64,
    pub(super) misses: u64,
    pub(super) errors: u64,
    pub(super) operations: Vec<CacheOperationSummary>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct CacheOperationSummary {
    pub(super) kind: seismograph::recorder::event::EventKind,
    pub(super) events: u64,
}

#[cfg(test)]
pub(super) const fn cache_event_label(kind: seismograph::recorder::event::EventKind) -> &'static str {
    match kind {
        EventKind::CacheHit => "Hit",
        EventKind::CacheMiss => "Miss",
        EventKind::CacheExpired => "Expired",
        EventKind::CacheGetError => "Get error",
        EventKind::CacheInserted => "Inserted",
        EventKind::CacheInsertRejected => "Insert rejected",
        EventKind::CacheInsertError => "Insert error",
        EventKind::CacheInvalidated => "Invalidated",
        EventKind::CacheInvalidateError => "Invalidate error",
        EventKind::CacheCleared => "Cleared",
        EventKind::CacheClearError => "Clear error",
        EventKind::CacheRefreshHit => "Refresh hit",
        EventKind::CacheRefreshMiss => "Refresh miss",
        EventKind::CacheRefreshError => "Refresh error",
        EventKind::CacheEvicted => "Evicted",
        EventKind::CacheComputeSucceeded => "Compute succeeded",
        EventKind::CacheComputeFailed => "Compute failed",
        EventKind::CacheComputeReturnedNone => "Compute returned none",
        EventKind::CachePromotionAccepted => "Promotion accepted",
        EventKind::CachePromotionRejected => "Promotion rejected",
        EventKind::CachePromotionFailed => "Promotion failed",
        EventKind::CacheRefreshSuppressed => "Refresh suppressed",
        _ => "Unknown",
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct AllocationSnapshot {
    #[cfg(test)]
    pub(super) records: Vec<AllocationRecord>,
    pub(super) thread_count: u64,
    pub(super) total_events: u64,
    pub(super) retained_events: u64,
    pub(super) lost_events: u64,
    pub(super) hotspots: Vec<AllocationHotspot>,
}

#[cfg(test)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct AllocationRecord {
    operation: &'static str,
    correlation: &'static str,
    actor_id: u64,
    actor_name: Arc<str>,
    sequence: u64,
    lifetime_id: u64,
    origin_log: u64,
    address: u64,
    size: u64,
    alignment: u64,
    heap_key: u64,
    resize: Option<seismograph_rallocator::callers::Resize>,
    application_stack: Arc<[String]>,
    complete_stack: Arc<[String]>,
}

#[cfg(test)]
impl AllocationRecord {
    pub(super) fn label(&self) -> String {
        let storage = self.resize.map_or_else(
            || format!("{} B @ 0x{:x}", self.size, self.address),
            |resize| {
                format!(
                    "{} -> {} B @ 0x{:x} -> 0x{:x}",
                    resize.old_size, self.size, resize.old_address, self.address
                )
            },
        );
        format!(
            "{} · {} #{} · {} · selection #{} · {}",
            self.operation, self.actor_name, self.actor_id, storage, self.lifetime_id, self.correlation
        )
    }

    pub(super) fn details(&self) -> Vec<String> {
        let mut lines = vec![
            format!(
                "Operation: {} · actor recorder thread {} ({}) · sequence {}",
                self.operation, self.actor_id, self.actor_name, self.sequence
            ),
            format!(
                "Selection lifetime #{} · origin recorder log {} · {}",
                self.lifetime_id, self.origin_log, self.correlation
            ),
            format!(
                "Address 0x{:x} · requested {} B · alignment {} B · recorded heap key {}",
                self.address, self.size, self.alignment, self.heap_key
            ),
            "Addresses and source correlation keys may repeat. Pairing uses timestamp, recorder thread, then sequence order, not global lifetime identity."
                .into(),
        ];
        if let Some(resize) = self.resize {
            lines.push(format!(
                "Resize: 0x{:x} / {} B -> 0x{:x} / {} B · {}",
                resize.old_address,
                resize.old_size,
                self.address,
                self.size,
                if resize.old_address == self.address { "in place" } else { "moved" },
            ));
        }
        lines
    }

    pub(super) fn stack(&self, filter: AllocationStackFilter) -> &[String] {
        match filter {
            AllocationStackFilter::Application => &self.application_stack,
            AllocationStackFilter::All => &self.complete_stack,
        }
    }
}

#[cfg(test)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct AllocationHotspot {
    pub(super) allocations: u64,
    pub(super) allocated_bytes: u64,
    pub(super) max_allocation_bytes: u64,
    pub(super) live_allocations: u64,
    pub(super) live_bytes: u64,
    application_stack: Vec<String>,
    complete_stack: Vec<String>,
}

#[cfg(test)]
impl AllocationHotspot {
    pub(super) fn stack(&self, filter: AllocationStackFilter) -> &[String] {
        match filter {
            AllocationStackFilter::Application => &self.application_stack,
            AllocationStackFilter::All => &self.complete_stack,
        }
    }

    pub(super) fn location(&self, filter: AllocationStackFilter) -> &str {
        self.stack(filter).first().map_or("Backtraces disabled", String::as_str)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AllocationStackFilter {
    Application,
    All,
}

impl AllocationStackFilter {
    pub(super) const fn toggle(self) -> Self {
        match self {
            Self::Application => Self::All,
            Self::All => Self::Application,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct PrimitiveSnapshot {
    pub(super) total_events: u64,
    pub(super) lost_events: u64,
    pub(super) groups: Vec<PrimitiveGroup>,
}

#[cfg(test)]
impl PrimitiveSnapshot {
    pub(super) fn from_events(
        total_events: u64,
        lost_events: u64,
        events: &[seismograph::recorder::event::Event],
        addresses: &[seismograph_rallocator::callers::AddressLookup],
    ) -> Self {
        let lookups = addresses.iter().map(|lookup| (lookup.address, lookup)).collect::<HashMap<_, _>>();
        let mut events_by_kind = HashMap::<EventKind, Vec<&Event>>::new();
        for kind in PrimitiveKind::PRIMITIVES {
            for operation in kind.operations() {
                events_by_kind.entry(operation.event_kind()).or_default();
            }
        }
        for event in events {
            if let Some(selected) = events_by_kind.get_mut(&event.kind) {
                selected.push(event);
            }
        }
        let mut groups = PrimitiveKind::PRIMITIVES
            .into_iter()
            .map(|kind| PrimitiveGroup::from_events(kind, &events_by_kind, &lookups))
            .filter(|group| group.events != 0)
            .collect::<Vec<_>>();
        groups.sort_unstable_by_key(|group| {
            (
                std::cmp::Reverse(group.contentions),
                std::cmp::Reverse(group.events),
                super::formatting::family_label(group.kind),
            )
        });
        Self {
            total_events,
            lost_events,
            groups,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct PrimitiveGroup {
    pub(super) kind: PrimitiveKind,
    pub(super) events: u64,
    pub(super) objects: u64,
    pub(super) contentions: u64,
    pub(super) operations: Vec<PrimitiveOperation>,
}

#[cfg(test)]
impl PrimitiveGroup {
    fn from_events(
        kind: PrimitiveKind,
        events_by_kind: &HashMap<EventKind, Vec<&Event>>,
        lookups: &HashMap<u64, &seismograph_rallocator::callers::AddressLookup>,
    ) -> Self {
        let object_ids = kind
            .operations()
            .iter()
            .filter(|operation| !operation.is_lock_poison())
            .flat_map(|operation| &events_by_kind[&operation.event_kind()])
            .filter_map(|event| event.object_id().map(seismograph::recorder::event::ObjectId::get))
            .collect::<HashSet<_>>();
        let operations = kind
            .operations()
            .iter()
            .copied()
            .map(|operation| PrimitiveOperation::from_events(operation, &events_by_kind[&operation.event_kind()], lookups, &object_ids))
            .collect::<Vec<_>>();
        Self {
            kind,
            events: operations.iter().map(|operation| operation.events).sum(),
            objects: u64::try_from(object_ids.len()).unwrap_or(u64::MAX),
            contentions: operations
                .iter()
                .filter(|operation| operation.kind.is_contention())
                .map(|operation| operation.events)
                .sum(),
            operations,
        }
    }

    #[cfg(test)]
    pub(super) fn sorted_operations(&self, sort: PrimitiveSort, descending: bool) -> Vec<&PrimitiveOperation> {
        let mut operations = self.operations.iter().filter(|operation| operation.events != 0).collect::<Vec<_>>();
        operations.sort_unstable_by(|left, right| {
            let contention = right.kind.is_contention().cmp(&left.kind.is_contention());
            let ordering = match sort {
                PrimitiveSort::Events => left.events.cmp(&right.events),
                PrimitiveSort::Objects => left.objects.cmp(&right.objects),
                PrimitiveSort::Threads => left.threads.cmp(&right.threads),
                PrimitiveSort::Hotspots => left.hotspots.len().cmp(&right.hotspots.len()),
            }
            .then_with(|| left.events.cmp(&right.events));
            contention.then(if descending { ordering.reverse() } else { ordering })
        });
        operations
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct PrimitiveOperation {
    pub(super) kind: Operation,
    pub(super) events: u64,
    pub(super) objects: u64,
    pub(super) threads: u64,
    pub(super) hotspots: Vec<PrimitiveHotspot>,
}

#[cfg(test)]
impl PrimitiveOperation {
    fn from_events(
        kind: Operation,
        events: &[&seismograph::recorder::event::Event],
        lookups: &HashMap<u64, &seismograph_rallocator::callers::AddressLookup>,
        object_ids: &HashSet<u64>,
    ) -> Self {
        let matching = events
            .iter()
            .copied()
            .filter(|event| !kind.is_lock_poison() || event.object_id().is_some_and(|object_id| object_ids.contains(&object_id.get())))
            .collect::<Vec<_>>();
        let objects = matching
            .iter()
            .filter_map(|event| event.object_id().map(seismograph::recorder::event::ObjectId::get))
            .collect::<std::collections::HashSet<_>>();
        let threads = matching
            .iter()
            .map(|event| event.thread_id.get())
            .collect::<std::collections::HashSet<_>>();
        let mut totals = HashMap::<&[seismograph::recorder::event::Address], u64>::new();
        for event in &matching {
            *totals.entry(&event.call_stack).or_default() += 1;
        }
        let mut hotspots = totals
            .into_iter()
            .map(|(stack, count)| {
                let stack = stack.iter().map(|address| address.get()).collect::<Vec<_>>();
                PrimitiveHotspot {
                    count,
                    application_stack: primitive_stack(&stack, lookups, AllocationStackFilter::Application),
                    complete_stack: primitive_stack(&stack, lookups, AllocationStackFilter::All),
                }
            })
            .collect::<Vec<_>>();
        hotspots.sort_unstable_by_key(|hotspot| std::cmp::Reverse(hotspot.count));
        Self {
            kind,
            events: u64::try_from(matching.len()).unwrap_or(u64::MAX),
            objects: u64::try_from(objects.len()).unwrap_or(u64::MAX),
            threads: u64::try_from(threads.len()).unwrap_or(u64::MAX),
            hotspots,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct PrimitiveHotspot {
    pub(super) count: u64,
    application_stack: Vec<String>,
    complete_stack: Vec<String>,
}

#[cfg(test)]
impl PrimitiveHotspot {
    pub(super) fn stack(&self, filter: AllocationStackFilter) -> &[String] {
        match filter {
            AllocationStackFilter::Application => &self.application_stack,
            AllocationStackFilter::All => &self.complete_stack,
        }
    }

    pub(super) fn location(&self, filter: AllocationStackFilter) -> &str {
        self.stack(filter).first().map_or("Backtraces disabled", String::as_str)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PrimitiveSort {
    Events,
    Objects,
    Threads,
    Hotspots,
}

impl PrimitiveSort {
    pub(super) const fn next(self) -> Self {
        match self {
            Self::Events => Self::Objects,
            Self::Objects => Self::Threads,
            Self::Threads => Self::Hotspots,
            Self::Hotspots => Self::Events,
        }
    }

    pub(super) const fn previous(self) -> Self {
        match self {
            Self::Events => Self::Hotspots,
            Self::Objects => Self::Events,
            Self::Threads => Self::Objects,
            Self::Hotspots => Self::Threads,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct ThreadSnapshot {
    pub(super) threads: Vec<ThreadSummary>,
    pub(super) hidden_internal_threads: usize,
}

#[cfg(test)]
impl ThreadSnapshot {
    #[cfg(test)]
    fn from_events(decoded: &seismograph::recorder::event::Events, addresses: &[seismograph_rallocator::callers::AddressLookup]) -> Self {
        let identities = crate::allocation_identities::for_capture(decoded);
        Self::from_events_with_identities(decoded, addresses, identities.as_ref())
    }

    pub(super) fn from_events_with_identities(
        decoded: &seismograph::recorder::event::Events,
        addresses: &[seismograph_rallocator::callers::AddressLookup],
        identities: Option<&crate::allocation_identities::Identities>,
    ) -> Self {
        static OPERATIONS: LazyLock<HashMap<EventKind, usize>> = LazyLock::new(|| {
            Operation::ALL
                .into_iter()
                .enumerate()
                .map(|(index, kind)| (kind.event_kind(), index))
                .collect()
        });
        let operations_by_kind = &*OPERATIONS;
        let hidden_internal_thread_ids = decoded
            .threads
            .iter()
            .filter(|thread| thread.name.starts_with("seismograph-monitor"))
            .map(|thread| thread.thread_id)
            .collect::<HashSet<_>>();
        let mut threads = decoded
            .threads
            .iter()
            .filter(|thread| !hidden_internal_thread_ids.contains(&thread.thread_id))
            .map(|thread| {
                let mut summary = empty_thread_summary(thread.thread_id.get());
                summary.name.clone_from(&thread.name);
                summary.total_events = thread.total_events;
                summary.lost_events = thread.lost_events;
                (summary.thread_id, summary)
            })
            .collect::<HashMap<_, _>>();
        let mut objects = Vec::new();
        for event in &decoded.events {
            if hidden_internal_thread_ids.contains(&event.thread_id) {
                continue;
            }
            let id = event.thread_id.get();
            let thread = threads.entry(id).or_insert_with(|| empty_thread_summary(id));
            thread.retained_events += 1;
            if let Some(&operation) = operations_by_kind.get(&event.kind) {
                thread.operations[operation].events += 1;
                if let Some(object) = event.object_id() {
                    objects.push(ThreadObjectEvent {
                        object_id: identities
                            .and_then(|identities| identities.get(&(event.thread_id.get(), event.sequence.get())))
                            .copied()
                            .unwrap_or_else(|| object.get()),
                        event,
                    });
                }
            }
        }
        // A flat index replaces per-object vectors and per-thread object maps. Cache the
        // object ID beside the reference so sorting does not chase the full event payload.
        objects.sort_unstable_by(|left, right| {
            left.object_id
                .cmp(&right.object_id)
                .then_with(|| left.event.thread_id.get().cmp(&right.event.thread_id.get()))
                .then_with(|| operations_by_kind[&left.event.kind].cmp(&operations_by_kind[&right.event.kind]))
        });
        let mut stacks = ThreadStacks::new(addresses);
        let relations = accumulate_thread_objects(&objects, &mut threads, operations_by_kind, &mut stacks);
        for ((thread_id, operation, _), mut participant) in relations {
            participant.objects.sort_unstable_by(|left, right| {
                right
                    .hotness()
                    .cmp(&left.hotness())
                    .then_with(|| right.related_events.cmp(&left.related_events))
                    .then_with(|| left.object_id.cmp(&right.object_id))
            });
            threads
                .get_mut(&thread_id)
                .unwrap_or_else(|| unreachable!("relations only refer to indexed threads"))
                .operations[operation]
                .participants
                .push(participant);
        }
        let mut threads = threads
            .into_values()
            .map(|mut thread| {
                thread.total_events = thread.total_events.max(thread.retained_events);
                for operation in &mut thread.operations {
                    operation.participants.sort_unstable_by_key(|participant| participant.thread_id);
                }
                thread.operations.retain(|operation| operation.events != 0);
                thread
            })
            .collect::<Vec<_>>();
        threads.sort_unstable_by_key(|thread| {
            (
                std::cmp::Reverse(thread.retained_events),
                std::cmp::Reverse(thread.lost_events),
                thread.thread_id,
            )
        });
        Self {
            threads,
            hidden_internal_threads: hidden_internal_thread_ids.len(),
        }
    }

    #[cfg(test)]
    fn from_events_reference(
        decoded: &seismograph::recorder::event::Events,
        addresses: &[seismograph_rallocator::callers::AddressLookup],
    ) -> Self {
        #[derive(Default)]
        struct Metadata {
            name: String,
            total_events: u64,
            lost_events: u64,
        }

        let mut stacks = ThreadStacks::new(addresses);
        let hidden_internal_thread_ids = decoded
            .threads
            .iter()
            .filter(|thread| thread.name.starts_with("seismograph-monitor"))
            .map(|thread| thread.thread_id)
            .collect::<HashSet<_>>();
        let mut metadata = decoded
            .threads
            .iter()
            .filter(|thread| !hidden_internal_thread_ids.contains(&thread.thread_id))
            .map(|thread| {
                (
                    thread.thread_id.get(),
                    Metadata {
                        name: thread.name.clone(),
                        total_events: thread.total_events,
                        lost_events: thread.lost_events,
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        let mut events_by_thread = HashMap::<u64, Vec<&seismograph::recorder::event::Event>>::new();
        let mut events_by_object = HashMap::<u64, Vec<&seismograph::recorder::event::Event>>::new();
        for event in &decoded.events {
            if hidden_internal_thread_ids.contains(&event.thread_id) {
                continue;
            }
            metadata.entry(event.thread_id.get()).or_default();
            events_by_thread.entry(event.thread_id.get()).or_default().push(event);
            if let Some(object_id) = event.object_id() {
                events_by_object.entry(object_id.get()).or_default().push(event);
            }
        }
        let mut threads = metadata
            .into_iter()
            .map(|(thread_id, metadata)| {
                let events = events_by_thread.get(&thread_id).map_or(&[][..], Vec::as_slice);
                let retained_events = u64::try_from(events.len()).unwrap_or(u64::MAX);
                let operations = Operation::ALL
                    .into_iter()
                    .map(|kind| ThreadOperation::from_events(kind, events, &events_by_object, &decoded.threads, &mut stacks))
                    .filter(|operation| operation.events != 0)
                    .collect();
                ThreadSummary {
                    thread_id,
                    name: metadata.name,
                    total_events: metadata.total_events.max(retained_events),
                    retained_events,
                    lost_events: metadata.lost_events,
                    operations,
                }
            })
            .collect::<Vec<_>>();
        threads.sort_unstable_by_key(|thread| {
            (
                std::cmp::Reverse(thread.retained_events),
                std::cmp::Reverse(thread.lost_events),
                thread.thread_id,
            )
        });
        Self {
            threads,
            hidden_internal_threads: hidden_internal_thread_ids.len(),
        }
    }
}

#[cfg(test)]
fn empty_thread_summary(thread_id: u64) -> ThreadSummary {
    ThreadSummary {
        thread_id,
        name: String::new(),
        total_events: 0,
        retained_events: 0,
        lost_events: 0,
        operations: Operation::ALL
            .into_iter()
            .map(|kind| ThreadOperation {
                kind,
                events: 0,
                objects: 0,
                participants: Vec::new(),
            })
            .collect(),
    }
}

#[cfg(test)]
struct ThreadObjectEvent<'a> {
    object_id: u64,
    event: &'a seismograph::recorder::event::Event,
}

#[cfg(test)]
fn accumulate_thread_objects<'a>(
    objects: &[ThreadObjectEvent<'a>],
    threads: &mut HashMap<u64, ThreadSummary>,
    operations_by_kind: &HashMap<EventKind, usize>,
    stacks: &mut ThreadStacks<'a>,
) -> HashMap<(u64, usize, u64), ThreadParticipant> {
    let mut relations = HashMap::<(u64, usize, u64), ThreadParticipant>::new();
    for object in objects.chunk_by(|left, right| left.object_id == right.object_id) {
        for selected in object.chunk_by(|left, right| left.event.thread_id == right.event.thread_id && left.event.kind == right.event.kind)
        {
            let first = &selected[0];
            let thread_id = first.event.thread_id.get();
            let operation = *operations_by_kind
                .get(&first.event.kind)
                .expect("the index includes every operation used to collect objects");
            let kind = Operation::ALL[operation];
            threads
                .get_mut(&thread_id)
                .unwrap_or_else(|| unreachable!("all event threads were indexed"))
                .operations[operation]
                .objects += 1;
            let mut selected_stacks = None;
            for related in object.chunk_by(|left, right| left.event.thread_id == right.event.thread_id) {
                let participant_id = related[0].event.thread_id.get();
                let related_events = related
                    .iter()
                    .filter(|event| kind.is_related(event.event.kind))
                    .map(|event| event.event);
                let count = u64::try_from(related_events.clone().count()).unwrap_or(u64::MAX);
                if count == 0 {
                    continue;
                }
                let selected_stacks =
                    selected_stacks.get_or_insert_with(|| thread_stacks(selected.iter().map(|event| event.event), kind, stacks));
                let participant = relations
                    .entry((thread_id, operation, participant_id))
                    .or_insert_with(|| ThreadParticipant {
                        thread_id: participant_id,
                        name: threads.get(&participant_id).map_or_else(String::new, |thread| thread.name.clone()),
                        events: 0,
                        objects: Vec::new(),
                    });
                participant.events = participant.events.saturating_add(count);
                participant.objects.push(ThreadObject {
                    object_id: first.object_id,
                    selected_events: u64::try_from(selected.len()).unwrap_or(u64::MAX),
                    related_events: count,
                    selected_stacks: selected_stacks.clone(),
                    related_stacks: thread_stacks(related_events, kind, stacks),
                });
            }
        }
    }
    relations
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct ThreadSummary {
    pub(super) thread_id: u64,
    pub(super) name: String,
    pub(super) total_events: u64,
    pub(super) retained_events: u64,
    pub(super) lost_events: u64,
    pub(super) operations: Vec<ThreadOperation>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct ThreadOperation {
    pub(super) kind: Operation,
    pub(super) events: u64,
    pub(super) objects: u64,
    pub(super) participants: Vec<ThreadParticipant>,
}

#[cfg(test)]
impl ThreadOperation {
    #[cfg(test)]
    fn from_events<'a>(
        kind: Operation,
        events: &[&'a seismograph::recorder::event::Event],
        events_by_object: &HashMap<u64, Vec<&'a seismograph::recorder::event::Event>>,
        thread_logs: &[seismograph::recorder::thread::ThreadLog],
        stacks: &mut ThreadStacks<'a>,
    ) -> Self {
        #[derive(Default)]
        struct ParticipantTotal<'a> {
            objects: BTreeMap<u64, Vec<&'a seismograph::recorder::event::Event>>,
            events: u64,
        }

        let matching = events
            .iter()
            .copied()
            .filter(|event| event.kind == kind.event_kind())
            .collect::<Vec<_>>();
        let mut selected_by_object = HashMap::<u64, Vec<&seismograph::recorder::event::Event>>::new();
        for event in &matching {
            if let Some(object_id) = event.object_id() {
                selected_by_object.entry(object_id.get()).or_default().push(event);
            }
        }
        let mut totals = BTreeMap::<u64, ParticipantTotal<'_>>::new();
        for object_id in selected_by_object.keys() {
            for event in events_by_object.get(object_id).into_iter().flatten() {
                let participant_id = event.thread_id.get();
                if !kind.is_related(event.kind) {
                    continue;
                }
                let total = totals.entry(participant_id).or_default();
                total.objects.entry(*object_id).or_default().push(*event);
                total.events = total.events.saturating_add(1);
            }
        }
        let participants = totals
            .into_iter()
            .map(|(participant_id, total)| {
                let mut participant_objects = total
                    .objects
                    .into_iter()
                    .map(|(object_id, related_events)| {
                        let selected_events = selected_by_object.get(&object_id).map_or(&[][..], Vec::as_slice);
                        ThreadObject::from_events(kind, object_id, selected_events, &related_events, stacks)
                    })
                    .collect::<Vec<_>>();
                participant_objects.sort_unstable_by(|left, right| {
                    right
                        .hotness()
                        .cmp(&left.hotness())
                        .then_with(|| right.related_events.cmp(&left.related_events))
                        .then_with(|| left.object_id.cmp(&right.object_id))
                });
                ThreadParticipant {
                    thread_id: participant_id,
                    name: thread_logs
                        .iter()
                        .find(|thread| thread.thread_id.get() == participant_id)
                        .map_or_else(String::new, |thread| thread.name.clone()),
                    events: total.events,
                    objects: participant_objects,
                }
            })
            .collect();
        Self {
            kind,
            events: u64::try_from(matching.len()).unwrap_or(u64::MAX),
            objects: u64::try_from(selected_by_object.len()).unwrap_or(u64::MAX),
            participants,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct ThreadParticipant {
    pub(super) thread_id: u64,
    pub(super) name: String,
    pub(super) events: u64,
    pub(super) objects: Vec<ThreadObject>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct ThreadObject {
    pub(super) object_id: u64,
    pub(super) selected_events: u64,
    pub(super) related_events: u64,
    selected_stacks: ThreadStackSet,
    related_stacks: ThreadStackSet,
}

#[cfg(test)]
impl ThreadObject {
    #[cfg(test)]
    fn from_events<'a>(
        kind: Operation,
        object_id: u64,
        selected_events: &[&'a seismograph::recorder::event::Event],
        related_events: &[&'a seismograph::recorder::event::Event],
        stacks: &mut ThreadStacks<'a>,
    ) -> Self {
        Self {
            object_id,
            selected_events: u64::try_from(selected_events.len()).unwrap_or(u64::MAX),
            related_events: u64::try_from(related_events.len()).unwrap_or(u64::MAX),
            selected_stacks: thread_stacks(selected_events.iter().copied(), kind, stacks),
            related_stacks: thread_stacks(related_events.iter().copied(), kind, stacks),
        }
    }

    pub(super) const fn hotness(&self) -> u64 {
        self.selected_events.saturating_add(self.related_events)
    }

    pub(super) fn selected_stack(&self) -> Option<&ThreadStack> {
        self.selected_stacks.first()
    }

    pub(super) fn related_stack(&self) -> Option<&ThreadStack> {
        self.related_stacks.first()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct ThreadStack {
    pub(super) count: u64,
    frames: Arc<ThreadFrames>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(test)]
struct ThreadFrames {
    application: Vec<String>,
    complete: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(test)]
enum ThreadStackSet {
    Empty,
    One(ThreadStack),
    Many(Vec<ThreadStack>),
}

#[cfg(test)]
impl ThreadStackSet {
    fn first(&self) -> Option<&ThreadStack> {
        match self {
            Self::Empty => None,
            Self::One(stack) => Some(stack),
            Self::Many(stacks) => stacks.first(),
        }
    }
}

#[cfg(test)]
impl From<Vec<ThreadStack>> for ThreadStackSet {
    fn from(mut stacks: Vec<ThreadStack>) -> Self {
        match stacks.len() {
            0 => Self::Empty,
            1 => Self::One(stacks.remove(0)),
            _ => Self::Many(stacks),
        }
    }
}

#[cfg(test)]
impl ThreadStack {
    pub(super) fn stack(&self, filter: AllocationStackFilter) -> &[String] {
        match filter {
            AllocationStackFilter::Application => &self.frames.application,
            AllocationStackFilter::All => &self.frames.complete,
        }
    }
}

/// Resolves each distinct stack once, even when millions of objects share it.
#[cfg(test)]
struct ThreadStacks<'a> {
    lookups: HashMap<u64, &'a seismograph_rallocator::callers::AddressLookup>,
    allocation: HashMap<&'a [seismograph::recorder::event::Address], ThreadStack>,
    primitive: HashMap<&'a [seismograph::recorder::event::Address], ThreadStack>,
}

#[cfg(test)]
impl<'a> ThreadStacks<'a> {
    fn new(addresses: &'a [seismograph_rallocator::callers::AddressLookup]) -> Self {
        Self {
            lookups: addresses.iter().map(|lookup| (lookup.address, lookup)).collect(),
            allocation: HashMap::new(),
            primitive: HashMap::new(),
        }
    }

    fn get(&mut self, addresses: &'a [seismograph::recorder::event::Address], kind: Operation, count: u64) -> ThreadStack {
        let cache = if kind.is_allocation() {
            &mut self.allocation
        } else {
            &mut self.primitive
        };
        let stack = cache.entry(addresses).or_insert_with(|| {
            let addresses = addresses.iter().map(|address| address.get()).collect::<Vec<_>>();
            let format = |filter| {
                if kind.is_allocation() {
                    hotspot_stack(&addresses, &self.lookups, filter)
                } else {
                    primitive_stack(&addresses, &self.lookups, filter)
                }
            };
            ThreadStack {
                count: 0,
                frames: Arc::new(ThreadFrames {
                    application: format(AllocationStackFilter::Application),
                    complete: format(AllocationStackFilter::All),
                }),
            }
        });
        ThreadStack { count, ..stack.clone() }
    }
}

#[cfg(test)]
fn thread_stacks<'a>(
    events: impl Iterator<Item = &'a seismograph::recorder::event::Event>,
    kind: Operation,
    cache: &mut ThreadStacks<'a>,
) -> ThreadStackSet {
    let mut events = events;
    let Some(first) = events.next() else {
        return ThreadStackSet::Empty;
    };
    let mut count = 1;
    let second = loop {
        let Some(event) = events.next() else {
            return ThreadStackSet::One(cache.get(&first.call_stack, kind, count));
        };
        if event.call_stack != first.call_stack {
            break event;
        }
        count += 1;
    };
    let mut totals = HashMap::<&[seismograph::recorder::event::Address], u64>::new();
    totals.insert(&first.call_stack, count);
    totals.insert(&second.call_stack, 1);
    for event in events {
        *totals.entry(&event.call_stack).or_default() += 1;
    }
    let mut stacks = totals
        .into_iter()
        .map(|(addresses, count)| cache.get(addresses, kind, count))
        .collect::<Vec<_>>();
    stacks.sort_unstable_by_key(|stack| std::cmp::Reverse(stack.count));
    stacks.into()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AllocationSort {
    Allocations,
    AllocatedBytes,
    AverageBytes,
    MaximumBytes,
    LiveAllocations,
    LiveBytes,
}

impl AllocationSort {
    pub(super) const fn next(self) -> Self {
        match self {
            Self::Allocations => Self::AllocatedBytes,
            Self::AllocatedBytes => Self::AverageBytes,
            Self::AverageBytes => Self::MaximumBytes,
            Self::MaximumBytes => Self::LiveAllocations,
            Self::LiveAllocations => Self::LiveBytes,
            Self::LiveBytes => Self::Allocations,
        }
    }

    pub(super) const fn previous(self) -> Self {
        match self {
            Self::Allocations => Self::LiveBytes,
            Self::AllocatedBytes => Self::Allocations,
            Self::AverageBytes => Self::AllocatedBytes,
            Self::MaximumBytes => Self::AverageBytes,
            Self::LiveAllocations => Self::MaximumBytes,
            Self::LiveBytes => Self::LiveAllocations,
        }
    }
}

#[cfg(test)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct MemorySnapshot {
    pub(super) live_bytes: u64,
    pub(super) peak_live_bytes: u64,
    pub(super) peak_live_bytes_scope: crate::allocator_view::PeakLiveBytesScope,
    pub(super) mapped_bytes: u64,
    pub(super) allocations: u64,
    pub(super) reserved_bytes: u64,
    pub(super) used_slices: u64,
    pub(super) free_slices: u64,
    pub(super) slice_bytes: u64,
    pub(super) small_slices: u64,
    pub(super) medium_slices: u64,
    pub(super) bump_slices: u64,
    pub(super) unknown_slices: u64,
    pub(super) regions: Vec<MemoryRegion>,
    pub(super) size_classes: Vec<MemorySizeClass>,
    pub(super) medium_allocations: MediumAllocations,
    pub(super) tiers: Vec<MemoryTierData>,
}

#[cfg(test)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct MemoryRegion {
    pub(super) index: u32,
    pub(super) reserved_bytes: u64,
    pub(super) used_slices: u64,
    pub(super) free_slices: u64,
}

#[cfg(test)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct MemorySizeClass {
    pub(super) block_bytes: u64,
    pub(super) live_allocations: u64,
    pub(super) capacity_blocks: u64,
    pub(super) requested_bytes: u64,
    pub(super) usable_bytes: u64,
}

#[cfg(test)]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct MediumAllocations {
    pub(super) count: u64,
    pub(super) requested_bytes: u64,
    pub(super) usable_bytes: u64,
    pub(super) span_slices: u64,
    pub(super) largest_requested_bytes: u64,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum MemoryTier {
    Small,
    Medium,
    Direct,
}

#[cfg(test)]
impl MemoryTier {
    const ALL: [Self; 3] = [Self::Small, Self::Medium, Self::Direct];

    pub(super) const fn next(self) -> Self {
        match self {
            Self::Small => Self::Medium,
            Self::Medium => Self::Direct,
            Self::Direct => Self::Small,
        }
    }

    pub(super) const fn previous(self) -> Self {
        match self {
            Self::Small => Self::Direct,
            Self::Medium => Self::Small,
            Self::Direct => Self::Medium,
        }
    }
}

#[cfg(test)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct MemoryTierData {
    pub(super) kind: MemoryTier,
    pub(super) current_allocations: u64,
    pub(super) current_bytes: u64,
    pub(super) buckets: Vec<MemoryBucket>,
}

#[cfg(test)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct MemoryBucket {
    pub(super) lower_bytes: u64,
    pub(super) upper_bytes: u64,
    pub(super) allocations: u64,
    pub(super) allocated_bytes: u64,
    pub(super) live_allocations: u64,
    pub(super) live_bytes: u64,
    pub(super) topology_live_allocations: Option<u64>,
    pub(super) capacity_blocks: Option<u64>,
    pub(super) requested_bytes: Option<u64>,
    pub(super) usable_bytes: Option<u64>,
    pub(super) hotspots: Vec<AllocationHotspot>,
}

#[cfg(test)]
#[derive(Default)]
struct MemoryHotspotTotal {
    allocations: u64,
    allocated_bytes: u64,
    max_allocation_bytes: u64,
    live_allocations: u64,
    live_bytes: u64,
}

#[cfg(test)]
#[derive(Default)]
struct MemoryBucketTotal<'a> {
    allocations: u64,
    allocated_bytes: u64,
    live_allocations: u64,
    live_bytes: u64,
    hotspots: HashMap<&'a [u64], MemoryHotspotTotal>,
}

#[cfg(test)]
impl MemorySnapshot {
    #[cfg(test)]
    pub(super) fn from_snapshot(snapshot: &crate::allocator_view::Snapshot) -> Self {
        Self::from_snapshot_with_deallocated(snapshot, &deallocated_allocations(snapshot))
    }

    #[cfg(test)]
    pub(super) fn from_snapshot_with_deallocated(snapshot: &crate::allocator_view::Snapshot, deallocated: &HashSet<(u64, u64)>) -> Self {
        Self::from_snapshot_with_events(
            snapshot,
            deallocated,
            snapshot.callers.as_ref().map_or(&[], |callers| callers.events.as_slice()),
        )
    }

    pub(super) fn from_snapshot_with_events(
        snapshot: &crate::allocator_view::Snapshot,
        deallocated: &HashSet<(u64, u64)>,
        events: &[seismograph_rallocator::callers::Event],
    ) -> Self {
        let mut small_slices = 0;
        let mut medium_slices = 0;
        let mut bump_slices = 0;
        let mut unknown_slices = 0;
        let mut medium_allocations = MediumAllocations::default();
        for slice in snapshot.topology.iter().flat_map(|region| &region.slices) {
            match slice.kind {
                crate::allocator_topology::SliceKind::Small => small_slices += 1,
                crate::allocator_topology::SliceKind::Medium => {
                    medium_slices += 1;
                    medium_allocations.count += 1;
                    medium_allocations.requested_bytes = medium_allocations.requested_bytes.saturating_add(slice.requested_bytes);
                    medium_allocations.usable_bytes = medium_allocations.usable_bytes.saturating_add(slice.usable_bytes);
                    medium_allocations.span_slices = medium_allocations.span_slices.saturating_add(u64::from(slice.span_slices));
                    medium_allocations.largest_requested_bytes = medium_allocations.largest_requested_bytes.max(slice.requested_bytes);
                }
                crate::allocator_topology::SliceKind::Bump => bump_slices += 1,
                crate::allocator_topology::SliceKind::Unknown => unknown_slices += 1,
            }
        }
        let mut size_classes = snapshot
            .size_classes
            .iter()
            .map(|class| {
                let capacity_blocks = snapshot
                    .topology
                    .iter()
                    .flat_map(|region| &region.slices)
                    .flat_map(|slice| &slice.segments)
                    .filter(|segment| u64::from(segment.class_index) == u64::from(class.class_index))
                    .map(|segment| u64::from(segment.usable_blocks))
                    .sum();
                MemorySizeClass {
                    block_bytes: class.block_bytes,
                    live_allocations: class.live_allocations.value,
                    capacity_blocks,
                    requested_bytes: class.requested_bytes.value,
                    usable_bytes: class.usable_bytes.value,
                }
            })
            .collect::<Vec<_>>();
        size_classes.sort_unstable_by_key(|class| class.block_bytes);
        let tiers = memory_tiers(snapshot, &size_classes, &medium_allocations, deallocated, events);
        Self {
            live_bytes: snapshot.stats.live_bytes,
            peak_live_bytes: snapshot.stats.peak_live_bytes,
            peak_live_bytes_scope: snapshot.stats.peak_live_bytes_scope,
            mapped_bytes: snapshot.stats.mapped_bytes,
            allocations: snapshot.stats.allocations,
            reserved_bytes: snapshot.regions.iter().map(|region| region.reserved_bytes).sum(),
            used_slices: snapshot.regions.iter().map(|region| region.used_slices).sum(),
            free_slices: snapshot.regions.iter().map(|region| region.free_slices).sum(),
            slice_bytes: snapshot.topology.first().map_or(0, |region| region.slice_bytes),
            small_slices,
            medium_slices,
            bump_slices,
            unknown_slices,
            regions: snapshot
                .regions
                .iter()
                .map(|region| MemoryRegion {
                    index: region.index,
                    reserved_bytes: region.reserved_bytes,
                    used_slices: region.used_slices,
                    free_slices: region.free_slices,
                })
                .collect(),
            size_classes,
            medium_allocations,
            tiers,
        }
    }
}

#[cfg(test)]
fn memory_tiers(
    snapshot: &crate::allocator_view::Snapshot,
    size_classes: &[MemorySizeClass],
    medium_allocations: &MediumAllocations,
    deallocated: &HashSet<(u64, u64)>,
    events: &[seismograph_rallocator::callers::Event],
) -> Vec<MemoryTierData> {
    let lookups = snapshot
        .addresses
        .iter()
        .map(|lookup| (lookup.address, lookup))
        .collect::<HashMap<_, _>>();
    let mut totals = retained_memory_totals(snapshot, size_classes, deallocated, events);
    let small_current_allocations = size_classes.iter().map(|class| class.live_allocations).sum();
    let small_current_bytes = size_classes.iter().map(|class| class.requested_bytes).sum();
    MemoryTier::ALL
        .into_iter()
        .map(|kind| {
            let mut tier_totals = totals.remove(&kind).unwrap_or_default();
            let buckets: Vec<MemoryBucket> = match kind {
                MemoryTier::Small => {
                    let mut lower = 1;
                    size_classes
                        .iter()
                        .map(|class| {
                            let bucket = memory_bucket(
                                lower,
                                class.block_bytes,
                                tier_totals.remove(&class.block_bytes).unwrap_or_default(),
                                &lookups,
                            );
                            lower = class.block_bytes.saturating_add(1);
                            MemoryBucket {
                                topology_live_allocations: Some(class.live_allocations),
                                capacity_blocks: Some(class.capacity_blocks),
                                requested_bytes: Some(class.requested_bytes),
                                usable_bytes: Some(class.usable_bytes),
                                ..bucket
                            }
                        })
                        .collect()
                }
                MemoryTier::Medium | MemoryTier::Direct => tier_totals
                    .into_iter()
                    .map(|(bucket, total)| {
                        let (lower, upper) = histogram_bounds(bucket);
                        memory_bucket(lower, upper, total, &lookups)
                    })
                    .collect(),
            };
            let (current_allocations, current_bytes) = match kind {
                MemoryTier::Small => (small_current_allocations, small_current_bytes),
                MemoryTier::Medium => (medium_allocations.count, medium_allocations.requested_bytes),
                MemoryTier::Direct => {
                    let current_allocations = buckets.iter().map(|bucket| bucket.live_allocations).sum();
                    let current_bytes = buckets.iter().map(|bucket| bucket.live_bytes).sum();
                    (current_allocations, current_bytes)
                }
            };
            MemoryTierData {
                kind,
                current_allocations,
                current_bytes,
                buckets,
            }
        })
        .collect()
}

#[cfg(test)]
fn retained_memory_totals<'a>(
    snapshot: &crate::allocator_view::Snapshot,
    size_classes: &[MemorySizeClass],
    deallocated: &HashSet<(u64, u64)>,
    events: &'a [seismograph_rallocator::callers::Event],
) -> BTreeMap<MemoryTier, BTreeMap<u64, MemoryBucketTotal<'a>>> {
    use seismograph_rallocator::callers::EventKind;

    const MAX_SMALL_ALIGNMENT_BYTES: u64 = 4 * 1024;

    let maximum_small = size_classes.last().map_or(0, |class| class.block_bytes);
    let medium_slice = snapshot.topology.first().map_or(64 * 1024, |region| region.slice_bytes);
    let medium_region = snapshot.topology.first().map_or(1024 * 1024 * 1024, |region| region.region_bytes);
    let classify = |size: u64, align: u64| {
        let tier = allocation_tier(size, align, maximum_small, MAX_SMALL_ALIGNMENT_BYTES, medium_slice, medium_region);
        let bucket = match tier {
            MemoryTier::Small => {
                // Backend small classes exceed both one and two bytes.
                // #[gamma::skip(literal.int_decrement, literal.int_increment)]
                let required = size.max(align).max(1);
                size_classes
                    .iter()
                    .find(|class| class.block_bytes >= required)
                    .map_or(maximum_small, |class| class.block_bytes)
            }
            MemoryTier::Medium | MemoryTier::Direct => u64::from(histogram_bucket(size)),
        };
        (tier, bucket)
    };
    let mut totals = BTreeMap::<MemoryTier, BTreeMap<u64, MemoryBucketTotal>>::new();
    for event in events.iter().filter(|event| event.kind == EventKind::Allocated) {
        let (tier, bucket) = classify(event.size, event.align);
        let total = totals.entry(tier).or_default().entry(bucket).or_default();
        total.allocations = total.allocations.saturating_add(1);
        total.allocated_bytes = total.allocated_bytes.saturating_add(event.size);
        let hotspot = total.hotspots.entry(&event.call_stack).or_default();
        hotspot.allocations = hotspot.allocations.saturating_add(1);
        hotspot.allocated_bytes = hotspot.allocated_bytes.saturating_add(event.size);
        hotspot.max_allocation_bytes = hotspot.max_allocation_bytes.max(event.size);
        if !deallocated.contains(&(event.thread_log_id, event.allocation_id)) {
            let size = event.resized_size.unwrap_or(event.size);
            let (tier, bucket) = classify(size, event.align);
            let total = totals.entry(tier).or_default().entry(bucket).or_default();
            total.live_allocations = total.live_allocations.saturating_add(1);
            total.live_bytes = total.live_bytes.saturating_add(size);
            let hotspot = total.hotspots.entry(&event.call_stack).or_default();
            hotspot.live_allocations = hotspot.live_allocations.saturating_add(1);
            hotspot.live_bytes = hotspot.live_bytes.saturating_add(size);
        }
    }
    totals
}

#[cfg(test)]
fn allocation_tier(
    size: u64,
    align: u64,
    maximum_small: u64,
    maximum_small_alignment: u64,
    medium_slice: u64,
    medium_region: u64,
) -> MemoryTier {
    let required_small = size.max(align).max(1);
    if align <= maximum_small_alignment && required_small <= maximum_small {
        MemoryTier::Small
    } else {
        let medium_slices = size.max(1).saturating_add(medium_slice.saturating_sub(1)) / medium_slice.max(1);
        if align <= medium_slice && medium_slices.saturating_mul(medium_slice) <= medium_region {
            MemoryTier::Medium
        } else {
            MemoryTier::Direct
        }
    }
}

#[cfg(test)]
fn histogram_bucket(size: u64) -> u32 {
    if size == 0 { 0 } else { u64::BITS - size.leading_zeros() }
}

#[cfg(test)]
fn histogram_bounds(bucket: u64) -> (u64, u64) {
    if bucket == 0 {
        // #[gamma::skip(return_value.default, reason = "The default pair gives the same empty bucket bounds")]
        return (0, 0);
    }
    let shift = bucket.saturating_sub(1).min(63);
    let lower = 1_u64 << shift;
    let upper = if shift == 63 {
        u64::MAX
    } else {
        (1_u64 << (shift + 1)).saturating_sub(1)
    };
    (lower, upper)
}

#[cfg(test)]
fn memory_bucket(
    lower_bytes: u64,
    upper_bytes: u64,
    total: MemoryBucketTotal<'_>,
    lookups: &HashMap<u64, &seismograph_rallocator::callers::AddressLookup>,
) -> MemoryBucket {
    let mut hotspots = total
        .hotspots
        .into_iter()
        .map(|(stack, total)| AllocationHotspot {
            allocations: total.allocations,
            allocated_bytes: total.allocated_bytes,
            max_allocation_bytes: total.max_allocation_bytes,
            live_allocations: total.live_allocations,
            live_bytes: total.live_bytes,
            application_stack: hotspot_stack(stack, lookups, AllocationStackFilter::Application),
            complete_stack: hotspot_stack(stack, lookups, AllocationStackFilter::All),
        })
        .collect::<Vec<_>>();
    hotspots.sort_unstable_by(|left, right| {
        right
            .allocations
            .cmp(&left.allocations)
            .then_with(|| right.allocated_bytes.cmp(&left.allocated_bytes))
    });
    MemoryBucket {
        lower_bytes,
        upper_bytes,
        allocations: total.allocations,
        allocated_bytes: total.allocated_bytes,
        live_allocations: total.live_allocations,
        live_bytes: total.live_bytes,
        topology_live_allocations: None,
        capacity_blocks: None,
        requested_bytes: None,
        usable_bytes: None,
        hotspots,
    }
}

#[cfg(test)]
pub(super) fn deallocated_allocations(snapshot: &crate::allocator_view::Snapshot) -> HashSet<(u64, u64)> {
    // Remote frees carry the allocating owner's key but the freeing thread's sequence,
    // so the encoded order does not guarantee that allocations precede deallocations.
    snapshot
        .callers
        .iter()
        .flat_map(|callers| &callers.events)
        .filter(|event| event.kind == seismograph_rallocator::callers::EventKind::Deallocated)
        .map(|event| (event.thread_log_id, event.allocation_id))
        .collect()
}

#[cfg(test)]
fn allocation_records(
    events: &[seismograph_rallocator::callers::Event],
    callers: &seismograph_rallocator::callers::Callers,
    deallocated: &HashSet<(u64, u64)>,
    lookups: &HashMap<u64, &seismograph_rallocator::callers::AddressLookup>,
) -> Vec<AllocationRecord> {
    use seismograph_rallocator::callers::EventKind;

    let names = callers
        .thread_names
        .iter()
        .map(|thread| (thread.thread_id, Arc::<str>::from(thread.name.as_str())))
        .collect::<HashMap<_, _>>();
    let unnamed = Arc::<str>::from("unnamed");
    let mut record_stacks = HashMap::<&[u64], (Arc<[String]>, Arc<[String]>)>::new();
    events
        .iter()
        .map(|event| {
            let actor = names.get(&event.event_thread_id).unwrap_or(&unnamed);
            let operation = match event.kind {
                EventKind::Allocated => "alloc",
                EventKind::Reallocated => "resize",
                _ => "free",
            };
            let correlation = if event.kind == EventKind::Deallocated && !event.allocation_recorded {
                "orphan free (no retained allocation)"
            } else if !event.allocation_recorded {
                // Allocations retain their origin, and orphan frees were handled above.
                "orphan resize (no retained allocation)"
            } else if deallocated.contains(&(event.thread_log_id, event.allocation_id)) {
                "matched retained allocation/free pair (source capture)"
            } else {
                "unmatched allocation evidence (NOT proven live)"
            };
            let (application, complete) = record_stacks.entry(&event.call_stack).or_insert_with(|| {
                (
                    hotspot_stack(&event.call_stack, lookups, AllocationStackFilter::Application).into(),
                    hotspot_stack(&event.call_stack, lookups, AllocationStackFilter::All).into(),
                )
            });
            AllocationRecord {
                operation,
                correlation,
                actor_id: event.event_thread_id,
                actor_name: Arc::clone(actor),
                sequence: event.sequence,
                lifetime_id: event.allocation_id,
                origin_log: event.thread_log_id,
                address: event.address,
                size: event.size,
                alignment: event.align,
                heap_key: event.heap_id,
                resize: event.reallocation,
                application_stack: Arc::clone(application),
                complete_stack: Arc::clone(complete),
            }
        })
        .collect()
}

#[cfg(test)]
impl AllocationSnapshot {
    #[cfg(test)]
    pub(super) fn from_snapshot(snapshot: &crate::allocator_view::Snapshot) -> Self {
        Self::from_snapshot_with_deallocated(snapshot, &deallocated_allocations(snapshot))
    }

    #[cfg(test)]
    pub(super) fn from_snapshot_with_deallocated(snapshot: &crate::allocator_view::Snapshot, deallocated: &HashSet<(u64, u64)>) -> Self {
        Self::from_snapshot_with_events(
            snapshot,
            deallocated,
            snapshot.callers.as_ref().map_or(&[], |callers| callers.events.as_slice()),
        )
    }

    #[cfg(test)]
    pub(super) fn from_snapshot_with_events(
        snapshot: &crate::allocator_view::Snapshot,
        deallocated: &HashSet<(u64, u64)>,
        events: &[seismograph_rallocator::callers::Event],
    ) -> Self {
        use seismograph_rallocator::callers::EventKind;

        #[derive(Default)]
        struct Total {
            allocations: u64,
            allocated_bytes: u64,
            max_allocation_bytes: u64,
            live_allocations: u64,
            live_bytes: u64,
        }

        let Some(callers) = &snapshot.callers else {
            return Self {
                #[cfg(test)]
                records: Vec::new(),
                thread_count: 0,
                total_events: 0,
                retained_events: 0,
                lost_events: 0,
                hotspots: Vec::new(),
            };
        };
        let mut totals = HashMap::<&[u64], Total>::new();
        for event in events.iter().filter(|event| event.kind == EventKind::Allocated) {
            let total = totals.entry(&event.call_stack).or_default();
            total.allocations = total.allocations.saturating_add(1);
            total.allocated_bytes = total.allocated_bytes.saturating_add(event.size);
            total.max_allocation_bytes = total.max_allocation_bytes.max(event.size);
            if !deallocated.contains(&(event.thread_log_id, event.allocation_id)) {
                total.live_allocations = total.live_allocations.saturating_add(1);
                total.live_bytes = total.live_bytes.saturating_add(event.resized_size.unwrap_or(event.size));
            }
        }
        let lookups = snapshot
            .addresses
            .iter()
            .map(|lookup| (lookup.address, lookup))
            .collect::<HashMap<_, _>>();
        #[cfg(test)]
        let records = allocation_records(events, callers, deallocated, &lookups);
        let mut hotspots = totals
            .into_iter()
            .map(|(stack, total)| {
                let application_stack = hotspot_stack(stack, &lookups, AllocationStackFilter::Application);
                let complete_stack = hotspot_stack(stack, &lookups, AllocationStackFilter::All);
                AllocationHotspot {
                    allocations: total.allocations,
                    allocated_bytes: total.allocated_bytes,
                    max_allocation_bytes: total.max_allocation_bytes,
                    live_allocations: total.live_allocations,
                    live_bytes: total.live_bytes,
                    application_stack,
                    complete_stack,
                }
            })
            .collect::<Vec<_>>();
        hotspots.sort_unstable_by(|left, right| {
            right
                .allocations
                .cmp(&left.allocations)
                .then_with(|| right.allocated_bytes.cmp(&left.allocated_bytes))
                .then_with(|| right.live_bytes.cmp(&left.live_bytes))
        });
        Self {
            #[cfg(test)]
            records,
            thread_count: u64::try_from(callers.threads.len()).unwrap_or(u64::MAX),
            total_events: callers.total_events,
            retained_events: u64::try_from(events.len()).unwrap_or(u64::MAX),
            lost_events: callers.lost_events,
            hotspots,
        }
    }

    #[cfg(test)]
    pub(super) fn sorted_hotspots(&self, sort: AllocationSort, descending: bool) -> Vec<&AllocationHotspot> {
        let mut hotspots = self.hotspots.iter().collect::<Vec<_>>();
        hotspots.sort_unstable_by(|left, right| {
            let ordering = match sort {
                AllocationSort::Allocations => left.allocations.cmp(&right.allocations),
                AllocationSort::AllocatedBytes => left.allocated_bytes.cmp(&right.allocated_bytes),
                AllocationSort::AverageBytes => average_bytes(left).cmp(&average_bytes(right)),
                AllocationSort::MaximumBytes => left.max_allocation_bytes.cmp(&right.max_allocation_bytes),
                AllocationSort::LiveAllocations => left.live_allocations.cmp(&right.live_allocations),
                AllocationSort::LiveBytes => left.live_bytes.cmp(&right.live_bytes),
            }
            .then_with(|| left.allocated_bytes.cmp(&right.allocated_bytes))
            .then_with(|| left.allocations.cmp(&right.allocations));
            if descending { ordering.reverse() } else { ordering }
        });
        hotspots
    }
}

#[cfg(test)]
fn average_bytes(hotspot: &AllocationHotspot) -> u64 {
    hotspot.allocated_bytes.checked_div(hotspot.allocations).unwrap_or_default()
}

pub(super) fn hotspot_stack(
    stack: &[u64],
    lookups: &HashMap<u64, &seismograph_rallocator::callers::AddressLookup>,
    filter: AllocationStackFilter,
) -> Vec<String> {
    let frames = stack
        .iter()
        .filter_map(|address| {
            let lookup = lookups.get(address).copied();
            (filter == AllocationStackFilter::All || !is_internal_allocation_frame(lookup)).then(|| format_hotspot_frame(*address, lookup))
        })
        .collect::<Vec<_>>();
    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "For the All filter, nonempty input always produces a nonempty frame list, while empty input fails the nested nonempty-stack check.")]
    if filter == AllocationStackFilter::Application {
        if frames.is_empty() && !stack.is_empty() {
            vec!["No application frames after filtering".into()]
        } else {
            frames
        }
    } else {
        frames
    }
}

pub(super) fn primitive_stack(
    stack: &[u64],
    lookups: &HashMap<u64, &seismograph_rallocator::callers::AddressLookup>,
    filter: AllocationStackFilter,
) -> Vec<String> {
    let frames = stack
        .iter()
        .filter_map(|address| {
            let lookup = lookups.get(address).copied();
            (filter == AllocationStackFilter::All || !is_internal_primitive_frame(lookup)).then(|| format_hotspot_frame(*address, lookup))
        })
        .collect::<Vec<_>>();
    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "For the All filter, nonempty input always produces a nonempty frame list, while empty input fails the nested nonempty-stack check.")]
    if filter == AllocationStackFilter::Application {
        if frames.is_empty() && !stack.is_empty() {
            vec!["No application frames after filtering".into()]
        } else {
            frames
        }
    } else {
        frames
    }
}

pub(super) fn is_internal_primitive_frame(lookup: Option<&seismograph_rallocator::callers::AddressLookup>) -> bool {
    let Some(lookup) = lookup else {
        return false;
    };
    if lookup.symbol.as_deref().is_some_and(|symbol| {
        let symbol = symbol.trim_start_matches('<');
        symbol.starts_with("performables::")
            || symbol.starts_with("seismograph::")
            || symbol.starts_with("std::")
            || symbol.starts_with("alloc::")
            || symbol.starts_with("core::")
            || symbol.starts_with("backtrace::")
    }) {
        return true;
    }
    lookup.filename.as_deref().is_some_and(|filename| {
        let filename = filename.replace('\\', "/").to_ascii_lowercase();
        filename.contains("/performables/")
            || filename.contains("/seismograph/")
            || filename.contains("/library/std/src/")
            || filename.contains("/library/alloc/src/")
            || filename.contains("/library/core/src/")
    })
}

pub(super) fn is_internal_allocation_frame(lookup: Option<&seismograph_rallocator::callers::AddressLookup>) -> bool {
    let Some(lookup) = lookup else {
        return false;
    };
    if lookup.symbol.as_deref().is_some_and(|symbol| {
        let symbol = symbol.trim_start_matches('<');
        symbol.starts_with("rallocator::")
            || symbol.starts_with("seismograph::")
            || symbol.starts_with("seismograph_rallocator::")
            || symbol.starts_with("std::")
            || symbol.starts_with("alloc::")
            || symbol.starts_with("core::")
    }) {
        return true;
    }
    lookup.filename.as_deref().is_some_and(|filename| {
        let filename = filename.replace('\\', "/").to_ascii_lowercase();
        filename.contains("/rallocator/")
            || filename.contains("/seismograph/")
            || filename.contains("/seismograph_rallocator/")
            || filename.contains("/library/std/src/")
            || filename.contains("/library/alloc/src/")
            || filename.contains("/library/core/src/")
    })
}

pub(super) fn format_hotspot_frame(address: u64, lookup: Option<&seismograph_rallocator::callers::AddressLookup>) -> String {
    let Some(lookup) = lookup else {
        return format!("0x{address:016x}");
    };
    let symbol = lookup.symbol.clone().unwrap_or_else(|| format!("0x{address:016x}"));
    let Some(filename) = &lookup.filename else {
        return symbol;
    };
    // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "The two-element char pattern is an unordered set of path separators, so reversing it matches the same positions.")]
    let filename = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    match lookup.line {
        Some(line) => format!("{symbol} ({filename}:{line})"),
        None => format!("{symbol} ({filename})"),
    }
}

#[cfg(test)]
#[path = "data_tests.rs"]
mod tests;

#[cfg(test)]
mod boundary_tests {
    use std::collections::HashMap;

    use seismograph::recorder::event::{Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
    use seismograph::recorder::thread::{ThreadId, ThreadLog};
    use seismograph::snapshot::DecodedSnapshot;
    use seismograph_rallocator::callers::{AddressLookup, AddressLookupFields};

    use super::{AllocationStackFilter, hotspot_stack, is_internal_allocation_frame, is_internal_primitive_frame, primitive_stack};

    fn event(thread_id: u64, sequence: u64) -> Event {
        Event {
            thread_id: ThreadId::new(thread_id),
            sequence: EventSequence::new(sequence),
            timestamp: EventTimestamp::from_ticks(sequence),
            kind: EventKind::MutexAccess,
            payload: EventPayload::Object(ObjectId::new(sequence)),
            call_stack: Vec::new(),
        }
    }

    #[test]
    fn capture_counts_and_monitor_thread_visibility_use_the_recorded_model() {
        let snapshot = super::super::snapshot::prepare(DecodedSnapshot {
            events: Events {
                total_events: 9,
                lost_events: 4,
                threads: vec![
                    ThreadLog {
                        thread_id: ThreadId::new(1),
                        total_events: 1,
                        name: "worker".into(),
                        ..ThreadLog::default()
                    },
                    ThreadLog {
                        thread_id: ThreadId::new(2),
                        total_events: 1,
                        name: "seismograph-monitor-reader".into(),
                        ..ThreadLog::default()
                    },
                    ThreadLog {
                        thread_id: ThreadId::new(3),
                        total_events: 1,
                        name: "worker-seismograph-monitor".into(),
                        ..ThreadLog::default()
                    },
                ],
                events: vec![event(1, 1), event(2, 2), event(3, 3)],
                ..Events::default()
            },
            ..DecodedSnapshot::default()
        })
        .unwrap();

        assert_eq!(snapshot.source_total_events(), 9);
        assert_eq!(snapshot.source_lost_events(), 4);
        assert_eq!(snapshot.visible_thread_count(), 2);
        assert!(snapshot.native_heaps().is_none());
        assert!(snapshot.mimalloc_heaps().is_none());

        let empty = super::super::snapshot::prepare(DecodedSnapshot::default()).unwrap();
        assert_eq!(empty.source_total_events(), 0);
        assert_eq!(empty.source_lost_events(), 0);
    }

    #[test]
    fn monitor_thread_filter_is_a_prefix_rule() {
        let visible = |name: &str| {
            super::super::snapshot::prepare(DecodedSnapshot {
                events: Events {
                    threads: vec![ThreadLog {
                        thread_id: ThreadId::new(1),
                        total_events: 1,
                        name: name.into(),
                        ..ThreadLog::default()
                    }],
                    events: vec![event(1, 1)],
                    ..Events::default()
                },
                ..DecodedSnapshot::default()
            })
            .unwrap()
            .visible_thread_count()
        };
        assert_eq!(visible("seismograph-monitor-reader"), 0);
        assert_eq!(visible("worker-seismograph-monitor"), 1);
    }

    fn lookup(address: u64, symbol: &str, filename: &str) -> AddressLookup {
        AddressLookup::from_fields(AddressLookupFields {
            address,
            symbol: Some(symbol.into()),
            filename: Some(filename.into()),
            line: Some(7),
            column: None,
        })
    }

    #[test]
    fn stack_filters_distinguish_internal_symbols_paths_and_all_frames() {
        let allocation_internal = lookup(1, "rallocator::allocate", "src/app.rs");
        let primitive_internal = lookup(2, "performables::mutex", "src/app.rs");
        let allocation_path = lookup(3, "app::allocate", r"C:\repo\rallocator\src\lib.rs");
        let primitive_path = lookup(4, "app::lock", "/repo/performables/src/lib.rs");
        let application = lookup(5, "app::work", "src/work.rs");
        let lookups = [
            &allocation_internal,
            &primitive_internal,
            &allocation_path,
            &primitive_path,
            &application,
        ]
        .into_iter()
        .map(|lookup| (lookup.address, lookup))
        .collect::<HashMap<_, _>>();

        assert!(is_internal_allocation_frame(Some(&allocation_internal)));
        assert!(is_internal_allocation_frame(Some(&allocation_path)));
        assert!(!is_internal_allocation_frame(Some(&application)));
        assert!(is_internal_primitive_frame(Some(&primitive_internal)));
        assert!(is_internal_primitive_frame(Some(&primitive_path)));
        assert!(!is_internal_primitive_frame(Some(&application)));

        assert_eq!(
            hotspot_stack(&[1, 5], &lookups, AllocationStackFilter::Application),
            ["app::work (work.rs:7)"]
        );
        assert_eq!(
            hotspot_stack(&[1], &lookups, AllocationStackFilter::Application),
            ["No application frames after filtering"]
        );
        assert_eq!(hotspot_stack(&[1, 5], &lookups, AllocationStackFilter::All).len(), 2);

        assert_eq!(
            primitive_stack(&[2, 5], &lookups, AllocationStackFilter::Application),
            ["app::work (work.rs:7)"]
        );
        assert_eq!(
            primitive_stack(&[2], &lookups, AllocationStackFilter::Application),
            ["No application frames after filtering"]
        );
        assert_eq!(primitive_stack(&[2, 5], &lookups, AllocationStackFilter::All).len(), 2);
    }
}
