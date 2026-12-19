// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(
    clippy::struct_field_names,
    reason = "Event totals and the retained event collection are intentionally explicit in the public snapshot model"
)]

//! Event recording.
//!
//! Use [`crate::record`] to emit events.

use std::alloc::{GlobalAlloc, Layout, System, handle_alloc_error};
use std::cell::{Cell, UnsafeCell};
use std::collections::VecDeque;
use std::num::NonZeroU64;
use std::ptr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::Location;
use crate::system::SystemSlice;

#[cfg(any(test, feature = "serde"))]
mod serialization;

/// Allocation event types.
pub mod alloc;
/// General event types.
pub mod event;
/// I/O event types.
pub mod io;
/// Runtime event types.
pub mod runtime;
/// Thread event types.
pub mod thread;

use event::{
    Address, BacktraceCapture as EventBacktraceCapture, Event, EventClass, EventClock, EventKind, EventPayload, EventSequence, Events,
    ObjectId, Record,
};
use thread::{ThreadId, ThreadLog};

#[cfg(not(miri))]
const DEFAULT_EVENT_CAPACITY_PER_THREAD: usize = 65_536;
#[cfg(miri)]
const DEFAULT_EVENT_CAPACITY_PER_THREAD: usize = 64;
const MIN_EVENT_CAPACITY_PER_THREAD: usize = 64;
const MAX_EVENT_CAPACITY_PER_THREAD: usize = 1_048_576;
const INVALID_EVENT_BUFFER_CAPACITY: &str = "event buffer capacity must be a power of two between 64 and 1048576";
pub(crate) const MAX_EVENT_SAMPLING_ONE_IN: usize = 1_048_576;
const INVALID_EVENT_SAMPLING: &str = "event sampling denominator must be between 1 and 1048576";
#[cfg(not(miri))]
const RECORDER_WAIT_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(miri)]
const RECORDER_WAIT_TIMEOUT: Duration = Duration::from_millis(250);
const RETIRED_RING_BUDGET_BYTES: usize = 268_435_456;

/// Validated power-of-two capacity for one thread's event buffer.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub struct EventBufferCapacity(usize);

impl EventBufferCapacity {
    /// Default capacity of 65,536 events per participating thread.
    pub const DEFAULT: Self = Self(DEFAULT_EVENT_CAPACITY_PER_THREAD);

    /// Creates a per-thread event buffer capacity.
    ///
    /// Use [`TryFrom<usize>`] for values that can be invalid.
    ///
    /// # Panics
    ///
    /// Panics unless `value` is a power of two from 64 through 1,048,576, inclusive.
    #[must_use]
    pub const fn new(value: usize) -> Self {
        assert!(Self::is_valid(value), "{}", INVALID_EVENT_BUFFER_CAPACITY);
        Self(value)
    }

    /// Returns the event count represented by this capacity.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }

    /// Returns recorder memory used while one thread owns an event buffer of this capacity.
    #[must_use]
    pub const fn memory_bytes_per_thread(self) -> usize {
        std::mem::size_of::<ThreadRecorder>() + self.get() * std::mem::size_of::<Slot>()
    }

    const fn exponent(self) -> u32 {
        self.0.trailing_zeros()
    }

    const fn from_exponent(exponent: u32) -> Self {
        Self(1usize << exponent)
    }

    const fn is_valid(value: usize) -> bool {
        value >= MIN_EVENT_CAPACITY_PER_THREAD && value <= MAX_EVENT_CAPACITY_PER_THREAD && value.is_power_of_two()
    }
}

impl Default for EventBufferCapacity {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<usize> for EventBufferCapacity {
    type Error = crate::Error;

    fn try_from(value: usize) -> Result<Self, Self::Error> {
        if Self::is_valid(value) {
            Ok(Self(value))
        } else {
            Err(crate::Error::new(INVALID_EVENT_BUFFER_CAPACITY))
        }
    }
}

/// Validated denominator for object-consistent event sampling.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub struct EventSampling(usize);

impl EventSampling {
    /// Records every object.
    pub const ALL: Self = Self(1);

    /// Creates the default sampling policy, which records every object.
    #[must_use]
    pub const fn new() -> Self {
        Self::ALL
    }

    /// Validates a one-in-`value` sampling denominator.
    ///
    /// Returns `None` when `value` is outside `1..=1_048_576`.
    #[must_use]
    pub const fn one_in(value: usize) -> Option<Self> {
        if value != 0 && value <= MAX_EVENT_SAMPLING_ONE_IN {
            Some(Self(value))
        } else {
            None
        }
    }

    /// Returns the sampling denominator.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }

    fn includes(self, object_id: ObjectId) -> bool {
        let mut mixed = object_id.get().wrapping_add(0x9e37_79b9_7f4a_7c15);
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^= mixed >> 31;
        // #[gamma::skip(expr.decrement, reason = "EventSampling validates its private denominator to at most 1048576, so conversion to u64 cannot use this fallback")]
        let denominator = u64::try_from(self.0).unwrap_or(u64::MAX);
        if denominator.is_power_of_two() {
            mixed & (denominator - 1) == 0
        } else {
            mixed <= u64::MAX / denominator
        }
    }
}

impl Default for EventSampling {
    #[cfg_attr(coverage_nightly, coverage(off))] // Delegates to ALL; a direct test would only restate that definition.
    fn default() -> Self {
        Self::ALL
    }
}

impl TryFrom<usize> for EventSampling {
    type Error = crate::Error;

    fn try_from(value: usize) -> Result<Self, Self::Error> {
        Self::one_in(value).ok_or_else(|| crate::Error::new(INVALID_EVENT_SAMPLING))
    }
}

/// Lightweight runtime recorder counters.
#[cfg(any(test, feature = "monitor"))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Statistics {
    /// Threads that emitted events in the current recording session.
    pub(crate) thread_count: u64,
    /// Events emitted in the current recording session.
    pub(crate) total_events: u64,
    /// Events currently retained across thread rings.
    pub(crate) retained_events: u64,
    /// Events overwritten across thread rings.
    pub(crate) lost_events: u64,
    /// Configured event capacity for each newly active thread.
    pub(crate) event_capacity_per_thread: u64,
    /// Memory currently retained by recorder metadata and event buffers.
    pub(crate) allocated_bytes: u64,
    /// Policies used by the active recording session.
    pub(crate) recording: Policies,
}

#[cfg(any(test, feature = "monitor"))]
pub(crate) struct Activity {
    pub(crate) statistics: Statistics,
    pub(crate) session_id: u64,
    pub(crate) class_events: [u64; 6],
    pub(crate) threads: Vec<ThreadStatistics>,
}

#[cfg(any(test, feature = "monitor"))]
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct ThreadStatistics {
    pub(crate) thread_id: ThreadId,
    pub(crate) name: String,
    pub(crate) total_events: u64,
    pub(crate) retained_events: u64,
    pub(crate) lost_events: u64,
    pub(crate) event_capacity: u64,
    pub(crate) retired: bool,
}

pub(crate) const MAX_STACK_FRAMES: usize = 24;
const MAX_THREAD_NAME_LEN: usize = 64;
const RECORDING_ENABLED: u8 = 1;
const BACKTRACES_ENABLED: u8 = 1 << 1;
const SAMPLING_SHIFT: u32 = 8;
const SAMPLING_MASK: u64 = (1 << 21) - 1;

static EVENT_CAPACITY: AtomicU64 = AtomicU64::new(EventBufferCapacity::DEFAULT.exponent() as u64);
static ALLOCATION_POLICY: AtomicU64 = AtomicU64::new(0);
static GENERAL_POLICY: AtomicU64 = AtomicU64::new(0);
static ARC_DEREFERENCE_POLICY: AtomicU64 = AtomicU64::new(0);
static RUNTIME_TASK_POLICY: AtomicU64 = AtomicU64::new(0);
static IO_POLICY: AtomicU64 = AtomicU64::new(0);
static CACHE_POLICY: AtomicU64 = AtomicU64::new(0);
static RETIRED_RINGS: Mutex<RetiredRings> = Mutex::new(RetiredRings::empty());
static CONFIGURATION_LOCKED: AtomicBool = AtomicBool::new(false);
static ACTIVE_SESSION: AtomicU64 = AtomicU64::new(0);
static LAST_SESSION: AtomicU64 = AtomicU64::new(0);
// Stop and partially completed clears reset counters without changing the
// recording observation retained by snapshot sources.
static ACTIVITY_GENERATION: AtomicU64 = AtomicU64::new(0);
static LAST_ALLOCATION_POLICY: AtomicU64 = AtomicU64::new(0);
static LAST_GENERAL_POLICY: AtomicU64 = AtomicU64::new(0);
static LAST_ARC_DEREFERENCE_POLICY: AtomicU64 = AtomicU64::new(0);
static LAST_RUNTIME_TASK_POLICY: AtomicU64 = AtomicU64::new(0);
static LAST_IO_POLICY: AtomicU64 = AtomicU64::new(0);
static LAST_CACHE_POLICY: AtomicU64 = AtomicU64::new(0);
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
static NEXT_THREAD_ID: AtomicU64 = AtomicU64::new(1);
static RECORDERS: AtomicPtr<ThreadRecorder> = AtomicPtr::new(ptr::null_mut());
#[cfg(test)]
pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(all(test, miri))]
fn test_event_buffer_capacity() -> EventBufferCapacity {
    EventBufferCapacity(MIN_EVENT_CAPACITY_PER_THREAD)
}

#[cfg(all(test, not(miri)))]
fn test_event_buffer_capacity() -> EventBufferCapacity {
    EventBufferCapacity::DEFAULT
}

#[cfg(test)]
pub(crate) fn test_configuration() -> Configuration {
    // Tests that care about capacity select it explicitly. Other tests need
    // only one complete recorder lifecycle, so Miri does not benefit from
    // initializing the production-sized 65,536-slot ring.
    Configuration::default().event_capacity_per_thread(test_event_buffer_capacity())
}

thread_local! {
    static SUPPRESSION_DEPTH: Cell<usize> = const { Cell::new(0) };
    static LOCAL_RECORDER: LocalRecorder = const { LocalRecorder::new() };
    static RECORDER_THREAD_ID: Cell<u64> = const { Cell::new(0) };
}

/// Runtime telemetry configuration.
///
/// With the `serde` feature, omitted fields use their defaults and unknown
/// fields are ignored for forward compatibility. Serialized output includes
/// default values. Sampling is a numeric denominator. Buffer capacity is a
/// numeric event count.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(any(test, feature = "serde"), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(test, feature = "serde"), serde(default))]
#[non_exhaustive]
pub struct Configuration {
    /// Recording policies for all independently selectable event classes.
    #[cfg_attr(any(test, feature = "serde"), serde(flatten))]
    pub policies: Policies,
    /// Events retained by each participating thread. The default is 65,536.
    pub event_capacity_per_thread: EventBufferCapacity,
}

impl Configuration {
    /// Creates the default configuration with recording disabled.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            policies: Policies::new(),
            event_capacity_per_thread: EventBufferCapacity::DEFAULT,
        }
    }

    /// Enables every recording policy with backtrace capture and no sampling.
    #[must_use]
    pub const fn full() -> Self {
        let enabled = Policy::enabled().capture_backtraces(true);
        Self::new()
            .allocations(enabled)
            .general_events(enabled)
            .arc_dereferences(enabled)
            .runtime_tasks(enabled)
            .io(enabled)
            .cache(enabled)
    }

    /// Sets all recording policies.
    #[must_use]
    pub const fn policies(mut self, policies: Policies) -> Self {
        self.policies = policies;
        self
    }

    /// Sets the allocation lifecycle policy.
    #[must_use]
    pub const fn allocations(mut self, policy: Policy) -> Self {
        self.policies.allocations = policy;
        self
    }

    /// Sets the ordinary primitive-event policy.
    #[must_use]
    pub const fn general_events(mut self, policy: Policy) -> Self {
        self.policies.general_events = policy;
        self
    }

    /// Sets the Arc dereference policy.
    #[must_use]
    pub const fn arc_dereferences(mut self, policy: Policy) -> Self {
        self.policies.arc_dereferences = policy;
        self
    }

    /// Sets the runtime task and scheduling-event policy.
    #[must_use]
    pub const fn runtime_tasks(mut self, policy: Policy) -> Self {
        self.policies.runtime_tasks = policy;
        self
    }

    /// Sets the I/O primitive operation policy.
    #[must_use]
    pub const fn io(mut self, policy: Policy) -> Self {
        self.policies.io = policy;
        self
    }

    /// Sets the cache operation policy.
    #[must_use]
    pub const fn cache(mut self, policy: Policy) -> Self {
        self.policies.cache = policy;
        self
    }

    /// Sets the event capacity for each participating thread.
    #[must_use]
    pub const fn event_capacity_per_thread(mut self, capacity: EventBufferCapacity) -> Self {
        self.event_capacity_per_thread = capacity;
        self
    }
}

impl Default for Configuration {
    fn default() -> Self {
        Self::new()
    }
}

/// Recording controls for one event class.
///
/// Serialization is available with the `serde` feature.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(any(test, feature = "serde"), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(test, feature = "serde"), serde(default))]
#[non_exhaustive]
pub struct Policy {
    /// Whether events in this class are recorded.
    pub enabled: bool,
    /// Whether configured events capture instruction-pointer backtraces.
    pub capture_backtraces: bool,
    /// Records all events for approximately one in every X distinct object identities.
    pub event_sampling: EventSampling,
}

impl Policy {
    /// Creates the default policy with recording disabled.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            enabled: false,
            capture_backtraces: false,
            event_sampling: EventSampling::ALL,
        }
    }

    /// Records every object without configured backtraces.
    #[must_use]
    pub const fn enabled() -> Self {
        let mut policy = Self::new();
        policy.enabled = true;
        policy
    }

    /// Sets whether configured events capture backtraces.
    #[must_use]
    pub const fn capture_backtraces(mut self, capture: bool) -> Self {
        self.capture_backtraces = capture;
        self
    }

    /// Sets the object-consistent sampling policy.
    #[must_use]
    pub const fn event_sampling(mut self, sampling: EventSampling) -> Self {
        self.event_sampling = sampling;
        self
    }
}

/// Recording policies for all independently selectable event classes.
///
/// Serialization is available with the `serde` feature.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(any(test, feature = "serde"), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(test, feature = "serde"), serde(default))]
#[non_exhaustive]
pub struct Policies {
    /// Allocation lifecycle policy.
    pub allocations: Policy,
    /// Ordinary primitive-event policy.
    pub general_events: Policy,
    /// Arc dereference policy.
    pub arc_dereferences: Policy,
    /// Runtime task and scheduling-event policy.
    pub runtime_tasks: Policy,
    /// I/O primitive operation policy.
    pub io: Policy,
    /// Cache operation policy.
    pub cache: Policy,
}

impl Policies {
    /// Creates default policies with recording disabled for every event class.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            allocations: Policy::new(),
            general_events: Policy::new(),
            arc_dereferences: Policy::new(),
            runtime_tasks: Policy::new(),
            io: Policy::new(),
            cache: Policy::new(),
        }
    }

    /// Sets the allocation lifecycle policy.
    #[must_use]
    pub const fn allocations(mut self, policy: Policy) -> Self {
        self.allocations = policy;
        self
    }

    /// Sets the ordinary primitive-event policy.
    #[must_use]
    pub const fn general_events(mut self, policy: Policy) -> Self {
        self.general_events = policy;
        self
    }

    /// Sets the Arc dereference policy.
    #[must_use]
    pub const fn arc_dereferences(mut self, policy: Policy) -> Self {
        self.arc_dereferences = policy;
        self
    }

    /// Sets the runtime task and scheduling-event policy.
    #[must_use]
    pub const fn runtime_tasks(mut self, policy: Policy) -> Self {
        self.runtime_tasks = policy;
        self
    }

    /// Sets the I/O primitive operation policy.
    #[must_use]
    pub const fn io(mut self, policy: Policy) -> Self {
        self.io = policy;
        self
    }

    /// Sets the cache operation policy.
    #[must_use]
    pub const fn cache(mut self, policy: Policy) -> Self {
        self.cache = policy;
        self
    }
}

impl Default for Policies {
    fn default() -> Self {
        Self::new()
    }
}

impl Default for Policy {
    fn default() -> Self {
        Self::new()
    }
}

/// Returns whether a category is enabled and not suppressed on this thread.
///
/// [`crate::record`] already checks this before building an event.
/// Integrations also use this query to skip event-only work outside the builder.
/// A concurrent configuration change can still prevent an event from being accepted.
#[must_use]
#[expect(
    clippy::inline_always,
    reason = "force the disabled allocator/runtime gate into callers rather than leave an optional out-of-line call"
)]
#[inline(always)]
pub fn is_enabled(class: EventClass) -> bool {
    policy_enabled(policy_atomic(class).load(Ordering::Relaxed)) && !is_suppressed()
}

/// Reads the private active recorder epoch for internal assertions.
#[must_use]
#[cfg(test)]
pub(crate) fn generation() -> Option<Generation> {
    NonZeroU64::new(ACTIVE_SESSION.load(Ordering::Acquire))
}

/// Builds an event and returns the generation that accepts it.
///
/// This follows the same policies as [`crate::record`]. The accepted epoch is
/// private recorder bookkeeping, not a task identity or a source observation.
/// Returns `None` for disabled, suppressed, skipped, sampled-out, or rejected events.
///
/// # Panics
///
/// Propagates a panic from `build`.
pub(crate) fn try_record(class: EventClass, build: impl FnOnce() -> Option<Record>) -> Option<Generation> {
    let policy = policy_atomic(class).load(Ordering::Relaxed);
    if !policy_enabled(policy) {
        return None;
    }
    try_record_enabled(class, build, policy)
}

type Generation = NonZeroU64;

/// Configures runtime event recording for the process.
pub(crate) fn configure(configuration: Configuration) {
    let _lock = ConfigurationLock::acquire();
    // #[gamma::skip(call_result.default, reason = "configure_locked returns unit and default_after preserves all configuration stores")]
    configure_locked(configuration);
}

#[cfg(any(test, feature = "monitor"))]
pub(crate) fn try_configure(configuration: Configuration) -> Result<(), crate::Error> {
    let _lock = ConfigurationLock::acquire_until_or_error(
        wait_deadline(),
        "seismograph recording configuration timed out waiting for another operation",
    )?;
    // #[gamma::skip(call_result.default, tag = "equivalent", reason = "default_after still applies the full recorder configuration and returns the same unit value.")]
    configure_locked(configuration);
    Ok(())
}

fn configure_locked(configuration: Configuration) {
    let policies = configuration.policies;
    let allocation_policy = encode_policy(policies.allocations);
    let general_policy = encode_policy(policies.general_events);
    let arc_dereference_policy = encode_policy(policies.arc_dereferences);
    let runtime_task_policy = encode_policy(policies.runtime_tasks);
    let io_policy = encode_policy(policies.io);
    let cache_policy = encode_policy(policies.cache);
    let capacity = u64::from(configuration.event_capacity_per_thread.exponent());
    let enabled = policies.allocations.enabled
        || policies.general_events.enabled
        || policies.arc_dereferences.enabled
        || policies.runtime_tasks.enabled
        || policies.io.enabled
        || policies.cache.enabled;
    let changed = EVENT_CAPACITY.load(Ordering::Acquire) != capacity
        || ALLOCATION_POLICY.load(Ordering::Acquire) != allocation_policy
        || GENERAL_POLICY.load(Ordering::Acquire) != general_policy
        || ARC_DEREFERENCE_POLICY.load(Ordering::Acquire) != arc_dereference_policy
        || RUNTIME_TASK_POLICY.load(Ordering::Acquire) != runtime_task_policy
        || IO_POLICY.load(Ordering::Acquire) != io_policy
        || CACHE_POLICY.load(Ordering::Acquire) != cache_policy;
    if !changed {
        // #[gamma::skip(cond.always_false, reason = "ConfigurationLock excludes transitions, and unchanged disabled policies imply ACTIVE_SESSION was already cleared; the only nonzero publishers require enabled policies")]
        if !enabled {
            // #[gamma::skip(stmt.delete_call, reason = "unchanged disabled policies under ConfigurationLock already imply ACTIVE_SESSION is zero; no observer proceeds past a zero session")]
            ACTIVE_SESSION.store(0, Ordering::SeqCst);
        }
        return;
    }
    ACTIVE_SESSION.store(0, Ordering::SeqCst);
    EVENT_CAPACITY.store(capacity, Ordering::SeqCst);
    ALLOCATION_POLICY.store(allocation_policy, Ordering::SeqCst);
    GENERAL_POLICY.store(general_policy, Ordering::SeqCst);
    ARC_DEREFERENCE_POLICY.store(arc_dereference_policy, Ordering::SeqCst);
    RUNTIME_TASK_POLICY.store(runtime_task_policy, Ordering::SeqCst);
    IO_POLICY.store(io_policy, Ordering::SeqCst);
    CACHE_POLICY.store(cache_policy, Ordering::SeqCst);
    if enabled {
        let session = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
        LAST_ALLOCATION_POLICY.store(allocation_policy, Ordering::Release);
        LAST_GENERAL_POLICY.store(general_policy, Ordering::Release);
        LAST_ARC_DEREFERENCE_POLICY.store(arc_dereference_policy, Ordering::Release);
        LAST_RUNTIME_TASK_POLICY.store(runtime_task_policy, Ordering::Release);
        LAST_IO_POLICY.store(io_policy, Ordering::Release);
        LAST_CACHE_POLICY.store(cache_policy, Ordering::Release);
        LAST_SESSION.store(session, Ordering::Release);
        ACTIVITY_GENERATION.store(session, Ordering::Release);
        ACTIVE_SESSION.store(session, Ordering::Release);
    }
}

/// Returns the active runtime telemetry configuration.
#[cfg(any(test, feature = "monitor"))]
#[must_use]
pub(crate) fn configuration() -> Configuration {
    Configuration::new()
        .allocations(decode_policy(ALLOCATION_POLICY.load(Ordering::Acquire)))
        .general_events(decode_policy(GENERAL_POLICY.load(Ordering::Acquire)))
        .arc_dereferences(decode_policy(ARC_DEREFERENCE_POLICY.load(Ordering::Acquire)))
        .runtime_tasks(decode_policy(RUNTIME_TASK_POLICY.load(Ordering::Acquire)))
        .io(decode_policy(IO_POLICY.load(Ordering::Acquire)))
        .cache(decode_policy(CACHE_POLICY.load(Ordering::Acquire)))
        .event_capacity_per_thread(decode_capacity(EVENT_CAPACITY.load(Ordering::Acquire)))
}

/// Reads recorder counters without copying retained events.
#[cfg(test)]
#[must_use]
pub(crate) fn statistics() -> Statistics {
    try_statistics().unwrap_or_else(|_error| Statistics {
        event_capacity_per_thread: u64::try_from(configuration().event_capacity_per_thread.get()).unwrap_or(u64::MAX),
        recording: last_recording_policies(),
        ..Statistics::default()
    })
}

#[cfg(any(test, feature = "monitor"))]
pub(crate) fn try_statistics() -> Result<Statistics, crate::Error> {
    statistics_with(read_activity)
}

#[cfg(any(test, feature = "monitor"))]
fn statistics_with(read: impl FnOnce(bool) -> Result<Activity, crate::Error>) -> Result<Statistics, crate::Error> {
    read(false).map(|activity| activity.statistics)
}

/// Reads counters without copying ring payloads or invoking snapshot sources.
#[cfg(any(test, feature = "monitor"))]
pub(crate) fn try_activity() -> Result<Activity, crate::Error> {
    read_activity(true)
}

#[cfg(any(test, feature = "monitor"))]
fn read_activity(include_threads: bool) -> Result<Activity, crate::Error> {
    let _suppression = SuppressionGuard::enter();
    read_activity_until(include_threads, wait_deadline())
}

#[cfg(any(test, feature = "monitor"))]
fn read_activity_until(include_threads: bool, deadline: Instant) -> Result<Activity, crate::Error> {
    // Keep counters, policies, and session identity on the same side of every
    // configuration/reset boundary, without quiescing concurrent event writers.
    let _configuration =
        ConfigurationLock::acquire_until_or_error(deadline, "seismograph recorder statistics timed out waiting for configuration")?;
    let session = LAST_SESSION.load(Ordering::Acquire);
    let capacity = configuration().event_capacity_per_thread;
    let mut activity = Activity {
        statistics: Statistics {
            // #[gamma::skip(expr.decrement, reason = "validated event capacities are at most 1048576, so conversion to u64 cannot use this fallback")]
            event_capacity_per_thread: u64::try_from(capacity.get()).unwrap_or(u64::MAX),
            recording: last_recording_policies(),
            ..Statistics::default()
        },
        session_id: ACTIVITY_GENERATION.load(Ordering::Acquire),
        class_events: [0; 6],
        threads: Vec::new(),
    };
    let mut recorder = RECORDERS.load(Ordering::Acquire);
    while !recorder.is_null() {
        // SAFETY: published recorders are retained for process lifetime.
        let current = unsafe { &*recorder };
        let _ring = current
            .ring_lock_until(deadline)
            .ok_or_else(|| crate::Error::new("seismograph recorder statistics timed out waiting for an event ring"))?;
        let ring_capacity = current.ring().map_or(0, Ring::capacity);
        activity.statistics.allocated_bytes = activity.statistics.allocated_bytes.saturating_add(
            // #[gamma::skip(expr.decrement, reason = "the source is a usize and all supported targets have at most 64-bit pointers, so conversion to u64 cannot use this fallback")]
            u64::try_from(std::mem::size_of::<ThreadRecorder>() + ring_capacity * std::mem::size_of::<Slot>()).unwrap_or(u64::MAX),
        );
        if session != 0 && current.session.load(Ordering::Acquire) == session {
            // #[gamma::skip(expr.decrement, reason = "write_index is usize on supported 32-bit and 64-bit targets and therefore always fits u64")]
            let total_events = u64::try_from(current.write_index.load(Ordering::Acquire)).unwrap_or(u64::MAX);
            // #[gamma::skip(expr.decrement, reason = "ring_capacity is usize on supported 32-bit and 64-bit targets and therefore always fits u64")]
            let retained_events = total_events.min(u64::try_from(ring_capacity).unwrap_or(u64::MAX));
            let lost_events = total_events.saturating_sub(retained_events);
            activity.statistics.thread_count = activity.statistics.thread_count.saturating_add(1);
            activity.statistics.total_events = activity.statistics.total_events.saturating_add(total_events);
            activity.statistics.retained_events = activity.statistics.retained_events.saturating_add(retained_events);
            activity.statistics.lost_events = activity.statistics.lost_events.saturating_add(lost_events);
        }
        if include_threads && session != 0 && current.activity_session.load(Ordering::Acquire) == session {
            let mut total_events = 0_u64;
            for (total, count) in activity.class_events.iter_mut().zip(&current.class_events) {
                let count = count.load(Ordering::Relaxed);
                *total = total.saturating_add(count);
                total_events = total_events.saturating_add(count);
            }
            // #[gamma::skip(expr.decrement, reason = "ring_capacity is usize on supported 32-bit and 64-bit targets and therefore always fits u64")]
            let event_capacity = u64::try_from(ring_capacity).unwrap_or(u64::MAX);
            let retained_events = total_events.min(event_capacity);
            activity.threads.push(ThreadStatistics {
                thread_id: current.thread_id,
                name: String::from_utf8_lossy(&current.thread_name[..current.thread_name_len]).into_owned(),
                total_events,
                retained_events,
                lost_events: total_events.saturating_sub(retained_events),
                event_capacity,
                retired: current.retired.load(Ordering::Acquire),
            });
        }
        recorder = current.next.load(Ordering::Acquire);
    }
    Ok(activity)
}

// Keep TLS access and event construction out of disabled callers, even under LTO.
#[cold]
#[inline(never)]
fn try_record_enabled(class: EventClass, event: impl FnOnce() -> Option<Record>, policy: u64) -> Option<Generation> {
    if is_suppressed() {
        return None;
    }
    let session = ACTIVE_SESSION.load(Ordering::Relaxed);
    if session == 0 {
        return None;
    }
    let record = event()?;
    // #[gamma::skip(expr.decrement, expr.increment, reason = "this policy was checked enabled, so its low byte is 1 or 3; adding or subtracting one cannot change the denominator stored above bit 7, and decode_sampling ignores the low byte")]
    if record.class() != class || !decode_sampling(policy).includes(record.sampling_object_id()) {
        return None;
    }
    let capacity = EVENT_CAPACITY.load(Ordering::Relaxed);
    record_enabled(session, class, record, policy, capacity)
        .then(|| NonZeroU64::new(session).expect("session was checked as nonzero before the event builder ran"))
}

#[cold]
fn record_enabled(session: u64, class: EventClass, record: Record, policy: u64, capacity: u64) -> bool {
    record_enabled_with_recorder(try_local_recorder(), session, class, record, policy, capacity)
}

fn record_enabled_with_recorder(
    recorder: Option<*const ThreadRecorder>,
    session: u64,
    class: EventClass,
    mut record: Record,
    policy: u64,
    capacity: u64,
) -> bool {
    let Some(recorder) = recorder else {
        return false;
    };
    // SAFETY: recorders are allocated through System, published once, and
    // intentionally retained for process lifetime.
    let recorder = unsafe { &*recorder };
    let _writer = activate_writer(recorder);
    if policy_atomic(class).load(Ordering::SeqCst) != policy
        || EVENT_CAPACITY.load(Ordering::SeqCst) != capacity
        || ACTIVE_SESSION.load(Ordering::SeqCst) != session
    {
        return false;
    }
    let (frames, frame_count) = capture_frames_with(record.backtrace, policy, capture_stack);
    let location = record.location.take();
    recorder.record(session, decode_capacity(capacity), &record, location, frames, frame_count)
}

fn backtrace_capture_enabled(policy: EventBacktraceCapture, runtime_policy: u64) -> bool {
    policy_enabled(runtime_policy)
        && match policy {
            // #[gamma::skip(expr.decrement, reason = "the preceding policy_enabled guard proves bit 0 is set; subtracting one clears only that bit and cannot change the backtrace flag at bit 1")]
            EventBacktraceCapture::Configured => policy_backtraces(runtime_policy),
            EventBacktraceCapture::Never => false,
            EventBacktraceCapture::Always => true,
        }
}

fn capture_frames_with(
    policy: EventBacktraceCapture,
    runtime_policy: u64,
    capture: impl FnOnce() -> ([u64; MAX_STACK_FRAMES], u8),
) -> ([u64; MAX_STACK_FRAMES], u8) {
    if backtrace_capture_enabled(policy, runtime_policy) {
        let _suppression = SuppressionGuard::enter();
        capture()
    } else {
        (
            // #[gamma::skip(literal.int_increment, reason = "the paired frame count is zero and ThreadRecorder::record only exposes the prefix selected by that count")]
            [0; MAX_STACK_FRAMES],
            0,
        )
    }
}

fn captured_addresses(frames: [u64; MAX_STACK_FRAMES], frame_count: u8) -> Vec<Address> {
    frames[..usize::from(frame_count)].iter().copied().map(Address::new).collect()
}

fn activate_writer(recorder: &ThreadRecorder) -> WriterActiveGuard<'_> {
    recorder.writer_active.store(true, Ordering::SeqCst);
    WriterActiveGuard { recorder }
}

/// Captures all currently retained runtime events.
#[cfg(test)]
#[must_use]
pub(crate) fn snapshot(disposition: crate::snapshot::EventBufferDisposition) -> Option<Events> {
    try_snapshot(disposition).ok().flatten()
}

pub(crate) fn try_snapshot(disposition: crate::snapshot::EventBufferDisposition) -> Result<Option<Events>, crate::Error> {
    try_snapshot_until(disposition, wait_deadline)
}

fn try_snapshot_until(
    disposition: crate::snapshot::EventBufferDisposition,
    mut deadline: impl FnMut() -> Instant,
) -> Result<Option<Events>, crate::Error> {
    let _suppression = SuppressionGuard::enter();
    try_snapshot_with_configuration_deadline(disposition, deadline())
}

fn try_snapshot_with_configuration_deadline(
    disposition: crate::snapshot::EventBufferDisposition,
    deadline: Instant,
) -> Result<Option<Events>, crate::Error> {
    if disposition != crate::snapshot::EventBufferDisposition::Retain {
        return reset_event_buffers(disposition, true);
    }
    let _configuration = ConfigurationLock::acquire_until_or_error(deadline, "seismograph snapshot timed out waiting for configuration")?;
    let session = LAST_SESSION.load(Ordering::Acquire);
    if session == 0 {
        return Ok(None);
    }
    snapshot_from_recorders_until(session, RECORDERS.load(Ordering::Acquire), deadline)
}

#[cfg(test)]
fn snapshot_from_recorders(session: u64, recorder: *mut ThreadRecorder) -> Option<Events> {
    snapshot_from_recorders_until(session, recorder, wait_deadline()).ok().flatten()
}

fn snapshot_from_recorders_until(session: u64, recorder: *mut ThreadRecorder, deadline: Instant) -> Result<Option<Events>, crate::Error> {
    snapshot_from_recorders_until_with(session, recorder, deadline, ThreadRecorder::snapshot_until)
}

/// Captures all recorders without consuming any retained event ring.
#[cfg(any(test, feature = "test-util"))]
fn inspect_from_recorders_until(session: u64, recorder: *mut ThreadRecorder, deadline: Instant) -> Result<Option<Events>, crate::Error> {
    snapshot_from_recorders_until_with(session, recorder, deadline, ThreadRecorder::inspect_until)
}

/// Captures recorder snapshots by using the supplied non-consuming or releasing path.
fn snapshot_from_recorders_until_with(
    session: u64,
    mut recorder: *mut ThreadRecorder,
    deadline: Instant,
    snapshot_recorder: impl Fn(&ThreadRecorder, Instant) -> Option<ThreadSnapshot>,
) -> Result<Option<Events>, crate::Error> {
    if recorder.is_null() {
        return Ok(None);
    }
    let mut snapshot = Events {
        clock: EventClock::CURRENT,
        recording: last_recording_policies(),
        ..Events::default()
    };
    while !recorder.is_null() {
        // SAFETY: published recorders are retained for process lifetime.
        let current = unsafe { &*recorder };
        if current.session.load(Ordering::Acquire) == session {
            let thread = snapshot_recorder(current, deadline)
                .ok_or_else(|| crate::Error::new("seismograph snapshot timed out waiting for an event recorder"))?;
            snapshot.total_events = snapshot.total_events.saturating_add(thread.log.total_events);
            snapshot.lost_events = snapshot.lost_events.saturating_add(thread.log.lost_events);
            snapshot.threads.push(thread.log);
            snapshot.events.extend(thread.events);
        }
        // #[gamma::skip(stmt.delete_assign, tag = "outofmem", reason = "November 4 campaign: this mutation exceeded the memory limit")]
        recorder = current.next.load(Ordering::Acquire);
    }
    Ok(Some(snapshot))
}

/// Returns whether telemetry-internal work is suppressed on this thread.
#[must_use]
fn is_suppressed() -> bool {
    suppression_active_with(|| SUPPRESSION_DEPTH.try_with(|depth| depth.get() != 0))
}

fn suppression_active_with<E>(read: impl FnOnce() -> Result<bool, E>) -> bool {
    read().unwrap_or(true)
}

/// Returns the current thread's process-unique recorder identity.
///
/// Calling this function initializes the thread-local recorder when necessary.
/// The identity remains available after the thread's event recorder retires.
#[must_use]
pub fn thread_id() -> ThreadId {
    // #[gamma::skip(call_result.default, reason = "default_after still initializes the recorder; ThreadRecorder::new takes its identity from cached_thread_id, so the fallback returns that same identity")]
    if let Some(recorder) = try_local_recorder() {
        // SAFETY: Published recorders remain allocated for the process lifetime.
        return unsafe { &*recorder }.thread_id;
    }
    cached_thread_id()
}

/// Returns this thread's retained events for test assertions without reading other recorders or snapshot sources.
///
/// The events remain in the recorder after this call.
///
/// # Errors
///
/// Returns an error if this thread's recorder cannot be captured before the recorder deadline.
///
/// # Panics
///
/// Panics if the thread-local recorder is being destroyed.
#[cfg(any(test, feature = "test-util"))]
#[cfg_attr(docsrs, doc(cfg(feature = "test-util")))]
pub fn current_thread_events() -> Result<Vec<Event>, crate::Error> {
    current_thread_events_until(wait_deadline())
}

/// Returns retained events from active and exited threads without encoding a snapshot.
///
/// The call retains every event ring for later observations.
///
/// # Errors
///
/// Returns an error if a recorder cannot be captured before the recorder deadline.
#[cfg(any(test, feature = "test-util"))]
#[cfg_attr(docsrs, doc(cfg(feature = "test-util")))]
pub fn all_thread_events() -> Result<Vec<Event>, crate::Error> {
    all_thread_events_until(wait_deadline())
}

/// Captures all events before the supplied recorder deadline.
#[cfg(any(test, feature = "test-util"))]
fn all_thread_events_until(deadline: Instant) -> Result<Vec<Event>, crate::Error> {
    Ok(inspect_all_thread_events_until(deadline)?.map_or_else(Vec::new, |events| events.events))
}

/// Captures events before the supplied deadline without releasing retained rings from exited threads.
#[cfg(any(test, feature = "test-util"))]
fn inspect_all_thread_events_until(deadline: Instant) -> Result<Option<Events>, crate::Error> {
    let _suppression = SuppressionGuard::enter();
    let _configuration = ConfigurationLock::acquire_until_or_error(deadline, "seismograph snapshot timed out waiting for configuration")?;
    let session = LAST_SESSION.load(Ordering::Acquire);
    // #[gamma::skip(cond.always_false, reason = "without a configured session every recorder event set is empty, so scanning the process-lifetime recorder list produces the same contractual result")]
    if session == 0 {
        return Ok(None);
    }
    inspect_from_recorders_until(session, RECORDERS.load(Ordering::Acquire), deadline)
}

#[cfg(any(test, feature = "test-util"))]
fn current_thread_events_until(deadline: Instant) -> Result<Vec<Event>, crate::Error> {
    let _suppression = SuppressionGuard::enter();
    LOCAL_RECORDER.with(|local| {
        let recorder = initialize_local_recorder(local);
        // SAFETY: published recorders remain allocated for the process lifetime.
        let recorder = unsafe { &*recorder };
        recorder
            .snapshot_until(deadline)
            .map(|snapshot| snapshot.events)
            .ok_or_else(|| crate::Error::new("seismograph snapshot timed out waiting for the current thread's event recorder"))
    })
}

fn cached_thread_id() -> ThreadId {
    cached_thread_id_with(&NEXT_THREAD_ID)
}

fn cached_thread_id_with(next_thread_id: &AtomicU64) -> ThreadId {
    let cached = RECORDER_THREAD_ID.get();
    if cached != 0 {
        return ThreadId::new(cached);
    }
    // This counter allocates identities only. It publishes no associated data.
    let id = next_thread_id.fetch_add(1, Ordering::Relaxed);
    RECORDER_THREAD_ID.set(id);
    ThreadId::new(id)
}

/// Converts a return address for lookup without changing its recorded identity.
pub(crate) const fn symbol_lookup_address(address: Address) -> Address {
    #[cfg(windows)]
    {
        Address::new(address.get().saturating_sub(1))
    }
    #[cfg(not(windows))]
    {
        address
    }
}

/// Runs synchronous work without recording events on this thread.
///
/// Nested calls remain suppressed until the outer call returns. Recording is
/// restored when `operation` returns or unwinds. Other threads are not affected.
/// Returning a future does not suppress its later execution.
///
/// # Panics
///
/// Propagates a panic from `operation`.
pub fn without_recording<R>(operation: impl FnOnce() -> R) -> R {
    let _suppression = SuppressionGuard::enter();
    operation()
}

/// A thread-local guard that suppresses telemetry-internal operations.
#[derive(Debug)]
pub(crate) struct SuppressionGuard {
    entered: bool,
}

impl SuppressionGuard {
    /// Enters a nested telemetry-suppression scope.
    #[must_use]
    pub(crate) fn enter() -> Self {
        let entered = SUPPRESSION_DEPTH.try_with(|depth| depth.set(depth.get().saturating_add(1))).is_ok();
        Self { entered }
    }
}

impl Drop for SuppressionGuard {
    fn drop(&mut self) {
        let entered = usize::from(self.entered);
        let _ = SUPPRESSION_DEPTH.try_with(|depth| depth.set(depth.get().saturating_sub(entered)));
    }
}

struct ThreadRecorder {
    next: AtomicPtr<Self>,
    session: AtomicU64,
    activity_session: AtomicU64,
    thread_id: ThreadId,
    thread_name: [u8; MAX_THREAD_NAME_LEN],
    thread_name_len: usize,
    ring_locked: AtomicBool,
    ring: UnsafeCell<Option<Ring>>,
    ring_capacity: AtomicUsize,
    writer_active: AtomicBool,
    retired: AtomicBool,
    release_on_unlock: AtomicBool,
    write_index: AtomicUsize,
    class_events: [AtomicU64; 6],
}

struct WriterActiveGuard<'a> {
    recorder: &'a ThreadRecorder,
}

impl Drop for WriterActiveGuard<'_> {
    fn drop(&mut self) {
        self.recorder.writer_active.store(false, Ordering::Release);
    }
}

// SAFETY: the owning thread is the only event writer. Snapshots, resizing, and
// retirement serialize changes to `ring` with `ring_locked`, while individual
// slot payloads provide their own synchronization.
unsafe impl Sync for ThreadRecorder {}

impl ThreadRecorder {
    fn new() -> Self {
        let mut thread_name = [0; MAX_THREAD_NAME_LEN];
        let thread_name_len = std::thread::current().name().map_or(0, |name| {
            let bytes = name.as_bytes();
            let len = bytes.len().min(MAX_THREAD_NAME_LEN);
            thread_name[..len].copy_from_slice(&bytes[..len]);
            len
        });
        Self {
            next: AtomicPtr::new(ptr::null_mut()),
            session: AtomicU64::new(0),
            activity_session: AtomicU64::new(0),
            thread_id: ThreadId::new(NEXT_THREAD_ID.fetch_add(1, Ordering::Relaxed)),
            thread_name,
            thread_name_len,
            ring_locked: AtomicBool::new(false),
            ring: UnsafeCell::new(None),
            ring_capacity: AtomicUsize::new(0),
            writer_active: AtomicBool::new(false),
            retired: AtomicBool::new(false),
            release_on_unlock: AtomicBool::new(false),
            write_index: AtomicUsize::new(0),
            class_events: [const { AtomicU64::new(0) }; 6],
        }
    }

    fn record(
        &self,
        session: u64,
        capacity: EventBufferCapacity,
        record: &Record,
        location: Option<Location>,
        frames: [u64; MAX_STACK_FRAMES],
        frame_count: u8,
    ) -> bool {
        let deadline = wait_deadline();
        let new_session = self.session.load(Ordering::Relaxed) != session;
        if new_session && !self.begin_session_until(session, capacity, deadline) {
            return false;
        }
        let index = self.write_index.fetch_add(1, Ordering::Relaxed);
        // Match write_index's accepted sequence attempts, including slot timeouts.
        // Only this thread increments; reset paths either belong to this writer,
        // quiesce it with writer_active, or operate after retirement. Readers use
        // atomics because ring_lock does not exclude live counter updates.
        let count = &self.class_events[class_index(record.class())];
        count.store(count.load(Ordering::Relaxed).saturating_add(1), Ordering::Relaxed);
        let ring = self.ring().expect("begin_session installs an event ring");
        let slot = &ring.slots[index & ring.mask];
        let Some(_slot) = slot.lock_until(deadline) else {
            return false;
        };
        // SAFETY: the slot lock provides exclusive access to its payload.
        unsafe {
            *slot.data.get() = EventData {
                sequence: index as u64 + 1,
                timestamp: record.timestamp,
                kind: record.kind,
                payload: record.payload,
                location,
                frame_count,
                frames,
            };
        }
        true
    }

    #[cfg(test)]
    fn snapshot(&self) -> ThreadSnapshot {
        self.snapshot_until(wait_deadline())
            .unwrap_or_else(|| panic!("event recorder snapshot did not complete within {RECORDER_WAIT_TIMEOUT:?}"))
    }

    fn snapshot_until(&self, deadline: Instant) -> Option<ThreadSnapshot> {
        self.snapshot_until_with(deadline, true)
    }

    /// Captures this recorder without releasing a retained ring after inspection.
    #[cfg(any(test, feature = "test-util"))]
    fn inspect_until(&self, deadline: Instant) -> Option<ThreadSnapshot> {
        self.snapshot_until_with(deadline, false)
    }

    /// Captures the recorder and optionally releases a retired ring after reading it.
    fn snapshot_until_with(&self, deadline: Instant, release_retired: bool) -> Option<ThreadSnapshot> {
        let _ring = self.ring_lock_until(deadline)?;
        let total_events = self.write_index.load(Ordering::Acquire);
        let Some(ring) = self.ring() else {
            return Some(ThreadSnapshot {
                log: ThreadLog {
                    thread_id: self.thread_id,
                    total_events: 0,
                    lost_events: 0,
                    name: String::from_utf8_lossy(&self.thread_name[..self.thread_name_len]).into_owned(),
                },
                events: Vec::new(),
            });
        };
        let first = total_events.saturating_sub(ring.capacity());
        let events = self.snapshot_events_until(ring, first, total_events, deadline)?;
        let snapshot = ThreadSnapshot {
            log: ThreadLog {
                thread_id: self.thread_id,
                total_events: total_events as u64,
                lost_events: first as u64,
                name: String::from_utf8_lossy(&self.thread_name[..self.thread_name_len]).into_owned(),
            },
            events,
        };
        if release_retired {
            self.schedule_retired_snapshot_release(&RETIRED_RINGS);
        }
        Some(snapshot)
    }

    fn schedule_retired_snapshot_release(&self, storage: &Mutex<RetiredRings>) {
        if self.retired.load(Ordering::Acquire) {
            self.release_on_unlock.store(true, Ordering::Release);
            // #[gamma::skip(call_result.default, reason = "forget_retired_ring returns unit and default_after preserves its ring accounting update")]
            forget_retired_ring(storage, self);
        }
    }

    fn snapshot_events_until(&self, ring: &Ring, first: usize, total_events: usize, deadline: Instant) -> Option<Vec<Event>> {
        let mut events = Vec::with_capacity(total_events - first);
        for index in first..total_events {
            let slot = &ring.slots[index & ring.mask];
            let _slot = slot.lock_until(deadline)?;
            // SAFETY: the slot lock prevents the writer from modifying the
            // payload while it is read.
            let data = unsafe { &*slot.data.get() };
            if data.sequence == index as u64 + 1 {
                events.push(Event {
                    thread_id: self.thread_id,
                    sequence: EventSequence::new(data.sequence),
                    timestamp: data.timestamp,
                    kind: data.kind,
                    payload: data.payload,
                    call_stack: captured_addresses(data.frames, data.frame_count),
                    location: data.location.clone(),
                });
            }
        }
        Some(events)
    }

    #[cfg(test)]
    fn begin_session(&self, session: u64, capacity: EventBufferCapacity) {
        assert!(
            self.begin_session_until(session, capacity, wait_deadline()),
            "event recorder session did not begin within {RECORDER_WAIT_TIMEOUT:?}"
        );
    }

    fn begin_session_until(&self, session: u64, capacity: EventBufferCapacity, deadline: Instant) -> bool {
        let Some(_ring) = self.ring_lock_until(deadline) else {
            return false;
        };
        if self.ring().is_some_and(|ring| ring.capacity() == capacity.get()) {
            self.reset_counts();
            self.activity_session.store(session, Ordering::Release);
            self.session.store(session, Ordering::Release);
            // #[gamma::skip(stmt.delete_call, reason = "ring_lock excludes replacement/release and the reuse predicate proves this capacity was already published; retirement, its only production reader, runs on the owning writer thread")]
            self.ring_capacity.store(capacity.get(), Ordering::Release);
            return true;
        }
        let replacement = Ring::new(capacity);
        // SAFETY: the owning writer is the only caller that replaces a live
        // ring, and ring_lock excludes snapshots and retirement.
        unsafe {
            *self.ring.get() = Some(replacement);
        }
        self.reset_counts();
        self.activity_session.store(session, Ordering::Release);
        self.session.store(session, Ordering::Release);
        self.ring_capacity.store(capacity.get(), Ordering::Release);
        true
    }

    fn clear(&self, release: bool, deadline: Instant) -> bool {
        let Some(_ring) = self.ring_lock_until(deadline) else {
            return false;
        };
        self.reset_counts();
        self.session.store(0, Ordering::Release);
        if release {
            self.release_ring_locked(&RETIRED_RINGS);
        }
        true
    }

    #[cfg(test)]
    fn retire(&'static self, storage: &Mutex<RetiredRings>) {
        self.retire_with_budget(storage, RETIRED_RING_BUDGET_BYTES);
    }

    /// Publishes this recorder as retired under the supplied ring-memory limit.
    fn retire_with_budget(&'static self, storage: &Mutex<RetiredRings>, budget: usize) {
        self.retired.store(true, Ordering::Release);
        let ring_bytes = self
            .ring_capacity
            .load(Ordering::Acquire)
            .saturating_mul(std::mem::size_of::<Slot>());
        if ring_bytes != 0 {
            // #[gamma::skip(call_result.default, reason = "register_retired_ring_with_budget returns unit and default_after preserves its registration and budget enforcement")]
            register_retired_ring_with_budget(storage, self, ring_bytes, budget);
        }
    }

    #[cfg(test)]
    fn ring_lock(&self) -> RingLock<'_> {
        self.ring_lock_until(wait_deadline())
            .unwrap_or_else(|| panic!("event ring lock was not released within {RECORDER_WAIT_TIMEOUT:?}"))
    }

    fn ring_lock_until(&self, deadline: Instant) -> Option<RingLock<'_>> {
        self.ring_lock_until_with(deadline, wait_expired)
    }

    fn ring_lock_until_with(&self, deadline: Instant, mut expired: impl FnMut(Instant) -> bool) -> Option<RingLock<'_>> {
        while self
            .ring_locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            if
            // #[gamma::skip(call.replace_with_default, call_result.default, cond.always_false, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            expired(deadline) {
                return None;
            }
            // #[gamma::skip(call_result.default, reason = "recorder_spin returns unit; default_after still executes the pause")]
            recorder_spin();
        }
        Some(RingLock { recorder: self })
    }

    fn ring(&self) -> Option<&Ring> {
        // SAFETY: callers either own this recorder's writer context or hold
        // ring_lock. Ring replacement only occurs under those conditions.
        unsafe { (&*self.ring.get()).as_ref() }
    }

    fn release_ring_locked(&self, storage: &Mutex<RetiredRings>) {
        // #[gamma::skip(call_result.default, reason = "forget_retired_ring returns unit and default_after preserves its ring accounting update")]
        forget_retired_ring(storage, self);
        // Natural retirement releases only the ring. Activity counts and their
        // session identity remain in process-lifetime metadata for stable rates.
        self.write_index.store(0, Ordering::Relaxed);
        self.session.store(0, Ordering::Release);
        self.ring_capacity.store(0, Ordering::Release);
        // SAFETY: the caller holds ring_lock, excluding snapshots, resizing,
        // and retirement from accessing the ring concurrently.
        unsafe {
            *self.ring.get() = None;
        }
    }

    fn reset_counts(&self) {
        self.write_index.store(0, Ordering::Relaxed);
        self.activity_session.store(0, Ordering::Release);
        for count in &self.class_events {
            count.store(0, Ordering::Relaxed);
        }
    }

    fn release_retired_ring(&self, storage: &Mutex<RetiredRings>) {
        self.release_retired_ring_with(storage, |recorder| recorder.ring_lock_until(wait_deadline()));
    }

    fn release_retired_ring_with(&self, storage: &Mutex<RetiredRings>, acquire: impl FnOnce(&Self) -> Option<RingLock<'_>>) {
        self.release_on_unlock.store(true, Ordering::Release);
        // #[gamma::skip(call_result.default, reason = "forget_retired_ring returns unit and default_after preserves its ring accounting update")]
        forget_retired_ring(storage, self);
        let _ring = acquire(self);
    }
}

const fn class_index(class: EventClass) -> usize {
    match class {
        EventClass::Allocation => 0,
        EventClass::General => 1,
        EventClass::ArcDereference => 2,
        EventClass::RuntimeTask => 3,
        EventClass::Io => 4,
        EventClass::Cache => 5,
    }
}

struct RetiredRings {
    rings: VecDeque<(&'static ThreadRecorder, usize)>,
    allocated_bytes: usize,
}

impl RetiredRings {
    const fn empty() -> Self {
        Self {
            rings: VecDeque::new(),
            allocated_bytes: 0,
        }
    }
}

fn lock_retired_rings(storage: &Mutex<RetiredRings>) -> std::sync::MutexGuard<'_, RetiredRings> {
    storage.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
fn register_retired_ring(storage: &Mutex<RetiredRings>, recorder: &'static ThreadRecorder, ring_bytes: usize) {
    // #[gamma::skip(call_result.default, tag = "equivalent", reason = "register_retired_ring_with_budget returns unit.")]
    register_retired_ring_with_budget(
        storage,
        recorder,
        ring_bytes,
        // #[gamma::skip(expr.decrement, expr.increment, tag = "equivalent", reason = "Every ring_bytes is a multiple of size_of::<Slot>() * MIN_EVENT_CAPACITY_PER_THREAD, so adjusting RETIRED_RING_BUDGET_BYTES by 1 cannot change eviction.")]
        RETIRED_RING_BUDGET_BYTES,
    );
}

fn register_retired_ring_with_budget(storage: &Mutex<RetiredRings>, recorder: &'static ThreadRecorder, ring_bytes: usize, budget: usize) {
    // #[gamma::skip(expr.increment, reason = "when ring_bytes exceeds the budget, both ring_bytes and every allocated total are multiples of size_of::<Slot> times the minimum capacity 64; adding one to the limit cannot admit another ring or overflow for a valid capacity")]
    let limit = budget.max(ring_bytes);
    {
        let mut retired = lock_retired_rings(storage);
        retired.rings.push_back((recorder, ring_bytes));
        retired.allocated_bytes = retired.allocated_bytes.saturating_add(ring_bytes);
    }

    loop {
        let evicted = {
            let mut retired = lock_retired_rings(storage);
            if retired.allocated_bytes <= limit {
                None
            } else {
                retired.rings.pop_front().map(|(recorder, bytes)| {
                    retired.allocated_bytes = retired.allocated_bytes.saturating_sub(bytes);
                    recorder
                })
            }
        };
        let Some(evicted) = evicted else {
            // #[gamma::skip(loop.break_to_continue, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            break;
        };
        evicted.release_retired_ring(storage);
    }
}

fn forget_retired_ring(storage: &Mutex<RetiredRings>, recorder: &ThreadRecorder) {
    let mut retired = lock_retired_rings(storage);
    if let Some(index) = retired
        .rings
        .iter()
        .position(|(candidate, _)| retired_ring_matches(candidate, recorder))
        && let Some((_, bytes)) = retired.rings.remove(index)
    {
        retired.allocated_bytes = retired.allocated_bytes.saturating_sub(bytes);
    }
}

fn retired_ring_matches(candidate: &ThreadRecorder, recorder: &ThreadRecorder) -> bool {
    ptr::eq(candidate, recorder)
}

struct Ring {
    slots: SystemSlice<Slot>,
    mask: usize,
}

impl Ring {
    fn new(capacity: EventBufferCapacity) -> Self {
        Self {
            slots: SystemSlice::from_fn(capacity.get(), |_| Slot::new()),
            mask: capacity.get() - 1,
        }
    }

    const fn capacity(&self) -> usize {
        self.mask + 1
    }
}

struct RingLock<'a> {
    recorder: &'a ThreadRecorder,
}

impl Drop for RingLock<'_> {
    fn drop(&mut self) {
        if self.recorder.release_on_unlock.load(Ordering::Acquire) {
            self.recorder.release_ring_locked(&RETIRED_RINGS);
        }
        self.recorder.ring_locked.store(false, Ordering::Release);
    }
}

struct ThreadSnapshot {
    log: ThreadLog,
    events: Vec<Event>,
}

struct Slot {
    locked: AtomicBool,
    data: UnsafeCell<EventData>,
}

// SAFETY: all access to the UnsafeCell payload is serialized by `locked`.
unsafe impl Sync for Slot {}

impl Slot {
    const fn new() -> Self {
        Self {
            locked: AtomicBool::new(false),
            data: UnsafeCell::new(EventData::EMPTY),
        }
    }

    #[cfg(test)]
    fn lock(&self) -> SlotLock<'_> {
        self.lock_until(wait_deadline())
            .unwrap_or_else(|| panic!("event slot lock was not released within {RECORDER_WAIT_TIMEOUT:?}"))
    }

    fn lock_until(&self, deadline: Instant) -> Option<SlotLock<'_>> {
        self.lock_until_with(deadline, wait_expired)
    }

    fn lock_until_with(&self, deadline: Instant, mut expired: impl FnMut(Instant) -> bool) -> Option<SlotLock<'_>> {
        while self
            .locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            if
            // #[gamma::skip(cond.negate, tag = "timeout", reason = "November 6 campaign 73dae0a0e8e4: negating slot-lock expiration exceeded the timeout")]
            // #[gamma::skip(call.replace_with_default, call_result.default, cond.always_false, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            expired(deadline) {
                return None;
            }
            // #[gamma::skip(call_result.default, reason = "recorder_spin returns unit; default_after still executes the pause")]
            recorder_spin();
        }
        Some(SlotLock { slot: self })
    }

    fn unlock(&self) {
        self.locked.store(false, Ordering::Release);
    }
}

struct SlotLock<'a> {
    slot: &'a Slot,
}

impl Drop for SlotLock<'_> {
    fn drop(&mut self) {
        self.slot.unlock();
    }
}

struct EventData {
    sequence: u64,
    timestamp: event::EventTimestamp,
    kind: EventKind,
    payload: EventPayload,
    location: Option<Location>,
    frame_count: u8,
    frames: [u64; MAX_STACK_FRAMES],
}

impl EventData {
    const EMPTY: Self = Self {
        sequence: 0,
        timestamp: event::EventTimestamp::from_ticks(0),
        kind: EventKind::ArcDeref,
        payload: EventPayload::Object(ObjectId::new(0)),
        location: None,
        frame_count: 0,
        frames: [0; MAX_STACK_FRAMES],
    };
}

struct LocalRecorder {
    recorder: Cell<*const ThreadRecorder>,
}

impl LocalRecorder {
    const fn new() -> Self {
        Self {
            recorder: Cell::new(ptr::null()),
        }
    }

    /// Clears this TLS entry and retires its recorder under an explicit budget.
    fn retire_with_budget(&self, storage: &Mutex<RetiredRings>, budget: usize) -> Option<&'static ThreadRecorder> {
        // Clearing the TLS pointer prevents its destructor from registering the
        // ring in the global `RETIRED_RINGS` table a second time.
        let recorder = self.recorder.replace(ptr::null());
        if recorder.is_null() {
            return None;
        }
        // SAFETY: published recorders remain allocated for process lifetime,
        // and this TLS owner is the recorder's only writer. Retirement begins
        // only after this thread has stopped recording.
        let recorder = unsafe { &*recorder };
        recorder.retire_with_budget(storage, budget);
        Some(recorder)
    }
}

impl Drop for LocalRecorder {
    fn drop(&mut self) {
        // #[gamma::skip(expr.decrement, expr.increment, reason = "RETIRED_RING_BUDGET_BYTES is an internal heuristic memory cap rather than a byte-exact API contract; exact budget boundaries are tested via retire_with_budget.")]
        let _ = self.retire_with_budget(&RETIRED_RINGS, RETIRED_RING_BUDGET_BYTES);
    }
}

struct ConfigurationLock;

impl ConfigurationLock {
    fn acquire() -> Self {
        Self::acquire_with(Self::acquire_until)
    }

    /// Repeats acquisition with a fresh bounded deadline.
    ///
    /// Blocking configuration must eventually acquire the lock. The injected
    /// closure lets tests exercise retries deterministically.
    fn acquire_with(mut acquire_until: impl FnMut(Instant) -> Option<Self>) -> Self {
        loop {
            if let Some(lock) = acquire_until(wait_deadline()) {
                return lock;
            }
        }
    }

    fn acquire_until(deadline: Instant) -> Option<Self> {
        Self::acquire_until_with(deadline, wait_expired)
    }

    fn acquire_until_with(deadline: Instant, mut expired: impl FnMut(Instant) -> bool) -> Option<Self> {
        while CONFIGURATION_LOCKED
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            if
            // #[gamma::skip(call.replace_with_default, call_result.default, cond.always_false, cond.negate, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            expired(deadline) {
                return None;
            }
            // #[gamma::skip(call_result.default, reason = "recorder_spin returns unit; default_after still executes the pause")]
            recorder_spin();
        }
        Some(Self)
    }

    fn acquire_until_or_error(deadline: Instant, message: &'static str) -> Result<Self, crate::Error> {
        Self::acquire_until(deadline).ok_or_else(|| crate::Error::new(message))
    }
}

impl Drop for ConfigurationLock {
    fn drop(&mut self) {
        CONFIGURATION_LOCKED.store(false, Ordering::Release);
    }
}

const fn encode_policy(policy: Policy) -> u64 {
    let mut flags = 0;
    if policy.enabled {
        flags |= RECORDING_ENABLED;
    }
    if policy.capture_backtraces {
        flags |= BACKTRACES_ENABLED;
    }
    (flags as u64) + ((policy.event_sampling.get() as u64) << SAMPLING_SHIFT)
}

const fn decode_policy(policy: u64) -> Policy {
    Policy {
        enabled: policy_enabled(policy),
        capture_backtraces: policy_backtraces(policy),
        event_sampling: decode_sampling(policy),
    }
}

const fn policy_enabled(policy: u64) -> bool {
    policy & (RECORDING_ENABLED as u64) != 0
}

const fn policy_backtraces(policy: u64) -> bool {
    policy & (BACKTRACES_ENABLED as u64) != 0
}

const fn policy_atomic(class: EventClass) -> &'static AtomicU64 {
    match class {
        EventClass::Allocation => &ALLOCATION_POLICY,
        EventClass::General => &GENERAL_POLICY,
        EventClass::ArcDereference => &ARC_DEREFERENCE_POLICY,
        EventClass::RuntimeTask => &RUNTIME_TASK_POLICY,
        EventClass::Io => &IO_POLICY,
        EventClass::Cache => &CACHE_POLICY,
    }
}

const fn decode_capacity(capacity: u64) -> EventBufferCapacity {
    EventBufferCapacity::from_exponent((capacity & 0x3f) as u32)
}

const fn decode_sampling(policy: u64) -> EventSampling {
    let denominator = ((policy >> SAMPLING_SHIFT) & SAMPLING_MASK) as usize;
    if denominator == 0 {
        EventSampling::ALL
    } else {
        EventSampling(denominator)
    }
}

fn last_recording_policies() -> Policies {
    Policies {
        allocations: decode_policy(LAST_ALLOCATION_POLICY.load(Ordering::Acquire)),
        general_events: decode_policy(LAST_GENERAL_POLICY.load(Ordering::Acquire)),
        arc_dereferences: decode_policy(LAST_ARC_DEREFERENCE_POLICY.load(Ordering::Acquire)),
        runtime_tasks: decode_policy(LAST_RUNTIME_TASK_POLICY.load(Ordering::Acquire)),
        io: decode_policy(LAST_IO_POLICY.load(Ordering::Acquire)),
        cache: decode_policy(LAST_CACHE_POLICY.load(Ordering::Acquire)),
    }
}

#[cfg(test)]
fn destructive_snapshot(disposition: crate::snapshot::EventBufferDisposition) -> Result<Option<Events>, crate::Error> {
    reset_event_buffers(disposition, true)
}

/// Empties all event rings without capturing a snapshot or invoking snapshot sources.
///
/// Active-thread allocations and all recording policies are preserved. Exited-thread
/// allocations are released; process-lifetime recorder metadata remains registered.
///
/// # Errors
///
/// Returns an error if configuration, writers, or ring readers do not quiesce in
/// time. Policies are restored on failure; some rings may already have been emptied.
pub fn clear_buffers() -> Result<(), crate::Error> {
    let _suppression = SuppressionGuard::enter();
    reset_event_buffers(crate::snapshot::EventBufferDisposition::Clear, false).map(|_| ())
}

fn reset_event_buffers(disposition: crate::snapshot::EventBufferDisposition, capture: bool) -> Result<Option<Events>, crate::Error> {
    reset_event_buffers_with_writer_wait(disposition, capture, wait_expired)
}

fn reset_event_buffers_with_writer_wait(
    disposition: crate::snapshot::EventBufferDisposition,
    capture: bool,
    writer_wait_expired: impl FnMut(Instant) -> bool,
) -> Result<Option<Events>, crate::Error> {
    reset_event_buffers_until(disposition, capture, writer_wait_expired, wait_deadline())
}

fn reset_event_buffers_until(
    disposition: crate::snapshot::EventBufferDisposition,
    capture: bool,
    writer_wait_expired: impl FnMut(Instant) -> bool,
    deadline: Instant,
) -> Result<Option<Events>, crate::Error> {
    let _configuration = ConfigurationLock::acquire_until_or_error(deadline, "seismograph recorder timed out waiting for configuration")?;
    let stop = disposition == crate::snapshot::EventBufferDisposition::Stop;
    let allocation_policy = ALLOCATION_POLICY.load(Ordering::SeqCst);
    let general_policy = GENERAL_POLICY.load(Ordering::SeqCst);
    let arc_dereference_policy = ARC_DEREFERENCE_POLICY.load(Ordering::SeqCst);
    let runtime_task_policy = RUNTIME_TASK_POLICY.load(Ordering::SeqCst);
    let io_policy = IO_POLICY.load(Ordering::SeqCst);
    let cache_policy = CACHE_POLICY.load(Ordering::SeqCst);
    let was_enabled = ACTIVE_SESSION.swap(0, Ordering::SeqCst) != 0;
    ALLOCATION_POLICY.store(disabled_policy(allocation_policy), Ordering::SeqCst);
    GENERAL_POLICY.store(disabled_policy(general_policy), Ordering::SeqCst);
    ARC_DEREFERENCE_POLICY.store(disabled_policy(arc_dereference_policy), Ordering::SeqCst);
    RUNTIME_TASK_POLICY.store(disabled_policy(runtime_task_policy), Ordering::SeqCst);
    IO_POLICY.store(disabled_policy(io_policy), Ordering::SeqCst);
    CACHE_POLICY.store(disabled_policy(cache_policy), Ordering::SeqCst);

    if !wait_for_writers_until(deadline, writer_wait_expired) {
        // #[gamma::skip(call_result.default, reason = "restore_recording_policies returns unit and default_after preserves every restored policy")]
        restore_recording_policies(
            allocation_policy,
            general_policy,
            arc_dereference_policy,
            runtime_task_policy,
            io_policy,
            cache_policy,
            was_enabled.then(|| LAST_SESSION.load(Ordering::Acquire)),
        );
        return Err(crate::Error::new("seismograph snapshot timed out waiting for active event writers"));
    }
    let captured = if capture {
        snapshot_session_until(LAST_SESSION.load(Ordering::Acquire), deadline)
    } else {
        Ok(None)
    };
    let snapshot = match captured {
        Ok(snapshot) => snapshot,
        Err(error) => {
            // #[gamma::skip(call_result.default, reason = "restore_recording_policies returns unit and default_after preserves every restored policy")]
            restore_recording_policies(
                allocation_policy,
                general_policy,
                arc_dereference_policy,
                runtime_task_policy,
                io_policy,
                cache_policy,
                was_enabled.then(|| LAST_SESSION.load(Ordering::Acquire)),
            );
            return Err(error);
        }
    };
    let release = stop || disposition == crate::snapshot::EventBufferDisposition::Release;
    // Publish a fresh rate boundary before any destructive mutation, including
    // a clear that fails after resetting only some of the registered recorders.
    let next_session = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
    ACTIVITY_GENERATION.store(next_session, Ordering::Release);
    let mut recorder = RECORDERS.load(Ordering::Acquire);
    while !recorder.is_null() {
        // SAFETY: recorders remain registered for process lifetime.
        let current = unsafe { &*recorder };
        if !current.clear(release || current.retired.load(Ordering::Acquire), deadline) {
            if !stop {
                // #[gamma::skip(call_result.default, reason = "restore_recording_policies returns unit and default_after preserves every restored policy")]
                restore_recording_policies(
                    allocation_policy,
                    general_policy,
                    arc_dereference_policy,
                    runtime_task_policy,
                    io_policy,
                    cache_policy,
                    was_enabled.then(|| LAST_SESSION.load(Ordering::Acquire)),
                );
            }
            return Err(crate::Error::new("seismograph snapshot timed out clearing an event recorder"));
        }
        recorder = current.next.load(Ordering::Acquire);
    }

    if stop {
        return Ok(snapshot);
    }
    // Cleared buffers start a fresh private recorder epoch.
    LAST_SESSION.store(next_session, Ordering::Release);
    if was_enabled {
        ACTIVE_SESSION.store(next_session, Ordering::SeqCst);
    }
    ALLOCATION_POLICY.store(allocation_policy, Ordering::SeqCst);
    GENERAL_POLICY.store(general_policy, Ordering::SeqCst);
    ARC_DEREFERENCE_POLICY.store(arc_dereference_policy, Ordering::SeqCst);
    RUNTIME_TASK_POLICY.store(runtime_task_policy, Ordering::SeqCst);
    IO_POLICY.store(io_policy, Ordering::SeqCst);
    CACHE_POLICY.store(cache_policy, Ordering::SeqCst);
    Ok(snapshot)
}

const fn disabled_policy(policy: u64) -> u64 {
    policy & !(RECORDING_ENABLED as u64)
}

fn wait_for_writers_until(deadline: Instant, expired: impl FnMut(Instant) -> bool) -> bool {
    let recorder = RECORDERS.load(Ordering::Acquire);
    // SAFETY: registry entries remain allocated for process lifetime.
    let current = unsafe { recorder.as_ref() };
    wait_for_recorders_until(current, deadline, expired)
}

fn wait_for_recorders_until(mut current: Option<&ThreadRecorder>, deadline: Instant, mut expired: impl FnMut(Instant) -> bool) -> bool {
    while let Some(recorder) = current {
        while recorder.writer_active.load(Ordering::SeqCst) {
            if
            // #[gamma::skip(call.replace_with_default, call_result.default, cond.always_false, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            expired(deadline) {
                return false;
            }
            // #[gamma::skip(call_result.default, reason = "recorder_spin returns unit; default_after still executes the pause")]
            recorder_spin();
        }
        // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        // SAFETY: next contains only process-lifetime registry entries or null.
        current = unsafe { recorder.next.load(Ordering::Acquire).as_ref() };
    }
    true
}

#[cfg(test)]
fn snapshot_session(session: u64) -> Option<Events> {
    snapshot_session_until(session, wait_deadline()).ok().flatten()
}

fn snapshot_session_until(session: u64, deadline: Instant) -> Result<Option<Events>, crate::Error> {
    if session == 0 {
        return Ok(None);
    }
    snapshot_from_recorders_until(session, RECORDERS.load(Ordering::Acquire), deadline)
}

fn restore_recording_policies(
    allocation_policy: u64,
    general_policy: u64,
    arc_dereference_policy: u64,
    runtime_task_policy: u64,
    io_policy: u64,
    cache_policy: u64,
    session: Option<u64>,
) {
    ALLOCATION_POLICY.store(allocation_policy, Ordering::SeqCst);
    GENERAL_POLICY.store(general_policy, Ordering::SeqCst);
    ARC_DEREFERENCE_POLICY.store(arc_dereference_policy, Ordering::SeqCst);
    RUNTIME_TASK_POLICY.store(runtime_task_policy, Ordering::SeqCst);
    IO_POLICY.store(io_policy, Ordering::SeqCst);
    CACHE_POLICY.store(cache_policy, Ordering::SeqCst);
    ACTIVE_SESSION.store(session.unwrap_or(0), Ordering::SeqCst);
}

fn wait_deadline() -> Instant {
    Instant::now().checked_add(RECORDER_WAIT_TIMEOUT).unwrap_or_else(Instant::now)
}

// #[gamma::skip(fn_value.bool_false, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
fn wait_expired(deadline: Instant) -> bool {
    // #[gamma::skip(call.replace_with_default, call_result.default, tag = "timeout", reason = "November 4 SARIF mutants 3c5b5a64be46 and 0fab59a42414 timed out after disabling recorder deadline expiration")]
    wait_expired_at(Instant::now(), deadline)
}

// #[gamma::skip(fn_value.bool_false, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
fn wait_expired_at(now: Instant, deadline: Instant) -> bool {
    if
    // #[gamma::skip(cond.always_true, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
    now < deadline {
        // #[gamma::skip(call_result.default, reason = "recorder_yield returns unit; default_after still executes the scheduling hint")]
        recorder_yield();
        false
    } else {
        // #[gamma::skip(literal.bool_flip, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        true
    }
}

fn recorder_spin() {
    #[cfg(test)]
    if let Some(hooks) = TEST_RECORDER_PAUSE.get() {
        return (hooks.spin)();
    }
    // #[gamma::skip(stmt.delete_call, reason = "spin_loop is a processor hint with no memory synchronization or recorder-state effects")]
    std::hint::spin_loop();
}

fn recorder_yield() {
    #[cfg(test)]
    if let Some(hooks) = TEST_RECORDER_PAUSE.get() {
        return (hooks.yield_now)();
    }
    // #[gamma::skip(stmt.delete_call, reason = "yield_now is only a scheduling hint; deadline checks and all recorder state transitions remain unchanged")]
    std::thread::yield_now();
}

#[cfg(test)]
#[derive(Clone, Copy)]
struct TestRecorderPause {
    spin: fn(),
    yield_now: fn(),
}

#[cfg(test)]
thread_local! {
    static TEST_RECORDER_PAUSE: std::cell::Cell<Option<TestRecorderPause>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn local_recorder() -> *const ThreadRecorder {
    LOCAL_RECORDER.with(initialize_local_recorder)
}

fn try_local_recorder() -> Option<*const ThreadRecorder> {
    LOCAL_RECORDER.try_with(initialize_local_recorder).ok()
}

#[cold]
fn initialize_local_recorder(local: &LocalRecorder) -> *const ThreadRecorder {
    let existing = local.recorder.get();
    if !existing.is_null() {
        return existing;
    }

    let _suppression = SuppressionGuard::enter();
    let layout = Layout::new::<ThreadRecorder>();
    let allocated = allocate_thread_recorder(layout);
    let recorder = ThreadRecorder::new();
    RECORDER_THREAD_ID.set(recorder.thread_id.get());
    // SAFETY: allocated is properly aligned writable storage for one value.
    unsafe { allocated.write(recorder) };
    RECORDERS
        .try_update(Ordering::Release, Ordering::Acquire, |head| {
            // SAFETY: allocated points to the initialized recorder owned by this
            // thread until this atomic update publishes it.
            unsafe { (*allocated).next.store(head, Ordering::Relaxed) };
            Some(allocated)
        })
        .expect("the recorder registry update closure always returns Some");
    local.recorder.set(allocated);
    allocated
}

#[cfg_attr(coverage_nightly, coverage(off))] // System allocator OOM aborts the process and cannot be exercised by a unit test.
#[expect(
    clippy::cast_ptr_alignment,
    reason = "System allocation uses Layout::new::<ThreadRecorder>(), which guarantees the target alignment"
)]
fn allocate_thread_recorder(layout: Layout) -> *mut ThreadRecorder {
    allocate_thread_recorder_with(
        layout,
        |layout| {
            // SAFETY: layout describes one ThreadRecorder and System bypasses
            // the process global allocator.
            unsafe { System.alloc(layout) }.cast::<ThreadRecorder>()
        },
        |layout| handle_alloc_error(layout),
    )
}

fn allocate_thread_recorder_with(
    layout: Layout,
    allocate: impl FnOnce(Layout) -> *mut ThreadRecorder,
    allocation_error: impl FnOnce(Layout),
) -> *mut ThreadRecorder {
    let allocated = allocate(layout);
    if allocated.is_null() {
        allocation_error(layout);
    }
    allocated
}

fn capture_stack() -> ([u64; MAX_STACK_FRAMES], u8) {
    let mut frames = [0; MAX_STACK_FRAMES];
    let frame_count = capture_platform_stack(&mut frames);
    (
        frames,
        u8::try_from(frame_count).expect("frame count is bounded by the 24-element capture buffer"),
    )
}

#[cfg(all(target_os = "windows", not(miri)))]
fn capture_platform_stack(frames: &mut [u64]) -> usize {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;

    capture_windows_stack_with(frames, |skip, capacity, addresses| {
        // SAFETY: addresses is writable for the requested number of entries.
        (unsafe { RtlCaptureStackBackTrace(skip, capacity, addresses.as_mut_ptr().cast(), std::ptr::null_mut()) }) as usize
    })
}

#[cfg(all(any(target_os = "linux", target_os = "macos"), any(not(miri), test)))]
const UNIX_STACK_SKIP: usize = 4;

#[cfg(all(any(target_os = "linux", target_os = "macos"), not(miri)))]
fn capture_platform_stack(frames: &mut [u64]) -> usize {
    // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "backtrace writes every address within its returned count; no path reads the unreported suffix.")]
    let mut addresses = [0usize; MAX_STACK_FRAMES + UNIX_STACK_SKIP];
    let capacity = i32::try_from(addresses.len()).expect("the fixed frame buffer fits in i32");
    // SAFETY: addresses contains capacity writable pointer-sized elements.
    let count = unsafe { libc::backtrace(addresses.as_mut_ptr().cast(), capacity) };
    copy_unix_stack_frames(frames, &addresses, count)
}

#[cfg(all(any(target_os = "linux", target_os = "macos"), any(not(miri), test)))]
fn copy_unix_stack_frames(frames: &mut [u64], addresses: &[usize; MAX_STACK_FRAMES + UNIX_STACK_SKIP], count: libc::c_int) -> usize {
    let count = usize::try_from(count).unwrap_or_default();
    let retained = count.saturating_sub(UNIX_STACK_SKIP).min(frames.len());
    for (destination, &address) in frames.iter_mut().zip(addresses.iter().skip(UNIX_STACK_SKIP)).take(retained) {
        *destination = address as u64;
    }
    retained
}

#[cfg(any(miri, not(any(target_os = "windows", target_os = "linux", target_os = "macos"))))]
use self::capture_unsupported_stack as capture_platform_stack;

#[cfg(all(target_os = "windows", any(not(miri), test)))]
fn capture_windows_stack_with(frames: &mut [u64], capture: impl FnOnce(u32, u32, &mut [usize; MAX_STACK_FRAMES]) -> usize) -> usize {
    // #[gamma::skip(literal.int_increment, reason = "RtlCaptureStackBackTrace overwrites every address in its returned count and copy_captured_addresses never reads the unreported suffix")]
    let mut addresses = [0usize; MAX_STACK_FRAMES];
    let (skip, capacity) = windows_stack_capture_parameters(addresses.len());
    let count = capture(skip, capacity, &mut addresses);
    copy_captured_addresses(frames, addresses, count)
}

// #[gamma::skip(fn_value.zero, reason = "the unsupported-target fallback already returns exactly zero and does not write frames")]
#[cfg(any(test, miri, not(any(target_os = "windows", target_os = "linux", target_os = "macos"))))]
#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "the selected stack-capture function takes a mutable destination on every architecture, but the fallback leaves it unchanged"
)]
fn capture_unsupported_stack(frames: &mut [u64]) -> usize {
    let _ = frames;
    0
}

#[cfg(all(target_os = "windows", any(not(miri), test)))]
fn windows_stack_capture_parameters(capacity: usize) -> (u32, u32) {
    (4, u32::try_from(capacity).expect("the fixed frame buffer fits in u32"))
}

#[cfg(all(target_os = "windows", any(not(miri), test)))]
fn copy_captured_addresses(frames: &mut [u64], addresses: [usize; MAX_STACK_FRAMES], count: usize) -> usize {
    for (destination, address) in frames.iter_mut().zip(addresses).take(count) {
        *destination = address as u64;
    }
    count
}

#[cfg(test)]
mod tests {
    use std::ptr::NonNull;
    use std::sync::{Arc, Barrier};

    use super::{Policies as RecordingPolicies, Policy as RecordingPolicy, *};
    use crate::record;
    use crate::recorder::event::EventTimestamp;

    #[cfg(any(test, feature = "test-util"))]
    #[test]
    fn current_thread_events_ignores_the_configuration_lock_and_reports_only_local_contention() {
        let _test = TEST_LOCK.lock().unwrap();
        let _configuration = ConfigurationLock::acquire();
        let deadline = seismograph_protocol::io::MonitorIo::new_mocked().0.instant();
        assert!(current_thread_events_until(deadline).unwrap().is_empty());

        // SAFETY: published recorders remain allocated for the process lifetime.
        let recorder = unsafe { &*local_recorder() };
        let _ring = recorder.ring_lock();
        assert_eq!(
            current_thread_events_until(deadline).unwrap_err().to_string(),
            "seismograph snapshot timed out waiting for the current thread's event recorder"
        );
    }

    #[test]
    fn writer_quiescence_checks_the_next_recorder_after_an_inactive_head() {
        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        let deadline = io.instant();
        let head = ThreadRecorder::new();
        let mut next = Box::new(ThreadRecorder::new());
        next.writer_active.store(true, Ordering::SeqCst);
        head.next.store(&raw mut *next, Ordering::Release);
        let mut checks = 0;
        assert!(!wait_for_recorders_until(Some(&head), deadline, |actual| {
            assert_eq!(actual, deadline);
            checks += 1;
            true
        }));
        assert_eq!(checks, 1);
        next.writer_active.store(false, Ordering::SeqCst);
        assert!(wait_for_recorders_until(Some(&head), deadline, |_| panic!(
            "neither recorder has an active writer"
        )));
        head.next.store(std::ptr::null_mut(), Ordering::Release);
    }

    #[test]
    fn each_contended_recorder_policy_spins_once_then_reacquires_or_returns_the_exact_deadline_failure() {
        thread_local! {
            static PAUSES: std::cell::Cell<[usize; 2]> = const { std::cell::Cell::new([0, 0]) };
        }
        struct Restore(Option<TestRecorderPause>, [usize; 2], bool);
        impl Drop for Restore {
            fn drop(&mut self) {
                TEST_RECORDER_PAUSE.set(self.0);
                PAUSES.set(self.1);
                CONFIGURATION_LOCKED.store(self.2, Ordering::Release);
            }
        }
        fn acquired<T>(guard: Option<T>) -> bool {
            let result = guard.is_some();
            drop(guard);
            result
        }
        let _test = TEST_LOCK.lock().unwrap();
        let previous_lock = CONFIGURATION_LOCKED.load(Ordering::Acquire);
        let previous_hooks = TEST_RECORDER_PAUSE.replace(Some(TestRecorderPause {
            spin: || {
                let [spins, yields] = PAUSES.get();
                PAUSES.set([spins + 1, yields]);
            },
            yield_now: || panic!("injected deadline checks must not observe a scheduler"),
        }));
        let _restore = Restore(previous_hooks, PAUSES.replace([0, 0]), previous_lock);
        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        let deadline = io.instant();
        for kind in 0..4 {
            for release in [false, true] {
                let recorder = ThreadRecorder::new();
                let slot = Slot::new();
                recorder.ring_locked.store(true, Ordering::Release);
                recorder.writer_active.store(true, Ordering::Release);
                slot.locked.store(true, Ordering::Release);
                CONFIGURATION_LOCKED.store(kind == 2, Ordering::Release);
                PAUSES.set([0, 0]);
                let mut checks = 0;
                let expired = |requested| {
                    assert_eq!(requested, deadline);
                    checks += 1;
                    if release {
                        match kind {
                            0 => recorder.ring_locked.store(false, Ordering::Release),
                            1 => slot.locked.store(false, Ordering::Release),
                            2 => CONFIGURATION_LOCKED.store(false, Ordering::Release),
                            3 => recorder.writer_active.store(false, Ordering::Release),
                            _ => unreachable!(),
                        }
                        false
                    } else {
                        checks == 2
                    }
                };
                let completed = match kind {
                    0 => acquired(recorder.ring_lock_until_with(deadline, expired)),
                    1 => acquired(slot.lock_until_with(deadline, expired)),
                    2 => acquired(ConfigurationLock::acquire_until_with(deadline, expired)),
                    3 => wait_for_recorders_until(Some(&recorder), deadline, expired),
                    _ => unreachable!(),
                };
                assert_eq!(completed, release);
                assert_eq!(checks, if release { 1 } else { 2 });
                assert_eq!(PAUSES.get(), [1, 0], "each failed acquisition must retain its CPU-hint handoff");
            }
        }
    }

    #[test]
    fn wait_expiration_yields_only_before_the_exact_deadline_without_scheduler_or_clock_observation() {
        thread_local! {
            static YIELDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        }
        struct Restore(Option<TestRecorderPause>, usize);
        impl Drop for Restore {
            fn drop(&mut self) {
                TEST_RECORDER_PAUSE.set(self.0);
                YIELDS.set(self.1);
            }
        }
        let hooks = TestRecorderPause {
            spin: || panic!("expiry checks must not spin"),
            yield_now: || YIELDS.set(YIELDS.get() + 1),
        };
        let _restore = Restore(TEST_RECORDER_PAUSE.replace(Some(hooks)), YIELDS.replace(0));
        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        let now = io.instant();
        let deadline = now.checked_add(Duration::from_secs(1)).unwrap();
        assert!(!wait_expired_at(now, deadline));
        assert_eq!(YIELDS.get(), 1);
        assert!(wait_expired_at(deadline, deadline));
        assert!(wait_expired_at(deadline.checked_add(Duration::from_nanos(1)).unwrap(), deadline));
        assert_eq!(YIELDS.get(), 1);
    }

    #[test]
    fn statistics_requests_only_counters_and_preserves_every_result_without_observing_a_clock() {
        let expected = Statistics {
            thread_count: 7,
            total_events: 13,
            retained_events: 11,
            lost_events: 2,
            event_capacity_per_thread: 64,
            allocated_bytes: 4096,
            recording: RecordingPolicies::default(),
        };
        assert_eq!(
            statistics_with(|include_threads| {
                assert!(!include_threads, "statistics must not allocate per-thread detail");
                Ok(Activity {
                    statistics: expected,
                    session_id: 17,
                    class_events: [1, 2, 3, 4, 5, 6],
                    threads: Vec::new(),
                })
            })
            .unwrap(),
            expected
        );
        let error = statistics_with(|include_threads| {
            assert!(!include_threads);
            Err(crate::Error::new("injected recorder contention"))
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "injected recorder contention");
    }

    #[test]
    fn backtrace_capture_preserves_zero_partial_and_full_reported_prefix_including_zero_addresses() {
        let enabled = encode_policy(RecordingPolicy::enabled().capture_backtraces(true));
        for count in [0, 1, 2, MAX_STACK_FRAMES] {
            let mut frames = [0; MAX_STACK_FRAMES];
            frames[0] = 17;
            let expected: Vec<_> = frames[..count].iter().copied().map(Address::new).collect();
            assert_eq!(
                {
                    let (frames, count) =
                        capture_frames_with(EventBacktraceCapture::Always, enabled, || (frames, u8::try_from(count).unwrap()));
                    captured_addresses(frames, count)
                },
                expected
            );
        }
        for (capture, policy) in [
            (EventBacktraceCapture::Never, enabled),
            (EventBacktraceCapture::Configured, encode_policy(RecordingPolicy::enabled())),
            (EventBacktraceCapture::Always, disabled_policy(enabled)),
        ] {
            assert_eq!(
                capture_frames_with(capture, policy, || panic!("disabled capture must not call its native source")).1,
                0
            );
        }
    }

    #[test]
    fn thread_recorder_allocation_preserves_layout_pointer_and_null_failure_before_initialization() {
        let layout = Layout::new::<ThreadRecorder>();
        let pointer = NonNull::<ThreadRecorder>::dangling().as_ptr();
        assert_eq!(
            allocate_thread_recorder_with(
                layout,
                |requested| {
                    assert_eq!(requested, layout);
                    pointer
                },
                |_| panic!("successful allocation must not enter the OOM path"),
            ),
            pointer
        );
        let error = std::panic::catch_unwind(|| {
            allocate_thread_recorder_with(
                layout,
                |requested| {
                    assert_eq!(requested, layout);
                    ptr::null_mut()
                },
                |requested| {
                    assert_eq!(requested, layout);
                    panic!("injected allocation failure");
                },
            )
        })
        .unwrap_err();
        assert_eq!(error.downcast_ref::<&str>(), Some(&"injected allocation failure"));
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn windows_stack_capture_forwards_exact_skip_capacity_and_reported_count_without_native_capture() {
        for count in [0, 1, MAX_STACK_FRAMES] {
            let mut frames = [u64::MAX; MAX_STACK_FRAMES];
            let reported = capture_windows_stack_with(&mut frames, |skip, capacity, addresses| {
                assert_eq!(skip, 4);
                assert_eq!(capacity, u32::try_from(MAX_STACK_FRAMES).unwrap());
                for (index, address) in addresses.iter_mut().take(count).enumerate() {
                    *address = 17 + index;
                }
                count
            });
            assert_eq!(reported, count);
            let expected: Vec<_> = (0..count).map(|index| u64::try_from(17 + index).unwrap()).collect();
            assert_eq!(&frames[..count], expected);
            assert!(frames[count..].iter().all(|address| *address == u64::MAX));
        }
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn unix_stack_capture_discards_internal_frames_and_respects_the_destination() {
        let addresses = std::array::from_fn(|index| 20 + index);
        for (count, expected_count, expected) in [(-1, 0, [0, 0]), (3, 0, [0, 0]), (5, 1, [24, 0]), (7, 2, [24, 25])] {
            let mut frames = [0; 2];
            let retained = copy_unix_stack_frames(&mut frames, &addresses, count);
            assert_eq!((retained, frames), (expected_count, expected));
        }
    }

    #[test]
    fn shared_unsupported_stack_capture_returns_exact_zero_without_touching_destination() {
        for length in [0, 1, MAX_STACK_FRAMES] {
            let mut frames = vec![17; length];
            assert_eq!(capture_unsupported_stack(&mut frames), 0);
            assert_eq!(frames, vec![17; length]);
        }
    }

    #[test]
    fn suppression_tls_failure_is_conservatively_suppressed_without_native_tls_teardown() {
        for (result, expected) in [(Err(()), true), (Ok(false), false), (Ok(true), true)] {
            assert_eq!(suppression_active_with(|| result), expected);
        }
    }

    #[test]
    fn snapshot_events_keep_the_frozen_limit_when_the_ring_has_newer_entries() {
        let recorder = ThreadRecorder::new();
        let capacity = EventBufferCapacity::new(64);
        for id in [17, 23, 31] {
            assert!(recorder.record(
                1,
                capacity,
                &Record::object(EventKind::ArcCreate, ObjectId::new(id)),
                None,
                [0; MAX_STACK_FRAMES],
                0
            ));
        }
        let deadline = seismograph_protocol::io::MonitorIo::new_mocked().0.instant();
        let events = recorder.snapshot_events_until(recorder.ring().unwrap(), 0, 2, deadline).unwrap();
        assert_eq!(events.iter().map(|event| event.sequence.get()).collect::<Vec<_>>(), [1, 2]);
        let retained = recorder.snapshot_events_until(recorder.ring().unwrap(), 1, 2, deadline).unwrap();
        assert_eq!(retained.capacity(), 1);
        assert_eq!(retained.iter().map(|event| event.sequence.get()).collect::<Vec<_>>(), [2]);
        assert_eq!(retained[0].object_id().unwrap().get(), 23);
        assert_eq!(recorder.write_index.load(Ordering::Acquire), 3);
        let snapshot = recorder.snapshot_until(deadline).unwrap();
        assert_eq!(
            snapshot.events.iter().map(|event| event.sequence.get()).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert_eq!(snapshot.events.capacity(), 3);
        assert_eq!((snapshot.log.total_events, snapshot.log.lost_events), (3, 0));
        let empty = ThreadRecorder::new().snapshot_until(deadline).unwrap();
        assert_eq!((empty.log.total_events, empty.log.lost_events), (0, 0));
        assert!(empty.events.is_empty());
    }

    #[test]
    fn configuration_retries_after_a_scripted_release_before_expiration() {
        let _test = TEST_LOCK.lock().unwrap();
        let mut held = Some(ConfigurationLock::acquire());
        let deadline = seismograph_protocol::io::MonitorIo::new_mocked().0.instant();
        let mut checks = 0;
        let acquired = ConfigurationLock::acquire_until_with(deadline, |requested| {
            assert_eq!(requested, deadline);
            checks += 1;
            drop(held.take());
            false
        });
        assert!(acquired.is_some());
        assert_eq!(checks, 1);
        drop(acquired);
    }

    #[test]
    fn selection_rejects_a_session_changed_during_revalidation() {
        let _test = TEST_LOCK.lock().unwrap();
        let _restore = RecorderPolicyRestore::capture();
        ACTIVE_SESSION.store(13, Ordering::Release);
        GENERAL_POLICY.store(encode_policy(RecordingPolicy::enabled()), Ordering::Release);
        let selected = try_record(EventClass::General, || {
            ACTIVE_SESSION.store(14, Ordering::Release);
            Some(Record::object(EventKind::ArcCreate, ObjectId::new(17)))
        });
        assert_eq!(selected, None);
    }

    #[test]
    fn writer_activation_is_visible_until_its_guard_drops() {
        let recorder = ThreadRecorder::new();
        assert!(!recorder.writer_active.load(Ordering::Acquire));
        let guard = activate_writer(&recorder);
        assert!(recorder.writer_active.load(Ordering::Acquire));
        drop(guard);
        assert!(!recorder.writer_active.load(Ordering::Acquire));
    }

    #[test]
    fn backtrace_policy_and_frame_projection_use_exact_scripted_values() {
        let enabled = encode_policy(RecordingPolicy::enabled());
        let with_backtraces = encode_policy(RecordingPolicy::enabled().capture_backtraces(true));
        assert!(backtrace_capture_enabled(EventBacktraceCapture::Always, enabled));
        assert!(backtrace_capture_enabled(EventBacktraceCapture::Configured, with_backtraces));
        assert!(!backtrace_capture_enabled(EventBacktraceCapture::Configured, enabled));
        assert!(!backtrace_capture_enabled(EventBacktraceCapture::Never, with_backtraces));
        for policy in [
            EventBacktraceCapture::Always,
            EventBacktraceCapture::Configured,
            EventBacktraceCapture::Never,
        ] {
            assert!(!backtrace_capture_enabled(policy, disabled_policy(with_backtraces)));
        }
        let mut frames = [99; MAX_STACK_FRAMES];
        frames[..3].copy_from_slice(&[17, 23, 31]);
        assert!(captured_addresses(frames, 0).is_empty());
        assert_eq!(captured_addresses(frames, 2), [Address::new(17), Address::new(23)]);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_stack_arguments_and_copy_count_are_exact_without_unwinding() {
        let mut addresses = [99; MAX_STACK_FRAMES];
        addresses[..3].copy_from_slice(&[17, 23, 31]);
        let mut frames = [71; MAX_STACK_FRAMES];
        assert_eq!(copy_captured_addresses(&mut frames, addresses, 2), 2);
        assert_eq!(&frames[..4], &[17, 23, 71, 71]);
    }

    struct OwnedRecorder {
        allocation: *mut ThreadRecorder,
        recorder: &'static ThreadRecorder,
    }

    impl OwnedRecorder {
        fn new() -> Self {
            let allocation = Box::into_raw(Box::new(ThreadRecorder::new()));
            // SAFETY: this fixture owns the allocation until its Drop, after all
            // test-local uses and global-list guards have finished.
            let recorder = unsafe { &*allocation };
            Self { allocation, recorder }
        }
    }

    impl Drop for OwnedRecorder {
        fn drop(&mut self) {
            let ring = self.recorder.ring_lock_until(wait_deadline()).unwrap();
            self.recorder.release_ring_locked(&RETIRED_RINGS);
            drop(ring);
            // SAFETY: head guards have restored the global list, retired-ring
            // references were removed above, and this fixture owns the allocation.
            unsafe { drop(Box::from_raw(self.allocation)) };
        }
    }

    struct RecorderHeadRestore(*mut ThreadRecorder);

    impl RecorderHeadRestore {
        fn install(recorder: &'static ThreadRecorder) -> Self {
            Self(RECORDERS.swap(ptr::from_ref(recorder).cast_mut(), Ordering::AcqRel))
        }
    }

    impl Drop for RecorderHeadRestore {
        fn drop(&mut self) {
            RECORDERS.store(self.0, Ordering::Release);
        }
    }

    #[test]
    fn activity_aggregation_respects_zero_sessions_and_detail_selection() {
        let _test = TEST_LOCK.lock().unwrap();
        let _suppression = SuppressionGuard::enter();
        let _restore = RecorderPolicyRestore::capture();
        let owner = OwnedRecorder::new();
        let recorder = owner.recorder;
        let _head = RecorderHeadRestore::install(recorder);
        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        LAST_SESSION.store(0, Ordering::Release);
        ACTIVITY_GENERATION.store(53, Ordering::Release);
        EVENT_CAPACITY.store(u64::from(EventBufferCapacity::new(64).exponent()), Ordering::Release);
        for include_threads in [false, true] {
            let empty = read_activity_until(include_threads, io.instant()).unwrap();
            assert_eq!(empty.statistics.thread_count, 0);
            assert_eq!(empty.class_events, [0; 6]);
            assert!(empty.threads.is_empty());
        }
        LAST_SESSION.store(1, Ordering::Release);
        assert!(recorder.begin_session_until(1, EventBufferCapacity::new(64), io.instant()));
        recorder.write_index.store(70, Ordering::Release);
        recorder.class_events[1].store(70, Ordering::Release);
        for include_threads in [false, true] {
            let activity = read_activity_until(include_threads, io.instant()).unwrap();
            let statistics = activity.statistics;
            assert_eq!(
                (
                    statistics.thread_count,
                    statistics.total_events,
                    statistics.retained_events,
                    statistics.lost_events
                ),
                (1, 70, 64, 6)
            );
            assert_eq!(statistics.event_capacity_per_thread, 64);
            assert_eq!(activity.session_id, 53);
            if include_threads {
                assert_eq!(activity.class_events, [0, 70, 0, 0, 0, 0]);
                assert_eq!(activity.threads.len(), 1);
                let thread = &activity.threads[0];
                assert_eq!(thread.thread_id, recorder.thread_id);
                assert_eq!(
                    (
                        thread.total_events,
                        thread.retained_events,
                        thread.lost_events,
                        thread.event_capacity
                    ),
                    (70, 64, 6, 64)
                );
                assert!(!thread.retired);
            } else {
                assert_eq!(activity.class_events, [0; 6]);
                assert!(activity.threads.is_empty());
            }
        }
        assert!(recorder.clear(true, io.instant()));
    }

    #[test]
    fn busy_configuration_returns_exact_snapshot_reset_and_activity_errors() {
        let _test = TEST_LOCK.lock().unwrap();
        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        let _configuration = ConfigurationLock::acquire_until(io.instant()).unwrap();
        assert_eq!(
            reset_event_buffers_until(crate::snapshot::EventBufferDisposition::Clear, false, wait_expired, io.instant())
                .unwrap_err()
                .to_string(),
            "seismograph recorder timed out waiting for configuration"
        );
        assert_eq!(
            try_snapshot_until(crate::snapshot::EventBufferDisposition::Retain, || io.instant())
                .unwrap_err()
                .to_string(),
            "seismograph snapshot timed out waiting for configuration"
        );
        assert_eq!(
            read_activity_until(false, io.instant()).err().unwrap().to_string(),
            "seismograph recorder statistics timed out waiting for configuration"
        );
    }

    #[test]
    fn retain_snapshot_distinguishes_absent_and_first_session_observations() {
        let _test = TEST_LOCK.lock().unwrap();
        let _restore = RecorderPolicyRestore::capture();
        let owner = OwnedRecorder::new();
        let recorder = owner.recorder;
        let _head = RecorderHeadRestore::install(recorder);
        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        LAST_SESSION.store(0, Ordering::Release);
        let events = try_snapshot_until(crate::snapshot::EventBufferDisposition::Retain, || io.instant()).unwrap();
        assert!(events.is_none());
        LAST_SESSION.store(1, Ordering::Release);
        recorder.session.store(1, Ordering::Release);
        let events = try_snapshot_until(crate::snapshot::EventBufferDisposition::Retain, || io.instant()).unwrap();
        assert!(events.is_some());
    }

    #[test]
    fn all_thread_events_propagates_configuration_timeout() {
        let _test = TEST_LOCK.lock().unwrap();
        let _configuration = ConfigurationLock::acquire();
        let error = all_thread_events_until(Instant::now()).unwrap_err().to_string();
        assert!(error.contains("configuration"));
        assert!(error.contains("timed out"));
    }

    #[test]
    fn all_thread_events_is_empty_when_no_session_exists() {
        let _test = TEST_LOCK.lock().unwrap();
        let _restore = RecorderPolicyRestore::capture();
        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        LAST_SESSION.store(0, Ordering::Release);
        assert!(all_thread_events_until(io.instant()).unwrap().is_empty());
    }

    #[test]
    fn all_thread_events_includes_events_from_the_first_session() {
        let _test = TEST_LOCK.lock().unwrap();
        let _restore = RecorderPolicyRestore::capture();
        let owner = OwnedRecorder::new();
        let recorder = owner.recorder;
        let _head = RecorderHeadRestore::install(recorder);
        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        assert!(recorder.record(
            1,
            EventBufferCapacity::new(64),
            &Record::object(EventKind::MutexAccess, ObjectId::new(23)),
            None,
            [0; MAX_STACK_FRAMES],
            0,
        ));
        LAST_SESSION.store(1, Ordering::Release);
        let events = all_thread_events_until(io.instant()).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].object_id(), Some(ObjectId::new(23)));
    }

    #[test]
    fn configuration_retires_the_active_epoch_without_a_clock() {
        let _test = TEST_LOCK.lock().unwrap();
        let _restore = RecorderPolicyRestore::capture();
        for active in [0, 1] {
            ACTIVE_SESSION.store(active, Ordering::Release);
            EVENT_CAPACITY.store(u64::from(EventBufferCapacity::new(64).exponent()), Ordering::Release);
            configure_locked(Configuration::new().event_capacity_per_thread(EventBufferCapacity::new(128)));
            assert_eq!(ACTIVE_SESSION.load(Ordering::Acquire), 0);
        }
    }

    #[test]
    fn wait_expiration_includes_the_exact_frozen_deadline() {
        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        let now = io.instant();
        assert!(!wait_expired_at(now, now + Duration::from_secs(1)));
        assert!(wait_expired_at(now, now));
        assert!(wait_expired_at(now + Duration::from_secs(1), now));
    }

    #[test]
    fn reset_freezes_stops_and_restores_all_policy_words() {
        let _test = TEST_LOCK.lock().unwrap();
        let _suppression = SuppressionGuard::enter();
        let _restore = RecorderPolicyRestore::capture();
        let owner = OwnedRecorder::new();
        let recorder = owner.recorder;
        let _head = RecorderHeadRestore::install(recorder);
        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        let policies = [
            &ALLOCATION_POLICY,
            &GENERAL_POLICY,
            &ARC_DEREFERENCE_POLICY,
            &RUNTIME_TASK_POLICY,
            &IO_POLICY,
            &CACHE_POLICY,
        ];
        let words = [2, 3, 5, 7, 11, 13]
            .map(|sampling| encode_policy(RecordingPolicy::enabled().event_sampling(EventSampling::one_in(sampling).unwrap())));
        for (disposition, active) in [
            (crate::snapshot::EventBufferDisposition::Stop, 0),
            (crate::snapshot::EventBufferDisposition::Stop, 1),
            (crate::snapshot::EventBufferDisposition::Clear, 1),
            (crate::snapshot::EventBufferDisposition::Release, 1),
            (crate::snapshot::EventBufferDisposition::Clear, 0),
        ] {
            for (policy, word) in policies.into_iter().zip(words) {
                policy.store(if active == 0 { disabled_policy(word) } else { word }, Ordering::Release);
            }
            ACTIVE_SESSION.store(active, Ordering::Release);
            LAST_SESSION.store(1, Ordering::Release);
            NEXT_SESSION.store(71, Ordering::Release);
            ACTIVITY_GENERATION.store(53, Ordering::Release);
            let events = reset_event_buffers_until(disposition, false, wait_expired, io.instant()).unwrap();
            assert!(events.is_none());
            assert_eq!(NEXT_SESSION.load(Ordering::Acquire), 72);
            assert_eq!(ACTIVITY_GENERATION.load(Ordering::Acquire), 71);
            let stopped = disposition == crate::snapshot::EventBufferDisposition::Stop;
            assert_eq!(ACTIVE_SESSION.load(Ordering::Acquire), if stopped || active == 0 { 0 } else { 71 });
            for (policy, word) in policies.into_iter().zip(words) {
                assert_eq!(
                    policy.load(Ordering::Acquire),
                    if stopped || active == 0 { disabled_policy(word) } else { word }
                );
            }
        }
    }

    #[test]
    fn reset_failures_restore_the_previous_stop_boundary_and_policies() {
        let _test = TEST_LOCK.lock().unwrap();
        let _suppression = SuppressionGuard::enter();
        let _restore = RecorderPolicyRestore::capture();
        let owner = OwnedRecorder::new();
        let recorder = owner.recorder;
        let _head = RecorderHeadRestore::install(recorder);
        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        assert!(recorder.begin_session_until(13, EventBufferCapacity::new(64), io.instant()));
        for (writer_busy, capture, message) in [
            (true, false, "seismograph snapshot timed out waiting for active event writers"),
            (false, true, "seismograph snapshot timed out waiting for an event recorder"),
            (false, false, "seismograph snapshot timed out clearing an event recorder"),
        ] {
            ACTIVE_SESSION.store(13, Ordering::Release);
            LAST_SESSION.store(13, Ordering::Release);
            GENERAL_POLICY.store(encode_policy(RecordingPolicy::enabled()), Ordering::Release);
            recorder.writer_active.store(writer_busy, Ordering::Release);
            let ring = (!writer_busy).then(|| recorder.ring_lock_until(io.instant()).unwrap());
            let error =
                reset_event_buffers_until(crate::snapshot::EventBufferDisposition::Clear, capture, wait_expired, io.instant()).unwrap_err();
            assert_eq!(error.to_string(), message);
            assert_eq!(ACTIVE_SESSION.load(Ordering::Acquire), 13);
            assert_eq!(GENERAL_POLICY.load(Ordering::Acquire), encode_policy(RecordingPolicy::enabled()));
            drop(ring);
            recorder.writer_active.store(false, Ordering::Release);
        }
        assert!(recorder.clear(true, io.instant()));
    }

    struct RecorderPolicyRestore(Vec<(&'static AtomicU64, u64)>);

    impl RecorderPolicyRestore {
        fn capture() -> Self {
            Self(
                [
                    &EVENT_CAPACITY,
                    &ALLOCATION_POLICY,
                    &GENERAL_POLICY,
                    &ARC_DEREFERENCE_POLICY,
                    &RUNTIME_TASK_POLICY,
                    &IO_POLICY,
                    &CACHE_POLICY,
                    &ACTIVE_SESSION,
                    &LAST_SESSION,
                    &NEXT_SESSION,
                    &ACTIVITY_GENERATION,
                    &LAST_ALLOCATION_POLICY,
                    &LAST_GENERAL_POLICY,
                    &LAST_ARC_DEREFERENCE_POLICY,
                    &LAST_RUNTIME_TASK_POLICY,
                    &LAST_IO_POLICY,
                    &LAST_CACHE_POLICY,
                ]
                .into_iter()
                .map(|atomic| (atomic, atomic.load(Ordering::Acquire)))
                .collect(),
            )
        }
    }

    impl Drop for RecorderPolicyRestore {
        fn drop(&mut self) {
            for (atomic, value) in &self.0 {
                atomic.store(*value, Ordering::Release);
            }
        }
    }

    #[test]
    fn initial_configuration_advances_one_generation_and_publishes_it() {
        let _test = TEST_LOCK.lock().unwrap();
        let _suppression = SuppressionGuard::enter();
        let _restore = RecorderPolicyRestore::capture();
        ACTIVE_SESSION.store(0, Ordering::Release);
        NEXT_SESSION.store(71, Ordering::Release);
        LAST_SESSION.store(43, Ordering::Release);
        ACTIVITY_GENERATION.store(43, Ordering::Release);
        for policy in [
            &ALLOCATION_POLICY,
            &GENERAL_POLICY,
            &ARC_DEREFERENCE_POLICY,
            &RUNTIME_TASK_POLICY,
            &IO_POLICY,
            &CACHE_POLICY,
        ] {
            policy.store(0, Ordering::Release);
        }
        let configuration = Configuration::new()
            .runtime_tasks(RecordingPolicy::enabled())
            .event_capacity_per_thread(EventBufferCapacity::new(64));
        configure_locked(configuration);
        assert_eq!(NEXT_SESSION.load(Ordering::Acquire), 72);
        assert_eq!(ACTIVE_SESSION.load(Ordering::Acquire), 71);
        assert_eq!(LAST_SESSION.load(Ordering::Acquire), 71);
        assert_eq!(ACTIVITY_GENERATION.load(Ordering::Acquire), 71);
        assert_eq!(self::configuration(), configuration);
        assert_eq!(last_recording_policies().runtime_tasks, configuration.policies.runtime_tasks);
    }

    #[test]
    fn policy_restoration_keeps_disabled_session_zero() {
        let _test = TEST_LOCK.lock().unwrap();
        let _suppression = SuppressionGuard::enter();
        let _restore = RecorderPolicyRestore::capture();
        let policies = [
            &ALLOCATION_POLICY,
            &GENERAL_POLICY,
            &ARC_DEREFERENCE_POLICY,
            &RUNTIME_TASK_POLICY,
            &IO_POLICY,
            &CACHE_POLICY,
        ];
        for session in [None, Some(27)] {
            ACTIVE_SESSION.store(91, Ordering::Release);
            restore_recording_policies(0x103, 0x203, 0x303, 0x403, 0x503, 0x603, session);
            assert_eq!(ACTIVE_SESSION.load(Ordering::Acquire), session.unwrap_or(0));
            assert_eq!(
                policies.map(|policy| policy.load(Ordering::Acquire)),
                [0x103, 0x203, 0x303, 0x403, 0x503, 0x603]
            );
        }
    }

    #[test]
    fn disabled_runtime_policy_prevents_even_explicit_backtrace_capture() {
        let _test = TEST_LOCK.lock().unwrap();
        let _restore = RecorderPolicyRestore::capture();
        RUNTIME_TASK_POLICY.store(encode_policy(RecordingPolicy::new().capture_backtraces(true)), Ordering::Release);
        for policy in [
            EventBacktraceCapture::Always,
            EventBacktraceCapture::Configured,
            EventBacktraceCapture::Never,
        ] {
            assert_eq!(
                capture_frames_with(policy, RUNTIME_TASK_POLICY.load(Ordering::Relaxed), || panic!("disabled capture")).1,
                0
            );
        }
    }

    #[test]
    fn local_ring_reset_reuse_and_release_preserve_activity() {
        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        let deadline = io.instant();
        let recorder = ThreadRecorder::new();
        assert_eq!(recorder.session.load(Ordering::Relaxed), 0);
        assert_eq!(
            recorder.thread_name[recorder.thread_name_len..],
            vec![0; MAX_THREAD_NAME_LEN - recorder.thread_name_len]
        );
        let capacity = EventBufferCapacity::new(64);
        assert!(recorder.begin_session_until(13, capacity, deadline));
        let slots = recorder.ring().unwrap().slots.as_ptr();
        recorder.write_index.store(71, Ordering::Relaxed);
        for (index, count) in recorder.class_events.iter().enumerate() {
            count.store(index as u64 + 2, Ordering::Relaxed);
        }
        assert!(recorder.begin_session_until(17, capacity, deadline));
        assert_eq!(recorder.ring().unwrap().slots.as_ptr(), slots);
        assert_eq!(recorder.ring_capacity.load(Ordering::Relaxed), 64);
        assert_eq!(recorder.session.load(Ordering::Relaxed), 17);
        assert_eq!(recorder.activity_session.load(Ordering::Relaxed), 17);
        assert_eq!(recorder.write_index.load(Ordering::Relaxed), 0);
        assert!(recorder.class_events.iter().all(|count| count.load(Ordering::Relaxed) == 0));
        recorder.write_index.store(9, Ordering::Relaxed);
        recorder.class_events[3].store(9, Ordering::Relaxed);
        assert!(recorder.clear(false, deadline));
        assert_eq!(recorder.session.load(Ordering::Relaxed), 0);
        assert_eq!(recorder.activity_session.load(Ordering::Relaxed), 0);
        assert_eq!(recorder.class_events[3].load(Ordering::Relaxed), 0);
        recorder.write_index.store(5, Ordering::Relaxed);
        recorder.class_events[2].store(5, Ordering::Relaxed);
        assert!(recorder.begin_session_until(19, EventBufferCapacity::new(128), deadline));
        assert_eq!(recorder.ring_capacity.load(Ordering::Relaxed), 128);
        assert_eq!(recorder.session.load(Ordering::Relaxed), 19);
        assert_eq!(recorder.write_index.load(Ordering::Relaxed), 0);
        assert!(recorder.class_events.iter().all(|count| count.load(Ordering::Relaxed) == 0));
        recorder.write_index.store(3, Ordering::Relaxed);
        recorder.class_events[3].store(3, Ordering::Relaxed);
        {
            let _guard = recorder.ring_lock_until(deadline).unwrap();
            recorder.release_ring_locked(&RETIRED_RINGS);
        }
        assert!(recorder.ring().is_none());
        assert_eq!(recorder.write_index.load(Ordering::Relaxed), 0);
        assert_eq!(recorder.session.load(Ordering::Relaxed), 0);
        assert_eq!(recorder.ring_capacity.load(Ordering::Relaxed), 0);
        assert_eq!(recorder.activity_session.load(Ordering::Relaxed), 19);
        assert_eq!(recorder.class_events[3].load(Ordering::Relaxed), 3);
    }

    #[test]
    fn wrapped_ring_snapshot_has_exact_retained_sequence_and_loss() {
        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        let deadline = io.instant();
        let recorder = ThreadRecorder::new();
        assert_eq!(recorder.snapshot_until(deadline).unwrap().log.total_events, 0);
        assert!(recorder.begin_session_until(13, EventBufferCapacity::new(64), deadline));
        for index in 0..70 {
            let slot = &recorder.ring().unwrap().slots[index & 63];
            let _guard = slot.lock_until(deadline).unwrap();
            // SAFETY: this test is the sole writer and holds the slot lock.
            unsafe {
                slot.data.get().write(EventData {
                    sequence: index as u64 + 1,
                    timestamp: EventTimestamp::from_ticks(index as u64 + 100),
                    kind: EventKind::MutexAccess,
                    payload: EventPayload::Object(ObjectId::new(index as u64 + 200)),
                    ..EventData::EMPTY
                });
            }
        }
        recorder.write_index.store(70, Ordering::Relaxed);
        let snapshot = recorder.snapshot_until(deadline).unwrap();
        assert_eq!((snapshot.log.total_events, snapshot.log.lost_events), (70, 6));
        assert_eq!(
            snapshot
                .events
                .iter()
                .map(|event| (event.sequence.get(), event.timestamp.ticks(), event.object_id().unwrap().get()))
                .collect::<Vec<_>>(),
            (6_u64..70).map(|index| (index + 1, index + 100, index + 200)).collect::<Vec<_>>()
        );
        assert!(recorder.clear(true, deadline));
        assert!(recorder.ring().is_none());
    }

    #[test]
    fn retired_budget_retains_single_oversized_ring_and_forgets_on_release() {
        let retired = Mutex::new(RetiredRings::empty());
        let owner = OwnedRecorder::new();
        let recorder = owner.recorder;
        let budget = 2 * std::mem::size_of::<Slot>();
        let bytes = budget + std::mem::size_of::<Slot>();
        register_retired_ring_with_budget(&retired, recorder, bytes, budget);
        assert_eq!(lock_retired_rings(&retired).allocated_bytes, bytes);
        assert_eq!(lock_retired_rings(&retired).rings.len(), 1);
        assert!(!recorder.release_on_unlock.load(Ordering::Relaxed));
        recorder.release_ring_locked(&retired);
        assert_eq!(lock_retired_rings(&retired).allocated_bytes, 0);
        assert!(lock_retired_rings(&retired).rings.is_empty());
    }

    #[test]
    fn retired_budget_retains_multiple_rings_within_budget() {
        let _test = TEST_LOCK.lock().unwrap();
        let retired_table = Mutex::new(RetiredRings::empty());
        let first_owner = OwnedRecorder::new();
        let second_owner = OwnedRecorder::new();
        let ring_bytes = MIN_EVENT_CAPACITY_PER_THREAD * std::mem::size_of::<Slot>();
        let budget = 2 * ring_bytes;

        register_retired_ring_with_budget(&retired_table, first_owner.recorder, ring_bytes, budget);
        register_retired_ring_with_budget(&retired_table, second_owner.recorder, ring_bytes, budget);

        let retired = lock_retired_rings(&retired_table);
        assert_eq!(retired.rings.len(), 2);
        assert_eq!(retired.allocated_bytes, 2 * ring_bytes);
        drop(retired);

        first_owner.recorder.release_ring_locked(&retired_table);
        second_owner.recorder.release_ring_locked(&retired_table);
    }

    #[test]
    fn retirement_registers_only_live_ring_bytes() {
        let retired = Mutex::new(RetiredRings::empty());
        let empty_owner = OwnedRecorder::new();
        let empty = empty_owner.recorder;
        empty.retire(&retired);
        assert!(empty.retired.load(Ordering::Acquire));
        assert!(lock_retired_rings(&retired).rings.is_empty());
        assert_eq!(lock_retired_rings(&retired).allocated_bytes, 0);
        let owner = OwnedRecorder::new();
        let recorder = owner.recorder;
        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        assert!(recorder.begin_session_until(13, EventBufferCapacity::new(64), io.instant()));
        recorder.retire(&retired);
        assert!(recorder.retired.load(Ordering::Acquire));
        assert_eq!(lock_retired_rings(&retired).allocated_bytes, 64 * std::mem::size_of::<Slot>());
        assert_eq!(lock_retired_rings(&retired).rings.len(), 1);
        recorder.schedule_retired_snapshot_release(&retired);
        assert!(recorder.release_on_unlock.load(Ordering::Acquire));
        assert_eq!(lock_retired_rings(&retired).allocated_bytes, 0);
        assert!(lock_retired_rings(&retired).rings.is_empty());
        assert!(
            recorder.ring().is_some(),
            "accounting must be removed before the held snapshot reader releases storage"
        );
        recorder.release_on_unlock.store(false, Ordering::Release);
        register_retired_ring(&retired, recorder, 64 * std::mem::size_of::<Slot>());
        recorder.release_retired_ring_with(&retired, |current| {
            assert!(ptr::eq(current, recorder));
            assert!(current.release_on_unlock.load(Ordering::Acquire));
            assert_eq!(lock_retired_rings(&retired).allocated_bytes, 0);
            assert!(
                lock_retired_rings(&retired).rings.is_empty(),
                "eviction must remove accounting before attempting a possibly contended ring lock"
            );
            None
        });
        assert!(recorder.ring().is_some());
        recorder.release_ring_locked(&retired);
        assert!(lock_retired_rings(&retired).rings.is_empty());
    }

    #[test]
    fn thread_name_uses_the_entire_fixed_capacity() {
        let name = "n".repeat(MAX_THREAD_NAME_LEN + 1);
        std::thread::Builder::new()
            .name(name)
            .spawn(|| {
                let recorder = ThreadRecorder::new();
                assert_eq!(recorder.thread_name_len, MAX_THREAD_NAME_LEN);
                assert_eq!(recorder.thread_name, [b'n'; MAX_THREAD_NAME_LEN]);
            })
            .unwrap()
            .join()
            .unwrap();
        std::thread::spawn(|| {
            let recorder = ThreadRecorder::new();
            assert_eq!(recorder.thread_name_len, 0);
            assert_eq!(recorder.thread_name, [0; MAX_THREAD_NAME_LEN]);
        })
        .join()
        .unwrap();
    }

    fn unmix(mut value: u64) -> ObjectId {
        value ^= (value >> 31) ^ (value >> 62);
        value = value.wrapping_mul(0x3196_42b2_d24d_8ec3);
        value ^= (value >> 27) ^ (value >> 54);
        value = value.wrapping_mul(0x96de_1b17_3f11_9089);
        value ^= (value >> 30) ^ (value >> 60);
        ObjectId::new(value.wrapping_sub(0x9e37_79b9_7f4a_7c15))
    }

    #[test]
    fn empty_recorder_state_and_retired_pointer_identity() {
        let first = ThreadRecorder::new();
        let second = ThreadRecorder::new();
        assert!(retired_ring_matches(&first, &first));
        assert!(!retired_ring_matches(&first, &second));
        assert_eq!(first.activity_session.load(Ordering::Relaxed), 0);
        assert_eq!(first.ring_capacity.load(Ordering::Relaxed), 0);
        assert_eq!(first.write_index.load(Ordering::Relaxed), 0);
        assert!(first.ring().is_none());
        assert!(first.class_events.iter().all(|count| count.load(Ordering::Relaxed) == 0));
        assert!(!first.writer_active.load(Ordering::Relaxed));
    }

    #[test]
    fn never_backtrace_has_exactly_zero_frames() {
        struct Restore(u64);
        impl Drop for Restore {
            fn drop(&mut self) {
                RUNTIME_TASK_POLICY.store(self.0, Ordering::SeqCst);
            }
        }
        let _test = TEST_LOCK.lock().unwrap();
        let _restore =
            Restore(RUNTIME_TASK_POLICY.swap(encode_policy(RecordingPolicy::enabled().capture_backtraces(true)), Ordering::SeqCst));
        assert_eq!(
            capture_frames_with(
                EventBacktraceCapture::Never,
                RUNTIME_TASK_POLICY.load(Ordering::Relaxed),
                || panic!("never capture")
            )
            .1,
            0
        );
    }

    #[test]
    fn sampling_includes_exact_nonpower_threshold() {
        for denominator in [3, 5, 7, 999_999] {
            let sampling = EventSampling::one_in(denominator).unwrap();
            let threshold = u64::MAX / denominator as u64;
            assert!(sampling.includes(unmix(threshold - 1)));
            assert!(sampling.includes(unmix(threshold)));
            assert!(!sampling.includes(unmix(threshold + 1)));
        }
        for denominator in [2, 4, 64] {
            let sampling = EventSampling::one_in(denominator).unwrap();
            assert!(sampling.includes(unmix(denominator as u64)));
            assert!(!sampling.includes(unmix(denominator as u64 + 1)));
        }
    }

    #[test]
    fn selection_revalidates_without_reading_clock_or_recording() {
        struct Restore(u64, u64);
        impl Drop for Restore {
            fn drop(&mut self) {
                ACTIVE_SESSION.store(self.0, Ordering::SeqCst);
                GENERAL_POLICY.store(self.1, Ordering::SeqCst);
            }
        }
        let _test = TEST_LOCK.lock().unwrap();
        let policy = encode_policy(RecordingPolicy::enabled());
        let _restore = Restore(
            ACTIVE_SESSION.swap(13, Ordering::SeqCst),
            GENERAL_POLICY.swap(policy, Ordering::SeqCst),
        );
        ACTIVE_SESSION.store(0, Ordering::SeqCst);
        assert_eq!(try_record(EventClass::General, || panic!("inactive builder")), None);
        ACTIVE_SESSION.store(13, Ordering::SeqCst);
        {
            let _suppression = SuppressionGuard::enter();
            assert_eq!(try_record(EventClass::General, || panic!("suppressed builder")), None);
        }
        GENERAL_POLICY.store(disabled_policy(policy), Ordering::SeqCst);
        assert_eq!(try_record(EventClass::General, || panic!("disabled builder")), None);
    }

    const ACTIVITY_CLASSES: [(EventClass, EventKind); 6] = [
        (EventClass::Allocation, EventKind::Allocation),
        (EventClass::General, EventKind::MutexAccess),
        (EventClass::ArcDereference, EventKind::ArcDeref),
        (EventClass::RuntimeTask, EventKind::TaskSpawned),
        (EventClass::Io, EventKind::IoReadStarted),
        (EventClass::Cache, EventKind::CacheHit),
    ];

    #[test]
    fn activity_attributes_all_classes_and_excludes_suppressed_and_disabled_events() {
        let _test = TEST_LOCK.lock().unwrap();
        configure(timeout_configuration());
        clear_buffers().unwrap();
        for (index, (class, kind)) in ACTIVITY_CLASSES.into_iter().enumerate() {
            for _ in 0..=index {
                record(class, || Some(Record::object(kind, ObjectId::new(1))));
            }
            let _suppression = SuppressionGuard::enter();
            record(class, || panic!("suppressed events must not be constructed"));
        }
        let before = try_activity().unwrap();
        configure(Configuration::default());
        for (class, _) in ACTIVITY_CLASSES {
            record(class, || panic!("disabled events must not be constructed"));
        }
        let after = try_activity().unwrap();
        assert_eq!(
            (
                before.class_events,
                before.statistics.total_events,
                after.class_events,
                after.threads
            ),
            ([1, 2, 3, 4, 5, 6], 21, [1, 2, 3, 4, 5, 6], before.threads)
        );
        clear_buffers().unwrap();
    }

    #[test]
    fn activity_excludes_sampled_out_events_in_every_class() {
        let _test = TEST_LOCK.lock().unwrap();
        let sampling = EventSampling::one_in(2).unwrap();
        let policy = Policy {
            event_sampling: sampling,
            ..Policy::enabled()
        };
        configure(
            Configuration::new()
                .allocations(policy)
                .general_events(policy)
                .arc_dereferences(policy)
                .runtime_tasks(policy)
                .io(policy)
                .cache(policy)
                .event_capacity_per_thread(EventBufferCapacity::new(64)),
        );
        clear_buffers().unwrap();
        let selected = (1..100).map(ObjectId::new).find(|id| sampling.includes(*id)).unwrap();
        let skipped = (1..100).map(ObjectId::new).find(|id| !sampling.includes(*id)).unwrap();
        for (class, kind) in ACTIVITY_CLASSES {
            record(class, || Some(Record::object(kind, skipped)));
        }
        let excluded = try_activity().unwrap();
        for (class, kind) in ACTIVITY_CLASSES {
            record(class, || Some(Record::object(kind, selected)));
        }
        record(EventClass::General, || Some(Record::object(EventKind::ArcDeref, selected)));
        let included = try_activity().unwrap();
        assert_eq!(
            (
                excluded.class_events,
                excluded.threads.len(),
                included.class_events,
                included.statistics.total_events
            ),
            ([0; 6], 0, [1; 6], 6)
        );
        configure(Configuration::default());
        clear_buffers().unwrap();
    }

    #[test]
    fn activity_reports_actual_ring_fill_before_and_after_wrap() {
        let _test = TEST_LOCK.lock().unwrap();
        for capacity in [64, 128] {
            configure(
                Configuration::new()
                    .general_events(Policy::enabled())
                    .event_capacity_per_thread(EventBufferCapacity::new(capacity)),
            );
            clear_buffers().unwrap();
            let thread_id = thread_id();
            for count in 1..=capacity + 3 {
                record(EventClass::General, || {
                    Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
                });
                if [31, capacity, capacity + 3].contains(&count) {
                    let activity = try_activity().unwrap();
                    let thread = &activity.threads[0];
                    assert_eq!(
                        (
                            thread.thread_id,
                            thread.total_events,
                            thread.retained_events,
                            thread.lost_events,
                            thread.event_capacity,
                            thread.retired,
                            activity.class_events,
                        ),
                        (
                            thread_id,
                            count as u64,
                            count.min(capacity) as u64,
                            count.saturating_sub(capacity) as u64,
                            capacity as u64,
                            false,
                            [0, count as u64, 0, 0, 0, 0],
                        )
                    );
                }
            }
            configure(Configuration::new().event_capacity_per_thread(EventBufferCapacity::new(capacity * 2)));
            let stopped = try_activity().unwrap();
            assert_eq!(
                (stopped.statistics.event_capacity_per_thread, stopped.threads[0].event_capacity),
                ((capacity * 2) as u64, capacity as u64)
            );
        }
        configure(Configuration::default());
        clear_buffers().unwrap();
    }

    #[test]
    fn activity_resets_with_clear_release_stop_and_restart() {
        let _test = TEST_LOCK.lock().unwrap();
        let enabled = timeout_configuration();
        configure(enabled);
        clear_buffers().unwrap();
        for disposition in [
            crate::snapshot::EventBufferDisposition::Clear,
            crate::snapshot::EventBufferDisposition::Release,
            crate::snapshot::EventBufferDisposition::Stop,
        ] {
            record(EventClass::Cache, || Some(Record::object(EventKind::CacheHit, ObjectId::new(1))));
            let before = try_activity().unwrap();
            if disposition == crate::snapshot::EventBufferDisposition::Clear {
                clear_buffers().unwrap();
            } else {
                try_snapshot(disposition).unwrap();
            }
            let after = try_activity().unwrap();
            assert_eq!(
                (after.class_events, after.statistics.total_events, after.threads.len()),
                ([0; 6], 0, 0)
            );
            assert_ne!(after.session_id, before.session_id);
            if disposition == crate::snapshot::EventBufferDisposition::Stop {
                configure(enabled);
            } else {
                assert_eq!(configuration(), enabled);
            }
            record(EventClass::Cache, || Some(Record::object(EventKind::CacheMiss, ObjectId::new(1))));
            let restarted = try_activity().unwrap();
            assert_ne!(restarted.session_id, before.session_id);
            assert_eq!((restarted.class_events, restarted.threads[0].total_events), ([0, 0, 0, 0, 0, 1], 1));
            clear_buffers().unwrap();
        }
        configure(enabled.event_capacity_per_thread(EventBufferCapacity::new(128)));
        record(EventClass::General, || {
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
        });
        let resized = try_activity().unwrap();
        assert_eq!((resized.class_events, resized.threads[0].event_capacity), ([0, 1, 0, 0, 0, 0], 128));
        configure(Configuration::default());
        clear_buffers().unwrap();
    }

    #[test]
    fn activity_does_not_read_locked_event_slots_or_change_recorder_state() {
        let _test = TEST_LOCK.lock().unwrap();
        configure(timeout_configuration());
        clear_buffers().unwrap();
        record(EventClass::General, || {
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
        });
        // SAFETY: this thread owns the process-lifetime recorder and its writer context.
        let recorder = unsafe { &*local_recorder() };
        let before = try_activity().unwrap();
        let ring_address = recorder.ring().unwrap().slots.as_ptr();
        let slot = recorder.ring().unwrap().slots[0].lock_until(wait_deadline()).unwrap();
        let after = try_activity().unwrap();
        assert_eq!(
            (after.statistics, after.session_id, after.class_events, after.threads),
            (before.statistics, before.session_id, before.class_events, before.threads)
        );
        assert_eq!(recorder.ring().unwrap().slots.as_ptr(), ring_address);
        drop(slot);
        configure(Configuration::default());
        clear_buffers().unwrap();
    }

    #[test]
    fn activity_retains_exited_thread_counts_after_ring_release() {
        let _test = TEST_LOCK.lock().unwrap();
        configure(timeout_configuration());
        let (previous_ready_tx, previous_ready_rx) = std::sync::mpsc::channel();
        let (previous_exit_tx, previous_exit_rx) = std::sync::mpsc::channel();
        let previous = std::thread::spawn(move || {
            record(EventClass::General, || {
                Some(Record::object(EventKind::MutexAccess, ObjectId::new(2)))
            });
            previous_ready_tx.send(()).unwrap();
            previous_exit_rx.recv().unwrap();
        });
        previous_ready_rx.recv().unwrap();
        // A previous test thread can retire after releasing TEST_LOCK. Release
        // its ring so that late retirement cannot evict this test's history.
        try_snapshot(crate::snapshot::EventBufferDisposition::Release).unwrap();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (exit_tx, exit_rx) = std::sync::mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("activity-worker".into())
            .spawn(move || {
                record(EventClass::General, || {
                    Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
                });
                ready_tx.send(thread_id()).unwrap();
                exit_rx.recv().unwrap();
            })
            .unwrap();
        let thread_id = ready_rx.recv().unwrap();
        let active = try_activity().unwrap();
        assert_eq!(
            active.threads,
            vec![ThreadStatistics {
                thread_id,
                name: "activity-worker".into(),
                total_events: 1,
                retained_events: 1,
                lost_events: 0,
                event_capacity: 64,
                retired: false,
            }]
        );
        exit_tx.send(()).unwrap();
        worker.join().unwrap();
        previous_exit_tx.send(()).unwrap();
        previous.join().unwrap();
        let retired = try_activity().unwrap();
        let reread = try_activity().unwrap();
        assert_eq!((retired.threads[0].retired, retired.class_events), (true, [0, 1, 0, 0, 0, 0]));
        assert_eq!(
            (reread.statistics, reread.threads, reread.class_events),
            (retired.statistics, retired.threads, retired.class_events)
        );
        let captured = try_snapshot(crate::snapshot::EventBufferDisposition::Retain).unwrap().unwrap();
        let released = try_activity().unwrap();
        assert_eq!(
            (
                captured.events.len(),
                released.session_id,
                released.statistics.total_events,
                released.class_events,
                released.threads,
            ),
            (
                1,
                active.session_id,
                0,
                [0, 1, 0, 0, 0, 0],
                vec![ThreadStatistics {
                    thread_id,
                    name: "activity-worker".into(),
                    total_events: 1,
                    retained_events: 0,
                    lost_events: 1,
                    event_capacity: 0,
                    retired: true,
                }],
            )
        );
        configure(Configuration::default());
        clear_buffers().unwrap();
    }

    #[test]
    fn activity_class_totals_survive_retired_ring_eviction_with_concurrent_growth() {
        let _test = TEST_LOCK.lock().unwrap();
        configure(timeout_configuration());
        clear_buffers().unwrap();
        let retired_table = std::sync::Arc::new(Mutex::new(RetiredRings::empty()));
        let emit_classes = || {
            std::thread::spawn({
                let retired_table = std::sync::Arc::clone(&retired_table);
                move || {
                    for (class, kind) in ACTIVITY_CLASSES {
                        record(class, || Some(Record::object(kind, ObjectId::new(1))));
                    }
                    let budget = MIN_EVENT_CAPACITY_PER_THREAD * std::mem::size_of::<Slot>();
                    let recorder = LOCAL_RECORDER
                        .with(|local| local.retire_with_budget(&retired_table, budget))
                        .unwrap();
                    recorder.thread_id
                }
            })
            .join()
            .unwrap()
        };
        let evicted_id = emit_classes();
        let before = try_activity().unwrap();
        assert_eq!(before.class_events, [1; 6]);
        let retained_id = emit_classes();
        for _ in 0..10 {
            record(EventClass::General, || {
                Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
            });
        }
        let after = try_activity().unwrap();
        let evicted = after.threads.iter().find(|thread| thread.thread_id == evicted_id).unwrap();
        let retained = after.threads.iter().find(|thread| thread.thread_id == retained_id).unwrap();
        assert_eq!(
            (
                after.session_id,
                after.class_events,
                after.statistics.total_events,
                (
                    evicted.total_events,
                    evicted.event_capacity,
                    evicted.retained_events,
                    evicted.lost_events
                ),
                (retained.total_events, retained.event_capacity, retained.retained_events),
            ),
            (before.session_id, [2, 12, 2, 2, 2, 2], 16, (6, 0, 0, 6), (6, 64, 6))
        );
        try_snapshot(crate::snapshot::EventBufferDisposition::Retain).unwrap();
        let captured = try_activity().unwrap();
        assert_eq!(
            (
                captured.session_id,
                captured.class_events,
                captured.statistics.total_events,
                captured.threads.len()
            ),
            (before.session_id, [2, 12, 2, 2, 2, 2], 10, 3)
        );
        clear_buffers().unwrap();
        let cleared = try_activity().unwrap();
        assert_ne!(cleared.session_id, before.session_id);
        assert_eq!((cleared.class_events, cleared.threads.len()), ([0; 6], 0));
        configure(Configuration::default());
    }

    #[test]
    fn activity_partial_clear_failure_changes_the_rate_generation() {
        let _test = TEST_LOCK.lock().unwrap();
        configure(timeout_configuration());
        clear_buffers().unwrap();
        record(EventClass::General, || {
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
        });
        std::thread::spawn(|| {
            record(EventClass::General, || {
                Some(Record::object(EventKind::MutexAccess, ObjectId::new(2)))
            });
        })
        .join()
        .unwrap();
        let before = try_activity().unwrap();
        let source_session = LAST_SESSION.load(Ordering::Acquire);
        // SAFETY: this thread owns the process-lifetime recorder.
        let recorder = unsafe { &*local_recorder() };
        let ring = recorder.ring_lock();
        let failed = clear_buffers().is_err();
        drop(ring);
        let after = try_activity().unwrap();
        assert_eq!(
            (
                failed,
                before.class_events,
                after.class_events,
                LAST_SESSION.load(Ordering::Acquire)
            ),
            (true, [0, 2, 0, 0, 0, 0], [0, 1, 0, 0, 0, 0], source_session)
        );
        assert_ne!(after.session_id, before.session_id);
        record(EventClass::General, || {
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(3)))
        });
        let resumed = try_activity().unwrap();
        assert_eq!((resumed.session_id, resumed.class_events), (after.session_id, [0, 2, 0, 0, 0, 0]));
        configure(Configuration::default());
        clear_buffers().unwrap();
    }

    #[test]
    fn activity_read_cannot_cross_a_clear_session_boundary() {
        static RESET_ATTEMPTED: AtomicBool = AtomicBool::new(false);

        let _test = TEST_LOCK.lock().unwrap();
        configure(timeout_configuration());
        clear_buffers().unwrap();
        record(EventClass::General, || {
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
        });
        let before = try_activity().unwrap();
        let reader_ready = Arc::new(Barrier::new(2));
        let reader_start = Arc::new(Barrier::new(2));
        let reset_ready = Arc::new(Barrier::new(2));
        let reset_start = Arc::new(Barrier::new(2));
        let reader = std::thread::spawn({
            let reader_ready = Arc::clone(&reader_ready);
            let reader_start = Arc::clone(&reader_start);
            move || {
                reader_ready.wait();
                reader_start.wait();
                try_activity().unwrap()
            }
        });
        RESET_ATTEMPTED.store(false, Ordering::Release);
        let reset = std::thread::spawn({
            let reset_ready = Arc::clone(&reset_ready);
            let reset_start = Arc::clone(&reset_start);
            move || {
                reset_ready.wait();
                reset_start.wait();
                TEST_RECORDER_PAUSE.set(Some(TestRecorderPause {
                    spin: || {
                        RESET_ATTEMPTED.store(true, Ordering::Release);
                        std::hint::spin_loop();
                    },
                    yield_now: || {
                        RESET_ATTEMPTED.store(true, Ordering::Release);
                        std::thread::yield_now();
                    },
                }));
                clear_buffers()
            }
        });
        // Both workers reach their start gates before either recorder deadline
        // begins, so virtual time cannot expire a reader during thread creation.
        reader_ready.wait();
        reset_ready.wait();
        // SAFETY: this thread owns the process-lifetime recorder.
        let recorder = unsafe { &*local_recorder() };
        let ring = recorder.ring_lock();
        let mut reader_exited = false;
        reader_start.wait();
        testing::execute_or_terminate_process(|| {
            loop {
                if CONFIGURATION_LOCKED.load(Ordering::Acquire) {
                    break;
                }
                if reader.is_finished() {
                    // The reader may finish as the lock transition becomes
                    // visible, so preserve an observed lock before treating
                    // the early exit as a failure.
                    if !CONFIGURATION_LOCKED.load(Ordering::Acquire) {
                        reader_exited = true;
                        break;
                    }
                    break;
                }
                std::thread::yield_now();
            }
        });
        if reader_exited {
            drop(ring);
            reset_start.wait();
            let _ = reset.join();
            reader.join().unwrap();
            panic!("activity reader returned without locking the recorder configuration");
        }
        reset_start.wait();
        testing::execute_or_terminate_process(|| {
            while !RESET_ATTEMPTED.load(Ordering::Acquire) && !reset.is_finished() {
                std::thread::yield_now();
            }
        });
        // Releasing the ring lets the reader complete its old-session snapshot.
        // The reset has already contended on the configuration lock, so it
        // cannot acquire that lock until the reader releases it.
        drop(ring);
        let observed = reader.join().unwrap();
        reset.join().unwrap().unwrap();
        let cleared = try_activity().unwrap();
        assert_eq!(
            (observed.session_id, observed.class_events),
            (before.session_id, [0, 1, 0, 0, 0, 0])
        );
        assert_ne!(cleared.session_id, observed.session_id);
        assert_eq!((cleared.class_events, cleared.threads.len()), ([0; 6], 0));
        configure(Configuration::default());
    }

    #[test]
    fn contended_ring_rejects_a_new_session_without_changing_the_old_one() {
        let recorder = ThreadRecorder::new();
        let capacity = EventBufferCapacity::new(64);
        let event = Record::object(EventKind::MutexAccess, ObjectId::new(1));
        assert!(recorder.record(1, capacity, &event, None, [0; MAX_STACK_FRAMES], 0));
        let ring = recorder.ring_lock();
        let accepted = recorder.record(2, capacity, &event, None, [0; MAX_STACK_FRAMES], 0);
        drop(ring);
        let captured = recorder.snapshot();
        assert_eq!(
            (
                accepted,
                recorder.session.load(Ordering::Acquire),
                captured.log.total_events,
                captured.events.len()
            ),
            (false, 1, 1, 1)
        );
    }

    #[test]
    fn contended_slot_drops_an_event_and_releases_the_writer() {
        let _test = TEST_LOCK.lock().unwrap();
        configure(
            Configuration::new()
                .general_events(Policy::enabled())
                .event_capacity_per_thread(EventBufferCapacity::new(64)),
        );
        let event = Record::object(EventKind::MutexAccess, ObjectId::new(1));
        try_record(EventClass::General, || Some(event.clone())).unwrap();
        // SAFETY: this thread owns the process-lifetime recorder and its writer context.
        let recorder = unsafe { &*local_recorder() };
        let slot = recorder.ring().unwrap().slots[1].lock_until(wait_deadline()).unwrap();
        let accepted = try_record(EventClass::General, || Some(event.clone())).is_some();
        drop(slot);
        let writer_active = recorder.writer_active.load(Ordering::Acquire);
        let resumed = try_record(EventClass::General, || Some(event)).is_some();
        let activity = try_activity().unwrap();
        let captured = snapshot(crate::snapshot::EventBufferDisposition::Release).unwrap();
        configure(Configuration::default());
        assert_eq!(
            (
                accepted,
                writer_active,
                resumed,
                activity.class_events,
                captured.events.iter().map(|event| event.sequence.get()).collect::<Vec<_>>()
            ),
            (false, false, true, [0, 3, 0, 0, 0, 0], vec![1, 3])
        );
    }

    #[test]
    fn expired_snapshot_releases_ring_lock_when_a_slot_is_busy() {
        let recorder = ThreadRecorder::new();
        let capacity = EventBufferCapacity::new(64);
        assert!(recorder.record(
            1,
            capacity,
            &Record::object(EventKind::MutexAccess, ObjectId::new(1)),
            None,
            [0; MAX_STACK_FRAMES],
            0
        ));
        let slot = recorder.ring().unwrap().slots[0].lock_until(wait_deadline()).unwrap();
        let timed_out = recorder.snapshot_until(Instant::now()).is_none();
        let ring_released = !recorder.ring_locked.load(Ordering::Acquire);
        drop(slot);
        assert_eq!((timed_out, ring_released, recorder.snapshot().events.len()), (true, true, 1));
    }

    #[test]
    fn contended_statistics_returns_error_and_legacy_fallback() {
        let _test = TEST_LOCK.lock().unwrap();
        configure(
            Configuration::new()
                .general_events(Policy::enabled())
                .event_capacity_per_thread(EventBufferCapacity::new(64)),
        );
        // SAFETY: this thread owns the process-lifetime recorder.
        let recorder = unsafe { &*local_recorder() };
        let ring = recorder.ring_lock();
        let error = try_statistics().unwrap_err().to_string();
        let fallback = statistics();
        drop(ring);
        let expected = Statistics {
            event_capacity_per_thread: 64,
            recording: last_recording_policies(),
            ..Statistics::default()
        };
        configure(Configuration::default());
        assert_eq!(
            (error.as_str(), fallback),
            ("seismograph recorder statistics timed out waiting for an event ring", expected)
        );
    }

    fn timeout_configuration() -> Configuration {
        Configuration::new()
            .allocations(Policy::enabled())
            .general_events(Policy::enabled())
            .arc_dereferences(Policy::enabled())
            .runtime_tasks(Policy::enabled())
            .io(Policy::enabled())
            .cache(Policy::enabled())
            .event_capacity_per_thread(EventBufferCapacity::new(64))
    }

    #[test]
    fn destructive_snapshot_restores_recording_after_writer_timeout() {
        let _test = TEST_LOCK.lock().unwrap();
        let expected = timeout_configuration();
        configure(expected);
        let session = ACTIVE_SESSION.load(Ordering::Acquire);
        // SAFETY: this thread owns the process-lifetime recorder.
        let recorder = unsafe { &*local_recorder() };
        recorder.writer_active.store(true, Ordering::SeqCst);
        let writer = WriterActiveGuard { recorder };
        let error = destructive_snapshot(crate::snapshot::EventBufferDisposition::Release).unwrap_err();
        drop(writer);
        let restored = (configuration(), ACTIVE_SESSION.load(Ordering::Acquire));
        let resumed = try_record(EventClass::General, || {
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
        });
        configure(Configuration::default());
        assert_eq!(
            (error.to_string(), restored, resumed.map(Generation::get)),
            (
                "seismograph snapshot timed out waiting for active event writers".into(),
                (expected, session),
                Some(session)
            )
        );
    }

    #[test]
    fn destructive_snapshot_restores_recording_after_snapshot_timeout() {
        let _test = TEST_LOCK.lock().unwrap();
        let expected = timeout_configuration();
        configure(expected);
        let event = Record::object(EventKind::MutexAccess, ObjectId::new(1));
        let session = try_record(EventClass::General, || Some(event.clone())).unwrap();
        // SAFETY: this thread owns the process-lifetime recorder.
        let recorder = unsafe { &*local_recorder() };
        let ring = recorder.ring_lock();
        let error = destructive_snapshot(crate::snapshot::EventBufferDisposition::Release).unwrap_err();
        drop(ring);
        let restored = (configuration(), ACTIVE_SESSION.load(Ordering::Acquire));
        let resumed = try_record(EventClass::General, || Some(event)).is_some();
        let captured = snapshot(crate::snapshot::EventBufferDisposition::Release).unwrap();
        configure(Configuration::default());
        assert_eq!(
            (error.to_string(), restored, resumed, captured.events.len()),
            (
                "seismograph snapshot timed out waiting for an event recorder".into(),
                (expected, session.get()),
                true,
                2
            )
        );
    }

    #[test]
    fn destructive_snapshot_restores_recording_when_clearing_an_older_ring_times_out() {
        let _test = TEST_LOCK.lock().unwrap();
        configure(Configuration::default());
        // A recorder with no events in the new session is skipped during capture,
        // but its retained ring still needs clearing.
        let recorder = local_recorder();
        let expected = timeout_configuration();
        configure(expected);
        let session = ACTIVE_SESSION.load(Ordering::Acquire);
        // SAFETY: this thread owns the process-lifetime recorder.
        let recorder = unsafe { &*recorder };
        let ring = recorder.ring_lock();
        let error = destructive_snapshot(crate::snapshot::EventBufferDisposition::Clear).unwrap_err();
        drop(ring);
        let restored = (configuration(), ACTIVE_SESSION.load(Ordering::Acquire));
        let resumed = try_record(EventClass::General, || {
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
        });
        configure(Configuration::default());
        assert_eq!(
            (error.to_string(), restored, resumed.map(Generation::get)),
            (
                "seismograph snapshot timed out clearing an event recorder".into(),
                (expected, session),
                Some(session)
            )
        );
    }

    fn assert_configuration_timeout(mut operation: impl FnMut(Instant) -> Result<(), crate::Error>, message: &str) {
        let _test = TEST_LOCK.lock().unwrap();
        let expected = timeout_configuration();
        configure(expected);
        let session = ACTIVE_SESSION.load(Ordering::Acquire);
        let generation = ACTIVITY_GENERATION.load(Ordering::Acquire);
        let lock = ConfigurationLock::acquire();
        let error = operation(Instant::now()).unwrap_err();
        let still_locked = ConfigurationLock::acquire_until(Instant::now()).is_none();
        drop(lock);
        let restored = (
            configuration(),
            ACTIVE_SESSION.load(Ordering::Acquire),
            ACTIVITY_GENERATION.load(Ordering::Acquire),
        );
        let recovered = operation(wait_deadline()).is_ok();
        configure(Configuration::default());

        assert_eq!(error.to_string(), message);
        assert_eq!(restored, (expected, session, generation));
        assert!(still_locked);
        assert!(recovered);
    }

    #[test]
    fn activity_configuration_timeout_preserves_recording() {
        for include_threads in [false, true] {
            assert_configuration_timeout(
                |deadline| read_activity_until(include_threads, deadline).map(|_| ()),
                "seismograph recorder statistics timed out waiting for configuration",
            );
        }
    }

    #[test]
    fn retained_snapshot_configuration_timeout_preserves_recording() {
        assert_configuration_timeout(
            |deadline| try_snapshot_with_configuration_deadline(crate::snapshot::EventBufferDisposition::Retain, deadline).map(|_| ()),
            "seismograph snapshot timed out waiting for configuration",
        );
    }

    #[test]
    fn clear_configuration_timeout_preserves_recording() {
        assert_configuration_timeout(
            |deadline| reset_event_buffers_until(crate::snapshot::EventBufferDisposition::Clear, false, wait_expired, deadline).map(|_| ()),
            "seismograph recorder timed out waiting for configuration",
        );
    }

    #[test]
    fn expired_configuration_lock_can_be_acquired_after_release() {
        let _test = TEST_LOCK.lock().unwrap();
        let lock = ConfigurationLock::acquire();
        let blocked = ConfigurationLock::acquire_until(Instant::now()).is_none();
        drop(lock);
        let acquired = ConfigurationLock::acquire_until(Instant::now()).is_some();
        assert_eq!((blocked, acquired), (true, true));
    }

    #[test]
    fn expired_configuration_acquisition_preserves_error_context_and_lock_ownership() {
        let _test = TEST_LOCK.lock().unwrap();
        let lock = ConfigurationLock::acquire();
        let message = "test acquisition timed out";
        let Err(error) = ConfigurationLock::acquire_until_or_error(Instant::now(), message) else {
            panic!("a held configuration lock must reject an expired acquisition");
        };

        assert!(error.to_string().contains(message));
        assert!(ConfigurationLock::acquire_until(Instant::now()).is_none());
        drop(lock);
        let _lock = ConfigurationLock::acquire_until_or_error(Instant::now(), message).unwrap();
    }

    #[test]
    fn blocking_configuration_acquisition_retries_after_its_bounded_wait() {
        let _test = TEST_LOCK.lock().unwrap();
        let mut attempts = 0;
        let lock = ConfigurationLock::acquire_with(|_| {
            attempts += 1;
            (attempts > 1).then(|| {
                CONFIGURATION_LOCKED
                    .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                    .expect("test acquisition owns the otherwise uncontended lock");
                ConfigurationLock
            })
        });
        assert_eq!(attempts, 2);
        drop(lock);
    }

    #[cfg(any(test, feature = "monitor"))]
    fn monitor_connection() -> (crate::monitor::Monitor, seismograph_protocol::transport::Connection) {
        use seismograph_protocol::message::{Request, Response};

        let io = seismograph_protocol::io::MonitorIo::new_mocked().0;
        let monitor = crate::monitor::Monitor::builder()
            .io(io.clone())
            .name("recorder-timeout")
            .start()
            .unwrap();
        let mut stream = seismograph_protocol::transport::Connection::connect(&io, monitor.descriptor(), Duration::from_secs(2)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        stream.set_write_timeout(Some(Duration::from_secs(10))).unwrap();
        seismograph_protocol::write_request(&mut stream, 1, &Request::Hello).unwrap();
        assert!(matches!(
            seismograph_protocol::read_response(&mut stream).unwrap(),
            (1, Response::Hello { .. })
        ));
        (monitor, stream)
    }

    #[cfg(any(test, feature = "monitor"))]
    #[test]
    fn monitor_reports_busy_statistics_and_recovers_on_the_same_connection() {
        use seismograph_protocol::message::{Request, Response};

        let _test = TEST_LOCK.lock().unwrap();
        let (_monitor, mut stream) = monitor_connection();
        // SAFETY: this thread owns the process-lifetime recorder.
        let recorder = unsafe { &*local_recorder() };
        let ring = recorder.ring_lock();
        seismograph_protocol::write_request(&mut stream, 2, &Request::ReadRecorderStatistics).unwrap();
        let response = seismograph_protocol::read_response(&mut stream).unwrap();
        drop(ring);
        seismograph_protocol::write_request(&mut stream, 3, &Request::ReadRecorderStatistics).unwrap();
        let resumed = seismograph_protocol::read_response(&mut stream).unwrap();
        assert_eq!(
            (response, matches!(resumed, (3, Response::RecorderStatistics(_)))),
            (
                (
                    2,
                    Response::Error("seismograph recorder statistics timed out waiting for an event ring".into())
                ),
                true
            )
        );
    }

    #[cfg(any(test, feature = "monitor"))]
    #[test]
    fn monitor_rejects_configuration_changes_while_locked_without_changing_policies() {
        use seismograph_protocol::message::{RecordingConfiguration, Request, Response};

        let _test = TEST_LOCK.lock().unwrap();
        configure(Configuration::default());
        let (_monitor, mut stream) = monitor_connection();
        let lock = ConfigurationLock::acquire();
        let requested = seismograph_protocol::message::RecordingPolicy {
            enabled: true,
            ..Default::default()
        };
        seismograph_protocol::write_request(&mut stream, 2, &Request::SetCacheRecording(requested)).unwrap();
        let cache_response = seismograph_protocol::read_response(&mut stream).unwrap();
        seismograph_protocol::write_request(
            &mut stream,
            3,
            &Request::SetRecording(RecordingConfiguration {
                general_events: requested,
                ..Default::default()
            }),
        )
        .unwrap();
        let general_response = seismograph_protocol::read_response(&mut stream).unwrap();
        let unchanged = configuration();
        drop(lock);
        seismograph_protocol::write_request(&mut stream, 4, &Request::SetCacheRecording(requested)).unwrap();
        let resumed = seismograph_protocol::read_response(&mut stream).unwrap();
        configure(Configuration::default());
        let expected_error = Response::Error("seismograph recording configuration timed out waiting for another operation".into());
        assert_eq!(
            (cache_response, general_response, unchanged, resumed),
            (
                (2, expected_error.clone()),
                (3, expected_error),
                Configuration::default(),
                (4, Response::Acknowledged)
            )
        );
    }

    #[test]
    fn zero_initialized_policy_uses_default_sampling() {
        assert_eq!(decode_sampling(0), EventSampling::ALL);
    }

    #[test]
    fn symbol_lookup_address_preserves_recorded_identity_semantics() {
        let address = Address::new(0x1000);
        #[cfg(windows)]
        assert_eq!(symbol_lookup_address(address), Address::new(0x0fff));
        #[cfg(not(windows))]
        assert_eq!(symbol_lookup_address(address), address);
        assert_eq!(symbol_lookup_address(Address::new(0)), Address::new(0));
    }

    struct LateTelemetryUser;

    impl Drop for LateTelemetryUser {
        fn drop(&mut self) {
            record(EventClass::Allocation, || {
                Some(Record::object(EventKind::Deallocation, ObjectId::new(1)))
            });
        }
    }

    thread_local! {
        static LATE_TELEMETRY_USER: LateTelemetryUser = const { LateTelemetryUser };
    }

    #[test]
    fn omitted_event_builders_do_not_initialize_recorders_and_allow_later_events() {
        let _test = TEST_LOCK.lock().unwrap();
        configure(timeout_configuration());
        clear_buffers().unwrap();
        let before = try_activity().unwrap().statistics;
        std::thread::spawn(move || {
            let registered = RECORDERS.load(Ordering::Acquire);
            let constructed = Cell::new(0);
            record(EventClass::General, || {
                constructed.set(constructed.get() + 1);
                None
            });
            let omitted_session = try_record(EventClass::General, || {
                constructed.set(constructed.get() + 1);
                None
            });
            let after = try_activity().unwrap();
            assert_eq!(
                (
                    constructed.get(),
                    omitted_session,
                    LOCAL_RECORDER.with(|local| local.recorder.get().is_null()),
                    RECORDERS.load(Ordering::Acquire),
                    after.statistics,
                    after.class_events,
                    after.threads.len(),
                ),
                (2, None, true, registered, before, [0; 6], 0)
            );

            record(EventClass::General, || {
                Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
            });
            assert_eq!(
                try_record(EventClass::General, || Some(Record::object(
                    EventKind::MutexAccess,
                    ObjectId::new(2)
                ))),
                generation()
            );
        })
        .join()
        .unwrap();
        let captured = snapshot(crate::snapshot::EventBufferDisposition::Release).unwrap();
        configure(Configuration::default());
        assert_eq!(
            captured.events.iter().filter_map(Event::object_id).collect::<Vec<_>>(),
            vec![ObjectId::new(1), ObjectId::new(2)]
        );
    }

    #[test]
    fn skipped_events_in_different_classes_do_not_initialize_recorders() {
        let _test = TEST_LOCK.lock().unwrap();
        configure(timeout_configuration());
        clear_buffers().unwrap();
        let before = try_activity().unwrap().statistics;
        std::thread::spawn(move || {
            let registered = RECORDERS.load(Ordering::Acquire);
            let constructed = Cell::new(0);
            let omitted = try_record(EventClass::General, || {
                constructed.set(constructed.get() + 1);
                None
            });
            let omitted_cache = try_record(EventClass::Cache, || {
                constructed.set(constructed.get() + 1);
                None
            });
            let after = try_activity().unwrap();
            assert_eq!(
                (
                    constructed.get(),
                    omitted,
                    omitted_cache,
                    LOCAL_RECORDER.with(|local| local.recorder.get().is_null()),
                    RECORDERS.load(Ordering::Acquire),
                    after.statistics,
                    after.class_events,
                    after.threads.len(),
                ),
                (2, None, None, true, registered, before, [0; 6], 0)
            );

            assert!(
                try_record(EventClass::General, || Some(Record::object(
                    EventKind::MutexAccess,
                    ObjectId::new(1)
                )))
                .is_some()
            );
            assert!(try_record(EventClass::Cache, || Some(Record::object(EventKind::CacheHit, ObjectId::new(2)))).is_some());
        })
        .join()
        .unwrap();
        let captured = snapshot(crate::snapshot::EventBufferDisposition::Release).unwrap();
        configure(Configuration::default());
        assert_eq!(
            captured.events.iter().map(|event| event.kind).collect::<Vec<_>>(),
            vec![EventKind::MutexAccess, EventKind::CacheHit]
        );
    }

    #[test]
    #[cfg_attr(coverage_nightly, coverage(off))] // The closures are deliberately asserted not to execute.
    fn disabled_recording_does_not_construct_events() {
        let _test = TEST_LOCK.lock().unwrap();
        let constructed = AtomicUsize::new(0);
        configure(Configuration::default());
        record(EventClass::ArcDereference, || {
            constructed.fetch_add(1, Ordering::Relaxed);
            Some(Record::object(EventKind::ArcDeref, ObjectId::new(42)))
        });
        GENERAL_POLICY.store(encode_policy(Policy::enabled()), Ordering::Release);
        ACTIVE_SESSION.store(0, Ordering::Release);
        assert!(generation().is_none());
        record(EventClass::General, || {
            constructed.fetch_add(1, Ordering::Relaxed);
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(42)))
        });
        configure(Configuration::default());
        assert_eq!(constructed.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn recording_switches_preserve_lazy_event_construction() {
        let _test = TEST_LOCK.lock().unwrap();
        configure(Configuration::default());
        clear_buffers().unwrap();
        let constructed = Cell::new(0);
        let event = || {
            constructed.set(constructed.get() + 1);
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(42)))
        };

        assert!(try_record(EventClass::General, event).is_none());
        configure(
            Configuration::new()
                .general_events(Policy::enabled())
                .event_capacity_per_thread(EventBufferCapacity::new(MIN_EVENT_CAPACITY_PER_THREAD)),
        );
        let session = generation().unwrap();
        assert_eq!(try_record(EventClass::General, event), Some(session));
        {
            let _suppression = SuppressionGuard::enter();
            assert!(try_record(EventClass::General, event).is_none());
        }
        assert_eq!(try_record(EventClass::General, event), Some(session));
        configure(Configuration::default());
        assert!(try_record(EventClass::General, event).is_none());

        let captured = snapshot(crate::snapshot::EventBufferDisposition::Release).unwrap();
        assert_eq!(constructed.get(), 2);
        assert_eq!(
            captured.events.iter().map(|event| event.kind).collect::<Vec<_>>(),
            [EventKind::MutexAccess, EventKind::MutexAccess]
        );
    }

    #[test]
    fn event_classes_are_enabled_independently_before_record_construction() {
        let _test = TEST_LOCK.lock().unwrap();
        let configuration = test_configuration();
        configure(configuration.arc_dereferences(Policy::enabled()));
        record(EventClass::General, || Some(Record::object(EventKind::ArcClone, ObjectId::new(42))));
        record(EventClass::ArcDereference, || {
            Some(Record::object(EventKind::ArcDeref, ObjectId::new(42)))
        });

        let captured = snapshot(crate::snapshot::EventBufferDisposition::Release).unwrap();

        assert_eq!(
            captured.events.iter().map(|event| event.kind).collect::<Vec<_>>(),
            vec![EventKind::ArcDeref]
        );
        configure(Configuration::default());
    }

    #[test]
    fn record_rejects_events_from_a_different_class() {
        let _test = TEST_LOCK.lock().unwrap();
        configure(
            Configuration::new()
                .general_events(Policy::enabled())
                .event_capacity_per_thread(EventBufferCapacity::new(MIN_EVENT_CAPACITY_PER_THREAD)),
        );
        record(EventClass::General, || {
            Some(Record::runtime(
                EventTimestamp::from_ticks(1),
                EventKind::TaskSpawned,
                runtime::RuntimeEvent::new(runtime::RuntimeId::from_raw(1).unwrap()).subject_id(1),
                EventBacktraceCapture::Never,
            ))
        });
        assert!(
            try_record(EventClass::General, || {
                Some(Record::runtime(
                    EventTimestamp::from_ticks(2),
                    EventKind::TaskSpawned,
                    runtime::RuntimeEvent::new(runtime::RuntimeId::from_raw(1).unwrap()).subject_id(2),
                    EventBacktraceCapture::Never,
                ))
            })
            .is_none()
        );

        assert!(snapshot(crate::snapshot::EventBufferDisposition::Release).is_none_or(|captured| captured.events.is_empty()));
        configure(Configuration::default());
    }

    #[test]
    fn recording_during_tls_teardown_ignores_destroyed_local_recorder() {
        let _test = TEST_LOCK.lock().unwrap();
        let configuration = test_configuration();
        configure(configuration.allocations(Policy::enabled()));
        drop(LateTelemetryUser);

        std::thread::spawn(|| {
            assert!(!is_suppressed());
            LATE_TELEMETRY_USER.with(|_| {});
            let _ = thread_id();
        })
        .join()
        .unwrap();

        configure(Configuration::default());
    }

    #[test]
    fn runtime_events_round_trip_through_snapshot_model() {
        let _test = TEST_LOCK.lock().unwrap();
        let configuration = test_configuration();
        configure(configuration.arc_dereferences(Policy::enabled().capture_backtraces(!cfg!(miri))));
        record(EventClass::ArcDereference, || {
            Some(Record::object(EventKind::ArcDeref, ObjectId::new(42)))
        });

        let snapshot = snapshot(crate::snapshot::EventBufferDisposition::Retain).unwrap();
        let event = snapshot
            .events
            .iter()
            .rev()
            .find(|event| event.object_id() == Some(ObjectId::new(42)) && event.kind == EventKind::ArcDeref)
            .unwrap();
        assert_eq!(event.payload, EventPayload::Object(ObjectId::new(42)));
        #[cfg(not(miri))]
        assert!(!event.call_stack.is_empty());

        configure(Configuration::default());
    }

    #[cfg_attr(
        miri,
        ignore = "native platform stack capture supplies the real frames; native and cargo careful retain this backtrace override check"
    )]
    #[test]
    fn runtime_events_can_override_global_backtrace_capture() {
        let _test = TEST_LOCK.lock().unwrap();
        let runtime_id = runtime::RuntimeId::from_raw(1).unwrap();
        configure(Configuration::new().runtime_tasks(Policy::enabled().capture_backtraces(true)));
        record(EventClass::RuntimeTask, || {
            Some(Record::runtime(
                event::EventTimestamp::now(),
                EventKind::TaskPollStarted,
                runtime::RuntimeEvent::new(runtime_id).subject_id(1),
                EventBacktraceCapture::Never,
            ))
        });
        record(EventClass::RuntimeTask, || {
            Some(Record::runtime(
                event::EventTimestamp::now(),
                EventKind::TaskSpawned,
                runtime::RuntimeEvent::new(runtime_id).subject_id(2),
                EventBacktraceCapture::Always,
            ))
        });

        let captured = snapshot(crate::snapshot::EventBufferDisposition::Release).unwrap();
        let poll = captured
            .events
            .iter()
            .find(|event| event.kind == EventKind::TaskPollStarted)
            .unwrap();
        let spawn = captured.events.iter().find(|event| event.kind == EventKind::TaskSpawned).unwrap();
        assert_eq!((poll.call_stack.is_empty(), spawn.call_stack.is_empty()), (true, false));
        configure(Configuration::default());
    }

    #[test]
    fn thread_id_is_stable() {
        let _test = TEST_LOCK.lock().unwrap();
        let current = thread_id();
        let other = std::thread::spawn(thread_id).join().unwrap();

        assert_eq!((thread_id(), current != other, current.get() != 0), (current, true, true));
    }

    #[test]
    fn identity_without_a_live_recorder_is_allocated_once_and_stays_unique() {
        let _test = TEST_LOCK.lock().unwrap();
        let (first, second) = std::thread::spawn(|| (cached_thread_id(), cached_thread_id())).join().unwrap();

        assert_eq!((first, first != thread_id(), first.get() != 0), (second, true, true));
    }

    #[test]
    fn uncached_identity_consumes_one_counter_value_and_cached_reads_consume_none() {
        let previous = RECORDER_THREAD_ID.replace(0);
        let counter = AtomicU64::new(37);
        let first = cached_thread_id_with(&counter);
        let repeated = cached_thread_id_with(&counter);
        let after_repeated = counter.load(Ordering::Relaxed);
        RECORDER_THREAD_ID.set(0);
        let second = cached_thread_id_with(&counter);
        let after_second = counter.load(Ordering::Relaxed);
        RECORDER_THREAD_ID.set(previous);

        assert_eq!((first.get(), repeated.get(), after_repeated), (37, 37, 38));
        assert_eq!((second.get(), after_second), (38, 39));
    }

    #[test]
    fn object_sampling_selects_approximately_one_in_x_objects() {
        let sampling = EventSampling::one_in(100).unwrap();
        let population = if cfg!(miri) { 4_096 } else { 65_536 };
        let selected = (0..population)
            .map(ObjectId::new)
            .filter(|object_id| sampling.includes(*object_id))
            .count();

        let expected_range = if cfg!(miri) { 30..=50 } else { 560..=750 };
        assert!(expected_range.contains(&selected), "selected {selected} objects from {population}");
    }

    #[test]
    fn object_sampling_accepts_bounded_arbitrary_denominators() {
        assert_eq!(
            (
                EventSampling::one_in(1),
                EventSampling::one_in(20),
                EventSampling::one_in(100),
                EventSampling::one_in(0),
                EventSampling::one_in(MAX_EVENT_SAMPLING_ONE_IN + 1),
            ),
            (
                Some(EventSampling(1)),
                Some(EventSampling(20)),
                Some(EventSampling(100)),
                None,
                None
            )
        );
    }

    #[test]
    fn object_sampling_hash_has_stable_decisions() {
        let decisions = [2, 3, 7, 16].map(|denominator| {
            let sampling = EventSampling::one_in(denominator).unwrap();
            (1..=32)
                .filter(|value| sampling.includes(ObjectId::new(*value)))
                .collect::<Vec<_>>()
        });

        assert_eq!(
            decisions,
            [
                vec![2, 4, 5, 6, 8, 9, 10, 14, 18, 19, 20, 22, 23, 24, 26, 27, 28, 29, 30, 31],
                vec![3, 10, 11, 18, 20, 21],
                vec![3, 10, 18, 21],
                vec![6, 29],
            ]
        );
    }

    #[test]
    fn configuration_changes_rotate_sessions_and_preserve_exact_policies() {
        let _test = TEST_LOCK.lock().unwrap();
        let base_policy = Policy::enabled().event_sampling(EventSampling::one_in(3).unwrap());
        let base = Configuration::new()
            .general_events(base_policy)
            .event_capacity_per_thread(EventBufferCapacity::new(64));
        configure(base);
        let unchanged_session = ACTIVE_SESSION.load(Ordering::Acquire);
        configure(base);
        assert_eq!(ACTIVE_SESSION.load(Ordering::Acquire), unchanged_session);
        configure(Configuration::default());
        configure(Configuration::default());
        assert_eq!(ACTIVE_SESSION.load(Ordering::Acquire), 0);

        let variants = [
            base.allocations(Policy::enabled()),
            base.general_events(base_policy.capture_backtraces(true)),
            base.arc_dereferences(Policy::enabled()),
            base.runtime_tasks(Policy::enabled()),
            base.io(Policy::enabled()),
            base.cache(Policy::enabled()),
            base.event_capacity_per_thread(EventBufferCapacity::new(128)),
        ];
        for variant in variants {
            configure(base);
            let before = ACTIVE_SESSION.load(Ordering::Acquire);
            configure(variant);
            assert_ne!(ACTIVE_SESSION.load(Ordering::Acquire), before);
            assert_eq!(configuration(), variant);
        }

        configure(Configuration::default());
        assert_eq!(ACTIVE_SESSION.load(Ordering::Acquire), 0);
    }

    #[test]
    fn every_recording_class_controls_class_enablement() {
        let _test = TEST_LOCK.lock().unwrap();
        let cases = [
            (EventClass::Allocation, Configuration::new().allocations(Policy::enabled())),
            (EventClass::General, Configuration::new().general_events(Policy::enabled())),
            (EventClass::ArcDereference, Configuration::new().arc_dereferences(Policy::enabled())),
            (EventClass::RuntimeTask, Configuration::new().runtime_tasks(Policy::enabled())),
            (EventClass::Io, Configuration::new().io(Policy::enabled())),
            (EventClass::Cache, Configuration::new().cache(Policy::enabled())),
        ];

        for (enabled_class, configuration) in cases {
            configure(configuration);
            for (class, _) in cases {
                assert_eq!(is_enabled(class), class == enabled_class);
            }
        }
        configure(Configuration::default());
    }

    #[test]
    fn object_sampling_keeps_or_drops_complete_object_histories() {
        let _test = TEST_LOCK.lock().unwrap();
        let sampling = EventSampling::one_in(20).unwrap();
        let sampled = (1..10_000)
            .map(ObjectId::new)
            .find(|object_id| sampling.includes(*object_id))
            .unwrap();
        let skipped = (1..10_000)
            .map(ObjectId::new)
            .find(|object_id| !sampling.includes(*object_id))
            .unwrap();
        configure(
            Configuration::new()
                .general_events(Policy::enabled().event_sampling(sampling))
                .event_capacity_per_thread(EventBufferCapacity::new(MIN_EVENT_CAPACITY_PER_THREAD)),
        );
        let thread_count = statistics().thread_count;
        std::thread::spawn(move || record(EventClass::General, || Some(Record::object(EventKind::ArcClone, skipped))))
            .join()
            .unwrap();
        assert_eq!(statistics().thread_count, thread_count);

        record(EventClass::General, || Some(Record::object(EventKind::ArcClone, sampled)));
        record(EventClass::General, || Some(Record::object(EventKind::ArcDrop, sampled)));
        record(EventClass::General, || Some(Record::object(EventKind::ArcClone, skipped)));
        record(EventClass::General, || Some(Record::object(EventKind::ArcDrop, skipped)));
        let captured = snapshot(crate::snapshot::EventBufferDisposition::Release).unwrap();

        assert_eq!(
            (
                captured.recording.general_events.event_sampling.get(),
                captured.events.iter().filter_map(Event::object_id).collect::<Vec<_>>(),
            ),
            (20, vec![sampled, sampled])
        );
        configure(Configuration::default());
    }

    #[test]
    fn runtime_sampling_uses_the_subject_identity() {
        let _test = TEST_LOCK.lock().unwrap();
        let sampling = EventSampling::one_in(20).unwrap();
        let sampled = (1..10_000)
            .find(|subject_id| sampling.includes(ObjectId::new(*subject_id)))
            .unwrap();
        let skipped = (1..10_000)
            .find(|subject_id| !sampling.includes(ObjectId::new(*subject_id)))
            .unwrap();
        configure(
            Configuration::new()
                .runtime_tasks(Policy::enabled().event_sampling(sampling))
                .event_capacity_per_thread(EventBufferCapacity::new(MIN_EVENT_CAPACITY_PER_THREAD)),
        );

        for subject_id in [sampled, skipped] {
            record(EventClass::RuntimeTask, || {
                Some(Record::runtime(
                    EventTimestamp::from_ticks(subject_id),
                    EventKind::TaskSpawned,
                    runtime::RuntimeEvent::new(runtime::RuntimeId::from_raw(1).unwrap()).subject_id(subject_id),
                    EventBacktraceCapture::Never,
                ))
            });
        }
        let captured = snapshot(crate::snapshot::EventBufferDisposition::Release).unwrap();

        assert_eq!(
            captured
                .events
                .iter()
                .filter_map(Event::runtime)
                .map(|event| event.subject_id)
                .collect::<Vec<_>>(),
            vec![sampled]
        );
        configure(Configuration::default());
    }

    #[test]
    fn destructive_snapshots_clear_or_release_buffers() {
        let _test = TEST_LOCK.lock().unwrap();
        let capacity = EventBufferCapacity::new(MIN_EVENT_CAPACITY_PER_THREAD);
        configure(
            Configuration::new()
                .arc_dereferences(Policy::enabled())
                .event_capacity_per_thread(capacity),
        );
        let _initial = snapshot(crate::snapshot::EventBufferDisposition::Release);

        record(EventClass::ArcDereference, || {
            Some(Record::object(EventKind::ArcDeref, ObjectId::new(1)))
        });
        let active_bytes = statistics().allocated_bytes;
        let cleared = snapshot(crate::snapshot::EventBufferDisposition::Clear).unwrap();
        let cleared_statistics = statistics();
        record(EventClass::ArcDereference, || {
            Some(Record::object(EventKind::ArcDeref, ObjectId::new(2)))
        });
        let released = snapshot(crate::snapshot::EventBufferDisposition::Release).unwrap();
        let released_statistics = statistics();

        assert_eq!(
            (
                cleared.events.len(),
                cleared_statistics.retained_events,
                cleared_statistics.allocated_bytes,
                released.events.len(),
                released_statistics.retained_events,
                released_statistics.allocated_bytes < active_bytes,
            ),
            (1, 0, active_bytes, 1, 0, true)
        );
        configure(Configuration::default());
    }

    #[test]
    fn stop_captures_events_disables_every_class_and_releases_every_ring() {
        let _test = TEST_LOCK.lock().unwrap();
        let expected = timeout_configuration();
        configure(expected);
        record(EventClass::General, || {
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
        });
        let captured = try_snapshot(crate::snapshot::EventBufferDisposition::Stop).unwrap().unwrap();
        let stopped = configuration();
        assert_eq!(captured.events.len(), 1);
        assert_eq!(
            [
                stopped.policies.allocations,
                stopped.policies.general_events,
                stopped.policies.arc_dereferences,
                stopped.policies.runtime_tasks,
                stopped.policies.io,
                stopped.policies.cache
            ],
            [Policy::default(); 6]
        );
        assert_eq!(ACTIVE_SESSION.load(Ordering::Acquire), 0);
        let mut pointer = RECORDERS.load(Ordering::Acquire);
        while !pointer.is_null() {
            // SAFETY: registered recorders live for the process lifetime.
            let recorder = unsafe { &*pointer };
            assert_eq!(recorder.ring_capacity.load(Ordering::Acquire), 0);
            pointer = recorder.next.load(Ordering::Acquire);
        }
        for class in [
            EventClass::Allocation,
            EventClass::General,
            EventClass::ArcDereference,
            EventClass::RuntimeTask,
            EventClass::Io,
            EventClass::Cache,
        ] {
            assert!(!is_enabled(class));
            assert!(try_record(class, || panic!("stopped classes must not construct events")).is_none());
        }
        configure(Configuration::default());
    }

    #[test]
    fn continue_preserves_buffers_and_policy_even_when_disabled() {
        let _test = TEST_LOCK.lock().unwrap();
        let enabled = timeout_configuration();
        configure(enabled);
        record(EventClass::General, || {
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
        });
        let before = statistics().allocated_bytes;
        assert_eq!(
            try_snapshot(crate::snapshot::EventBufferDisposition::Retain)
                .unwrap()
                .unwrap()
                .events
                .len(),
            1
        );
        assert_eq!((configuration(), statistics().allocated_bytes), (enabled, before));
        record(EventClass::General, || {
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(2)))
        });
        configure(Configuration::default());
        assert_eq!(
            try_snapshot(crate::snapshot::EventBufferDisposition::Retain)
                .unwrap()
                .unwrap()
                .events
                .len(),
            2
        );
        assert_eq!(configuration(), Configuration::default());
        clear_buffers().unwrap();
    }

    #[test]
    fn standalone_clear_reuses_rings_and_preserves_enabled_and_disabled_policies() {
        fn install_recorder() -> &'static ThreadRecorder {
            LOCAL_RECORDER.with(|local| {
                assert!(local.recorder.get().is_null());
                // Recorder headers outlive their threads and stay linked until process exit.
                let recorder: &'static ThreadRecorder = Box::leak(Box::new(ThreadRecorder::new()));
                // Acquire reads/retries retain visibility of the existing chain.
                // Release publishes this initialized header to acquiring traversals;
                // next can be relaxed while the header is still unpublished.
                RECORDERS
                    .try_update(Ordering::Release, Ordering::Acquire, |head| {
                        recorder.next.store(head, Ordering::Relaxed);
                        Some(ptr::from_ref(recorder).cast_mut())
                    })
                    .unwrap();
                local.recorder.set(ptr::from_ref(recorder));
                recorder
            })
        }

        let _test = TEST_LOCK.lock().unwrap();
        let enabled = timeout_configuration();
        let enabled = enabled
            .allocations(
                Policy::new()
                    .capture_backtraces(true)
                    .event_sampling(EventSampling::one_in(4).unwrap()),
            )
            .cache(
                Policy::enabled()
                    .capture_backtraces(true)
                    .event_sampling(EventSampling::one_in(8).unwrap()),
            );
        configure(enabled);
        let recorder = install_recorder();
        record(EventClass::General, || {
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
        });
        let retired = std::thread::spawn(|| {
            let recorder = install_recorder();
            record(EventClass::General, || {
                Some(Record::object(EventKind::MutexAccess, ObjectId::new(3)))
            });
            recorder
        })
        .join()
        .unwrap();
        assert!(retired.retired.load(Ordering::Acquire));
        let active_storage = || {
            let ring = recorder.ring().unwrap();
            (ring.slots.as_ptr(), ring.capacity())
        };
        let before = active_storage();
        clear_buffers().unwrap();
        assert_eq!(
            (configuration(), try_statistics().unwrap().retained_events, active_storage()),
            (enabled, 0, before)
        );
        {
            let _ring = retired.ring_lock();
            assert!(retired.ring().is_none());
            assert_eq!(retired.ring_capacity.load(Ordering::Acquire), 0);
        }
        record(EventClass::General, || {
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(2)))
        });
        assert_eq!(try_statistics().unwrap().retained_events, 1);
        configure(Configuration::default());
        clear_buffers().unwrap();
        assert_eq!(
            (configuration(), try_statistics().unwrap().retained_events, active_storage()),
            (Configuration::default(), 0, before)
        );
    }

    #[test]
    fn stop_and_clear_restore_policy_on_writer_timeout() {
        let _test = TEST_LOCK.lock().unwrap();
        let expected = timeout_configuration();
        configure(expected);
        // SAFETY: this thread owns the process-lifetime recorder.
        let recorder = unsafe { &*local_recorder() };
        for capture in [true, false] {
            recorder.writer_active.store(true, Ordering::SeqCst);
            let writer = WriterActiveGuard { recorder };
            let result = if capture {
                try_snapshot(crate::snapshot::EventBufferDisposition::Stop).map(|_| ())
            } else {
                clear_buffers()
            };
            drop(writer);
            assert!(result.unwrap_err().to_string().contains("timed out"));
            assert_eq!(configuration(), expected);
        }
        configure(Configuration::default());
    }

    #[test]
    fn stop_release_timeout_keeps_all_recording_disabled() {
        let _test = TEST_LOCK.lock().unwrap();
        configure(timeout_configuration());
        record(EventClass::General, || {
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
        });
        configure(Configuration::default());
        // Start a new session without touching this ring, so capture skips it and
        // only the release phase encounters its reader lock.
        configure(timeout_configuration());
        // SAFETY: this thread owns the process-lifetime recorder.
        let recorder = unsafe { &*local_recorder() };
        let ring = recorder.ring_lock();
        let error = try_snapshot(crate::snapshot::EventBufferDisposition::Stop).unwrap_err();
        drop(ring);
        assert!(error.to_string().contains("clearing an event recorder"));
        assert_eq!(configuration().policies.general_events, Policy::default());
        assert_ne!(recorder.ring_capacity.load(Ordering::Acquire), 0);
        try_snapshot(crate::snapshot::EventBufferDisposition::Stop).unwrap();
        assert_eq!(recorder.ring_capacity.load(Ordering::Acquire), 0);
        configure(Configuration::default());
    }

    #[test]
    fn lifecycle_operations_wait_for_inflight_writers() {
        let _test = TEST_LOCK.lock().unwrap();
        for stop in [false, true] {
            configure(timeout_configuration());
            record(EventClass::General, || {
                Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
            });
            assert_eq!(try_statistics().unwrap().retained_events, 1);
            // SAFETY: this thread owns the process-lifetime recorder.
            let recorder = unsafe { &*local_recorder() };
            recorder.writer_active.store(true, Ordering::SeqCst);
            let _writer = WriterActiveGuard { recorder };
            let disposition = if stop {
                crate::snapshot::EventBufferDisposition::Stop
            } else {
                crate::snapshot::EventBufferDisposition::Clear
            };
            let mut waits = 0;
            let captured = reset_event_buffers_with_writer_wait(disposition, stop, |_| {
                assert!(recorder.writer_active.load(Ordering::Acquire));
                waits += 1;
                if waits == 2 {
                    recorder.writer_active.store(false, Ordering::Release);
                }
                false
            })
            .unwrap();
            assert_eq!(waits, 2);
            assert_eq!(
                (
                    recorder.session.load(Ordering::Acquire),
                    recorder.write_index.load(Ordering::Acquire)
                ),
                (0, 0)
            );
            assert_eq!(captured.map(|events| events.events.len()), stop.then_some(1));
            assert_eq!(try_statistics().unwrap().retained_events, 0);
            assert_eq!(generation().is_some(), !stop);
        }
        configure(Configuration::default());
    }

    #[test]
    fn bounded_ring_wraparound_preserves_generation_and_thread_metadata() {
        let _test = TEST_LOCK.lock().unwrap();
        let capacity = EventBufferCapacity::new(MIN_EVENT_CAPACITY_PER_THREAD);
        configure(
            Configuration::new()
                .general_events(Policy::enabled())
                .event_capacity_per_thread(capacity),
        );
        let _initial = snapshot(crate::snapshot::EventBufferDisposition::Release);
        let baseline_allocated_bytes = statistics().allocated_bytes;

        let thread = std::thread::Builder::new()
            .name("seismograph-wraparound".into())
            .spawn(|| {
                for object_id in 1..=70 {
                    record(EventClass::General, || {
                        Some(Record::object(EventKind::MutexAccess, ObjectId::new(object_id)))
                    });
                }
            })
            .unwrap();
        thread.join().unwrap();

        let statistics = statistics();
        let captured = snapshot(crate::snapshot::EventBufferDisposition::Retain).unwrap();
        let retained = captured
            .events
            .iter()
            .map(|event| (event.sequence.get(), event.object_id().unwrap().get()))
            .collect::<Vec<_>>();
        assert_eq!(
            (
                statistics.thread_count,
                statistics.total_events,
                statistics.retained_events,
                statistics.lost_events,
                statistics.event_capacity_per_thread,
                statistics.allocated_bytes - baseline_allocated_bytes,
            ),
            (
                1,
                70,
                64,
                6,
                64,
                (std::mem::size_of::<ThreadRecorder>() + 64 * std::mem::size_of::<Slot>()) as u64,
            )
        );
        assert_eq!(
            statistics.recording,
            Policies {
                general_events: Policy::enabled(),
                ..Default::default()
            }
        );
        assert_eq!(
            (
                captured.clock,
                captured.total_events,
                captured.lost_events,
                captured.threads.len(),
                captured.threads[0].name.as_str(),
                captured.threads[0].thread_id,
                retained,
            ),
            (
                EventClock::CURRENT,
                70,
                6,
                1,
                "seismograph-wraparound",
                captured.events[0].thread_id,
                (7..=70).map(|value| (value, value)).collect(),
            )
        );
        configure(Configuration::default());
    }

    #[test]
    fn destructive_snapshot_restores_policies_and_starts_a_new_generation() {
        let _test = TEST_LOCK.lock().unwrap();
        let policy = |sampling, capture_backtraces| {
            Policy::enabled()
                .capture_backtraces(capture_backtraces)
                .event_sampling(EventSampling::one_in(sampling).unwrap())
        };
        let expected_configuration = Configuration::new()
            .allocations(policy(2, false))
            .general_events(policy(3, true))
            .arc_dereferences(policy(4, false))
            .runtime_tasks(policy(5, true))
            .io(policy(6, false))
            .cache(policy(7, true))
            .event_capacity_per_thread(EventBufferCapacity::new(128));
        configure(expected_configuration);
        let before = ACTIVE_SESSION.load(Ordering::Acquire);
        record(EventClass::General, || {
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(3)))
        });

        let captured = snapshot(crate::snapshot::EventBufferDisposition::Clear).unwrap();
        let after = ACTIVE_SESSION.load(Ordering::Acquire);

        assert_eq!(
            (
                captured.recording,
                captured.events.len(),
                configuration(),
                after != 0 && after != before,
                decode_policy(disabled_policy(encode_policy(expected_configuration.policies.general_events))),
            ),
            (
                Policies {
                    allocations: expected_configuration.policies.allocations,
                    general_events: expected_configuration.policies.general_events,
                    arc_dereferences: expected_configuration.policies.arc_dereferences,
                    runtime_tasks: expected_configuration.policies.runtime_tasks,
                    io: expected_configuration.policies.io,
                    cache: expected_configuration.policies.cache,
                },
                1,
                expected_configuration,
                true,
                Policy {
                    enabled: false,
                    ..expected_configuration.policies.general_events
                },
            )
        );
        configure(Configuration::default());
    }

    #[test]
    fn recorder_rejects_each_stale_state_dimension() {
        let _test = TEST_LOCK.lock().unwrap();
        let configuration = Configuration::new()
            .general_events(Policy::enabled().event_sampling(EventSampling::one_in(3).unwrap()))
            .event_capacity_per_thread(EventBufferCapacity::new(64));
        configure(configuration);
        let session = ACTIVE_SESSION.load(Ordering::Acquire);
        let policy = GENERAL_POLICY.load(Ordering::Acquire);
        let capacity = EVENT_CAPACITY.load(Ordering::Acquire);
        let recorder = local_recorder();
        let selected = (1..100)
            .map(ObjectId::new)
            .find(|object| configuration.policies.general_events.event_sampling.includes(*object))
            .unwrap();
        let record = || Record::object(EventKind::MutexAccess, selected);

        assert_eq!(
            (
                record_enabled_with_recorder(
                    Some(recorder),
                    session,
                    EventClass::General,
                    record(),
                    policy ^ u64::from(RECORDING_ENABLED),
                    capacity
                ),
                record_enabled_with_recorder(Some(recorder), session, EventClass::General, record(), policy, capacity + 1),
                record_enabled_with_recorder(Some(recorder), session + 1, EventClass::General, record(), policy, capacity),
                record_enabled_with_recorder(None, session, EventClass::General, record(), policy, capacity),
            ),
            (false, false, false, false)
        );
        // SAFETY: local_recorder returns this thread's process-lifetime recorder.
        assert!(!unsafe { &*recorder }.writer_active.load(Ordering::Acquire));
        configure(Configuration::default());
    }

    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    #[cfg_attr(
        miri,
        ignore = "native platform stack-capture APIs supply real frames; native and cargo careful retain the integration check"
    )]
    #[test]
    fn stack_capture_returns_real_frames_within_the_fixed_capacity() {
        let (frames, count) = capture_stack();
        let count = usize::from(count);

        assert!(count > 1);
        assert!(count <= MAX_STACK_FRAMES);
        assert!(frames[..count].iter().all(|frame| *frame != 0));
        assert!(frames[count..].iter().all(|frame| *frame == 0));
    }

    #[test]
    fn lock_guards_and_slots_publish_each_state_transition() {
        let _test = TEST_LOCK.lock().unwrap();
        let _ = local_recorder();
        let previous_general_policy = LAST_GENERAL_POLICY.swap(
            encode_policy(
                Policy::enabled()
                    .capture_backtraces(true)
                    .event_sampling(EventSampling::one_in(3).unwrap()),
            ),
            Ordering::AcqRel,
        );
        let statistics = statistics();
        let expected_recording = last_recording_policies();
        let mut registered = RECORDERS.load(Ordering::Acquire);
        while !registered.is_null() {
            // SAFETY: registered recorders are retained for process lifetime.
            let current = unsafe { &*registered };
            current.ring_locked.store(false, Ordering::Release);
            registered = current.next.load(Ordering::Acquire);
        }
        assert_eq!(
            (statistics.event_capacity_per_thread, statistics.recording),
            (
                u64::try_from(configuration().event_capacity_per_thread.get()).unwrap(),
                expected_recording
            )
        );

        let snapshot_recorder = ThreadRecorder::new();
        snapshot_recorder.session.store(1, Ordering::Release);
        let events = snapshot_from_recorders(1, ptr::from_ref(&snapshot_recorder).cast_mut()).unwrap();
        snapshot_recorder.ring_locked.store(false, Ordering::Release);
        assert_eq!((events.clock, events.recording), (EventClock::CURRENT, expected_recording));

        let recorder = ThreadRecorder::new();
        assert!(!recorder.ring_locked.load(Ordering::Acquire));
        {
            let _guard = recorder.ring_lock();
            assert!(recorder.ring_locked.load(Ordering::Acquire));
        }
        let ring_unlocked = !recorder.ring_locked.load(Ordering::Acquire);
        recorder.ring_locked.store(false, Ordering::Release);
        assert!(ring_unlocked);

        let slot = Slot::new();
        assert!(!slot.locked.load(Ordering::Acquire));
        {
            let _guard = slot.lock();
            assert!(slot.locked.load(Ordering::Acquire));
        }
        let slot_unlocked = !slot.locked.load(Ordering::Acquire);
        slot.locked.store(false, Ordering::Release);
        assert!(slot_unlocked);

        assert!(!CONFIGURATION_LOCKED.load(Ordering::Acquire));
        {
            let _guard = ConfigurationLock::acquire();
            assert!(CONFIGURATION_LOCKED.load(Ordering::Acquire));
        }
        let configuration_unlocked = !CONFIGURATION_LOCKED.load(Ordering::Acquire);
        CONFIGURATION_LOCKED.store(false, Ordering::Release);
        LAST_GENERAL_POLICY.store(previous_general_policy, Ordering::Release);
        assert!(configuration_unlocked);
    }

    #[test]
    fn destructive_snapshot_waits_until_an_active_writer_finishes() {
        let _test = TEST_LOCK.lock().unwrap();
        configure(
            Configuration::new()
                .general_events(Policy::enabled())
                .event_capacity_per_thread(EventBufferCapacity::new(MIN_EVENT_CAPACITY_PER_THREAD)),
        );
        record(EventClass::General, || {
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
        });
        let recorder = local_recorder();
        // SAFETY: local_recorder returns this thread's process-lifetime recorder.
        let recorder = unsafe { &*recorder };
        recorder.writer_active.store(true, Ordering::Release);
        let _writer = WriterActiveGuard { recorder };
        let mut waits = 0;
        let captured = reset_event_buffers_with_writer_wait(crate::snapshot::EventBufferDisposition::Clear, true, |_| {
            assert!(recorder.writer_active.load(Ordering::Acquire));
            waits += 1;
            if waits == 2 {
                recorder.writer_active.store(false, Ordering::Release);
            }
            false
        })
        .unwrap();
        assert_eq!(waits, 2);
        let captured = captured.unwrap();
        configure(Configuration::default());
        assert_eq!(
            captured.events.iter().map(|event| event.kind).collect::<Vec<_>>(),
            vec![EventKind::MutexAccess]
        );
    }

    #[test]
    fn writer_activity_is_cleared_during_panic_unwinding() {
        let recorder = ThreadRecorder::new();
        recorder.writer_active.store(true, Ordering::Release);

        let _panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _writer = WriterActiveGuard { recorder: &recorder };
            panic!("injected recording failure");
        }));

        assert!(!recorder.writer_active.load(Ordering::Acquire));
    }

    #[test]
    fn equal_capacity_reuses_the_existing_ring_between_sessions() {
        let recorder = ThreadRecorder::new();
        let capacity = EventBufferCapacity::new(64);
        recorder.begin_session(1, capacity);
        let first = recorder.ring().unwrap().slots.as_ptr();
        recorder.begin_session(2, capacity);
        let second = recorder.ring().unwrap().slots.as_ptr();

        assert_eq!((first, second, recorder.session.load(Ordering::Acquire)), (first, first, 2));
    }

    #[test]
    fn snapshot_releases_a_retired_thread_ring_after_capturing_it() {
        let _test = TEST_LOCK.lock().unwrap();
        let capacity = EventBufferCapacity::new(MIN_EVENT_CAPACITY_PER_THREAD);
        configure(
            Configuration::new()
                .arc_dereferences(Policy::enabled())
                .event_capacity_per_thread(capacity),
        );
        let _initial = snapshot(crate::snapshot::EventBufferDisposition::Release);
        let (active_sender, active_receiver) = std::sync::mpsc::channel();
        let (exit_sender, exit_receiver) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            record(EventClass::ArcDereference, || {
                Some(Record::object(EventKind::ArcDeref, ObjectId::new(3)))
            });
            active_sender.send(statistics().allocated_bytes).unwrap();
            exit_receiver.recv().unwrap();
        });
        let active_bytes = active_receiver.recv().unwrap();
        exit_sender.send(()).unwrap();
        thread.join().unwrap();
        let retained_bytes = statistics().allocated_bytes;
        let captured = snapshot(crate::snapshot::EventBufferDisposition::Clear).unwrap();
        let released_bytes = statistics().allocated_bytes;

        assert_eq!(retained_bytes, active_bytes);
        assert_eq!(captured.events.len(), 1);
        assert!(released_bytes < retained_bytes);
        configure(Configuration::default());
    }

    #[test]
    fn all_thread_events_preserves_retired_thread_events_across_inspections() {
        let _test = TEST_LOCK.lock().unwrap();
        let _restore = RecorderPolicyRestore::capture();
        configure(
            Configuration::new()
                .arc_dereferences(Policy::enabled())
                .event_capacity_per_thread(EventBufferCapacity::new(MIN_EVENT_CAPACITY_PER_THREAD)),
        );
        let _initial = snapshot(crate::snapshot::EventBufferDisposition::Release);
        std::thread::spawn(|| {
            record(EventClass::ArcDereference, || {
                Some(Record::object(EventKind::ArcDeref, ObjectId::new(3)))
            });
        })
        .join()
        .unwrap();

        let observed_ids = || {
            all_thread_events()
                .unwrap()
                .iter()
                .filter_map(Event::object_id)
                .map(ObjectId::get)
                .collect::<Vec<_>>()
        };
        let first = observed_ids();
        let second = observed_ids();

        assert_eq!(first, vec![3]);
        assert_eq!(second, first);
        configure(Configuration::default());
        let _cleanup = snapshot(crate::snapshot::EventBufferDisposition::Release);
    }

    #[test]
    fn retired_thread_rings_are_bounded_and_evict_the_oldest_history() {
        let _test = TEST_LOCK.lock().unwrap();
        configure(
            Configuration::new()
                .arc_dereferences(Policy::enabled())
                .event_capacity_per_thread(EventBufferCapacity::new(MIN_EVENT_CAPACITY_PER_THREAD)),
        );
        let _initial = snapshot(crate::snapshot::EventBufferDisposition::Release);
        let retired_table = std::sync::Arc::new(Mutex::new(RetiredRings::empty()));

        let recorders = [1, 2].map(|object_id| {
            std::thread::spawn({
                let retired_table = std::sync::Arc::clone(&retired_table);
                move || {
                    record(EventClass::ArcDereference, || {
                        Some(Record::object(EventKind::ArcDeref, ObjectId::new(object_id)))
                    });
                    let budget = MIN_EVENT_CAPACITY_PER_THREAD * std::mem::size_of::<Slot>();
                    LOCAL_RECORDER
                        .with(|local| local.retire_with_budget(&retired_table, budget))
                        .unwrap()
                }
            })
            .join()
            .unwrap()
        });

        assert_eq!(
            lock_retired_rings(&retired_table).allocated_bytes,
            MIN_EVENT_CAPACITY_PER_THREAD * std::mem::size_of::<Slot>()
        );
        let captured = snapshot(crate::snapshot::EventBufferDisposition::Retain).unwrap();
        assert_eq!(
            captured
                .events
                .iter()
                .filter_map(Event::object_id)
                .map(ObjectId::get)
                .collect::<Vec<_>>(),
            vec![2]
        );
        for recorder in recorders {
            assert!(recorder.ring().is_none());
        }
        configure(Configuration::default());
    }

    #[test]
    fn retired_budget_retains_two_rings_at_the_exact_limit() {
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                _ = snapshot(crate::snapshot::EventBufferDisposition::Release);
                configure(Configuration::default());
            }
        }
        let _test = TEST_LOCK.lock().unwrap();
        let _restore = Restore;
        configure(
            Configuration::new()
                .arc_dereferences(Policy::enabled())
                .event_capacity_per_thread(EventBufferCapacity::new(MIN_EVENT_CAPACITY_PER_THREAD)),
        );
        let _initial = snapshot(crate::snapshot::EventBufferDisposition::Release);
        let retired_table = std::sync::Arc::new(Mutex::new(RetiredRings::empty()));
        let budget = 2 * MIN_EVENT_CAPACITY_PER_THREAD * std::mem::size_of::<Slot>();

        for object_id in [1, 2] {
            std::thread::spawn({
                let retired_table = std::sync::Arc::clone(&retired_table);
                move || {
                    record(EventClass::ArcDereference, || {
                        Some(Record::object(EventKind::ArcDeref, ObjectId::new(object_id)))
                    });
                    LOCAL_RECORDER
                        .with(|local| local.retire_with_budget(&retired_table, budget))
                        .unwrap()
                }
            })
            .join()
            .unwrap();
        }

        let retired = lock_retired_rings(&retired_table);
        assert_eq!(retired.allocated_bytes, budget);
        assert_eq!(retired.rings.len(), 2);
        drop(retired);
        let captured = snapshot(crate::snapshot::EventBufferDisposition::Retain).unwrap();
        let mut captured_object_ids = captured
            .events
            .iter()
            .filter_map(Event::object_id)
            .map(ObjectId::get)
            .collect::<Vec<_>>();
        captured_object_ids.sort_unstable();
        assert_eq!(captured_object_ids, vec![1, 2]);
    }

    #[test]
    fn retired_budget_evicts_oldest_ring_when_one_byte_below_two_rings() {
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                _ = snapshot(crate::snapshot::EventBufferDisposition::Release);
                configure(Configuration::default());
            }
        }
        let _test = TEST_LOCK.lock().unwrap();
        let _restore = Restore;
        configure(
            Configuration::new()
                .arc_dereferences(Policy::enabled())
                .event_capacity_per_thread(EventBufferCapacity::new(MIN_EVENT_CAPACITY_PER_THREAD)),
        );
        let _initial = snapshot(crate::snapshot::EventBufferDisposition::Release);
        let retired_table = std::sync::Arc::new(Mutex::new(RetiredRings::empty()));
        let budget = 2 * MIN_EVENT_CAPACITY_PER_THREAD * std::mem::size_of::<Slot>() - 1;

        for object_id in [1, 2] {
            std::thread::spawn({
                let retired_table = std::sync::Arc::clone(&retired_table);
                move || {
                    record(EventClass::ArcDereference, || {
                        Some(Record::object(EventKind::ArcDeref, ObjectId::new(object_id)))
                    });
                    LOCAL_RECORDER
                        .with(|local| local.retire_with_budget(&retired_table, budget))
                        .unwrap()
                }
            })
            .join()
            .unwrap();
        }

        let retired = lock_retired_rings(&retired_table);
        assert_eq!(retired.allocated_bytes, MIN_EVENT_CAPACITY_PER_THREAD * std::mem::size_of::<Slot>());
        assert_eq!(retired.rings.len(), 1);
        drop(retired);

        let captured = snapshot(crate::snapshot::EventBufferDisposition::Retain).unwrap();
        assert_eq!(
            captured
                .events
                .iter()
                .filter_map(Event::object_id)
                .map(ObjectId::get)
                .collect::<Vec<_>>(),
            vec![2]
        );
    }

    #[test]
    fn evicted_retired_ring_is_released_after_an_existing_reader() {
        static RECORDER: std::sync::LazyLock<ThreadRecorder> = std::sync::LazyLock::new(ThreadRecorder::new);
        // Retirement shares the global ring budget even for an unlinked recorder.
        let _test = TEST_LOCK.lock().unwrap();
        let recorder = &*RECORDER;
        recorder.begin_session(1, EventBufferCapacity::new(MIN_EVENT_CAPACITY_PER_THREAD));
        let ring = recorder.ring_lock();

        std::thread::scope(|scope| {
            scope.spawn(|| {
                recorder.retire(&RETIRED_RINGS);
                recorder.release_retired_ring(&RETIRED_RINGS);
            });
            while !recorder.release_on_unlock.load(Ordering::Acquire) {
                std::hint::spin_loop();
            }
            assert!(recorder.ring().is_some());
            drop(ring);
        });

        assert!(recorder.ring().is_none());
    }

    #[test]
    fn release_snapshot_quiesces_concurrent_recording() {
        let _test = TEST_LOCK.lock().unwrap();
        let capacity = EventBufferCapacity::new(MIN_EVENT_CAPACITY_PER_THREAD);
        configure(
            Configuration::new()
                .arc_dereferences(Policy::enabled())
                .event_capacity_per_thread(capacity),
        );
        let running = std::sync::Arc::new(AtomicBool::new(true));
        let worker_running = std::sync::Arc::clone(&running);
        let event = Record::object(EventKind::ArcDeref, ObjectId::new(4));
        let session = ACTIVE_SESSION.load(Ordering::Acquire);
        let policy = ARC_DEREFERENCE_POLICY.load(Ordering::Acquire);
        let encoded_capacity = EVENT_CAPACITY.load(Ordering::Acquire);
        let (started_sender, started_receiver) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut started_sender = Some(started_sender);
            while worker_running.load(Ordering::Relaxed) {
                record_enabled(session, EventClass::ArcDereference, event.clone(), policy, encoded_capacity);
                if let Some(sender) = started_sender.take() {
                    sender.send(()).unwrap();
                }
            }
        });
        started_receiver.recv().unwrap();

        let snapshots = if cfg!(miri) { 4 } else { 32 };
        for _ in 0..snapshots {
            let _captured = snapshot(crate::snapshot::EventBufferDisposition::Release);
        }
        running.store(false, Ordering::Relaxed);
        worker.join().unwrap();

        assert_eq!(configuration().event_capacity_per_thread, capacity);
        configure(Configuration::default());
    }

    #[test]
    fn capacity_sampling_sessions_and_suppression_helpers_cover_boundaries() {
        let _test = TEST_LOCK.lock().unwrap();
        configure(test_configuration().general_events(Policy::enabled()));
        let constructed = Cell::new(0);
        let event = || {
            constructed.set(constructed.get() + 1);
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
        };
        assert!(try_record(EventClass::General, event).is_some());
        assert_eq!(constructed.get(), 1);
        {
            let _suppression = SuppressionGuard::enter();
            assert!(!is_enabled(EventClass::General));
            assert!(try_record(EventClass::General, event).is_none());
        }
        configure(Configuration::default());
        assert!(generation().is_none());
        assert!(try_record(EventClass::General, event).is_none());
        assert_eq!(constructed.get(), 1);
    }

    #[test]
    fn unsampled_events_and_stale_writes_are_rejected() {
        let _test = TEST_LOCK.lock().unwrap();
        let sampling = EventSampling::one_in(2).unwrap();
        let skipped = (1..100).map(ObjectId::new).find(|object| !sampling.includes(*object)).unwrap();
        configure(
            Configuration::new()
                .general_events(Policy::enabled().event_sampling(sampling))
                .event_capacity_per_thread(EventBufferCapacity::new(MIN_EVENT_CAPACITY_PER_THREAD)),
        );
        assert_eq!(
            try_record(EventClass::General, || Some(Record::object(EventKind::MutexAccess, skipped))),
            None
        );
        let selected = (1..100).map(ObjectId::new).find(|object| sampling.includes(*object)).unwrap();
        let session = try_record(EventClass::General, || Some(Record::object(EventKind::MutexAccess, selected))).unwrap();
        let skipped_event = Record::object(EventKind::MutexAccess, skipped);
        assert!(try_record(EventClass::General, || Some(skipped_event)).is_none());
        let local = local_recorder();
        let policy = GENERAL_POLICY.load(Ordering::Relaxed);
        let capacity = EVENT_CAPACITY.load(Ordering::Relaxed);
        assert!(!record_enabled(
            session.get() + 1,
            EventClass::General,
            Record::object(EventKind::MutexAccess, selected),
            policy,
            capacity,
        ));
        // SAFETY: local_recorder returns this thread's process-lifetime recorder.
        assert!(!unsafe { &*local }.writer_active.load(Ordering::Acquire));
        let constructed = Cell::new(0);
        let event = || {
            constructed.set(constructed.get() + 1);
            Some(Record::object(EventKind::MutexAccess, selected))
        };
        assert!(try_record(EventClass::General, event).is_some());
        assert_eq!(constructed.get(), 1);
        configure(
            Configuration::new()
                .general_events(Policy::enabled())
                .event_capacity_per_thread(EventBufferCapacity::new(128)),
        );
        assert!(try_record(EventClass::General, event).is_some());
        assert_eq!(constructed.get(), 2);
        configure(Configuration::default());
    }

    #[test]
    fn empty_recorder_paths_are_explicit() {
        let _test = TEST_LOCK.lock().unwrap();
        let recorder = ThreadRecorder::new();
        let snapshot = recorder.snapshot();
        assert_eq!((snapshot.log.total_events, snapshot.events.len()), (0, 0));
        assert_eq!(snapshot_from_recorders(1, ptr::null_mut()), None);
        assert_eq!(snapshot_session(0), None);
        assert!(!record_enabled_with_recorder(
            None,
            1,
            EventClass::General,
            Record::object(EventKind::MutexAccess, ObjectId::new(1)),
            0,
            0,
        ));

        let local = LocalRecorder::new();
        drop(local);
        configure(Configuration::default());
    }

    #[test]
    fn cache_policy_controls_class_enablement() {
        let _test = TEST_LOCK.lock().unwrap();
        configure(Configuration::default());
        configure(Configuration::new().cache(Policy::enabled()));

        assert!(is_enabled(EventClass::Cache));
        configure(Configuration::default());
    }

    #[test]
    fn lock_spin_paths_complete_after_contention() {
        let _test = TEST_LOCK.lock().unwrap();
        let slot = Slot::new();
        let released = AtomicBool::new(false);
        let released_ref = &released;
        std::thread::scope(|scope| {
            let slot_ref = &slot;
            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            scope.spawn(move || {
                let guard = slot_ref.lock();
                ready_tx.send(()).unwrap();
                let _ = release_rx.recv();
                drop(guard);
                released_ref.store(true, Ordering::Release);
            });
            ready_rx.recv().unwrap();

            let mut checks = 0;
            let mut saw_released = false;
            let guard = slot
                .lock_until_with(wait_deadline(), |_| {
                    checks += 1;
                    let _ = release_tx.send(());
                    // Allow one retry after observing release so an intact
                    // unlock succeeds while a deleted unlock still exits.
                    let already_released = saw_released;
                    saw_released = released.load(Ordering::Acquire);
                    already_released
                })
                .unwrap();
            assert!(checks >= 1);
            drop(guard);
        });

        let recorder = local_recorder();
        // SAFETY: local_recorder returns this thread's process-lifetime recorder.
        let recorder = unsafe { &*recorder };
        recorder.writer_active.store(true, Ordering::Release);
        let mut checks = 0;
        assert!(wait_for_writers_until(wait_deadline(), |_| {
            checks += 1;
            recorder.writer_active.store(false, Ordering::Release);
            false
        }));
        assert_eq!(checks, 1);
    }
}
