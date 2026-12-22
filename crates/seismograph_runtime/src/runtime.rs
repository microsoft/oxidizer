// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime registration, lifecycle events, and snapshot collection.

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use seismograph::recorder::event::{BacktraceCapture, EventClass, EventKind, EventTimestamp, Record};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId};
use seismograph::recorder::{is_enabled, without_recording};

use crate::snapshot::{Runtime as RuntimeSnapshot, RuntimeState, Snapshot};
use crate::{TaskIdentity, asynchronous, blocking, snapshot};

static NEXT_RUNTIME_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_TASK_ID: AtomicU64 = AtomicU64::new(1);
static REGISTRY: Mutex<Vec<Arc<RuntimeControl>>> = Mutex::new(Vec::new());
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

/// Task activation counts attached to an executor cycle finish event.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CycleProperties {
    pub(crate) new_tasks: usize,
    pub(crate) woken_tasks: usize,
}

impl CycleProperties {
    /// Creates empty cycle properties.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            new_tasks: 0,
            woken_tasks: 0,
        }
    }

    /// Sets the number of newly accepted tasks in the cycle.
    #[inline]
    #[must_use]
    pub const fn new_tasks(mut self, new_tasks: usize) -> Self {
        self.new_tasks = new_tasks;
        self
    }

    /// Sets the number of awakened tasks in the cycle.
    #[inline]
    #[must_use]
    pub const fn woken_tasks(mut self, woken_tasks: usize) -> Self {
        self.woken_tasks = woken_tasks;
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
    #[track_caller]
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
        Some(asynchronous::Task::new(self.id(), identity))
    }

    /// Creates a blocking task lifecycle handle.
    #[inline]
    #[must_use]
    pub fn blocking_task(&self, identity: TaskIdentity) -> Option<blocking::Task> {
        if !self.is_recording() {
            return None;
        }
        Some(blocking::Task::new(self.id(), identity))
    }

    pub(crate) fn is_registered(&self) -> bool {
        self.owner.handle.control.registered
    }

    /// Captures the runtime's current snapshot state.
    #[must_use]
    pub fn capture(&self) -> RuntimeSnapshot {
        self.owner.handle.capture()
    }

    /// Records that the current thread started runtime work.
    #[inline]
    #[track_caller]
    pub fn thread_started(&self) {
        self.owner.handle.thread_event(EventKind::WorkerStarted);
    }

    /// Records that the current thread stopped runtime work.
    #[inline]
    #[track_caller]
    pub fn thread_stopped(&self) {
        self.owner.handle.thread_event(EventKind::WorkerStopped);
    }

    /// Records that the current runtime thread entered a parked state.
    #[inline]
    #[track_caller]
    pub fn thread_parked(&self) {
        self.owner.handle.thread_event(EventKind::WorkerParked);
    }

    /// Records that the current runtime thread left a parked state.
    #[inline]
    #[track_caller]
    pub fn thread_unparked(&self) {
        self.owner.handle.thread_event(EventKind::WorkerUnparked);
    }

    /// Records that the current runtime thread started an executor cycle.
    ///
    /// The properties are reserved for future use and are not recorded.
    #[inline]
    #[track_caller]
    pub fn cycle_started(&self, _: CycleProperties) {
        self.owner.handle.thread_event(EventKind::WorkerCycleStarted);
    }

    /// Records that the current runtime thread finished an executor cycle.
    #[inline]
    #[track_caller]
    pub fn cycle_finished(&self, properties: CycleProperties) {
        record_with(
            &self.owner.handle.control,
            EventTimestamp::now,
            EventKind::WorkerCycleFinished,
            0,
            0,
            encode_usize(properties.new_tasks),
            encode_usize(properties.woken_tasks),
            BacktraceCapture::Never,
            Some(std::panic::Location::caller()),
            GlobalEventSink,
        );
    }

    /// Marks the runtime as stopping.
    #[track_caller]
    pub fn stopping(&self) {
        self.owner.handle.stopping();
    }

    /// Stops the runtime.
    #[track_caller]
    pub fn stop(&self) {
        self.owner.handle.stopped(Some(std::panic::Location::caller()));
    }
}

impl Drop for RuntimeOwner {
    fn drop(&mut self) {
        self.handle.stopped(None);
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

    fn capture(&self) -> RuntimeSnapshot {
        without_recording(|| snapshot_runtime(&self.control))
    }

    #[track_caller]
    fn thread_event(&self, kind: EventKind) {
        record_with(
            &self.control,
            EventTimestamp::now,
            kind,
            0,
            0,
            0,
            0,
            BacktraceCapture::Never,
            Some(std::panic::Location::caller()),
            GlobalEventSink,
        );
    }

    #[track_caller]
    fn stopping(&self) {
        if transition_to_stopping(&self.control.state) {
            record_with(
                &self.control,
                EventTimestamp::now,
                EventKind::RuntimeStopping,
                0,
                0,
                0,
                0,
                BacktraceCapture::Configured,
                Some(std::panic::Location::caller()),
                GlobalEventSink,
            );
        }
    }

    fn stopped(&self, location: Option<&'static std::panic::Location<'static>>) {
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
            BacktraceCapture::Configured,
            location,
            GlobalEventSink,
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

#[track_caller]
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
            registered: metadata.registered,
        });
        if control.registered {
            lock(&REGISTRY).push(Arc::clone(&control));
        }
        control
    });
    // #[gamma::skip(cond.always_true, reason = "record_with independently rejects an unregistered control, so calling it for a disabled runtime has no effect")]
    if control.registered {
        record_with(
            &control,
            || control.created_at,
            EventKind::RuntimeCreated,
            0,
            0,
            0,
            0,
            BacktraceCapture::Configured,
            Some(std::panic::Location::caller()),
            GlobalEventSink,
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
    }
}

fn capture_source(_context: seismograph::snapshot::SnapshotContext<'_>) -> Result<seismograph::snapshot::SourceData, seismograph::Error> {
    let runtimes = lock(&REGISTRY).clone();
    let snapshot = Snapshot {
        runtimes: runtimes.iter().map(snapshot_runtime).collect(),
    };
    encode_source_with(
        &snapshot,
        snapshot::encoded_len,
        seismograph::snapshot::SourceData::zeroed,
        snapshot::encode_into,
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

/// Receives a lazy builder after the runtime registration check succeeds.
///
/// `GlobalEventSink` forwards the builder to `seismograph::record`, which invokes it only
/// when recorder policy accepts the event. Test sinks such as `CapturingSink` invoke the
/// builder locally to inspect events without configuring process-wide recording.
trait EventSink {
    fn record(self, class: EventClass, build: impl FnOnce() -> Option<Record>);
}

/// Forwards accepted runtime events to the process recorder.
struct GlobalEventSink;

impl EventSink for GlobalEventSink {
    fn record(self, class: EventClass, build: impl FnOnce() -> Option<Record>) {
        seismograph::record(class, build);
    }
}

#[inline]
#[expect(
    clippy::too_many_arguments,
    reason = "runtime events have a fixed identity, timestamp, location, numeric payload, and sink"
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
    location: Option<&'static std::panic::Location<'static>>,
    sink: impl EventSink,
) {
    if !control.registered {
        return;
    }
    sink.record(EventClass::RuntimeTask, || {
        let mut record = Record::runtime(
            timestamp(),
            kind,
            RuntimeEvent::new(control.id)
                .subject_id(subject)
                .related_id(related)
                .value_0(value_0)
                .value_1(value_1),
            backtrace,
        );
        if let Some(location) = location {
            record = record.location(location);
        }
        Some(record)
    });
}

fn next_id(counter: &AtomicU64) -> NonZeroU64 {
    let value = counter
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| value.checked_add(1))
        .expect("a process cannot exhaust u64 telemetry identities");
    NonZeroU64::new(value).expect("identity counters start at one")
}

fn transition_to_stopping(state: &AtomicU8) -> bool {
    state
        .compare_exchange(
            RuntimeState::Running.wire_value(),
            RuntimeState::Stopping.wire_value(),
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_ok()
}

pub(crate) fn duration_nanos(end: EventTimestamp, start: EventTimestamp) -> u64 {
    end.ticks().saturating_sub(start.ticks())
}

fn encode_usize(value: usize) -> u64 {
    // #[gamma::skip(expr.decrement, reason = "usize always fits u64 on supported targets, so the u64::MAX fallback is unreachable")]
    u64::try_from(value).unwrap_or(u64::MAX)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().expect("diagnostic state is never locked across user callbacks")
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::panic::Location;
    use std::sync::PoisonError;

    use super::*;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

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
        assert!(transition_to_stopping(&state));
        assert_eq!(state.load(Ordering::Acquire), RuntimeState::Stopping.wire_value());
        assert!(!transition_to_stopping(&state));
        state.store(RuntimeState::Stopped.wire_value(), Ordering::Release);
        assert!(!transition_to_stopping(&state));
        assert_eq!(state.load(Ordering::Acquire), RuntimeState::Stopped.wire_value());
    }

    #[test]
    fn disabled_runtime_creates_no_task_handles() {
        let runtime = Runtime::disabled("disabled-tasks");
        let identity = TaskIdentity::from_location(Location::caller());

        assert!(!runtime.is_recording());
        assert!(runtime.async_task(identity).is_none());
        assert!(runtime.blocking_task(identity).is_none());
    }

    #[test]
    fn record_with_preserves_all_supplied_fields() {
        struct CapturingSink<'a> {
            captured: &'a RefCell<Option<(EventClass, Option<Record>)>>,
        }

        impl EventSink for CapturingSink<'_> {
            fn record(self, class: EventClass, build: impl FnOnce() -> Option<Record>) {
                *self.captured.borrow_mut() = Some((class, build()));
            }
        }

        let runtime_id = RuntimeId::from_raw(11).unwrap();
        let control = RuntimeControl {
            id: runtime_id,
            name: "test".into(),
            created_at: EventTimestamp::from_ticks(1),
            retired_at: AtomicU64::new(0),
            state: AtomicU8::new(RuntimeState::Running.wire_value()),
            registered: true,
        };
        let captured = RefCell::new(None);

        record_with(
            &control,
            || EventTimestamp::from_ticks(31),
            EventKind::TaskReady,
            17,
            19,
            23,
            29,
            BacktraceCapture::Never,
            None,
            CapturingSink { captured: &captured },
        );
        assert_eq!(
            captured.borrow_mut().take(),
            Some((
                EventClass::RuntimeTask,
                Some(Record::runtime(
                    EventTimestamp::from_ticks(31),
                    EventKind::TaskReady,
                    RuntimeEvent::new(runtime_id).subject_id(17).related_id(19).value_0(23).value_1(29),
                    BacktraceCapture::Never,
                ))
            ))
        );

        let location = Location::caller();
        record_with(
            &control,
            || EventTimestamp::from_ticks(31),
            EventKind::TaskReady,
            17,
            19,
            23,
            29,
            BacktraceCapture::Never,
            Some(location),
            CapturingSink { captured: &captured },
        );
        assert_eq!(
            captured.borrow_mut().take(),
            Some((
                EventClass::RuntimeTask,
                Some(
                    Record::runtime(
                        EventTimestamp::from_ticks(31),
                        EventKind::TaskReady,
                        RuntimeEvent::new(runtime_id).subject_id(17).related_id(19).value_0(23).value_1(29),
                        BacktraceCapture::Never,
                    )
                    .location(location)
                )
            ))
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

        let _test = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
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
    fn stopped_runtime_leaves_the_registry() {
        let _test = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let runtime = Runtime::builder("retired-source").build();
        let control = Arc::clone(&runtime.owner.handle.control);

        drop(runtime);

        assert!(!lock(&REGISTRY).iter().any(|runtime| Arc::ptr_eq(runtime, &control)));
    }

    #[test]
    fn registered_and_disabled_runtimes_have_exact_registry_membership() {
        let _test = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let registered = Runtime::builder("registered-runtime").build();
        let registered_control = Arc::clone(&registered.owner.handle.control);
        assert!(lock(&REGISTRY).iter().any(|runtime| Arc::ptr_eq(runtime, &registered_control)));

        let disabled = Runtime::disabled("disabled-runtime");
        let disabled_control = Arc::clone(&disabled.owner.handle.control);
        assert!(!lock(&REGISTRY).iter().any(|runtime| Arc::ptr_eq(runtime, &disabled_control)));
    }

    #[test]
    fn record_with_skips_unregistered_controls_without_reading_the_clock() {
        struct TrackingSink<'a> {
            invoked: &'a Cell<bool>,
        }

        impl EventSink for TrackingSink<'_> {
            fn record(self, _class: EventClass, _build: impl FnOnce() -> Option<Record>) {
                self.invoked.set(true);
            }
        }

        let control = RuntimeControl {
            id: RuntimeId::from_raw(41).unwrap(),
            name: "disabled".into(),
            created_at: EventTimestamp::from_ticks(1),
            retired_at: AtomicU64::new(0),
            state: AtomicU8::new(RuntimeState::Running.wire_value()),
            registered: false,
        };
        let timestamp_calls = Cell::new(0);
        let sink_invoked = Cell::new(false);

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
            None,
            TrackingSink { invoked: &sink_invoked },
        );

        assert_eq!(timestamp_calls.get(), 0);
        assert!(!sink_invoked.get());
    }
}
