// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::panic::Location;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use seismograph::recorder::event::{EventKind as SeismographEventKind, ObjectId};

type Events = Arc<Mutex<Vec<ObservedEvent>>>;

thread_local! {
    static ACTIVE_CAPTURE: RefCell<Option<Events>> = const { RefCell::new(None) };
}

/// Records one telemetry observation without changing Seismograph state.
pub(crate) struct ObservedEvent {
    /// Identifies the operation that emitted the event.
    pub(crate) kind: SeismographEventKind,
    /// Identifies the synchronization object that emitted the event.
    pub(crate) object: ObjectId,
    /// Identifies the caller that supplied the event.
    pub(crate) location: Option<&'static Location<'static>>,
}

/// Captures telemetry explicitly forwarded to the local observer by the current thread.
///
/// Activation replaces the current thread's collector. Nested captures must be dropped
/// in reverse activation order. Recorder-only events and measurements require
/// recorder-backed integration tests because they do not pass through `observe`.
pub(crate) struct EventCapture {
    events: Events,
    previous: Option<Events>,
    _thread_bound: PhantomData<Rc<()>>,
}

impl EventCapture {
    /// Starts collecting events on the current thread.
    ///
    /// Activation replaces the current thread's collector. Nested captures must be
    /// dropped in reverse activation order.
    pub(crate) fn new() -> Self {
        let events = Arc::new(Mutex::new(Vec::new()));
        let previous = activate(Arc::clone(&events));
        Self {
            events,
            previous,
            _thread_bound: PhantomData,
        }
    }

    /// Counts events with `kind` forwarded to this collector.
    pub(crate) fn count(&self, kind: SeismographEventKind) -> usize {
        self.events
            .lock()
            .expect("event observation does not execute user code while locked")
            .iter()
            .filter(|event| event.kind == kind)
            .count()
    }

    /// Returns the object named by the most recent event with `kind`.
    pub(crate) fn last_object(&self, kind: SeismographEventKind) -> Option<ObjectId> {
        self.events
            .lock()
            .expect("event observation does not execute user code while locked")
            .iter()
            .rev()
            .find(|event| event.kind == kind)
            .map(|event| event.object)
    }

    /// Returns the location named by the most recent event with `kind`.
    pub(crate) fn last_location(&self, kind: SeismographEventKind) -> Option<&'static Location<'static>> {
        self.events
            .lock()
            .expect("event observation does not execute user code while locked")
            .iter()
            .rev()
            .find(|event| event.kind == kind)
            .and_then(|event| event.location)
    }
}

impl Drop for EventCapture {
    fn drop(&mut self) {
        restore(self.previous.take());
    }
}

/// Observes an event on a test thread only when that thread has an active capture.
pub(crate) fn observe(kind: SeismographEventKind, object: ObjectId, location: Option<&'static Location<'static>>) {
    // Late thread-local destructors can emit telemetry after ACTIVE_CAPTURE is destroyed.
    let capture = ACTIVE_CAPTURE.try_with(|active| active.borrow().clone()).ok().flatten();
    if let Some(capture) = capture {
        capture
            .lock()
            .expect("event observation does not execute user code while locked")
            .push(ObservedEvent { kind, object, location });
    }
}

fn activate(events: Events) -> Option<Events> {
    ACTIVE_CAPTURE.with(|active| active.borrow_mut().replace(events))
}

fn restore(previous: Option<Events>) {
    // Late thread-local destructors can emit telemetry after ACTIVE_CAPTURE is destroyed.
    let _ = ACTIVE_CAPTURE.try_with(|active| {
        *active.borrow_mut() = previous;
    });
}
