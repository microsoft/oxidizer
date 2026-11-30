// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Actor definitions.
//!
//! An actor owns its state and processes one message at a time with exclusive
//! access to that state. Implement [`Actor`] for behavior, then spawn the value
//! with [`ActorRuntime`](crate::ActorRuntime).

use crate::Message;

mod actor_id;
mod actor_ref;
mod context;

pub use self::actor_id::ActorId;
pub use self::actor_ref::{ActorRef, TryTellError};
pub use self::context::Context;

/// Defines the messages that an actor accepts and how it handles each one.
///
/// The runtime calls [`handle`](Self::handle) once for each message, in the
/// order the mailbox received them. A handler has `&mut self`, so it changes
/// actor state without a lock. The next message waits until the current
/// handler returns, including every `.await` inside it.
///
/// # Examples
///
/// ```
/// use enactor::{Actor, Context, Reply};
///
/// enum Message {
///     Push(String),
///     Len(Reply<usize>),
/// }
///
/// #[derive(Default)]
/// struct Log {
///     lines: Vec<String>,
/// }
///
/// impl Actor for Log {
///     type Message = Message;
///
///     async fn handle(&mut self, message: Message, _ctx: &mut Context<Message>) {
///         match message {
///             Message::Push(line) => self.lines.push(line),
///             // The caller can stop waiting, so a failed reply is not an error.
///             Message::Len(reply) => {
///                 let _ = reply.send(self.lines.len());
///             }
///         }
///     }
/// }
/// ```
pub trait Actor: Send + 'static {
    /// The message type that this actor accepts, usually an enum.
    type Message: Message;

    /// Handles one message with exclusive access to the actor state.
    ///
    /// Use `ctx` to stop or drain the actor after this message, to get a
    /// handle to this actor, or to spawn child actors. See [`Context`].
    ///
    /// If the handler panics, the actor ends with
    /// [`ActorExit::Panicked`](crate::ActorExit::Panicked) and
    /// [`on_shutdown`](Self::on_shutdown) does not run.
    fn handle(&mut self, msg: Self::Message, ctx: &mut Context<Self::Message>) -> impl Future<Output = ()> + Send;

    /// Finishes work that the actor owns after its mailbox closes.
    ///
    /// The runtime calls this hook once, after a stop or a drain, before the
    /// actor ends. The mailbox is already closed, so new sends fail. Messages
    /// that were still in the mailbox are already dropped, and their asks fail.
    /// [`ActorWithPlacement::wait_for_completion`](crate::ActorWithPlacement::wait_for_completion)
    /// waits for this hook to return.
    ///
    /// The default implementation does nothing. The hook does not run after a
    /// handler panic, after the runtime aborts the actor task, or after a
    /// process abort.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::mpsc::Sender;
    ///
    /// use enactor::{Actor, Context};
    ///
    /// struct Batcher {
    ///     pending: Vec<u32>,
    ///     sink: Sender<Vec<u32>>,
    /// }
    ///
    /// impl Actor for Batcher {
    ///     type Message = u32;
    ///
    ///     async fn handle(&mut self, value: u32, _ctx: &mut Context<u32>) {
    ///         self.pending.push(value);
    ///     }
    ///
    ///     // Send the last partial batch before the actor ends.
    ///     async fn on_shutdown(&mut self) {
    ///         let batch = std::mem::take(&mut self.pending);
    ///         if !batch.is_empty() {
    ///             // A closed sink means that nobody reads the batch.
    ///             let _ = self.sink.send(batch);
    ///         }
    ///     }
    /// }
    /// ```
    fn on_shutdown(&mut self) -> impl Future<Output = ()> + Send {
        async {}
    }
}
