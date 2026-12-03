// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Actor spawning and execution on Arty.
//!
//! [`ActorSystem`] owns the default spawn path, the worker choice, and the
//! actor loop used by Enactor.

use std::num::NonZeroUsize;

use arty::core::{Thread, ThreadAware};
use arty::task::{Context as TaskContext, JoinHandle};
use performables::arc::{Arc, PerProcess};
use thread_aware::{Unaware, unaware};
use tick::Clock;

use crate::exit::LoopExit;
use crate::inbox::{Channel, MessageStream};
use crate::registry::{Name, Registry};
use crate::spawn::{ActorBuilder, SpawnedActor};
use crate::{Actor, ActorExit, ActorId, ActorRef, Context, Inbox, Message, NameTakenError};

/// Values moved into the task that runs one actor.
///
/// The task gets the actor system, the actor's inbox, its behavior, and a
/// handle to itself. The behavior is a boxed [`Actor`] or a receive-loop body.
/// When the actor runs on another worker, Arty relocates the system there, so
/// the actor's own spawns that set no thread stay on its worker.
///
/// An actor is boxed: every layer between the spawn call and the actor loop
/// keeps its own slot for these values until the task ends, so an inline actor
/// would be stored once per layer.
pub(crate) type TaskData<M, B> = (ActorSystem, Unaware<(Inbox<M>, B, ActorRef<M>)>);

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
#[derive(Debug, Clone)]
pub struct ActorSystem {
    cx: TaskContext,
    capacity: NonZeroUsize,
    // Every clone, every `bind`, and the system of every spawned actor share
    // this registry on purpose: it is the one set of names for the system, on
    // all workers. Spawns and sends never touch it, so its lock is not on a hot path.
    registry: Arc<Registry, PerProcess>,
}

impl ActorSystem {
    /// Creates an actor system from the context of the current Arty task.
    ///
    /// Actors that you spawn without a thread run on the worker of `cx`.
    /// Mailboxes hold 64 messages until you call
    /// [`with_capacity`](Self::with_capacity). The system starts with an empty
    /// registry of its own.
    #[must_use]
    pub fn new(cx: &TaskContext) -> Self {
        Self {
            cx: cx.clone(),
            capacity: DEFAULT_CAPACITY,
            registry: Arc::new(Registry::default()),
        }
    }

    /// Returns this system, bound to the worker of `cx`.
    ///
    /// A system that reaches another task in some other way, such as through
    /// shared application state, still spawns on the worker that it came from.
    /// Call `bind` in that task to spawn on its worker. The returned system
    /// keeps the settings of this one, such as its mailbox capacity, and it
    /// shares the registry of this one.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::num::NonZeroUsize;
    /// # use enactor::ActorSystem;
    /// # #[arty::main]
    /// # async fn main(cx: arty::task::Context) {
    /// let capacity = NonZeroUsize::new(8).expect("8 is not zero");
    /// let system = ActorSystem::new(&cx).with_capacity(capacity);
    ///
    /// let task = cx.scheduler().spawn(move |cx| async move {
    ///     // Spawn on the worker of this task, with the same capacity.
    ///     let here = system.bind(&cx);
    ///     here.capacity()
    /// });
    ///
    /// assert_eq!(task.await.expect("the task does not panic"), capacity);
    /// # }
    /// ```
    #[must_use]
    pub fn bind(&self, cx: &TaskContext) -> Self {
        Self {
            cx: cx.clone(),
            capacity: self.capacity,
            registry: self.registry.clone(),
        }
    }

    /// Registers `actor` under `name`, so that [`lookup`](Self::lookup) finds it.
    ///
    /// Every clone of this system, every system from [`bind`](Self::bind), and
    /// [`Context::system`] inside the actors of this system share one registry.
    ///
    /// A name belongs to its actor while the actor takes messages. After a stop
    /// or drain request, or when the actor ends, the name is free again, for
    /// example for the new actor that a supervisor starts. The registry drops
    /// such entries at the next registration.
    ///
    /// # Errors
    ///
    /// Returns [`NameTakenError`] if an actor that still takes messages holds
    /// `name`. The actor that you passed keeps running, without a name.
    ///
    /// # Examples
    ///
    /// ```
    /// use enactor::{Actor, ActorSystem, Context, Name};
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
    /// const LOGGER: Name<String> = Name::from_static("logger");
    ///
    /// # #[arty::main]
    /// # async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    /// let system = ActorSystem::new(&cx);
    /// system.register(LOGGER, system.spawn(Logger))?;
    ///
    /// // Code that has the system, or a clone of it, finds the logger by name.
    /// if let Some(logger) = system.lookup(&LOGGER) {
    ///     logger.tell("ready".to_owned()).await?;
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub fn register<M: Message>(&self, name: Name<M>, actor: impl AsRef<ActorRef<M>>) -> Result<(), NameTakenError> {
        self.registry.insert(name, actor.as_ref().clone())
    }

    /// Returns the actor that holds `name`, if it still takes messages.
    ///
    /// The handle sends directly to the actor. It does not look up the name
    /// again for each message. See [`register`](Self::register) for an
    /// example.
    #[must_use]
    pub fn lookup<M: Message>(&self, name: &Name<M>) -> Option<ActorRef<M>> {
        self.registry.get(name)
    }

    /// Sets the mailbox capacity for every later spawn from this system.
    ///
    /// Child actors that spawn through [`Context::system`] use the same
    /// capacity. [`ActorBuilder::capacity`] changes it for one spawn.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::num::NonZeroUsize;
    /// # use enactor::ActorSystem;
    /// # #[arty::main]
    /// # async fn main(cx: arty::task::Context) {
    /// let capacity = NonZeroUsize::new(128).expect("128 is not zero");
    /// let system = ActorSystem::new(&cx).with_capacity(capacity);
    ///
    /// assert_eq!(system.capacity(), capacity);
    /// # }
    /// ```
    #[must_use]
    pub const fn with_capacity(mut self, capacity: NonZeroUsize) -> Self {
        self.capacity = capacity;
        self
    }

    /// Returns the mailbox capacity that spawns from this system use.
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
    /// The returned handle cannot wait for the actor to end. To wait, spawn
    /// with [`builder`](Self::builder), which returns a [`SpawnedActor`].
    ///
    /// See the [`ActorSystem`] example.
    pub fn spawn<A>(&self, actor: A) -> ActorRef<A::Message>
    where
        A: Actor,
    {
        self.dispatch(None, self.capacity, actor, None).0
    }

    /// Spawns an actor written as a receive loop on the worker that this system
    /// is bound to.
    ///
    /// [`ActorBuilder::spawn_with`] describes how the body runs and how it
    /// ends. The [crate docs](crate#receive-loops) have an example.
    pub fn spawn_with<M, F>(&self, body: F) -> ActorRef<M>
    where
        M: Message,
        F: AsyncFnOnce(&mut Inbox<M>, &Context<M>) + Send + 'static,
    {
        self.dispatch_with(None, self.capacity, body, None).0
    }

    /// Starts an [`ActorBuilder`] to set spawn options.
    ///
    /// Use it to set the worker thread, the mailbox capacity, or a message
    /// stream. A builder spawn returns a [`SpawnedActor`], which can also wait for
    /// the actor to end.
    #[must_use]
    pub const fn builder(&self) -> ActorBuilder<'_> {
        ActorBuilder::new(self)
    }

    /// Spawns an actor with the selected thread, inbox capacity, and an
    /// optional stream merged into its inbox.
    pub(crate) fn dispatch<A>(
        &self,
        thread: Option<Thread>,
        capacity: NonZeroUsize,
        actor: A,
        stream: Option<MessageStream<A::Message>>,
    ) -> Dispatched<A::Message>
    where
        A: Actor,
    {
        self.dispatch_task(thread, capacity, stream, Box::new(actor), Self::run::<A>)
    }

    /// Spawns a receive-loop body with the same options as [`dispatch`](Self::dispatch).
    pub(crate) fn dispatch_with<M, F>(
        &self,
        thread: Option<Thread>,
        capacity: NonZeroUsize,
        body: F,
        stream: Option<MessageStream<M>>,
    ) -> Dispatched<M>
    where
        M: Message,
        F: AsyncFnOnce(&mut Inbox<M>, &Context<M>) + Send + 'static,
    {
        self.dispatch_task(thread, capacity, stream, body, Self::run_with::<M, F>)
    }

    fn dispatch_task<M, B, Fut>(
        &self,
        thread: Option<Thread>,
        capacity: NonZeroUsize,
        stream: Option<MessageStream<M>>,
        behavior: B,
        run: fn(TaskData<M, B>) -> Fut,
    ) -> Dispatched<M>
    where
        M: Message,
        B: Send + 'static,
        Fut: Future<Output = Unaware<LoopExit>> + 'static,
    {
        let (message_tx, message_rx) = Channel::bounded(capacity.get());
        let (control_tx, control_rx) = Channel::unbounded();
        let actor_ref = ActorRef::new(ActorId::next(), message_tx, control_tx);
        let inbox = Inbox::new(message_rx, control_rx, stream);
        let data: TaskData<M, B> = (self.clone(), unaware((inbox, behavior, actor_ref.clone())));

        let (thread, completion) = self.spawn_internal_task(thread, data, run);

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
    pub fn monitor<M, S, F>(&self, actor: &SpawnedActor<M>, supervisor: &ActorRef<S>, notify: F)
    where
        M: crate::Message,
        S: crate::Message,
        F: FnOnce(ActorExit) -> S + Send + 'static,
    {
        let data = unaware((actor.exit(), supervisor.clone(), notify));
        // Dropping the join handle does not cancel the monitor task.
        let _ = self.spawn_internal_task(None, data, Self::run_monitor);
    }

    /// Spawns an internal task on `thread`, or on the worker that this system is bound to.
    pub(crate) fn spawn_internal_task<D, F, R>(&self, thread: Option<Thread>, data: D, run: fn(D) -> F) -> (Thread, JoinHandle<R>)
    where
        D: ThreadAware + Send + 'static,
        F: Future<Output = R> + 'static,
        R: ThreadAware + Send + 'static,
    {
        let thread = thread.unwrap_or_else(|| self.cx.thread().clone());
        let scheduler = self.cx.scheduler();
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "spawn_at to the current worker runs the task on the same worker. spawn only skips the dispatcher queue.")]
        let completion = if thread == *self.cx.thread() {
            scheduler.spawn(move |_| run(data))
        } else {
            scheduler.spawn_at(&thread, data, run)
        };

        (thread, completion)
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

    /// Runs the actor loop until the inbox closes or the actor requests stop.
    pub(crate) async fn run<A>(data: TaskData<A::Message, Box<A>>) -> Unaware<LoopExit>
    where
        A: Actor,
    {
        let (system, local) = data;
        let (mut inbox, mut actor, actor_ref) = local.into_inner();
        let timers = inbox.timer_starter();
        let mut ctx = Context::new(actor_ref, system, timers);

        while let Ok(message) = inbox.recv().await {
            actor.handle(message, &mut ctx).await;
            ctx.apply(&inbox);
        }

        let exit = inbox.exit();
        drop(inbox);
        actor.on_shutdown().await;
        unaware(exit)
    }

    /// Runs a receive-loop body until it returns.
    pub(crate) async fn run_with<M, F>(data: TaskData<M, F>) -> Unaware<LoopExit>
    where
        M: Message,
        F: AsyncFnOnce(&mut Inbox<M>, &Context<M>),
    {
        let (system, local) = data;
        let (mut inbox, body, actor_ref) = local.into_inner();
        let timers = inbox.timer_starter();
        let ctx = Context::new(actor_ref, system, timers);

        body(&mut inbox, &ctx).await;

        unaware(inbox.finish())
    }
}

impl From<&TaskContext> for ActorSystem {
    /// Creates an actor system from the context of an Arty task, as [`ActorSystem::new`] does.
    fn from(cx: &TaskContext) -> Self {
        Self::new(cx)
    }
}

impl ThreadAware for ActorSystem {
    // Only the task context moves to the new worker. The registry stays shared
    // by every worker on purpose; see its field.
    // #[gamma::skip(parameter.default_shadow, tag = "equivalent", reason = "arty::task::Context::relocate ignores its source argument.")]
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        self.cx.relocate(source, destination);
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::{ActorSystem, TaskData};
    use crate::{Actor, Context};

    /// State size that would dominate every task layer if it were stored inline.
    const LARGE_STATE: usize = 4096;

    struct LargeActor {
        state: [u8; LARGE_STATE],
    }

    impl Actor for LargeActor {
        type Message = ();

        async fn handle(&mut self, (): (), _ctx: &mut Context<()>) {
            self.state[0] = self.state[0].wrapping_add(1);
        }
    }

    fn returned_future_size<D, F>(_: fn(D) -> F) -> usize {
        size_of::<F>()
    }

    #[test]
    fn task_layers_hold_the_actor_by_pointer() {
        let data = size_of::<TaskData<(), Box<LargeActor>>>();
        assert!(data < LARGE_STATE / 8, "spawn data holds the actor inline: {data} bytes");

        let run = returned_future_size(ActorSystem::run::<LargeActor>);
        assert!(run < LARGE_STATE / 4, "the actor loop holds the actor inline: {run} bytes");
    }
}
