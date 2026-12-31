// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! General event types.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::alloc::{Allocation, AllocationId, Reallocation};
use super::io::IoEvent;
use super::runtime::RuntimeEvent;
use super::thread::{ThreadId, ThreadLog};
use crate::Location;

/// Independently configurable class of recorded event.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum EventClass {
    /// Allocation, resize, and deallocation lifecycle events.
    Allocation,
    /// Primitive events other than Arc dereferences.
    General,
    /// High-frequency Arc dereference events.
    ArcDereference,
    /// Runtime, worker, task, transfer, and I/O scheduling events.
    RuntimeTask,
    /// I/O primitive read and write operations.
    Io,
    /// Cache lookup, mutation, refresh, and eviction events.
    Cache,
}

impl EventPayload {
    pub(crate) fn is_valid_for(self, kind: EventKind) -> bool {
        if kind == EventKind::Reallocation {
            matches!(self, Self::Reallocation(_))
        } else if matches!(kind, EventKind::Allocation | EventKind::Deallocation) {
            matches!(self, Self::Allocation(_))
        } else if matches!(kind, EventKind::ChannelHighWatermark | EventKind::SemaphoreRelease) || kind.class() == EventClass::Cache {
            matches!(self, Self::Numeric(_))
        } else if kind.is_runtime() {
            matches!(self, Self::Runtime(_))
        } else if kind.is_io() {
            matches!(self, Self::Io(_))
        } else {
            matches!(self, Self::Object(_))
        }
    }
}

macro_rules! identifier {
    ($name:ident, $description:literal) => {
        #[doc = $description]
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        #[repr(transparent)]
        #[non_exhaustive]
        pub struct $name(u64);

        impl $name {
            /// Creates an identifier from its stable numeric representation.
            #[must_use]
            pub const fn new(value: u64) -> Self {
                Self(value)
            }

            /// Returns the stable numeric representation.
            #[must_use]
            pub const fn get(self) -> u64 {
                self.0
            }
        }
    };
}

identifier!(EventSequence, "Monotonic sequence number within one thread recorder.");
identifier!(ObjectId, "Identity assigned to an instrumented object.");
impl ObjectId {
    /// Uses a pointer's numeric address as an object identity.
    #[must_use]
    pub fn from_ptr<T>(address: *const T) -> Self {
        Self(address.addr() as u64)
    }
}

/// Historical process address retained for offline analysis.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(transparent)]
#[non_exhaustive]
pub struct Address(u64);

impl Address {
    /// Creates a historical address from its fixed-width representation.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Captures the numeric address represented by a pointer.
    #[must_use]
    pub fn from_ptr<T>(address: *const T) -> Self {
        Self(address.addr() as u64)
    }

    /// Returns the fixed-width address representation.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Timestamp from the process-wide seismograph monotonic clock.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(transparent)]
#[non_exhaustive]
pub struct EventTimestamp(u64);

impl EventTimestamp {
    /// Creates a timestamp with zero ticks.
    ///
    /// Use [`Self::now`] to read the current event clock.
    #[must_use]
    pub const fn new() -> Self {
        Self(0)
    }

    /// Reconstructs a timestamp from its fixed-width tick representation.
    #[must_use]
    pub const fn from_ticks(ticks: u64) -> Self {
        Self(ticks)
    }

    /// Reads the process-wide monotonic event clock.
    #[must_use]
    #[inline]
    pub fn now() -> Self {
        Self::from_elapsed(event_elapsed())
    }

    fn from_elapsed(elapsed: Duration) -> Self {
        Self(Self::saturated_timestamp_ticks(elapsed.as_nanos()))
    }

    fn saturated_timestamp_ticks(nanos: u128) -> u64 {
        u64::try_from(nanos).unwrap_or(u64::MAX)
    }

    /// Returns the timestamp's clock ticks.
    #[must_use]
    pub const fn ticks(self) -> u64 {
        self.0
    }

    /// Returns the duration elapsed since `earlier`.
    #[must_use]
    pub fn duration_since(self, earlier: Self) -> Duration {
        Duration::from_nanos(self.0.saturating_sub(earlier.0))
    }
}

fn event_elapsed() -> Duration {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    #[cfg(test)]
    if let Some(elapsed) = TEST_EVENT_ELAPSED.get() {
        return elapsed;
    }
    ORIGIN.get_or_init(Instant::now).elapsed()
}

#[cfg(test)]
thread_local! {
    static TEST_EVENT_ELAPSED: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
mod clock_tests {
    use super::{Duration, EventTimestamp, TEST_EVENT_ELAPSED};

    #[test]
    fn actual_event_clock_preserves_zero_exact_ticks_and_saturates_without_native_clock_observation() {
        struct Restore(Option<Duration>);
        impl Drop for Restore {
            fn drop(&mut self) {
                TEST_EVENT_ELAPSED.set(self.0);
            }
        }
        let _restore = Restore(TEST_EVENT_ELAPSED.get());
        for (elapsed, ticks) in [
            (Duration::ZERO, 0),
            (Duration::from_nanos(37), 37),
            (Duration::from_nanos(u64::MAX), u64::MAX),
            (Duration::from_nanos(u64::MAX) + Duration::from_nanos(1), u64::MAX),
        ] {
            TEST_EVENT_ELAPSED.set(Some(elapsed));
            assert_eq!(EventTimestamp::now().ticks(), ticks);
        }
    }
}

/// Clock used by timestamps in an [`Events`] collection.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum EventClock {
    /// Historical events did not carry timestamps.
    #[default]
    Unspecified,
    /// Nanoseconds elapsed from a process-local monotonic origin.
    ProcessMonotonic,
}

impl EventClock {
    /// Clock metadata emitted for newly recorded events.
    pub const CURRENT: Self = Self::ProcessMonotonic;

    /// Returns the number of clock ticks per second, when known.
    #[must_use]
    pub const fn ticks_per_second(self) -> Option<u64> {
        match self {
            Self::Unspecified => None,
            Self::ProcessMonotonic => Some(1_000_000_000),
        }
    }

    #[must_use]
    pub(crate) const fn wire_value(self) -> u16 {
        match self {
            Self::Unspecified => 0,
            Self::ProcessMonotonic => 1,
        }
    }

    #[must_use]
    pub(crate) const fn from_wire_value(value: u16) -> Option<Self> {
        match value {
            0 => Some(Self::Unspecified),
            1 => Some(Self::ProcessMonotonic),
            _ => None,
        }
    }
}

/// Backtrace behavior requested by an event producer.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum BacktraceCapture {
    /// Follows the process-wide recorder configuration.
    #[default]
    Configured,
    /// Omits a backtrace even when global capture is enabled.
    Never,
    /// Captures a backtrace even when global capture is disabled.
    Always,
}

/// Kind of operation represented by a runtime event.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[non_exhaustive]
pub enum EventKind {
    /// A shared-pointer allocation was created.
    ArcCreate,
    /// The final strong pointer released and destroyed its allocation.
    ArcDrop,
    /// A shared pointer was dereferenced.
    ArcDeref,
    /// A shared pointer was cloned.
    ArcClone,
    /// A thread-aware shared pointer was relocated.
    ArcRelocate,
    /// A mutex was acquired.
    MutexAccess,
    /// A mutex acquisition observed contention.
    MutexContention,
    /// A mutex guard released its lock.
    MutexRelease,
    /// A reader-writer lock was acquired for reading.
    RwLockReadAccess,
    /// A read acquisition observed contention.
    RwLockReadContention,
    /// A read guard released its lock.
    RwLockReadRelease,
    /// A reader-writer lock was acquired for writing.
    RwLockWriteAccess,
    /// A write acquisition observed contention.
    RwLockWriteContention,
    /// A write guard released its lock.
    RwLockWriteRelease,
    /// A barrier participant completed its wait.
    BarrierAccess,
    /// A barrier participant waited for the current generation.
    BarrierContention,
    /// The final participant released a barrier generation.
    BarrierRelease,
    /// A condition-variable waiter reacquired its mutex.
    CondvarAccess,
    /// A condition-variable waiter blocked for notification.
    CondvarContention,
    /// A condition variable emitted a notification.
    CondvarNotify,
    /// A one-time cell returned its initialized value.
    OnceAccess,
    /// A one-time cell waited for concurrent initialization.
    OnceContention,
    /// A one-time cell initialized its value.
    OnceInitialize,
    /// A channel successfully sent or published a value.
    ChannelSend,
    /// A channel send observed unavailable capacity.
    ChannelSendContention,
    /// A channel successfully received or observed a value.
    ChannelReceive,
    /// A channel receive observed no available value or version.
    ChannelReceiveContention,
    /// A channel endpoint closed a direction or completed its lifecycle.
    ChannelClose,
    /// A queue channel reached a new maximum number of buffered values.
    ChannelHighWatermark,
    /// A logical runtime was created.
    RuntimeCreated,
    /// A logical runtime began stopping.
    RuntimeStopping,
    /// A logical runtime stopped.
    RuntimeStopped,
    /// A runtime worker thread started.
    WorkerStarted,
    /// A runtime worker thread stopped.
    WorkerStopped,
    /// A runtime worker thread entered a parked state.
    WorkerParked,
    /// A parked runtime worker thread resumed.
    WorkerUnparked,
    /// An asynchronous task was assigned its process identity.
    ///
    /// Values:
    ///
    /// - `subject_id`: Task identity.
    /// - `related_id`: Parent task identity, or zero.
    /// - `value_0`: Inline body size in bytes. Zero means unknown or zero-byte.
    ///   The size covers the stored task value and excludes separate allocations.
    /// - `value_1`: Zero.
    TaskSpawned,
    /// A task poll began.
    ///
    /// Values:
    ///
    /// - `subject_id`: Task identity.
    /// - `related_id`: Zero.
    /// - `value_0`: Scheduler queue wait in nanoseconds. Zero means unavailable
    ///   or below the clock resolution.
    /// - `value_1`: Zero.
    TaskPollStarted,
    /// A task poll finished.
    ///
    /// Values:
    ///
    /// - `subject_id`: Task identity.
    /// - `related_id`: Zero.
    /// - `value_0`: Inline body size in bytes. Zero means unknown or zero-byte.
    /// - `value_1`: Zero.
    TaskPollFinished,
    /// An asynchronous task completed successfully.
    ///
    /// Values:
    ///
    /// - `subject_id`: Task identity.
    /// - `related_id`: Zero.
    /// - `value_0`: Zero.
    /// - `value_1`: Zero.
    TaskCompleted,
    /// An asynchronous task was canceled.
    ///
    /// Values:
    ///
    /// - `subject_id`: Task identity.
    /// - `related_id`: Zero.
    /// - `value_0`: Zero.
    /// - `value_1`: Zero.
    TaskCanceled,
    /// An asynchronous task panicked.
    ///
    /// Values:
    ///
    /// - `subject_id`: Task identity.
    /// - `related_id`: Zero.
    /// - `value_0`: Zero.
    /// - `value_1`: Zero.
    TaskPanicked,
    /// Reserved legacy instance-transfer event.
    TransferStarted,
    /// Reserved legacy instance-relocation event.
    InstanceRelocated,
    /// Reserved legacy instance-transfer completion event.
    TransferFinished,
    /// An exclusive lock guard poisoned its lock during panic unwinding.
    LockPoisoned,
    /// A successful lock acquisition observed that the lock was poisoned.
    LockPoisonObserved,
    /// A lock's poison state was explicitly cleared.
    LockPoisonCleared,
    /// An allocator created an allocation.
    Allocation,
    /// An allocator released an allocation.
    Deallocation,
    /// An allocator successfully resized an allocation, in place or by moving it.
    Reallocation,
    /// A logical I/O read operation began.
    IoReadStarted,
    /// A logical I/O read operation finished.
    IoReadFinished,
    /// A logical I/O write operation began.
    IoWriteStarted,
    /// A logical I/O write operation finished.
    IoWriteFinished,
    /// A cache lookup returned a valid entry.
    CacheHit,
    /// A cache lookup did not find an entry.
    CacheMiss,
    /// A cache lookup found an expired entry.
    CacheExpired,
    /// A cache lookup failed.
    CacheGetError,
    /// A cache tier accepted an entry.
    CacheInserted,
    /// A cache tier rejected an entry.
    CacheInsertRejected,
    /// A cache insertion failed.
    CacheInsertError,
    /// A cache entry was invalidated.
    CacheInvalidated,
    /// A cache invalidation failed.
    CacheInvalidateError,
    /// A cache tier was cleared.
    CacheCleared,
    /// Clearing a cache tier failed.
    CacheClearError,
    /// A background refresh found an entry.
    CacheRefreshHit,
    /// A background refresh did not find an entry.
    CacheRefreshMiss,
    /// A background refresh lookup failed.
    CacheRefreshError,
    /// A cache entry was evicted because of capacity pressure.
    CacheEvicted,
    /// A cache-aside computation produced a value.
    CacheComputeSucceeded,
    /// A cache-aside computation failed.
    CacheComputeFailed,
    /// An optional cache-aside computation produced no value.
    CacheComputeReturnedNone,
    /// A fallback entry was promoted into a higher-priority tier.
    CachePromotionAccepted,
    /// A higher-priority tier rejected a fallback promotion.
    CachePromotionRejected,
    /// A fallback promotion failed.
    CachePromotionFailed,
    /// A background refresh was already in progress.
    CacheRefreshSuppressed,
    /// First outstanding wake notification for a task. Later notifications merge until the next poll.
    ///
    /// Values:
    ///
    /// - `subject_id`: Task identity.
    /// - `related_id`: Zero.
    /// - `value_0`: Zero.
    /// - `value_1`: Zero.
    ///
    /// The timestamp is the wake time, including notifications during a poll.
    /// The producer writes this event immediately before the next poll. No
    /// stack is captured.
    TaskReady,
    /// A retained notification was consumed.
    NotifyAccess,
    /// A notification wait observed no immediately available permit.
    NotifyContention,
    /// A notification was delivered or coalesced into a stored permit.
    NotifySignal,
    /// A blocking task was assigned its process identity.
    ///
    /// Values:
    ///
    /// - `subject_id`: Task identity.
    /// - `related_id`: Parent task identity, or zero.
    /// - `value_0`: Inline body size in bytes. Zero means unknown or zero-byte.
    /// - `value_1`: Zero.
    BlockingTaskSpawned,
    /// A blocking task began execution.
    ///
    /// Values:
    ///
    /// - `subject_id`: Task identity.
    /// - `related_id`: Zero.
    /// - `value_0`: Zero. Consumers derive queue time from spawn and start
    ///   timestamps.
    /// - `value_1`: Inline body size in bytes. Zero means unknown or zero-byte.
    BlockingTaskStarted,
    /// A blocking task completed successfully.
    ///
    /// Values:
    ///
    /// - `subject_id`: Task identity.
    /// - `related_id`: Zero.
    /// - `value_0`: Execution duration in nanoseconds.
    /// - `value_1`: Zero.
    BlockingTaskCompleted,
    /// A blocking task was canceled.
    ///
    /// Values:
    ///
    /// - `subject_id`: Task identity.
    /// - `related_id`: Zero.
    /// - `value_0`: Execution duration in nanoseconds, or zero if execution did
    ///   not start.
    /// - `value_1`: Zero.
    BlockingTaskCanceled,
    /// A blocking task panicked.
    ///
    /// Values:
    ///
    /// - `subject_id`: Task identity.
    /// - `related_id`: Zero.
    /// - `value_0`: Execution duration in nanoseconds.
    /// - `value_1`: Zero.
    BlockingTaskPanicked,
    /// A semaphore acquisition took a permit.
    SemaphoreAccess,
    /// A semaphore acquisition found no free permit.
    SemaphoreContention,
    /// Permits went back to a semaphore.
    ///
    /// The numeric measurement is the number of permits that went back: one
    /// for a dropped permit, or the number of permits that a caller added.
    SemaphoreRelease,
    /// A single-waker slot stored a waker, which a later wake can use.
    WakerRegister,
    /// A single-waker slot woke its stored waker.
    WakerWake,
    /// A single-waker slot gave its stored waker to the caller without waking it.
    WakerTake,
    /// An asynchronous worker began one executor cycle.
    ///
    /// Values:
    ///
    /// - `subject_id`: Zero.
    /// - `related_id`: Zero.
    /// - `value_0`: Zero.
    /// - `value_1`: Zero.
    WorkerCycleStarted,
    /// An asynchronous worker finished one executor cycle.
    ///
    /// Values:
    ///
    /// - `subject_id`: Zero.
    /// - `related_id`: Zero.
    /// - `value_0`: Number of newly accepted tasks in the cycle.
    /// - `value_1`: Number of awakened tasks in the cycle.
    WorkerCycleFinished,
}

impl EventKind {
    #[must_use]
    pub(crate) const fn wire_value(self) -> u8 {
        match self {
            Self::ArcDeref => 1,
            Self::ArcClone => 2,
            Self::MutexAccess => 3,
            Self::MutexContention => 4,
            Self::RwLockReadAccess => 5,
            Self::RwLockReadContention => 6,
            Self::RwLockWriteAccess => 7,
            Self::RwLockWriteContention => 8,
            Self::ArcCreate => 9,
            Self::MutexRelease => 10,
            Self::RwLockReadRelease => 11,
            Self::RwLockWriteRelease => 12,
            Self::ArcDrop => 13,
            Self::Allocation => 14,
            Self::Deallocation => 15,
            Self::Reallocation => 87,
            Self::ArcRelocate => 16,
            Self::BarrierAccess => 17,
            Self::BarrierContention => 18,
            Self::BarrierRelease => 19,
            Self::CondvarAccess => 20,
            Self::CondvarContention => 21,
            Self::CondvarNotify => 22,
            Self::OnceAccess => 23,
            Self::OnceContention => 24,
            Self::OnceInitialize => 25,
            Self::ChannelSend => 26,
            Self::ChannelSendContention => 27,
            Self::ChannelReceive => 28,
            Self::ChannelReceiveContention => 29,
            Self::ChannelClose => 30,
            Self::ChannelHighWatermark => 31,
            Self::RuntimeCreated => 32,
            Self::RuntimeStopping => 33,
            Self::RuntimeStopped => 34,
            Self::WorkerStarted => 35,
            Self::WorkerStopped => 36,
            Self::WorkerParked => 37,
            Self::WorkerUnparked => 38,
            Self::TaskSpawned => 39,
            Self::TaskPollStarted => 42,
            Self::TaskPollFinished => 43,
            Self::TaskCompleted => 44,
            Self::TaskCanceled => 45,
            Self::TaskPanicked => 46,
            Self::TransferStarted => 47,
            Self::InstanceRelocated => 48,
            Self::TransferFinished => 49,
            Self::LockPoisoned => 54,
            Self::LockPoisonObserved => 55,
            Self::LockPoisonCleared => 56,
            Self::IoReadStarted => 57,
            Self::IoReadFinished => 58,
            Self::IoWriteStarted => 59,
            Self::IoWriteFinished => 60,
            Self::CacheHit => 61,
            Self::CacheMiss => 62,
            Self::CacheExpired => 63,
            Self::CacheGetError => 64,
            Self::CacheInserted => 65,
            Self::CacheInsertRejected => 66,
            Self::CacheInsertError => 67,
            Self::CacheInvalidated => 68,
            Self::CacheInvalidateError => 69,
            Self::CacheCleared => 70,
            Self::CacheClearError => 71,
            Self::CacheRefreshHit => 72,
            Self::CacheRefreshMiss => 73,
            Self::CacheRefreshError => 74,
            Self::CacheEvicted => 75,
            Self::CacheComputeSucceeded => 76,
            Self::CacheComputeFailed => 77,
            Self::CacheComputeReturnedNone => 78,
            Self::CachePromotionAccepted => 79,
            Self::CachePromotionRejected => 80,
            Self::CachePromotionFailed => 81,
            Self::CacheRefreshSuppressed => 82,
            Self::TaskReady => 83,
            Self::NotifyAccess => 84,
            Self::NotifyContention => 85,
            Self::NotifySignal => 86,
            Self::BlockingTaskSpawned => 88,
            Self::BlockingTaskStarted => 90,
            Self::BlockingTaskCompleted => 91,
            Self::BlockingTaskCanceled => 92,
            Self::BlockingTaskPanicked => 93,
            Self::SemaphoreAccess => 94,
            Self::SemaphoreContention => 95,
            Self::SemaphoreRelease => 96,
            Self::WakerRegister => 97,
            Self::WakerWake => 98,
            Self::WakerTake => 99,
            Self::WorkerCycleStarted => 100,
            Self::WorkerCycleFinished => 101,
        }
    }

    #[must_use]
    pub(crate) const fn from_wire_value(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::ArcDeref),
            2 => Some(Self::ArcClone),
            3 => Some(Self::MutexAccess),
            4 => Some(Self::MutexContention),
            5 => Some(Self::RwLockReadAccess),
            6 => Some(Self::RwLockReadContention),
            7 => Some(Self::RwLockWriteAccess),
            8 => Some(Self::RwLockWriteContention),
            9 => Some(Self::ArcCreate),
            10 => Some(Self::MutexRelease),
            11 => Some(Self::RwLockReadRelease),
            12 => Some(Self::RwLockWriteRelease),
            13 => Some(Self::ArcDrop),
            14 => Some(Self::Allocation),
            15 => Some(Self::Deallocation),
            16 => Some(Self::ArcRelocate),
            17 => Some(Self::BarrierAccess),
            18 => Some(Self::BarrierContention),
            19 => Some(Self::BarrierRelease),
            20 => Some(Self::CondvarAccess),
            21 => Some(Self::CondvarContention),
            22 => Some(Self::CondvarNotify),
            84 => Some(Self::NotifyAccess),
            85 => Some(Self::NotifyContention),
            86 => Some(Self::NotifySignal),
            23 => Some(Self::OnceAccess),
            24 => Some(Self::OnceContention),
            25 => Some(Self::OnceInitialize),
            26 => Some(Self::ChannelSend),
            27 => Some(Self::ChannelSendContention),
            28 => Some(Self::ChannelReceive),
            29 => Some(Self::ChannelReceiveContention),
            30 => Some(Self::ChannelClose),
            31 => Some(Self::ChannelHighWatermark),
            32 => Some(Self::RuntimeCreated),
            33 => Some(Self::RuntimeStopping),
            34 => Some(Self::RuntimeStopped),
            35 => Some(Self::WorkerStarted),
            36 => Some(Self::WorkerStopped),
            37 => Some(Self::WorkerParked),
            38 => Some(Self::WorkerUnparked),
            39 => Some(Self::TaskSpawned),
            42 => Some(Self::TaskPollStarted),
            43 => Some(Self::TaskPollFinished),
            44 => Some(Self::TaskCompleted),
            45 => Some(Self::TaskCanceled),
            46 => Some(Self::TaskPanicked),
            47 => Some(Self::TransferStarted),
            48 => Some(Self::InstanceRelocated),
            49 => Some(Self::TransferFinished),
            54 => Some(Self::LockPoisoned),
            55 => Some(Self::LockPoisonObserved),
            56 => Some(Self::LockPoisonCleared),
            57 => Some(Self::IoReadStarted),
            58 => Some(Self::IoReadFinished),
            59 => Some(Self::IoWriteStarted),
            60 => Some(Self::IoWriteFinished),
            61 => Some(Self::CacheHit),
            62 => Some(Self::CacheMiss),
            63 => Some(Self::CacheExpired),
            64 => Some(Self::CacheGetError),
            65 => Some(Self::CacheInserted),
            66 => Some(Self::CacheInsertRejected),
            67 => Some(Self::CacheInsertError),
            68 => Some(Self::CacheInvalidated),
            69 => Some(Self::CacheInvalidateError),
            70 => Some(Self::CacheCleared),
            71 => Some(Self::CacheClearError),
            72 => Some(Self::CacheRefreshHit),
            73 => Some(Self::CacheRefreshMiss),
            74 => Some(Self::CacheRefreshError),
            75 => Some(Self::CacheEvicted),
            76 => Some(Self::CacheComputeSucceeded),
            77 => Some(Self::CacheComputeFailed),
            78 => Some(Self::CacheComputeReturnedNone),
            79 => Some(Self::CachePromotionAccepted),
            80 => Some(Self::CachePromotionRejected),
            81 => Some(Self::CachePromotionFailed),
            82 => Some(Self::CacheRefreshSuppressed),
            83 => Some(Self::TaskReady),
            87 => Some(Self::Reallocation),
            88 => Some(Self::BlockingTaskSpawned),
            90 => Some(Self::BlockingTaskStarted),
            91 => Some(Self::BlockingTaskCompleted),
            92 => Some(Self::BlockingTaskCanceled),
            93 => Some(Self::BlockingTaskPanicked),
            94 => Some(Self::SemaphoreAccess),
            95 => Some(Self::SemaphoreContention),
            96 => Some(Self::SemaphoreRelease),
            97 => Some(Self::WakerRegister),
            98 => Some(Self::WakerWake),
            99 => Some(Self::WakerTake),
            100 => Some(Self::WorkerCycleStarted),
            101 => Some(Self::WorkerCycleFinished),
            _ => None,
        }
    }

    /// Returns whether this kind uses the fixed runtime context payload.
    #[must_use]
    pub const fn is_runtime(self) -> bool {
        matches!(
            self,
            Self::RuntimeCreated
                | Self::RuntimeStopping
                | Self::RuntimeStopped
                | Self::WorkerStarted
                | Self::WorkerStopped
                | Self::WorkerParked
                | Self::WorkerUnparked
                | Self::WorkerCycleStarted
                | Self::WorkerCycleFinished
                | Self::TaskSpawned
                | Self::TaskReady
                | Self::TaskPollStarted
                | Self::TaskPollFinished
                | Self::TaskCompleted
                | Self::TaskCanceled
                | Self::TaskPanicked
                | Self::BlockingTaskSpawned
                | Self::BlockingTaskStarted
                | Self::BlockingTaskCompleted
                | Self::BlockingTaskCanceled
                | Self::BlockingTaskPanicked
                | Self::TransferStarted
                | Self::InstanceRelocated
                | Self::TransferFinished
        )
    }

    /// Returns whether this kind uses the fixed I/O context payload.
    #[must_use]
    pub const fn is_io(self) -> bool {
        matches!(
            self,
            Self::IoReadStarted | Self::IoReadFinished | Self::IoWriteStarted | Self::IoWriteFinished
        )
    }
}

/// Numeric measurement associated with an instrumented object.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct NumericEvent {
    /// Identity of the measured object.
    pub object_id: ObjectId,
    /// Numeric value observed for the object.
    pub value: u64,
}

impl NumericEvent {
    /// Creates a zero-valued numeric measurement for an object.
    #[inline]
    #[must_use]
    pub const fn new(object_id: ObjectId) -> Self {
        Self { object_id, value: 0 }
    }

    /// Sets the numeric measurement value.
    #[inline]
    #[must_use]
    pub const fn value(mut self, value: u64) -> Self {
        self.value = value;
        self
    }
}

/// Fixed-shape payload carried by one event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum EventPayload {
    /// Identity of a general instrumented object.
    Object(ObjectId),
    /// Numeric measurement associated with an instrumented object.
    Numeric(NumericEvent),
    /// Allocator lifecycle fields.
    Allocation(Allocation),
    /// Old and new storage for one successful allocation resize.
    Reallocation(Reallocation),
    /// Runtime, worker, task, or transfer context.
    Runtime(RuntimeEvent),
    /// I/O resource, operation, and buffer context.
    Io(IoEvent),
}

impl From<ObjectId> for EventPayload {
    fn from(value: ObjectId) -> Self {
        Self::Object(value)
    }
}

impl From<NumericEvent> for EventPayload {
    fn from(value: NumericEvent) -> Self {
        Self::Numeric(value)
    }
}

impl From<Allocation> for EventPayload {
    fn from(value: Allocation) -> Self {
        Self::Allocation(value)
    }
}

impl From<Reallocation> for EventPayload {
    fn from(value: Reallocation) -> Self {
        Self::Reallocation(value)
    }
}

impl From<RuntimeEvent> for EventPayload {
    fn from(value: RuntimeEvent) -> Self {
        Self::Runtime(value)
    }
}

impl From<IoEvent> for EventPayload {
    fn from(value: IoEvent) -> Self {
        Self::Io(value)
    }
}

/// One retained runtime event.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Event {
    /// Identifier assigned to the thread-local event recorder.
    pub thread_id: ThreadId,
    /// Monotonic sequence number within that thread's event log.
    pub sequence: EventSequence,
    /// Process-monotonic timestamp captured when the event was recorded.
    pub timestamp: EventTimestamp,
    /// Operation that was observed.
    pub kind: EventKind,
    /// Fixed-shape data selected by the event kind.
    pub payload: EventPayload,
    /// Captured instruction-pointer frames, when requested.
    pub call_stack: Vec<Address>,
    /// Source location attached to the event, when provided by the producer.
    pub location: Option<Location>,
}

impl Event {
    /// Creates a retained event without captured stack frames or location.
    ///
    /// The caller must supply a payload that matches `kind`. Snapshot encoding
    /// rejects mismatched event kinds and payloads.
    #[must_use]
    pub fn new(thread_id: ThreadId, sequence: EventSequence, kind: EventKind, payload: impl Into<EventPayload>) -> Self {
        Self {
            thread_id,
            sequence,
            timestamp: EventTimestamp::new(),
            kind,
            payload: payload.into(),
            call_stack: Vec::new(),
            location: None,
        }
    }

    /// Sets the process-monotonic timestamp.
    #[must_use]
    pub fn timestamp(mut self, timestamp: EventTimestamp) -> Self {
        self.timestamp = timestamp;
        self
    }

    /// Sets captured instruction-pointer frames.
    #[must_use]
    pub fn call_stack(mut self, call_stack: Vec<Address>) -> Self {
        self.call_stack = call_stack;
        self
    }

    /// Sets the source location attached to the event.
    #[must_use]
    pub fn location(mut self, location: impl Into<Location>) -> Self {
        self.location = Some(location.into());
        self
    }

    /// Returns an object identity for object and numeric events.
    #[must_use]
    pub const fn object_id(&self) -> Option<ObjectId> {
        match self.payload {
            EventPayload::Object(object_id) => Some(object_id),
            EventPayload::Numeric(payload) => Some(payload.object_id),
            EventPayload::Allocation(allocation) => Some(ObjectId::new(allocation.allocation_id.get())),
            EventPayload::Reallocation(resize) => Some(ObjectId::new(resize.allocation_id.get())),
            EventPayload::Runtime(_) => None,
            EventPayload::Io(io) => Some(ObjectId::new(io.resource_id.get())),
        }
    }

    /// Returns a numeric measurement for numeric events.
    #[must_use]
    pub const fn measurement(&self) -> Option<u64> {
        match self.payload {
            EventPayload::Numeric(payload) => Some(payload.value),
            _ => None,
        }
    }

    /// Returns allocator fields for allocation and deallocation events.
    ///
    /// For resize events, use [`Self::reallocation`].
    #[must_use]
    pub const fn allocation(&self) -> Option<Allocation> {
        match self.payload {
            EventPayload::Allocation(allocation) => Some(allocation),
            _ => None,
        }
    }

    /// Returns old and new storage for a successful allocation resize.
    #[must_use]
    pub const fn reallocation(&self) -> Option<Reallocation> {
        match self.payload {
            EventPayload::Reallocation(resize) => Some(resize),
            _ => None,
        }
    }

    /// Returns runtime context for runtime events.
    #[must_use]
    pub const fn runtime(&self) -> Option<RuntimeEvent> {
        match self.payload {
            EventPayload::Runtime(runtime) => Some(runtime),
            _ => None,
        }
    }

    /// Returns I/O context for I/O events.
    #[must_use]
    pub const fn io(&self) -> Option<IoEvent> {
        match self.payload {
            EventPayload::Io(io) => Some(io),
            _ => None,
        }
    }
}

impl EventKind {
    /// Returns the independently configurable recording class for this event.
    #[must_use]
    pub const fn class(self) -> EventClass {
        match self {
            Self::Allocation | Self::Reallocation | Self::Deallocation => EventClass::Allocation,
            Self::ArcDeref => EventClass::ArcDereference,
            Self::RuntimeCreated
            | Self::RuntimeStopping
            | Self::RuntimeStopped
            | Self::WorkerStarted
            | Self::WorkerStopped
            | Self::WorkerParked
            | Self::WorkerUnparked
            | Self::WorkerCycleStarted
            | Self::WorkerCycleFinished
            | Self::TaskSpawned
            | Self::TaskReady
            | Self::TaskPollStarted
            | Self::TaskPollFinished
            | Self::TaskCompleted
            | Self::TaskCanceled
            | Self::TaskPanicked
            | Self::BlockingTaskSpawned
            | Self::BlockingTaskStarted
            | Self::BlockingTaskCompleted
            | Self::BlockingTaskCanceled
            | Self::BlockingTaskPanicked
            | Self::TransferStarted
            | Self::InstanceRelocated
            | Self::TransferFinished => EventClass::RuntimeTask,
            Self::IoReadStarted | Self::IoReadFinished | Self::IoWriteStarted | Self::IoWriteFinished => EventClass::Io,
            Self::CacheHit
            | Self::CacheMiss
            | Self::CacheExpired
            | Self::CacheGetError
            | Self::CacheInserted
            | Self::CacheInsertRejected
            | Self::CacheInsertError
            | Self::CacheInvalidated
            | Self::CacheInvalidateError
            | Self::CacheCleared
            | Self::CacheClearError
            | Self::CacheRefreshHit
            | Self::CacheRefreshMiss
            | Self::CacheRefreshError
            | Self::CacheEvicted
            | Self::CacheComputeSucceeded
            | Self::CacheComputeFailed
            | Self::CacheComputeReturnedNone
            | Self::CachePromotionAccepted
            | Self::CachePromotionRejected
            | Self::CachePromotionFailed
            | Self::CacheRefreshSuppressed => EventClass::Cache,
            _ => EventClass::General,
        }
    }
}

/// Retained runtime events from active and recently exited recording threads.
///
/// Exited-thread buffers are retained within a bounded process-wide memory
/// budget until a snapshot consumes them.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Events {
    /// Clock shared by all timestamps in this collection.
    pub clock: EventClock,
    /// Total events emitted across all thread logs.
    pub total_events: u64,
    /// Events overwritten across all thread logs.
    pub lost_events: u64,
    /// Per-class policies used while recording these events.
    pub recording: super::Policies,
    /// Per-thread bounded-log summaries.
    pub threads: Vec<ThreadLog>,
    /// Events retained at snapshot time.
    pub events: Vec<Event>,
}

impl Events {
    /// Creates an empty event collection with an unspecified clock.
    ///
    /// Set [`Self::clock`] to [`EventClock::CURRENT`] before snapshot encoding.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            clock: EventClock::Unspecified,
            total_events: 0,
            lost_events: 0,
            recording: super::Policies::new(),
            threads: Vec::new(),
            events: Vec::new(),
        }
    }

    /// Sets the clock shared by all timestamps in this collection.
    #[must_use]
    pub const fn clock(mut self, clock: EventClock) -> Self {
        self.clock = clock;
        self
    }

    /// Sets the total emitted event count across all thread logs.
    #[must_use]
    pub const fn total_events(mut self, total_events: u64) -> Self {
        self.total_events = total_events;
        self
    }

    /// Sets the lost event count across all thread logs.
    #[must_use]
    pub const fn lost_events(mut self, lost_events: u64) -> Self {
        self.lost_events = lost_events;
        self
    }

    /// Sets the per-class recording policies used for these events.
    #[must_use]
    pub const fn recording(mut self, recording: super::Policies) -> Self {
        self.recording = recording;
        self
    }

    /// Sets the per-thread bounded-log summaries.
    #[must_use]
    pub fn threads(mut self, threads: Vec<ThreadLog>) -> Self {
        self.threads = threads;
        self
    }

    /// Sets the retained events.
    #[must_use]
    pub fn events(mut self, events: Vec<Event>) -> Self {
        self.events = events;
        self
    }
}

impl Default for Events {
    fn default() -> Self {
        Self::new()
    }
}

/// Event data constructed only when runtime telemetry is enabled.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Record {
    pub(super) timestamp: EventTimestamp,
    pub(super) kind: EventKind,
    pub(super) payload: EventPayload,
    pub(super) backtrace: BacktraceCapture,
    pub(super) location: Option<Location>,
}

impl Record {
    /// Creates a general-purpose object event.
    #[inline]
    #[must_use]
    pub fn object(kind: EventKind, object_id: ObjectId) -> Self {
        Self {
            timestamp: EventTimestamp::now(),
            kind,
            payload: EventPayload::Object(object_id),
            backtrace: BacktraceCapture::Configured,
            location: None,
        }
    }

    /// Creates a general-purpose object event with a numeric measurement.
    #[inline]
    #[must_use]
    pub fn object_measurement(kind: EventKind, object_id: ObjectId, measurement: u64) -> Self {
        Self {
            timestamp: EventTimestamp::now(),
            kind,
            payload: EventPayload::Numeric(NumericEvent {
                object_id,
                value: measurement,
            }),
            backtrace: BacktraceCapture::Configured,
            location: None,
        }
    }

    /// Creates an allocation event.
    #[inline]
    #[must_use]
    pub fn allocation(allocation: Allocation) -> Self {
        Self::allocation_lifecycle(EventKind::Allocation, allocation)
    }

    /// Creates a deallocation event.
    #[inline]
    #[must_use]
    pub fn deallocation(allocation: Allocation) -> Self {
        Self::allocation_lifecycle(EventKind::Deallocation, allocation)
    }

    /// Creates a successful resize event before the old storage is retired.
    #[inline]
    #[must_use]
    pub fn reallocation(resize: Reallocation) -> Self {
        Self {
            timestamp: EventTimestamp::now(),
            kind: EventKind::Reallocation,
            payload: EventPayload::Reallocation(resize),
            backtrace: BacktraceCapture::Configured,
            location: None,
        }
    }

    /// Creates a runtime lifecycle or scheduling event.
    ///
    /// Use a runtime event `kind` and a timestamp from [`EventTimestamp`].
    /// `backtrace` controls stack capture when the recorder accepts this event.
    #[inline]
    #[must_use]
    pub const fn runtime(timestamp: EventTimestamp, kind: EventKind, runtime: RuntimeEvent, backtrace: BacktraceCapture) -> Self {
        Self {
            timestamp,
            kind,
            payload: EventPayload::Runtime(runtime),
            backtrace,
            location: None,
        }
    }

    /// Creates an I/O event.
    #[inline]
    #[must_use]
    pub fn io(kind: EventKind, io: IoEvent) -> Self {
        debug_assert!(kind.is_io());
        Self {
            timestamp: EventTimestamp::now(),
            kind,
            payload: EventPayload::Io(io),
            backtrace: BacktraceCapture::Configured,
            location: None,
        }
    }

    /// Attaches a source location to this event.
    #[inline]
    #[must_use]
    pub fn location(mut self, location: impl Into<Location>) -> Self {
        self.location = Some(location.into());
        self
    }

    fn allocation_lifecycle(kind: EventKind, allocation: Allocation) -> Self {
        Self {
            timestamp: EventTimestamp::now(),
            kind,
            payload: EventPayload::Allocation(allocation),
            backtrace: BacktraceCapture::Configured,
            location: None,
        }
    }

    pub(super) const fn class(&self) -> EventClass {
        self.kind.class()
    }

    pub(super) const fn sampling_object_id(&self) -> ObjectId {
        match self.payload {
            EventPayload::Object(object_id) => object_id,
            EventPayload::Numeric(payload) => payload.object_id,
            EventPayload::Allocation(allocation) => ObjectId::new(AllocationId::get(allocation.allocation_id)),
            EventPayload::Reallocation(resize) => ObjectId::new(resize.allocation_id.get()),
            EventPayload::Runtime(runtime) => ObjectId::new(runtime.subject_id),
            EventPayload::Io(io) => ObjectId::new(io.resource_id.get()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorder::alloc::{EventThreadId, HeapId, HeapKind};
    use crate::recorder::runtime::RuntimeId;

    #[test]
    fn timestamp_saturation_preserves_the_full_u64_boundary() {
        assert_eq!(EventTimestamp::saturated_timestamp_ticks(37), 37);
        assert_eq!(EventTimestamp::saturated_timestamp_ticks(u128::from(u64::MAX)), u64::MAX);
        assert_eq!(EventTimestamp::saturated_timestamp_ticks(u128::from(u64::MAX) + 1), u64::MAX);
    }

    #[test]
    fn event_timestamps_preserve_strict_elapsed_ordering() {
        // Distinct synthetic durations avoid the ties that consecutive native
        // clock reads may produce.
        assert!(EventTimestamp::from_elapsed(Duration::from_nanos(38)) > EventTimestamp::from_elapsed(Duration::from_nanos(37)));
    }
    fn allocation() -> Allocation {
        Allocation {
            allocation_id: AllocationId::new(11),
            event_thread_id: EventThreadId::new(12),
            heap_id: HeapId::new(13),
            heap_kind: HeapKind::General,
            freed_after_heap_release: false,
            address: Address::new(14),
            size: 15,
            alignment: 16,
        }
    }

    #[test]
    fn pointer_identities_preserve_numeric_addresses() {
        let value = 42_u64;
        let pointer = &raw const value;
        assert_eq!(ObjectId::from_ptr(pointer).get(), pointer.addr() as u64);
        assert_eq!(Address::from_ptr(pointer).get(), pointer.addr() as u64);
    }

    #[test]
    fn clocks_report_metadata_and_reject_unknown_values() {
        assert_eq!(
            (
                EventClock::Unspecified.ticks_per_second(),
                EventClock::Unspecified.wire_value(),
                EventClock::ProcessMonotonic.ticks_per_second(),
                EventClock::ProcessMonotonic.wire_value(),
                EventClock::from_wire_value(0),
                EventClock::from_wire_value(2),
                EventTimestamp::from_ticks(9).duration_since(EventTimestamp::from_ticks(4)),
            ),
            (
                None,
                0,
                Some(1_000_000_000),
                1,
                Some(EventClock::Unspecified),
                None,
                Duration::from_nanos(5),
            )
        );
    }

    #[test]
    fn representative_event_kinds_report_each_class() {
        assert_eq!(
            [
                EventKind::Allocation.class(),
                EventKind::ArcDeref.class(),
                EventKind::TaskSpawned.class(),
                EventKind::IoReadStarted.class(),
                EventKind::CacheExpired.class(),
                EventKind::MutexAccess.class(),
            ],
            [
                EventClass::Allocation,
                EventClass::ArcDereference,
                EventClass::RuntimeTask,
                EventClass::Io,
                EventClass::Cache,
                EventClass::General,
            ]
        );
    }

    #[test]
    fn every_event_kind_round_trips_its_stable_wire_value() {
        for value in (1..=39).chain(42..=49).chain(54..=88).chain(90..=101) {
            let kind = EventKind::from_wire_value(value).unwrap();
            assert_eq!(kind.wire_value(), value);
        }
        for value in [0, 40, 41, 50, 51, 52, 53, 89, 102] {
            assert_eq!(EventKind::from_wire_value(value), None);
        }
        for kind in [EventKind::WorkerCycleStarted, EventKind::WorkerCycleFinished] {
            assert!(kind.is_runtime());
            assert_eq!(kind.class(), EventClass::RuntimeTask);
        }
    }

    #[test]
    fn numeric_payloads_are_valid_only_for_measurement_kinds() {
        let numeric = EventPayload::Numeric(NumericEvent::new(ObjectId::new(1)).value(2));
        let object = EventPayload::Object(ObjectId::new(1));
        for kind in [EventKind::ChannelHighWatermark, EventKind::SemaphoreRelease, EventKind::CacheHit] {
            assert!(numeric.is_valid_for(kind), "{kind:?} carries a measurement");
            assert!(!object.is_valid_for(kind), "{kind:?} requires a measurement");
        }
        assert!(object.is_valid_for(EventKind::MutexAccess));
        assert!(!numeric.is_valid_for(EventKind::MutexAccess));
    }

    #[test]
    fn payload_accessors_distinguish_all_payload_shapes() {
        let allocation = allocation();
        let runtime = RuntimeEvent::new(RuntimeId::from_raw(1).unwrap())
            .subject_id(2)
            .related_id(3)
            .value_0(4)
            .value_1(5);
        let io = IoEvent {
            operation_id: super::super::io::IoOperationId::from_raw(1).unwrap(),
            resource_id: super::super::io::IoResourceId::from_raw(2).unwrap(),
            buffer_id: Some(super::super::io::BufferId::from_raw(3).unwrap()),
            requested_bytes: 4,
            completed_bytes: 5,
            buffer_len: 6,
            buffer_span_count: 7,
            resource_kind: super::super::io::IoResourceKind::File,
            outcome: super::super::io::IoOutcome::Success,
        };
        let events = [
            Event::new(ThreadId::new(1), EventSequence::new(1), EventKind::MutexAccess, ObjectId::new(7))
                .timestamp(EventTimestamp::from_ticks(1)),
            Event::new(
                ThreadId::new(1),
                EventSequence::new(2),
                EventKind::ChannelHighWatermark,
                NumericEvent::new(ObjectId::new(8)).value(9),
            )
            .timestamp(EventTimestamp::from_ticks(2)),
            Event::new(ThreadId::new(1), EventSequence::new(3), EventKind::Allocation, allocation).timestamp(EventTimestamp::from_ticks(3)),
            Event::new(ThreadId::new(1), EventSequence::new(4), EventKind::RuntimeCreated, runtime)
                .timestamp(EventTimestamp::from_ticks(4)),
            Event::new(ThreadId::new(1), EventSequence::new(5), EventKind::IoReadFinished, io).timestamp(EventTimestamp::from_ticks(5)),
        ];

        assert_eq!(
            events
                .iter()
                .map(|event| {
                    (
                        event.object_id(),
                        event.measurement(),
                        event.allocation(),
                        event.runtime(),
                        event.io(),
                    )
                })
                .collect::<Vec<_>>(),
            vec![
                (Some(ObjectId::new(7)), None, None, None, None),
                (Some(ObjectId::new(8)), Some(9), None, None, None),
                (Some(ObjectId::new(11)), None, Some(allocation), None, None),
                (None, None, None, Some(runtime), None),
                (Some(ObjectId::new(2)), None, None, None, Some(io)),
            ]
        );
    }

    #[test]
    fn record_constructors_select_payload_and_sampling_identity() {
        let allocation = allocation();
        let object = Record::object_measurement(EventKind::ChannelHighWatermark, ObjectId::new(1), 2);
        let allocated = Record::allocation(allocation);
        let deallocated = Record::deallocation(allocation);
        let runtime = Record::runtime(
            EventTimestamp::from_ticks(3),
            EventKind::RuntimeCreated,
            RuntimeEvent::new(RuntimeId::from_raw(1).unwrap()).subject_id(7),
            BacktraceCapture::Never,
        );
        let io = Record::io(
            EventKind::IoReadFinished,
            IoEvent {
                operation_id: super::super::io::IoOperationId::from_raw(1).unwrap(),
                resource_id: super::super::io::IoResourceId::from_raw(2).unwrap(),
                buffer_id: Some(super::super::io::BufferId::from_raw(3).unwrap()),
                requested_bytes: 4,
                completed_bytes: 5,
                buffer_len: 6,
                buffer_span_count: 7,
                resource_kind: super::super::io::IoResourceKind::File,
                outcome: super::super::io::IoOutcome::Success,
            },
        );
        assert_eq!(
            (
                object.sampling_object_id(),
                allocated.kind,
                allocated.sampling_object_id(),
                deallocated.kind,
                deallocated.sampling_object_id(),
                runtime.sampling_object_id(),
                io.class(),
                io.sampling_object_id(),
            ),
            (
                ObjectId::new(1),
                EventKind::Allocation,
                ObjectId::new(11),
                EventKind::Deallocation,
                ObjectId::new(11),
                ObjectId::new(7),
                EventClass::Io,
                ObjectId::new(2),
            )
        );
    }
}
