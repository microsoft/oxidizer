// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Actor spawning and execution on Arty.
//!
//! [`ActorRuntime`] owns the default spawn path, placement selection, and actor
//! loop used by Enactor.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use arty::core::{Thread, ThreadAware};
use arty::task::{Context as TaskContext, JoinHandle};
use futures::future::select;
use thread_aware::{Unaware, unaware};
use tick::{Clock, Timer};

use crate::exit::LoopExit;
use crate::inbox::{Channel, MessageStream};
use crate::spawn::{ActorSpawner, ActorWithPlacement};
use crate::{Actor, ActorExit, ActorId, ActorRef, Context, Inbox, Message, Placement, PlacementToken};

/// Values moved into the task that runs one actor.
///
/// The task gets a runtime, the actor's inbox, its behavior, and a handle to
/// itself. The behavior is a boxed [`Actor`] or a receive-loop body. When the
/// actor runs on another worker, Arty relocates the runtime there, so the
/// actor's own spawns with no placement stay on its worker.
///
/// An actor is boxed: every layer between the spawn call and the actor loop
/// keeps its own slot for these values until the task ends, so an inline actor
/// would be stored once per layer.
pub(crate) type TaskData<M, B> = (ActorRuntime, Unaware<(Inbox<M>, B, ActorRef<M>)>);

/// A spawned actor: its handle, its worker, and its task.
pub(crate) type Dispatched<M> = (ActorRef<M>, PlacementToken, JoinHandle<Unaware<LoopExit>>);

/// Values moved into the timer task of [`ActorRuntime::send_interval`]: the
/// clock, the interval, the message factory, the actor, and the end of the actor.
type IntervalData<M, F, E> = (Clock, Unaware<(Duration, F, ActorRef<M>, E)>);

/// Default capacity for actor inboxes.
///
/// A busy mailbox keeps its storage after it empties, so a large default costs
/// memory in every actor. 31 keeps that cost small while still letting a
/// sender run ahead of the actor by a few messages.
const DEFAULT_CAPACITY: NonZeroUsize = NonZeroUsize::new(31).expect("literal is non-zero");

/// Spawns actors onto the workers of an Arty runtime.
///
/// Create one from the [`Context`](arty::task::Context) of an Arty task. A
/// spawn with no placement runs the actor on the worker of that task.
///
/// A clone is cheap. Clones use the same Arty runtime and take turns through
/// the same worker list for [`Placement::Any`]. Inside a handler,
/// [`Context::runtime`] gives a runtime for the worker of the actor.
///
/// # Examples
///
/// ```
/// use enactor::{Actor, ActorRef, ActorRuntime, Context};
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
///     let runtime = ActorRuntime::new(&cx);
///     let printer: ActorRef<String> = runtime.spawn(Printer);
///
///     printer.tell("hello".to_owned()).await?;
///     printer.drain().await?;
///     Ok(())
/// }
/// ```
#[derive(Debug, Clone)]
pub struct ActorRuntime {
    cx: TaskContext,
    next_worker: Arc<AtomicUsize>,
    inbox_capacity: NonZeroUsize,
}

impl ActorRuntime {
    /// Creates a runtime from the context of the current Arty task.
    ///
    /// Actors that you spawn with no placement run on the worker of `cx`.
    /// Mailboxes hold 31 messages until you call
    /// [`with_inbox_capacity`](Self::with_inbox_capacity).
    #[must_use]
    pub fn new(cx: &TaskContext) -> Self {
        Self {
            cx: cx.clone(),
            next_worker: Arc::new(AtomicUsize::new(0)),
            inbox_capacity: DEFAULT_CAPACITY,
        }
    }

    /// Sets the mailbox capacity for every later spawn from this runtime.
    ///
    /// Child actors that spawn through [`Context::runtime`] use the same
    /// capacity. [`ActorSpawner::capacity`] changes it for one spawn.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::num::NonZeroUsize;
    /// # use enactor::ActorRuntime;
    /// # #[arty::main]
    /// # async fn main(cx: arty::task::Context) {
    /// let capacity = NonZeroUsize::new(128).expect("128 is not zero");
    /// let runtime = ActorRuntime::new(&cx).with_inbox_capacity(capacity);
    ///
    /// assert_eq!(runtime.inbox_capacity(), capacity);
    /// # }
    /// ```
    #[must_use]
    pub const fn with_inbox_capacity(mut self, capacity: NonZeroUsize) -> Self {
        self.inbox_capacity = capacity;
        self
    }

    /// Returns the mailbox capacity that spawns from this runtime use.
    #[must_use]
    pub const fn inbox_capacity(&self) -> NonZeroUsize {
        self.inbox_capacity
    }

    /// Spawns an actor on the worker of this runtime.
    ///
    /// The returned handle cannot wait for the actor to end. To wait, spawn
    /// with [`builder`](Self::builder), which returns an [`ActorWithPlacement`].
    ///
    /// See the [`ActorRuntime`] example.
    pub fn spawn<A>(&self, actor: A) -> ActorRef<A::Message>
    where
        A: Actor,
    {
        self.dispatch(None, self.inbox_capacity, actor, None).0
    }

    /// Spawns an actor written as a receive loop on the worker of this runtime.
    ///
    /// [`ActorSpawner::spawn_with`] describes how the body runs and how it
    /// ends. The [crate docs](crate#receive-loops) have an example.
    pub fn spawn_with<M, F>(&self, body: F) -> ActorRef<M>
    where
        M: Message,
        F: AsyncFnOnce(&mut Inbox<M>, &Context<M>) + Send + 'static,
    {
        self.dispatch_with(None, self.inbox_capacity, body, None).0
    }

    /// Spawns an actor on a worker that the runtime picks.
    ///
    /// Each such spawn takes the next worker in turn. Use
    /// [`ActorWithPlacement::placement`] of the result to put related actors
    /// on the same worker.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{Actor, ActorRuntime, Context, Placement};
    /// # struct Shard;
    /// # impl Actor for Shard {
    /// #     type Message = u64;
    /// #     async fn handle(&mut self, _key: u64, _ctx: &mut Context<u64>) {}
    /// # }
    /// # #[arty::main]
    /// # async fn main(cx: arty::task::Context) {
    /// let runtime = ActorRuntime::new(&cx);
    /// let shard = runtime.spawn_anywhere(Shard);
    ///
    /// // Put a second actor next to the first one.
    /// let replica = runtime
    ///     .builder()
    ///     .placement(Placement::SameThreadAs(shard.placement().clone()))
    ///     .spawn(Shard);
    /// assert_eq!(replica.placement(), shard.placement());
    /// # }
    /// ```
    pub fn spawn_anywhere<A>(&self, actor: A) -> ActorWithPlacement<A::Message>
    where
        A: Actor,
    {
        self.builder().placement(Placement::Any).spawn(actor)
    }

    /// Starts an [`ActorSpawner`] to set spawn options.
    ///
    /// Use it for a placement, a mailbox capacity, or a message stream. A
    /// builder spawn returns an [`ActorWithPlacement`], which can also wait for
    /// the actor to end.
    #[must_use]
    pub const fn builder(&self) -> ActorSpawner<'_> {
        ActorSpawner::new(self)
    }

    /// Spawns an actor with the selected placement, inbox capacity, and an
    /// optional stream merged into its inbox.
    pub(crate) fn dispatch<A>(
        &self,
        placement: Option<Placement>,
        capacity: NonZeroUsize,
        actor: A,
        stream: Option<MessageStream<A::Message>>,
    ) -> Dispatched<A::Message>
    where
        A: Actor,
    {
        self.dispatch_task(placement, capacity, stream, Box::new(actor), Self::run::<A>)
    }

    /// Spawns a receive-loop body with the same options as [`dispatch`](Self::dispatch).
    pub(crate) fn dispatch_with<M, F>(
        &self,
        placement: Option<Placement>,
        capacity: NonZeroUsize,
        body: F,
        stream: Option<MessageStream<M>>,
    ) -> Dispatched<M>
    where
        M: Message,
        F: AsyncFnOnce(&mut Inbox<M>, &Context<M>) + Send + 'static,
    {
        self.dispatch_task(placement, capacity, stream, body, Self::run_with::<M, F>)
    }

    fn dispatch_task<M, B, Fut>(
        &self,
        placement: Option<Placement>,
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

        let (placement, completion) = self.spawn_internal_task(placement, data, run);

        (actor_ref, placement, completion)
    }

    /// Sends a new message to an actor at a fixed interval.
    ///
    /// `make_message` builds each message. A timer task on the worker of the
    /// actor sends it every `interval`, measured by `clock`. Each send waits
    /// for mailbox space before the next interval starts, so a slow actor
    /// slows the timer and the messages do not pile up. The timer ends when the
    /// actor ends, and it then drops `make_message`.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::time::Duration;
    /// # use enactor::{Actor, ActorRuntime, Context};
    /// enum Message {
    ///     Flush,
    /// }
    ///
    /// struct Buffer;
    ///
    /// impl Actor for Buffer {
    ///     type Message = Message;
    ///
    ///     async fn handle(&mut self, _message: Message, _ctx: &mut Context<Message>) {}
    /// }
    ///
    /// # #[arty::main]
    /// # async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    /// let runtime = ActorRuntime::new(&cx);
    /// let buffer = runtime.builder().spawn(Buffer);
    ///
    /// // Flush the buffer every second until it stops.
    /// runtime.send_interval(&buffer, cx.clock(), Duration::from_secs(1), || Message::Flush);
    /// buffer.stop().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn send_interval<M, F>(&self, actor: &ActorWithPlacement<M>, clock: &Clock, interval: Duration, make_message: F)
    where
        M: crate::Message,
        F: Fn() -> M + Send + 'static,
    {
        let data = (
            clock.clone(),
            unaware((interval, make_message, actor.actor().clone(), actor.exit())),
        );
        // Dropping the join handle does not cancel the timer task.
        let _ = self.spawn_internal_task(Some(Placement::SameThreadAs(actor.placement().clone())), data, Self::run_interval);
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
    /// the worker of this runtime, and it ends after it sends its notice.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{Actor, ActorExit, ActorRef, ActorRuntime, Context};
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
    ///             let runtime = ctx.runtime();
    ///             let worker = runtime.builder().spawn(Worker);
    ///             runtime.monitor(&worker, ctx.actor_ref(), Notice::WorkerEnded);
    ///             self.worker = worker.into();
    ///         }
    ///     }
    /// }
    /// ```
    pub fn monitor<M, S, F>(&self, actor: &ActorWithPlacement<M>, supervisor: &ActorRef<S>, notify: F)
    where
        M: crate::Message,
        S: crate::Message,
        F: FnOnce(ActorExit) -> S + Send + 'static,
    {
        let data = unaware((actor.exit(), supervisor.clone(), notify));
        // Dropping the join handle does not cancel the monitor task.
        let _ = self.spawn_internal_task(None, data, Self::run_monitor);
    }

    /// Spawns an internal runtime task with the same placement options as actors.
    pub(crate) fn spawn_internal_task<D, F, R>(
        &self,
        placement: Option<Placement>,
        data: D,
        run: fn(D) -> F,
    ) -> (PlacementToken, JoinHandle<R>)
    where
        D: ThreadAware + Send + 'static,
        F: Future<Output = R> + 'static,
        R: ThreadAware + Send + 'static,
    {
        let thread = self.select_worker(placement);
        let scheduler = self.cx.scheduler();
        let completion = if thread == *self.cx.thread() {
            scheduler.spawn(move |_| run(data))
        } else {
            scheduler.spawn_at(&thread, data, run)
        };

        (PlacementToken::from(thread), completion)
    }

    fn select_worker(&self, placement: Option<Placement>) -> Thread {
        match placement {
            None => self.cx.thread().clone(),
            Some(Placement::SameThreadAs(token)) => token.thread().clone(),
            Some(Placement::Any) => {
                let mut workers = self.cx.control().workers();
                let index = self.next_worker.fetch_add(1, Ordering::Relaxed) % workers.len();
                workers
                    .nth(index)
                    .expect("the index is reduced modulo the snapshot length, and a snapshot is never empty")
            }
        }
    }

    async fn run_interval<M, F, E>(data: IntervalData<M, F, E>)
    where
        M: crate::Message,
        F: Fn() -> M + Send + 'static,
        E: Future<Output = ActorExit> + Send,
    {
        let (clock, timer_data) = data;
        let (interval, make_message, actor, exit) = timer_data.into_inner();
        let mut timer = Timer::new(&clock, interval);

        let ticks = async move {
            loop {
                let _tick = timer.next().await;
                if actor.tell(make_message()).await.is_err() {
                    break;
                }
            }
        };
        // End with the actor, so the timer task does not keep `make_message`
        // and the actor handle until a tick that can be far away.
        futures::pin_mut!(ticks, exit);
        let _first_to_finish = select(ticks, exit).await;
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
        let (runtime, local) = data;
        let (mut inbox, mut actor, actor_ref) = local.into_inner();
        let mut ctx = Context::new(actor_ref, runtime);

        while let Ok(message) = inbox.recv().await {
            actor.handle(message, &mut ctx).await;

            if ctx.apply(&inbox) {
                break;
            }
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
        let (runtime, local) = data;
        let (mut inbox, body, actor_ref) = local.into_inner();
        let ctx = Context::new(actor_ref, runtime);

        body(&mut inbox, &ctx).await;

        unaware(inbox.finish())
    }
}

impl ThreadAware for ActorRuntime {
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        self.cx.relocate(source, destination);
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::{ActorRuntime, TaskData};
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

        let run = returned_future_size(ActorRuntime::run::<LargeActor>);
        assert!(run < LARGE_STATE / 4, "the actor loop holds the actor inline: {run} bytes");
    }
}
