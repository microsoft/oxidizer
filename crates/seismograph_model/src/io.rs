// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Paired I/O operations and resource summaries.
//!
//! Construction records each retained I/O event once. Finalization pairs all
//! events for one operation before it assigns that operation to the resource
//! from its last retained event. Resources own their operations directly.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use seismograph::Location;
use seismograph::recorder::event::{EventKind, EventPayload, EventSequence, EventTimestamp};
use seismograph::recorder::io::{BufferId, IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
use seismograph::recorder::thread::ThreadId;

use crate::build::{EventObservation, EventObserver};
use crate::capture::{CompactEvent, Storage};
use crate::{CallSite, Error, EventCollection, EventId, EventSummary, StackId};

/// Logical I/O operation family.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum OperationKind {
    /// A read operation.
    Read,
    /// A write operation.
    Write,
}

/// Summary of retained I/O data across all resources or within one resource.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Summary {
    events: u64,
    operations: u64,
    reads: u64,
    writes: u64,
    requested_bytes: u64,
    completed_bytes: u64,
    errors: u64,
    failures: u64,
}

/// Eager I/O domain for one capture.
#[derive(Debug)]
pub struct Model {
    summary: Summary,
    resources: Box<[Resource]>,
    resources_by_id: HashMap<IoResourceId, usize>,
    operations_by_id: HashMap<IoOperationId, (usize, usize)>,
}

/// One retained I/O resource with direct operation ownership.
#[derive(Debug)]
pub struct Resource {
    id: IoResourceId,
    kind: IoResourceKind,
    summary: Summary,
    events: EventCollection,
    operations: Box<[Operation]>,
    last_failure_event_id: Option<EventId>,
}

/// One source-order paired I/O operation.
#[derive(Debug)]
pub struct Operation {
    id: IoOperationId,
    kind: OperationKind,
    duration: Option<Duration>,
    events: EventCollection,
    last_event_id: EventId,
    last_failure_event_id: Option<EventId>,
    thread_id: ThreadId,
    outcome: IoOutcome,
    requested_bytes: u64,
    completed_bytes: u64,
    buffer_id: Option<BufferId>,
    buffer_len: u64,
    buffer_span_count: u32,
    resource_kind: IoResourceKind,
    resource_id: IoResourceId,
    timestamp: EventTimestamp,
    started_at: Option<EventTimestamp>,
    finished_at: Option<EventTimestamp>,
    call_site: CallSite,
}

pub(crate) struct Builder {
    event_indices: Vec<usize>,
}

#[derive(Default)]
struct ResourceBuilder {
    event_indices: Vec<usize>,
    kind: Option<IoResourceKind>,
    summary: Summary,
    last_failure: Option<FailureKey>,
}

struct OperationBuilder {
    event_indices: Vec<usize>,
    last_index: usize,
    kind: OperationKind,
    payload: IoEvent,
    started_at: Option<EventTimestamp>,
    finished_at: Option<EventTimestamp>,
    last_failure: Option<FailureKey>,
}

type FailureKey = (EventTimestamp, ThreadId, EventSequence, usize);

impl Summary {
    /// Returns operations owned by the summarized resources.
    ///
    /// Each operation belongs to the resource named by its last retained event.
    #[must_use]
    pub const fn operations(&self) -> u64 {
        self.operations
    }

    /// Returns retained I/O events.
    #[must_use]
    pub const fn events(&self) -> u64 {
        self.events
    }

    /// Returns retained read starts.
    #[must_use]
    pub const fn reads(&self) -> u64 {
        self.reads
    }

    /// Returns retained write starts.
    #[must_use]
    pub const fn writes(&self) -> u64 {
        self.writes
    }

    /// Returns requested bytes from starts, saturated at [`u64::MAX`].
    #[must_use]
    pub const fn requested_bytes(&self) -> u64 {
        self.requested_bytes
    }

    /// Returns completed bytes from finishes, saturated at [`u64::MAX`].
    #[must_use]
    pub const fn completed_bytes(&self) -> u64 {
        self.completed_bytes
    }

    /// Returns canceled or failed finishes.
    #[must_use]
    pub const fn errors(&self) -> u64 {
        self.errors
    }

    /// Returns finishes whose outcome is [`IoOutcome::Error`].
    #[must_use]
    pub const fn failures(&self) -> u64 {
        self.failures
    }
}

impl Model {
    /// Returns the capture-wide I/O summary.
    #[must_use]
    pub const fn summary(&self) -> &Summary {
        &self.summary
    }

    /// Returns resources in ascending identity order.
    #[must_use]
    pub fn resources(&self) -> &[Resource] {
        &self.resources
    }

    /// Returns a resource by identity.
    #[must_use]
    pub fn get(&self, id: IoResourceId) -> Option<&Resource> {
        self.resources_by_id.get(&id).and_then(|&index| self.resources.get(index))
    }

    /// Iterates all operations through their owning resources.
    pub fn operations(&self) -> impl Iterator<Item = &Operation> {
        self.resources.iter().flat_map(|resource| resource.operations.iter())
    }

    /// Returns an operation by identity.
    #[must_use]
    pub fn operation(&self, id: IoOperationId) -> Option<&Operation> {
        // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "operations_by_id is built only from indexes into the finalized resources and operations arrays, so a present map entry cannot contain an invalid resource index.")]
        let &(resource, operation) = self.operations_by_id.get(&id)?;
        // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "operations_by_id is built only from indexes into the finalized resources and operations arrays, so a present map entry cannot contain an invalid operation index.")]
        self.resources.get(resource)?.operations.get(operation)
    }
}

impl Resource {
    /// Returns the resource identity.
    #[must_use]
    pub const fn id(&self) -> IoResourceId {
        self.id
    }

    /// Returns the kind from the last retained event for this resource.
    #[must_use]
    pub const fn kind(&self) -> IoResourceKind {
        self.kind
    }

    /// Returns this resource's summary.
    #[must_use]
    pub const fn summary(&self) -> &Summary {
        &self.summary
    }

    /// Returns retained events that name this resource.
    #[must_use]
    pub const fn events(&self) -> &EventCollection {
        &self.events
    }

    /// Returns operations whose last event names this resource.
    #[must_use]
    pub fn operations(&self) -> &[Operation] {
        &self.operations
    }

    /// Returns the last retained failed finish for this resource.
    #[must_use]
    pub fn last_failure_event_id(&self) -> Option<EventId> {
        self.last_failure_event_id.clone()
    }
}

impl Operation {
    /// Returns the operation identity.
    #[must_use]
    pub const fn id(&self) -> IoOperationId {
        self.id
    }

    /// Returns the family selected by the last retained operation event.
    #[must_use]
    pub fn kind(&self) -> &OperationKind {
        &self.kind
    }

    /// Returns elapsed time between the last retained start and finish.
    ///
    /// Reversed timestamps return zero. A missing boundary or an unavailable
    /// timestamp clock returns `None`.
    #[must_use]
    pub const fn duration(&self) -> Option<Duration> {
        self.duration
    }

    /// Returns all retained events paired into this operation.
    #[must_use]
    pub const fn events(&self) -> &EventCollection {
        &self.events
    }

    /// Returns the last retained event.
    #[must_use]
    pub fn last_event_id(&self) -> EventId {
        self.last_event_id.clone()
    }

    /// Returns the last retained failed finish.
    #[must_use]
    pub fn last_failure_event_id(&self) -> Option<EventId> {
        self.last_failure_event_id.clone()
    }

    /// Returns the recorder thread from the last retained event.
    #[must_use]
    pub const fn thread_id(&self) -> ThreadId {
        self.thread_id
    }

    /// Returns the outcome from the last retained event.
    #[must_use]
    pub const fn outcome(&self) -> IoOutcome {
        self.outcome
    }

    /// Returns requested bytes from the last retained event.
    #[must_use]
    pub const fn requested_bytes(&self) -> u64 {
        self.requested_bytes
    }

    /// Returns completed bytes from the last retained event.
    #[must_use]
    pub const fn completed_bytes(&self) -> u64 {
        self.completed_bytes
    }

    /// Returns the optional buffer identity from the last retained event.
    #[must_use]
    pub const fn buffer_id(&self) -> Option<BufferId> {
        self.buffer_id
    }

    /// Returns the buffer length from the last retained event.
    #[must_use]
    pub const fn buffer_len(&self) -> u64 {
        self.buffer_len
    }

    /// Returns the buffer span count from the last retained event.
    #[must_use]
    pub const fn buffer_span_count(&self) -> u32 {
        self.buffer_span_count
    }

    /// Returns the resource kind from the last retained event.
    #[must_use]
    pub const fn resource_kind(&self) -> IoResourceKind {
        self.resource_kind
    }

    /// Returns the resource identity from the last retained event.
    #[must_use]
    pub const fn resource_id(&self) -> IoResourceId {
        self.resource_id
    }

    /// Returns the last retained start timestamp.
    #[must_use]
    pub const fn started_at(&self) -> Option<EventTimestamp> {
        self.started_at
    }

    /// Returns the last retained finish timestamp.
    #[must_use]
    pub const fn finished_at(&self) -> Option<EventTimestamp> {
        self.finished_at
    }

    /// Returns the timestamp from the last retained operation event.
    #[must_use]
    pub const fn timestamp(&self) -> EventTimestamp {
        self.timestamp
    }

    /// Returns the unified call-site identity from the last retained event.
    #[must_use]
    pub const fn call_site(&self) -> &CallSite {
        &self.call_site
    }

    /// Returns the stack from the last retained event.
    #[must_use]
    pub fn stack_id(&self) -> Option<StackId> {
        self.call_site.stack_id()
    }

    /// Returns the recorded source location from the last retained event, when captured.
    #[must_use]
    pub fn location(&self) -> Option<&Location> {
        self.call_site.location()
    }
}

impl Builder {
    pub(crate) const fn new() -> Self {
        Self { event_indices: Vec::new() }
    }

    pub(crate) fn finish(self, storage: &Arc<Storage>) -> Result<Model, Error> {
        let mut resources = BTreeMap::<IoResourceId, ResourceBuilder>::new();
        let mut operations = BTreeMap::<IoOperationId, OperationBuilder>::new();

        for index in self.event_indices {
            let event = &storage.events[index];
            let EventPayload::Io(payload) = event.payload else {
                return Err(Error::message("retained I/O event does not contain an I/O payload"));
            };
            // #[gamma::skip(try.propagate_to_unwrap, literal.str_to_empty, literal.str_to_xyzzy, tag = "unreachable", reason = "Builder::observe retains only EventKind values for which EventKind::is_io is true; those are exactly the four kinds accepted by operation_kind.")]
            let kind = operation_kind(event.kind).ok_or_else(|| Error::message("retained I/O event has an unsupported operation kind"))?;
            resources.entry(payload.resource_id).or_default().record(index, event, &payload);

            let operation = operations.entry(payload.operation_id).or_insert_with(|| OperationBuilder {
                event_indices: Vec::new(),
                last_index: index,
                kind: kind.clone(),
                payload,
                started_at: None,
                finished_at: None,
                last_failure: None,
            });
            operation.event_indices.push(index);
            operation.last_index = index;
            operation.kind = kind;
            operation.payload = payload;
            if is_start(event.kind) {
                operation.started_at = Some(event.timestamp);
            } else {
                operation.finished_at = Some(event.timestamp);
                if payload.outcome == IoOutcome::Error {
                    let failure = failure_key(index, event);
                    // #[gamma::skip(relational.gt_to_ge, tag = "equivalent", reason = "Failure keys include the unique source index, so two retained failure events can never have equal keys.")]
                    if operation.last_failure.is_none_or(|current| failure > current) {
                        operation.last_failure = Some(failure);
                    }
                }
            }
        }

        let mut operations_by_resource = BTreeMap::<IoResourceId, Vec<Operation>>::new();
        for (id, operation) in operations {
            let operation = operation.finish(id, storage);
            operations_by_resource.entry(operation.resource_id).or_default().push(operation);
        }

        let mut model_resources = Vec::with_capacity(resources.len());
        let mut resources_by_id = HashMap::with_capacity(resources.len());
        let mut operations_by_id = HashMap::new();
        for (id, mut resource) in resources {
            let operations = operations_by_resource.remove(&id).unwrap_or_default();
            resource.summary.operations = u64::try_from(operations.len()).unwrap_or(
                // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
                u64::MAX,
            );
            let events = event_collection(storage, resource.event_indices);
            let resource_index = model_resources.len();
            resources_by_id.insert(id, resource_index);
            for (operation_index, operation) in operations.iter().enumerate() {
                operations_by_id.insert(operation.id, (resource_index, operation_index));
            }
            model_resources.push(Resource {
                id,
                kind: resource.kind.expect("an I/O resource builder always contains an event"),
                summary: resource.summary,
                events,
                operations: operations.into_boxed_slice(),
                last_failure_event_id: resource.last_failure.map(|(_, _, _, index)| event_id(index)),
            });
        }

        let summary = model_resources.iter().fold(
            Summary {
                operations: u64::try_from(operations_by_id.len()).unwrap_or(
                    // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
                    u64::MAX,
                ),
                ..Summary::default()
            },
            |mut total, resource| {
                total.events = total.events.saturating_add(resource.summary.events);
                total.reads = total.reads.saturating_add(resource.summary.reads);
                total.writes = total.writes.saturating_add(resource.summary.writes);
                total.requested_bytes = total.requested_bytes.saturating_add(resource.summary.requested_bytes);
                total.completed_bytes = total.completed_bytes.saturating_add(resource.summary.completed_bytes);
                total.errors = total.errors.saturating_add(resource.summary.errors);
                total.failures = total.failures.saturating_add(resource.summary.failures);
                total
            },
        );
        Ok(Model {
            summary,
            resources: model_resources.into_boxed_slice(),
            resources_by_id,
            operations_by_id,
        })
    }
}

impl EventObserver for Builder {
    fn observe(&mut self, event: EventObservation) {
        if event.kind.is_io() {
            self.event_indices.push(event.index);
        }
    }
}

impl ResourceBuilder {
    fn record(&mut self, index: usize, event: &CompactEvent, payload: &IoEvent) {
        self.event_indices.push(index);
        self.kind = Some(payload.resource_kind);
        self.summary.events = self.summary.events.saturating_add(1);
        match event.kind {
            EventKind::IoReadStarted => {
                self.summary.reads = self.summary.reads.saturating_add(1);
                self.summary.requested_bytes = self.summary.requested_bytes.saturating_add(payload.requested_bytes);
            }
            EventKind::IoWriteStarted => {
                self.summary.writes = self.summary.writes.saturating_add(1);
                self.summary.requested_bytes = self.summary.requested_bytes.saturating_add(payload.requested_bytes);
            }
            EventKind::IoReadFinished | EventKind::IoWriteFinished => {
                self.summary.completed_bytes = self.summary.completed_bytes.saturating_add(payload.completed_bytes);
                if matches!(payload.outcome, IoOutcome::Canceled | IoOutcome::Error) {
                    self.summary.errors = self.summary.errors.saturating_add(1);
                }
                if payload.outcome == IoOutcome::Error {
                    self.summary.failures = self.summary.failures.saturating_add(1);
                    let failure = failure_key(index, event);
                    // #[gamma::skip(relational.gt_to_ge, tag = "equivalent", reason = "Failure keys include the unique source index, so two retained failure events can never have equal keys.")]
                    if self.last_failure.is_none_or(|current| failure > current) {
                        self.last_failure = Some(failure);
                    }
                }
            }
            _ => {}
        }
    }
}

impl OperationBuilder {
    fn finish(self, id: IoOperationId, storage: &Arc<Storage>) -> Operation {
        let last = &storage.events[self.last_index];
        let duration =
            self.started_at
                .zip(self.finished_at)
                .zip(storage.clock.ticks_per_second())
                .map(|((start, finish), ticks_per_second)| {
                    crate::build::ticks_to_duration(finish.ticks().saturating_sub(start.ticks()), ticks_per_second)
                });
        Operation {
            id,
            kind: self.kind,
            duration,
            events: event_collection(storage, self.event_indices),
            last_event_id: event_id(self.last_index),
            last_failure_event_id: self.last_failure.map(|(_, _, _, index)| event_id(index)),
            thread_id: last.thread_id,
            outcome: self.payload.outcome,
            requested_bytes: self.payload.requested_bytes,
            completed_bytes: self.payload.completed_bytes,
            buffer_id: self.payload.buffer_id,
            buffer_len: self.payload.buffer_len,
            buffer_span_count: self.payload.buffer_span_count,
            resource_kind: self.payload.resource_kind,
            resource_id: self.payload.resource_id,
            timestamp: last.timestamp,
            started_at: self.started_at,
            finished_at: self.finished_at,
            call_site: last.call_site.clone(),
        }
    }
}

fn event_collection(storage: &Arc<Storage>, indices: Vec<usize>) -> EventCollection {
    let event_count = u64::try_from(indices.len()).unwrap_or(
        // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
        u64::MAX,
    );
    EventCollection::new(
        Arc::clone(storage),
        indices,
        EventSummary {
            reported: None,
            retained: event_count,
            lost: None,
            selected: event_count,
        },
    )
}

fn operation_kind(kind: EventKind) -> Option<OperationKind> {
    match kind {
        EventKind::IoReadStarted | EventKind::IoReadFinished => Some(OperationKind::Read),
        EventKind::IoWriteStarted | EventKind::IoWriteFinished => Some(OperationKind::Write),
        _ => None,
    }
}

fn is_start(kind: EventKind) -> bool {
    matches!(kind, EventKind::IoReadStarted | EventKind::IoWriteStarted)
}

fn failure_key(index: usize, event: &CompactEvent) -> FailureKey {
    (event.timestamp, event.thread_id, event.sequence, index)
}

fn event_id(index: usize) -> EventId {
    EventId::from_index(index).expect("I/O source positions were validated while capture storage was built")
}

#[cfg(test)]
mod tests {
    use seismograph::recorder::event::{EventKind, EventPayload, EventSequence, EventTimestamp, ObjectId};
    use seismograph::recorder::io::{IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
    use seismograph::recorder::thread::ThreadId;

    use super::{CompactEvent, ResourceBuilder, operation_kind};

    #[test]
    fn unsupported_io_kinds_do_not_change_operation_counts() {
        let payload = IoEvent::new(
            IoOperationId::from_raw(1).unwrap(),
            IoResourceId::from_raw(1).unwrap(),
            IoResourceKind::Other,
            IoOutcome::Pending,
        )
        .requested_bytes(10)
        .buffer_len(10)
        .buffer_span_count(1);
        let event = CompactEvent {
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(1),
            timestamp: EventTimestamp::from_ticks(1),
            instant: None,
            kind: EventKind::CacheHit,
            payload: EventPayload::Object(ObjectId::new(1)),
            call_site: crate::CallSite::unknown(),
        };
        let mut resource = ResourceBuilder::default();
        resource.record(0, &event, &payload);
        assert_eq!(resource.summary.events(), 1);
        assert_eq!((resource.summary.reads(), resource.summary.writes()), (0, 0));
        assert_eq!(operation_kind(EventKind::CacheHit), None);
    }
}
