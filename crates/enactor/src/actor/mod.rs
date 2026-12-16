// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Actor definitions.
//!
//! An actor owns its state and processes one message at a time with exclusive
//! access to that state. Implement [`Actor`] for behavior, then spawn the value
//! with [`ActorSystem`](crate::ActorSystem).

pub use self::actor_id::ActorId;
pub use self::actor_ref::{ActorRef, TryTellError};
pub use self::context::Context;
use crate::Message;

/// Defines the messages that an actor accepts and how it handles each one.
///
/// Enactor calls [`handle`](Self::handle) once for each message, in the
/// order the mailbox received them. A handler has `&mut self`, so it changes
/// actor state without a lock. The next message waits until the current
/// handler returns, including every `.await` inside it.
///
/// # Worker threads
///
/// An actor runs on one worker for its whole life, so the actor and the
/// futures of its handlers need not be [`Send`]. The spawn method decides what
/// must be `Send`. [`ActorSystem::spawn`](crate::ActorSystem::spawn) moves a
/// ready actor to its worker, so the actor must be `Send`.
/// [`ActorSystem::spawn_with`](crate::ActorSystem::spawn_with) moves data and
/// a function to the worker, and the function creates the actor there from
/// the data. Only the data must be `Send`.
///
/// Use `spawn_with` for state that cannot move between threads, such as an
/// `Rc`, or for state that belongs to one worker, such as Arty I/O.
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
pub trait Actor: 'static {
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
    fn handle(&mut self, msg: Self::Message, ctx: &mut Context<Self::Message>) -> impl Future<Output = ()>;

    /// Prepares the actor before it handles its first message.
    ///
    /// Enactor calls this hook once, on the worker of the actor, after the
    /// actor is created and before the first message. Use `ctx` as in a
    /// handler, for example to start a timer. A [`Context::stop`] or
    /// [`Context::drain`] request from this hook takes effect before the first
    /// message.
    ///
    /// The hook cannot wait. If setup must wait, for example for I/O, send the
    /// actor a setup message from this hook with
    /// [`ActorRef::try_tell`], and wait in the handler of that message. The
    /// setup message comes after the messages that are already in the mailbox.
    ///
    /// The default implementation does nothing. If the hook panics, the actor
    /// ends with [`ActorExit::Panicked`](crate::ActorExit::Panicked) and
    /// [`on_shutdown`](Self::on_shutdown) does not run.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use enactor::{Actor, Context};
    ///
    /// enum Message {
    ///     Tick,
    /// }
    ///
    /// struct Heartbeat;
    ///
    /// impl Actor for Heartbeat {
    ///     type Message = Message;
    ///
    ///     // Start the interval before the first message arrives.
    ///     fn on_start(&mut self, ctx: &mut Context<Message>) {
    ///         ctx.start_interval(Duration::from_secs(1), || Message::Tick);
    ///     }
    ///
    ///     async fn handle(&mut self, message: Message, _ctx: &mut Context<Message>) {
    ///         match message {
    ///             Message::Tick => println!("still running"),
    ///         }
    ///     }
    /// }
    /// ```
    fn on_start(&mut self, _ctx: &mut Context<Self::Message>) {}

    /// Finishes work that the actor owns after its mailbox closes.
    ///
    /// Enactor calls this hook once, after a stop or a drain, before the
    /// actor ends. The mailbox is already closed, so new sends fail. Messages
    /// that were still in the mailbox are already dropped, and their asks fail.
    /// [`SpawnedActor::wait_for_completion`](crate::SpawnedActor::wait_for_completion)
    /// waits for this hook to return.
    ///
    /// The default implementation does nothing. The hook does not run after a
    /// panic in a handler or in [`on_start`](Self::on_start), after the Arty
    /// runtime aborts the actor task, or after a process abort.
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
    fn on_shutdown(&mut self) -> impl Future<Output = ()> {
        async {}
    }
}

mod actor_id;
mod actor_ref;
mod context;
