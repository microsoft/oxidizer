// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Errors that actor handles return.

use std::time::Duration;

use crate::inbox::{SendError as ChannelSendError, TryRecvKind};

/// An actor did not end before the deadline of a completion wait.
///
/// [`SpawnedActor::wait_for_completion`](crate::SpawnedActor::wait_for_completion)
/// returns this error. The actor can still be running. A later wait can still
/// see the end.
#[ohno::error]
#[display("completion wait timed out after {} ms", timeout.as_millis())]
pub struct CompletionTimeoutError {
    timeout: Duration,
}

impl CompletionTimeoutError {
    /// Returns the deadline of the wait that failed.
    ///
    /// This is the time that the caller allowed for the wait, not the time
    /// that the actor ran.
    #[must_use]
    pub const fn timeout(&self) -> Duration {
        self.timeout
    }
}

/// An inbox has no message to give.
///
/// [`is_closed`](Self::is_closed) and [`is_empty`](Self::is_empty) tell why.
/// The inbox is closed after a stop, or after a drain delivers the last
/// message, even while handles still exist. [`Inbox::recv`](crate::Inbox::recv)
/// returns this error only when the inbox is closed.
/// [`Inbox::try_recv`](crate::Inbox::try_recv) also returns it when the inbox
/// is open, but no message is ready.
#[ohno::error]
#[display("the inbox is {}", kind.as_str())]
pub struct RecvError {
    kind: TryRecvKind,
}

impl RecvError {
    /// The error for an inbox that is closed.
    #[track_caller]
    pub(crate) fn closed() -> Self {
        Self::new(TryRecvKind::Closed)
    }

    /// Returns `true` if the inbox is open, but no message is ready.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.kind == TryRecvKind::Empty
    }

    /// Returns `true` if the inbox is closed, and no message is left to receive.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.kind == TryRecvKind::Closed
    }
}

/// An actor mailbox did not take a message, because the mailbox is closed.
///
/// A mailbox closes after a stop or a drain request, and when the actor ends.
/// [`ActorRef::tell`](crate::ActorRef::tell),
/// [`ActorRef::stop`](crate::ActorRef::stop), and
/// [`ActorRef::drain`](crate::ActorRef::drain) return this error.
#[ohno::error]
#[display("failed to send message to actor")]
pub struct TellError;

impl<T> From<ChannelSendError<T>> for TellError {
    #[track_caller]
    fn from(_: ChannelSendError<T>) -> Self {
        // `ChannelSendError` cannot be captured because T is not guaranteed to be Sync
        // There is not much value in capturing it anyway, since it only indicates that the channel
        // is closed.
        Self::new()
    }
}

/// The actor dropped the reply channel before sending a response.
#[ohno::error]
#[from(oneshot::RecvError)]
#[display("actor dropped the reply channel before sending a response")]
pub(crate) struct CanceledError;

/// The actor did not reply before the deadline of a timed ask.
#[ohno::error]
#[display("actor did not reply within {} ms", timeout.as_millis())]
pub(crate) struct AskTimeoutError {
    timeout: Duration,
}

/// An ask did not get an answer.
///
/// [`ActorRef::ask`](crate::ActorRef::ask), [`ask!`](macro@crate::ask), and
/// their forms with a deadline, such as
/// [`ActorRef::ask_timeout`](crate::ActorRef::ask_timeout) and
/// [`ask_timeout!`](macro@crate::ask_timeout), return this error. Each method below tests
/// for one cause. Exactly one of them returns `true`.
///
/// # Examples
///
/// ```
/// # use std::time::Duration;
/// # use enactor::{ActorRef, Reply};
/// # use tick::Clock;
/// enum Message {
///     Price(String, Reply<u64>),
/// }
///
/// async fn price(
///     quotes: &ActorRef<Message>,
///     item: String,
///     clock: &Clock,
/// ) -> Result<u64, &'static str> {
///     quotes
///         .ask_with_timeout(item, clock, Duration::from_secs(1), Message::Price)
///         .await
///         .map_err(|error| {
///             if error.is_timeout() {
///                 "the quote service is busy"
///             } else if error.is_closed() {
///                 "the quote service stopped"
///             } else {
///                 "the quote service dropped the request"
///             }
///         })
/// }
/// ```
#[ohno::error]
#[from(TellError(kind: AskErrorKind::Closed))]
#[from(CanceledError(kind: AskErrorKind::Canceled))]
#[from(AskTimeoutError(kind: AskErrorKind::Timeout))]
pub struct AskError {
    kind: AskErrorKind,
}

/// Why an ask did not get an answer.
///
/// The error keeps the cause in a field, not only in its source. So the
/// checks of [`AskError`] stay right when another error wraps the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AskErrorKind {
    Closed,
    Canceled,
    Timeout,
}

impl AskError {
    /// Returns `true` if the mailbox was closed, so the actor did not get the request.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.kind == AskErrorKind::Closed
    }

    /// Returns `true` if the actor dropped the [`Reply`](crate::Reply) without an answer.
    ///
    /// This also happens when the actor ends with the request still in its
    /// mailbox, for example after a stop.
    #[must_use]
    pub fn is_canceled(&self) -> bool {
        self.kind == AskErrorKind::Canceled
    }

    /// Returns `true` if the deadline of an ask passed before the answer arrived.
    #[must_use]
    pub fn is_timeout(&self) -> bool {
        self.kind == AskErrorKind::Timeout
    }
}

impl From<oneshot::RecvError> for AskError {
    #[track_caller]
    fn from(error: oneshot::RecvError) -> Self {
        Self::from(CanceledError::from(error))
    }
}
