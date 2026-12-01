// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Builder for actor spawn options.

use std::any::Any;
use std::fmt;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arty::core::Thread;
use arty::task::{JoinError, JoinHandle};
use futures::future::{BoxFuture, Either, Shared, select};
use futures::{FutureExt, Stream};
use thread_aware::Unaware;
use tick::Clock;

use crate::exit::LoopExit;
use crate::inbox::MessageStream;
use crate::runtime::{ActorRuntime, Dispatched};
use crate::{
    Actor, ActorExit, ActorId, ActorRef, AskError, CompletionTimeoutError, Context, Inbox, Message, Reply, TellError, TryTellError,
};

/// Completion of an actor task, shared by every clone of its handle.
type Completion = Shared<BoxFuture<'static, Outcome>>;

/// Converts an Arty join handle into a completion that every waiter can observe.
fn completion(task: JoinHandle<Unaware<LoopExit>>) -> Completion {
    task.map(Outcome::from_join).boxed().shared()
}

/// How an actor task ended, as seen by every waiter.
#[derive(Debug, Clone)]
enum Outcome {
    /// The actor loop returned.
    Returned(LoopExit),
    /// The actor task panicked.
    Panicked(PanicPayload),
    /// The runtime canceled or rejected the actor task.
    Aborted,
}

impl Outcome {
    fn from_join(result: Result<Unaware<LoopExit>, JoinError>) -> Self {
        match result {
            Ok(exit) => Self::Returned(exit.into_inner()),
            Err(error) => match error.into_panic() {
                Some(payload) => Self::Panicked(PanicPayload::new(payload)),
                // Arty reports a task that shutdown canceled, or that it rejected, without a payload.
                None => Self::Aborted,
            },
        }
    }

    fn exit(&self) -> ActorExit {
        match self {
            Self::Returned(exit) => ActorExit::from(*exit),
            Self::Panicked(_) => ActorExit::Panicked,
            Self::Aborted => ActorExit::Aborted,
        }
    }
}

/// The payload of an actor panic, kept for the first waiter that resumes it.
#[derive(Debug, Clone)]
struct PanicPayload(Arc<Mutex<Option<Box<dyn Any + Send>>>>);

impl PanicPayload {
    fn new(payload: Box<dyn Any + Send>) -> Self {
        Self(Arc::new(Mutex::new(Some(payload))))
    }

    /// Resumes the actor panic in the first caller. Later callers get a new panic.
    #[expect(
        clippy::panic,
        reason = "wait_for_completion documents that later waiters panic after an actor panic"
    )]
    fn resume(&self) -> ! {
        let payload = self
            .0
            .lock()
            .expect("the lock is held only to take the payload, which cannot panic")
            .take();
        match payload {
            Some(payload) => std::panic::resume_unwind(payload),
            None => panic!("the actor panicked, and another waiter received the panic payload"),
        }
    }
}

/// Builder state: no message stream is set.
#[derive(Debug)]
pub struct NoStream;

/// Builder state: a message stream is set. See [`ActorSpawner::stream`].
pub struct WithStream<M: Message>(MessageStream<M>);

impl<M: Message> fmt::Debug for WithStream<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WithStream").finish_non_exhaustive()
    }
}

/// An actor handle that also knows the worker and can wait for the end.
///
/// Every spawn from [`ActorSpawner`] returns this handle. It has the same
/// messaging methods as [`ActorRef`], and each returns the same future as the
/// [`ActorRef`] method, with no extra wrapper. It adds three things:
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
/// use std::time::Duration;
///
/// use enactor::{Actor, ActorExit, ActorRuntime, Context};
///
/// struct Job;
///
/// impl Actor for Job {
///     type Message = u32;
///
///     async fn handle(&mut self, _step: u32, _ctx: &mut Context<u32>) {}
/// }
///
/// # #[arty::main]
/// # async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
/// let job = ActorRuntime::new(&cx).builder().spawn(Job);
///
/// job.tell(1).await?;
/// job.drain().await?;
/// job.wait_for_completion(cx.clock(), Duration::from_secs(5)).await?;
/// assert_eq!(job.exit().await, ActorExit::Drained);
/// # Ok(())
/// # }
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
    fn new((actor, thread, task): Dispatched<M>) -> Self {
        Self {
            actor,
            thread,
            completion: completion(task),
        }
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
    /// Returns [`TryTellError::Full`] or [`TryTellError::Closed`] with the message.
    pub fn try_tell(&self, message: M) -> Result<(), TryTellError<M>> {
        self.actor.try_tell(message)
    }

    /// Sends a request and waits for the answer, as [`ActorRef::ask`] does.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`ActorRef::ask`].
    pub fn ask<R>(&self, variant: fn(Reply<R>) -> M) -> impl Future<Output = Result<R, AskError>>
    where
        R: Send + 'static,
    {
        self.actor.ask(variant)
    }

    /// Sends a request with one data field and waits for the answer, as [`ActorRef::ask_with`] does.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`ActorRef::ask`].
    pub fn ask_with<A, R>(&self, variant: fn(A, Reply<R>) -> M, payload: A) -> impl Future<Output = Result<R, AskError>>
    where
        A: Send + 'static,
        R: Send + 'static,
    {
        self.actor.ask_with(variant, payload)
    }

    /// Sends a request and waits at most `timeout`, as [`ActorRef::ask_timeout`] does.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`ActorRef::ask_timeout`].
    pub fn ask_timeout<R>(&self, variant: fn(Reply<R>) -> M, clock: &Clock, timeout: Duration) -> impl Future<Output = Result<R, AskError>>
    where
        R: Send + 'static,
    {
        self.actor.ask_timeout(variant, clock, timeout)
    }

    /// Sends a request with one data field and waits at most `timeout`, as [`ActorRef::ask_with_timeout`] does.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`ActorRef::ask_with_timeout`].
    pub fn ask_with_timeout<A, R>(
        &self,
        variant: fn(A, Reply<R>) -> M,
        payload: A,
        clock: &Clock,
        timeout: Duration,
    ) -> impl Future<Output = Result<R, AskError>>
    where
        A: Send + 'static,
        R: Send + 'static,
    {
        self.actor.ask_with_timeout(variant, payload, clock, timeout)
    }

    /// Sends `message` and waits for `rx` within one deadline.
    ///
    /// This method supports [`ask_t!`](macro@crate::ask_t) and is not public API.
    #[doc(hidden)]
    pub fn ask_message_timeout<R>(
        &self,
        message: M,
        rx: oneshot::Receiver<R>,
        clock: &Clock,
        timeout: Duration,
    ) -> impl Future<Output = Result<R, AskError>> {
        self.actor.ask_message_timeout(message, rx, clock, timeout)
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
    /// Pass a clone to [`ActorSpawner::thread`] to put another actor on the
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
    /// actor already ended, the method returns `Ok(())` even with a zero
    /// timeout. Clones can wait at the same time with different deadlines. A
    /// wait that times out or that you drop does not affect the actor, and a
    /// later wait can still see the end.
    ///
    /// The method returns `Ok(())` for every end except a panic, including an
    /// abort by the runtime. Use [`exit`](Self::exit) to learn how the actor
    /// ended.
    ///
    /// # Errors
    ///
    /// Returns [`CompletionTimeoutError`] if the actor did not end within
    /// `timeout`. Treat the shutdown as incomplete. A later call can still
    /// see the end.
    ///
    /// # Panics
    ///
    /// If a handler panicked, the first waiter panics again with the original
    /// panic payload. Later waiters panic with a message that says another
    /// waiter received the payload. [`exit`](Self::exit) never panics.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::time::Duration;
    /// # use enactor::{SpawnedActor, CompletionTimeoutError};
    /// # use tick::Clock;
    /// // Give the writer 10 seconds to save its queue.
    /// async fn shut_down(
    ///     writer: &SpawnedActor<Vec<u8>>,
    ///     clock: &Clock,
    /// ) -> Result<(), CompletionTimeoutError> {
    ///     // An error means that the writer already left its message loop.
    ///     let _ = writer.drain().await;
    ///     writer
    ///         .wait_for_completion(clock, Duration::from_secs(10))
    ///         .await
    /// }
    /// ```
    pub async fn wait_for_completion(&self, clock: &Clock, timeout: Duration) -> Result<(), CompletionTimeoutError> {
        let completion = self.completion.clone();
        let deadline = clock.delay(timeout);
        futures::pin_mut!(completion, deadline);
        match select(completion, deadline).await {
            Either::Left((outcome, _)) => match outcome {
                Outcome::Returned(_) | Outcome::Aborted => Ok(()),
                Outcome::Panicked(payload) => payload.resume(),
            },
            Either::Right(_) => Err(CompletionTimeoutError::new(timeout)),
        }
    }

    /// Waits for the actor to end, and tells how it ended.
    ///
    /// The future has no deadline. It never panics, even after a handler
    /// panic, which it reports as [`ActorExit::Panicked`]. The panic payload
    /// stays for [`wait_for_completion`](Self::wait_for_completion). Every
    /// clone and every later call returns the same value. Waiting does not stop
    /// the actor.
    ///
    /// The future does not borrow the handle, so you can move it into another
    /// task.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{ActorExit, SpawnedActor};
    /// async fn report(worker: &SpawnedActor<u32>) {
    ///     match worker.exit().await {
    ///         ActorExit::Panicked => eprintln!("worker {} panicked", worker.id()),
    ///         exit => println!("worker {}: {exit}", worker.id()),
    ///     }
    /// }
    /// ```
    pub fn exit(&self) -> impl Future<Output = ActorExit> + Send + 'static {
        self.completion.clone().map(|outcome| outcome.exit())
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

/// Sets spawn options for one actor.
///
/// Get a builder from [`ActorRuntime::builder`]. Set the options you need,
/// then call `spawn` for an [`Actor`] or `spawn_with` for a receive loop.
/// Each spawn returns a [`SpawnedActor`].
///
/// | Option | Default |
/// | --- | --- |
/// | [`thread`](Self::thread) | The worker of the runtime |
/// | [`capacity`](Self::capacity) | [`ActorRuntime::capacity`] |
/// | [`stream`](Self::stream) | No stream |
///
/// # Examples
///
/// ```
/// use std::num::NonZeroUsize;
///
/// use enactor::{Actor, ActorRuntime, Context};
///
/// struct Indexer;
///
/// impl Actor for Indexer {
///     type Message = String;
///
///     async fn handle(&mut self, _document: String, _ctx: &mut Context<String>) {}
/// }
///
/// # #[arty::main]
/// # async fn main(cx: arty::task::Context) {
/// // Run the indexer on the last worker of the Arty runtime.
/// let worker = cx
///     .control()
///     .workers()
///     .last()
///     .expect("a runtime has at least one worker");
/// let indexer = ActorRuntime::new(&cx)
///     .builder()
///     .thread(worker)
///     .capacity(NonZeroUsize::new(1024).expect("1024 is not zero"))
///     .spawn(Indexer);
/// # let _ = indexer;
/// # }
/// ```
// The `S` type parameter tracks whether a stream has been attached, so
// [`stream`](Self::stream) is available only before one is set.
pub struct ActorSpawner<'rt, S = NoStream> {
    runtime: &'rt ActorRuntime,
    thread: Option<Thread>,
    capacity: NonZeroUsize,
    stream: S,
}

impl<S: fmt::Debug> fmt::Debug for ActorSpawner<'_, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActorSpawner")
            .field("thread", &self.thread)
            .field("capacity", &self.capacity)
            .field("stream", &self.stream)
            .finish_non_exhaustive()
    }
}

impl<'rt> ActorSpawner<'rt, NoStream> {
    /// Initializes the builder.
    pub(crate) const fn new(runtime: &'rt ActorRuntime) -> Self {
        Self {
            runtime,
            thread: None,
            capacity: runtime.capacity(),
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
    /// # use enactor::{Actor, ActorRuntime, Context};
    /// # struct Summer(u32);
    /// # impl Actor for Summer {
    /// #     type Message = u32;
    /// #     async fn handle(&mut self, value: u32, _ctx: &mut Context<u32>) { self.0 += value; }
    /// # }
    /// # #[arty::main]
    /// # async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    /// let summer = ActorRuntime::new(&cx)
    ///     .builder()
    ///     .stream(futures::stream::iter([1_u32, 2, 3]))
    ///     .spawn(Summer(0));
    ///
    /// // Senders can still use the mailbox.
    /// summer.tell(10).await?;
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn stream<M, St>(self, stream: St) -> ActorSpawner<'rt, WithStream<M>>
    where
        M: Message,
        St: Stream<Item = M> + Send + 'static,
    {
        ActorSpawner {
            runtime: self.runtime,
            thread: self.thread,
            capacity: self.capacity,
            stream: WithStream(Box::pin(stream)),
        }
    }

    /// Spawns `actor` with the options of this builder.
    ///
    /// See the [`ActorSpawner`] example.
    pub fn spawn<A>(self, actor: A) -> SpawnedActor<A::Message>
    where
        A: Actor,
    {
        SpawnedActor::new(self.runtime.dispatch(self.thread, self.capacity, actor, None))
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
    /// When the body returns, the inbox drops the messages that it still holds,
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
    /// use enactor::{ActorRuntime, Context, Inbox};
    ///
    /// enum Step {
    ///     Open(String),
    ///     Write(Vec<u8>),
    ///     Close,
    /// }
    ///
    /// # #[arty::main]
    /// # async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    /// let session = ActorRuntime::new(&cx).builder().spawn_with(async |inbox: &mut Inbox<Step>, _ctx: &Context<Step>| {
    ///     // The first message must open the session.
    ///     let Ok(Step::Open(name)) = inbox.recv().await else { return };
    ///     // An `Rc` can live across `.await` in a receive loop.
    ///     let name = Rc::new(name);
    ///     let mut written = 0;
    ///     while let Ok(step) = inbox.recv().await {
    ///         match step {
    ///             Step::Write(bytes) => written += bytes.len(),
    ///             Step::Close | Step::Open(_) => break,
    ///         }
    ///     }
    ///     println!("{name}: {written} bytes");
    /// });
    ///
    /// session.tell(Step::Open("log".to_owned())).await?;
    /// session.tell(Step::Write(vec![1, 2, 3])).await?;
    /// session.tell(Step::Close).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn spawn_with<M, F>(self, body: F) -> SpawnedActor<M>
    where
        M: Message,
        F: AsyncFnOnce(&mut Inbox<M>, &Context<M>) + Send + 'static,
    {
        SpawnedActor::new(self.runtime.dispatch_with(self.thread, self.capacity, body, None))
    }
}

impl<M: Message> ActorSpawner<'_, WithStream<M>> {
    /// Spawns `actor` with the options of this builder, including the stream.
    ///
    /// See [`stream`](ActorSpawner::stream) for how stream items arrive.
    pub fn spawn<A>(self, actor: A) -> SpawnedActor<M>
    where
        A: Actor<Message = M>,
    {
        SpawnedActor::new(self.runtime.dispatch(self.thread, self.capacity, actor, Some(self.stream.0)))
    }

    /// Spawns a receive loop with the options of this builder, including the stream.
    ///
    /// [`Inbox::recv`] returns stream items like mailbox messages. The body
    /// runs as described in [`ActorSpawner::spawn_with`].
    pub fn spawn_with<F>(self, body: F) -> SpawnedActor<M>
    where
        F: AsyncFnOnce(&mut Inbox<M>, &Context<M>) + Send + 'static,
    {
        SpawnedActor::new(self.runtime.dispatch_with(self.thread, self.capacity, body, Some(self.stream.0)))
    }
}

impl<S> ActorSpawner<'_, S> {
    /// Sets the mailbox capacity for this spawn.
    ///
    /// The value replaces [`ActorRuntime::capacity`] for this actor only.
    /// A larger mailbox lets senders run further ahead of the actor. A smaller
    /// one makes [`ActorRef::tell`] wait sooner.
    #[must_use]
    pub const fn capacity(mut self, capacity: NonZeroUsize) -> Self {
        self.capacity = capacity;
        self
    }

    /// Sets the worker thread for this spawn.
    ///
    /// Without this setting, the actor runs on the worker of the runtime. The
    /// thread must be a worker of the same Arty runtime, for example from
    /// [`SpawnedActor::thread`] of another actor, or from
    /// [`RuntimeControl::workers`](arty::runtime::RuntimeControl::workers).
    /// Otherwise Arty rejects the task, and messages to the actor fail.
    #[must_use]
    pub fn thread(mut self, thread: Thread) -> Self {
        self.thread = Some(thread);
        self
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::num::NonZeroUsize;

    use arty::task::Context as TaskContext;

    use super::ActorRuntime;

    #[arty::test]
    async fn builder_uses_tuned_default_and_preserves_override(cx: TaskContext) {
        let runtime = ActorRuntime::new(&cx);

        assert_eq!(runtime.builder().capacity.get(), 31);
        let runtime = runtime.with_capacity(NonZeroUsize::new(63).unwrap());
        assert_eq!(runtime.builder().capacity.get(), 63);
        assert_eq!(runtime.builder().capacity(NonZeroUsize::new(7).unwrap()).capacity.get(), 7);
    }

    #[arty::test]
    async fn thread_sets_the_worker(cx: TaskContext) {
        let runtime = ActorRuntime::new(&cx);
        assert_eq!(runtime.builder().thread, None);

        let same_thread = runtime.builder().thread(cx.thread().clone());
        assert_eq!(same_thread.thread.as_ref(), Some(cx.thread()));
    }
}
