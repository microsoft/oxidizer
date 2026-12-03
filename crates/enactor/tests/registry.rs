// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests for the registry of an actor system.

use arty::task::Context as TaskContext;
use enactor::{Actor, ActorId, ActorRef, ActorSystem, Context, Name, Reply};

enum Identify {
    Id(Reply<ActorId>),
}

struct IdActor;

impl Actor for IdActor {
    type Message = Identify;

    async fn handle(&mut self, msg: Identify, ctx: &mut Context<Identify>) {
        let Identify::Id(reply) = msg;
        let _ = reply.send(ctx.id());
    }
}

/// Answers with the id of the actor that holds [`WORKER`] in the registry of its own system.
struct Finder;

impl Actor for Finder {
    type Message = Reply<Option<ActorId>>;

    async fn handle(&mut self, reply: Reply<Option<ActorId>>, ctx: &mut Context<Self::Message>) {
        let _ = reply.send(ctx.system().lookup(&WORKER).map(|worker| worker.id()));
    }
}

const WORKER: Name<Identify> = Name::from_static("worker");

#[arty::test]
async fn lookup_finds_the_registered_actor(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let worker = system.builder().spawn(IdActor);
    system.register(WORKER, &worker).unwrap();

    let found = system.lookup(&WORKER).unwrap();

    assert_eq!(found.ask(Identify::Id).await.unwrap(), worker.id());
}

#[arty::test]
async fn register_fails_while_an_open_actor_holds_the_name(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    system.register(WORKER, system.spawn(IdActor)).unwrap();

    let error = system.register(WORKER, system.spawn(IdActor)).unwrap_err();

    assert_eq!(
        (error.name(), error.to_string()),
        ("worker", r#"actor name "worker" is already taken"#.to_owned())
    );
}

#[arty::test]
async fn stopped_actor_gives_its_name_to_a_new_actor(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let old: ActorRef<Identify> = system.spawn(IdActor);
    system.register(WORKER, &old).unwrap();
    old.stop().await.unwrap();

    let new = system.spawn(IdActor);
    system.register(WORKER, &new).unwrap();

    assert_eq!(system.lookup(&WORKER), Some(new));
}

#[arty::test]
async fn clones_and_bound_systems_share_the_registry_but_a_new_system_does_not(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let worker = system.spawn(IdActor);
    system.register(WORKER, &worker).unwrap();

    let seen = (
        system.clone().lookup(&WORKER),
        system.bind(&cx).lookup(&WORKER),
        ActorSystem::new(&cx).lookup(&WORKER),
    );

    assert_eq!(seen, (Some(worker.clone()), Some(worker), None));
}

#[arty::test(workers = 2)]
async fn actor_on_another_worker_finds_names_through_its_context(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let worker = system.builder().spawn(IdActor);
    system.register(WORKER, &worker).unwrap();
    let other = cx.control().workers().find(|thread| thread != cx.thread()).unwrap();
    let finder = system.builder().thread(other).spawn(Finder);

    let found = finder.actor().ask(std::convert::identity).await.unwrap();

    assert_eq!(found, Some(worker.id()));
}
