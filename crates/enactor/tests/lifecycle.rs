// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests for actor lifecycle control.

mod shutdown;

use std::num::NonZeroUsize;
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use arty::task::Context as TaskContext;
use enactor::{Actor, ActorRef, ActorSystem, Context};
use futures::poll;
use performables::sync::channel;

use crate::support::within_turns;

/// Upper bound on the supplied clock for completion waits that should succeed.
const COMPLETION_TIMEOUT: Duration = Duration::from_secs(5);

fn completion_timeout() -> Duration {
    COMPLETION_TIMEOUT
}

/// Keeps success paths frozen so waiters cannot expire before actors are released.
///
/// `run_lifecycle_test` uses the process watchdog to detect stalls.
fn completion_clock() -> tick::Clock {
    tick::ClockControl::new().to_clock()
}

/// Runs one lifecycle scenario while a process watchdog detects runtime hangs.
fn run_lifecycle_test<F, Fut>(test: F)
where
    F: FnOnce(TaskContext) -> Fut + Send,
    Fut: Future<Output = ()>,
{
    testing::execute_or_terminate_process(|| {
        let runtime = arty::runtime::Runtime::new().expect("failed to create lifecycle test runtime");
        let result = runtime.scheduler().block_on(test);
        let shutdown = runtime.stop();
        result
            .and(shutdown)
            .unwrap_or_else(|error| arty::runtime::__private::resume_error(error));
    });
}

/// Runs a panic-observing lifecycle scenario without making the actor panic stop the runtime.
fn run_lifecycle_panic_test<F, Fut>(test: F)
where
    F: FnOnce(TaskContext) -> Fut + Send,
    Fut: Future<Output = ()>,
{
    testing::execute_or_terminate_process(|| {
        let runtime = arty::runtime::Runtime::builder()
            .on(arty::runtime::hook::TaskPanic::ignore())
            .build()
            .expect("failed to create lifecycle panic test runtime");
        let result = runtime.scheduler().block_on(test);
        let shutdown = runtime.stop();
        result
            .and(shutdown)
            .unwrap_or_else(|error| arty::runtime::__private::resume_error(error));
    });
}

struct Block {
    started: channel::OneshotSender<()>,
    release: channel::OneshotReceiver<()>,
}

struct Ack {
    ack: channel::OneshotSender<()>,
}

enum LifecycleMessage {
    Block(Block),
    Ack(Ack),
    Panic,
    Stop,
}

#[derive(Default)]
struct LifecycleActor {
    dropped: Option<channel::OneshotSender<()>>,
}

impl Drop for LifecycleActor {
    fn drop(&mut self) {
        if let Some(dropped) = self.dropped.take() {
            let _ = dropped.send(());
        }
    }
}

impl Actor for LifecycleActor {
    type Message = LifecycleMessage;

    async fn handle(&mut self, message: Self::Message, ctx: &mut Context<Self::Message>) {
        match message {
            LifecycleMessage::Block(message) => {
                let _ = message.started.send(());
                let _ = message.release.await;
            }
            LifecycleMessage::Ack(message) => {
                let _ = message.ack.send(());
            }
            #[expect(clippy::panic, reason = "the test needs an actor task that panics")]
            LifecycleMessage::Panic => panic!("completion test actor failure"),
            LifecycleMessage::Stop => ctx.stop(),
        }
    }
}

fn spawn_lifecycle_actor(system: &ActorSystem) -> ActorRef<LifecycleMessage> {
    system.spawn(LifecycleActor::default())
}

fn spawn_lifecycle_actor_with_capacity(system: &ActorSystem, capacity: NonZeroUsize) -> ActorRef<LifecycleMessage> {
    system.builder().capacity(capacity).spawn(LifecycleActor::default()).into()
}

async fn block_lifecycle_actor(actor: &ActorRef<LifecycleMessage>) -> channel::OneshotSender<()> {
    let (started_tx, started_rx) = channel::oneshot();
    let (release_tx, release_rx) = channel::oneshot();
    actor
        .tell(LifecycleMessage::Block(Block {
            started: started_tx,
            release: release_rx,
        }))
        .await
        .expect("failed to queue blocking message");

    started_rx.await.expect("actor never started blocking message");

    release_tx
}

async fn buffer_lifecycle_messages(actor: &ActorRef<LifecycleMessage>, count: usize) -> Vec<channel::OneshotReceiver<()>> {
    let mut buffered = Vec::with_capacity(count);

    for _ in 0..count {
        let (ack_tx, ack_rx) = channel::oneshot();
        actor
            .tell(LifecycleMessage::Ack(Ack { ack: ack_tx }))
            .await
            .expect("failed to queue buffered message");
        buffered.push(ack_rx);
    }

    buffered
}

#[arty::test]
async fn stop_skips_buffered_messages(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let actor = spawn_lifecycle_actor(&system);

    let (started_tx, started_rx) = channel::oneshot();
    let (release_tx, release_rx) = channel::oneshot();
    actor
        .tell(LifecycleMessage::Block(Block {
            started: started_tx,
            release: release_rx,
        }))
        .await
        .expect("failed to queue blocking message");

    started_rx.await.expect("actor never started blocking message");

    let (queued_tx, queued_rx) = channel::oneshot();
    actor
        .tell(LifecycleMessage::Ack(Ack { ack: queued_tx }))
        .await
        .expect("failed to queue buffered message");

    actor.stop().await.expect("stop failed");
    release_tx.send(()).expect("release should succeed");

    let (late_tx, _late_rx) = channel::oneshot();
    actor
        .tell(LifecycleMessage::Ack(Ack { ack: late_tx }))
        .await
        .expect_err("stopped actor must reject new messages");

    drop(actor);
    queued_rx.await.expect_err("buffered message should be dropped after stop");
}

#[arty::test]
async fn drain_processes_buffered_messages(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let actor = spawn_lifecycle_actor(&system);

    let (first_tx, first_rx) = channel::oneshot();
    actor
        .tell(LifecycleMessage::Ack(Ack { ack: first_tx }))
        .await
        .expect("failed to queue first message");

    let (second_tx, second_rx) = channel::oneshot();
    actor
        .tell(LifecycleMessage::Ack(Ack { ack: second_tx }))
        .await
        .expect("failed to queue second message");

    actor.drain().await.expect("drain failed");

    first_rx.await.expect("first buffered message was not drained");
    second_rx.await.expect("second buffered message was not drained");

    let (late_tx, _late_rx) = channel::oneshot();
    actor
        .tell(LifecycleMessage::Ack(Ack { ack: late_tx }))
        .await
        .expect_err("draining actor must reject new messages");
}

#[arty::test]
async fn explicit_capacity_applies_backpressure(cx: TaskContext) {
    const CAPACITY: usize = 2;

    let system = ActorSystem::new(&cx);
    let actor = spawn_lifecycle_actor_with_capacity(&system, NonZeroUsize::new(CAPACITY).unwrap());
    let release_tx = block_lifecycle_actor(&actor).await;
    let buffered = buffer_lifecycle_messages(&actor, CAPACITY).await;
    let (backpressured_tx, backpressured_rx) = channel::oneshot();
    let mut backpressured = pin!(actor.tell(LifecycleMessage::Ack(Ack { ack: backpressured_tx })));

    assert!(matches!(poll!(&mut backpressured), Poll::Pending));

    release_tx.send(()).expect("release should succeed");
    backpressured
        .await
        .expect("backpressured message should send after capacity is available");
    actor.drain().await.expect("drain should succeed");

    for ack in buffered {
        ack.await.expect("buffered message should be handled");
    }
    backpressured_rx.await.expect("backpressured message should be handled");
}

#[test]
fn completion_waits_for_handler_exit_after_stop() {
    run_lifecycle_test(|cx| async move {
        let system = ActorSystem::new(&cx);
        let (dropped, mut actor_dropped) = channel::oneshot();
        let spawned = system.builder().spawn(LifecycleActor { dropped: Some(dropped) });
        let release = block_lifecycle_actor(spawned.actor()).await;
        let mut buffered = buffer_lifecycle_messages(spawned.actor(), 1).await;
        let clock = completion_clock();

        spawned.actor().stop().await.expect("stop is admitted");
        // The scope drops this waiter before the next one starts.
        {
            let mut completion = pin!(spawned.wait_for_completion(&clock, completion_timeout()));
            assert!(matches!(poll!(&mut completion), Poll::Pending));
        }

        let observer = spawned.clone();
        // This waiter borrows `observer`, so the scope ends it before the drop below.
        {
            let mut another_wait = pin!(observer.wait_for_completion(&clock, completion_timeout()));
            assert!(matches!(poll!(&mut another_wait), Poll::Pending));
            release.send(()).expect("handler is still running");
            another_wait.await.expect("observer sees completion");
        }
        spawned
            .wait_for_completion(&completion_clock(), Duration::ZERO)
            .await
            .expect("completed task wins over zero timeout");

        assert!(matches!(poll!(&mut actor_dropped), Poll::Ready(Ok(()))));
        drop(observer);
        drop(spawned);
        buffered
            .pop()
            .expect("one buffered message")
            .await
            .expect_err("stop does not process buffered messages");
    });
}

#[test]
fn completion_waits_for_buffered_messages_after_drain() {
    run_lifecycle_test(|cx| async move {
        let system = ActorSystem::new(&cx);
        let spawned = system.builder().spawn(LifecycleActor::default());
        let release = block_lifecycle_actor(spawned.actor()).await;
        let mut buffered = buffer_lifecycle_messages(spawned.actor(), 2).await;
        let clock = completion_clock();

        spawned.actor().drain().await.expect("drain is admitted");
        let mut completion = pin!(spawned.wait_for_completion(&clock, completion_timeout()));
        assert!(matches!(poll!(&mut completion), Poll::Pending));
        release.send(()).expect("handler is still running");
        completion.await.expect("drain completes");

        for acknowledgement in &mut buffered {
            assert!(matches!(poll!(acknowledgement), Poll::Ready(Ok(()))));
        }
    });
}

#[test]
fn completion_observes_stream_actor_self_stop() {
    run_lifecycle_test(|cx| async move {
        let system = ActorSystem::new(&cx);
        let (dropped, mut actor_dropped) = channel::oneshot();
        let spawned = system
            .builder()
            .stream(futures::stream::iter([LifecycleMessage::Stop]))
            .spawn(LifecycleActor { dropped: Some(dropped) });

        within_turns(spawned.wait_for_completion(&completion_clock(), completion_timeout()))
            .await
            .expect("self-stopping actor completes");

        assert!(matches!(poll!(&mut actor_dropped), Poll::Ready(Ok(()))));
    });
}

// Keep the Arty runtime running after the actor panic so the waiter can observe it.
#[test]
fn completion_reports_an_actor_panic() {
    run_lifecycle_panic_test(|cx| async move {
        let system = ActorSystem::new(&cx);
        let spawned = system.builder().spawn(LifecycleActor::default());
        spawned
            .actor()
            .tell(LifecycleMessage::Panic)
            .await
            .expect("panic message is admitted");

        let exit = spawned
            .wait_for_completion(&completion_clock(), completion_timeout())
            .await
            .expect("a panicked actor has ended");

        assert_eq!(exit, enactor::ActorExit::Panicked);
    });
}

#[test]
fn completion_timeout_preserves_task_and_independent_waiter() {
    run_lifecycle_test(|cx| async move {
        let system = ActorSystem::new(&cx);
        let (dropped, mut actor_dropped) = channel::oneshot();
        let spawned = system.builder().spawn(LifecycleActor { dropped: Some(dropped) });
        let release = block_lifecycle_actor(spawned.actor()).await;
        let observer = spawned.clone();
        let clock = completion_clock();
        let mut longer_wait = pin!(observer.wait_for_completion(&clock, completion_timeout()));
        assert!(poll!(longer_wait.as_mut()).is_pending());

        let error = spawned
            .wait_for_completion(&completion_clock(), Duration::ZERO)
            .await
            .expect_err("blocked actor must time out");
        assert_eq!(error.timeout(), Duration::ZERO);
        assert!(poll!(&mut actor_dropped).is_pending());
        assert!(poll!(longer_wait.as_mut()).is_pending());

        let buffered = buffer_lifecycle_messages(spawned.actor(), 1).await;
        spawned.actor().drain().await.expect("drain is admitted");
        release.send(()).expect("timeout did not cancel the handler");
        longer_wait.await.expect("other observer still completes");
        spawned
            .wait_for_completion(&completion_clock(), Duration::ZERO)
            .await
            .expect("wait can be retried after timeout");
        for acknowledgement in buffered {
            acknowledgement.await.expect("buffered work was processed");
        }
        assert!(poll!(&mut actor_dropped).is_ready());
    });
}

#[test]
fn completion_timeout_uses_configured_duration() {
    run_lifecycle_test(|cx| async move {
        let system = ActorSystem::new(&cx);
        let spawned = system.builder().spawn(LifecycleActor::default());
        let release = block_lifecycle_actor(spawned.actor()).await;
        let control = tick::ClockControl::new().auto_advance_timers(true);
        let clock = control.to_clock();

        for timeout in [Duration::from_secs(7), Duration::from_secs(19)] {
            let started = clock.instant();
            let error = spawned
                .wait_for_completion(&clock, timeout)
                .await
                .expect_err("blocked task must exhaust the configured timeout");
            assert_eq!(error.timeout(), timeout);
            assert_eq!(
                error.to_string(),
                format!("completion wait timed out after {} ms", timeout.as_millis())
            );
            assert_eq!(clock.instant().duration_since(started), timeout);
        }

        spawned.actor().stop().await.expect("stop is admitted");
        release.send(()).expect("timed out task is still running");
        spawned
            .wait_for_completion(&completion_clock(), completion_timeout())
            .await
            .expect("task completes after release");
    });
}

#[test]
fn completion_releases_buffered_replies_while_sender_is_retained() {
    run_lifecycle_test(|cx| async move {
        let system = ActorSystem::new(&cx);
        let actor = system.builder().spawn(LifecycleActor::default());
        let retained = actor.actor().clone();
        let release = block_lifecycle_actor(&retained).await;
        let mut queued = buffer_lifecycle_messages(&retained, 1).await.pop().unwrap();
        actor.stop().await.unwrap();
        assert!(poll!(&mut queued).is_pending(), "the active handler still owns the inbox");

        release.send(()).unwrap();
        actor.wait_for_completion(&completion_clock(), completion_timeout()).await.unwrap();

        assert!(
            matches!(poll!(&mut queued), Poll::Ready(Err(_))),
            "actor completion must release queued messages without dropping retained senders"
        );
        assert!(retained.is_closed());
    });
}

#[test]
fn retained_handle_returns_unadmitted_messages() {
    run_lifecycle_test(|cx| async move {
        let system = ActorSystem::new(&cx);
        let spawned = system.builder().capacity(NonZeroUsize::MIN).spawn(LifecycleActor::default());
        let release = block_lifecycle_actor(spawned.actor()).await;
        let (accepted, handled) = channel::oneshot();
        spawned.try_tell(LifecycleMessage::Ack(Ack { ack: accepted })).unwrap();

        let (original, received) = channel::oneshot();
        let full = spawned.try_tell(LifecycleMessage::Ack(Ack { ack: original })).unwrap_err();
        assert!(full.is_full(), "a full inbox reports that it is full");
        let mut pending = pin!(spawned.tell_owned(full.into_message()));
        assert!(poll!(&mut pending).is_pending());
        let (waiting, delivered) = channel::oneshot();
        let mut pending_tell = pin!(spawned.tell(LifecycleMessage::Ack(Ack { ack: waiting })));
        assert!(poll!(&mut pending_tell).is_pending());
        release.send(()).unwrap();
        assert!(pending.await.is_ok());
        pending_tell.await.unwrap();
        received.await.unwrap();
        delivered.await.unwrap();
        handled.await.unwrap();

        spawned.drain().await.unwrap();
        spawned
            .wait_for_completion(&completion_clock(), completion_timeout())
            .await
            .unwrap();
        let (original, received) = channel::oneshot();
        let message = spawned.tell_owned(LifecycleMessage::Ack(Ack { ack: original })).await.unwrap_err();
        let closed = spawned.try_tell(message).unwrap_err();
        assert!(closed.is_closed(), "a closed inbox reports that it is closed");
        assert_eq!(closed.to_string(), "the actor inbox is closed");
        if let LifecycleMessage::Ack(returned) = closed.into_message() {
            returned.ack.send(()).unwrap();
        }
        received.await.unwrap();
    });
}

#[arty::test]
async fn stop_returns_a_waiting_tell_owned_message_while_the_handler_runs(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let spawned = system.builder().capacity(NonZeroUsize::MIN).spawn(LifecycleActor::default());
    let release = block_lifecycle_actor(spawned.actor()).await;
    let (queued, _queued_rx) = channel::oneshot();
    spawned.try_tell(LifecycleMessage::Ack(Ack { ack: queued })).unwrap();
    let (waiting, waiting_rx) = channel::oneshot();
    let mut pending = pin!(spawned.tell_owned(LifecycleMessage::Ack(Ack { ack: waiting })));
    assert!(poll!(&mut pending).is_pending());

    spawned.stop().await.unwrap();

    // The handler still runs and the inbox still exists, but the close wins.
    let Poll::Ready(Err(LifecycleMessage::Ack(returned))) = poll!(&mut pending) else {
        panic!("a close must give the waiting message back");
    };
    returned.ack.send(()).unwrap();
    waiting_rx.await.unwrap();
    release.send(()).unwrap();
}

struct Gated(Option<(channel::OneshotSender<()>, channel::OneshotReceiver<()>)>);

impl Actor for Gated {
    type Message = usize;

    async fn handle(&mut self, _: usize, _ctx: &mut Context<usize>) {
        if let Some((started, release)) = self.0.take() {
            started.send(()).expect("the test keeps the observer alive");
            release.await.expect("the test sends the release");
        }
    }
}

/// Spawns a [`Gated`] actor with `spawn`, holds its handler on the first
/// message, and counts the messages that its mailbox accepts before it is full.
async fn mailbox_capacity(spawn: impl FnOnce(Gated) -> ActorRef<usize>) -> usize {
    const MAX_PROBES: usize = 1024;

    let (started, ready) = channel::oneshot();
    let (release, gate) = channel::oneshot();
    let actor = spawn(Gated(Some((started, gate))));
    actor.tell(0).await.expect("the new actor accepts its first message");
    ready.await.expect("the actor starts the first message");

    let accepted = (1..=MAX_PROBES).take_while(|&value| actor.try_tell(value).is_ok()).count();

    actor.stop().await.expect("the actor is still running");
    release.send(()).expect("the actor waits for the release");
    accepted
}

#[arty::test]
async fn mailbox_holds_64_messages_by_default(cx: TaskContext) {
    let system = ActorSystem::new(&cx);

    let accepted = mailbox_capacity(|actor| system.spawn(actor)).await;
    let from_builder = mailbox_capacity(|actor| system.builder().spawn(actor).into()).await;

    assert_eq!((accepted, from_builder), (64, 64));
}

#[arty::test]
async fn system_capacity_applies_to_its_spawns(cx: TaskContext) {
    let system = ActorSystem::new(&cx).with_capacity(NonZeroUsize::new(4).unwrap());

    let accepted = mailbox_capacity(|actor| system.spawn(actor)).await;
    let from_builder = mailbox_capacity(|actor| system.builder().spawn(actor).into()).await;

    assert_eq!((system.capacity().get(), accepted, from_builder), (4, 4, 4));
}

#[arty::test]
async fn builder_capacity_overrides_the_system_capacity(cx: TaskContext) {
    let system = ActorSystem::new(&cx).with_capacity(NonZeroUsize::new(4).unwrap());

    let accepted = mailbox_capacity(|actor| system.builder().capacity(NonZeroUsize::new(2).unwrap()).spawn(actor).into()).await;

    assert_eq!(accepted, 2);
}

#[arty::test]
async fn drain_spam_preserves_buffered_messages(cx: TaskContext) {
    // Sixty-five crosses the 64-message inbox batch boundary without
    // repeating the same drain state under Miri.
    const BUFFERED_MESSAGES: usize = if cfg!(miri) { 65 } else { 256 };
    const DRAIN_REQUESTS: usize = if cfg!(miri) { 65 } else { 512 };

    let system = ActorSystem::new(&cx);
    let actor = spawn_lifecycle_actor_with_capacity(&system, NonZeroUsize::new(BUFFERED_MESSAGES + 1).unwrap());

    let release_tx = block_lifecycle_actor(&actor).await;
    let buffered = buffer_lifecycle_messages(&actor, BUFFERED_MESSAGES).await;

    for _ in 0..DRAIN_REQUESTS {
        actor.drain().await.expect("drain failed");
    }

    release_tx.send(()).expect("release should succeed");

    for ack in buffered {
        ack.await.expect("buffered message was not drained after control spam");
    }

    let (late_tx, _late_rx) = channel::oneshot();
    actor
        .tell(LifecycleMessage::Ack(Ack { ack: late_tx }))
        .await
        .expect_err("draining actor must reject new messages after control spam");
}

#[arty::test]
async fn stop_spam_drops_buffered_messages(cx: TaskContext) {
    // Sixty-five retains a plural buffered workload and crosses the
    // 64-message inbox batch boundary under Miri.
    const BUFFERED_MESSAGES: usize = if cfg!(miri) { 65 } else { 256 };
    const STOP_REQUESTS: usize = if cfg!(miri) { 65 } else { 512 };

    let system = ActorSystem::new(&cx);
    let actor = spawn_lifecycle_actor_with_capacity(&system, NonZeroUsize::new(BUFFERED_MESSAGES + 1).unwrap());

    let release_tx = block_lifecycle_actor(&actor).await;
    let buffered = buffer_lifecycle_messages(&actor, BUFFERED_MESSAGES).await;

    for _ in 0..STOP_REQUESTS {
        actor.stop().await.expect("stop failed");
    }

    release_tx.send(()).expect("release should succeed");

    let (late_tx, _late_rx) = channel::oneshot();
    actor
        .tell(LifecycleMessage::Ack(Ack { ack: late_tx }))
        .await
        .expect_err("stopped actor must reject new messages after control spam");

    drop(actor);

    for ack in buffered {
        ack.await.expect_err("buffered message should be dropped after stop spam");
    }
}
