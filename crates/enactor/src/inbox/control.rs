// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Stop and drain requests for the inbox of an actor.
//!
//! The requests use their own queue, so they go before the messages in the
//! mailbox.

use crate::inbox::state::State;
use crate::inbox::{SendError, Sender};

/// A stop or drain request, sent over the control queue of an inbox.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Signal {
    /// Drain queued messages, then stop.
    Drain = 1,
    /// Stop immediately.
    Stop = 2,
}

impl Signal {
    pub(super) const fn apply(self, state: State) -> State {
        match (state, self) {
            (State::Stopped, _) | (_, Self::Stop) => State::Stopped,
            _ => State::Draining,
        }
    }
}

impl Sender<Signal> {
    pub(crate) async fn stop(&self) -> Result<(), SendError<Signal>> {
        self.send(Signal::Stop).await
    }

    pub(crate) async fn drain(&self) -> Result<(), SendError<Signal>> {
        self.send(Signal::Drain).await
    }
}
