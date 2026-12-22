// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Context passed to [`Actor::handle`](crate::Actor::handle) and
//! [`Actor::on_start`](crate::Actor::on_start).

use std::fmt;
use std::sync::OnceLock;
use std::time::Duration;

use crate::inbox::{Inbox, Signal};
use crate::timer::TimerStarter;
use crate::{ActorId, ActorRef, ActorSystem, Message, TimerHandle};

/// The shortest delay of a timer. A shorter delay or period counts as this one.
///
/// It is the resolution of the timers in `tick`. A timer with this delay is
/// never due at once. So when a handler starts the same timer again from each
/// of its messages, the actor still reads its mailbox between two of them.
const MIN_DELAY: Duration = Duration::from_millis(1);

/// Gives a handler access to its own actor.
///
/// Enactor passes a `Context` to every call of
/// [`Actor::handle`](crate::Actor::handle), and to
/// [`Actor::on_start`](crate::Actor::on_start). Use it to get a handle to this
/// actor, to spawn child actors on the same worker, to start timers, or to
/// stop or drain this actor after the current message.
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
pub struct Context<M: Message> {
    actor_ref: ActorRef<M>,
    system: ActorSystem,
    timers: OnceLock<TimerStarter<M>>,
    control: Option<Signal>,
}

/// Prints the id of the actor, so the message type needs no `Debug` impl.
impl<M: Message> fmt::Debug for Context<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Context").field("id", &self.id()).finish_non_exhaustive()
    }
}

impl<M: Message> Context<M> {
    /// Initializes the context for a running actor.
    pub(crate) const fn new(actor_ref: ActorRef<M>, system: ActorSystem) -> Self {
        Self {
            actor_ref,
            system,
            timers: OnceLock::new(),
            control: None,
        }
    }

    /// Returns a handle to this actor.
    ///
    /// Clone the handle to give it to another actor or task, for example so
    /// that another actor can send messages back to this actor.
    ///
    /// Do not ask this actor through the handle from its own handler. The
    /// handler then waits for an answer that only it can give, and never ends.
    /// If the mailbox is full, an awaited tell to this actor also never ends,
    /// because the actor frees mailbox space only after this handler returns.
    /// To send to this actor without a wait, use [`ActorRef::try_tell`]. The
    /// [crate docs](crate#waits-that-never-end) explain why.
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
    ///             // Send a handle to this actor back to the new peer. Two peers
    ///             // that join each other at once can both have full mailboxes,
    ///             // so a waiting `tell` could wait forever. `try_tell` does not wait.
    ///             Message::Join(peer) => {
    ///                 let _ = peer.try_tell(Message::Welcome(ctx.actor_ref().clone()));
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
    ///
    /// # Examples
    ///
    /// ```
    /// use enactor::{Actor, Context};
    ///
    /// struct Worker;
    ///
    /// impl Actor for Worker {
    ///     type Message = u32;
    ///
    ///     async fn handle(&mut self, job: u32, ctx: &mut Context<u32>) {
    ///         println!("actor {} handles job {job}", ctx.id());
    ///     }
    /// }
    /// ```
    #[must_use]
    pub const fn id(&self) -> ActorId {
        self.actor_ref.id()
    }

    /// Returns the actor system, bound to the worker of this actor.
    ///
    /// A spawn that sets no thread, such as [`ActorSystem::spawn`], runs the
    /// new actor on the same worker as this actor. A spawn that sets a thread
    /// works as it does on any [`ActorSystem`].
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
    ///         let child = self.child.get_or_insert_with(|| ctx.system().spawn(Child));
    ///         let _ = child.tell(value).await;
    ///     }
    /// }
    /// ```
    #[must_use]
    pub const fn system(&self) -> &ActorSystem {
        &self.system
    }

    /// Sends `message` to this actor once, after `delay`.
    ///
    /// The delay starts when the actor next waits for a message, after the
    /// current handler or [`Actor::on_start`](crate::Actor::on_start) returns.
    /// The clock of the Arty runtime measures the delay. A delay of less than
    /// 1 millisecond counts as 1 millisecond.
    ///
    /// A timer message does not use mailbox space. The actor gets it before
    /// any message in the mailbox, but after a stop or drain request. After a
    /// timer message, a mailbox message that waits goes first, so timers cannot
    /// keep the mailbox waiting. After a stop or drain request, timers give no
    /// more messages. Use the returned
    /// [`TimerHandle`] to cancel the timer.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use enactor::{Actor, Context, TimerHandle};
    ///
    /// enum Message {
    ///     Start,
    ///     Done,
    ///     TimedOut,
    /// }
    ///
    /// struct Job {
    ///     deadline: Option<TimerHandle>,
    /// }
    ///
    /// impl Actor for Job {
    ///     type Message = Message;
    ///
    ///     async fn handle(&mut self, message: Message, ctx: &mut Context<Message>) {
    ///         match message {
    ///             // Give the job 30 seconds to finish. A dropped handle does
    ///             // not stop its timer, so cancel the old deadline first.
    ///             Message::Start => {
    ///                 if let Some(deadline) = self.deadline.take() {
    ///                     deadline.cancel();
    ///                 }
    ///                 self.deadline =
    ///                     Some(ctx.start_timer(Duration::from_secs(30), Message::TimedOut));
    ///             }
    ///             Message::Done => {
    ///                 if let Some(deadline) = self.deadline.take() {
    ///                     deadline.cancel();
    ///                 }
    ///             }
    ///             Message::TimedOut => ctx.stop(),
    ///         }
    ///     }
    /// }
    /// ```
    pub fn start_timer(&self, delay: Duration, message: M) -> TimerHandle {
        self.timers.get_or_init(TimerStarter::new).start_once(delay.max(MIN_DELAY), message)
    }

    /// Sends this actor a message from `make_message` every `period`.
    ///
    /// Each period starts when the actor next waits for a message after it
    /// gets the previous timer message. A slow handler therefore delays the
    /// next timer message, and timer messages do not pile up. A period of less
    /// than 1 millisecond counts as 1 millisecond. In every other way, the
    /// timer works like [`start_timer`](Self::start_timer).
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use enactor::{Actor, Context, TimerHandle};
    ///
    /// enum Message {
    ///     Push(String),
    ///     Flush,
    /// }
    ///
    /// struct Batcher {
    ///     lines: Vec<String>,
    ///     flush: Option<TimerHandle>,
    /// }
    ///
    /// impl Actor for Batcher {
    ///     type Message = Message;
    ///
    ///     async fn handle(&mut self, message: Message, ctx: &mut Context<Message>) {
    ///         match message {
    ///             Message::Push(line) => {
    ///                 // Start to flush every second when the first line arrives.
    ///                 if self.flush.is_none() {
    ///                     self.flush =
    ///                         Some(ctx.start_interval(Duration::from_secs(1), || Message::Flush));
    ///                 }
    ///                 self.lines.push(line);
    ///             }
    ///             Message::Flush => {
    ///                 println!("flushing {} lines", self.lines.len());
    ///                 self.lines.clear();
    ///             }
    ///         }
    ///     }
    /// }
    /// ```
    pub fn start_interval<F>(&self, period: Duration, make_message: F) -> TimerHandle
    where
        F: FnMut() -> M + Send + 'static,
    {
        self.timers
            .get_or_init(TimerStarter::new)
            .start_every(period.max(MIN_DELAY), make_message)
    }

    /// Stops this actor after the current message.
    ///
    /// This works like [`ActorRef::stop`]. Messages that are still in the
    /// mailbox are dropped. A stop wins over an earlier [`drain`](Self::drain)
    /// in the same handler call. From [`Actor::on_start`](crate::Actor::on_start),
    /// the actor stops before its first message.
    ///
    /// # Examples
    ///
    /// ```
    /// use enactor::{Actor, Context};
    ///
    /// /// Handles a fixed number of jobs, then stops.
    /// struct Limited {
    ///     left: u32,
    /// }
    ///
    /// impl Actor for Limited {
    ///     type Message = String;
    ///
    ///     async fn handle(&mut self, job: String, ctx: &mut Context<String>) {
    ///         println!("job {job}");
    ///         self.left -= 1;
    ///         if self.left == 0 {
    ///             ctx.stop();
    ///         }
    ///     }
    /// }
    /// ```
    pub const fn stop(&mut self) {
        self.control = Some(Signal::Stop);
    }

    /// Handles every message already in the mailbox, then stops this actor.
    ///
    /// This works like [`ActorRef::drain`]. The mailbox closes after the
    /// current message, so new sends fail. A drain does not replace a
    /// [`stop`](Self::stop) that the handler already requested. From
    /// [`Actor::on_start`](crate::Actor::on_start), the mailbox closes before
    /// the first message.
    ///
    /// # Examples
    ///
    /// ```
    /// use enactor::{Actor, Context};
    ///
    /// enum Message {
    ///     Job(u32),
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
    ///             Message::Job(job) => println!("job {job}"),
    ///             // Finish the jobs that are already queued, then stop.
    ///             Message::Shutdown => ctx.drain(),
    ///         }
    ///     }
    /// }
    /// ```
    pub fn drain(&mut self) {
        if self.control != Some(Signal::Stop) {
            self.control = Some(Signal::Drain);
        }
    }

    /// Gives the inbox its timer queues on first use and applies any lifecycle request.
    ///
    /// After a stop, the next receive from `inbox` returns `None`, so the actor loop ends.
    pub(crate) fn apply(&mut self, inbox: &mut Inbox<M>) {
        if let Some(starter) = self.timers.get_mut()
            && let Some(timers) = starter.take_timers(self.system.clock())
        {
            inbox.set_timers(timers);
        }
        if let Some(signal) = self.control.take() {
            inbox.request(signal);
        }
    }
}
