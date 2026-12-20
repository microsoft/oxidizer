// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Actor spawning and execution on Arty.
//!
//! [`ActorSystem`] owns the default spawn path, the worker choice, and the
//! actor loop used by Enactor.

use std::borrow::BorrowMut;
use std::fmt;
use std::num::NonZeroUsize;

use arty::core::{Thread, ThreadAware};
use arty::task::{Context as TaskContext, JoinHandle};
use thread_aware::{Unaware, unaware};
use tick::Clock;

use crate::exit::LoopExit;
use crate::inbox::{Inbox, MessageStream, channel};
use crate::supervisor::Supervisor;
use crate::{Actor, ActorBuilder, ActorEvent, ActorExit, ActorId, ActorRef, Context, SpawnedActor};

/// Values moved into the task that runs one actor.
///
/// The task gets the actor system, the data for `make`, and a last slot with
/// the actor's inbox, the function `make` that creates the actor from the
/// data, a handle to the actor, and the supervisor that gets its start event,
/// if there is one. When the actor runs on another worker, Arty relocates the
/// system and the data there. The actor's own spawns that set no thread then
/// stay on its worker, and `make` gets data that belongs to that worker. Arty
/// does not relocate the last slot, because its values work on any worker.
///
/// [`ActorSystem::spawn`] puts a ready actor in the data slot, in an
/// [`Unaware`] that Arty does not relocate. It boxes the actor first: every
/// layer between the spawn call and the actor loop keeps its own slot for
/// these values until the task ends, so an inline actor would be stored once
/// per layer.
pub(crate) type TaskData<M, D, A> = (ActorSystem, D, Unaware<(Inbox<M>, fn(D) -> A, ActorRef<M>, Option<Supervisor>)>);

/// A spawned actor: its handle, its worker, and its task.
pub(crate) type Dispatched<M> = (ActorRef<M>, Thread, JoinHandle<Unaware<LoopExit>>);

/// Default capacity of an actor mailbox.
///
/// The mailbox allocates room for messages only as they queue up, so this
/// limit costs memory only in an actor whose mailbox fills. 64 lets a sender
/// run ahead of a busy actor before it waits, and it is the default of other
/// bounded actor mailboxes, such as the kameo actor library.
const DEFAULT_CAPACITY: NonZeroUsize = NonZeroUsize::new(64).expect("literal is non-zero");

/// Spawns actors onto the workers of an Arty runtime.
///
/// Create one from the [`Context`](arty::task::Context) of an Arty task, with
/// [`new`](Self::new) or with `From`. The system is bound to the worker of that
/// task: a spawn that sets no thread runs the actor there. In another task, call
/// [`bind`](Self::bind) to spawn on the worker of that task with the same
/// settings.
///
/// A clone is cheap and uses the same Arty runtime. Inside a handler,
/// [`Context::system`] gives the system, bound to the worker of the actor.
///
/// # Examples
///
/// ```
/// use enactor::{Actor, ActorSystem, Context};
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
///     let system = ActorSystem::from(&cx);
///     let printer = system.builder().spawn(Printer);
///
///     printer.tell("hello".to_owned()).await?;
///     printer.drain().await?;
///     // The Arty runtime stops when `main` returns, so wait until the printer ends.
///     printer.exit().await;
///     Ok(())
/// }
/// ```
#[derive(Clone)]
pub struct ActorSystem {
    cx: TaskContext,
    capacity: NonZeroUsize,
}

/// Prints the worker and the mailbox capacity, not the whole Arty task context.
impl fmt::Debug for ActorSystem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActorSystem")
            .field("thread", self.cx.thread())
            .field("capacity", &self.capacity)
            .finish_non_exhaustive()
    }
}

impl ActorSystem {
    /// Creates an actor system from the context of the current Arty task.
    ///
    /// Actors that you spawn without a thread run on the worker of `cx`.
    /// Mailboxes hold 64 messages until you call
    /// [`with_capacity`](Self::with_capacity).
    ///
    /// # Examples
    ///
    /// ```
    /// use enactor::ActorSystem;
    ///
    /// #[arty::main]
    /// async fn main(cx: arty::task::Context) {
    ///     let system = ActorSystem::new(&cx);
    ///
    ///     assert_eq!(system.capacity().get(), 64);
    /// }
    /// ```
    #[must_use]
    pub fn new(cx: &TaskContext) -> Self {
        Self {
            cx: cx.clone(),
            capacity: DEFAULT_CAPACITY,
        }
    }

    /// Returns this system, bound to the worker of `cx`.
    ///
    /// A system that reaches another task in some other way, such as through
    /// shared application state, still spawns on the worker that it came from.
    /// Call `bind` in that task to spawn on its worker. The returned system
    /// keeps the settings of this one, such as its mailbox capacity.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::num::NonZeroUsize;
    ///
    /// use enactor::ActorSystem;
    ///
    /// #[arty::main]
    /// async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    ///     let capacity = NonZeroUsize::new(8).expect("8 is not zero");
    ///     let system = ActorSystem::new(&cx).with_capacity(capacity);
    ///
    ///     let task = cx.scheduler().spawn(move |cx| async move {
    ///         // Spawn on the worker of this task, with the same capacity.
    ///         let here = system.bind(&cx);
    ///         here.capacity()
    ///     });
    ///
    ///     assert_eq!(task.await?, capacity);
    ///     Ok(())
    /// }
    /// ```
    #[must_use]
    pub fn bind(&self, cx: &TaskContext) -> Self {
        Self {
            cx: cx.clone(),
            capacity: self.capacity,
        }
    }

    /// Sets the mailbox capacity for every later spawn from this system.
    ///
    /// Child actors that spawn through [`Context::system`] use the same
    /// capacity. [`ActorBuilder::capacity`] changes it for one spawn.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::num::NonZeroUsize;
    ///
    /// use enactor::ActorSystem;
    ///
    /// #[arty::main]
    /// async fn main(cx: arty::task::Context) {
    ///     let capacity = NonZeroUsize::new(128).expect("128 is not zero");
    ///     let system = ActorSystem::new(&cx).with_capacity(capacity);
    ///
    ///     assert_eq!(system.capacity(), capacity);
    /// }
    /// ```
    #[must_use]
    pub const fn with_capacity(mut self, capacity: NonZeroUsize) -> Self {
        self.capacity = capacity;
        self
    }

    /// Returns the mailbox capacity that spawns from this system use.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::num::NonZeroUsize;
    /// # use enactor::ActorSystem;
    /// // Give a batch actor twice the usual mailbox.
    /// fn batch_capacity(system: &ActorSystem) -> NonZeroUsize {
    ///     system
    ///         .capacity()
    ///         .saturating_mul(NonZeroUsize::new(2).expect("2 is not zero"))
    /// }
    /// ```
    #[must_use]
    pub const fn capacity(&self) -> NonZeroUsize {
        self.capacity
    }

    /// Returns the clock of the Arty worker that this system is bound to.
    pub(crate) fn clock(&self) -> &Clock {
        self.cx.clock()
    }

    /// Spawns an actor on the worker that this system is bound to.
    ///
    /// The actor moves to its worker as it is, so it must be [`Send`]. To
    /// create the actor on its worker, use [`spawn_with`](Self::spawn_with).
    ///
    /// The returned handle cannot wait for the actor to end. To wait, spawn
    /// with [`builder`](Self::builder), which returns a [`SpawnedActor`].
    ///
    /// Arty records the source location of this call for the actor task.
    ///
    /// # Examples
    ///
    /// ```
    /// use enactor::{Actor, ActorSystem, Context};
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
    ///     let printer = ActorSystem::new(&cx).spawn(Printer);
    ///
    ///     printer.tell("hello".to_owned()).await?;
    ///     printer.drain().await?;
    ///     Ok(())
    /// }
    /// ```
    #[track_caller]
    pub fn spawn<A>(&self, actor: A) -> ActorRef<A::Message>
    where
        A: Actor + Send,
    {
        self.dispatch(self.capacity, actor, None, None).0
    }

    /// Spawns an actor that `make` creates from `data` on the worker that this
    /// system is bound to.
    ///
    /// `make` runs inside the actor task, before [`Actor::on_start`] and before
    /// the actor gets any message. Only `data` and `make` move to the worker,
    /// so the actor need not be [`Send`]. Use this method for an actor with
    /// state that cannot move between threads, such as an `Rc`, or with state
    /// that belongs to one worker, such as Arty I/O. If `make` panics, the
    /// actor ends with [`ActorExit::Panicked`].
    ///
    /// `make` is a plain function, not a closure, so it cannot capture state.
    /// Put everything that it needs in `data`, for example a clone of the Arty
    /// task context or of an [`ActorSystem`]. A closure that captures nothing
    /// converts to a function. The actor runs on the worker that this system
    /// is bound to, so Arty does not relocate `data`.
    ///
    /// To put the actor on another worker, use [`ActorBuilder::spawn_with`],
    /// which also explains why this method takes data and a function.
    /// Arty records the source location of this call for the actor task.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::cell::RefCell;
    /// use std::rc::Rc;
    ///
    /// use enactor::{Actor, ActorRef, ActorSystem, Context, Reply};
    ///
    /// enum Message {
    ///     Push(String),
    ///     Len(Reply<usize>),
    /// }
    ///
    /// // An `Rc` cannot move between threads, so `spawn` does not accept this actor.
    /// struct Log {
    ///     lines: Rc<RefCell<Vec<String>>>,
    /// }
    ///
    /// impl Actor for Log {
    ///     type Message = Message;
    ///
    ///     async fn handle(&mut self, message: Message, _ctx: &mut Context<Message>) {
    ///         match message {
    ///             Message::Push(line) => self.lines.borrow_mut().push(line),
    ///             // The caller can stop waiting, so a failed reply is not an error.
    ///             Message::Len(reply) => {
    ///                 let _ = reply.send(self.lines.borrow().len());
    ///             }
    ///         }
    ///     }
    /// }
    ///
    /// #[arty::main]
    /// async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    ///     let log: ActorRef<Message> = ActorSystem::new(&cx).spawn_with((), |()| Log {
    ///         lines: Rc::default(),
    ///     });
    ///
    ///     log.tell(Message::Push("started".to_owned())).await?;
    ///     assert_eq!(log.ask(Message::Len).await?, 1);
    ///     Ok(())
    /// }
    /// ```
    #[track_caller]
    pub fn spawn_with<A, D>(&self, data: D, make: fn(D) -> A) -> ActorRef<A::Message>
    where
        A: Actor,
        D: ThreadAware + 'static,
    {
        self.dispatch_with(None, self.capacity, data, make, None, None).0
    }

    /// Starts an [`ActorBuilder`] to set spawn options.
    ///
    /// Use it to set the worker thread, the mailbox capacity, a message stream,
    /// or a supervisor. A builder spawn returns a [`SpawnedActor`], which can also wait for
    /// the actor to end.
    ///
    /// # Examples
    ///
    /// ```
    /// use enactor::{Actor, ActorSystem, Context};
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
    /// async fn main(cx: arty::task::Context) {
    ///     let job = ActorSystem::new(&cx).builder().spawn(Job);
    ///
    ///     println!("job {} runs on {:?}", job.id(), job.thread());
    /// }
    /// ```
    #[must_use]
    pub const fn builder(&self) -> ActorBuilder<'_> {
        ActorBuilder::new(self)
    }

    /// Spawns a ready actor with its configured inbox on the worker that this
    /// system is bound to.
    ///
    /// A ready actor never goes to another worker, so this function takes no
    /// thread. The inbox also delivers the items of `stream`, if there is one.
    /// Mailbox messages that are ready go first.
    #[track_caller]
    pub(crate) fn dispatch<A>(
        &self,
        capacity: NonZeroUsize,
        actor: A,
        stream: Option<MessageStream<A::Message>>,
        supervisor: Option<Supervisor>,
    ) -> Dispatched<A::Message>
    where
        A: Actor + Send,
    {
        self.dispatch_task::<A, _, _>(None, capacity, stream, supervisor, unaware(Box::new(actor)), Unaware::into_inner)
    }

    /// Spawns an actor that `make` creates from `data` on `thread`, or on the
    /// worker that this system is bound to, with the same options as
    /// [`dispatch`](Self::dispatch).
    #[track_caller]
    pub(crate) fn dispatch_with<A, D>(
        &self,
        thread: Option<Thread>,
        capacity: NonZeroUsize,
        data: D,
        make: fn(D) -> A,
        stream: Option<MessageStream<A::Message>>,
        supervisor: Option<Supervisor>,
    ) -> Dispatched<A::Message>
    where
        A: Actor,
        D: ThreadAware + 'static,
    {
        self.dispatch_task::<A, _, _>(thread, capacity, stream, supervisor, data, make)
    }

    // Actor submissions pass through here; monitors and end reports join at spawn_internal_task.
    // Each synchronous forwarding call must keep #[track_caller] until either
    // Arty scheduler branch captures the location. See arty::task's source-location guide.
    #[track_caller]
    fn dispatch_task<A, D, B>(
        &self,
        thread: Option<Thread>,
        capacity: NonZeroUsize,
        stream: Option<MessageStream<A::Message>>,
        supervisor: Option<Supervisor>,
        data: D,
        make: fn(D) -> B,
    ) -> Dispatched<A::Message>
    where
        A: Actor,
        D: ThreadAware + 'static,
        B: BorrowMut<A> + 'static,
    {
        let (message_tx, message_rx) = channel::bounded(capacity);
        let (control_tx, control_rx) = channel::unbounded();
        let actor_ref = ActorRef::new(ActorId::next(), message_tx, control_tx);
        let inbox = Inbox::new(message_rx, control_rx, stream);
        let task_data: TaskData<A::Message, D, B> = (self.clone(), data, unaware((inbox, make, actor_ref.clone(), supervisor)));

        let (thread, completion) = self.spawn_internal_task(thread, task_data, run::<A, D, B>);

        (actor_ref, thread, completion)
    }

    /// Sends `supervisor` a message when `actor` ends.
    ///
    /// `notify` turns the [`ActorExit`] of `actor` into a message for the
    /// supervisor. The notice waits for mailbox space, so a full supervisor
    /// mailbox delays it but does not lose it. If the supervisor mailbox is
    /// closed, the notice is dropped, because no actor is left to read it.
    ///
    /// Each call sends exactly one notice, even when `actor` already ended.
    /// Two calls on the same actor send two notices. The monitor is a task on
    /// the worker that this system is bound to, and it ends after it sends its notice.
    /// Arty records the source location of this call for the monitor task.
    ///
    /// To get both the start and the end of an actor, set
    /// [`ActorBuilder::supervisor`] when you spawn it.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{Actor, ActorExit, ActorRef, ActorSystem, Context};
    /// # struct Worker;
    /// # impl Actor for Worker {
    /// #     type Message = u32;
    /// #     async fn handle(&mut self, _job: u32, _ctx: &mut Context<u32>) {}
    /// # }
    /// enum Notice {
    ///     WorkerEnded(ActorExit),
    /// }
    ///
    /// struct Supervisor {
    ///     worker: ActorRef<u32>,
    /// }
    ///
    /// impl Actor for Supervisor {
    ///     type Message = Notice;
    ///
    ///     async fn handle(&mut self, notice: Notice, ctx: &mut Context<Notice>) {
    ///         let Notice::WorkerEnded(exit) = notice;
    ///         if exit == ActorExit::Panicked {
    ///             // Start a new worker and watch it too.
    ///             let system = ctx.system();
    ///             let worker = system.builder().spawn(Worker);
    ///             system.monitor(&worker, ctx.actor_ref(), Notice::WorkerEnded);
    ///             self.worker = worker.into();
    ///         }
    ///     }
    /// }
    /// ```
    #[track_caller]
    pub fn monitor<M, S, F>(&self, actor: &SpawnedActor<M>, supervisor: &ActorRef<S>, notify: F)
    where
        M: crate::Message,
        S: crate::Message,
        F: FnOnce(ActorExit) -> S + Send + 'static,
    {
        let data = unaware((actor.exit(), supervisor.clone(), notify));
        // Dropping the join handle does not cancel the monitor task.
        let _ = self.spawn_internal_task(None, data, run_monitor);
    }

    /// Sends `supervisor` the [`ActorEvent::Ended`] event of an actor when `exit` completes.
    ///
    /// The task runs on the worker that this system is bound to. Arty records
    /// the caller of this method, which is the spawn call of the actor.
    #[track_caller]
    pub(crate) fn report_end<E>(&self, exit: E, supervisor: Supervisor)
    where
        E: Future<Output = ActorExit> + Send + 'static,
    {
        // Dropping the join handle does not cancel the task.
        let _ = self.spawn_internal_task(None, unaware((exit, supervisor)), run_end_report);
    }

    /// Spawns an internal task on `thread`, or on the worker that this system is bound to.
    #[track_caller]
    pub(crate) fn spawn_internal_task<D, F, R>(&self, thread: Option<Thread>, data: D, run: fn(D) -> F) -> (Thread, JoinHandle<R>)
    where
        D: ThreadAware + Send + 'static,
        F: Future<Output = R> + 'static,
        R: ThreadAware + Send + 'static,
    {
        let thread = thread.unwrap_or_else(|| self.cx.thread().clone());
        let scheduler = self.cx.scheduler();
        // `spawn` keeps `data` as it is. `spawn_at` relocates it to the other worker.
        let completion = if thread == *self.cx.thread() {
            scheduler.spawn(move |_| run(data))
        } else {
            scheduler.spawn_at(&thread, data, run)
        };

        (thread, completion)
    }
}

impl From<&TaskContext> for ActorSystem {
    /// Creates an actor system from the context of an Arty task, as [`ActorSystem::new`] does.
    fn from(cx: &TaskContext) -> Self {
        Self::new(cx)
    }
}

impl ThreadAware for ActorSystem {
    // #[gamma::skip(parameter.default_shadow, tag = "equivalent", reason = "arty::task::Context::relocate ignores its source argument.")]
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        self.cx.relocate(source, destination);
    }
}

async fn run_monitor<E, S, F>(data: Unaware<(E, ActorRef<S>, F)>)
where
    E: Future<Output = ActorExit>,
    S: crate::Message,
    F: FnOnce(ActorExit) -> S,
{
    let (exit, supervisor, notify) = data.into_inner();
    let notice = notify(exit.await);

    if let Err(closed) = supervisor.tell(notice).await {
        // The supervisor mailbox is closed, so no actor is left to read the notice.
        drop(closed);
    }
}

async fn run_end_report<E>(data: Unaware<(E, Supervisor)>)
where
    E: Future<Output = ActorExit>,
{
    let (exit, supervisor) = data.into_inner();
    supervisor.send(ActorEvent::Ended(exit.await)).await;
}

/// Creates the actor from its data, runs [`Actor::on_start`], then runs the
/// actor loop until the inbox closes or the actor requests stop.
///
/// `make` returns the actor itself, or the boxed actor that
/// [`ActorSystem::spawn`] moved to the worker.
///
/// The actor sends [`ActorEvent::Started`] to its supervisor after `on_start`
/// and before the first message.
async fn run<A, D, B>(data: TaskData<A::Message, D, B>) -> Unaware<LoopExit>
where
    A: Actor,
    B: BorrowMut<A>,
{
    let (system, data, local) = data;
    let (mut inbox, make, actor_ref, supervisor) = local.into_inner();
    let mut actor = make(data);
    let actor: &mut A = actor.borrow_mut();
    let timers = inbox.timer_starter(system.clock().clone());
    let mut ctx = Context::new(actor_ref, system, timers);

    actor.on_start(&mut ctx);
    ctx.apply(&inbox);
    if let Some(supervisor) = supervisor {
        supervisor.send(ActorEvent::Started).await;
    }

    while let Some(message) = inbox.recv().await {
        actor.handle(message, &mut ctx).await;
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "A stop from ctx.stop() then never reaches the inbox, so context_stop_reports_stopped waits forever for the exit of the actor.")]
        ctx.apply(&inbox);
    }

    let exit = inbox.exit();
    drop(inbox);
    actor.on_shutdown().await;
    unaware(exit)
}
