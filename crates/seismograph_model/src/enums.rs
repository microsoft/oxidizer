// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use seismograph::recorder::alloc::HeapKind;
use seismograph::recorder::event::{EventClass, EventClock, EventKind};
use seismograph::recorder::io::{IoOutcome, IoResourceKind};
use seismograph_runtime::snapshot::RuntimeState;

use crate::runtime::TaskState;

/// Display text for values from a snapshot producer.
pub trait Label {
    /// Returns the label, or `None` for a producer variant the model does not recognize.
    fn label(&self) -> Option<&'static str>;
}

macro_rules! labels {
    ($ty:ty, $($variant:ident => $label:literal,)+) => {
        impl Label for $ty {
            fn label(&self) -> Option<&'static str> {
                [$( (Self::$variant, $label), )+]
                    .into_iter()
                    .find_map(|(value, label)| (self == &value).then_some(label))
            }
        }
    };
}

labels!(EventClock,
    Unspecified => "Unspecified",
    ProcessMonotonic => "Process monotonic",
);

labels!(EventClass,
    Allocation => "Allocation",
    General => "General",
    ArcDereference => "Arc dereference",
    RuntimeTask => "Runtime task",
    Io => "I/O",
    Cache => "Cache",
);

labels!(HeapKind,
    General => "General",
    Bump => "Bump",
    Thread => "Thread",
);

labels!(IoResourceKind,
    File => "File",
    TcpStream => "TCP stream",
    TcpListener => "TCP listener",
    NamedPipe => "Named pipe",
    WinHttpRequest => "WinHTTP",
    Other => "Other",
);

labels!(IoOutcome,
    Pending => "pending",
    Success => "success",
    EndOfStream => "end of stream",
    Canceled => "canceled",
    Error => "error",
);

labels!(EventKind,
    ArcDeref => "Arc deref",
    ArcClone => "Arc clone",
    MutexAccess => "Mutex acquisition",
    MutexContention => "Mutex contention",
    RwLockReadAccess => "RwLock read acquisition",
    RwLockReadContention => "RwLock read contention",
    RwLockWriteAccess => "RwLock write acquisition",
    RwLockWriteContention => "RwLock write contention",
    ArcCreate => "Arc create",
    MutexRelease => "Mutex release",
    RwLockReadRelease => "RwLock read release",
    RwLockWriteRelease => "RwLock write release",
    ArcDrop => "Arc final drop",
    Allocation => "Allocation",
    Deallocation => "Deallocation",
    ArcRelocate => "Arc relocation",
    BarrierAccess => "Barrier completed wait",
    BarrierContention => "Barrier blocked wait",
    BarrierRelease => "Barrier generation release",
    CondvarAccess => "Condvar completed wait",
    CondvarContention => "Condvar blocked wait",
    CondvarNotify => "Condvar notification",
    OnceAccess => "Once value access",
    OnceContention => "Once initialization contention",
    OnceInitialize => "Once initialization",
    ChannelSend => "Channel send",
    ChannelSendContention => "Channel send contention",
    ChannelReceive => "Channel receive",
    ChannelReceiveContention => "Channel receive wait (empty)",
    ChannelClose => "Channel close",
    ChannelHighWatermark => "Channel high watermark",
    RuntimeCreated => "runtime created",
    RuntimeStopping => "runtime stopping",
    RuntimeStopped => "runtime stopped",
    WorkerStarted => "worker started",
    WorkerStopped => "worker stopped",
    WorkerParked => "worker parked",
    WorkerUnparked => "worker unparked",
    WorkerCycleStarted => "worker cycle started",
    WorkerCycleFinished => "worker cycle finished",
    TaskSpawned => "task spawned",
    TaskPollStarted => "task poll started",
    TaskPollFinished => "task poll finished",
    TaskCompleted => "task completed",
    TaskCanceled => "task canceled",
    TaskPanicked => "task panicked",
    TransferStarted => "transfer started",
    InstanceRelocated => "instance relocated",
    TransferFinished => "transfer finished",
    LockPoisoned => "Lock poisoned",
    LockPoisonObserved => "Lock poison observed",
    LockPoisonCleared => "Lock poison cleared",
    IoReadStarted => "io read started",
    IoReadFinished => "io read finished",
    IoWriteStarted => "io write started",
    IoWriteFinished => "io write finished",
    CacheHit => "Hit",
    CacheMiss => "Miss",
    CacheExpired => "Expired",
    CacheGetError => "Get error",
    CacheInserted => "Inserted",
    CacheInsertRejected => "Insert rejected",
    CacheInsertError => "Insert error",
    CacheInvalidated => "Invalidated",
    CacheInvalidateError => "Invalidate error",
    CacheCleared => "Cleared",
    CacheClearError => "Clear error",
    CacheRefreshHit => "Refresh hit",
    CacheRefreshMiss => "Refresh miss",
    CacheRefreshError => "Refresh error",
    CacheEvicted => "Evicted",
    CacheComputeSucceeded => "Compute succeeded",
    CacheComputeFailed => "Compute failed",
    CacheComputeReturnedNone => "Compute returned none",
    CachePromotionAccepted => "Promotion accepted",
    CachePromotionRejected => "Promotion rejected",
    CachePromotionFailed => "Promotion failed",
    CacheRefreshSuppressed => "Refresh suppressed",
    TaskReady => "task ready",
    NotifyAccess => "Notify completed wait",
    NotifyContention => "Notify no immediate permit",
    NotifySignal => "Notify notification",
    Reallocation => "Allocation resize",
    BlockingTaskSpawned => "blocking task spawned",
    BlockingTaskStarted => "blocking task started",
    BlockingTaskCompleted => "blocking task completed",
    BlockingTaskCanceled => "blocking task canceled",
    BlockingTaskPanicked => "blocking task panicked",
    SemaphoreAccess => "Semaphore acquisition",
    SemaphoreContention => "Semaphore contention",
    SemaphoreRelease => "Semaphore release",
    WakerRegister => "AtomicWaker registration",
    WakerWake => "AtomicWaker wake",
    WakerTake => "AtomicWaker take",
);

labels!(RuntimeState,
    Running => "Running",
    Stopping => "Stopping",
    Stopped => "Stopped",
);

impl TaskState {
    /// Returns the predefined display label.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Unknown => "Unknown",
            Self::Queued => "Queued",
            Self::Running => "Running",
            Self::Waiting => "Waiting",
            Self::Completed => "Completed",
            Self::Cancelled => "Canceled",
            Self::Panicked => "Panicked",
        }
    }
}

impl crate::operations::Family {
    /// Returns the predefined display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Allocation => "Allocation",
            Self::Arc => "Arc",
            Self::Mutex => "Mutex",
            Self::RwLock => "RwLock",
            Self::Barrier => "Barrier",
            Self::Condvar => "Condvar",
            Self::Notify => "Notify",
            Self::Semaphore => "Semaphore",
            Self::AtomicWaker => "AtomicWaker",
            Self::Once => "OnceLock / LazyLock",
            Self::Channel => "Channel",
            Self::UnknownLock => "Mutex or RwLock",
        }
    }
}

impl crate::operations::Operation {
    /// Returns the predefined label within the operation's family.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Allocation => "Allocation",
            Self::Reallocation => "Allocation resize",
            Self::Deallocation => "Deallocation",
            Self::ArcCreate => "Create",
            Self::ArcClone => "Clone",
            Self::ArcDeref => "Deref",
            Self::ArcDrop => "Final drop",
            Self::ArcRelocate => "Relocate",
            Self::MutexAccess | Self::SemaphoreAccess => "Acquisition",
            Self::MutexContention | Self::SemaphoreContention | Self::OnceContention => "Contention",
            Self::MutexRelease | Self::SemaphoreRelease => "Release",
            Self::RwLockReadAccess => "Read acquisition",
            Self::RwLockReadContention => "Read contention",
            Self::RwLockReadRelease => "Read release",
            Self::RwLockWriteAccess => "Write acquisition",
            Self::RwLockWriteContention => "Write contention",
            Self::RwLockWriteRelease => "Write release",
            Self::BarrierAccess | Self::CondvarAccess | Self::NotifyAccess => "Completed wait",
            Self::BarrierContention | Self::CondvarContention => "Blocked wait",
            Self::BarrierRelease => "Generation release",
            Self::CondvarNotify | Self::NotifySignal => "Notification",
            Self::NotifyContention => "No immediate permit",
            Self::WakerRegister => "Registration",
            Self::WakerWake => "Wake",
            Self::WakerTake => "Take",
            Self::OnceAccess => "Access",
            Self::OnceInitialize => "Initialization",
            Self::ChannelSend => "Send",
            Self::ChannelSendContention => "Send contention",
            Self::ChannelReceive => "Receive",
            Self::ChannelReceiveContention => "Receive wait (empty)",
            Self::ChannelClose => "Close",
            Self::ChannelHighWatermark => "High watermark",
            Self::LockPoisoned => "Poisoned",
            Self::LockPoisonObserved => "Poison observed",
            Self::LockPoisonCleared => "Poison cleared",
        }
    }
}

impl crate::cache::TierRole {
    /// Returns the predefined display label.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Fallback => "fallback",
        }
    }
}

impl crate::cache::Outcome {
    /// Returns the predefined display label.
    ///
    /// # Panics
    ///
    /// Panics if the model has no label for a known cache event kind.
    #[must_use]
    pub fn label(&self) -> &'static str {
        self.event_kind()
            .label()
            .expect("every cache outcome has an event-kind catalog label")
    }
}

impl crate::io::OperationKind {
    /// Returns the predefined display label.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Read => "Read",
            Self::Write => "Write",
        }
    }
}

impl crate::runtime::WorkerKind {
    /// Returns the predefined display label.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Asynchronous => "Async",
            Self::Blocking => "Blocking",
            Self::Unknown => "Unknown",
        }
    }
}

impl crate::runtime::TaskKind {
    /// Returns the predefined display label.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Asynchronous => "Async",
            Self::Blocking => "Blocking",
            Self::Unknown => "Unknown",
        }
    }
}

impl crate::runtime::DiagnosticKind {
    /// Returns the predefined display label.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::MissingPollStart => "Missing poll start",
            Self::MissingPollFinish => "Missing poll finish",
            Self::NestedPoll => "Nested poll",
            Self::ConflictingPoll => "Conflicting poll",
            Self::DiscontinuousPoll => "Discontinuous poll",
            Self::ReversedPollTimestamp => "Reversed poll timestamp",
            Self::RuntimeEventsDisabled => "Runtime events disabled",
            Self::RuntimeEventsSampled => "Runtime events sampled",
            Self::ConcurrentPoll => "Concurrent poll",
            Self::MissingExecutionStart => "Missing execution start",
            Self::MissingExecutionFinish => "Missing execution finish",
            Self::ConflictingExecution => "Conflicting execution",
            Self::ExecutionEventsDisabled => "Execution events disabled",
            Self::ExecutionEventsSampled => "Execution events sampled",
            Self::DiscontinuousExecution => "Discontinuous execution",
            Self::ReversedExecutionTimestamp => "Reversed execution timestamp",
            Self::ExecutionDurationMismatch => "Execution duration mismatch",
        }
    }
}

impl crate::filter::RuntimeStackMode {
    /// Returns the predefined display label.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Event => "event stack",
            Self::Spawn => "spawn provenance",
        }
    }
}

impl crate::filter::Match {
    /// Returns the predefined display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Included => "Included",
            Self::Excluded => "Excluded",
            Self::Unknown => "Unknown",
        }
    }
}

impl crate::ObjectIdentity {
    /// Returns the predefined display label for the identity kind.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Allocation(_) => "Allocation",
            Self::Address(_) => "Address",
        }
    }
}

impl crate::hotspot::Severity {
    /// Returns the predefined display label.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Medium => "Medium",
            Self::High => "High",
        }
    }
}

impl crate::hotspot::Category {
    /// Returns the predefined display label.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Allocation => "Allocation",
            Self::Contention => "Contention",
            Self::AsyncRuntime => "Async runtime",
            Self::BlockingRuntime => "Blocking runtime",
            Self::Cache => "Cache",
            Self::Io => "I/O",
        }
    }
}

impl crate::hotspot::FindingKind {
    /// Returns the predefined display label.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Allocation => "Allocation",
            Self::Contention => "Contention",
            Self::SlowTaskPoll => "Frequent slow polls",
            Self::LongAsyncPoll => "Long async polls",
            Self::LongPollDelay => "Long poll delays",
            Self::BlockingQueue => "Blocking queue time",
            Self::CacheErrors => "Cache errors",
            Self::CacheMisses => "Cache misses",
            Self::IoFailures => "I/O failures",
        }
    }
}

impl crate::hotspot::FindingSource {
    /// Returns the predefined display label for the evidence kind.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Event(_) => "Event",
            Self::Stack(_) => "Stack",
        }
    }
}
