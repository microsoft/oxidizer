// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Inbox delivery state machine.

/// Delivery state for one inbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    Running,
    Draining,
    Stopped,
}
