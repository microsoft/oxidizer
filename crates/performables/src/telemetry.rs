// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Seismograph events for the synchronization primitives.
//!
//! The events compile with the `seismograph` feature, and in every test build
//! of this crate, so that the library tests can count them without the
//! feature. Other builds get no-op functions.

#[cfg(any(test, feature = "seismograph"))]
use seismograph::recorder::event::{EventClass, EventKind as SeismographEventKind, ObjectId, Record};

#[derive(Clone, Copy)]
pub(crate) enum EventKind {
    ArcCreate,
    ArcDeref,
    ArcClone,
    ArcRelocate,
    MutexAccess,
    MutexContention,
    MutexRelease,
    RwLockReadAccess,
    RwLockReadContention,
    RwLockReadRelease,
    RwLockWriteAccess,
    RwLockWriteContention,
    RwLockWriteRelease,
    BarrierAccess,
    BarrierContention,
    BarrierRelease,
    CondvarAccess,
    CondvarContention,
    CondvarNotify,
    NotifyAccess,
    NotifyContention,
    NotifySignal,
    SemaphoreAccess,
    SemaphoreContention,
    WakerRegister,
    WakerWake,
    WakerTake,
    OnceAccess,
    OnceContention,
    OnceInitialize,
    ChannelSend,
    ChannelSendContention,
    ChannelReceive,
    ChannelReceiveContention,
    ChannelClose,
    LockPoisoned,
    LockPoisonObserved,
    LockPoisonCleared,
}

#[inline]
#[track_caller]
pub(crate) fn record(kind: EventKind, object: *const ()) {
    record_at(kind, object, std::panic::Location::caller());
}

#[inline]
pub(crate) fn record_at(kind: EventKind, object: *const (), location: &'static std::panic::Location<'static>) {
    #[cfg(any(test, feature = "seismograph"))]
    seismograph::record(kind.class(), move || {
        Some(Record::object(kind.seismograph_kind(), ObjectId::from_ptr(object)).location(location))
    });
    // Unit tests observe events locally without changing `seismograph::record` behavior.
    #[cfg(test)]
    crate::telemetry_test_util::observe(kind.seismograph_kind(), ObjectId::from_ptr(object), Some(location));

    #[cfg(not(any(test, feature = "seismograph")))]
    let _ = (kind, object, location);
}

#[inline]
pub(crate) fn record_without_location(kind: EventKind, object: *const ()) {
    #[cfg(any(test, feature = "seismograph"))]
    seismograph::record(kind.class(), move || {
        Some(Record::object(kind.seismograph_kind(), ObjectId::from_ptr(object)))
    });
    // Unit tests observe events locally without changing `seismograph::record` behavior.
    #[cfg(test)]
    crate::telemetry_test_util::observe(kind.seismograph_kind(), ObjectId::from_ptr(object), None);

    #[cfg(not(any(test, feature = "seismograph")))]
    let _ = (kind, object);
}

#[cfg(any(test, feature = "seismograph"))]
impl EventKind {
    const fn class(self) -> EventClass {
        match self {
            Self::ArcDeref => EventClass::ArcDereference,
            _ => EventClass::General,
        }
    }

    const fn seismograph_kind(self) -> SeismographEventKind {
        match self {
            Self::ArcCreate => SeismographEventKind::ArcCreate,
            Self::ArcDeref => SeismographEventKind::ArcDeref,
            Self::ArcClone => SeismographEventKind::ArcClone,
            Self::ArcRelocate => SeismographEventKind::ArcRelocate,
            Self::MutexAccess => SeismographEventKind::MutexAccess,
            Self::MutexContention => SeismographEventKind::MutexContention,
            Self::MutexRelease => SeismographEventKind::MutexRelease,
            Self::RwLockReadAccess => SeismographEventKind::RwLockReadAccess,
            Self::RwLockReadContention => SeismographEventKind::RwLockReadContention,
            Self::RwLockReadRelease => SeismographEventKind::RwLockReadRelease,
            Self::RwLockWriteAccess => SeismographEventKind::RwLockWriteAccess,
            Self::RwLockWriteContention => SeismographEventKind::RwLockWriteContention,
            Self::RwLockWriteRelease => SeismographEventKind::RwLockWriteRelease,
            Self::BarrierAccess => SeismographEventKind::BarrierAccess,
            Self::BarrierContention => SeismographEventKind::BarrierContention,
            Self::BarrierRelease => SeismographEventKind::BarrierRelease,
            Self::CondvarAccess => SeismographEventKind::CondvarAccess,
            Self::CondvarContention => SeismographEventKind::CondvarContention,
            Self::CondvarNotify => SeismographEventKind::CondvarNotify,
            Self::NotifyAccess => SeismographEventKind::NotifyAccess,
            Self::NotifyContention => SeismographEventKind::NotifyContention,
            Self::NotifySignal => SeismographEventKind::NotifySignal,
            Self::SemaphoreAccess => SeismographEventKind::SemaphoreAccess,
            Self::SemaphoreContention => SeismographEventKind::SemaphoreContention,
            Self::WakerRegister => SeismographEventKind::WakerRegister,
            Self::WakerWake => SeismographEventKind::WakerWake,
            Self::WakerTake => SeismographEventKind::WakerTake,
            Self::OnceAccess => SeismographEventKind::OnceAccess,
            Self::OnceContention => SeismographEventKind::OnceContention,
            Self::OnceInitialize => SeismographEventKind::OnceInitialize,
            Self::ChannelSend => SeismographEventKind::ChannelSend,
            Self::ChannelSendContention => SeismographEventKind::ChannelSendContention,
            Self::ChannelReceive => SeismographEventKind::ChannelReceive,
            Self::ChannelReceiveContention => SeismographEventKind::ChannelReceiveContention,
            Self::ChannelClose => SeismographEventKind::ChannelClose,
            Self::LockPoisoned => SeismographEventKind::LockPoisoned,
            Self::LockPoisonObserved => SeismographEventKind::LockPoisonObserved,
            Self::LockPoisonCleared => SeismographEventKind::LockPoisonCleared,
        }
    }
}

pub(crate) fn record_arc_drop(object: impl FnOnce() -> Option<*const ()>) {
    // A fixed event kind keeps conditional drop captures small enough to pass
    // by value, without preparing an aggregate on the disabled path.
    #[cfg(any(test, feature = "seismograph"))]
    seismograph::record(EventClass::General, move || {
        Some(Record::object(SeismographEventKind::ArcDrop, ObjectId::from_ptr(object()?)))
    });

    #[cfg(not(any(test, feature = "seismograph")))]
    let _ = object;
}

#[inline]
pub(crate) fn record_channel_high_watermark_at(object: *const (), high_watermark: usize, location: &'static std::panic::Location<'static>) {
    #[cfg(any(test, feature = "seismograph"))]
    seismograph::record(EventClass::General, || {
        Some(
            Record::object_measurement(
                SeismographEventKind::ChannelHighWatermark,
                ObjectId::from_ptr(object),
                // #[gamma::skip(expr.decrement, reason = "Supported targets have at most 64-bit usize, so converting a high watermark to u64 cannot fail.")]
                u64::try_from(high_watermark).unwrap_or(u64::MAX),
            )
            .location(location),
        )
    });

    #[cfg(not(any(test, feature = "seismograph")))]
    let _ = (object, high_watermark, location);
}

/// Records permits that went back to a semaphore, with their number as the measurement.
///
/// A caller that adds permits passes its location. A permit that goes back
/// when it drops passes `None`, because the drop cannot capture the code
/// that released it.
#[inline]
pub(crate) fn record_semaphore_release(object: *const (), permits: usize, location: Option<&'static std::panic::Location<'static>>) {
    #[cfg(any(test, feature = "seismograph"))]
    seismograph::record(EventClass::General, || {
        let record = Record::object_measurement(
            SeismographEventKind::SemaphoreRelease,
            ObjectId::from_ptr(object),
            // #[gamma::skip(expr.decrement, reason = "Supported targets have at most 64-bit usize, so converting a permit count to u64 cannot fail.")]
            u64::try_from(permits).unwrap_or(u64::MAX),
        );
        Some(match location {
            Some(location) => record.location(location),
            None => record,
        })
    });

    #[cfg(not(any(test, feature = "seismograph")))]
    let _ = (object, permits, location);
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::cell::Cell;
    use std::ptr;

    use super::*;

    #[test]
    fn disabled_recording_skips_every_recording_path() {
        assert_recording_disabled();

        for kind in [
            EventKind::ArcCreate,
            EventKind::ArcDeref,
            EventKind::ArcClone,
            EventKind::ArcRelocate,
            EventKind::MutexAccess,
            EventKind::MutexContention,
            EventKind::MutexRelease,
            EventKind::RwLockReadAccess,
            EventKind::RwLockReadContention,
            EventKind::RwLockReadRelease,
            EventKind::RwLockWriteAccess,
            EventKind::RwLockWriteContention,
            EventKind::RwLockWriteRelease,
            EventKind::BarrierAccess,
            EventKind::BarrierContention,
            EventKind::BarrierRelease,
            EventKind::CondvarAccess,
            EventKind::CondvarContention,
            EventKind::CondvarNotify,
            EventKind::NotifyAccess,
            EventKind::NotifyContention,
            EventKind::NotifySignal,
            EventKind::SemaphoreAccess,
            EventKind::SemaphoreContention,
            EventKind::WakerRegister,
            EventKind::WakerWake,
            EventKind::WakerTake,
            EventKind::OnceAccess,
            EventKind::OnceContention,
            EventKind::OnceInitialize,
            EventKind::ChannelSend,
            EventKind::ChannelSendContention,
            EventKind::ChannelReceive,
            EventKind::ChannelReceiveContention,
            EventKind::ChannelClose,
            EventKind::LockPoisoned,
            EventKind::LockPoisonObserved,
            EventKind::LockPoisonCleared,
        ] {
            record(kind, ptr::null());
            record_at(kind, ptr::null(), std::panic::Location::caller());
            record_without_location(kind, ptr::null());
        }
        record_channel_high_watermark_at(ptr::null(), usize::MAX, std::panic::Location::caller());
        record_semaphore_release(ptr::null(), usize::MAX, Some(std::panic::Location::caller()));
        record_semaphore_release(ptr::null(), usize::MAX, None);

        let resolved = Cell::new(false);
        record_arc_drop(|| {
            resolved.set(true);
            Some(ptr::null())
        });

        assert!(!resolved.get());
        assert_recording_disabled();
    }

    fn assert_recording_disabled() {
        for class in [
            EventClass::Allocation,
            EventClass::General,
            EventClass::ArcDereference,
            EventClass::RuntimeTask,
            EventClass::Io,
            EventClass::Cache,
        ] {
            assert!(!seismograph::recorder::is_enabled(class), "{class:?}");
        }
    }
}
