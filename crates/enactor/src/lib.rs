// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc(html_logo_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/enactor/logo.png")]
#![doc(html_favicon_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/enactor/favicon.ico")]

//! Typed actors for the [Arty](arty) thread-per-core runtime.
//!
//! An actor is a task that owns its state and handles one message at a time.
//! Other code changes that state only by sending the actor a message, so the
//! state needs no lock.
//!
//! # Quick start
//!
//! Define a message enum and an actor, spawn the actor, then send it work.
//!
//! ```
//! use enactor::{Actor, ActorRef, ActorSystem, Context, Reply};
//!
//! enum Message {
//!     Add(u64),
//!     Total(Reply<u64>),
//! }
//!
//! struct Counter {
//!     total: u64,
//! }
//!
//! impl Actor for Counter {
//!     type Message = Message;
//!
//!     async fn handle(&mut self, message: Message, _ctx: &mut Context<Message>) {
//!         match message {
//!             Message::Add(value) => self.total += value,
//!             // The caller can stop waiting, so a failed reply is not an error.
//!             Message::Total(reply) => {
//!                 let _ = reply.send(self.total);
//!             }
//!         }
//!     }
//! }
//!
//! #[arty::main]
//! async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
//!     let system = ActorSystem::new(&cx);
//!     let counter: ActorRef<Message> = system.spawn(Counter { total: 0 });
//!
//!     counter.tell(Message::Add(2)).await?;
//!     counter.tell(Message::Add(3)).await?;
//!     assert_eq!(counter.ask(Message::Total).await?, 5);
//!
//!     counter.stop().await?;
//!     Ok(())
//! }
//! ```
//!
//! # Purpose
//!
//! Arty runs each task on one worker thread for the whole life of the task.
//! Enactor runs each actor as one Arty task. This crate adds the parts that a
//! plain task and a channel do not give you:
//!
//! - A typed mailbox with a fixed capacity, so a slow actor slows its senders.
//! - Request and reply ("ask") without a hand-made reply channel.
//! - Stop and drain requests that do not wait behind a full mailbox.
//! - Timers that send messages to their own actor and end with it.
//! - A report of how each actor started and ended, which a supervisor actor
//!   can receive.
//!
//! # Overview
//!
//! ## Core types
//!
//! - [`Actor`] defines the message type and the handler of an actor.
//! - [`ActorSystem`] spawns actors onto Arty workers.
//! - [`ActorRef`] sends messages and stop or drain requests to one actor.
//!   Clones of a handle share the same mailbox.
//! - [`SpawnedActor`] is the handle that a builder spawn returns. It also
//!   knows the worker thread of the actor and can wait for the actor to end.
//! - [`ActorBuilder`] sets the worker thread, the mailbox capacity, an extra
//!   message stream, or a supervisor before a spawn.
//! - [`Context`] gives a handler its own handle, its [`ActorId`], the actor
//!   system for child actors, timers, and stop and drain requests.
//! - [`TimerHandle`] cancels a timer.
//! - [`Reply`] sends one answer back to an ask.
//! - [`Inbox`] is the receive interface of a receive-loop actor. It reads the
//!   mailbox, the timers, and the stream of the actor.
//! - [`ActorExit`] tells how an actor ended.
//! - [`ActorEvent`] is a start or end event that an actor sends to its
//!   supervisor.
//!
//! ## Errors
//!
//! - [`TellError`]: the mailbox is closed, so the actor did not get the message.
//! - [`TryTellError`]: a send that does not wait found the mailbox full or
//!   closed. It gives the message back.
//! - [`AskError`]: an ask failed. Its methods tell you why.
//! - [`CompletionTimeoutError`]: the actor did not end before a deadline.
//! - [`RecvError`]: an [`Inbox`] has no message to give.
//!
//! # Messages
//!
//! One enum usually holds every message that an actor accepts. A variant that
//! needs no answer carries only its data. A variant that needs an answer ends
//! with a [`Reply<T>`](Reply) field, and the handler sends the answer through it.
//!
//! | To do this | Use |
//! | --- | --- |
//! | Send and wait for mailbox space | [`ActorRef::tell`] or [`tell!`](macro@tell) |
//! | Send and get the message back if the mailbox is closed | [`ActorRef::tell_owned`] |
//! | Send only if the mailbox has space now | [`ActorRef::try_tell`] |
//! | Ask with a variant that has only a `Reply`, or with a closure | [`ActorRef::ask`] |
//! | Ask with a variant that has one more field | [`ActorRef::ask_with`] |
//! | Ask with a variant that has more fields | [`ask!`](macro@ask) |
//! | Ask with a deadline | [`ActorRef::ask_timeout`], [`ActorRef::ask_with_timeout`], or [`ask_timeout!`](macro@ask_timeout) |
//!
//! One deadline covers the wait for mailbox space and the wait for the answer.
//! A timeout does not cancel a request that the mailbox already took, so the
//! actor can still handle it. If it does, [`Reply::send`] returns the answer
//! in its error.
//!
//! # Mailbox and control queue
//!
//! Each actor has two queues. Messages go into a mailbox with a fixed capacity.
//! When the mailbox is full, [`ActorRef::tell`] waits for space. Stop and drain
//! requests go into a separate control queue with no limit. The actor reads the
//! control queue before it takes the next message, so a full mailbox does not
//! delay a stop.
//!
//! A mailbox holds 64 messages unless you change it. It allocates room for
//! messages only as they queue up, and it keeps that room after it empties.
//! [`ActorSystem::with_capacity`] sets the capacity for every later spawn
//! from that system. [`ActorBuilder::capacity`] sets it for one spawn.
//!
//! The mailbox and the control queue are channels from `performables`. To
//! record their activity as Seismograph telemetry, turn on the `seismograph`
//! feature of `performables` in your own `Cargo.toml`. Enactor has no feature
//! of its own for this.
//!
//! # Timers
//!
//! [`Context::start_timer`] sends the actor a message once, after a delay.
//! [`Context::start_interval`] sends the actor a new message every period.
//! Each period starts when the actor next waits for a message after it gets
//! the previous timer message. A slow handler therefore delays the next timer
//! message, and timer messages do not pile up. The clock of the Arty runtime
//! measures the time. A delay or a period of less than 1 millisecond counts as
//! 1 millisecond.
//!
//! A timer message does not use mailbox space. The actor gets it after stop
//! and drain requests and before mailbox messages. After a timer message, a
//! mailbox message that waits goes first, so timers cannot keep the mailbox
//! waiting. After a stop or drain
//! request, timers give no more messages. Every timer ends when its actor ends.
//! To end a timer earlier, call [`TimerHandle::cancel`].
//!
//! # Worker threads
//!
//! [`ActorSystem::spawn`] runs the actor on the worker that the system is bound
//! to: the worker of the task context that it came from. [`ActorSystem::bind`]
//! binds a system to the worker of another task.
//! [`ActorBuilder::thread`] puts an actor on another worker of the same Arty
//! runtime. Pass it the [`SpawnedActor::thread`] of another actor, so the two
//! can trade messages without a cross-thread wake-up, or a worker from Arty's
//! [`RuntimeControl::workers`](arty::runtime::RuntimeControl::workers) to
//! spread actors over the workers.
//!
//! In a handler, call `ctx.system().spawn(child)` to run a child actor on the
//! same worker as its parent. See [`Context::system`].
//!
//! Arty records the source location of each `spawn`, `spawn_from`, or
//! `spawn_with` call for the actor task, including calls through a builder or
//! to another worker.
//! The debug output of [`TaskSpawn`](arty::runtime::hook::TaskSpawn) shows the
//! spawn call site, not an internal Enactor line.
//! Wrappers around these methods must use `#[track_caller]` to preserve their caller's location.
//!
//! [`ActorSystem::spawn`] moves the actor value to its worker as it is, so the
//! actor must be `Send`. Enactor relocates only its own context. To create
//! the actor on its worker, use [`ActorSystem::spawn_from`] or
//! [`ActorBuilder::spawn_from`]. They run a closure on that worker, inside the
//! actor task, and pass it the Arty task context of that worker. The actor
//! need not be `Send`. Use them for state that cannot move between threads,
//! such as an `Rc`, or for state that belongs to one worker, such as Arty I/O:
//!
//! ```
//! use arty::task::Context as TaskContext;
//! use enactor::{Actor, ActorSystem, Context};
//!
//! /// State that must be created on the worker that uses it.
//! struct Socket;
//!
//! impl Socket {
//!     fn open(_cx: &TaskContext) -> Self {
//!         Self
//!     }
//! }
//!
//! struct Client(Socket);
//!
//! impl Actor for Client {
//!     type Message = u32;
//!
//!     async fn handle(&mut self, _request: u32, _ctx: &mut Context<u32>) {}
//! }
//!
//! #[arty::main]
//! async fn main(cx: TaskContext) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
//!     let worker = cx
//!         .control()
//!         .workers()
//!         .last()
//!         .expect("an Arty runtime has at least one worker");
//!     // The closure runs on `worker` and gets the task context of that worker.
//!     let client = ActorSystem::new(&cx)
//!         .builder()
//!         .thread(worker)
//!         .spawn_from(|cx| Client(Socket::open(cx)));
//!     client.tell(1).await?;
//!     Ok(())
//! }
//! ```
//!
//! # Lifecycle and supervision
//!
//! Before its first message, an actor runs [`Actor::on_start`] on its worker.
//! The hook can start timers, or it can stop or drain the actor before any
//! message.
//!
//! An actor ends in one of these ways:
//!
//! - [`ActorRef::stop`] or [`Context::stop`] ends it after the current
//!   message. Messages still in the mailbox are dropped.
//! - [`ActorRef::drain`] or [`Context::drain`] closes the mailbox, lets the
//!   actor handle every message already in it, then ends it.
//! - The actor panics: in a handler, in `on_start`, or in the closure of
//!   `spawn_from`.
//! - The Arty runtime shuts down.
//!
//! After a stop or a drain, the actor runs [`Actor::on_shutdown`] to finish
//! work that it owns. A stop or drain request returns before the actor ends.
//! To wait for the end, use [`SpawnedActor::wait_for_completion`] or
//! [`SpawnedActor::exit`].
//!
//! [`ActorSystem::monitor`] sends the [`ActorExit`] of one actor to another
//! actor as a message. A supervisor actor uses it to start a new actor after a
//! panic.
//! The monitor task records the source location of the `monitor` call.
//!
//! [`ActorBuilder::supervisor`] sets a supervisor before the spawn. The new
//! actor then sends it an [`ActorEvent`] when it starts and when it ends.
//! `Started` comes after `on_start` and before the first message. `Ended`
//! carries the same [`ActorExit`] that `monitor` sends. Use `monitor` for an
//! actor that already runs, and `supervisor` to also learn when an actor
//! starts. The task that sends `Ended` records the source location of the
//! spawn call.
//!
//! # Waits that never end
//!
//! An actor handles one message at a time, and it reads stop and drain requests
//! only between two messages. A handler that waits for work that only its own
//! actor can do therefore waits forever, and a stop does not end the wait. These
//! handlers never finish:
//!
//! - A handler that asks its own actor through [`Context::actor_ref`].
//! - A handler that tells its own actor while its own mailbox is full.
//! - Two handlers of two actors that tell each other while both mailboxes are
//!   full.
//! - A handler that spawns an actor with its own actor as supervisor, then
//!   waits for the new actor while its own mailbox is full. The new actor
//!   handles no message before its `Started` event finds mailbox space.
//!
//! To send to your own actor, use [`ActorRef::try_tell`], or a timer from
//! [`Context::start_timer`], which needs no mailbox space. Between two actors
//! that send to each other, let at least one of them use `try_tell`.
//!
//! # Receive loops
//!
//! An actor can also be an async closure that reads its own [`Inbox`]. Spawn
//! it with [`ActorSystem::spawn_with`] or [`ActorBuilder::spawn_with`]. A
//! protocol with several steps then reads as straight-line code. The closure
//! can keep worker-local state, such as an `Rc`, across an `.await`. The actor
//! ends when the closure returns.
//!
//! ```
//! use enactor::{ActorRef, ActorSystem, Context, Inbox};
//!
//! #[arty::main]
//! async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
//!     let system = ActorSystem::new(&cx);
//!     let (sum_tx, sum_rx) = oneshot::channel();
//!
//!     // This actor adds the first three numbers it gets, then ends.
//!     let adder: ActorRef<u32> =
//!         system.spawn_with(async move |inbox: &mut Inbox<u32>, _ctx: &Context<u32>| {
//!             let mut sum = 0;
//!             for _ in 0..3 {
//!                 let Ok(value) = inbox.recv().await else {
//!                     return;
//!                 };
//!                 sum += value;
//!             }
//!             let _ = sum_tx.send(sum);
//!         });
//!
//!     for value in [1, 2, 3] {
//!         adder.tell(value).await?;
//!     }
//!     assert_eq!(sum_rx.await?, 6);
//!     Ok(())
//! }
//! ```
//!
//! # Testing
//!
//! Run actor tests with `#[arty::test]`, which gives the test an Arty task
//! context for [`ActorSystem::new`]. Methods that take a deadline also take a
//! [`Clock`](tick::Clock). In tests, pass a clock from the
//! [`ClockControl`](https://docs.rs/tick/latest/tick/struct.ClockControl.html)
//! type of `tick` (feature `test-util`) to move time forward without a real wait.
//!
//! Timers use the clock of the Arty runtime. If an `#[arty::test]` function
//! takes a `ClockControl` as its second parameter, the Arty runtime uses that
//! clock, and the test moves timers forward with `ClockControl::advance`.
//!
//! # Examples
//!
//! - [`enactor_ping_pong`](https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_ping_pong.rs)
//!   asks one actor for an answer, then drains it.
//! - [`enactor_counter`](https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_counter.rs)
//!   changes actor state with tells, then reads the state back.
//! - [`enactor_worker_pool`](https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_worker_pool.rs)
//!   uses a router actor that sends each request to the next of two worker actors.
//! - [`enactor_supervisor`](https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_supervisor.rs)
//!   starts a new worker actor after the old one panics.
//! - [`enactor_handshake`](https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_handshake.rs)
//!   runs a protocol with two steps as a receive loop.

extern crate self as enactor;

mod actor;
mod error;
mod exit;
mod inbox;
mod macros;
mod message;
mod reply;
mod spawn;
mod supervisor;
mod system;
mod timer;

#[doc(inline)]
pub use actor::{Actor, ActorId, ActorRef, Context, TryTellError};
pub use error::{AskError, CompletionTimeoutError, RecvError, TellError};
pub use exit::{ActorEvent, ActorExit};
pub use inbox::Inbox;
#[doc(inline)]
pub use message::Message;
#[doc(inline)]
pub use reply::Reply;
pub use spawn::{ActorBuilder, NoStream, SpawnedActor, WithStream};
pub use system::ActorSystem;
pub use timer::TimerHandle;
