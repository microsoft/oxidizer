// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use seismograph::recorder::alloc::HeapKind;
use seismograph::recorder::event::{EventClass, EventClock, EventKind};
use seismograph::recorder::io::{IoOutcome, IoResourceKind};
use seismograph_runtime::WorkerRole;
use seismograph_runtime::snapshot::{RuntimeState, WorkerState};

use crate::Error;
use crate::runtime::TaskState;

/// Checked conversions and stable labels for shared model enums.
///
/// Codes are explicit stable values, never Rust discriminants.
/// Names are stable snake-case identifiers. Captions are display text.
/// Unknown codes, names, and future producer variants return errors.
pub trait EnumExt: Sized {
    /// Stable name of this enum's family.
    const FAMILY: &'static str;

    /// Reconstructs a value from a stored code.
    ///
    /// # Errors
    ///
    /// Returns an error for an unsupported code.
    fn from_code(code: u8) -> Result<Self, Error>;

    /// Reconstructs a value from its stable name.
    ///
    /// # Errors
    ///
    /// Returns an error for an unsupported name.
    fn from_name(name: &str) -> Result<Self, Error>;

    /// Returns the stable code.
    ///
    /// # Errors
    ///
    /// Returns an error for an unsupported producer variant.
    fn code(&self) -> Result<u8, Error>;

    /// Returns the stable snake-case name.
    ///
    /// # Errors
    ///
    /// Returns an error for an unsupported producer variant.
    fn name(&self) -> Result<&'static str, Error>;

    /// Returns the display caption.
    ///
    /// # Errors
    ///
    /// Returns an error for an unsupported producer variant.
    fn caption(&self) -> Result<&'static str, Error>;
}

macro_rules! enumeration {
    ($ty:ty, $family:literal, $( $variant:ident = $code:literal, $name:literal, $caption:literal; )+) => {
        impl EnumExt for $ty {
            const FAMILY: &'static str = $family;

            fn from_code(code: u8) -> Result<Self, Error> {
                match code {
                    $( $code => Ok(Self::$variant), )+
                    _ => Err(Error::message(format!("unsupported {} code {code}", Self::FAMILY))),
                }
            }

            fn from_name(name: &str) -> Result<Self, Error> {
                match name {
                    $( $name => Ok(Self::$variant), )+
                    _ => Err(Error::message(format!("unsupported {} name {name}", Self::FAMILY))),
                }
            }

            fn code(&self) -> Result<u8, Error> {
                match self {
                    $( Self::$variant => Ok($code), )+
                    _ => Err(Error::message(concat!("unsupported ", $family, " variant"))),
                }
            }

            fn name(&self) -> Result<&'static str, Error> {
                match self {
                    $( Self::$variant => Ok($name), )+
                    _ => Err(Error::message(concat!("unsupported ", $family, " variant"))),
                }
            }

            fn caption(&self) -> Result<&'static str, Error> {
                match self {
                    $( Self::$variant => Ok($caption), )+
                    _ => Err(Error::message(concat!("unsupported ", $family, " variant"))),
                }
            }
        }
    };
}

enumeration!(EventClock, "clock",
    Unspecified = 0, "unspecified", "Unspecified";
    ProcessMonotonic = 1, "process_monotonic", "Process monotonic";
);

enumeration!(EventClass, "class",
    Allocation = 0, "allocation", "Allocation";
    General = 1, "general", "General";
    ArcDereference = 2, "arc_dereference", "Arc dereference";
    RuntimeTask = 3, "runtime_task", "Runtime task";
    Io = 4, "io", "I/O";
    Cache = 5, "cache", "Cache";
);

enumeration!(HeapKind, "heap_kind",
    General = 1, "general", "General";
    Bump = 2, "bump", "Bump";
    Thread = 3, "thread", "Thread";
);

enumeration!(IoResourceKind, "io_resource_kind",
    File = 1, "file", "File";
    TcpStream = 2, "tcp_stream", "TCP stream";
    TcpListener = 3, "tcp_listener", "TCP listener";
    NamedPipe = 4, "named_pipe", "Named pipe";
    WinHttpRequest = 5, "win_http_request", "WinHTTP";
    Other = 6, "other", "Other";
);

enumeration!(IoOutcome, "io_outcome",
    Pending = 1, "pending", "pending";
    Success = 2, "success", "success";
    EndOfStream = 3, "end_of_stream", "end of stream";
    Canceled = 4, "canceled", "canceled";
    Error = 5, "error", "error";
);

enumeration!(EventKind, "kind",
    ArcDeref = 1, "arc_deref", "Arc deref";
    ArcClone = 2, "arc_clone", "Arc clone";
    MutexAccess = 3, "mutex_access", "Mutex acquisition";
    MutexContention = 4, "mutex_contention", "Mutex contention";
    RwLockReadAccess = 5, "rw_lock_read_access", "RwLock read acquisition";
    RwLockReadContention = 6, "rw_lock_read_contention", "RwLock read contention";
    RwLockWriteAccess = 7, "rw_lock_write_access", "RwLock write acquisition";
    RwLockWriteContention = 8, "rw_lock_write_contention", "RwLock write contention";
    ArcCreate = 9, "arc_create", "Arc create";
    MutexRelease = 10, "mutex_release", "Mutex release";
    RwLockReadRelease = 11, "rw_lock_read_release", "RwLock read release";
    RwLockWriteRelease = 12, "rw_lock_write_release", "RwLock write release";
    ArcDrop = 13, "arc_drop", "Arc final drop";
    Allocation = 14, "allocation", "Allocation";
    Deallocation = 15, "deallocation", "Deallocation";
    ArcRelocate = 16, "arc_relocate", "Arc relocation";
    BarrierAccess = 17, "barrier_access", "Barrier completed wait";
    BarrierContention = 18, "barrier_contention", "Barrier blocked wait";
    BarrierRelease = 19, "barrier_release", "Barrier generation release";
    CondvarAccess = 20, "condvar_access", "Condvar completed wait";
    CondvarContention = 21, "condvar_contention", "Condvar blocked wait";
    CondvarNotify = 22, "condvar_notify", "Condvar notification";
    OnceAccess = 23, "once_access", "Once value access";
    OnceContention = 24, "once_contention", "Once initialization contention";
    OnceInitialize = 25, "once_initialize", "Once initialization";
    ChannelSend = 26, "channel_send", "Channel send";
    ChannelSendContention = 27, "channel_send_contention", "Channel send contention";
    ChannelReceive = 28, "channel_receive", "Channel receive";
    ChannelReceiveContention = 29, "channel_receive_contention", "Channel receive wait (empty)";
    ChannelClose = 30, "channel_close", "Channel close";
    ChannelHighWatermark = 31, "channel_high_watermark", "Channel high watermark";
    RuntimeCreated = 32, "runtime_created", "runtime created";
    RuntimeStopping = 33, "runtime_stopping", "runtime stopping";
    RuntimeStopped = 34, "runtime_stopped", "runtime stopped";
    WorkerStarted = 35, "worker_started", "worker started";
    WorkerStopped = 36, "worker_stopped", "worker stopped";
    WorkerParked = 37, "worker_parked", "worker parked";
    WorkerUnparked = 38, "worker_unparked", "worker unparked";
    TaskSpawned = 39, "task_spawned", "task spawned";
    TaskEnqueued = 40, "task_enqueued", "task enqueued";
    TaskMaterialized = 41, "task_materialized", "task materialized";
    TaskPollStarted = 42, "task_poll_started", "task poll started";
    TaskPollFinished = 43, "task_poll_finished", "task poll finished";
    TaskCompleted = 44, "task_completed", "task completed";
    TaskCanceled = 45, "task_canceled", "task canceled";
    TaskPanicked = 46, "task_panicked", "task panicked";
    TransferStarted = 47, "transfer_started", "transfer started";
    InstanceRelocated = 48, "instance_relocated", "instance relocated";
    TransferFinished = 49, "transfer_finished", "transfer finished";
    LockPoisoned = 54, "lock_poisoned", "Lock poisoned";
    LockPoisonObserved = 55, "lock_poison_observed", "Lock poison observed";
    LockPoisonCleared = 56, "lock_poison_cleared", "Lock poison cleared";
    IoReadStarted = 57, "io_read_started", "io read started";
    IoReadFinished = 58, "io_read_finished", "io read finished";
    IoWriteStarted = 59, "io_write_started", "io write started";
    IoWriteFinished = 60, "io_write_finished", "io write finished";
    CacheHit = 61, "cache_hit", "Hit";
    CacheMiss = 62, "cache_miss", "Miss";
    CacheExpired = 63, "cache_expired", "Expired";
    CacheGetError = 64, "cache_get_error", "Get error";
    CacheInserted = 65, "cache_inserted", "Inserted";
    CacheInsertRejected = 66, "cache_insert_rejected", "Insert rejected";
    CacheInsertError = 67, "cache_insert_error", "Insert error";
    CacheInvalidated = 68, "cache_invalidated", "Invalidated";
    CacheInvalidateError = 69, "cache_invalidate_error", "Invalidate error";
    CacheCleared = 70, "cache_cleared", "Cleared";
    CacheClearError = 71, "cache_clear_error", "Clear error";
    CacheRefreshHit = 72, "cache_refresh_hit", "Refresh hit";
    CacheRefreshMiss = 73, "cache_refresh_miss", "Refresh miss";
    CacheRefreshError = 74, "cache_refresh_error", "Refresh error";
    CacheEvicted = 75, "cache_evicted", "Evicted";
    CacheComputeSucceeded = 76, "cache_compute_succeeded", "Compute succeeded";
    CacheComputeFailed = 77, "cache_compute_failed", "Compute failed";
    CacheComputeReturnedNone = 78, "cache_compute_returned_none", "Compute returned none";
    CachePromotionAccepted = 79, "cache_promotion_accepted", "Promotion accepted";
    CachePromotionRejected = 80, "cache_promotion_rejected", "Promotion rejected";
    CachePromotionFailed = 81, "cache_promotion_failed", "Promotion failed";
    CacheRefreshSuppressed = 82, "cache_refresh_suppressed", "Refresh suppressed";
    TaskReady = 83, "task_ready", "task ready";
    NotifyAccess = 84, "notify_access", "Notify completed wait";
    NotifyContention = 85, "notify_contention", "Notify no immediate permit";
    NotifySignal = 86, "notify_signal", "Notify notification";
    Reallocation = 87, "reallocation", "Allocation resize";
);

enumeration!(WorkerRole, "worker_role",
    Core = 1, "core", "Core";
    Blocking = 2, "blocking", "Blocking";
    Io = 3, "io", "Io";
);

enumeration!(WorkerState, "worker_state",
    Running = 1, "running", "Running";
    Parked = 2, "parked", "Parked";
    Stopped = 3, "stopped", "Stopped";
);

enumeration!(RuntimeState, "runtime_state",
    Running = 1, "running", "Running";
    Stopping = 2, "stopping", "Stopping";
    Stopped = 3, "stopped", "Stopped";
);

impl EnumExt for TaskState {
    const FAMILY: &'static str = "task_state";

    fn from_code(code: u8) -> Result<Self, Error> {
        match code {
            0 => Ok(Self::Unknown),
            1 => Ok(Self::Queued),
            2 => Ok(Self::Running),
            3 => Ok(Self::Waiting),
            4 => Ok(Self::Completed),
            5 => Ok(Self::Cancelled),
            6 => Ok(Self::Panicked),
            _ => Err(Error::message(format!("unsupported task_state code {code}"))),
        }
    }

    fn from_name(name: &str) -> Result<Self, Error> {
        match name {
            "unknown" => Ok(Self::Unknown),
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "waiting" => Ok(Self::Waiting),
            "completed" => Ok(Self::Completed),
            "cancelled" => Ok(Self::Cancelled),
            "panicked" => Ok(Self::Panicked),
            _ => Err(Error::message(format!("unsupported task_state name {name}"))),
        }
    }

    fn code(&self) -> Result<u8, Error> {
        Ok(match self {
            Self::Unknown => 0,
            Self::Queued => 1,
            Self::Running => 2,
            Self::Waiting => 3,
            Self::Completed => 4,
            Self::Cancelled => 5,
            Self::Panicked => 6,
        })
    }

    fn name(&self) -> Result<&'static str, Error> {
        Ok(match self {
            Self::Unknown => "unknown",
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Panicked => "panicked",
        })
    }

    fn caption(&self) -> Result<&'static str, Error> {
        Ok(match self {
            Self::Unknown => "Unknown",
            Self::Queued => "Ready",
            Self::Running => "Running",
            Self::Waiting => "Waiting",
            Self::Completed => "Completed",
            Self::Cancelled => "Canceled",
            Self::Panicked => "Panicked",
        })
    }
}
