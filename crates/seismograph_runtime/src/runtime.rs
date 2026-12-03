// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime registration, lifecycle events, and snapshot collection.

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::panic::Location;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use seismograph::recorder::event::{BacktraceCapture, EventClass, EventKind, EventTimestamp, Record};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId, TypeDescriptorId};
use seismograph::recorder::{is_enabled, without_recording};

use crate::snapshot::{Runtime as RuntimeSnapshot, RuntimeState, Snapshot, TaskLocation};
use crate::{TaskIdentity, asynchronous, blocking, snapshot};

static NEXT_RUNTIME_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_TASK_ID: AtomicU64 = AtomicU64::new(1);
static REGISTRY: Mutex<Vec<Arc<RuntimeControl>>> = Mutex::new(Vec::new());
static TASK_LOCATIONS: RwLock<BTreeMap<TypeDescriptorId, &'static Location<'static>>> = RwLock::new(BTreeMap::new());
static SOURCE: seismograph::snapshot::Source = seismograph::snapshot::Source::new(
    snapshot::source::ID,
    snapshot::source::NAME,
    snapshot::source::SCHEMA_VERSION,
    capture_source,
);

/// Body size and parent attached to a task spawn event.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TaskProperties {
    pub(crate) body_size: usize,
    pub(crate) parent: Option<TaskId>,
}

impl TaskProperties {
    /// Creates empty task properties.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            body_size: 0,
            parent: None,
        }
    }

    /// Sets the inline task body size in bytes.
    #[must_use]
    pub fn body_size(mut self, body_size: usize) -> Self {
        self.body_size = body_size;
        self
    }

    /// Sets the parent task.
    #[must_use]
    pub fn parent(mut self, parent: TaskId) -> Self {
        self.parent = Some(parent);
        self
    }
}

/// Builds one runtime diagnostics registration.
#[derive(Clone, Debug)]
pub struct RuntimeBuilder {
    name: String,
    lifecycle_backtraces: BacktraceCapture,
    registered: bool,
}

impl RuntimeBuilder {
    /// Creates a runtime builder.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            lifecycle_backtraces: BacktraceCapture::Configured,
            registered: true,
        }
    }

    /// Selects the lifecycle and task backtrace policy.
    #[must_use]
    pub const fn lifecycle_backtraces(mut self, capture: BacktraceCapture) -> Self {
        self.lifecycle_backtraces = capture;
        self
    }

    /// Registers and returns the runtime.
    ///
    /// # Panics
    ///
    /// Panics if process runtime identities are exhausted.
    #[must_use]
    pub fn build(self) -> Runtime {
        Runtime {
            owner: Arc::new(RuntimeOwner {
                handle: build_runtime(self),
            }),
        }
    }
}

/// Runtime diagnostics registration and task lifecycle entry point.
#[derive(Clone, Debug)]
pub struct Runtime {
    owner: Arc<RuntimeOwner>,
}

#[derive(Debug)]
struct RuntimeOwner {
    handle: RuntimeHandle,
}

impl Runtime {
    /// Creates a runtime builder.
    #[must_use]
    pub fn builder(name: impl Into<String>) -> RuntimeBuilder {
        RuntimeBuilder::new(name)
    }

    /// Creates an inactive runtime diagnostics handle.
    ///
    /// The handle does not register a snapshot source or emit lifecycle events.
    /// Task creation returns `None`.
    #[must_use]
    pub fn disabled(name: impl Into<String>) -> Self {
        let mut builder = RuntimeBuilder::new(name);
        builder.registered = false;
        builder.build()
    }

    /// Returns the process-monotonic runtime identity.
    #[must_use]
    pub fn id(&self) -> RuntimeId {
        self.owner.handle.id()
    }

    /// Returns whether runtime-task events are currently enabled.
    #[must_use]
    pub fn is_recording(&self) -> bool {
        self.is_registered() && is_enabled(EventClass::RuntimeTask)
    }

    /// Creates an asynchronous task lifecycle handle.
    #[must_use]
    pub fn async_task(&self, identity: TaskIdentity) -> Option<asynchronous::Task> {
        if !self.is_recording() {
            return None;
        }
        let task = asynchronous::Task::new(self.id(), self.lifecycle_backtraces(), identity);
        self.register_task_identity(identity);
        Some(task)
    }

    /// Creates a blocking task lifecycle handle.
    #[must_use]
    pub fn blocking_task(&self, identity: TaskIdentity) -> Option<blocking::Task> {
        if !self.is_recording() {
            return None;
        }
        let task = blocking::Task::new(self.id(), self.lifecycle_backtraces(), identity);
        self.register_task_identity(identity);
        Some(task)
    }

    pub(crate) fn register_task_identity(&self, identity: TaskIdentity) {
        if self.is_registered() {
            self.owner.handle.register_task_identity(identity);
        }
    }

    pub(crate) fn lifecycle_backtraces(&self) -> BacktraceCapture {
        self.owner.handle.control.lifecycle_backtraces
    }

    pub(crate) fn is_registered(&self) -> bool {
        self.owner.handle.control.registered
    }

    /// Captures the runtime and its task spawn locations.
    #[must_use]
    pub fn capture(&self) -> RuntimeSnapshot {
        self.owner.handle.capture()
    }

    /// Records that the current thread started runtime work.
    pub fn thread_started(&self) {
        self.owner.handle.thread_event(EventKind::WorkerStarted);
    }

    /// Records that the current thread stopped runtime work.
    pub fn thread_stopped(&self) {
        self.owner.handle.thread_event(EventKind::WorkerStopped);
    }

    /// Records that the current runtime thread entered a parked state.
    pub fn thread_parked(&self) {
        self.owner.handle.thread_event(EventKind::WorkerParked);
    }

    /// Records that the current runtime thread left a parked state.
    pub fn thread_unparked(&self) {
        self.owner.handle.thread_event(EventKind::WorkerUnparked);
    }

    /// Marks the runtime as stopping.
    pub fn stopping(&self) {
        self.owner.handle.stopping();
    }

    /// Stops the runtime.
    pub fn stop(&self) {
        self.owner.handle.stopped();
    }
}

impl Drop for RuntimeOwner {
    fn drop(&mut self) {
        self.handle.stopped();
    }
}

#[derive(Clone, Debug)]
struct RuntimeHandle {
    control: Arc<RuntimeControl>,
}

impl RuntimeHandle {
    fn id(&self) -> RuntimeId {
        self.control.id
    }

    fn register_task_identity(&self, identity: TaskIdentity) {
        without_recording(|| {
            register_task_location(&TASK_LOCATIONS, identity);
            register_task_location(&self.control.task_locations, identity);
        });
    }

    fn capture(&self) -> RuntimeSnapshot {
        without_recording(|| snapshot_runtime(&self.control))
    }

    fn thread_event(&self, kind: EventKind) {
        record_with(&self.control, EventTimestamp::now, kind, 0, 0, 0, 0, BacktraceCapture::Never);
    }

    fn stopping(&self) {
        stopping_with(&self.control.state, || {
            record_with(
                &self.control,
                EventTimestamp::now,
                EventKind::RuntimeStopping,
                0,
                0,
                0,
                0,
                self.control.lifecycle_backtraces,
            );
        });
    }

    fn stopped(&self) {
        let at = EventTimestamp::now();
        if !self.retire_at(at) {
            return;
        }
        record_with(
            &self.control,
            || at,
            EventKind::RuntimeStopped,
            0,
            0,
            0,
            0,
            self.control.lifecycle_backtraces,
        );
        lock(&REGISTRY).retain(|runtime| !Arc::ptr_eq(runtime, &self.control));
    }

    fn retire_at(&self, retired_at: EventTimestamp) -> bool {
        if self
            .control
            .retired_at
            .compare_exchange(0, retired_at.ticks().max(1), Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }
        self.control.state.store(RuntimeState::Stopped.wire_value(), Ordering::Release);
        true
    }
}

pub(crate) fn allocate_task_id() -> TaskId {
    TaskId::from_raw(next_id(&NEXT_TASK_ID).get()).expect("task identity counters start at one")
}

fn build_runtime(metadata: RuntimeBuilder) -> RuntimeHandle {
    let control = without_recording(|| {
        if metadata.registered {
            seismograph::snapshot::register_source(&SOURCE);
        }
        let control = Arc::new(RuntimeControl {
            id: RuntimeId::from_raw(next_id(&NEXT_RUNTIME_ID).get()).expect("runtime identity counters start at one"),
            name: metadata.name,
            lifecycle_backtraces: metadata.lifecycle_backtraces,
            created_at: EventTimestamp::now(),
            retired_at: AtomicU64::new(0),
            state: AtomicU8::new(RuntimeState::Running.wire_value()),
            task_locations: RwLock::new(BTreeMap::new()),
            registered: metadata.registered,
        });
        if control.registered {
            lock(&REGISTRY).push(Arc::clone(&control));
        }
        control
    });
    if control.registered {
        record_with(
            &control,
            || control.created_at,
            EventKind::RuntimeCreated,
            0,
            0,
            0,
            0,
            control.lifecycle_backtraces,
        );
    }
    RuntimeHandle { control }
}

#[derive(Debug)]
struct RuntimeControl {
    id: RuntimeId,
    name: String,
    lifecycle_backtraces: BacktraceCapture,
    created_at: EventTimestamp,
    retired_at: AtomicU64,
    state: AtomicU8,
    task_locations: RwLock<BTreeMap<TypeDescriptorId, &'static Location<'static>>>,
    registered: bool,
}

fn snapshot_runtime(runtime: &Arc<RuntimeControl>) -> RuntimeSnapshot {
    let state = RuntimeState::from_wire_value(runtime.state.load(Ordering::Acquire)).expect("runtime state stores enum values");
    RuntimeSnapshot {
        id: runtime.id,
        name: runtime.name.clone(),
        lifecycle_backtraces: runtime.lifecycle_backtraces,
        state,
        created_at: runtime.created_at,
        retired_at: (state == RuntimeState::Stopped).then(|| EventTimestamp::from_ticks(runtime.retired_at.load(Ordering::Acquire))),
        task_locations: read(&runtime.task_locations)
            .iter()
            .map(|(type_descriptor, location)| TaskLocation {
                type_descriptor: *type_descriptor,
                file: location.file().into(),
                line: location.line(),
                column: location.column(),
            })
            .collect(),
    }
}

fn capture_source(_context: seismograph::snapshot::SnapshotContext<'_>) -> Result<seismograph::snapshot::SourceData, seismograph::Error> {
    let runtimes = lock(&REGISTRY).clone();
    let snapshot = Snapshot {
        runtimes: runtimes.iter().map(snapshot_runtime).collect(),
        task_locations: read(&TASK_LOCATIONS)
            .iter()
            .map(|(type_descriptor, location)| TaskLocation {
                type_descriptor: *type_descriptor,
                file: location.file().into(),
                line: location.line(),
                column: location.column(),
            })
            .collect(),
    };
    encode_source_with(
        &snapshot,
        snapshot::encoded_len,
        seismograph::snapshot::SourceData::zeroed,
        snapshot::encode,
    )
}

fn encode_source_with(
    snapshot: &Snapshot,
    length: impl FnOnce(&Snapshot) -> Option<usize>,
    allocate: impl FnOnce(usize) -> Result<seismograph::snapshot::SourceData, seismograph::Error>,
    encode: impl FnOnce(&Snapshot, &mut [u8]) -> Result<(), ()>,
) -> Result<seismograph::snapshot::SourceData, seismograph::Error> {
    let len = length(snapshot).ok_or_else(|| seismograph::Error::new("runtime source payload length overflow"))?;
    let mut data = allocate(len)?;
    encode(snapshot, data.as_mut_bytes()).map_err(|()| seismograph::Error::new("runtime source payload encoding failed"))?;
    Ok(data)
}

#[inline]
#[expect(
    clippy::too_many_arguments,
    reason = "runtime events have a fixed identity, timestamp, and numeric payload"
)]
fn record_with(
    control: &RuntimeControl,
    timestamp: impl FnOnce() -> EventTimestamp,
    kind: EventKind,
    subject: u64,
    related: u64,
    value_0: u64,
    value_1: u64,
    backtrace: BacktraceCapture,
) {
    if !control.registered {
        return;
    }
    seismograph::record(EventClass::RuntimeTask, || {
        Some(Record::runtime(
            timestamp(),
            kind,
            RuntimeEvent {
                runtime_id: control.id,
                type_id: None,
                subject_id: subject,
                related_id: related,
                value_0,
                value_1,
            },
            backtrace,
        ))
    });
}

fn next_id(counter: &AtomicU64) -> NonZeroU64 {
    let value = counter
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| value.checked_add(1))
        .expect("a process cannot exhaust u64 telemetry identities");
    NonZeroU64::new(value).expect("identity counters start at one")
}

fn stopping_with(state: &AtomicU8, record: impl FnOnce()) {
    if state
        .compare_exchange(
            RuntimeState::Running.wire_value(),
            RuntimeState::Stopping.wire_value(),
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_ok()
    {
        record();
    }
}

pub(crate) fn duration_nanos(end: EventTimestamp, start: EventTimestamp) -> u64 {
    end.ticks().saturating_sub(start.ticks())
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().expect("diagnostic state is never locked across user callbacks")
}

fn read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().expect("diagnostic state is never locked across user callbacks")
}

fn register_task_location(locations: &RwLock<BTreeMap<TypeDescriptorId, &'static Location<'static>>>, identity: TaskIdentity) {
    if read(locations).contains_key(&identity.descriptor()) {
        return;
    }
    locations
        .write()
        .expect("diagnostic state is never locked across user callbacks")
        .entry(identity.descriptor())
        .or_insert_with(|| identity.location());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_nanos_saturates_backwards_time() {
        for (finished, started, expected) in [(0, 0, 0), (0, u64::MAX, 0), (u64::MAX, 0, u64::MAX)] {
            assert_eq!(
                duration_nanos(EventTimestamp::from_ticks(finished), EventTimestamp::from_ticks(started)),
                expected
            );
        }
    }

    #[test]
    fn stopping_records_once() {
        let state = AtomicU8::new(RuntimeState::Running.wire_value());
        let recorded = std::cell::Cell::new(0);
        stopping_with(&state, || recorded.set(recorded.get() + 1));
        stopping_with(&state, || recorded.set(recorded.get() + 1));
        assert_eq!(recorded.get(), 1);
    }

    #[test]
    fn disabled_runtime_creates_no_task_handles() {
        let runtime = Runtime::disabled("disabled-tasks");
        let identity = TaskIdentity::from_location(Location::caller());

        assert!(runtime.async_task(identity).is_none());
        assert!(runtime.blocking_task(identity).is_none());
    }
}
