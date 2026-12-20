// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc(html_logo_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/enactor/logo.png")]
#![doc(html_favicon_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/enactor/favicon.ico")]

//! Actors for the [Arty](arty) thread-per-core runtime.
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
//! Enactor runs each actor as one Arty task, and it adds what a plain task and
//! a channel do not give you:
//!
//! - Request and reply ("ask") without a hand-made reply channel.
//! - Stop and drain requests that do not wait behind a full mailbox.
//! - Timers that send messages to their own actor and end with it.
//! - Events that tell a supervisor actor when an actor starts and how it ends.
//!
//! # Overview
//!
//! ## Core types
//!
//! - [`Actor`] defines the message type and the handler of an actor.
//! - [`ActorSystem`] spawns actors onto Arty workers.
//! - [`ActorRef`] sends messages and stop or drain requests to one actor.
//!   Clones of a handle share the same mailbox.
//! - [`SpawnedActor`] is the handle that a spawn through a builder returns.
//!   It has the same send methods as [`ActorRef`]. It also knows which worker
//!   thread runs the actor, and it can wait for the actor to end.
//! - [`ActorBuilder`] sets the worker thread, the mailbox capacity, an extra
//!   message stream, or a supervisor before a spawn.
//! - [`Context`] gives a handler its own handle, its [`ActorId`], the actor
//!   system for child actors, timers, and stop and drain requests.
//! - [`TimerHandle`] cancels a timer.
//! - [`Reply`] sends one answer back to an ask.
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
//! actor can still handle it. In that case, [`Reply::send`] returns the answer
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
//! A busy actor does not keep its worker to itself. Between two messages, it
//! lets the other tasks on its worker run from time to time, even when its
//! next message is ready.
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
//! Each period starts when the actor finishes the handler for the previous
//! timer message and waits for its next message. So a slow handler delays the
//! next timer message, and timer messages do not pile up. Timers use the clock
//! of the Arty runtime. A delay or a period of less than 1 millisecond counts
//! as 1 millisecond.
//!
//! A timer message does not use mailbox space. The actor gets timer messages
//! after stop and drain requests and before mailbox messages. After each timer
//! message, a waiting mailbox message goes next, so timers cannot hold up the
//! mailbox. Once the actor gets a stop or drain request, its timers send no
//! more messages. Every timer ends when its actor ends. To end a timer
//! earlier, call [`TimerHandle::cancel`].
//!
//! # Worker threads
//!
//! Each actor system is bound to one worker, the worker of the task context
//! that you create it with. [`ActorSystem::spawn`] runs the actor on that
//! worker. [`ActorSystem::bind`] returns a system with the same settings,
//! bound to the worker of another task.
//!
//! To put an actor on another worker of the same Arty runtime, call
//! [`ActorBuilder::thread`]. Pass it the [`SpawnedActor::thread`] of another
//! actor to put the two actors on one worker, so that they trade messages
//! without a cross-thread wake-up. To spread actors over the workers, pass a
//! worker from Arty's
//! [`RuntimeControl::workers`](arty::runtime::RuntimeControl::workers)
//! instead.
//!
//! After [`ActorBuilder::thread`], the builder has `spawn_with` but no `spawn`
//! method, even if you pick the worker that the system is bound to. The next
//! section tells why.
//!
//! In a handler, call `ctx.system().spawn(child)` to run a child actor on the
//! same worker as its parent. See [`Context::system`].
//!
//! # Create the actor on its worker
//!
//! [`ActorSystem::spawn`] moves the actor value to its worker as it is, so the
//! actor must be `Send`. Arty does not relocate the actor. To relocate a
//! value, Arty calls its
//! [`ThreadAware::relocate`](thread_aware::ThreadAware::relocate) method on the
//! new worker. The value can then switch to state that belongs to that worker.
//! Enactor relocates only its own context.
//!
//! To create the actor on its worker instead, use [`ActorSystem::spawn_with`]
//! or [`ActorBuilder::spawn_with`]. Both take some data and a plain function,
//! `make`. `make` runs inside the actor task, on the worker of the actor, and
//! builds the actor from the data. So the actor does not need to be `Send`.
//! Use `spawn_with` for state that cannot move between threads, such as an
//! `Rc`, or for state that belongs to one worker, such as Arty I/O.
//!
//! When the actor goes to another worker, Arty relocates the data to that
//! worker before `make` runs. Arty does the same for the data of
//! [`Scheduler::spawn_at`](arty::task::Scheduler::spawn_at). `make` is a
//! function, not a closure, so it cannot capture state. A closure can capture
//! state that Arty does not relocate. With data and a function, everything
//! that reaches the other worker travels in the data, and Arty relocates all
//! of it. To use the state of the worker in `make`, put a clone of the Arty
//! task context or of an [`ActorSystem`] in the data:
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
//!     // Arty relocates the task context to `worker`, and `make` runs there.
//!     let client = ActorSystem::new(&cx)
//!         .builder()
//!         .thread(worker)
//!         .spawn_with(cx.clone(), |cx| Client(Socket::open(&cx)));
//!     client.tell(1).await?;
//!     Ok(())
//! }
//! ```
//!
//! An [`ActorRef`] can go in the data as it is. Its channels work from any
//! thread, so relocation leaves it unchanged, and the new actor can send
//! messages to that actor.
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
//! - The actor panics: in a handler, in `on_start`, or in the `make` function
//!   of `spawn_with`.
//! - The Arty runtime shuts down.
//!
//! After a stop or a drain, the actor runs [`Actor::on_shutdown`] to finish
//! work that it owns. A stop or drain request returns before the actor ends.
//! To wait for the end, use [`SpawnedActor::wait_for_completion`] or
//! [`SpawnedActor::exit`].
//!
//! [`ActorSystem::monitor`] sends the [`ActorExit`] of one actor to another
//! actor as a message. A supervisor actor can use it to start a new actor
//! after a panic.
//!
//! [`ActorBuilder::supervisor`] sets a supervisor before the spawn. The new
//! actor then sends the supervisor an [`ActorEvent`] when it starts and when
//! it ends. `Started` comes after `on_start` and before the first message.
//! `Ended` carries the same [`ActorExit`] that `monitor` sends. Use `monitor`
//! for an actor that already runs, and `supervisor` to also learn when an
//! actor starts.
//!
//! # Avoid deadlocks
//!
//! A deadlock is a wait that can never end. An actor handles one message at a
//! time, and it reads stop and drain requests only between messages. So if a
//! handler waits for work that only its own actor can do, the handler never
//! finishes. A stop request cannot end that wait either. These handlers
//! deadlock:
//!
//! - A handler that asks its own actor through [`Context::actor_ref`].
//! - A handler that tells its own actor while its own mailbox is full.
//! - The handlers of two actors that tell each other while both mailboxes are
//!   full.
//! - A handler that spawns an actor with its own actor as supervisor, then
//!   waits for the new actor while its own mailbox is full. The new actor
//!   handles no message until its `Started` event finds space in that mailbox.
//!
//! To send a message to your own actor, use [`ActorRef::try_tell`], or a timer
//! from [`Context::start_timer`], which needs no mailbox space. If two actors
//! send to each other, let at least one of them use `try_tell`.
//!
//! # Spawn locations in debug output
//!
//! For each actor task, Arty records the source location of the `spawn` or
//! `spawn_with` call, including calls through a builder or to another worker.
//! So the debug output of [`TaskSpawn`](arty::runtime::hook::TaskSpawn) shows
//! your call site, not a line inside Enactor. The task that
//! [`ActorSystem::monitor`] starts records the location of the `monitor` call.
//! The task that sends `Ended` to a supervisor records the location of the
//! spawn call. Wrappers around these methods must use `#[track_caller]` to
//! keep the location of their caller.
//!
//! # Performance
//!
//! Each actor is one Arty task. These are the costs to know about:
//!
//! - A send to an actor on the same worker wakes no other thread. A send to an
//!   actor on another worker wakes that worker. Put actors that trade many
//!   messages on one worker with [`ActorBuilder::thread`].
//! - Each ask creates a one-shot channel for its answer, which costs one
//!   allocation. A tell creates nothing.
//! - A mailbox allocates room for messages only as they queue up, and it keeps
//!   that room after it empties. A large capacity costs memory only after a
//!   burst of messages fills it.
//! - Timers run inside the actor task. A new timer adds one entry to a map
//!   that is ordered by deadline. It does not start a task.
//! - [`ActorSystem::monitor`] starts one task for each call, and
//!   [`ActorBuilder::supervisor`] starts one task for each supervised actor.
//!   Each of these tasks waits for the actor to end, then sends one message.
//! - [`ActorRef::try_tell`] never waits. [`ActorRef::tell`] waits while the
//!   mailbox is full, so a fast sender slows to the pace of the actor.
//!
//! The `enactor_overhead` benchmark measures an ask round trip through an
//! actor. It compares the result with the same round trip through a plain Arty
//! task that uses the same channels. The difference is the cost of the actor
//! layer. Run it with `cargo bench -p enactor --bench enactor_overhead`.
//!
//! # Testing
//!
//! Run actor tests with `#[arty::test]`, which gives the test an Arty task
//! context for [`ActorSystem::new`]. Methods that take a deadline also take a
//! [`Clock`](tick::Clock). In tests, get that clock from a `tick`
//! [`ClockControl`](https://docs.rs/tick/latest/tick/struct.ClockControl.html)
//! (feature `test-util`), and move time forward without a real wait.
//!
//! Timers use the clock of the Arty runtime instead. If an `#[arty::test]`
//! function takes a `ClockControl` as its second parameter, the Arty runtime
//! uses that clock, and the test moves timers forward with
//! `ClockControl::advance`.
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
//!
//! # Further reading
//!
//! - The [design notes](https://github.com/microsoft/oxidizer/blob/main/crates/enactor/docs/design.md)
//!   explain why Enactor works the way it does.
//! - The [comparison](https://github.com/microsoft/oxidizer/blob/main/crates/enactor/docs/comparison.md)
//!   sets Enactor next to actix, kameo, ractor, and compio-actor, fact by fact.
//! - The [implementation guide](https://github.com/microsoft/oxidizer/blob/main/crates/enactor/docs/implementation.md)
//!   is for maintainers. It names the internal choices that keep the
//!   guarantees on this page.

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
pub use error::{AskError, CompletionTimeoutError, TellError};
pub use exit::{ActorEvent, ActorExit};
#[doc(inline)]
pub use message::Message;
#[doc(inline)]
pub use reply::Reply;
pub use spawn::{ActorBuilder, NoStream, NoThread, SpawnedActor, WithStream, WithThread};
pub use system::ActorSystem;
pub use timer::TimerHandle;
