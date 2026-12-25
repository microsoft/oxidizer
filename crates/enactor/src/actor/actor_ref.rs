// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Caller-side handles for running actors.
//!
//! [`ActorRef`] sends messages and lifecycle requests to an actor that has
//! already been spawned.

use std::fmt;
use std::future::poll_fn;
use std::hash::{Hash, Hasher};
use std::task::Poll;
use std::time::Duration;

use arty::core::{Thread, ThreadAware};
use futures::TryFutureExt;
use futures::future::{Either, select};
use performables::sync::channel;
use tick::Clock;

use crate::error::{AskTimeoutError, CanceledError};
use crate::inbox::{Sender, Signal, TrySendError};
use crate::{ActorId, AskError, Message, Reply, TellError};

/// A handle that sends messages and stop or drain requests to one actor.
///
/// Get a handle from a spawn method of [`ActorSystem`](crate::ActorSystem),
/// or from [`Context::actor_ref`](crate::Context::actor_ref) inside a handler.
/// A clone is cheap. Every clone sends to the same mailbox, and the actor
/// itself is not copied. Dropping every handle does not stop the actor. It runs
/// until a stop, a drain, a panic, or the end of the Arty runtime.
///
/// Two handles are equal when they target the same actor, and they hash by
/// the [`ActorId`] of that actor. The id never changes, so a handle is a stable
/// set or map key. The Clippy lint `mutable_key_type` still flags `ActorRef` as
/// a key, because its channels use atomics. To avoid that warning, key the
/// collection by [`ActorRef::id`] instead.
///
/// # Examples
///
/// ```
/// use enactor::{Actor, ActorRef, ActorSystem, Context, Reply};
///
/// enum Message {
///     Set(String),
///     Get(Reply<String>),
/// }
///
/// struct Store(String);
///
/// impl Actor for Store {
///     type Message = Message;
///
///     async fn handle(&mut self, message: Message, _ctx: &mut Context<Message>) {
///         match message {
///             Message::Set(value) => self.0 = value,
///             Message::Get(reply) => {
///                 let _ = reply.send(self.0.clone());
///             }
///         }
///     }
/// }
///
/// #[arty::main]
/// async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
///     let store: ActorRef<Message> = ActorSystem::new(&cx).spawn(Store(String::new()));
///     let writer = store.clone();
///
///     writer.tell(Message::Set("ready".to_owned())).await?;
///     assert_eq!(store.ask(Message::Get).await?, "ready");
///     Ok(())
/// }
/// ```
pub struct ActorRef<M: Message> {
    id: ActorId,
    message_tx: Sender<M>,
    control_tx: Sender<Signal>,
}

/// Prints the id of the actor, so the message type needs no `Debug` impl.
impl<M: Message> fmt::Debug for ActorRef<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActorRef").field("id", &self.id).finish_non_exhaustive()
    }
}

impl<M: Message> Clone for ActorRef<M> {
    fn clone(&self) -> Self {
        Self {
            id: self.id,
            message_tx: self.message_tx.clone(),
            control_tx: self.control_tx.clone(),
        }
    }
}

impl<M: Message> PartialEq for ActorRef<M> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl<M: Message> Eq for ActorRef<M> {}

/// The actor ID and both channels work from any thread, so relocation leaves
/// the handle unchanged. You can pass the handle directly to
/// [`ActorSystem::spawn_with`](crate::ActorSystem::spawn_with) or include it
/// in a type that derives `ThreadAware`. You do not need
/// [`thread_aware::unaware`](https://docs.rs/thread_aware/latest/thread_aware/fn.unaware.html),
/// which wraps a value to skip relocation.
impl<M: Message> ThreadAware for ActorRef<M> {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

impl<M: Message> Hash for ActorRef<M> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl<M: Message> ActorRef<M> {
    pub(crate) const fn new(id: ActorId, message_tx: Sender<M>, control_tx: Sender<Signal>) -> Self {
        Self {
            id,
            message_tx,
            control_tx,
        }
    }

    /// Returns the id of the actor that this handle sends to.
    ///
    /// Every clone of a handle returns the same id.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::collections::HashMap;
    /// # use enactor::{ActorId, ActorRef};
    /// // Key a collection by id instead of by handle.
    /// fn register(workers: &mut HashMap<ActorId, ActorRef<u32>>, worker: ActorRef<u32>) {
    ///     workers.insert(worker.id(), worker);
    /// }
    /// ```
    #[must_use]
    pub const fn id(&self) -> ActorId {
        self.id
    }
}

impl<M> ActorRef<M>
where
    M: Message,
{
    /// Returns `true` if the mailbox no longer accepts messages.
    ///
    /// The mailbox closes when a stop or a drain is requested, and when the
    /// actor ends. A closed mailbox does not mean that the actor ended: a
    /// handler or [`Actor::on_shutdown`](crate::Actor::on_shutdown) can still
    /// run. To wait for the end, use
    /// [`SpawnedActor::exit`](crate::SpawnedActor::exit).
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{ActorRef, TellError};
    /// async fn retire(worker: &ActorRef<u32>) -> Result<(), TellError> {
    ///     worker.drain().await?;
    ///     assert!(worker.is_closed());
    ///     Ok(())
    /// }
    /// ```
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.message_tx.is_closed()
    }

    /// Sends a message, and waits for mailbox space if the mailbox is full.
    ///
    /// The future does nothing until you poll it. When it returns `Ok`, the
    /// message is in the mailbox. The actor handles it later, in order.
    ///
    /// # Errors
    ///
    /// Returns [`TellError`] if the mailbox is closed. The message is dropped.
    /// Use [`tell_owned`](Self::tell_owned) to get it back.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{ActorRef, TellError};
    /// enum Message {
    ///     Record(u64),
    /// }
    ///
    /// async fn record(metrics: &ActorRef<Message>, latency_ms: u64) -> Result<(), TellError> {
    ///     metrics.tell(Message::Record(latency_ms)).await
    /// }
    /// ```
    pub fn tell(&self, message: M) -> impl Future<Output = Result<(), TellError>> {
        // Forward the inbox send future instead of awaiting it in an `async fn`,
        // which would keep another copy of the message in its own state.
        self.message_tx.send(message).map_err(TellError::from)
    }

    /// Sends a message, and gives it back if the mailbox is closed.
    ///
    /// This method waits for mailbox space like [`tell`](Self::tell). A send
    /// that waits for space can race with [`stop`](Self::stop) or
    /// [`drain`](Self::drain). If the send wins, the method returns `Ok(())` and
    /// the mailbox owns the message. If the close wins, the method returns the
    /// message.
    ///
    /// # Errors
    ///
    /// Returns the message if the mailbox is closed.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::ActorRef;
    /// // Send a job to the first worker that still accepts work.
    /// async fn submit(workers: &[ActorRef<String>], mut job: String) -> Option<String> {
    ///     for worker in workers {
    ///         match worker.tell_owned(job).await {
    ///             Ok(()) => return None,
    ///             Err(returned) => job = returned,
    ///         }
    ///     }
    ///     Some(job)
    /// }
    /// ```
    pub fn tell_owned(&self, message: M) -> impl Future<Output = Result<(), M>> {
        // Forward the inbox send future instead of awaiting it in an `async fn`,
        // which would keep another copy of the message in its own state.
        self.message_tx.send(message).map_err(|error| error.0)
    }

    /// Sends a message only if the mailbox has space now.
    ///
    /// This method does not wait for mailbox space. Use it when two actors
    /// send messages to each other and both mailboxes can fill up.
    ///
    /// # Errors
    ///
    /// Returns a [`TryTellError`] if the mailbox has no free space, or if it is
    /// closed. [`TryTellError::is_full`] and [`TryTellError::is_closed`] tell
    /// which, and [`TryTellError::into_message`] gives the message back.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::ActorRef;
    /// // Never wait for a busy metrics actor: skip the sample instead.
    /// fn sample(metrics: &ActorRef<u64>, value: u64) -> bool {
    ///     metrics.try_tell(value).is_ok()
    /// }
    /// ```
    ///
    /// [`TryTellError`] shows how to handle a full and a closed mailbox.
    pub fn try_tell(&self, message: M) -> Result<(), TryTellError<M>> {
        self.message_tx.try_send(message).map_err(Into::into)
    }

    /// Sends a request and waits for the answer.
    ///
    /// `request` builds the request from a [`Reply`]. Pass the name of an enum
    /// variant that has only a `Reply` field, or a closure that puts the
    /// `Reply` into any request, such as `|reply| Message::Lookup(id, reply)`.
    /// [`ask_with`](Self::ask_with) and [`ask!`](macro@crate::ask) are shorter
    /// forms for variants with more fields.
    ///
    /// # Errors
    ///
    /// Returns an [`AskError`]. [`is_closed`](AskError::is_closed) is `true` if
    /// the mailbox is closed. [`is_canceled`](AskError::is_canceled) is `true`
    /// if the actor drops the `Reply` without an answer.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{ActorRef, AskError, Reply};
    /// enum Message {
    ///     Count(Reply<usize>),
    ///     Find(String, u32, Reply<bool>),
    /// }
    ///
    /// async fn count(queue: &ActorRef<Message>) -> Result<usize, AskError> {
    ///     queue.ask(Message::Count).await
    /// }
    ///
    /// async fn find(queue: &ActorRef<Message>, name: String, limit: u32) -> Result<bool, AskError> {
    ///     queue.ask(|reply| Message::Find(name, limit, reply)).await
    /// }
    /// ```
    pub async fn ask<R>(&self, request: impl FnOnce(Reply<R>) -> M) -> Result<R, AskError>
    where
        R: Send + 'static,
    {
        let (reply, answer) = Reply::channel();
        self.ask_message(request(reply), answer).await
    }

    /// Sends a request with one data field and waits for the answer.
    ///
    /// `request` builds the request from `payload` and a [`Reply`]. Pass the
    /// name of an enum variant with two fields: the data, then the `Reply`.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`ask`](Self::ask).
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{ActorRef, AskError, Reply};
    /// enum Message {
    ///     Lookup(u64, Reply<Option<String>>),
    /// }
    ///
    /// async fn name_of(users: &ActorRef<Message>, id: u64) -> Result<Option<String>, AskError> {
    ///     users.ask_with(id, Message::Lookup).await
    /// }
    /// ```
    pub async fn ask_with<A, R>(&self, payload: A, request: impl FnOnce(A, Reply<R>) -> M) -> Result<R, AskError>
    where
        A: Send + 'static,
        R: Send + 'static,
    {
        let (reply, answer) = Reply::channel();
        self.ask_message(request(payload, reply), answer).await
    }

    /// Sends `message`, then waits for `answer`.
    fn ask_message<R>(&self, message: M, answer: channel::OneshotReceiver<R>) -> impl Future<Output = Result<R, AskError>> {
        // Chain the futures instead of awaiting them in an `async fn`, which
        // would keep another copy of the message in its own state.
        self.tell(message)
            .err_into()
            .and_then(|()| answer.map_err(|error| CanceledError::caused_by(error).into()))
    }

    /// Sends a request like [`ask`](Self::ask), and waits at most `timeout`.
    ///
    /// One deadline covers the wait for mailbox space and the wait for the
    /// answer. `clock` measures the deadline. If the answer is ready when the
    /// deadline passes, you get the answer.
    ///
    /// A request that still waits for mailbox space when the deadline passes is
    /// not sent. A timeout does not cancel a request that the mailbox already
    /// took, so the actor can still handle it. If it does, [`Reply::send`]
    /// returns the answer in its error.
    ///
    /// # Errors
    ///
    /// Returns an [`AskError`] for which [`is_timeout`](AskError::is_timeout)
    /// is `true` if the deadline passes first. Otherwise returns the same
    /// errors as [`ask`](Self::ask).
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::time::Duration;
    /// # use enactor::{ActorRef, AskError, Reply};
    /// # use tick::Clock;
    /// enum Message {
    ///     Health(Reply<bool>),
    /// }
    ///
    /// // An actor that does not answer within 100 ms counts as unhealthy.
    /// async fn is_healthy(service: &ActorRef<Message>, clock: &Clock) -> Result<bool, AskError> {
    ///     match service
    ///         .ask_timeout(clock, Duration::from_millis(100), Message::Health)
    ///         .await
    ///     {
    ///         Err(error) if error.is_timeout() => Ok(false),
    ///         other => other,
    ///     }
    /// }
    /// ```
    pub async fn ask_timeout<R>(&self, clock: &Clock, timeout: Duration, request: impl FnOnce(Reply<R>) -> M) -> Result<R, AskError>
    where
        R: Send + 'static,
    {
        let (reply, answer) = Reply::channel();
        self.ask_message_timeout(request(reply), answer, clock, timeout).await
    }

    /// Sends a request like [`ask_with`](Self::ask_with), and waits at most `timeout`.
    ///
    /// The deadline works as in [`ask_timeout`](Self::ask_timeout). A timeout
    /// does not cancel a request that the mailbox already took, so the actor
    /// can still handle it.
    ///
    /// # Errors
    ///
    /// Returns an [`AskError`] for which [`is_timeout`](AskError::is_timeout)
    /// is `true` if the deadline passes first. Otherwise returns the same
    /// errors as [`ask`](Self::ask).
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::time::Duration;
    /// # use enactor::{ActorRef, AskError, Reply};
    /// # use tick::Clock;
    /// enum Message {
    ///     Lookup(u64, Reply<Option<String>>),
    /// }
    ///
    /// async fn name_of(
    ///     users: &ActorRef<Message>,
    ///     id: u64,
    ///     clock: &Clock,
    /// ) -> Result<Option<String>, AskError> {
    ///     users
    ///         .ask_with_timeout(id, clock, Duration::from_secs(1), Message::Lookup)
    ///         .await
    /// }
    /// ```
    pub async fn ask_with_timeout<A, R>(
        &self,
        payload: A,
        clock: &Clock,
        timeout: Duration,
        request: impl FnOnce(A, Reply<R>) -> M,
    ) -> Result<R, AskError>
    where
        A: Send + 'static,
        R: Send + 'static,
    {
        let (reply, answer) = Reply::channel();
        self.ask_message_timeout(request(payload, reply), answer, clock, timeout).await
    }

    /// Sends `message` and waits for `answer` within one deadline.
    ///
    /// Before each try to send, the time on `clock` is checked against the
    /// deadline, so the mailbox never takes a request after its deadline. After
    /// the mailbox took the request, a ready answer wins a tie.
    async fn ask_message_timeout<R>(
        &self,
        message: M,
        answer: channel::OneshotReceiver<R>,
        clock: &Clock,
        timeout: Duration,
    ) -> Result<R, AskError> {
        let expires = clock.instant().checked_add(timeout);
        let deadline = clock.delay(timeout);
        let send = self.tell(message);
        futures::pin_mut!(deadline, send, answer);

        // A delay that starts can move a controlled clock to its deadline before
        // it reports that it ended, so the clock itself decides.
        let send_in_time = poll_fn(|cx| {
            if expires.is_some_and(|at| clock.instant() >= at) {
                return Poll::Ready(None);
            }
            send.as_mut().poll(cx).map(Some)
        });
        match select(deadline.as_mut(), send_in_time).await {
            Either::Right((Some(result), _deadline)) => result?,
            Either::Left(((), _)) | Either::Right((None, _)) => return Err(AskTimeoutError::new(timeout).into()),
        }
        match select(answer, deadline).await {
            Either::Left((answer, _deadline)) => answer.map_err(|error| CanceledError::caused_by(error).into()),
            Either::Right((_elapsed, _answer)) => Err(AskTimeoutError::new(timeout).into()),
        }
    }

    /// Asks the actor to stop after the message that it handles now.
    ///
    /// The request skips the mailbox, so it takes effect even when the mailbox
    /// is full. The mailbox closes at once, and new sends fail. Messages that
    /// are still in the mailbox are dropped, and their asks fail. Then the
    /// actor runs [`Actor::on_shutdown`](crate::Actor::on_shutdown) and ends
    /// with [`ActorExit::Stopped`](crate::ActorExit::Stopped).
    ///
    /// Each receive of the actor reads at most 64 stop and drain requests, so
    /// handles on other threads cannot keep its worker busy. If 64 or more
    /// drain requests wait before the stop, the actor handles one message
    /// from the drain for each full 64 of them before the stop takes effect.
    ///
    /// The method returns when the request is queued, not when the actor ends.
    /// To wait for the end, use
    /// [`SpawnedActor::exit`](crate::SpawnedActor::exit).
    ///
    /// # Errors
    ///
    /// Returns [`TellError`] if the actor already left its message loop.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{ActorRef, TellError};
    /// async fn cancel(job: &ActorRef<String>) -> Result<(), TellError> {
    ///     job.stop().await
    /// }
    /// ```
    pub async fn stop(&self) -> Result<(), TellError> {
        self.control_tx.stop().await?;
        self.message_tx.close();
        Ok(())
    }

    /// Asks the actor to handle every message in its mailbox, then stop.
    ///
    /// The mailbox closes at once, and new sends fail. The actor handles each
    /// message that the mailbox already holds, runs
    /// [`Actor::on_shutdown`](crate::Actor::on_shutdown), and ends with
    /// [`ActorExit::Drained`](crate::ActorExit::Drained). A later
    /// [`stop`](Self::stop) cuts the drain short.
    ///
    /// The method returns when the request is queued, not when the actor ends.
    ///
    /// # Errors
    ///
    /// Returns [`TellError`] if the actor already left its message loop.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::{ActorRef, TellError};
    /// // Let the writer save what it already has, then shut it down.
    /// async fn close(writer: &ActorRef<Vec<u8>>) -> Result<(), TellError> {
    ///     writer.drain().await
    /// }
    /// ```
    pub async fn drain(&self) -> Result<(), TellError> {
        self.control_tx.drain().await?;
        self.message_tx.close();
        Ok(())
    }
}

/// A message that [`ActorRef::try_tell`] did not put in the mailbox.
///
/// [`is_full`](Self::is_full) and [`is_closed`](Self::is_closed) tell why, and
/// [`into_message`](Self::into_message) gives the message back. `Debug` prints
/// only why, so the message type needs no `Debug` impl.
///
/// # Examples
///
/// ```
/// use enactor::ActorRef;
///
/// // Keep a sample only if the actor has room for it now.
/// fn offer(actor: &ActorRef<u32>, sample: u32) -> Option<u32> {
///     match actor.try_tell(sample) {
///         Ok(()) => None,
///         Err(error) if error.is_full() => Some(error.into_message()),
///         Err(_closed) => None,
///     }
/// }
/// ```
#[ohno::error]
#[no_debug]
#[display("the actor inbox is {}", kind.as_str())]
pub struct TryTellError<M> {
    kind: TryTellKind,
    message: M,
}

impl<M> TryTellError<M> {
    /// Returns `true` if the mailbox had no free space.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::ActorRef;
    /// // Count the samples that a busy actor could not take.
    /// fn offer(actor: &ActorRef<u32>, sample: u32, dropped: &mut u64) {
    ///     if let Err(error) = actor.try_tell(sample) {
    ///         if error.is_full() {
    ///             *dropped += 1;
    ///         }
    ///     }
    /// }
    /// ```
    #[must_use]
    pub fn is_full(&self) -> bool {
        self.kind == TryTellKind::Full
    }

    /// Returns `true` if the mailbox is closed, because the actor stopped,
    /// drained, or ended.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::ActorRef;
    /// // Send to every actor, and forget the ones that stopped.
    /// fn publish(subscribers: &mut Vec<ActorRef<u32>>, value: u32) {
    ///     subscribers.retain(|subscriber| match subscriber.try_tell(value) {
    ///         Err(error) => !error.is_closed(),
    ///         Ok(()) => true,
    ///     });
    /// }
    /// ```
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.kind == TryTellKind::Closed
    }

    /// Returns the message that was not sent.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::ActorRef;
    /// // Keep the lines that the writer cannot take now, and send them later.
    /// fn write(writer: &ActorRef<String>, line: String, backlog: &mut Vec<String>) {
    ///     if let Err(error) = writer.try_tell(line) {
    ///         backlog.push(error.into_message());
    ///     }
    /// }
    /// ```
    #[must_use]
    pub fn into_message(self) -> M {
        self.message
    }
}

/// Prints only why the message was not sent, so the message type needs no `Debug` impl.
impl<M> fmt::Debug for TryTellError<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TryTellError").field("kind", &self.kind).finish_non_exhaustive()
    }
}

impl<M> From<TrySendError<M>> for TryTellError<M> {
    fn from(error: TrySendError<M>) -> Self {
        match error {
            TrySendError::Full(message) => Self::new(TryTellKind::Full, message),
            TrySendError::Closed(message) => Self::new(TryTellKind::Closed, message),
        }
    }
}

/// Why [`ActorRef::try_tell`] did not put a message in the mailbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TryTellKind {
    /// The mailbox has no free space.
    Full,
    /// The mailbox is closed, because the actor stopped, drained, or ended.
    Closed,
}

impl TryTellKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Closed => "closed",
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::num::NonZeroUsize;
    use std::pin::pin;
    use std::task::{Context as TaskContext, Poll, Waker};
    use std::time::Duration;

    use futures::executor::block_on;
    use tick::ClockControl;

    use super::{ActorId, ActorRef, TryTellError};
    use crate::Reply;
    use crate::inbox::channel::TryRecvKind;
    use crate::inbox::{Signal, TrySendError, channel};

    enum ControlOnlyMessage {}

    enum TestMessage {
        Ask(Reply<u8>),
        Lookup(u32, Reply<u8>),
    }

    #[derive(Debug)]
    struct NonCloneMessage {
        id: u8,
        identity: Box<u8>,
    }

    impl NonCloneMessage {
        fn new(id: u8) -> Self {
            Self {
                id,
                identity: Box::new(id),
            }
        }

        fn identity(&self) -> *const u8 {
            std::ptr::from_ref(self.identity.as_ref())
        }
    }

    #[derive(Clone, Copy)]
    enum CloseAction {
        Stop,
        Drain,
        Close,
    }

    fn assert_waiting_send_race(action: CloseAction) {
        let (message_tx, message_rx) = channel::bounded::<NonCloneMessage>(NonZeroUsize::MIN);
        let (control_tx, control_rx) = channel::unbounded::<Signal>();
        let actor_ref = ActorRef::new(ActorId::next(), message_tx, control_tx);

        actor_ref
            .try_tell(NonCloneMessage::new(1))
            .expect("first message should fill the inbox");

        let message = NonCloneMessage::new(2);
        let identity = message.identity();
        let mut send = pin!(actor_ref.tell_owned(message));
        let waker = Waker::noop();
        let mut cx = TaskContext::from_waker(waker);
        assert!(matches!(send.as_mut().poll(&mut cx), Poll::Pending));

        match action {
            CloseAction::Stop => {
                block_on(actor_ref.stop()).expect("stop should close the inbox");
                assert!(matches!(control_rx.try_recv(), Ok(Signal::Stop)));
            }
            CloseAction::Drain => {
                block_on(actor_ref.drain()).expect("drain should close the inbox");
                assert!(matches!(control_rx.try_recv(), Ok(Signal::Drain)));
            }
            CloseAction::Close => message_rx.close(),
        }

        let first = message_rx.try_recv().expect("first message should remain admitted");
        assert_eq!(first.id, 1);

        match block_on(send) {
            Ok(()) => {
                let delivered = message_rx.try_recv().expect("successful send should admit the message once");
                assert_eq!(delivered.identity(), identity);
            }
            Err(returned) => assert_eq!(returned.identity(), identity),
        }

        assert!(matches!(message_rx.try_recv(), Err(TryRecvKind::Closed)));
    }

    #[test]
    fn tell_owned_waits_for_capacity_without_requiring_clone() {
        let (message_tx, message_rx) = channel::bounded::<NonCloneMessage>(NonZeroUsize::MIN);
        let (control_tx, _control_rx) = channel::unbounded::<Signal>();
        let actor_ref = ActorRef::new(ActorId::next(), message_tx, control_tx);
        actor_ref
            .try_tell(NonCloneMessage::new(1))
            .expect("first message should fill the inbox");

        let message = NonCloneMessage::new(2);
        let identity = message.identity();
        let mut send = pin!(actor_ref.tell_owned(message));
        let waker = Waker::noop();
        let mut cx = TaskContext::from_waker(waker);
        assert!(matches!(send.as_mut().poll(&mut cx), Poll::Pending));

        assert_eq!(message_rx.try_recv().expect("first message should leave the inbox").id, 1);
        block_on(send).expect("send should complete after capacity becomes available");

        let delivered = message_rx.try_recv().expect("second message should be admitted");
        assert_eq!(delivered.identity(), identity);
    }

    #[test]
    fn tell_owned_returns_exact_message_when_closed_while_waiting() {
        let (message_tx, message_rx) = channel::bounded::<NonCloneMessage>(NonZeroUsize::MIN);
        let (control_tx, _control_rx) = channel::unbounded::<Signal>();
        let actor_ref = ActorRef::new(ActorId::next(), message_tx, control_tx);
        actor_ref
            .try_tell(NonCloneMessage::new(1))
            .expect("first message should fill the inbox");

        let message = NonCloneMessage::new(2);
        let identity = message.identity();
        let mut send = pin!(actor_ref.tell_owned(message));
        let waker = Waker::noop();
        let mut cx = TaskContext::from_waker(waker);
        assert!(matches!(send.as_mut().poll(&mut cx), Poll::Pending));

        message_rx.close();
        drop(message_rx);

        let returned = block_on(send).expect_err("closed inbox should return the message");
        assert_eq!(returned.identity(), identity);
    }

    #[test]
    fn try_tell_returns_exact_message_when_full() {
        let (message_tx, _message_rx) = channel::bounded::<NonCloneMessage>(NonZeroUsize::MIN);
        let (control_tx, _control_rx) = channel::unbounded::<Signal>();
        let actor_ref = ActorRef::new(ActorId::next(), message_tx, control_tx);
        actor_ref
            .try_tell(NonCloneMessage::new(1))
            .expect("first message should fill the inbox");

        let message = NonCloneMessage::new(2);
        let identity = message.identity();
        let error = actor_ref.try_tell(message).expect_err("full inbox should return the message");

        let reason = (error.is_full(), error.is_closed());
        assert_eq!((reason, error.into_message().identity()), ((true, false), identity));
    }

    #[test]
    fn try_tell_returns_exact_message_when_closed() {
        let (message_tx, _message_rx) = channel::bounded::<NonCloneMessage>(NonZeroUsize::MIN);
        let (control_tx, _control_rx) = channel::unbounded::<Signal>();
        let actor_ref = ActorRef::new(ActorId::next(), message_tx, control_tx);
        block_on(actor_ref.stop()).expect("stop should close the inbox");

        let message = NonCloneMessage::new(2);
        let identity = message.identity();
        let error = actor_ref.try_tell(message).expect_err("closed inbox should return the message");

        let reason = (error.is_full(), error.is_closed());
        assert_eq!((reason, error.into_message().identity()), ((false, true), identity));
    }

    #[test]
    fn try_tell_error_formats_without_the_message() {
        struct Opaque;

        let error = TryTellError::from(TrySendError::Full(Opaque));

        assert_eq!(
            (format!("{error:?}"), error.to_string()),
            ("TryTellError { kind: Full, .. }".to_owned(), "the actor inbox is full".to_owned())
        );
    }

    #[test]
    fn tell_owned_stop_race_delivers_or_returns_message_once() {
        assert_waiting_send_race(CloseAction::Stop);
    }

    #[test]
    fn tell_owned_drain_race_delivers_or_returns_message_once() {
        assert_waiting_send_race(CloseAction::Drain);
    }

    #[test]
    fn tell_owned_close_race_delivers_or_returns_message_once() {
        assert_waiting_send_race(CloseAction::Close);
    }

    #[test]
    fn spammy_lifecycle_requests_all_queue() {
        let (message_tx, _message_rx) = channel::bounded::<ControlOnlyMessage>(NonZeroUsize::MIN);
        let (control_tx, control_rx) = channel::unbounded::<Signal>();
        let actor_ref = ActorRef::new(ActorId::next(), message_tx, control_tx);

        let waker = Waker::noop();
        let mut cx = TaskContext::from_waker(waker);

        for _ in 0..16 {
            let mut drain = pin!(actor_ref.drain());
            assert!(matches!(drain.as_mut().poll(&mut cx), Poll::Ready(Ok(()))));
        }

        let mut stop = pin!(actor_ref.stop());
        assert!(matches!(stop.as_mut().poll(&mut cx), Poll::Ready(Ok(()))));

        for _ in 0..16 {
            assert!(matches!(control_rx.try_recv(), Ok(Signal::Drain)));
        }

        assert!(matches!(control_rx.try_recv(), Ok(Signal::Stop)));
        assert!(matches!(control_rx.try_recv(), Err(TryRecvKind::Empty)));
    }

    #[test]
    fn test_ask_returns_closed_when_actor_is_closed() {
        let (message_tx, message_rx) = channel::bounded::<TestMessage>(NonZeroUsize::MIN);
        let (control_tx, _control_rx) = channel::unbounded::<Signal>();
        let actor_ref = ActorRef::new(ActorId::next(), message_tx, control_tx);
        drop(message_rx);

        let error = block_on(actor_ref.ask(TestMessage::Ask)).unwrap_err();

        assert!(error.is_closed());
    }

    #[test]
    fn test_ask_returns_canceled_when_actor_drops_reply() {
        let (message_tx, mut message_rx) = channel::bounded::<TestMessage>(NonZeroUsize::MIN);
        let (control_tx, _control_rx) = channel::unbounded::<Signal>();
        let actor_ref = ActorRef::new(ActorId::next(), message_tx, control_tx);

        let result = block_on(async {
            let receive = async {
                let message = poll_fn(|cx| message_rx.poll_recv(cx)).await.expect("message should arrive");
                let TestMessage::Ask(reply) = message else {
                    panic!("expected Ask variant");
                };
                drop(reply);
            };

            let call = actor_ref.ask(TestMessage::Ask);
            let ((), result) = futures::future::join(receive, call).await;
            result
        });

        assert!(result.unwrap_err().is_canceled());
    }

    #[test]
    fn test_ask_with_sends_payload_and_receives_reply() {
        let (message_tx, mut message_rx) = channel::bounded::<TestMessage>(NonZeroUsize::MIN);
        let (control_tx, _control_rx) = channel::unbounded::<Signal>();
        let actor_ref = ActorRef::new(ActorId::next(), message_tx, control_tx);

        let result = block_on(async {
            let receive = async {
                let message = poll_fn(|cx| message_rx.poll_recv(cx)).await.expect("message should arrive");
                let TestMessage::Lookup(value, reply) = message else {
                    panic!("expected Lookup variant");
                };
                assert_eq!(value, 10);
                reply.send(42).expect("reply should be received");
            };

            let call = actor_ref.ask_with(10, TestMessage::Lookup);
            let ((), result) = futures::future::join(receive, call).await;
            result
        });

        assert_eq!(result.expect("ask_with should succeed"), 42);
    }

    #[test]
    fn ask_timeout_does_not_queue_a_request_after_its_deadline() {
        let (message_tx, message_rx) = channel::bounded::<TestMessage>(NonZeroUsize::MIN);
        let (control_tx, _control_rx) = channel::unbounded::<Signal>();
        let actor_ref = ActorRef::new(ActorId::next(), message_tx, control_tx);
        let (filler, _filler_answer) = Reply::channel();
        actor_ref.try_tell(TestMessage::Ask(filler)).unwrap();
        let control = ClockControl::new();
        let clock = control.to_clock();
        let mut cx = TaskContext::from_waker(Waker::noop());
        let mut ask = pin!(actor_ref.ask_timeout(&clock, Duration::from_secs(1), TestMessage::Ask));
        assert!(ask.as_mut().poll(&mut cx).is_pending());

        // The deadline passes while the request waits for space, and then space opens.
        control.advance(Duration::from_secs(2));
        let _filler = message_rx.try_recv().unwrap();
        let timed_out = matches!(ask.as_mut().poll(&mut cx), Poll::Ready(Err(ref error)) if error.is_timeout());

        assert_eq!((timed_out, message_rx.try_recv().is_err()), (true, true));
    }

    #[test]
    fn ask_timeout_does_not_send_when_the_clock_reaches_the_deadline_as_it_starts() {
        let (message_tx, message_rx) = channel::bounded::<TestMessage>(NonZeroUsize::MIN);
        let (control_tx, _control_rx) = channel::unbounded::<Signal>();
        let actor_ref = ActorRef::new(ActorId::next(), message_tx, control_tx);
        // This clock moves to the deadline of each delay when the delay starts.
        let clock = ClockControl::new().auto_advance_timers(true).to_clock();

        let result = block_on(actor_ref.ask_timeout(&clock, Duration::from_secs(1), TestMessage::Ask));

        assert_eq!(
            (result.is_err_and(|error| error.is_timeout()), message_rx.try_recv().is_err()),
            (true, true)
        );
    }
}
