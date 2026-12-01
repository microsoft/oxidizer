// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Terminal presentation for one task-history event.

use seismograph::recorder::event::EventKind;

use super::data::AllocationStackFilter;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct TaskEvent {
    pub(super) thread_id: u64,
    pub(super) sequence: u64,
    pub(super) timestamp: u64,
    pub(super) kind: EventKind,
    pub(super) detail: String,
    pub(super) relative_stack_known: bool,
    pub(super) identity_note: &'static str,
    pub(super) application_frames: Vec<String>,
    pub(super) complete_frames: Vec<String>,
}

impl TaskEvent {
    pub(super) fn identity_note(&self) -> &'static str {
        self.identity_note
    }

    pub(super) fn stack(&self, filter: AllocationStackFilter) -> &[String] {
        match filter {
            AllocationStackFilter::Application => &self.application_frames,
            AllocationStackFilter::All => &self.complete_frames,
        }
    }
}
