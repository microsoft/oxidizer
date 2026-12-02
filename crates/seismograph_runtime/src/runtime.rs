// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime registration, lifecycle events, and snapshot collection.

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::panic::Location;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use seismograph::recorder::event::{BacktraceCapture, EventClass, EventKind, EventTimestamp, Record};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId, TypeDescriptorId, WorkerId};
use seismograph::recorder::without_recording;

use crate::snapshot::{Runtime as RuntimeSnapshot, RuntimeState, Snapshot, TaskLocation, Worker, WorkerState};
use crate::{TaskIdentity, WorkerMetadata, WorkerOrigin, WorkerRole, asynchronous, blocking, snapshot, worker};

static NEXT_RUNTIME_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_WORKER_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_TASK_ID: AtomicU64 = AtomicU64::new(1);
static REGISTRY: Mutex<Vec<Arc<RuntimeControl>>> = Mutex::new(Vec::new());
static TASK_LOCATIONS: RwLock<BTreeMap<TypeDescriptorId, &'static Location<'static>>> = RwLock::new(BTreeMap::new());
static SOURCE: seismograph::snapshot::Source = seismograph::snapshot::Source::new(
    snapshot::source::ID,
    snapshot::source::NAME,
    snapshot::source::SCHEMA_VERSION,
    capture_source,
);

/// Body size, origin, and parent attached to a task spawn event.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TaskProperties {
    pub(crate) body_size: usize,
    pub(crate) origin: Option<WorkerOrigin>,
    pub(crate) parent: Option<TaskId>,
}

impl TaskProperties {
    /// Creates empty task properties.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            body_size: 0,
            origin: None,
            parent: None,
        }
    }

    /// Sets the inline task body size in bytes.
    #[must_use]
    pub fn body_size(mut self, body_size: usize) -> Self {
        self.body_size = body_size;
        self
    }

    /// Sets the worker that created the task.
    #[must_use]
    pub fn origin(mut self, origin: WorkerOrigin) -> Self {
        self.origin = Some(origin);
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
    configured_workers: u32,
    lifecycle_backtraces: BacktraceCapture,
    registered: bool,
}

impl RuntimeBuilder {
    /// Creates a runtime builder with no configured workers.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            configured_workers: 0,
            lifecycle_backtraces: BacktraceCapture::Configured,
            registered: true,
        }
    }

    /// Sets the number of workers requested by runtime configuration.
    #[must_use]
    pub const fn configured_workers(mut self, configured_workers: u32) -> Self {
        self.configured_workers = configured_workers;
        self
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
pub(crate) struct RuntimeOwner {
    pub(crate) handle: RuntimeHandle,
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
    /// Task creation returns `None`, and workers report that recording is off.
    /// Use this when an integration must keep one runtime handle in both its
    /// enabled and disabled configurations.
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

    /// Creates an asynchronous worker on the current thread.
    ///
    /// # Panics
    ///
    /// Panics if metadata uses [`WorkerRole::Blocking`] or the runtime stopped.
    #[must_use]
    pub fn async_worker(&self, metadata: WorkerMetadata) -> asynchronous::Worker {
        assert_ne!(
            metadata.role,
            WorkerRole::Blocking,
            "an asynchronous worker cannot use the blocking role"
        );
        asynchronous::Worker::new(self.clone(), self.owner.handle.register_worker(metadata))
    }

    /// Creates a blocking worker on the current thread.
    ///
    /// # Panics
    ///
    /// Panics if metadata does not use [`WorkerRole::Blocking`] or the runtime stopped.
    #[must_use]
    pub fn blocking_worker(&self, metadata: WorkerMetadata) -> blocking::Worker {
        assert_eq!(metadata.role, WorkerRole::Blocking, "a blocking worker requires the blocking role");
        blocking::Worker::new(self.clone(), self.owner.handle.register_worker(metadata))
    }

    /// Creates an asynchronous task handle before queue insertion.
    ///
    /// Calls `properties` only when runtime task recording is enabled.
    #[must_use]
    // #[gamma::skip(cond.always_true, tag = "global-recorder", reason = "Distinguishing these recorder or live-clock mutations requires serial process-global observation; snapshot and lifecycle tests cover the stable public state.")]
    pub fn async_task(&self, identity: TaskIdentity, properties: impl FnOnce() -> TaskProperties) -> Option<asynchronous::TaskHandle> {
        if !self.owner.handle.control.registered {
            return None;
        }
        let task = asynchronous::TaskHandle::new(self.id(), self.owner.handle.control.lifecycle_backtraces, identity, properties);
        if task.is_some() {
            self.register_task_identity(identity);
        }
        task
    }

    /// Creates a blocking task handle before queue insertion.
    ///
    /// Calls `properties` only when runtime task recording is enabled.
    #[must_use]
    // #[gamma::skip(cond.always_true, tag = "global-recorder", reason = "Distinguishing these recorder or live-clock mutations requires serial process-global observation; snapshot and lifecycle tests cover the stable public state.")]
    pub fn blocking_task(&self, identity: TaskIdentity, properties: impl FnOnce() -> TaskProperties) -> Option<blocking::TaskHandle> {
        if !self.owner.handle.control.registered {
            return None;
        }
        let task = blocking::TaskHandle::new(self.id(), self.owner.handle.control.lifecycle_backtraces, identity, properties);
        if task.is_some() {
            self.register_task_identity(identity);
        }
        task
    }

    pub(crate) fn register_task_identity(&self, identity: TaskIdentity) {
        if !self.owner.handle.control.registered {
            return;
        }
        self.owner.handle.register_task_identity(identity);
    }

    pub(crate) fn lifecycle_backtraces(&self) -> BacktraceCapture {
        self.owner.handle.control.lifecycle_backtraces
    }

    pub(crate) fn is_registered(&self) -> bool {
        self.owner.handle.control.registered
    }

    /// Captures the runtime, its registered workers, and task spawn locations.
    #[must_use]
    pub fn capture(&self) -> RuntimeSnapshot {
        self.owner.handle.capture()
    }

    /// Marks the runtime as stopping.
    pub fn stopping(&self) {
        self.owner.handle.stopping();
    }

    /// Stops the runtime and retires its workers.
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
pub(crate) struct RuntimeHandle {
    pub(crate) control: Arc<RuntimeControl>,
}

impl RuntimeHandle {
    pub(crate) fn id(&self) -> RuntimeId {
        self.control.id
    }

    fn register_task_identity(&self, identity: TaskIdentity) {
        without_recording(|| {
            register_task_location(&TASK_LOCATIONS, identity);
            register_task_location(&self.control.task_locations, identity);
        });
    }

    #[expect(
        clippy::panic,
        reason = "registering a worker after runtime retirement violates the documented caller contract"
    )]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "worker registration consumes the metadata supplied for that new worker"
    )]
    // #[gamma::skip(call.replace_with_default, expr.decrement, expr.increment, literal.int_increment, option.some_to_none, stmt.delete_call, tag = "global-recorder", reason = "Distinguishing these recorder or live-clock mutations requires serial process-global observation; snapshot and lifecycle tests cover the stable public state.")]
    pub(crate) fn register_worker(&self, metadata: WorkerMetadata) -> worker::WorkerRegistration {
        let worker = without_recording(|| {
            let worker = Arc::new(WorkerControl {
                id: WorkerId::from_raw(next_id(&NEXT_WORKER_ID).get()).expect("worker identities are nonzero"),
                role: metadata.role,
                processor_index: metadata.processor_index,
                state: AtomicU8::new(WorkerState::Running.wire_value()),
                thread_id: AtomicU64::new(0),
            });
            let mut workers = lock(&self.control.workers);
            if self.control.state.load(Ordering::Acquire) == RuntimeState::Stopped.wire_value() {
                drop(workers);
                panic!("register workers before stopping their runtime");
            }
            workers.push(Arc::clone(&worker));
            worker
        });
        record_with(
            &self.control,
            EventTimestamp::now,
            Some(worker.id),
            EventKind::WorkerStarted,
            worker.id.get(),
            0,
            u64::from(metadata.role.wire_value()),
            u64::from(metadata.processor_index.unwrap_or(u32::MAX)),
            self.control.lifecycle_backtraces,
        );
        worker::WorkerRegistration::new(self.clone(), worker)
    }

    pub(crate) fn capture(&self) -> RuntimeSnapshot {
        without_recording(|| snapshot_runtime(&self.control))
    }

    /// Marks the runtime as stopping and records the transition once.
    // #[gamma::skip(call.replace_with_default, literal.int_increment, stmt.delete_call, tag = "global-recorder", reason = "Distinguishing these recorder or live-clock mutations requires serial process-global observation; snapshot and lifecycle tests cover the stable public state.")]
    pub(crate) fn stopping(&self) {
        stopping_with(&self.control.state, || {
            record_with(
                &self.control,
                EventTimestamp::now,
                None,
                EventKind::RuntimeStopping,
                0,
                0,
                0,
                0,
                self.control.lifecycle_backtraces,
            );
        });
    }

    /// Retires workers and records the runtime's stop once.
    // #[gamma::skip(call.replace_with_default, literal.int_increment, stmt.delete_call, tag = "global-recorder", reason = "Distinguishing these recorder or live-clock mutations requires serial process-global observation; snapshot and lifecycle tests cover the stable public state.")]
    pub(crate) fn stopped(&self) {
        let at = EventTimestamp::now();
        if !self.retire_at(at) {
            return;
        }
        let workers = lock(&self.control.workers).clone();
        for worker in workers {
            worker::WorkerHandle::new(self.clone(), worker).stop();
        }
        record_with(
            &self.control,
            || at,
            None,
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

// #[gamma::skip(call.replace_with_default, cond.always_false, cond.always_true, cond.negate, expr.increment, literal.int_increment, stmt.delete_call, tag = "global-recorder", reason = "Distinguishing these recorder or live-clock mutations requires serial process-global observation; snapshot and lifecycle tests cover the stable public state.")]
fn build_runtime(metadata: RuntimeBuilder) -> RuntimeHandle {
    let control = without_recording(|| {
        if metadata.registered {
            seismograph::snapshot::register_source(&SOURCE);
        }
        let control = Arc::new(RuntimeControl {
            id: RuntimeId::from_raw(next_id(&NEXT_RUNTIME_ID).get()).expect("runtime identity counters start at one"),
            name: metadata.name,
            configured_workers: metadata.configured_workers,
            lifecycle_backtraces: metadata.lifecycle_backtraces,
            created_at: EventTimestamp::now(),
            retired_at: AtomicU64::new(0),
            state: AtomicU8::new(RuntimeState::Running.wire_value()),
            workers: Mutex::new(Vec::new()),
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
            None,
            EventKind::RuntimeCreated,
            0,
            0,
            u64::from(control.configured_workers),
            0,
            control.lifecycle_backtraces,
        );
    }
    RuntimeHandle { control }
}

#[derive(Debug)]
pub(crate) struct RuntimeControl {
    pub(crate) id: RuntimeId,
    pub(crate) name: String,
    pub(crate) configured_workers: u32,
    pub(crate) lifecycle_backtraces: BacktraceCapture,
    pub(crate) created_at: EventTimestamp,
    pub(crate) retired_at: AtomicU64,
    pub(crate) state: AtomicU8,
    pub(crate) workers: Mutex<Vec<Arc<WorkerControl>>>,
    pub(crate) task_locations: RwLock<BTreeMap<TypeDescriptorId, &'static Location<'static>>>,
    pub(crate) registered: bool,
}

pub(crate) struct WorkerControl {
    pub(crate) id: WorkerId,
    pub(crate) role: WorkerRole,
    pub(crate) processor_index: Option<u32>,
    pub(crate) state: AtomicU8,
    pub(crate) thread_id: AtomicU64,
}

impl std::fmt::Debug for WorkerControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(std::any::type_name::<Self>())
            .field("id", &self.id)
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

impl WorkerControl {
    pub(crate) fn snapshot(&self) -> Worker {
        Worker {
            id: self.id,
            role: self.role,
            state: WorkerState::from_wire_value(self.state.load(Ordering::Acquire)).expect("worker state stores enum values"),
            processor_index: self.processor_index,
            thread_id: NonZeroU64::new(self.thread_id.load(Ordering::Acquire))
                .map(|id| seismograph::recorder::thread::ThreadId::new(id.get())),
        }
    }
}

// #[gamma::skip(relational.eq_to_ne, tag = "global-recorder", reason = "Distinguishing these recorder or live-clock mutations requires serial process-global observation; snapshot and lifecycle tests cover the stable public state.")]
fn snapshot_runtime(runtime: &Arc<RuntimeControl>) -> RuntimeSnapshot {
    let state = RuntimeState::from_wire_value(runtime.state.load(Ordering::Acquire)).expect("runtime state stores enum values");
    RuntimeSnapshot {
        id: runtime.id,
        name: runtime.name.clone(),
        configured_workers: runtime.configured_workers,
        lifecycle_backtraces: runtime.lifecycle_backtraces,
        state,
        created_at: runtime.created_at,
        retired_at: (state == RuntimeState::Stopped).then(|| EventTimestamp::from_ticks(runtime.retired_at.load(Ordering::Acquire))),
        workers: lock(&runtime.workers).iter().map(|worker| worker.snapshot()).collect(),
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
// #[gamma::skip(cond.always_true, fn_value.unit, option.some_to_none, parameter.default_shadow, stmt.delete_call, tag = "global-recorder", reason = "Distinguishing these recorder or live-clock mutations requires serial process-global observation; snapshot and lifecycle tests cover the stable public state.")]
pub(crate) fn record_with(
    control: &RuntimeControl,
    timestamp: impl FnOnce() -> EventTimestamp,
    worker: Option<WorkerId>,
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
                worker_id: worker,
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

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().expect("diagnostic state is never locked across user callbacks")
}

fn read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().expect("diagnostic state is never locked across user callbacks")
}

// #[gamma::skip(cond.always_false, tag = "global-recorder", reason = "Distinguishing these recorder or live-clock mutations requires serial process-global observation; snapshot and lifecycle tests cover the stable public state.")]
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
pub(crate) mod tests {
    use super::*;

    #[test]
    fn november_duration_nanos_preserves_the_full_timestamp_range_without_a_clock() {
        for (finished, started, expected) in [(0, 0, 0), (0, u64::MAX, 0), (u64::MAX, 0, u64::MAX), (u64::MAX, 1, u64::MAX - 1)] {
            assert_eq!(
                duration_nanos(EventTimestamp::from_ticks(finished), EventTimestamp::from_ticks(started)),
                expected
            );
        }
    }

    #[test]
    fn november_stopping_records_the_successful_transition_not_a_later_repeated_call() {
        let state = AtomicU8::new(RuntimeState::Running.wire_value());
        let recorded = std::cell::Cell::new(0);
        stopping_with(&state, || {
            assert_eq!(state.load(Ordering::Acquire), RuntimeState::Stopping.wire_value());
            recorded.set(recorded.get() + 1);
        });
        assert_eq!(recorded.get(), 1);
        stopping_with(&state, || panic!("a repeated stopping request must not record"));
        assert_eq!(recorded.get(), 1);
        state.store(RuntimeState::Stopped.wire_value(), Ordering::Release);
        stopping_with(&state, || panic!("a stopped runtime must not record or restart"));
        assert_eq!(state.load(Ordering::Acquire), RuntimeState::Stopped.wire_value());
    }

    #[test]
    fn gamma_round2_source_encoding_preserves_exact_length_allocation_and_encoder_errors() {
        let snapshot = Snapshot::default();
        let error = encode_source_with(
            &snapshot,
            |_| None,
            |_| panic!("overflow must not allocate"),
            |_, _| panic!("overflow must not encode"),
        )
        .err()
        .unwrap();
        assert_eq!(error.to_string(), "runtime source payload length overflow");
        let error = encode_source_with(
            &snapshot,
            |_| Some(3),
            |length| {
                assert_eq!(length, 3);
                Err(seismograph::Error::new("scripted allocation failure"))
            },
            |_, _| panic!("failed allocation must not encode"),
        )
        .err()
        .unwrap();
        assert_eq!(error.to_string(), "scripted allocation failure");
        let error = encode_source_with(
            &snapshot,
            |_| Some(3),
            seismograph::snapshot::SourceData::zeroed,
            |_, output| {
                assert_eq!(output, [0, 0, 0]);
                Err(())
            },
        )
        .err()
        .unwrap();
        assert_eq!(error.to_string(), "runtime source payload encoding failed");
        let mut data = encode_source_with(
            &snapshot,
            |_| Some(3),
            seismograph::snapshot::SourceData::zeroed,
            |value, output| {
                assert!(std::ptr::eq(value, &raw const snapshot));
                output.copy_from_slice(&[17, 23, 31]);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(data.as_mut_bytes(), [17, 23, 31]);
    }

    #[test]
    fn gamma_survivor_worker_snapshot_preserves_absent_and_present_thread_identity() {
        let worker = WorkerControl {
            id: WorkerId::from_raw(13).unwrap(),
            role: WorkerRole::Core,
            processor_index: Some(17),
            state: AtomicU8::new(1),
            thread_id: AtomicU64::new(0),
        };
        assert_eq!(
            format!("{worker:?}"),
            format!("{} {{ id: WorkerId(13), role: Core, .. }}", std::any::type_name::<WorkerControl>())
        );
        assert_eq!(worker.snapshot().thread_id, None);
        worker.thread_id.store(19, Ordering::Relaxed);
        let captured = worker.snapshot();
        assert_eq!(captured.thread_id.unwrap().get(), 19);
    }

    #[test]
    fn gamma_survivor_identity_counter_advances_once_without_wrapping() {
        let counter = AtomicU64::new(13);
        assert_eq!(next_id(&counter).get(), 13);
        assert_eq!(next_id(&counter).get(), 14);
        assert_eq!(counter.load(Ordering::Relaxed), 15);
        let boundary = AtomicU64::new(u64::MAX - 1);
        assert_eq!(next_id(&boundary).get(), u64::MAX - 1);
        std::panic::catch_unwind(|| next_id(&boundary)).unwrap_err();
        assert_eq!(boundary.load(Ordering::Relaxed), u64::MAX);
        assert_eq!(
            duration_nanos(EventTimestamp::from_ticks(u64::MAX), EventTimestamp::from_ticks(0)),
            u64::MAX
        );
        assert_eq!(duration_nanos(EventTimestamp::from_ticks(1), EventTimestamp::from_ticks(2)), 0);
    }

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn gamma_round2_retirement_uses_exact_frozen_boundaries_and_is_idempotent() {
        let _test = test_lock();
        for (at, expected) in [(0, 1), (1, 1), (37, 37)] {
            let runtime = Runtime::builder("retirement-boundaries").build();
            assert!(runtime.owner.handle.retire_at(EventTimestamp::from_ticks(at)));
            assert_eq!(runtime.owner.handle.control.retired_at.load(Ordering::Acquire), expected);
            assert_eq!(
                runtime.owner.handle.control.state.load(Ordering::Acquire),
                RuntimeState::Stopped.wire_value()
            );
            assert!(!runtime.owner.handle.retire_at(EventTimestamp::from_ticks(99)));
            assert_eq!(runtime.owner.handle.control.retired_at.load(Ordering::Acquire), expected);
        }
    }

    #[test]
    fn stopped_runtime_is_removed_from_the_live_source_registry() {
        let _test = test_lock();
        let runtime = Runtime::builder("retired-source").build();
        let control = Arc::clone(&runtime.owner.handle.control);

        drop(runtime);

        assert!(!lock(&REGISTRY).iter().any(|runtime| Arc::ptr_eq(runtime, &control)));
    }

    #[test]
    fn stopped_runtime_keeps_its_process_spawn_locations() {
        let _test = test_lock();
        let runtime = Runtime::builder("retired-locations").build();
        let identity = TaskIdentity::from_location(Location::caller());
        let descriptor = identity.descriptor();
        let location = identity.location();
        runtime.owner.handle.register_task_identity(identity);

        drop(runtime);

        assert_eq!(read(&TASK_LOCATIONS).get(&descriptor), Some(&location));
    }

    pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
        TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[test]
    fn event_durations_preserve_nanoseconds_and_saturate_backwards_time() {
        let durations = [(97, 40), (40, 97), (u64::MAX, 0)]
            .map(|(end, start)| duration_nanos(EventTimestamp::from_ticks(end), EventTimestamp::from_ticks(start)));

        assert_eq!(durations, [57, 0, u64::MAX]);
    }

    #[test]
    fn disabled_runtime_ignores_direct_task_identity_registration() {
        let runtime = Runtime::disabled("disabled-registration");

        runtime.register_task_identity(TaskIdentity::from_location(std::panic::Location::caller()));

        let captured = runtime.capture();
        assert_eq!(captured.name, "disabled-registration");
        assert_eq!(captured.configured_workers, 0);
        assert_eq!(captured.lifecycle_backtraces, BacktraceCapture::Configured);
        assert_eq!(captured.state, RuntimeState::Running);
        assert!(captured.task_locations.is_empty());
    }

    #[test]
    fn disabled_runtime_does_not_evaluate_task_properties() {
        let runtime = Runtime::disabled("disabled-tasks");
        let identity = TaskIdentity::from_location(std::panic::Location::caller());
        let evaluated = std::cell::Cell::new(0);

        assert!(
            runtime
                .async_task(identity, || {
                    evaluated.set(evaluated.get() + 1);
                    TaskProperties::new()
                })
                .is_none()
        );
        assert!(
            runtime
                .blocking_task(identity, || {
                    evaluated.set(evaluated.get() + 1);
                    TaskProperties::new()
                })
                .is_none()
        );
        assert_eq!(evaluated.get(), 0);
    }

    #[test]
    fn runtime_retains_a_nondefault_lifecycle_backtrace_policy() {
        let never = Runtime::builder("never-backtraces")
            .lifecycle_backtraces(BacktraceCapture::Never)
            .build();
        let always = Runtime::builder("always-backtraces")
            .lifecycle_backtraces(BacktraceCapture::Always)
            .build();

        assert_eq!(never.lifecycle_backtraces(), BacktraceCapture::Never);
        assert_eq!(always.lifecycle_backtraces(), BacktraceCapture::Always);
    }

    #[test]
    fn worker_handles_expose_identity_and_update_snapshot_state() {
        let _test = test_lock();
        let runtime = Runtime::builder("worker-state").build();
        let asynchronous = runtime.async_worker(WorkerMetadata::new(WorkerRole::Core).processor_index(7));
        let blocking = runtime.blocking_worker(WorkerMetadata::new(WorkerRole::Blocking));
        let asynchronous_id = asynchronous.id();
        let blocking_id = blocking.id();

        assert_eq!(asynchronous.runtime().id(), runtime.id());
        assert_eq!(blocking.runtime().id(), runtime.id());
        assert_eq!(asynchronous.origin().id(), asynchronous_id);
        assert_eq!(blocking.origin().id(), blocking_id);

        asynchronous.parked();
        blocking.parked();
        let parked = runtime.capture();
        assert_eq!(
            parked
                .workers
                .iter()
                .map(|worker| (worker.id, worker.state, worker.thread_id.is_some()))
                .collect::<Vec<_>>(),
            [
                (asynchronous_id, WorkerState::Parked, true),
                (blocking_id, WorkerState::Parked, true),
            ]
        );

        asynchronous.unparked();
        blocking.unparked();
        let running = runtime.capture();
        assert_eq!(
            running.workers.iter().map(|worker| (worker.id, worker.state)).collect::<Vec<_>>(),
            [(asynchronous_id, WorkerState::Running), (blocking_id, WorkerState::Running),]
        );

        drop(asynchronous);
        drop(blocking);
        let stopped = runtime.capture();
        assert_eq!(
            stopped.workers.iter().map(|worker| (worker.id, worker.state)).collect::<Vec<_>>(),
            [(asynchronous_id, WorkerState::Stopped), (blocking_id, WorkerState::Stopped),]
        );
    }
}
