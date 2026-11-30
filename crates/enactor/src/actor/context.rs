// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Context passed to [`Actor::handle`](crate::Actor::handle).

use super::{ActorId, ActorRef};
use crate::inbox::{Control, Signal};
use crate::{ActorRuntime, Inbox, Message};

/// Gives a handler access to its own actor.
///
/// The runtime passes a `Context` to every call of
/// [`Actor::handle`](crate::Actor::handle). Use it to get a handle to this
/// actor, to spawn child actors on the same worker, or to stop or drain this
/// actor after the current message.
///
/// A stop or drain request takes effect only through the context that the
/// actor loop owns. A copy cannot reach that loop, so `Context` does not
/// implement `Clone`.
///
/// # Examples
///
/// ```
/// use enactor::{Actor, Context};
///
/// enum Message {
///     Work(u32),
///     Shutdown,
/// }
///
/// struct Worker;
///
/// impl Actor for Worker {
///     type Message = Message;
///
///     async fn handle(&mut self, message: Message, ctx: &mut Context<Message>) {
///         match message {
///             Message::Work(_job) => { /* ... */ }
///             // Handle what is already queued, then end.
///             Message::Shutdown => ctx.drain(),
///         }
///     }
/// }
/// ```
#[derive(Debug)]
pub struct Context<M: Message> {
    actor_ref: ActorRef<M>,
    runtime: ActorRuntime,
    control: Option<Control>,
}

impl<M: Message> Context<M> {
    /// Initializes the context for a running actor.
    pub(crate) const fn new(actor_ref: ActorRef<M>, runtime: ActorRuntime) -> Self {
        Self {
            actor_ref,
            runtime,
            control: None,
        }
    }

    /// Returns a handle to this actor.
    ///
    /// Clone the handle to give it to another actor or task, for example so
    /// that a timer task can send a message back to this actor later.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{Actor, ActorRef, Context};
    /// enum Message {
    ///     Join(ActorRef<Message>),
    ///     Welcome(ActorRef<Message>),
    /// }
    ///
    /// struct Peer {
    ///     peers: Vec<ActorRef<Message>>,
    /// }
    ///
    /// impl Actor for Peer {
    ///     type Message = Message;
    ///
    ///     async fn handle(&mut self, message: Message, ctx: &mut Context<Message>) {
    ///         match message {
    ///             // Send a handle to this actor back to the new peer.
    ///             Message::Join(peer) => {
    ///                 let _ = peer.tell(Message::Welcome(ctx.actor_ref().clone())).await;
    ///                 self.peers.push(peer);
    ///             }
    ///             Message::Welcome(peer) => self.peers.push(peer),
    ///         }
    ///     }
    /// }
    /// ```
    #[must_use]
    pub const fn actor_ref(&self) -> &ActorRef<M> {
        &self.actor_ref
    }

    /// Returns the id of this actor.
    ///
    /// The id is the same as [`ActorRef::id`] for every handle to this actor.
    #[must_use]
    pub const fn id(&self) -> ActorId {
        self.actor_ref.id()
    }

    /// Returns a runtime that spawns onto the worker of this actor.
    ///
    /// A spawn with no placement, such as [`ActorRuntime::spawn`], runs the new
    /// actor on the same worker as this actor. Other placements work as they do
    /// on any [`ActorRuntime`].
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{Actor, ActorRef, Context};
    /// # struct Child;
    /// # impl Actor for Child {
    /// #     type Message = u32;
    /// #     async fn handle(&mut self, _value: u32, _ctx: &mut Context<u32>) {}
    /// # }
    /// struct Parent {
    ///     child: Option<ActorRef<u32>>,
    /// }
    ///
    /// impl Actor for Parent {
    ///     type Message = u32;
    ///
    ///     async fn handle(&mut self, value: u32, ctx: &mut Context<u32>) {
    ///         // Start the child on first use, on the worker of the parent.
    ///         let child = self.child.get_or_insert_with(|| ctx.runtime().spawn(Child));
    ///         let _ = child.tell(value).await;
    ///     }
    /// }
    /// ```
    #[must_use]
    pub const fn runtime(&self) -> &ActorRuntime {
        &self.runtime
    }

    /// Stops this actor after the current message.
    ///
    /// This works like [`ActorRef::stop`]. Messages that are still in the
    /// mailbox are dropped. A stop wins over an earlier [`drain`](Self::drain)
    /// in the same handler call.
    pub const fn stop(&mut self) {
        self.control = Some(Control::Signal(Signal::Stop));
    }

    /// Handles every message already in the mailbox, then stops this actor.
    ///
    /// This works like [`ActorRef::drain`]. The mailbox closes after the
    /// current message, so new sends fail. A drain does not replace a
    /// [`stop`](Self::stop) that the handler already requested.
    pub fn drain(&mut self) {
        if self.control != Some(Control::Signal(Signal::Stop)) {
            self.control = Some(Control::Signal(Signal::Drain));
        }
    }

    /// Applies any pending lifecycle request to `inbox`.
    ///
    /// The return value is `true` when the actor loop should exit after the current message.
    pub(crate) fn apply(&mut self, inbox: &Inbox<M>) -> bool {
        let Some(control) = self.control.take() else {
            return false;
        };

        match control {
            Control::Signal(Signal::Stop) => {
                inbox.stop();
                true
            }
            Control::Signal(Signal::Drain) => {
                inbox.drain();
                false
            }
            Control::Command(command) => match command {},
        }
    }
}
