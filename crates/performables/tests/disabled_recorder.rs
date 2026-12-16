// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Isolated disabled-recorder contract: unit tests enable the process-wide recorder.
//! Compile the private telemetry implementation here without exposing a production hook.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

use std::cell::Cell;
use std::ptr;

use seismograph::recorder::event::{EventClass, EventKind as SeismographEventKind, ObjectId};

// The isolated telemetry build has no unit-test capture, so its observation hook is a no-op.
mod telemetry_test_util {
    use super::{ObjectId, SeismographEventKind};

    pub(crate) fn observe(_kind: SeismographEventKind, _object: ObjectId, _location: Option<&'static std::panic::Location<'static>>) {}
}

#[path = "../src/telemetry.rs"]
mod telemetry;

use telemetry::{
    EventKind, record, record_arc_drop, record_at, record_channel_high_watermark_at, record_semaphore_release, record_without_location,
};

#[test]
fn disabled_drop_recording_does_not_resolve_objects() {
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
