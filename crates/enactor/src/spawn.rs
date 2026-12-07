// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Builder for actor spawn options.

use std::any::type_name;
use std::fmt;
use std::num::NonZeroUsize;
use std::time::Duration;

use arty::core::Thread;
use arty::task::{Context as TaskContext, JoinError, JoinHandle};
use futures::future::{Either, Map, Shared, select};
use futures::{FutureExt, Stream};
use thread_aware::Unaware;
use tick::Clock;

use crate::exit::LoopExit;
use crate::inbox::MessageStream;
use crate::supervisor::Supervisor;
use crate::system::Dispatched;
use crate::{
    Actor, ActorEvent, ActorExit, ActorId, ActorRef, ActorSystem, AskError, CompletionTimeoutError, Context, Inbox, Message, Reply,
    TellError, TryTellError,
};

/// Sets spawn options for one actor.
///
/// Get a builder from [`ActorSystem::builder`]. Set the options you need,
/// then call `spawn` or `spawn_from` for an [`Actor`], or `spawn_with` for a
/// receive loop. Each spawn returns a [`SpawnedActor`].
///
/// | Option | Default |
/// | --- | --- |
/// | [`thread`](Self::thread) | The worker that the system is bound to |
/// | [`capacity`](Self::capacity) | [`ActorSystem::capacity`] |
/// | [`stream`](Self::stream) | No stream |
/// | [`supervisor`](Self::supervisor) | No supervisor |
///
/// # Examples
///
/// ```
/// use std::num::NonZeroUsize;
///
/// use enactor::{Actor, ActorSystem, Context};
///
/// struct Indexer;
///
/// impl Actor for Indexer {
///     type Message = String;
///
///     async fn handle(&mut self, _document: String, _ctx: &mut Context<String>) {}
/// }
///
/// #[arty::main]
/// async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
///     // Run the indexer on the last worker of the Arty runtime.
///     let worker = cx
///         .control()
///         .workers()
///         .last()
///         .expect("an Arty runtime has at least one worker");
///     let indexer = ActorSystem::new(&cx)
///         .builder()
///         .thread(worker)
///         .capacity(NonZeroUsize::new(1024).expect("1024 is not zero"))
///         .spawn(Indexer);
///
///     indexer.tell("readme".to_owned()).await?;
///     Ok(())
/// }
/// ```
// The `S` type parameter tracks whether a stream has been attached, so
// [`stream`](Self::stream) is available only before one is set.
pub struct ActorBuilder<'sys, S = NoStream> {
    system: &'sys ActorSystem,
    thread: Option<Thread>,
    capacity: NonZeroUsize,
    supervisor: Option<Supervisor>,
    stream: S,
}

impl<S: fmt::Debug> fmt::Debug for ActorBuilder<'_, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(short_type_name::<Self>())
            .field("thread", &self.thread)
            .field("capacity", &self.capacity)
            .field("supervisor", &self.supervisor)
            .field("stream", &self.stream)
            .finish_non_exhaustive()
    }
}

impl<'sys> ActorBuilder<'sys, NoStream> {
    /// Creates a builder that uses the mailbox capacity of `system`.
    pub(crate) const fn new(system: &'sys ActorSystem) -> Self {
        Self {
            system,
            thread: None,
            capacity: system.capacity(),
            supervisor: None,
            stream: NoStream,
        }
    }

    /// Adds `stream` as a second source of messages.
    ///
    /// The actor handles each stream item like a message from the mailbox.
    /// When both have a message ready, the mailbox goes first, so a busy
    /// stream cannot starve messages that senders addressed to the actor.
    /// When the stream ends, the actor keeps reading its mailbox. A stop or a
    /// drain ends delivery from the stream, and a drain handles only the
    /// messages that are already in the mailbox.
    ///
    /// # Examples
    ///
    /// ```
    /// use enactor::{Actor, ActorSystem, Context};
    ///
    /// struct Summer(u32);
    ///
    /// impl Actor for Summer {
    ///     type Message = u32;
    ///
    ///     async fn handle(&mut self, value: u32, _ctx: &mut Context<u32>) {
    ///         self.0 += value;
    ///     }
    /// }
    ///
    /// #[arty::main]
    /// async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    ///     let summer = ActorSystem::new(&cx)
    ///         .builder()
    ///         .stream(futures::stream::iter([1_u32, 2, 3]))
    ///         .spawn(Summer(0));
    ///
    ///     // Senders can still use the mailbox.
    ///     summer.tell(10).await?;
    ///     Ok(())
    /// }
    /// ```
    #[must_use]
    pub fn stream<M, St>(self, stream: St) -> ActorBuilder<'sys, WithStream<M>>
    where
        M: Message,
        St: Stream<Item = M> + Send + 'static,
    {
        ActorBuilder {
            system: self.system,
            thread: self.thread,
            capacity: self.capacity,
            supervisor: self.supervisor,
            stream: WithStream(Box::pin(stream)),
        }
    }

    /// Spawns `actor` with the options of this builder.
    ///
    /// `actor` moves to its worker as it is, so it must be [`Send`]. To create
    /// the actor on its worker, use [`spawn_from`](Self::spawn_from).
    ///
    /// Arty records the source location of this call for the actor task,
    /// not the location where the builder was created.
    ///
    /// See the [`ActorBuilder`] example.
    #[track_caller]
    pub fn spawn<A>(self, actor: A) -> SpawnedActor<A::Message>
    where
        A: Actor + Send,
    {
        let dispatched = self
            .system
            .dispatch(self.thread, self.capacity, actor, None, self.supervisor.clone());
        SpawnedActor::new(self.system, dispatched, self.supervisor)
    }

    /// Spawns an actor that `make` creates on its worker, with the options of
    /// this builder.
    ///
    /// Only `make` moves to the worker, so the actor need not be [`Send`].
    /// `make` runs inside the actor task, before the actor gets any message.
    /// It gets the Arty task context of the worker of the actor, so state that
    /// it creates belongs to that worker. If `make` panics, the actor ends with
    /// [`ActorExit::Panicked`].
    ///
    /// Arty records the source location of this call for the actor task,
    /// not the location where the builder was created.
    ///
    /// [Worker threads](crate#worker-threads) has an example.
    /// [`ActorSystem::spawn_from`] has an example of an actor that is not `Send`.
    #[track_caller]
    pub fn spawn_from<A, F>(self, make: F) -> SpawnedActor<A::Message>
    where
        A: Actor,
        F: FnOnce(&TaskContext) -> A + Send + 'static,
    {
        let dispatched = self
            .system
            .dispatch_from(self.thread, self.capacity, make, None, self.supervisor.clone());
        SpawnedActor::new(self.system, dispatched, self.supervisor)
    }

    /// Spawns an actor written as a receive loop.
    ///
    /// The actor runs `body` once. The body gets the [`Inbox`] and the
    /// [`Context`] of the actor, calls [`Inbox::recv`] for each message, and
    /// ends the actor when it returns. A stop or a drain from an [`ActorRef`]
    /// still works: `recv` returns an error after a stop, and after a drain
    /// delivers the last message in the mailbox.
    ///
    /// The body gets `&Context`, not `&mut Context`. [`Context::stop`] and
    /// [`Context::drain`] take effect only between two calls of
    /// [`Actor::handle`](crate::Actor::handle), and a receive loop has no such
    /// point, so the body cannot call them. To end the actor, return from the
    /// body.
    ///
    /// Arty creates the future of the body on the worker of the actor, so the
    /// future need not be [`Send`]. It can keep an `Rc` or a `RefCell` across an
    /// `.await`. The body itself, with everything it captures, must be `Send`.
    ///
    /// Arty records the source location of this call for the actor task,
    /// not the location where the builder was created.
    ///
    /// When the body returns, the inbox drops the messages left in the mailbox,
    /// so their asks fail with
    /// [`AskError::is_canceled`](crate::AskError::is_canceled). The exit is
    /// [`ActorExit::Drained`] if a drain was in progress and the body read
    /// every message. Otherwise the exit is [`ActorExit::Stopped`].
    ///
    /// # Examples
    ///
    /// ```
    /// use std::rc::Rc;
    ///
    /// use enactor::{ActorSystem, Context, Inbox};
    ///
    /// enum Step {
    ///     Open(String),
    ///     Write(Vec<u8>),
    ///     Close,
    /// }
    ///
    /// #[arty::main]
    /// async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    ///     let session = ActorSystem::new(&cx).builder().spawn_with(
    ///         async |inbox: &mut Inbox<Step>, _ctx: &Context<Step>| {
    ///             // The first message must open the session.
    ///             let Ok(Step::Open(name)) = inbox.recv().await else {
    ///                 return;
    ///             };
    ///             // An `Rc` can live across `.await` in a receive loop.
    ///             let name = Rc::new(name);
    ///             let mut written = 0;
    ///             while let Ok(step) = inbox.recv().await {
    ///                 match step {
    ///                     Step::Write(bytes) => written += bytes.len(),
    ///                     Step::Close | Step::Open(_) => break,
    ///                 }
    ///             }
    ///             println!("{name}: {written} bytes");
    ///         },
    ///     );
    ///
    ///     session.tell(Step::Open("log".to_owned())).await?;
    ///     session.tell(Step::Write(vec![1, 2, 3])).await?;
    ///     session.tell(Step::Close).await?;
    ///     // A tell returns when the mailbox takes the message, not when the loop
    ///     // handles it. Wait for the loop to end before `main` stops the runtime.
    ///     session.exit().await;
    ///     Ok(())
    /// }
    /// ```
    #[track_caller]
    pub fn spawn_with<M, F>(self, body: F) -> SpawnedActor<M>
    where
        M: Message,
        F: AsyncFnOnce(&mut Inbox<M>, &Context<M>) + Send + 'static,
    {
        let dispatched = self
            .system
            .dispatch_with(self.thread, self.capacity, body, None, self.supervisor.clone());
        SpawnedActor::new(self.system, dispatched, self.supervisor)
    }
}

impl<M: Message> ActorBuilder<'_, WithStream<M>> {
    /// Spawns `actor` with the options of this builder, including the stream.
    ///
    /// `actor` moves to its worker as it is, so it must be [`Send`].
    /// Arty records the source location of this call for the actor task,
    /// not the location where the builder was created.
    ///
    /// See [`stream`](ActorBuilder::stream) for how stream items arrive.
    #[track_caller]
    pub fn spawn<A>(self, actor: A) -> SpawnedActor<M>
    where
        A: Actor<Message = M> + Send,
    {
        let dispatched = self
            .system
            .dispatch(self.thread, self.capacity, actor, Some(self.stream.0), self.supervisor.clone());
        SpawnedActor::new(self.system, dispatched, self.supervisor)
    }

    /// Spawns an actor that `make` creates on its worker, with the options of
    /// this builder, including the stream.
    ///
    /// [`ActorBuilder::spawn_from`] describes how `make` runs.
    /// Arty records the source location of this call for the actor task,
    /// not the location where the builder was created.
    #[track_caller]
    pub fn spawn_from<A, F>(self, make: F) -> SpawnedActor<M>
    where
        A: Actor<Message = M>,
        F: FnOnce(&TaskContext) -> A + Send + 'static,
    {
        let dispatched = self
            .system
            .dispatch_from(self.thread, self.capacity, make, Some(self.stream.0), self.supervisor.clone());
        SpawnedActor::new(self.system, dispatched, self.supervisor)
    }

    /// Spawns a receive loop with the options of this builder, including the stream.
    ///
    /// [`Inbox::recv`] returns stream items like mailbox messages. The body
    /// runs as described in [`ActorBuilder::spawn_with`].
    /// Arty records the source location of this call for the actor task,
    /// not the location where the builder was created.
    #[track_caller]
    pub fn spawn_with<F>(self, body: F) -> SpawnedActor<M>
    where
        F: AsyncFnOnce(&mut Inbox<M>, &Context<M>) + Send + 'static,
    {
        let dispatched = self
            .system
            .dispatch_with(self.thread, self.capacity, body, Some(self.stream.0), self.supervisor.clone());
        SpawnedActor::new(self.system, dispatched, self.supervisor)
    }
}

impl<S> ActorBuilder<'_, S> {
    /// Sets the mailbox capacity for this spawn.
    ///
    /// The value replaces [`ActorSystem::capacity`] for this actor only.
    /// A larger mailbox lets senders run further ahead of the actor. A smaller
    /// one makes [`ActorRef::tell`] wait sooner.
    #[must_use]
    pub const fn capacity(mut self, capacity: NonZeroUsize) -> Self {
        self.capacity = capacity;
        self
    }

    /// Sets the worker thread for this spawn.
    ///
    /// Without this setting, the actor runs on the worker that the system is
    /// bound to. The thread must be a worker of the same Arty runtime, for example from
    /// [`SpawnedActor::thread`] of another actor, or from
    /// [`RuntimeControl::workers`](arty::runtime::RuntimeControl::workers).
    /// Otherwise Arty rejects the task, and messages to the actor fail.
    ///
    /// With `spawn`, the actor value moves to that worker as it is. Enactor
    /// relocates only its own context. For an actor with state that belongs to
    /// a worker, such as Arty I/O, use `spawn_from`, which creates the actor on
    /// that worker. See [Worker threads](crate#worker-threads).
    #[must_use]
    pub fn thread(mut self, thread: Thread) -> Self {
        self.thread = Some(thread);
        self
    }

    /// Sends the start and end events of the actor to `supervisor`.
    ///
    /// `notify` turns each [`ActorEvent`] into a message for the supervisor.
    /// Capture in it which actor the event is about, as with
    /// [`ActorSystem::monitor`]. A second call replaces the first.
    ///
    /// The actor sends [`ActorEvent::Started`] after
    /// [`Actor::on_start`](crate::Actor::on_start) returns and before its first
    /// message. A receive loop sends it before its body runs. The actor waits
    /// for space in the supervisor mailbox, so a full supervisor mailbox
    /// delays the first message.
    ///
    /// After the actor ends, a task on the worker that the system is bound to
    /// sends [`ActorEvent::Ended`] with the [`ActorExit`] that
    /// [`SpawnedActor::exit`] reports. This task also waits for mailbox space.
    /// Arty records the source location of the spawn call for this task.
    ///
    /// For one actor, `Started` always arrives before `Ended`. An actor that
    /// ends before it starts sends only `Ended`. For example, a panic in
    /// `on_start` or in the closure of `spawn_from` has this result. If the
    /// supervisor mailbox is closed, the events are dropped, and the actor runs
    /// as usual.
    ///
    /// [`ActorSystem::monitor`] watches an actor that already runs, and it
    /// sends only the end. This option applies from the spawn, so the
    /// supervisor also learns when the actor starts.
    ///
    /// # Examples
    ///
    /// ```
    /// use enactor::{Actor, ActorEvent, ActorSystem, Context};
    ///
    /// struct Worker;
    ///
    /// impl Actor for Worker {
    ///     type Message = u32;
    ///
    ///     async fn handle(&mut self, _job: u32, _ctx: &mut Context<u32>) {}
    /// }
    ///
    /// /// An event of one worker.
    /// struct Report {
    ///     worker: u32,
    ///     event: ActorEvent,
    /// }
    ///
    /// struct Supervisor;
    ///
    /// impl Actor for Supervisor {
    ///     type Message = Report;
    ///
    ///     async fn handle(&mut self, report: Report, ctx: &mut Context<Report>) {
    ///         match report.event {
    ///             ActorEvent::Started => println!("worker {} started", report.worker),
    ///             ActorEvent::Ended(exit) => {
    ///                 println!("worker {}: {exit}", report.worker);
    ///                 // This supervisor watches one worker, so it ends with it.
    ///                 ctx.drain();
    ///             }
    ///             // A later version of Enactor can add events.
    ///             _ => {}
    ///         }
    ///     }
    /// }
    ///
    /// #[arty::main]
    /// async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    ///     let system = ActorSystem::new(&cx);
    ///     let supervisor = system.builder().spawn(Supervisor);
    ///     let worker = system
    ///         .builder()
    ///         .supervisor(supervisor.actor(), |event| Report { worker: 1, event })
    ///         .spawn(Worker);
    ///
    ///     worker.tell(7).await?;
    ///     worker.drain().await?;
    ///     // The supervisor ends after it gets the end of the worker.
    ///     supervisor.exit().await;
    ///     Ok(())
    /// }
    /// ```
    #[must_use]
    pub fn supervisor<N, F>(mut self, supervisor: &ActorRef<N>, notify: F) -> Self
    where
        N: Message,
        F: Fn(ActorEvent) -> N + Send + Sync + 'static,
    {
        self.supervisor = Some(Supervisor::new(supervisor, notify));
        self
    }
}

/// Builder state: no message stream is set.
#[derive(Debug)]
pub struct NoStream;

/// Builder state: a message stream is set. See [`ActorBuilder::stream`].
pub struct WithStream<M: Message>(MessageStream<M>);

impl<M: Message> fmt::Debug for WithStream<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(short_type_name::<Self>()).finish_non_exhaustive()
    }
}

/// An actor handle that also knows the worker and can wait for the end.
///
/// Every spawn from [`ActorBuilder`] returns this handle. Its messaging
/// methods work like the methods with the same names on [`ActorRef`]. It adds
/// these methods:
///
/// - [`thread`](Self::thread) returns the worker of the actor.
/// - [`exit`](Self::exit) waits for the actor to end and tells how it ended.
/// - [`wait_for_completion`](Self::wait_for_completion) waits with a deadline.
///
/// Convert it into an [`ActorRef`] with `From` when you no longer need these.
///
/// # Examples
///
/// ```
/// use enactor::{Actor, ActorExit, ActorSystem, Context};
///
/// struct Job;
///
/// impl Actor for Job {
///     type Message = u32;
///
///     async fn handle(&mut self, _step: u32, _ctx: &mut Context<u32>) {}
/// }
///
/// #[arty::main]
/// async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
///     let job = ActorSystem::new(&cx).builder().spawn(Job);
///
///     job.tell(1).await?;
///     job.drain().await?;
///     assert_eq!(job.exit().await, ActorExit::Drained);
///     Ok(())
/// }
/// ```
pub struct SpawnedActor<M: Message> {
    actor: ActorRef<M>,
    thread: Thread,
    completion: Completion,
}

/// Prints the id and the worker thread of the actor, so the message type
/// needs no `Debug` impl.
impl<M: Message> fmt::Debug for SpawnedActor<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpawnedActor")
            .field("id", &self.id())
            .field("thread", &self.thread)
            .finish_non_exhaustive()
    }
}

impl<M: Message> Clone for SpawnedActor<M> {
    fn clone(&self) -> Self {
        Self {
            actor: self.actor.clone(),
            thread: self.thread.clone(),
            completion: self.completion.clone(),
        }
    }
}

impl<M: Message> SpawnedActor<M> {
    /// Wraps a new actor in a handle.
    ///
    /// If the actor has a supervisor, this function also starts the task that
    /// sends the end of the actor to the supervisor.
    #[track_caller]
    fn new(system: &ActorSystem, (actor, thread, task): Dispatched<M>, supervisor: Option<Supervisor>) -> Self {
        let spawned = Self {
            actor,
            thread,
            completion: completion(task),
        };
        if let Some(supervisor) = supervisor {
            system.report_end(spawned.exit(), supervisor);
        }
        spawned
    }

    /// Returns the [`ActorRef`] inside this handle.
    #[must_use]
    pub const fn actor(&self) -> &ActorRef<M> {
        &self.actor
    }

    /// Returns the id of the actor, as [`ActorRef::id`] does.
    #[must_use]
    pub const fn id(&self) -> ActorId {
        self.actor.id()
    }

    /// Returns `true` if the mailbox no longer accepts messages, as [`ActorRef::is_closed`] does.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.actor.is_closed()
    }

    /// Sends a message and waits for mailbox space, as [`ActorRef::tell`] does.
    ///
    /// # Errors
    ///
    /// Returns [`TellError`] if the mailbox is closed.
    pub fn tell(&self, message: M) -> impl Future<Output = Result<(), TellError>> {
        self.actor.tell(message)
    }

    /// Sends a message and gives it back if the mailbox is closed, as [`ActorRef::tell_owned`] does.
    ///
    /// # Errors
    ///
    /// Returns the message if the mailbox is closed.
    pub fn tell_owned(&self, message: M) -> impl Future<Output = Result<(), M>> {
        self.actor.tell_owned(message)
    }

    /// Sends a message only if the mailbox has space now, as [`ActorRef::try_tell`] does.
    ///
    /// # Errors
    ///
    /// Returns a [`TryTellError`] that gives the message back, as [`ActorRef::try_tell`] does.
    pub fn try_tell(&self, message: M) -> Result<(), TryTellError<M>> {
        self.actor.try_tell(message)
    }

    /// Sends a request and waits for the answer, as [`ActorRef::ask`] does.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`ActorRef::ask`].
    pub fn ask<R>(&self, request: impl FnOnce(Reply<R>) -> M) -> impl Future<Output = Result<R, AskError>>
    where
        R: Send + 'static,
    {
        self.actor.ask(request)
    }

    /// Sends a request with one data field and waits for the answer, as [`ActorRef::ask_with`] does.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`ActorRef::ask`].
    pub fn ask_with<A, R>(&self, payload: A, request: impl FnOnce(A, Reply<R>) -> M) -> impl Future<Output = Result<R, AskError>>
    where
        A: Send + 'static,
        R: Send + 'static,
    {
        self.actor.ask_with(payload, request)
    }

    /// Sends a request and waits at most `timeout`, as [`ActorRef::ask_timeout`] does.
    ///
    /// A timeout does not cancel a request that the mailbox already took, so
    /// the actor can still handle it.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`ActorRef::ask_timeout`].
    pub fn ask_timeout<R>(
        &self,
        clock: &Clock,
        timeout: Duration,
        request: impl FnOnce(Reply<R>) -> M,
    ) -> impl Future<Output = Result<R, AskError>>
    where
        R: Send + 'static,
    {
        self.actor.ask_timeout(clock, timeout, request)
    }

    /// Sends a request with one data field and waits at most `timeout`, as [`ActorRef::ask_with_timeout`] does.
    ///
    /// A timeout does not cancel a request that the mailbox already took, so
    /// the actor can still handle it.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`ActorRef::ask_with_timeout`].
    pub fn ask_with_timeout<A, R>(
        &self,
        payload: A,
        clock: &Clock,
        timeout: Duration,
        request: impl FnOnce(A, Reply<R>) -> M,
    ) -> impl Future<Output = Result<R, AskError>>
    where
        A: Send + 'static,
        R: Send + 'static,
    {
        self.actor.ask_with_timeout(payload, clock, timeout, request)
    }

    /// Asks the actor to stop after the current message, as [`ActorRef::stop`] does.
    ///
    /// The method does not wait for the actor to end. Use
    /// [`wait_for_completion`](Self::wait_for_completion) or [`exit`](Self::exit) for that.
    ///
    /// # Errors
    ///
    /// Returns [`TellError`] if the actor already left its message loop.
    pub fn stop(&self) -> impl Future<Output = Result<(), TellError>> {
        self.actor.stop()
    }

    /// Asks the actor to handle every message in its mailbox, then stop, as [`ActorRef::drain`] does.
    ///
    /// The method does not wait for the actor to end. Use
    /// [`wait_for_completion`](Self::wait_for_completion) or [`exit`](Self::exit) for that.
    ///
    /// # Errors
    ///
    /// Returns [`TellError`] if the actor already left its message loop.
    pub fn drain(&self) -> impl Future<Output = Result<(), TellError>> {
        self.actor.drain()
    }

    /// Returns the worker thread that runs the actor.
    ///
    /// Pass a clone to [`ActorBuilder::thread`] to put another actor on the
    /// same worker.
    #[must_use]
    pub const fn thread(&self) -> &Thread {
        &self.thread
    }

    /// Waits at most `timeout` for the actor to end.
    ///
    /// This method does not ask the actor to stop. Call [`stop`](Self::stop)
    /// or [`drain`](Self::drain) first. The actor has ended when its task
    /// returned and its state was dropped. Tasks that the actor started on its
    /// own can still run.
    ///
    /// `clock` measures the deadline, which starts at the first poll. If the
    /// actor already ended, the method returns its exit even with a zero
    /// timeout. Clones can wait at the same time with different deadlines. A
    /// wait that times out or that you drop does not affect the actor, and a
    /// later wait can still see the end.
    ///
    /// The method returns how the actor ended, as [`exit`](Self::exit) does.
    /// It never panics: a handler panic ends the wait with
    /// [`ActorExit::Panicked`]. The panic payload goes to the `TaskPanic` hook
    /// of the Arty runtime, not to the waiter.
    ///
    /// # Errors
    ///
    /// Returns [`CompletionTimeoutError`] if the actor did not end within
    /// `timeout`. Treat the shutdown as incomplete. A later call can still
    /// see the end.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use enactor::{ActorExit, CompletionTimeoutError, SpawnedActor};
    /// use tick::Clock;
    ///
    /// // Give the writer 10 seconds to save its queue.
    /// async fn shut_down(
    ///     writer: &SpawnedActor<Vec<u8>>,
    ///     clock: &Clock,
    /// ) -> Result<ActorExit, CompletionTimeoutError> {
    ///     // An error means that the writer already left its message loop.
    ///     let _ = writer.drain().await;
    ///     writer
    ///         .wait_for_completion(clock, Duration::from_secs(10))
    ///         .await
    /// }
    /// ```
    pub async fn wait_for_completion(&self, clock: &Clock, timeout: Duration) -> Result<ActorExit, CompletionTimeoutError> {
        let completion = self.completion.clone();
        let deadline = clock.delay(timeout);
        futures::pin_mut!(completion, deadline);
        match select(completion, deadline).await {
            Either::Left((exit, _)) => Ok(exit),
            Either::Right(_) => Err(CompletionTimeoutError::new(timeout)),
        }
    }

    /// Waits for the actor to end, and tells how it ended.
    ///
    /// The future has no deadline. It never panics, even after a handler
    /// panic, which it reports as [`ActorExit::Panicked`]. Every clone and
    /// every later call returns the same value. Waiting does not stop the
    /// actor. To wait with a deadline, use
    /// [`wait_for_completion`](Self::wait_for_completion).
    ///
    /// The future does not borrow the handle, so you can move it into another
    /// task.
    ///
    /// # Examples
    ///
    /// ```
    /// use enactor::{ActorExit, SpawnedActor};
    ///
    /// async fn report(worker: &SpawnedActor<u32>) {
    ///     match worker.exit().await {
    ///         ActorExit::Panicked => eprintln!("worker {} panicked", worker.id()),
    ///         exit => println!("worker {}: {exit}", worker.id()),
    ///     }
    /// }
    /// ```
    pub fn exit(&self) -> impl Future<Output = ActorExit> + Send + 'static {
        self.completion.clone()
    }
}

/// Keeps only the [`ActorRef`], when you no longer need the thread or the end of the actor.
impl<M: Message> From<SpawnedActor<M>> for ActorRef<M> {
    fn from(spawned: SpawnedActor<M>) -> Self {
        spawned.actor
    }
}

impl<M: Message> AsRef<ActorRef<M>> for SpawnedActor<M> {
    fn as_ref(&self) -> &ActorRef<M> {
        &self.actor
    }
}

/// Tells how an actor task ended from its join result.
type ExitOf = fn(Result<Unaware<LoopExit>, JoinError>) -> ActorExit;

/// Completion of an actor task, shared by every clone of its handle.
///
/// The type names the mapped join handle, so a spawn does not box it.
type Completion = Shared<Map<JoinHandle<Unaware<LoopExit>>, ExitOf>>;

/// Converts an Arty join handle into a completion that every waiter can observe.
fn completion(task: JoinHandle<Unaware<LoopExit>>) -> Completion {
    task.map(exit_of as ExitOf).shared()
}

/// Tells how an actor task ended from its join result.
///
/// The panic payload is dropped here. Arty already gave it to the
/// `TaskPanic` hook of the Arty runtime.
fn exit_of(result: Result<Unaware<LoopExit>, JoinError>) -> ActorExit {
    match result {
        Ok(exit) => exit.into_inner().into(),
        Err(error) if error.is_panic() => ActorExit::Panicked,
        // Arty reports a task that shutdown canceled, or that it rejected, without a panic.
        Err(_) => ActorExit::Aborted,
    }
}

/// Returns the name of `T` without its module path or type arguments, such
/// as `ActorBuilder`.
fn short_type_name<T: ?Sized>() -> &'static str {
    let name = type_name::<T>();
    let name = name.split_once('<').map_or(name, |(path, _arguments)| path);
    name.rsplit_once("::").map_or(name, |(_module, short)| short)
}
