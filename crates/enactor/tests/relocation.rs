// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests that Arty relocates the data of an actor that spawns on another
//! worker, and that it does not relocate the data on the current worker.

use std::thread::{self, ThreadId};

use arty::core::{Thread, ThreadAware};
use arty::task::Context as TaskContext;
use enactor::{Actor, ActorEvent, ActorExit, ActorRef, ActorSystem, Context, Reply};
use performables::sync::channel;
use thread_aware::{Unaware, unaware};

use crate::support::within_turns;

/// The source and the destination worker of each relocation of a [`Probe`].
type Relocations = Vec<(Option<ThreadId>, ThreadId)>;

/// Data for `make` that records each relocation.
#[derive(Default)]
struct Probe {
    relocations: Relocations,
}

impl ThreadAware for Probe {
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        self.relocations.push((source.map(Thread::id), destination.id()));
    }
}

/// What [`make_probed`] saw: the relocations of its data, and the thread that ran it.
type Seen = (Relocations, ThreadId);

/// The data of [`make_probed`]: a probe, and a channel that gets what `make` saw.
type ProbeData = (Probe, Unaware<channel::OneshotSender<Seen>>);

fn probe_data() -> (ProbeData, channel::OneshotReceiver<Seen>) {
    let (seen_tx, seen) = channel::oneshot();
    ((Probe::default(), unaware(seen_tx)), seen)
}

/// Sends what it saw to the test, then creates the actor.
fn make_probed((probe, seen): ProbeData) -> Where {
    let _ = seen.into_inner().send((probe.relocations, thread::current().id()));
    Where
}

/// Asks an actor for the thread that runs it.
struct ThreadOf(Reply<ThreadId>);

/// Answers [`ThreadOf`] with the thread that runs it.
struct Where;

impl Actor for Where {
    type Message = ThreadOf;

    async fn handle(&mut self, ThreadOf(reply): ThreadOf, _ctx: &mut Context<ThreadOf>) {
        let _ = reply.send(thread::current().id());
    }
}

/// Asks a [`Parent`] to spawn a child through its context.
struct SpawnChild(Reply<ActorRef<ThreadOf>>);

/// Spawns a [`Where`] child with `ctx.system()` and answers with its handle.
struct Parent;

impl Actor for Parent {
    type Message = SpawnChild;

    async fn handle(&mut self, SpawnChild(reply): SpawnChild, ctx: &mut Context<SpawnChild>) {
        let _ = reply.send(ctx.system().spawn(Where));
    }
}

/// Asks the forwarder to pass on a request and report its own thread.
struct Forward(ThreadOf, Reply<ThreadId>);

/// Forwards requests through the handle passed to `spawn_with`.
struct Forwarder {
    target: ActorRef<ThreadOf>,
}

impl Actor for Forwarder {
    type Message = Forward;

    async fn handle(&mut self, Forward(message, reply): Forward, _ctx: &mut Context<Forward>) {
        let _ = reply.send(thread::current().id());
        // If the send fails, the target's reply drops and the test fails.
        let _ = self.target.tell(message).await;
    }
}

/// The data of [`make_with_worker_state`]: state that belongs to a worker,
/// and a channel that gets what `make` saw.
type WorkerStateData = (
    TaskContext,
    ActorSystem,
    Unaware<channel::OneshotSender<(Thread, ActorRef<ThreadOf>)>>,
);

/// Sends the worker of the task context, and a child that the system
/// spawns, to the test. Then creates the actor.
fn make_with_worker_state((cx, system, seen): WorkerStateData) -> Where {
    let _ = seen.into_inner().send((cx.thread().clone(), system.spawn(Where)));
    Where
}

/// Sends each event that it gets to the test, with the thread that handled it.
struct Reporter {
    events: channel::Sender<(ActorEvent, ThreadId)>,
}

impl Actor for Reporter {
    type Message = ActorEvent;

    async fn handle(&mut self, event: ActorEvent, _ctx: &mut Context<ActorEvent>) {
        self.events
            .try_send((event, thread::current().id()))
            .expect("the test keeps the event receiver until the supervisor ends");
    }
}

#[arty::test(workers = 2)]
async fn spawn_with_on_another_worker_relocates_the_data_once_before_make(cx: TaskContext) {
    let other = cx.control().workers().find(|worker| worker != cx.thread()).unwrap();
    let (data, seen) = probe_data();

    let _actor = ActorSystem::new(&cx).builder().thread(other.clone()).spawn_with(data, make_probed);

    assert_eq!(seen.await.unwrap(), (vec![(Some(cx.thread().id()), other.id())], other.id()));
}

#[arty::test(workers = 2)]
async fn spawn_with_and_a_stream_on_another_worker_relocates_the_data_once_before_make(cx: TaskContext) {
    let other = cx.control().workers().find(|worker| worker != cx.thread()).unwrap();
    let (data, seen) = probe_data();

    let _actor = ActorSystem::new(&cx)
        .builder()
        .thread(other.clone())
        .stream(futures::stream::empty())
        .spawn_with(data, make_probed);

    assert_eq!(seen.await.unwrap(), (vec![(Some(cx.thread().id()), other.id())], other.id()));
}

#[arty::test(workers = 2)]
async fn spawn_with_on_the_current_worker_does_not_relocate_the_data(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let (data, from_system) = probe_data();
    let _actor = system.spawn_with(data, make_probed);
    let (data, from_builder) = probe_data();
    let _actor = system.builder().spawn_with(data, make_probed);
    let (data, from_this_thread) = probe_data();

    let _actor = system.builder().thread(cx.thread().clone()).spawn_with(data, make_probed);

    for seen in [from_system, from_builder, from_this_thread] {
        assert_eq!(seen.await.unwrap(), (Vec::new(), cx.thread().id()));
    }
}

#[arty::test(workers = 2)]
async fn context_system_of_an_actor_on_another_worker_spawns_children_there(cx: TaskContext) {
    let other = cx.control().workers().find(|worker| worker != cx.thread()).unwrap();
    let parent = ActorSystem::new(&cx).builder().thread(other.clone()).spawn_with((), |()| Parent);

    let child = parent.ask(SpawnChild).await.unwrap();

    assert_eq!(child.ask(ThreadOf).await.unwrap(), other.id());
}

#[arty::test(workers = 2)]
async fn task_context_and_system_in_the_data_arrive_bound_to_the_worker_of_the_actor(cx: TaskContext) {
    let other = cx.control().workers().find(|worker| worker != cx.thread()).unwrap();
    let system = ActorSystem::new(&cx);
    let (seen_tx, seen) = channel::oneshot();

    let _actor = system
        .builder()
        .thread(other.clone())
        .spawn_with((cx.clone(), system.clone(), unaware(seen_tx)), make_with_worker_state);

    let (context_worker, child) = seen.await.unwrap();
    assert_eq!(context_worker, other);
    assert_eq!(child.ask(ThreadOf).await.unwrap(), other.id());
}

#[arty::test(workers = 2)]
async fn actor_ref_in_the_data_still_sends_to_its_actor_from_another_worker(cx: TaskContext) {
    let other = cx.control().workers().find(|worker| worker != cx.thread()).unwrap();
    let system = ActorSystem::new(&cx);
    let target = system.spawn(Where);

    let forwarder = system
        .builder()
        .thread(other.clone())
        .spawn_with((target, other.id()), |(target, expected)| {
            assert_eq!(thread::current().id(), expected);
            Forwarder { target }
        });

    let (reply, target_thread) = Reply::channel();
    let forwarding_thread = forwarder.ask_with(ThreadOf(reply), Forward).await.unwrap();

    assert_eq!(forwarding_thread, other.id());
    assert_eq!(target_thread.await.unwrap(), cx.thread().id());
}

#[arty::test(workers = 2)]
async fn supervisor_on_the_spawning_worker_gets_started_then_ended_from_a_relocated_actor(cx: TaskContext) {
    let other = cx.control().workers().find(|worker| worker != cx.thread()).unwrap();
    let system = ActorSystem::new(&cx);
    let (events_tx, events) = channel::unbounded();
    let supervisor = system.builder().spawn(Reporter { events: events_tx });
    let (data, seen) = probe_data();
    let child = system
        .builder()
        .thread(other.clone())
        .supervisor(supervisor.actor(), |event| event)
        .spawn_with(data, make_probed);
    assert_eq!(seen.await.unwrap(), (vec![(Some(cx.thread().id()), other.id())], other.id()));

    child.stop().await.unwrap();

    assert_eq!(child.exit().await, ActorExit::Stopped);
    // `Started` was queued before the child handled anything, and `Ended`
    // comes from a task on this worker once the child ended. So both arrive
    // through work on this worker, and a missing event fails the test.
    let here = cx.thread().id();
    assert_eq!(within_turns(events.recv_async()).await.unwrap(), (ActorEvent::Started, here));
    assert_eq!(
        within_turns(events.recv_async()).await.unwrap(),
        (ActorEvent::Ended(ActorExit::Stopped), here)
    );
}
