// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Caller locations reported by Arty for actor, monitor, and supervisor tasks.

use arty::runtime::hook::{HookFn, TaskSpawn};
use arty::task::Context as TaskContext;
use enactor::{Actor, ActorRef, ActorSystem, Context, Inbox};
use futures::stream::empty;
use performables::sync::channel::{Receiver, unbounded};
use thread_aware::unaware;

struct Idle;

impl Actor for Idle {
    type Message = ();

    async fn handle(&mut self, (): (), _ctx: &mut Context<()>) {}
}

fn record_spawns(cx: &TaskContext) -> Receiver<String> {
    let (sender, receiver) = unbounded();
    cx.control().on(HookFn::<TaskSpawn, _>::new(unaware(sender), |event, sender| {
        _ = sender.clone().into_inner().try_send(format!("{event:?}"));
        Ok(())
    }));
    receiver
}

fn assert_location(receiver: &Receiver<String>, line: u32, column: u32) {
    assert_locations(receiver, 1, line, column);
}

/// Asserts that exactly `count` tasks were spawned, all from the given line and column.
fn assert_locations(receiver: &Receiver<String>, count: usize, line: u32, column: u32) {
    // Spawn hooks run before spawn returns, so a missing event is not a worker race.
    let events: Vec<String> = std::iter::from_fn(|| receiver.try_recv().ok()).collect();
    assert_eq!(events.len(), count, "unexpected spawn events: {events:?}");
    for event in &events {
        assert_event_location(event, line, column);
    }
}

fn assert_event_location(event: &str, line: u32, column: u32) {
    let location = event
        .split_once("location: Location { file: ")
        .and_then(|(_, location)| location.split_once(", line: "));
    let expected_file = format!("{:?}", file!());
    assert_eq!(location.map(|(file, _)| file), Some(expected_file.as_str()), "{event:?}");
    let coordinates = location.and_then(|(_, location)| location.split_once(", column: "));
    let actual_line = coordinates.map(|(line, _)| line.parse::<u32>());
    assert_eq!(actual_line, Some(Ok(line)), "{event:?}");
    let actual_column = coordinates
        .and_then(|(_, column)| column.split_once(" }"))
        .map(|(column, _)| column.parse::<u32>());
    assert_eq!(actual_column, Some(Ok(column)), "{event:?}");
}

#[track_caller]
fn spawn_through_wrapper(system: &ActorSystem) -> ActorRef<()> {
    system.spawn(Idle)
}

#[arty::test(workers = 2)]
async fn actor_tasks_report_the_spawn_call_on_each_worker(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let locations = record_spawns(&cx);

    let line = line!() + 1;
    let actor = system.spawn(Idle);
    assert_location(&locations, line, 24);
    actor.stop().await.unwrap();

    let line = line!() + 1;
    let actor = system.spawn_with(async |inbox: &mut Inbox<()>, _ctx: &Context<()>| while inbox.recv().await.is_ok() {});
    assert_location(&locations, line, 24);
    actor.stop().await.unwrap();

    let line = line!() + 1;
    let actor = system.spawn_from(|_cx| Idle);
    assert_location(&locations, line, 24);
    actor.stop().await.unwrap();

    let line = line!() + 1;
    let actor = spawn_through_wrapper(&system);
    assert_location(&locations, line, 17);
    actor.stop().await.unwrap();

    let other = cx.control().workers().find(|worker| worker != cx.thread()).unwrap();
    for worker in [cx.thread().clone(), other] {
        let builder = system.builder().thread(worker.clone());
        let line = line!() + 1;
        let actor = builder.spawn(Idle);
        assert_location(&locations, line, 29);
        actor.stop().await.unwrap();
        actor.exit().await;

        let builder = system.builder().thread(worker.clone());
        let line = line!() + 1;
        let actor = builder.spawn_with(async |inbox: &mut Inbox<()>, _ctx: &Context<()>| while inbox.recv().await.is_ok() {});
        assert_location(&locations, line, 29);
        actor.stop().await.unwrap();
        actor.exit().await;

        let builder = system.builder().thread(worker.clone());
        let line = line!() + 1;
        let actor = builder.spawn_from(|_cx| Idle);
        assert_location(&locations, line, 29);
        actor.stop().await.unwrap();
        actor.exit().await;

        let builder = system.builder().thread(worker.clone()).stream(empty());
        let line = line!() + 1;
        let actor = builder.spawn(Idle);
        assert_location(&locations, line, 29);
        actor.stop().await.unwrap();
        actor.exit().await;

        let builder = system.builder().thread(worker.clone()).stream(empty());
        let line = line!() + 1;
        let actor = builder.spawn_from(|_cx| Idle);
        assert_location(&locations, line, 29);
        actor.stop().await.unwrap();
        actor.exit().await;

        let builder = system.builder().thread(worker).stream(empty());
        let line = line!() + 1;
        let actor = builder.spawn_with(async |inbox: &mut Inbox<()>, _ctx: &Context<()>| while inbox.recv().await.is_ok() {});
        assert_location(&locations, line, 29);
        actor.stop().await.unwrap();
        actor.exit().await;
    }
}

#[arty::test]
async fn monitor_task_reports_the_monitor_call(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let worker = system.builder().spawn(Idle);
    let supervisor = system.builder().spawn(Idle);
    let locations = record_spawns(&cx);

    let line = line!() + 1;
    system.monitor(&worker, supervisor.actor(), |_| ());
    assert_location(&locations, line, 12);

    worker.stop().await.unwrap();
    worker.exit().await;
    supervisor.stop().await.unwrap();
    supervisor.exit().await;
}

#[arty::test(workers = 2)]
async fn supervised_spawns_report_the_spawn_call_for_the_actor_and_its_end_task(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let supervisor = system.builder().spawn(Idle);
    let other = cx.control().workers().find(|worker| worker != cx.thread()).unwrap();
    let locations = record_spawns(&cx);

    for worker in [cx.thread().clone(), other] {
        let builder = system.builder().thread(worker.clone()).supervisor(supervisor.actor(), |_| ());
        let line = line!() + 1;
        let actor = builder.spawn(Idle);
        assert_locations(&locations, 2, line, 29);
        actor.stop().await.unwrap();
        actor.exit().await;

        let builder = system.builder().thread(worker.clone()).supervisor(supervisor.actor(), |_| ());
        let line = line!() + 1;
        let actor = builder.spawn_from(|_cx| Idle);
        assert_locations(&locations, 2, line, 29);
        actor.stop().await.unwrap();
        actor.exit().await;

        let builder = system.builder().thread(worker.clone()).supervisor(supervisor.actor(), |_| ());
        let line = line!() + 1;
        let actor = builder.spawn_with(async |inbox: &mut Inbox<()>, _ctx: &Context<()>| while inbox.recv().await.is_ok() {});
        assert_locations(&locations, 2, line, 29);
        actor.stop().await.unwrap();
        actor.exit().await;

        let builder = system
            .builder()
            .thread(worker.clone())
            .supervisor(supervisor.actor(), |_| ())
            .stream(empty());
        let line = line!() + 1;
        let actor = builder.spawn(Idle);
        assert_locations(&locations, 2, line, 29);
        actor.stop().await.unwrap();
        actor.exit().await;

        let builder = system
            .builder()
            .thread(worker.clone())
            .supervisor(supervisor.actor(), |_| ())
            .stream(empty());
        let line = line!() + 1;
        let actor = builder.spawn_from(|_cx| Idle);
        assert_locations(&locations, 2, line, 29);
        actor.stop().await.unwrap();
        actor.exit().await;

        let builder = system
            .builder()
            .thread(worker)
            .supervisor(supervisor.actor(), |_| ())
            .stream(empty());
        let line = line!() + 1;
        let actor = builder.spawn_with(async |inbox: &mut Inbox<()>, _ctx: &Context<()>| while inbox.recv().await.is_ok() {});
        assert_locations(&locations, 2, line, 29);
        actor.stop().await.unwrap();
        actor.exit().await;
    }

    supervisor.stop().await.unwrap();
    supervisor.exit().await;
}
