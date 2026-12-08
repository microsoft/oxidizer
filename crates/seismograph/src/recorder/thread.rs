// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Thread event types.

/// Identifier assigned to a thread-local recorder.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(transparent)]
#[non_exhaustive]
pub struct ThreadId(u64);

impl ThreadId {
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

/// Summary of one thread's bounded event log.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct ThreadLog {
    /// Identifier assigned to the recording thread.
    pub thread_id: ThreadId,
    /// Total events emitted by the thread.
    pub total_events: u64,
    /// Events overwritten before the snapshot.
    pub lost_events: u64,
    /// Thread name, when one was assigned.
    pub name: String,
}

impl ThreadLog {
    /// Creates an unnamed thread log with zero event counts.
    #[must_use]
    pub fn new(thread_id: ThreadId) -> Self {
        Self {
            thread_id,
            total_events: 0,
            lost_events: 0,
            name: String::new(),
        }
    }

    /// Sets the total event count.
    #[must_use]
    pub fn total_events(mut self, total_events: u64) -> Self {
        self.total_events = total_events;
        self
    }

    /// Sets the lost event count.
    #[must_use]
    pub fn lost_events(mut self, lost_events: u64) -> Self {
        self.lost_events = lost_events;
        self
    }

    /// Sets the thread name.
    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }
}
