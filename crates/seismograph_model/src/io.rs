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

use seismograph::recorder::event::{EventKind, EventPayload, EventTimestamp};
use seismograph::recorder::io::{BufferId, IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
use seismograph::recorder::thread::ThreadId;

use crate::build::{EventObservation, EventObserver};
use crate::capture::Storage;
use crate::{Error, EventCollection, EventId, EventSummary, StackId};

/// Logical I/O operation family.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum OperationKind {
    /// A read operation.
    Read,
    /// A write operation.
    Write,
}

/// Summary of all retained I/O data.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Summary {
    resources: u64,
    operations: u64,
    events: u64,
    reads: u64,
    writes: u64,
    requested_bytes: u64,
    completed_bytes: u64,
    errors: u64,
    failures: u64,
}

/// Summary of one I/O resource.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ResourceSummary {
    events: u64,
    operations: u64,
    reads: u64,
    writes: u64,
    requested_bytes: u64,
    completed_bytes: u64,
    errors: u64,
    failures: u64,
}

/// Summary of one paired I/O operation.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OperationSummary {
    events: u64,
    duration: Option<Duration>,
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
    summary: ResourceSummary,
    events: EventCollection,
    operations: Box<[Operation]>,
    last_failure_event_id: Option<EventId>,
}

/// One source-order paired I/O operation.
#[derive(Debug)]
pub struct Operation {
    id: IoOperationId,
    kind: OperationKind,
    summary: OperationSummary,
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
    started_at: Option<EventTimestamp>,
    finished_at: Option<EventTimestamp>,
    stack_id: Option<StackId>,
}

pub(crate) struct Builder {
    event_indices: Vec<usize>,
}

#[derive(Default)]
struct ResourceBuilder {
    event_indices: Vec<usize>,
    kind: Option<IoResourceKind>,
    summary: ResourceSummary,
    last_failure_index: Option<usize>,
}

struct OperationBuilder {
    event_indices: Vec<usize>,
    last_index: usize,
    kind: OperationKind,
    payload: IoEvent,
    started_at: Option<EventTimestamp>,
    finished_at: Option<EventTimestamp>,
    last_failure_index: Option<usize>,
}

impl Summary {
    /// Returns retained I/O resources.
    #[must_use]
    pub const fn resources(&self) -> u64 {
        self.resources
    }

    /// Returns paired I/O operations.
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

impl ResourceSummary {
    /// Returns retained events for this resource.
    #[must_use]
    pub const fn events(&self) -> u64 {
        self.events
    }

    /// Returns operations whose last event identifies this resource.
    #[must_use]
    pub const fn operations(&self) -> u64 {
        self.operations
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

impl OperationSummary {
    /// Returns retained events paired into this operation.
    #[must_use]
    pub const fn events(&self) -> u64 {
        self.events
    }

    /// Returns elapsed time between the last retained start and finish.
    ///
    /// Reversed timestamps return zero. A missing boundary or an unavailable
    /// timestamp clock returns `None`.
    #[must_use]
    pub const fn duration(&self) -> Option<Duration> {
        self.duration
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
    #[must_use]
    pub fn operations(&self) -> impl Iterator<Item = &Operation> {
        self.resources.iter().flat_map(|resource| resource.operations.iter())
    }

    /// Returns an operation by identity.
    #[must_use]
    pub fn operation(&self, id: IoOperationId) -> Option<&Operation> {
        let &(resource, operation) = self.operations_by_id.get(&id)?;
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
    pub const fn summary(&self) -> &ResourceSummary {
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

    /// Returns this operation's summary.
    #[must_use]
    pub const fn summary(&self) -> &OperationSummary {
        &self.summary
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

    /// Returns the last finish, last start, or zero timestamp.
    #[must_use]
    pub fn timestamp(&self) -> EventTimestamp {
        self.finished_at
            .or(self.started_at)
            .unwrap_or_else(|| EventTimestamp::from_ticks(0))
    }

    /// Returns the stack from the last retained event.
    #[must_use]
    pub fn stack_id(&self) -> Option<StackId> {
        self.stack_id.clone()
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
            let kind = operation_kind(event.kind).ok_or_else(|| Error::message("retained I/O event has an unsupported operation kind"))?;
            let resource = resources.entry(payload.resource_id).or_default();
            resource.event_indices.push(index);
            resource.kind = Some(payload.resource_kind);
            resource.summary.events = resource.summary.events.saturating_add(1);
            match event.kind {
                EventKind::IoReadStarted => {
                    resource.summary.reads = resource.summary.reads.saturating_add(1);
                    resource.summary.requested_bytes = resource.summary.requested_bytes.saturating_add(payload.requested_bytes);
                }
                EventKind::IoWriteStarted => {
                    resource.summary.writes = resource.summary.writes.saturating_add(1);
                    resource.summary.requested_bytes = resource.summary.requested_bytes.saturating_add(payload.requested_bytes);
                }
                EventKind::IoReadFinished | EventKind::IoWriteFinished => {
                    resource.summary.completed_bytes = resource.summary.completed_bytes.saturating_add(payload.completed_bytes);
                    if matches!(payload.outcome, IoOutcome::Canceled | IoOutcome::Error) {
                        resource.summary.errors = resource.summary.errors.saturating_add(1);
                    }
                    if payload.outcome == IoOutcome::Error {
                        resource.summary.failures = resource.summary.failures.saturating_add(1);
                        resource.last_failure_index = Some(index);
                    }
                }
                _ => {}
            }

            let operation = operations.entry(payload.operation_id).or_insert_with(|| OperationBuilder {
                event_indices: Vec::new(),
                last_index: index,
                kind: kind.clone(),
                payload,
                started_at: None,
                finished_at: None,
                last_failure_index: None,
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
                    operation.last_failure_index = Some(index);
                }
            }
        }

        let mut operations_by_resource = BTreeMap::<IoResourceId, Vec<Operation>>::new();
        for (id, operation) in operations {
            let last = &storage.events[operation.last_index];
            let duration = operation
                .started_at
                .zip(operation.finished_at)
                .zip(storage.clock.ticks_per_second())
                .map(|((start, finish), ticks_per_second)| {
                    crate::build::ticks_to_duration(finish.ticks().saturating_sub(start.ticks()), ticks_per_second)
                });
            let event_count = u64::try_from(operation.event_indices.len()).unwrap_or(u64::MAX);
            let events = EventCollection::new(
                Arc::clone(storage),
                operation.event_indices,
                EventSummary {
                    reported: None,
                    retained: event_count,
                    lost: None,
                    selected: event_count,
                },
            );
            operations_by_resource
                .entry(operation.payload.resource_id)
                .or_default()
                .push(Operation {
                    id,
                    kind: operation.kind,
                    summary: OperationSummary {
                        events: event_count,
                        duration,
                    },
                    events,
                    last_event_id: event_id(operation.last_index),
                    last_failure_event_id: operation.last_failure_index.map(event_id),
                    thread_id: last.thread_id,
                    outcome: operation.payload.outcome,
                    requested_bytes: operation.payload.requested_bytes,
                    completed_bytes: operation.payload.completed_bytes,
                    buffer_id: operation.payload.buffer_id,
                    buffer_len: operation.payload.buffer_len,
                    buffer_span_count: operation.payload.buffer_span_count,
                    resource_kind: operation.payload.resource_kind,
                    resource_id: operation.payload.resource_id,
                    started_at: operation.started_at,
                    finished_at: operation.finished_at,
                    stack_id: last.stack.clone(),
                });
        }

        let mut model_resources = Vec::with_capacity(resources.len());
        let mut resources_by_id = HashMap::with_capacity(resources.len());
        let mut operations_by_id = HashMap::new();
        for (id, mut resource) in resources {
            let operations = operations_by_resource.remove(&id).unwrap_or_default();
            resource.summary.operations = u64::try_from(operations.len()).unwrap_or(u64::MAX);
            let event_count = u64::try_from(resource.event_indices.len()).unwrap_or(u64::MAX);
            let events = EventCollection::new(
                Arc::clone(storage),
                resource.event_indices,
                EventSummary {
                    reported: None,
                    retained: event_count,
                    lost: None,
                    selected: event_count,
                },
            );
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
                last_failure_event_id: resource.last_failure_index.map(event_id),
            });
        }

        let summary = model_resources.iter().fold(
            Summary {
                resources: u64::try_from(model_resources.len()).unwrap_or(u64::MAX),
                operations: u64::try_from(operations_by_id.len()).unwrap_or(u64::MAX),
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

fn event_id(index: usize) -> EventId {
    EventId::from_index(index).expect("I/O source positions were validated while capture storage was built")
}
