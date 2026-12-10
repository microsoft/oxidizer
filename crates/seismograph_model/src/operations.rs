// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Allocation and primitive operations, object families, and related-event rules.
//!
//! [`Operation::ALL`] defines the stable analysis order, not numeric storage codes.
//! [`Family::PRIMITIVES`] selects primitive families in their analysis order.
//! Poison events have no known lock family. A family match alone does not prove
//! that two events describe the same object or lifetime.

use seismograph::recorder::event::EventKind;

use crate::Error;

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
    /// Counting semaphores.
    Semaphore,
    /// Single-waker slots.
    AtomicWaker,
    /// Once-initialized values.
    Once,
    /// Channels.
    Channel,
    /// Poison observations that do not identify a lock family.
    UnknownLock,
}

impl Family {
    /// Primitive families in stable analysis order.
    pub const PRIMITIVES: [Self; 10] = [
        Self::Arc,
        Self::Mutex,
        Self::RwLock,
        Self::Barrier,
        Self::Condvar,
        Self::Notify,
        Self::Semaphore,
        Self::AtomicWaker,
        Self::Once,
        Self::Channel,
    ];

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
            Self::Semaphore => &[O::SemaphoreAccess, O::SemaphoreContention, O::SemaphoreRelease],
            Self::AtomicWaker => &[O::WakerRegister, O::WakerWake, O::WakerTake],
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
}

/// A supported allocation or primitive operation.
///
/// Conversion from a producer kind rejects other event kinds.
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
    /// Semaphore permit acquisition.
    SemaphoreAccess,
    /// Semaphore acquisition without a free permit.
    SemaphoreContention,
    /// Semaphore permit release.
    SemaphoreRelease,
    /// `AtomicWaker` registration.
    WakerRegister,
    /// `AtomicWaker` wake.
    WakerWake,
    /// `AtomicWaker` take without a wake.
    WakerTake,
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

macro_rules! operation_catalog {
    ($($kind:ident => $family:ident,)+) => {
        impl Operation {
            /// Supported operations in stable analysis order.
            pub const ALL: [Self; 44] = [$(Self::$kind,)+];

            /// Returns this operation's object family.
            #[must_use]
            pub const fn family(self) -> Family {
                match self { $(Self::$kind => Family::$family,)+ }
            }

            /// Returns the corresponding producer event kind.
            #[must_use]
            pub const fn event_kind(self) -> EventKind {
                match self { $(Self::$kind => EventKind::$kind,)+ }
            }

            /// Returns the operation for an allocation or primitive event.
            #[must_use]
            pub const fn from_event_kind(kind: EventKind) -> Option<Self> {
                match kind {
                    $(EventKind::$kind => Some(Self::$kind),)+
                    _ => None,
                }
            }
        }
    };
}

operation_catalog!(
    Allocation => Allocation,
    Reallocation => Allocation,
    Deallocation => Allocation,
    ArcCreate => Arc,
    ArcClone => Arc,
    ArcDeref => Arc,
    ArcDrop => Arc,
    ArcRelocate => Arc,
    MutexAccess => Mutex,
    MutexContention => Mutex,
    MutexRelease => Mutex,
    RwLockReadAccess => RwLock,
    RwLockReadContention => RwLock,
    RwLockReadRelease => RwLock,
    RwLockWriteAccess => RwLock,
    RwLockWriteContention => RwLock,
    RwLockWriteRelease => RwLock,
    BarrierAccess => Barrier,
    BarrierContention => Barrier,
    BarrierRelease => Barrier,
    CondvarAccess => Condvar,
    CondvarContention => Condvar,
    CondvarNotify => Condvar,
    NotifyAccess => Notify,
    NotifyContention => Notify,
    NotifySignal => Notify,
    SemaphoreAccess => Semaphore,
    SemaphoreContention => Semaphore,
    SemaphoreRelease => Semaphore,
    WakerRegister => AtomicWaker,
    WakerWake => AtomicWaker,
    WakerTake => AtomicWaker,
    OnceAccess => Once,
    OnceContention => Once,
    OnceInitialize => Once,
    ChannelSend => Channel,
    ChannelSendContention => Channel,
    ChannelReceive => Channel,
    ChannelReceiveContention => Channel,
    ChannelClose => Channel,
    ChannelHighWatermark => Channel,
    LockPoisoned => UnknownLock,
    LockPoisonObserved => UnknownLock,
    LockPoisonCleared => UnknownLock,
);

impl Operation {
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
                | Self::SemaphoreContention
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
        let Some(other) = Self::from_event_kind(kind) else {
            // #[gamma::skip(return_value.default, tag = "equivalent", reason = "The function returns bool, whose Default value is the same false result required for unsupported event kinds.")]
            return false;
        };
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
}

impl TryFrom<EventKind> for Operation {
    type Error = Error;

    fn try_from(kind: EventKind) -> Result<Self, Error> {
        Self::from_event_kind(kind).ok_or_else(|| Error::message(format!("{kind:?} is not an allocation or primitive operation")))
    }
}

impl From<Operation> for EventKind {
    fn from(operation: Operation) -> Self {
        operation.event_kind()
    }
}

#[cfg(test)]
mod tests {
    use seismograph::recorder::event::EventKind;

    use super::{Family, Operation};

    #[test]
    fn family_identification_rejects_poison_and_unrelated_events() {
        for family in Family::PRIMITIVES {
            for operation in Operation::ALL {
                let expected = !operation.is_lock_poison() && operation.family() == family;
                assert_eq!(family.identifies(operation.event_kind()), expected, "{family:?} and {operation:?}");
            }
            assert!(!family.identifies(EventKind::CacheHit));
        }
        assert!(!Family::UnknownLock.identifies(EventKind::LockPoisoned));
    }

    #[test]
    fn related_operations_follow_lifetime_and_lock_poison_rules() {
        for left in Operation::ALL {
            for right in Operation::ALL {
                let expected = match left {
                    Operation::Allocation => matches!(right, Operation::Reallocation | Operation::Deallocation),
                    Operation::Deallocation => matches!(right, Operation::Allocation | Operation::Reallocation),
                    _ => {
                        left.family() == right.family()
                            || (left.is_lock_poison() && matches!(right.family(), Family::Mutex | Family::RwLock))
                            || (right.is_lock_poison() && matches!(left.family(), Family::Mutex | Family::RwLock))
                    }
                };
                assert_eq!(left.is_related(right.event_kind()), expected, "{left:?} and {right:?}");
            }
            assert!(!left.is_related(EventKind::CacheHit));
        }
    }
}
