// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Reply handles for ask responses.

use std::fmt;

use performables::sync::channel;

/// Sends one answer back to the caller of an ask.
///
/// An ask variant of a message enum ends with a `Reply<T>` field. The caller
/// of [`ActorRef::ask`](crate::ActorRef::ask) creates it, and the handler
/// answers through it. If the handler drops the `Reply` without an answer, the
/// ask fails with [`AskError::is_canceled`](crate::AskError::is_canceled).
///
/// # Examples
///
/// ```
/// use enactor::{Actor, Context, Reply};
///
/// enum Message {
///     Divide(u32, u32, Reply<Option<u32>>),
/// }
///
/// struct Calculator;
///
/// impl Actor for Calculator {
///     type Message = Message;
///
///     async fn handle(&mut self, message: Message, _ctx: &mut Context<Message>) {
///         let Message::Divide(left, right, reply) = message;
///         // The caller can stop waiting, so a failed reply is not an error.
///         let _ = reply.send(left.checked_div(right));
///     }
/// }
/// ```
pub struct Reply<T>(channel::OneshotSender<T>);

/// Prints no value, so the answer type needs no `Debug` impl.
impl<T> fmt::Debug for Reply<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reply").finish_non_exhaustive()
    }
}

impl<T> Reply<T> {
    /// Creates a `Reply` and the receiver that gets its answer.
    ///
    /// [`ActorRef::ask`](crate::ActorRef::ask) and the [`ask!`](macro@crate::ask)
    /// macro call this for you. Call it yourself only to send a request with
    /// [`ActorRef::tell`](crate::ActorRef::tell) and await the answer later.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{ActorRef, Reply};
    /// enum Message {
    ///     Snapshot(Reply<Vec<u8>>),
    /// }
    ///
    /// // Send the request now, and read the answer after other work.
    /// async fn snapshot(
    ///     store: &ActorRef<Message>,
    /// ) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
    ///     let (reply, answer) = Reply::channel();
    ///     store.tell(Message::Snapshot(reply)).await?;
    ///     // ... other work ...
    ///     Ok(answer.await?)
    /// }
    /// ```
    pub fn channel() -> (Self, channel::OneshotReceiver<T>) {
        let (tx, rx) = channel::oneshot();
        (Self(tx), rx)
    }

    /// Sends the answer to the caller.
    ///
    /// # Errors
    ///
    /// Returns the value inside [`performables::Error`] if the caller no longer
    /// waits, for example because its ask timed out. Most handlers ignore this
    /// error.
    ///
    /// # Examples
    ///
    /// ```
    /// use enactor::{Actor, Context, Reply};
    ///
    /// enum Message {
    ///     Len(Reply<usize>),
    /// }
    ///
    /// struct Queue(Vec<String>);
    ///
    /// impl Actor for Queue {
    ///     type Message = Message;
    ///
    ///     async fn handle(&mut self, Message::Len(reply): Message, _ctx: &mut Context<Message>) {
    ///         // The caller can stop waiting, so a failed reply is not an error.
    ///         let _ = reply.send(self.0.len());
    ///     }
    /// }
    /// ```
    pub fn send(self, value: T) -> Result<(), performables::Error<T>> {
        self.0.send(value)
    }
}
