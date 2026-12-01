// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Allocation and primitive operations, object families, and related-event rules.
//!
//! [`Operation::ALL`] defines the stable analysis order, not numeric storage codes.
//! [`Family::PRIMITIVES`] selects primitive families in their analysis order.
//! Poison events have no known lock family. A family match alone does not prove
//! that two events describe the same object or lifetime.

use std::sync::LazyLock;

use seismograph::recorder::event::EventKind;

use crate::{EnumExt, Error};

/// An object family used to keep unrelated address histories separate.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Family {
    /// Allocation lifetimes, including resizes.
    Allocation,
    /// Reference-counted objects.
    Arc,
    /// Mutual-exclusion locks.
    Mutex,
    /// Reader-writer locks.
    RwLock,
    /// Barriers.
    Barrier,
    /// Condition variables.
    Condvar,
    /// Permit notifications.
    Notify,
    /// Once-initialized values.
    Once,
    /// Channels.
    Channel,
    /// Poison observations that do not identify a lock family.
    UnknownLock,
}

impl Family {
    /// Primitive families in stable analysis order.
    pub const PRIMITIVES: [Self; 8] = [
        Self::Arc,
        Self::Mutex,
        Self::RwLock,
        Self::Barrier,
        Self::Condvar,
        Self::Notify,
        Self::Once,
        Self::Channel,
    ];

    /// Returns the family caption.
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
            Self::Once => "OnceLock / LazyLock",
            Self::Channel => "Channel",
            Self::UnknownLock => "Mutex or RwLock",
        }
    }

    /// Returns operations in family order, including possible poison observations.
    ///
    /// Poison belongs to a concrete lock family only when another selected
    /// operation establishes the same object in that family.
    #[must_use]
    pub const fn operations(self) -> &'static [Operation] {
        use Operation as O;
        match self {
            Self::Allocation => &[O::Allocation, O::Reallocation, O::Deallocation],
            Self::Arc => &[O::ArcCreate, O::ArcClone, O::ArcDeref, O::ArcDrop, O::ArcRelocate],
            Self::Mutex => &[
                O::MutexAccess,
                O::MutexContention,
                O::MutexRelease,
                O::LockPoisoned,
                O::LockPoisonObserved,
                O::LockPoisonCleared,
            ],
            Self::RwLock => &[
                O::RwLockReadAccess,
                O::RwLockReadContention,
                O::RwLockReadRelease,
                O::RwLockWriteAccess,
                O::RwLockWriteContention,
                O::RwLockWriteRelease,
                O::LockPoisoned,
                O::LockPoisonObserved,
                O::LockPoisonCleared,
            ],
            Self::Barrier => &[O::BarrierAccess, O::BarrierContention, O::BarrierRelease],
            Self::Condvar => &[O::CondvarAccess, O::CondvarContention, O::CondvarNotify],
            Self::Notify => &[O::NotifyAccess, O::NotifyContention, O::NotifySignal],
            Self::Once => &[O::OnceAccess, O::OnceContention, O::OnceInitialize],
            Self::Channel => &[
                O::ChannelSend,
                O::ChannelSendContention,
                O::ChannelReceive,
                O::ChannelReceiveContention,
                O::ChannelClose,
                O::ChannelHighWatermark,
            ],
            Self::UnknownLock => &[O::LockPoisoned, O::LockPoisonObserved, O::LockPoisonCleared],
        }
    }

    /// Tests whether a non-poison event establishes this family.
    #[must_use]
    pub fn identifies(self, kind: EventKind) -> bool {
        Operation::from_event_kind(kind).is_some_and(|operation| !operation.is_lock_poison() && operation.family() == self)
    }

    /// Returns the limits of this family's recorded object identities.
    #[must_use]
    pub const fn identity_note(self) -> &'static str {
        match self {
            Self::Allocation => {
                "Retained allocation lifetimes include resizes. Gaps can hide endpoints. The freeing actor is not the allocation owner."
            }
            Self::Arc => "Arc address observations split at retained create/drop boundaries; missing lifetimes may hide address reuse",
            Self::UnknownLock => "Lock address observations; lock family and object lifetime are not recorded",
            _ => "Same-family address observations, not a guaranteed single object lifetime; address reuse may be present",
        }
    }
}

/// A supported allocation or primitive operation.
///
/// Construction from producer kinds or stored codes rejects other event kinds.
/// Ordering follows [`Self::ALL`], independently of producer numeric codes.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Operation {
    /// Allocation.
    Allocation,
    /// Allocation resize.
    Reallocation,
    /// Deallocation.
    Deallocation,
    /// Arc create.
    ArcCreate,
    /// Arc clone.
    ArcClone,
    /// Arc dereference.
    ArcDeref,
    /// Arc final drop.
    ArcDrop,
    /// Arc relocation.
    ArcRelocate,
    /// Mutex acquisition.
    MutexAccess,
    /// Mutex contention.
    MutexContention,
    /// Mutex release.
    MutexRelease,
    /// `RwLock` read acquisition.
    RwLockReadAccess,
    /// `RwLock` read contention.
    RwLockReadContention,
    /// `RwLock` read release.
    RwLockReadRelease,
    /// `RwLock` write acquisition.
    RwLockWriteAccess,
    /// `RwLock` write contention.
    RwLockWriteContention,
    /// `RwLock` write release.
    RwLockWriteRelease,
    /// Barrier completed wait.
    BarrierAccess,
    /// Barrier blocked wait.
    BarrierContention,
    /// Barrier generation release.
    BarrierRelease,
    /// Condvar completed wait.
    CondvarAccess,
    /// Condvar blocked wait.
    CondvarContention,
    /// Condvar notification.
    CondvarNotify,
    /// Notify completed wait.
    NotifyAccess,
    /// Notify no immediate permit.
    NotifyContention,
    /// Notify notification.
    NotifySignal,
    /// Once value access.
    OnceAccess,
    /// Once initialization contention.
    OnceContention,
    /// Once initialization.
    OnceInitialize,
    /// Channel send.
    ChannelSend,
    /// Channel send contention.
    ChannelSendContention,
    /// Channel receive.
    ChannelReceive,
    /// Channel receive wait on an empty channel.
    ChannelReceiveContention,
    /// Channel close.
    ChannelClose,
    /// Channel high watermark.
    ChannelHighWatermark,
    /// Lock poisoned.
    LockPoisoned,
    /// Lock poison observed.
    LockPoisonObserved,
    /// Lock poison cleared.
    LockPoisonCleared,
}

impl Operation {
    /// Supported operations in stable analysis order.
    pub const ALL: [Self; 38] = [
        Self::Allocation,
        Self::Reallocation,
        Self::Deallocation,
        Self::ArcCreate,
        Self::ArcClone,
        Self::ArcDeref,
        Self::ArcDrop,
        Self::ArcRelocate,
        Self::MutexAccess,
        Self::MutexContention,
        Self::MutexRelease,
        Self::RwLockReadAccess,
        Self::RwLockReadContention,
        Self::RwLockReadRelease,
        Self::RwLockWriteAccess,
        Self::RwLockWriteContention,
        Self::RwLockWriteRelease,
        Self::BarrierAccess,
        Self::BarrierContention,
        Self::BarrierRelease,
        Self::CondvarAccess,
        Self::CondvarContention,
        Self::CondvarNotify,
        Self::NotifyAccess,
        Self::NotifyContention,
        Self::NotifySignal,
        Self::OnceAccess,
        Self::OnceContention,
        Self::OnceInitialize,
        Self::ChannelSend,
        Self::ChannelSendContention,
        Self::ChannelReceive,
        Self::ChannelReceiveContention,
        Self::ChannelClose,
        Self::ChannelHighWatermark,
        Self::LockPoisoned,
        Self::LockPoisonObserved,
        Self::LockPoisonCleared,
    ];

    /// Returns the full caption shared with the event-kind catalog.
    ///
    /// # Panics
    ///
    /// Panics if an operation's event kind lacks its required catalog caption.
    #[must_use]
    pub fn label(self) -> &'static str {
        self.event_kind()
            .caption()
            .expect("every supported operation has an event-kind catalog caption")
    }

    /// Returns the short caption used within a primitive family.
    #[must_use]
    pub const fn primitive_caption(self) -> &'static str {
        self.definition().2
    }

    /// Returns the family established by this operation.
    #[must_use]
    pub const fn family(self) -> Family {
        self.definition().1
    }

    /// Returns whether this operation records lock poison.
    #[must_use]
    pub const fn is_lock_poison(self) -> bool {
        matches!(self.family(), Family::UnknownLock)
    }

    /// Returns whether this operation records contention.
    ///
    /// An empty-channel receive wait is not contention.
    #[must_use]
    pub const fn is_contention(self) -> bool {
        matches!(
            self,
            Self::MutexContention
                | Self::RwLockReadContention
                | Self::RwLockWriteContention
                | Self::BarrierContention
                | Self::CondvarContention
                | Self::NotifyContention
                | Self::OnceContention
                | Self::ChannelSendContention
        )
    }

    /// Returns whether this operation uses allocation lifetime and stack rules.
    #[must_use]
    pub const fn is_allocation(self) -> bool {
        matches!(self.family(), Family::Allocation)
    }

    /// Returns whether an event kind can contribute related object history.
    ///
    /// Callers must also match object identities and any known lifetime bounds.
    #[must_use]
    pub fn is_related(self, kind: EventKind) -> bool {
        let Some(other) = Self::from_event_kind(kind) else { return false };
        match self {
            Self::Allocation => matches!(other, Self::Reallocation | Self::Deallocation),
            Self::Deallocation => matches!(other, Self::Allocation | Self::Reallocation),
            _ => {
                self.family() == other.family()
                    || (self.is_lock_poison() && matches!(other.family(), Family::Mutex | Family::RwLock))
                    || (other.is_lock_poison() && matches!(self.family(), Family::Mutex | Family::RwLock))
            }
        }
    }

    /// Returns the caption for related threads.
    #[must_use]
    pub const fn relationship_label(self) -> &'static str {
        match self {
            Self::Allocation => "Threads that resized or deallocated these allocations",
            Self::Deallocation => "Threads that created or resized these allocations",
            _ => match self.family() {
                Family::Allocation => "Threads observed on these allocation lifetimes",
                Family::Arc => "Threads (including self) observed on the same Arc objects",
                Family::Mutex => "Threads (including self) observed on the same Mutex objects",
                Family::RwLock => "Threads (including self) observed on the same RwLock objects",
                Family::Barrier => "Threads (including self) observed on the same Barrier objects",
                Family::Condvar => "Threads (including self) observed on the same Condvar objects",
                Family::Notify => "Threads (including self) observed on the same Notify objects",
                Family::Once => "Threads (including self) observed on the same once-initialized objects",
                Family::Channel => "Threads (including self) observed on the same Channel objects",
                Family::UnknownLock => "Threads (including self) observed on the same Mutex or RwLock objects",
            },
        }
    }

    /// Returns the producer event kind, not a numeric Rust discriminant.
    #[must_use]
    pub const fn event_kind(self) -> EventKind {
        self.definition().0
    }

    const fn definition(self) -> (EventKind, Family, &'static str) {
        match self {
            Self::Allocation => (EventKind::Allocation, Family::Allocation, "Allocation"),
            Self::Reallocation => (EventKind::Reallocation, Family::Allocation, "Allocation resize"),
            Self::Deallocation => (EventKind::Deallocation, Family::Allocation, "Deallocation"),
            Self::ArcCreate => (EventKind::ArcCreate, Family::Arc, "Create"),
            Self::ArcClone => (EventKind::ArcClone, Family::Arc, "Clone"),
            Self::ArcDeref => (EventKind::ArcDeref, Family::Arc, "Deref"),
            Self::ArcDrop => (EventKind::ArcDrop, Family::Arc, "Final drop"),
            Self::ArcRelocate => (EventKind::ArcRelocate, Family::Arc, "Relocate"),
            Self::MutexAccess => (EventKind::MutexAccess, Family::Mutex, "Acquisition"),
            Self::MutexContention => (EventKind::MutexContention, Family::Mutex, "Contention"),
            Self::MutexRelease => (EventKind::MutexRelease, Family::Mutex, "Release"),
            Self::RwLockReadAccess => (EventKind::RwLockReadAccess, Family::RwLock, "Read acquisition"),
            Self::RwLockReadContention => (EventKind::RwLockReadContention, Family::RwLock, "Read contention"),
            Self::RwLockReadRelease => (EventKind::RwLockReadRelease, Family::RwLock, "Read release"),
            Self::RwLockWriteAccess => (EventKind::RwLockWriteAccess, Family::RwLock, "Write acquisition"),
            Self::RwLockWriteContention => (EventKind::RwLockWriteContention, Family::RwLock, "Write contention"),
            Self::RwLockWriteRelease => (EventKind::RwLockWriteRelease, Family::RwLock, "Write release"),
            Self::BarrierAccess => (EventKind::BarrierAccess, Family::Barrier, "Completed wait"),
            Self::BarrierContention => (EventKind::BarrierContention, Family::Barrier, "Blocked wait"),
            Self::BarrierRelease => (EventKind::BarrierRelease, Family::Barrier, "Generation release"),
            Self::CondvarAccess => (EventKind::CondvarAccess, Family::Condvar, "Completed wait"),
            Self::CondvarContention => (EventKind::CondvarContention, Family::Condvar, "Blocked wait"),
            Self::CondvarNotify => (EventKind::CondvarNotify, Family::Condvar, "Notification"),
            Self::NotifyAccess => (EventKind::NotifyAccess, Family::Notify, "Completed wait"),
            Self::NotifyContention => (EventKind::NotifyContention, Family::Notify, "No immediate permit"),
            Self::NotifySignal => (EventKind::NotifySignal, Family::Notify, "Notification"),
            Self::OnceAccess => (EventKind::OnceAccess, Family::Once, "Access"),
            Self::OnceContention => (EventKind::OnceContention, Family::Once, "Contention"),
            Self::OnceInitialize => (EventKind::OnceInitialize, Family::Once, "Initialization"),
            Self::ChannelSend => (EventKind::ChannelSend, Family::Channel, "Send"),
            Self::ChannelSendContention => (EventKind::ChannelSendContention, Family::Channel, "Send contention"),
            Self::ChannelReceive => (EventKind::ChannelReceive, Family::Channel, "Receive"),
            Self::ChannelReceiveContention => (EventKind::ChannelReceiveContention, Family::Channel, "Receive wait (empty)"),
            Self::ChannelClose => (EventKind::ChannelClose, Family::Channel, "Close"),
            Self::ChannelHighWatermark => (EventKind::ChannelHighWatermark, Family::Channel, "High watermark"),
            Self::LockPoisoned => (EventKind::LockPoisoned, Family::UnknownLock, "Poisoned"),
            Self::LockPoisonObserved => (EventKind::LockPoisonObserved, Family::UnknownLock, "Poison observed"),
            Self::LockPoisonCleared => (EventKind::LockPoisonCleared, Family::UnknownLock, "Poison cleared"),
        }
    }

    /// Reconstructs an operation from its full producer code.
    ///
    /// # Errors
    ///
    /// Returns an error for unknown codes and non-operation event kinds.
    pub fn from_code(code: u8) -> Result<Self, Error> {
        Self::lookup(code).ok_or_else(|| Error::message(format!("unsupported operation code {code}")))
    }

    /// Selects supported allocation and primitive kinds without allocating.
    ///
    /// Other producer kinds, including runtime, cache, and I/O events, return `None`.
    pub fn from_event_kind(kind: EventKind) -> Option<Self> {
        kind.code().ok().and_then(Self::lookup)
    }

    fn lookup(code: u8) -> Option<Self> {
        static BY_CODE: LazyLock<[Option<Operation>; 256]> = LazyLock::new(|| {
            let mut operations = [None; 256];
            for operation in Operation::ALL {
                operations[usize::from(
                    operation
                        .event_kind()
                        .code()
                        .expect("every supported operation has an event-kind catalog code"),
                )] = Some(operation);
            }
            operations
        });
        BY_CODE[usize::from(code)]
    }
}

impl TryFrom<EventKind> for Operation {
    type Error = Error;

    fn try_from(kind: EventKind) -> Result<Self, Error> {
        Self::from_code(kind.code()?)
    }
}

impl From<Operation> for EventKind {
    fn from(operation: Operation) -> Self {
        operation.event_kind()
    }
}
