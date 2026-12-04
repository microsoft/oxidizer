// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Caller locations reported by Arty for actor and monitor tasks.

use arty::runtime::hook::{HookFn, TaskSpawn};
use arty::task::Context as TaskContext;
use enactor::{Actor, ActorRef, ActorSystem, Context, Inbox};
use thread_aware::unaware;

struct Idle;

impl Actor for Idle {
    type Message = ();

    async fn handle(&mut self, (): (), _ctx: &mut Context<()>) {}
}

fn record_spawns(cx: &TaskContext) -> flume::Receiver<String> {
    let (sender, receiver) = flume::unbounded();
    cx.control().on(HookFn::<TaskSpawn, _>::new(unaware(sender), |event, sender| {
        let _ = sender.clone().into_inner().send(format!("{event:?}"));
    }));
    receiver
}

fn assert_location(receiver: &flume::Receiver<String>, line: u32, column: u32) {
    let events: Vec<_> = receiver.try_iter().collect();
    assert_eq!(events.len(), 1, "{events:?}");
    let location = events[0]
        .split_once("location: Location { file: ")
        .and_then(|(_, location)| location.split_once(", line: "));
    let expected_file = format!("{:?}", file!());
    assert_eq!(location.map(|(file, _)| file), Some(expected_file.as_str()), "{}", events[0]);
    let coordinates = location.and_then(|(_, location)| location.split_once(", column: "));
    let actual_line = coordinates.map(|(line, _)| line.parse::<u32>());
    assert_eq!(actual_line, Some(Ok(line)), "{}", events[0]);
    let actual_column = coordinates
        .and_then(|(_, column)| column.split_once(" }"))
        .map(|(column, _)| column.parse::<u32>());
    assert_eq!(actual_column, Some(Ok(column)), "{}", events[0]);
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

        let builder = system.builder().thread(worker.clone()).stream(futures::stream::empty());
        let line = line!() + 1;
        let actor = builder.spawn(Idle);
        assert_location(&locations, line, 29);
        actor.stop().await.unwrap();
        actor.exit().await;

        let builder = system.builder().thread(worker).stream(futures::stream::empty());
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
