// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Builder for actor spawn options.

use std::any::type_name;
use std::fmt;
use std::marker::PhantomData;
use std::num::NonZeroUsize;
use std::time::Duration;

use arty::core::{Thread, ThreadAware};
use arty::task::{JoinError, JoinHandle};
use futures::future::{Either, Map, Shared, select};
use futures::{FutureExt, Stream};
use thread_aware::Unaware;
use tick::Clock;

use crate::exit::LoopExit;
use crate::inbox::MessageStream;
use crate::supervisor::Supervisor;
use crate::system::Dispatched;
use crate::{
    Actor, ActorEvent, ActorExit, ActorId, ActorRef, ActorSystem, AskError, CompletionTimeoutError, Message, Reply, TellError, TryTellError,
};

/// Sets spawn options for one actor.
///
/// Get a builder from [`ActorSystem::builder`]. Set the options you need,
/// then call `spawn` or `spawn_with` to spawn an [`Actor`]. Each spawn returns
/// a [`SpawnedActor`].
///
/// If you set [`thread`](Self::thread), use `spawn_with` to create the actor
/// on that worker. The builder no longer has a `spawn` method.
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
///         .spawn_with((), |()| Indexer);
///
///     indexer.tell("readme".to_owned()).await?;
///     Ok(())
/// }
/// ```
// `S` tracks the stream, and `T` tracks whether a thread was explicitly set.
pub struct ActorBuilder<'sys, S = NoStream, T = NoThread> {
    system: &'sys ActorSystem,
    thread: Option<Thread>,
    capacity: NonZeroUsize,
    supervisor: Option<Supervisor>,
    stream: S,
    thread_state: PhantomData<T>,
}

impl<S: fmt::Debug, T> fmt::Debug for ActorBuilder<'_, S, T> {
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
            thread_state: PhantomData,
        }
    }
}

impl<'sys, T> ActorBuilder<'sys, NoStream, T> {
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
    pub fn stream<M, St>(self, stream: St) -> ActorBuilder<'sys, WithStream<M>, T>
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
            thread_state: PhantomData,
        }
    }
}

impl ActorBuilder<'_, NoStream> {
    /// Spawns `actor` with the options of this builder.
    ///
    /// `actor` moves to its worker as it is, so it must be [`Send`]. To create
    /// the actor on its worker, use [`spawn_with`](Self::spawn_with).
    ///
    /// Arty records the source location of this call for the actor task,
    /// not the location where the builder was created.
    ///
    /// # Examples
    ///
    /// ```
    /// use enactor::{Actor, ActorExit, ActorSystem, Context};
    ///
    /// struct Printer;
    ///
    /// impl Actor for Printer {
    ///     type Message = String;
    ///
    ///     async fn handle(&mut self, line: String, _ctx: &mut Context<String>) {
    ///         println!("{line}");
    ///     }
    /// }
    ///
    /// #[arty::main]
    /// async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    ///     // A builder spawn returns a handle that can wait for the end.
    ///     let printer = ActorSystem::new(&cx).builder().spawn(Printer);
    ///
    ///     printer.tell("hello".to_owned()).await?;
    ///     printer.drain().await?;
    ///     assert_eq!(printer.exit().await, ActorExit::Drained);
    ///     Ok(())
    /// }
    /// ```
    #[track_caller]
    pub fn spawn<A>(self, actor: A) -> SpawnedActor<A::Message>
    where
        A: Actor + Send,
    {
        let dispatched = self.system.dispatch(self.capacity, actor, None, self.supervisor.clone());
        SpawnedActor::new(self.system, dispatched, self.supervisor)
    }
}

impl<T> ActorBuilder<'_, NoStream, T> {
    /// Spawns an actor that `make` creates from `data` on its worker, with the
    /// options of this builder.
    ///
    /// `make` runs inside the actor task, on the worker of the actor, before
    /// [`Actor::on_start`] and before the actor gets any message. Only `data`
    /// and `make` move to the worker, so the actor need not be [`Send`]. If
    /// `make` panics, the actor ends with [`ActorExit::Panicked`].
    ///
    /// If [`thread`](Self::thread) puts the actor on another worker, Arty
    /// relocates `data` to that worker before `make` runs. Arty does the same
    /// with the data of
    /// [`Scheduler::spawn_at`](arty::task::Scheduler::spawn_at). On the worker
    /// that the system is bound to, Arty does not relocate `data`.
    ///
    /// `make` is a plain function, not a closure, so it cannot capture state.
    /// A closure could capture state that Arty does not relocate, and that
    /// state would then reach the other worker unchanged. With data and a
    /// function, everything that reaches the other worker is in `data`, and
    /// Arty relocates it. To create state that belongs to the worker, such as
    /// Arty I/O, put a clone of the Arty task context or of an
    /// [`ActorSystem`] in `data`. It arrives bound to the worker of the actor.
    /// A closure that captures nothing converts to a function.
    ///
    /// Arty records the source location of this call for the actor task,
    /// not the location where the builder was created.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::rc::Rc;
    ///
    /// use enactor::{Actor, ActorSystem, Context};
    ///
    /// /// Holds an `Rc`, so it is not `Send` and must be created on its worker.
    /// struct Cache {
    ///     names: Rc<Vec<String>>,
    /// }
    ///
    /// impl Actor for Cache {
    ///     type Message = usize;
    ///
    ///     async fn handle(&mut self, index: usize, _ctx: &mut Context<usize>) {
    ///         println!("{:?}", self.names.get(index));
    ///     }
    /// }
    ///
    /// fn make_cache(names: Vec<String>) -> Cache {
    ///     Cache {
    ///         names: Rc::new(names),
    ///     }
    /// }
    ///
    /// #[arty::main]
    /// async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    ///     let cache = ActorSystem::new(&cx)
    ///         .builder()
    ///         .spawn_with(vec!["a".to_owned(), "b".to_owned()], make_cache);
    ///
    ///     cache.tell(1).await?;
    ///     Ok(())
    /// }
    /// ```
    ///
    /// [Create the actor on its worker](crate#create-the-actor-on-its-worker)
    /// has an example that uses another worker.
    #[track_caller]
    pub fn spawn_with<A, D>(self, data: D, make: fn(D) -> A) -> SpawnedActor<A::Message>
    where
        A: Actor,
        D: ThreadAware + 'static,
    {
        let dispatched = self
            .system
            .dispatch_with(self.thread, self.capacity, data, make, None, self.supervisor.clone());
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
    ///
    /// # Examples
    ///
    /// ```
    /// use enactor::{Actor, ActorSystem, Context};
    ///
    /// struct Logger;
    ///
    /// impl Actor for Logger {
    ///     type Message = String;
    ///
    ///     async fn handle(&mut self, line: String, _ctx: &mut Context<String>) {
    ///         println!("{line}");
    ///     }
    /// }
    ///
    /// #[arty::main]
    /// async fn main(cx: arty::task::Context) {
    ///     let lines = futures::stream::iter(["start".to_owned(), "ready".to_owned()]);
    ///     let _logger = ActorSystem::new(&cx).builder().stream(lines).spawn(Logger);
    /// }
    /// ```
    #[track_caller]
    pub fn spawn<A>(self, actor: A) -> SpawnedActor<M>
    where
        A: Actor<Message = M> + Send,
    {
        let dispatched = self
            .system
            .dispatch(self.capacity, actor, Some(self.stream.0), self.supervisor.clone());
        SpawnedActor::new(self.system, dispatched, self.supervisor)
    }
}

impl<M: Message, T> ActorBuilder<'_, WithStream<M>, T> {
    /// Spawns an actor that `make` creates from `data` on its worker, with the
    /// options of this builder, including the stream.
    ///
    /// [`ActorBuilder::spawn_with`] describes how `make` runs and when Arty
    /// relocates `data`.
    /// Arty records the source location of this call for the actor task,
    /// not the location where the builder was created.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::rc::Rc;
    ///
    /// use enactor::{Actor, ActorSystem, Context};
    ///
    /// /// Holds an `Rc`, so it is not `Send` and must be created on its worker.
    /// struct Tagger {
    ///     tag: Rc<str>,
    /// }
    ///
    /// impl Actor for Tagger {
    ///     type Message = String;
    ///
    ///     async fn handle(&mut self, line: String, _ctx: &mut Context<String>) {
    ///         println!("[{}] {line}", self.tag);
    ///     }
    /// }
    ///
    /// fn make_tagger(tag: String) -> Tagger {
    ///     Tagger { tag: tag.into() }
    /// }
    ///
    /// #[arty::main]
    /// async fn main(cx: arty::task::Context) {
    ///     let lines = futures::stream::iter(["start".to_owned(), "ready".to_owned()]);
    ///     let _tagger = ActorSystem::new(&cx)
    ///         .builder()
    ///         .stream(lines)
    ///         .spawn_with("app".to_owned(), make_tagger);
    /// }
    /// ```
    #[track_caller]
    pub fn spawn_with<A, D>(self, data: D, make: fn(D) -> A) -> SpawnedActor<M>
    where
        A: Actor<Message = M>,
        D: ThreadAware + 'static,
    {
        let dispatched = self
            .system
            .dispatch_with(self.thread, self.capacity, data, make, Some(self.stream.0), self.supervisor.clone());
        SpawnedActor::new(self.system, dispatched, self.supervisor)
    }
}

impl<'sys, S, T> ActorBuilder<'sys, S, T> {
    /// Sets the mailbox capacity for this spawn.
    ///
    /// The value replaces [`ActorSystem::capacity`] for this actor only.
    /// A larger mailbox lets senders run further ahead of the actor. A smaller
    /// one makes [`ActorRef::tell`] wait sooner.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::num::NonZeroUsize;
    ///
    /// use enactor::{Actor, ActorSystem, Context};
    ///
    /// struct Writer;
    ///
    /// impl Actor for Writer {
    ///     type Message = Vec<u8>;
    ///
    ///     async fn handle(&mut self, _bytes: Vec<u8>, _ctx: &mut Context<Vec<u8>>) {}
    /// }
    ///
    /// #[arty::main]
    /// async fn main(cx: arty::task::Context) {
    ///     // Let callers queue up to 1024 writes before `tell` waits.
    ///     let _writer = ActorSystem::new(&cx)
    ///         .builder()
    ///         .capacity(NonZeroUsize::new(1024).expect("1024 is not zero"))
    ///         .spawn(Writer);
    /// }
    /// ```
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
    /// After this call, only `spawn_with` can spawn the actor, even if the
    /// selected worker is the one that the system is bound to. Arty relocates
    /// its data to another worker, and the actor is created there.
    /// A ready actor that moved to another worker as it is would keep state
    /// that belongs to the old worker, so the actor must be created there from
    /// relocated data. For an existing value with nothing to relocate,
    /// `spawn_with(unaware(actor), Unaware::into_inner)` works.
    /// See [Worker threads](crate#worker-threads).
    ///
    /// # Examples
    ///
    /// An explicit thread prevents `spawn`:
    ///
    /// ```compile_fail,E0599
    /// use arty::core::Thread;
    /// use enactor::{Actor, ActorSystem};
    ///
    /// fn spawn_on<A: Actor + Send>(system: &ActorSystem, thread: Thread, actor: A) {
    ///     system.builder().thread(thread).spawn(actor);
    /// }
    /// ```
    ///
    /// Adding a stream after the thread does not allow `spawn`:
    ///
    /// ```compile_fail,E0599
    /// use arty::core::Thread;
    /// use enactor::{Actor, ActorSystem};
    ///
    /// fn spawn_on<A: Actor + Send>(system: &ActorSystem, thread: Thread, actor: A) {
    ///     system
    ///         .builder()
    ///         .thread(thread)
    ///         .stream(futures::stream::empty::<A::Message>())
    ///         .spawn(actor);
    /// }
    /// ```
    ///
    /// Adding a stream before the thread does not allow `spawn`:
    ///
    /// ```compile_fail,E0599
    /// use arty::core::Thread;
    /// use enactor::{Actor, ActorSystem};
    ///
    /// fn spawn_on<A: Actor + Send>(system: &ActorSystem, thread: Thread, actor: A) {
    ///     system
    ///         .builder()
    ///         .stream(futures::stream::empty::<A::Message>())
    ///         .thread(thread)
    ///         .spawn(actor);
    /// }
    /// ```
    #[must_use]
    pub fn thread(self, thread: Thread) -> ActorBuilder<'sys, S, WithThread> {
        ActorBuilder {
            system: self.system,
            thread: Some(thread),
            capacity: self.capacity,
            supervisor: self.supervisor,
            stream: self.stream,
            thread_state: PhantomData,
        }
    }

    /// Sends the start and end events of the actor to `supervisor`.
    ///
    /// `notify` turns each [`ActorEvent`] into a message for the supervisor.
    /// Capture in it which actor the event is about, as with
    /// [`ActorSystem::monitor`]. A second call replaces the first.
    ///
    /// The actor sends [`ActorEvent::Started`] after
    /// [`Actor::on_start`](crate::Actor::on_start) returns and before its first
    /// message. The actor waits for space in the supervisor mailbox, so a full
    /// supervisor mailbox delays the first message.
    ///
    /// After the actor ends, a task on the worker that the system is bound to
    /// sends [`ActorEvent::Ended`] with the [`ActorExit`] that
    /// [`SpawnedActor::exit`] reports. This task also waits for mailbox space.
    /// Arty records the source location of the spawn call for this task.
    ///
    /// For one actor, `Started` always arrives before `Ended`. An actor that
    /// ends before it starts sends only `Ended`. For example, a panic in
    /// `on_start` or in the `make` function of `spawn_with` has this result. If the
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

/// Builder state: no worker thread is explicitly set.
#[derive(Debug)]
pub struct NoThread;

/// Builder state: a worker thread is explicitly set. Only `spawn_with` can spawn the actor.
#[derive(Debug)]
pub struct WithThread;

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
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{ActorRef, SpawnedActor};
    /// // Keep the handle that waits for the end, and give out a plain handle.
    /// fn sender(worker: &SpawnedActor<u32>) -> ActorRef<u32> {
    ///     worker.actor().clone()
    /// }
    /// ```
    #[must_use]
    pub const fn actor(&self) -> &ActorRef<M> {
        &self.actor
    }

    /// Returns the id of the actor, as [`ActorRef::id`] does.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::SpawnedActor;
    /// async fn report(worker: &SpawnedActor<u32>) {
    ///     let exit = worker.exit().await;
    ///     println!("actor {} ended: {exit}", worker.id());
    /// }
    /// ```
    #[must_use]
    pub const fn id(&self) -> ActorId {
        self.actor.id()
    }

    /// Returns `true` if the mailbox no longer accepts messages, as [`ActorRef::is_closed`] does.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{SpawnedActor, TellError};
    /// async fn retire(worker: &SpawnedActor<u32>) -> Result<(), TellError> {
    ///     worker.drain().await?;
    ///     assert!(worker.is_closed());
    ///     Ok(())
    /// }
    /// ```
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.actor.is_closed()
    }

    /// Sends a message and waits for mailbox space, as [`ActorRef::tell`] does.
    ///
    /// # Errors
    ///
    /// Returns [`TellError`] if the mailbox is closed.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{SpawnedActor, TellError};
    /// async fn record(metrics: &SpawnedActor<u64>, latency_ms: u64) -> Result<(), TellError> {
    ///     metrics.tell(latency_ms).await
    /// }
    /// ```
    pub fn tell(&self, message: M) -> impl Future<Output = Result<(), TellError>> {
        self.actor.tell(message)
    }

    /// Sends a message and gives it back if the mailbox is closed, as [`ActorRef::tell_owned`] does.
    ///
    /// # Errors
    ///
    /// Returns the message if the mailbox is closed.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::SpawnedActor;
    /// // Returns the job if the worker no longer takes work.
    /// async fn submit(worker: &SpawnedActor<String>, job: String) -> Option<String> {
    ///     worker.tell_owned(job).await.err()
    /// }
    /// ```
    pub fn tell_owned(&self, message: M) -> impl Future<Output = Result<(), M>> {
        self.actor.tell_owned(message)
    }

    /// Sends a message only if the mailbox has space now, as [`ActorRef::try_tell`] does.
    ///
    /// # Errors
    ///
    /// Returns a [`TryTellError`] that gives the message back, as [`ActorRef::try_tell`] does.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::SpawnedActor;
    /// // Never wait for a busy metrics actor: skip the sample instead.
    /// fn sample(metrics: &SpawnedActor<u64>, value: u64) -> bool {
    ///     metrics.try_tell(value).is_ok()
    /// }
    /// ```
    pub fn try_tell(&self, message: M) -> Result<(), TryTellError<M>> {
        self.actor.try_tell(message)
    }

    /// Sends a request and waits for the answer, as [`ActorRef::ask`] does.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`ActorRef::ask`].
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{AskError, Reply, SpawnedActor};
    /// enum Message {
    ///     Count(Reply<u64>),
    /// }
    ///
    /// async fn count(counter: &SpawnedActor<Message>) -> Result<u64, AskError> {
    ///     counter.ask(Message::Count).await
    /// }
    /// ```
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
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{AskError, Reply, SpawnedActor};
    /// enum Message {
    ///     Lookup(u32, Reply<Option<String>>),
    /// }
    ///
    /// async fn lookup(store: &SpawnedActor<Message>, key: u32) -> Result<Option<String>, AskError> {
    ///     store.ask_with(key, Message::Lookup).await
    /// }
    /// ```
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
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::time::Duration;
    /// # use enactor::{AskError, Reply, SpawnedActor};
    /// # use tick::Clock;
    /// enum Message {
    ///     Health(Reply<bool>),
    /// }
    ///
    /// async fn healthy(service: &SpawnedActor<Message>, clock: &Clock) -> Result<bool, AskError> {
    ///     service
    ///         .ask_timeout(clock, Duration::from_millis(500), Message::Health)
    ///         .await
    /// }
    /// ```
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
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::time::Duration;
    /// # use enactor::{AskError, Reply, SpawnedActor};
    /// # use tick::Clock;
    /// enum Message {
    ///     Price(String, Reply<u64>),
    /// }
    ///
    /// async fn price(
    ///     quotes: &SpawnedActor<Message>,
    ///     item: String,
    ///     clock: &Clock,
    /// ) -> Result<u64, AskError> {
    ///     quotes
    ///         .ask_with_timeout(item, clock, Duration::from_secs(1), Message::Price)
    ///         .await
    /// }
    /// ```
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
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{ActorExit, SpawnedActor};
    /// async fn stop_now(worker: &SpawnedActor<u32>) -> ActorExit {
    ///     // An error means that the worker already left its message loop.
    ///     let _ = worker.stop().await;
    ///     worker.exit().await
    /// }
    /// ```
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
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{ActorExit, SpawnedActor};
    /// async fn finish(worker: &SpawnedActor<u32>) -> ActorExit {
    ///     // An error means that the worker already left its message loop.
    ///     let _ = worker.drain().await;
    ///     worker.exit().await
    /// }
    /// ```
    pub fn drain(&self) -> impl Future<Output = Result<(), TellError>> {
        self.actor.drain()
    }

    /// Returns the worker thread that runs the actor.
    ///
    /// Pass a clone to [`ActorBuilder::thread`] to put another actor on the
    /// same worker.
    ///
    /// # Examples
    ///
    /// ```
    /// use enactor::{Actor, ActorSystem, Context};
    ///
    /// struct Stage;
    ///
    /// impl Actor for Stage {
    ///     type Message = u32;
    ///
    ///     async fn handle(&mut self, _item: u32, _ctx: &mut Context<u32>) {}
    /// }
    ///
    /// #[arty::main]
    /// async fn main(cx: arty::task::Context) {
    ///     let system = ActorSystem::new(&cx);
    ///     let first = system.builder().spawn(Stage);
    ///
    ///     // Put the second stage on the worker of the first.
    ///     let second = system
    ///         .builder()
    ///         .thread(first.thread().clone())
    ///         .spawn_with((), |()| Stage);
    ///
    ///     assert_eq!(first.thread(), second.thread());
    /// }
    /// ```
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
