// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use seismograph::recorder::event::EventKind;

/// Serializes recorder use within the unit-test executable.
static RECORDING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Holds recorder isolation and restores the default configuration before unlocking.
///
/// `Drop` runs before the `_lock` field drops, so the test keeps exclusive access
/// while recorder configuration is active and while it is restored.
pub(crate) struct RecordingGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

pub(crate) fn enable_recording() -> RecordingGuard {
    let guard = RecordingGuard {
        _lock: RECORDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
    };
    seismograph::recorder(
        seismograph::recorder::Configuration::default()
            .general_events(seismograph::recorder::Policy::enabled())
            .event_capacity_per_thread(if cfg!(miri) {
                seismograph::recorder::EventBufferCapacity::new(64)
            } else {
                seismograph::recorder::EventBufferCapacity::default()
            }),
    );
    guard
}

impl Drop for RecordingGuard {
    fn drop(&mut self) {
        seismograph::recorder(seismograph::recorder::Configuration::default());
    }
}

pub(crate) fn recorded_test_events(kind: EventKind) -> usize {
    seismograph::recorder::current_thread_events()
        .unwrap()
        .iter()
        .filter(|event| event.kind == kind)
        .count()
}
