// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The receive side of an actor: its mailbox, its control queue, and the
//! [`Inbox`] that reads them.
//!
//! An [`Inbox`] reads the control queue before the mailbox, so stop and drain
//! requests take effect before more messages are delivered.

pub(crate) use self::channel::{Receiver, SendError, Sender, TryRecvKind, TrySendError};
pub(crate) use self::control::Signal;
pub(crate) use self::delivery::MessageStream;
pub use self::inbox::Inbox;

pub(crate) mod channel;
pub(crate) mod control;
mod delivery;
#[expect(clippy::module_inception, reason = "the file is named after the `Inbox` type that it defines")]
mod inbox;
mod state;
