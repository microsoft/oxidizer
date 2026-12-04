// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime registration, lifecycle events, and snapshot collection.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::num::NonZeroU64;
use std::panic::Location;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use seismograph::recorder::event::{BacktraceCapture, EventClass, EventKind, EventTimestamp, Record};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId, TypeDescriptorId};
use seismograph::recorder::{is_enabled, without_recording};

use crate::snapshot::{Runtime as RuntimeSnapshot, RuntimeState, Snapshot, TaskLocation};
use crate::{TaskIdentity, asynchronous, blocking, snapshot};

const MAX_CACHED_TASK_LOCATIONS: usize = 4096;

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

thread_local! {
    static REGISTERED_TASK_LOCATIONS: RefCell<HashSet<(RuntimeId, TypeDescriptorId)>> = RefCell::new(HashSet::new());
}

/// Body size and parent attached to a task spawn event.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TaskProperties {
    pub(crate) body_size: usize,
    pub(crate) parent: Option<TaskId>,
}

impl TaskProperties {
    /// Creates empty task properties.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            body_size: 0,
            parent: None,
        }
    }

    /// Sets the inline task body size in bytes.
    #[inline]
    #[must_use]
    pub const fn body_size(mut self, body_size: usize) -> Self {
        self.body_size = body_size;
        self
    }

    /// Sets the parent task.
    #[inline]
    #[must_use]
    pub const fn parent(mut self, parent: TaskId) -> Self {
        self.parent = Some(parent);
        self
    }
}

/// Builds one runtime diagnostics registration.
#[derive(Clone, Debug)]
pub struct RuntimeBuilder {
    name: String,
    registered: bool,
}

impl RuntimeBuilder {
    /// Creates a runtime builder.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            registered: true,
        }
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
    #[inline]
    #[must_use]
    pub fn id(&self) -> RuntimeId {
        self.owner.handle.id()
    }

    /// Returns whether runtime-task events are currently enabled.
    #[inline]
    #[must_use]
    pub fn is_recording(&self) -> bool {
        self.is_registered() && is_enabled(EventClass::RuntimeTask)
    }

    /// Creates an asynchronous task lifecycle handle.
    #[inline]
    #[must_use]
    pub fn async_task(&self, identity: TaskIdentity) -> Option<asynchronous::Task> {
        if !self.is_recording() {
            return None;
        }
        let task = asynchronous::Task::new(self.id(), identity);
        self.register_task_identity(identity);
        Some(task)
    }

    /// Creates a blocking task lifecycle handle.
    #[inline]
    #[must_use]
    pub fn blocking_task(&self, identity: TaskIdentity) -> Option<blocking::Task> {
        if !self.is_recording() {
            return None;
        }
        let task = blocking::Task::new(self.id(), identity);
        self.register_task_identity(identity);
        Some(task)
    }

    pub(crate) fn register_task_identity(&self, identity: TaskIdentity) {
        if self.is_registered() {
            self.owner.handle.register_task_identity(identity);
        }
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
    #[inline]
    pub fn thread_started(&self) {
        self.owner.handle.thread_event(EventKind::WorkerStarted);
    }

    /// Records that the current thread stopped runtime work.
    #[inline]
    pub fn thread_stopped(&self) {
        self.owner.handle.thread_event(EventKind::WorkerStopped);
    }

    /// Records that the current runtime thread entered a parked state.
    #[inline]
    pub fn thread_parked(&self) {
        self.owner.handle.thread_event(EventKind::WorkerParked);
    }

    /// Records that the current runtime thread left a parked state.
    #[inline]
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
        let key = (self.control.id, identity.descriptor());
        // #[gamma::skip(cond.always_false, literal.bool_flip, tag = "equivalent", reason = "Skipping or falling through the thread-local cache still inserts idempotently into the authoritative location maps.")]
        if REGISTERED_TASK_LOCATIONS
            .try_with(|cache| cache.borrow().contains(&key))
            .unwrap_or(false)
        {
            return;
        }
        without_recording(|| {
            register_task_location(&TASK_LOCATIONS, identity);
            register_task_location(&self.control.task_locations, identity);
            // #[gamma::skip(stmt.delete_assign, stmt.delete_call, call.replace_with_default, call_result.default, expr.decrement, expr.increment, tag = "equivalent", reason = "Updating or tuning the thread-local lock-avoidance cache only changes whether later spawns re-read the authoritative maps.")]
            _ = REGISTERED_TASK_LOCATIONS.try_with(|cache| {
                cache_task_location(&mut cache.borrow_mut(), key, MAX_CACHED_TASK_LOCATIONS);
            });
        });
    }

    fn capture(&self) -> RuntimeSnapshot {
        without_recording(|| snapshot_runtime(&self.control))
    }

    fn thread_event(&self, kind: EventKind) {
        // #[gamma::skip(call_result.default, tag = "equivalent", reason = "record_with returns unit; default_after preserves all emitted events and its unit result.")]
        record_with(&self.control, EventTimestamp::now, kind, 0, 0, 0, 0, BacktraceCapture::Never);
    }

    fn stopping(&self) {
        // #[gamma::skip(call_result.default, tag = "equivalent", reason = "stopping_with returns unit; default_after preserves the state transition and emitted event.")]
        stopping_with(&self.control.state, || {
            // #[gamma::skip(call_result.default, tag = "equivalent", reason = "record_with returns unit; default_after preserves all emitted events and its unit result.")]
            record_with(
                &self.control,
                EventTimestamp::now,
                EventKind::RuntimeStopping,
                0,
                0,
                0,
                0,
                BacktraceCapture::Configured,
            );
        });
    }

    fn stopped(&self) {
        let at = EventTimestamp::now();
        if !self.retire_at(at) {
            return;
        }
        // #[gamma::skip(call_result.default, tag = "equivalent", reason = "record_with returns unit; default_after preserves all emitted events and its unit result.")]
        record_with(
            &self.control,
            || at,
            EventKind::RuntimeStopped,
            0,
            0,
            0,
            0,
            BacktraceCapture::Configured,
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
    // #[gamma::skip(cond.always_true, reason = "record_with independently rejects an unregistered control, so calling it for a disabled runtime has no effect")]
    if control.registered {
        // #[gamma::skip(call_result.default, tag = "equivalent", reason = "record_with returns unit; default_after preserves all emitted events and its unit result.")]
        record_with(
            &control,
            || control.created_at,
            EventKind::RuntimeCreated,
            0,
            0,
            0,
            0,
            BacktraceCapture::Configured,
        );
    }
    RuntimeHandle { control }
}

#[derive(Debug)]
struct RuntimeControl {
    id: RuntimeId,
    name: String,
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
        lifecycle_backtraces: BacktraceCapture::Configured,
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
            RuntimeEvent::new(control.id)
                .subject_id(subject)
                .related_id(related)
                .value_0(value_0)
                .value_1(value_1),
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
    // #[gamma::skip(cond.always_false, reason = "BTreeMap::entry().or_insert_with preserves the existing location when this lock-avoidance precheck is skipped")]
    if read(locations).contains_key(&identity.descriptor()) {
        return;
    }
    locations
        .write()
        .expect("diagnostic state is never locked across user callbacks")
        .entry(identity.descriptor())
        .or_insert_with(|| identity.location());
}

fn cache_task_location(cache: &mut HashSet<(RuntimeId, TypeDescriptorId)>, key: (RuntimeId, TypeDescriptorId), max_entries: usize) {
    if cache.len() >= max_entries {
        cache.clear();
    }
    cache.insert(key);
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn task_location_cache_clears_when_full_and_retains_latest_key() {
        let runtime = RuntimeId::from_raw(1).unwrap();
        let first = (runtime, TypeDescriptorId::from_raw(1).unwrap());
        let second = (runtime, TypeDescriptorId::from_raw(2).unwrap());
        let third = (runtime, TypeDescriptorId::from_raw(3).unwrap());
        let mut cache = HashSet::new();

        cache_task_location(&mut cache, first, 2);
        cache_task_location(&mut cache, second, 2);
        assert_eq!(cache.len(), 2);

        cache_task_location(&mut cache, third, 2);
        assert_eq!(cache.len(), 1);
        assert!(cache.contains(&third));
    }

    #[test]
    fn duration_nanos_saturates_backwards_time() {
        for (finished, started, expected) in [(0, 0, 0), (0, u64::MAX, 0), (u64::MAX, 0, u64::MAX), (u64::MAX, 1, u64::MAX - 1)] {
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
        stopping_with(&state, || {
            assert_eq!(state.load(Ordering::Acquire), RuntimeState::Stopping.wire_value());
            recorded.set(recorded.get() + 1);
        });
        stopping_with(&state, || panic!("a repeated stopping request must not record"));
        state.store(RuntimeState::Stopped.wire_value(), Ordering::Release);
        stopping_with(&state, || panic!("a stopped runtime must not restart"));
        assert_eq!(recorded.get(), 1);
        assert_eq!(state.load(Ordering::Acquire), RuntimeState::Stopped.wire_value());
    }

    #[test]
    fn disabled_runtime_creates_no_task_handles() {
        let runtime = Runtime::disabled("disabled-tasks");
        let identity = TaskIdentity::from_location(Location::caller());

        assert!(!runtime.is_recording());
        assert!(runtime.async_task(identity).is_none());
        assert!(runtime.blocking_task(identity).is_none());
        runtime.register_task_identity(identity);
        assert!(runtime.capture().task_locations.is_empty());
    }

    #[test]
    fn record_with_preserves_all_supplied_fields() {
        let _test = TEST_LOCK.lock().unwrap();
        seismograph::recorder(
            seismograph::recorder::Configuration::new()
                .policies(seismograph::recorder::Policies::new().runtime_tasks(seismograph::recorder::Policy::enabled())),
        );
        let runtime_id = RuntimeId::from_raw(11).unwrap();
        let control = RuntimeControl {
            id: runtime_id,
            name: "test".into(),
            created_at: EventTimestamp::from_ticks(1),
            retired_at: AtomicU64::new(0),
            state: AtomicU8::new(RuntimeState::Running.wire_value()),
            task_locations: RwLock::new(BTreeMap::new()),
            registered: true,
        };

        record_with(
            &control,
            || EventTimestamp::from_ticks(31),
            EventKind::TaskReady,
            17,
            19,
            23,
            29,
            BacktraceCapture::Never,
        );
        let event = seismograph::recorder::current_thread_events()
            .unwrap()
            .into_iter()
            .find(|event| event.kind == EventKind::TaskReady)
            .unwrap();
        let payload = event.runtime().unwrap();
        seismograph::recorder(seismograph::recorder::Configuration::default());

        assert_eq!(
            (
                event.timestamp,
                payload.runtime_id,
                payload.subject_id,
                payload.related_id,
                payload.value_0,
                payload.value_1,
            ),
            (EventTimestamp::from_ticks(31), runtime_id, 17, 19, 23, 29)
        );
    }

    #[test]
    fn source_encoding_reports_each_failure_boundary() {
        let snapshot = Snapshot::default();
        let error = encode_source_with(
            &snapshot,
            |_| None,
            |_| panic!("overflow must not allocate"),
            |_, _| panic!("overflow must not encode"),
        )
        .unwrap_err();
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
        .unwrap_err();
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
        .unwrap_err();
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
    fn identity_counter_and_retirement_preserve_boundaries() {
        let counter = AtomicU64::new(13);
        assert_eq!(next_id(&counter).get(), 13);
        assert_eq!(next_id(&counter).get(), 14);
        assert_eq!(counter.load(Ordering::Relaxed), 15);
        let boundary = AtomicU64::new(u64::MAX - 1);
        assert_eq!(next_id(&boundary).get(), u64::MAX - 1);
        std::panic::catch_unwind(|| next_id(&boundary)).unwrap_err();
        assert_eq!(boundary.load(Ordering::Relaxed), u64::MAX);

        let _test = TEST_LOCK.lock().unwrap();
        for (at, expected) in [(0, 1), (1, 1), (37, 37)] {
            let runtime = Runtime::builder("retirement-boundaries").build();
            assert!(runtime.owner.handle.retire_at(EventTimestamp::from_ticks(at)));
            assert_eq!(runtime.owner.handle.control.retired_at.load(Ordering::Acquire), expected);
            assert_eq!(
                runtime.owner.handle.control.state.load(Ordering::Acquire),
                RuntimeState::Stopped.wire_value()
            );
            assert!(!runtime.owner.handle.retire_at(EventTimestamp::from_ticks(99)));
        }
    }

    #[test]
    fn stopped_runtime_leaves_the_registry_and_keeps_process_locations() {
        let _test = TEST_LOCK.lock().unwrap();
        let runtime = Runtime::builder("retired-source").build();
        let control = Arc::clone(&runtime.owner.handle.control);
        let identity = TaskIdentity::from_location(Location::caller());
        let descriptor = identity.descriptor();
        let location = identity.location();
        runtime.owner.handle.register_task_identity(identity);

        drop(runtime);

        assert!(!lock(&REGISTRY).iter().any(|runtime| Arc::ptr_eq(runtime, &control)));
        assert_eq!(read(&TASK_LOCATIONS).get(&descriptor), Some(&location));
    }

    #[test]
    fn registered_and_disabled_runtimes_have_exact_registry_membership() {
        let _test = TEST_LOCK.lock().unwrap();
        let registered = Runtime::builder("registered-runtime").build();
        let registered_control = Arc::clone(&registered.owner.handle.control);
        assert!(lock(&REGISTRY).iter().any(|runtime| Arc::ptr_eq(runtime, &registered_control)));

        let disabled = Runtime::disabled("disabled-runtime");
        let disabled_control = Arc::clone(&disabled.owner.handle.control);
        assert!(!lock(&REGISTRY).iter().any(|runtime| Arc::ptr_eq(runtime, &disabled_control)));
    }

    #[test]
    fn record_with_skips_unregistered_controls_without_reading_the_clock() {
        let _test = TEST_LOCK.lock().unwrap();
        seismograph::recorder(
            seismograph::recorder::Configuration::new()
                .policies(seismograph::recorder::Policies::new().runtime_tasks(seismograph::recorder::Policy::enabled())),
        );
        let control = RuntimeControl {
            id: RuntimeId::from_raw(41).unwrap(),
            name: "disabled".into(),
            created_at: EventTimestamp::from_ticks(1),
            retired_at: AtomicU64::new(0),
            state: AtomicU8::new(RuntimeState::Running.wire_value()),
            task_locations: RwLock::new(BTreeMap::new()),
            registered: false,
        };
        let timestamp_calls = std::cell::Cell::new(0);

        record_with(
            &control,
            || {
                timestamp_calls.set(timestamp_calls.get() + 1);
                EventTimestamp::from_ticks(2)
            },
            EventKind::RuntimeCreated,
            3,
            5,
            7,
            11,
            BacktraceCapture::Never,
        );

        assert_eq!(timestamp_calls.get(), 0);
        assert!(seismograph::recorder::current_thread_events().unwrap().is_empty());
        seismograph::recorder(seismograph::recorder::Configuration::default());
    }
}
