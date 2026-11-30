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
use thread_aware::{Unaware, unaware};
use tick::{Clock, Timer};

use crate::exit::LoopExit;
use crate::inbox::{Channel, MessageStream};
use crate::spawn::{ActorSpawner, ActorWithPlacement};
use crate::{Actor, ActorExit, ActorId, ActorRef, Context, Inbox, Message, Placement, PlacementToken, TaskMeta};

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

/// Default capacity for actor inboxes.
const DEFAULT_CAPACITY: NonZeroUsize = NonZeroUsize::new(31).expect("literal is non-zero");

/// Runtime used to spawn actors onto the Arty scheduler.
///
/// Clones share the same Arty runtime and the same worker rotation for
/// [`Placement::Any`].
#[derive(Debug, Clone)]
pub struct ActorRuntime {
    cx: TaskContext,
    next_worker: Arc<AtomicUsize>,
    inbox_capacity: NonZeroUsize,
}

impl ActorRuntime {
    /// Builds an [`ActorRuntime`] from the context of the current Arty task.
    ///
    /// Actors spawned without a placement run on the worker of `cx`.
    #[must_use]
    pub fn from_builtins(cx: &TaskContext) -> Self {
        Self {
            cx: cx.clone(),
            next_worker: Arc::new(AtomicUsize::new(0)),
            inbox_capacity: DEFAULT_CAPACITY,
        }
    }

    /// Sets the default data inbox limit for actors subsequently spawned by this runtime.
    ///
    /// Child actors that spawn through [`Context::runtime`] use the same limit.
    #[must_use]
    pub const fn with_inbox_capacity(mut self, capacity: NonZeroUsize) -> Self {
        self.inbox_capacity = capacity;
        self
    }

    /// Returns the data inbox limit used unless a spawn explicitly overrides it.
    #[must_use]
    pub const fn inbox_capacity(&self) -> NonZeroUsize {
        self.inbox_capacity
    }

    /// Spawns an actor on the current core.
    pub fn spawn<A>(&self, actor: A) -> ActorRef<A::Message>
    where
        A: Actor,
    {
        self.dispatch(None, self.inbox_capacity.get(), actor, None).0
    }

    /// Spawns an actor written as a receive loop on the current core.
    ///
    /// [`ActorSpawner::spawn_with`] describes how the body runs and how it ends.
    pub fn spawn_with<M, F>(&self, body: F) -> ActorRef<M>
    where
        M: Message,
        F: AsyncFnOnce(&mut Inbox<M>, &Context<M>) + Send + 'static,
    {
        self.dispatch_with(None, self.inbox_capacity.get(), body, None).0
    }

    /// Spawns an actor on a runtime-selected core and returns its placement token.
    ///
    /// Use the token to co-locate related actors or Arty tasks on the same worker thread.
    pub fn spawn_anywhere<A>(&self, actor: A) -> ActorWithPlacement<A::Message>
    where
        A: Actor,
    {
        self.builder().with_meta(Placement::Any).spawn(actor)
    }

    /// Starts an [`ActorSpawner`] for non-default placement or inbox capacity.
    #[must_use]
    pub const fn builder(&self) -> ActorSpawner<'_> {
        ActorSpawner::new(self)
    }

    /// Spawns an actor with the selected placement, inbox capacity, and an
    /// optional stream merged into its inbox.
    pub(crate) fn dispatch<A>(
        &self,
        task_meta: Option<TaskMeta>,
        capacity: usize,
        actor: A,
        stream: Option<MessageStream<A::Message>>,
    ) -> Dispatched<A::Message>
    where
        A: Actor,
    {
        self.dispatch_task(task_meta, capacity, stream, Box::new(actor), Self::run::<A>)
    }

    /// Spawns a receive-loop body with the same options as [`dispatch`](Self::dispatch).
    pub(crate) fn dispatch_with<M, F>(
        &self,
        task_meta: Option<TaskMeta>,
        capacity: usize,
        body: F,
        stream: Option<MessageStream<M>>,
    ) -> Dispatched<M>
    where
        M: Message,
        F: AsyncFnOnce(&mut Inbox<M>, &Context<M>) + Send + 'static,
    {
        self.dispatch_task(task_meta, capacity, stream, body, Self::run_with::<M, F>)
    }

    fn dispatch_task<M, B, Fut>(
        &self,
        task_meta: Option<TaskMeta>,
        capacity: usize,
        stream: Option<MessageStream<M>>,
        behavior: B,
        run: fn(TaskData<M, B>) -> Fut,
    ) -> Dispatched<M>
    where
        M: Message,
        B: Send + 'static,
        Fut: Future<Output = Unaware<LoopExit>> + 'static,
    {
        let (message_tx, message_rx) = Channel::bounded(capacity);
        let (control_tx, control_rx) = Channel::unbounded();
        let actor_ref = ActorRef::new(ActorId::next(), message_tx, control_tx);
        let inbox = Inbox::new(message_rx, control_rx, stream);
        let data: TaskData<M, B> = (self.clone(), unaware((inbox, behavior, actor_ref.clone())));

        let (placement, completion) = self.spawn_internal_task(task_meta, data, run);

        (actor_ref, placement, completion)
    }

    /// Sends a message to an actor after every interval.
    ///
    /// The timer runs on the actor's worker thread. Each tick waits for mailbox
    /// capacity before the timer starts its next interval.
    pub fn send_interval<M, F>(&self, actor: &ActorWithPlacement<M>, clock: &Clock, interval: Duration, make_message: F)
    where
        M: crate::Message,
        F: Fn() -> M + Send + 'static,
    {
        let data = (clock.clone(), unaware((interval, make_message, actor.actor().clone())));
        // Dropping the join handle does not cancel the timer task.
        let _ = self.spawn_internal_task(
            Some(Placement::SameThreadAs(actor.placement()).into()),
            data,
            Self::run_interval::<M, F>,
        );
    }

    /// Tells `supervisor` how `actor` ended, once it ends.
    ///
    /// `notify` turns the [`ActorExit`] into a supervisor message. The notice
    /// waits for mailbox capacity, so a full supervisor mailbox delays it but
    /// does not drop it. If the supervisor mailbox is closed, the notice is
    /// dropped, because no actor is left to receive it.
    ///
    /// Each call sends exactly one notice, even when `actor` has already ended.
    /// Two calls on the same actor send two notices. The monitor is a task on
    /// the worker of this runtime, and it ends after it sends its notice.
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
        task_meta: Option<TaskMeta>,
        data: D,
        run: fn(D) -> F,
    ) -> (PlacementToken, JoinHandle<R>)
    where
        D: ThreadAware + Send + 'static,
        F: Future<Output = R> + 'static,
        R: ThreadAware + Send + 'static,
    {
        let thread = self.select_worker(task_meta);
        let scheduler = self.cx.scheduler();
        let completion = if thread == *self.cx.thread() {
            scheduler.spawn(move |_| run(data))
        } else {
            scheduler.spawn_at(&thread, data, run)
        };

        (PlacementToken::from(thread), completion)
    }

    fn select_worker(&self, task_meta: Option<TaskMeta>) -> Thread {
        match task_meta.map(TaskMeta::into_placement) {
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

    async fn run_interval<M, F>(data: (Clock, Unaware<(Duration, F, ActorRef<M>)>))
    where
        M: crate::Message,
        F: Fn() -> M + Send + 'static,
    {
        let (clock, timer_data) = data;
        let (interval, make_message, actor) = timer_data.into_inner();
        let mut timer = Timer::new(&clock, interval);

        loop {
            let _tick = timer.next().await;
            if actor.tell(make_message()).await.is_err() {
                break;
            }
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
