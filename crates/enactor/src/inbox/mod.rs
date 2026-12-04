// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Actor mailboxes and lifecycle control.
//!
//! An [`Inbox`] combines actor messages with a control queue so stop and drain
//! requests can be applied before more messages are delivered.

pub(crate) mod channel;
pub(crate) mod control;
mod delivery;
mod mailbox;
mod state;

pub(crate) use self::channel::{Receiver, SendError, Sender, TryRecvKind, TrySendError};
pub(crate) use self::control::Signal;
pub(crate) use self::delivery::MessageStream;
pub use self::mailbox::Inbox;
