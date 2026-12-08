// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::Arc;
use std::time::Instant;

use seismograph::Location;
use seismograph::recorder::Policies;
use seismograph::recorder::event::{Address, EventClock, EventKind, EventPayload, EventSequence, EventTimestamp};
use seismograph::recorder::thread::{ThreadId, ThreadLog};
use seismograph::snapshot::{SourceSnapshot, Symbol};

use crate::{EventCollection, StackId};

/// Lossless retained source data and compact event storage.
pub struct Capture {
    pub(crate) storage: Arc<Storage>,
    events: EventCollection,
}

pub(crate) struct Storage {
    pub(crate) capture_duration_nanos: u64,
    pub(crate) clock: EventClock,
    pub(crate) total_events: u64,
    pub(crate) lost_events: u64,
    pub(crate) instant_anchor: Option<Instant>,
    pub(crate) recording: Policies,
    pub(crate) thread_logs: Box<[ThreadLog]>,
    pub(crate) events: Box<[CompactEvent]>,
    pub(crate) stacks: Box<[Arc<[Address]>]>,
    pub(crate) sources: Box<[SourceSnapshot]>,
    pub(crate) symbols: Box<[Symbol]>,
}

pub(crate) struct CompactEvent {
    pub(crate) thread_id: ThreadId,
    pub(crate) sequence: EventSequence,
    pub(crate) timestamp: EventTimestamp,
    pub(crate) instant: Option<Instant>,
    pub(crate) kind: EventKind,
    pub(crate) payload: EventPayload,
    pub(crate) stack: Option<StackId>,
    pub(crate) location: Option<Location>,
}

impl Capture {
    pub(crate) fn new(storage: Arc<Storage>, events: EventCollection) -> Self {
        Self { storage, events }
    }

    /// Returns the source-reported capture preparation duration.
    #[must_use]
    pub fn capture_duration_nanos(&self) -> u64 {
        self.storage.capture_duration_nanos
    }

    /// Returns the timestamp clock for retained events.
    #[must_use]
    pub fn clock(&self) -> EventClock {
        self.storage.clock
    }

    /// Returns the instant used as zero for normalized event times.
    ///
    /// The anchor is unavailable when the capture has no usable timestamp
    /// clock or contains no retained events.
    #[must_use]
    pub fn instant_anchor(&self) -> Option<Instant> {
        self.storage.instant_anchor
    }

    /// Returns the recording policies captured with the events.
    #[must_use]
    pub fn recording(&self) -> Policies {
        self.storage.recording
    }

    /// Returns raw thread-log records in their original order.
    #[must_use]
    pub fn thread_logs(&self) -> &[ThreadLog] {
        &self.storage.thread_logs
    }

    /// Returns raw source sections in their original order.
    #[must_use]
    pub fn sources(&self) -> &[SourceSnapshot] {
        &self.storage.sources
    }

    /// Returns raw symbol records in their original order.
    #[must_use]
    pub fn symbols(&self) -> &[Symbol] {
        &self.storage.symbols
    }

    /// Returns all retained events in original source order.
    #[must_use]
    pub fn events(&self) -> &EventCollection {
        &self.events
    }

    /// Returns one interned ordered stack.
    #[must_use]
    pub fn stack(&self, id: &StackId) -> Option<&[Address]> {
        usize::try_from(id.get())
            .ok()
            .and_then(|index| self.storage.stacks.get(index))
            .map(AsRef::as_ref)
    }
}

impl std::fmt::Debug for Capture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Capture")
            .field("events", &self.storage.events.len())
            .field("stacks", &self.storage.stacks.len())
            .field("sources", &self.storage.sources.len())
            .field("symbols", &self.storage.symbols.len())
            .finish_non_exhaustive()
    }
}
