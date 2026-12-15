// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests for how an actor reports its exit.

use std::num::NonZeroUsize;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Wake, Waker};
use std::time::Duration;

use arty::runtime::{Runtime, ThreadPool};
use arty::task::Context as TaskContext;
use enactor::{Actor, ActorExit, ActorSystem, Context};
use performables::sync::channel;
use thread_aware::unaware;

use crate::support::within_turns;

/// Upper bound for completion waits that are expected to succeed.
const COMPLETION_TIMEOUT: Duration = Duration::from_secs(5);

const PANIC_MESSAGE: &str = "exit test actor failure";

enum Command {
    Stop,
    Drain,
    StopThenDrain,
    Panic,
    /// Reports that the handler runs, then waits until the test releases it.
    Wait(channel::OneshotSender<()>, channel::OneshotReceiver<()>),
    /// Works like `Wait`, then panics.
    WaitThenPanic(channel::OneshotSender<()>, channel::OneshotReceiver<()>),
}

struct ExitActor;

impl Actor for ExitActor {
    type Message = Command;

    async fn handle(&mut self, command: Command, ctx: &mut Context<Command>) {
        match command {
            Command::Stop => ctx.stop(),
            Command::Drain => ctx.drain(),
            Command::StopThenDrain => {
                ctx.stop();
                ctx.drain();
            }
            #[expect(clippy::panic, reason = "the test needs a handler that panics")]
            Command::Panic => panic!("{PANIC_MESSAGE}"),
            Command::Wait(entered, release) => {
                let _ = entered.send(());
                let _ = release.await;
            }
            Command::WaitThenPanic(entered, release) => {
                let _ = entered.send(());
                let _ = release.await;
                #[expect(clippy::panic, reason = "the test needs a handler that panics")]
                {
                    panic!("{PANIC_MESSAGE}");
                }
            }
        }
    }
}

/// Records whether a waker was woken.
#[derive(Default)]
struct WakeFlag(AtomicBool);

impl Wake for WakeFlag {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Returns a `Wait` command, a receiver that completes when its handler runs,
/// and a sender that releases the handler.
fn wait_command() -> (Command, channel::OneshotReceiver<()>, channel::OneshotSender<()>) {
    let (entered, entered_rx) = channel::oneshot();
    let (release, release_rx) = channel::oneshot();
    (Command::Wait(entered, release_rx), entered_rx, release)
}

fn single_worker_runtime() -> Runtime {
    Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .build()
        .expect("one worker is a valid runtime configuration")
}

#[arty::test]
async fn external_stop_reports_stopped(cx: TaskContext) {
    let spawned = ActorSystem::new(&cx).builder().spawn(ExitActor);

    spawned.actor().stop().await.unwrap();

    assert_eq!(spawned.exit().await, ActorExit::Stopped);
}

#[arty::test]
async fn external_drain_reports_drained(cx: TaskContext) {
    let spawned = ActorSystem::new(&cx).builder().spawn(ExitActor);

    spawned.actor().drain().await.unwrap();

    assert_eq!(spawned.exit().await, ActorExit::Drained);
}

#[arty::test]
async fn context_stop_reports_stopped(cx: TaskContext) {
    let spawned = ActorSystem::new(&cx).builder().spawn(ExitActor);

    spawned.actor().tell(Command::Stop).await.unwrap();

    assert_eq!(within_turns(spawned.exit()).await, ActorExit::Stopped);
}

#[arty::test]
async fn context_drain_reports_drained(cx: TaskContext) {
    let spawned = ActorSystem::new(&cx).builder().spawn(ExitActor);

    spawned.actor().tell(Command::Drain).await.unwrap();

    assert_eq!(within_turns(spawned.exit()).await, ActorExit::Drained);
}

#[arty::test]
async fn context_drain_closes_the_mailbox_before_the_buffered_messages_run(cx: TaskContext) {
    let spawned = ActorSystem::new(&cx).builder().spawn(ExitActor);
    let (wait, entered, release) = wait_command();
    spawned.actor().tell(Command::Drain).await.unwrap();
    spawned.actor().tell(wait).await.unwrap();

    entered.await.unwrap();

    assert!(
        spawned.actor().is_closed(),
        "the drain closes the mailbox while the actor still runs"
    );
    release.send(()).unwrap();
    assert_eq!(within_turns(spawned.exit()).await, ActorExit::Drained);
}

#[arty::test(panic = ignore)]
async fn context_stop_drops_the_messages_after_it(cx: TaskContext) {
    let spawned = ActorSystem::new(&cx).builder().spawn(ExitActor);

    spawned.actor().tell(Command::Stop).await.unwrap();
    spawned.actor().tell(Command::Panic).await.unwrap();

    assert_eq!(within_turns(spawned.exit()).await, ActorExit::Stopped);
}

#[arty::test(panic = ignore)]
async fn end_of_the_actor_wakes_a_send_that_waits_for_space(cx: TaskContext) {
    let spawned = ActorSystem::new(&cx).builder().capacity(NonZeroUsize::MIN).spawn(ExitActor);
    let (entered_tx, entered) = channel::oneshot();
    let (release, release_rx) = channel::oneshot();
    spawned.actor().tell(Command::WaitThenPanic(entered_tx, release_rx)).await.unwrap();
    entered.await.unwrap();
    // The mailbox holds one message, so this message fills it until the actor ends.
    spawned.actor().tell(Command::Drain).await.unwrap();
    let woken = Arc::new(WakeFlag::default());
    let waker = Waker::from(Arc::clone(&woken));
    let mut waiting = pin!(spawned.actor().tell(Command::Stop));
    assert!(waiting.as_mut().poll(&mut std::task::Context::from_waker(&waker)).is_pending());

    release.send(()).unwrap();

    assert_eq!(spawned.exit().await, ActorExit::Panicked);
    assert!(woken.0.load(Ordering::SeqCst), "the end of the actor wakes a waiting send");
    assert!(waiting.await.is_err());
}

#[arty::test]
async fn context_drain_after_stop_still_stops(cx: TaskContext) {
    let spawned = ActorSystem::new(&cx).builder().spawn(ExitActor);

    spawned.actor().tell(Command::StopThenDrain).await.unwrap();

    assert_eq!(within_turns(spawned.exit()).await, ActorExit::Stopped);
}

#[test]
fn display_says_how_the_actor_ended() {
    let texts = [ActorExit::Stopped, ActorExit::Drained, ActorExit::Panicked, ActorExit::Aborted].map(|exit| exit.to_string());

    assert_eq!(
        texts,
        [
            "actor stopped",
            "actor drained its mailbox and stopped",
            "actor panicked",
            "runtime aborted the actor task",
        ]
    );
}

#[arty::test(panic = ignore)]
async fn handler_panic_reports_panicked(cx: TaskContext) {
    let spawned = ActorSystem::new(&cx).builder().spawn(ExitActor);

    spawned.actor().tell(Command::Panic).await.unwrap();

    assert_eq!(spawned.exit().await, ActorExit::Panicked);
}

#[arty::test(panic = ignore)]
async fn every_completion_waiter_sees_a_handler_panic(cx: TaskContext) {
    let spawned = ActorSystem::new(&cx).builder().spawn(ExitActor);
    spawned.actor().tell(Command::Panic).await.unwrap();
    let clone = spawned.clone();

    let first = spawned.wait_for_completion(cx.clock(), COMPLETION_TIMEOUT).await.unwrap();
    let second = clone.wait_for_completion(cx.clock(), COMPLETION_TIMEOUT).await.unwrap();

    assert_eq!((first, second), (ActorExit::Panicked, ActorExit::Panicked));
}

#[arty::test]
async fn clones_and_late_waiters_see_the_same_exit(cx: TaskContext) {
    let spawned = ActorSystem::new(&cx).builder().spawn(ExitActor);
    let clone = spawned.clone();
    let early = clone.exit();

    spawned.actor().drain().await.unwrap();
    let early = early.await;
    let late = spawned.exit().await;

    assert_eq!(
        (early, late, clone.exit().await),
        (ActorExit::Drained, ActorExit::Drained, ActorExit::Drained)
    );
}

#[test]
fn thread_of_another_runtime_reports_aborted() {
    let home = single_worker_runtime();
    let other = single_worker_runtime();
    let foreign = other.scheduler().block_on(async |cx| cx.thread().clone()).unwrap();

    let exit = home
        .scheduler()
        .block_on(async move |cx| {
            let spawned = ActorSystem::new(&cx).builder().thread(foreign).spawn_with((), |()| ExitActor);
            // Arty rejects the spawn here, so the exit needs no work on the other runtime.
            within_turns(spawned.exit()).await
        })
        .unwrap();

    assert_eq!(exit, ActorExit::Aborted);
    home.stop().unwrap();
    other.stop().unwrap();
}

#[test]
fn runtime_stop_reports_aborted() {
    let runtime = single_worker_runtime();
    let spawned = runtime
        .scheduler()
        .block_on(async |cx| ActorSystem::new(&cx).builder().spawn(ExitActor))
        .unwrap();

    runtime.stop().unwrap();

    assert_eq!(futures::executor::block_on(spawned.exit()), ActorExit::Aborted);
}

/// Records each number that it handles.
struct Recorder {
    handled: channel::Sender<u32>,
}

impl Actor for Recorder {
    type Message = u32;

    async fn handle(&mut self, id: u32, _ctx: &mut Context<u32>) {
        self.handled.try_send(id).expect("the test keeps the receiver until the actor ends");
    }
}

#[arty::test(workers = 2)]
async fn drain_handles_every_message_that_a_send_on_another_worker_admitted(cx: TaskContext) {
    let (handled_tx, handled) = channel::unbounded();
    let recorder = ActorSystem::new(&cx).builder().spawn(Recorder { handled: handled_tx });
    let other_worker = cx.control().workers().find(|worker| worker != cx.thread()).unwrap();
    let producer = cx
        .scheduler()
        .spawn_at(&other_worker, unaware(recorder.actor().clone()), |actor| async move {
            let actor = actor.into_inner();
            let mut admitted = Vec::new();
            // The drain closes the mailbox long before this bound.
            for id in 0..100_000 {
                if actor.tell(id).await.is_err() {
                    break;
                }
                admitted.push(id);
            }
            unaware(admitted)
        });

    // Drain while the producer on the other worker still sends.
    let first = handled.recv_async().await.unwrap();
    recorder.drain().await.unwrap();
    let admitted = producer.await.unwrap().into_inner();

    assert_eq!(recorder.exit().await, ActorExit::Drained);
    let all_handled: Vec<u32> = std::iter::once(first)
        .chain(std::iter::from_fn(|| handled.try_recv().ok()))
        .collect();
    assert_eq!(all_handled, admitted);
}
