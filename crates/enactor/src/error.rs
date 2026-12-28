// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Errors that actor handles return.

use std::time::Duration;

use crate::inbox::SendError as ChannelSendError;

/// An actor did not end before the deadline of a completion wait.
///
/// [`SpawnedActor::wait_for_completion`](crate::SpawnedActor::wait_for_completion)
/// returns this error. The actor can still be running. A later wait can still
/// see the end.
///
/// # Examples
///
/// ```
/// # use std::time::Duration;
/// # use enactor::SpawnedActor;
/// # use tick::Clock;
/// async fn stop_within(worker: &SpawnedActor<u32>, clock: &Clock) {
///     // An error means that the worker already left its message loop.
///     let _ = worker.stop().await;
///     if let Err(error) = worker
///         .wait_for_completion(clock, Duration::from_secs(5))
///         .await
///     {
///         eprintln!(
///             "worker {} still runs after {:?}",
///             worker.id(),
///             error.timeout()
///         );
///     }
/// }
/// ```
#[ohno::error]
#[display("completion wait timed out after {} ms", timeout.as_millis())]
pub struct CompletionTimeoutError {
    timeout: Duration,
}

impl CompletionTimeoutError {
    /// Returns the timeout that the caller set for the wait.
    ///
    /// It is not the time that the actor ran.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::time::Duration;
    /// # use enactor::SpawnedActor;
    /// # use tick::Clock;
    /// async fn wait(worker: &SpawnedActor<u32>, clock: &Clock) {
    ///     let result = worker
    ///         .wait_for_completion(clock, Duration::from_secs(5))
    ///         .await;
    ///     if let Err(error) = result {
    ///         assert_eq!(error.timeout(), Duration::from_secs(5));
    ///     }
    /// }
    /// ```
    #[must_use]
    pub const fn timeout(&self) -> Duration {
        self.timeout
    }
}

/// An actor mailbox did not take a message, because the mailbox is closed.
///
/// A mailbox closes after a stop or a drain request, and when the actor ends.
/// [`ActorRef::tell`](crate::ActorRef::tell),
/// [`ActorRef::stop`](crate::ActorRef::stop), and
/// [`ActorRef::drain`](crate::ActorRef::drain) return this error.
///
/// # Examples
///
/// ```
/// # use enactor::ActorRef;
/// async fn log(logger: &ActorRef<String>, line: String) {
///     // The logger stopped, so the line has nowhere to go.
///     if let Err(error) = logger.tell(line).await {
///         eprintln!("dropped a log line: {error}");
///     }
/// }
/// ```
#[ohno::error]
#[display("the actor inbox is closed")]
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
///                 "the quote service is not accepting requests"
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
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{ActorRef, Reply};
    /// enum Message {
    ///     Ping(Reply<()>),
    /// }
    ///
    /// async fn status(actor: &ActorRef<Message>) -> &'static str {
    ///     match actor.ask(Message::Ping).await {
    ///         Ok(()) => "running",
    ///         Err(error) if error.is_closed() => "not accepting requests",
    ///         Err(_) => "dropped the ping",
    ///     }
    /// }
    /// ```
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.kind == AskErrorKind::Closed
    }

    /// Returns `true` if the actor dropped the [`Reply`](crate::Reply) without an answer.
    ///
    /// This also happens when the actor ends with the request still in its
    /// mailbox, for example after a stop.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{ActorRef, AskError, Reply};
    /// enum Message {
    ///     // The store replies with None if the key is missing.
    ///     Find(u32, Reply<Option<String>>),
    /// }
    ///
    /// async fn find(store: &ActorRef<Message>, key: u32) -> Result<Option<String>, AskError> {
    ///     store
    ///         .ask_with(key, Message::Find)
    ///         .await
    ///         .inspect_err(|error| {
    ///             if error.is_canceled() {
    ///                 eprintln!("the store did not reply for key {key}");
    ///             }
    ///         })
    /// }
    /// ```
    #[must_use]
    pub fn is_canceled(&self) -> bool {
        self.kind == AskErrorKind::Canceled
    }

    /// Returns `true` if the deadline of an ask passed before the answer arrived.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::time::Duration;
    /// # use enactor::{ActorRef, AskError, Reply};
    /// # use tick::Clock;
    /// enum Message {
    ///     Price(String, Reply<u64>),
    /// }
    ///
    /// async fn fresh_price(
    ///     quotes: &ActorRef<Message>,
    ///     item: String,
    ///     clock: &Clock,
    /// ) -> Result<Option<u64>, AskError> {
    ///     match quotes
    ///         .ask_with_timeout(item, clock, Duration::from_millis(100), Message::Price)
    ///         .await
    ///     {
    ///         Ok(price) => Ok(Some(price)),
    ///         // The caller uses a cached price instead.
    ///         Err(error) if error.is_timeout() => Ok(None),
    ///         Err(error) => Err(error),
    ///     }
    /// }
    /// ```
    #[must_use]
    pub fn is_timeout(&self) -> bool {
        self.kind == AskErrorKind::Timeout
    }
}
