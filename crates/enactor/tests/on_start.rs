// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests for the `on_start` hook of an actor.

use std::time::Duration;

use arty::task::Context as TaskContext;
use enactor::{Actor, ActorExit, ActorSystem, Context};
use performables::sync::channel;
use tick::ClockControl;

use crate::support::within_turns;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    Started,
    Handled(u32),
    ShutDown,
}

/// What [`Starter`] does in `on_start` after it records `Started`.
enum Start {
    Nothing,
    Stop,
    Timer(Duration),
    Panic,
}

struct Starter {
    start: Start,
    events: channel::Sender<Event>,
}

impl Starter {
    fn record(&self, event: Event) {
        self.events
            .try_send(event)
            .expect("each test keeps the event receiver until the actor ends");
    }
}

impl Actor for Starter {
    type Message = u32;

    fn on_start(&mut self, ctx: &mut Context<u32>) {
        self.record(Event::Started);
        match self.start {
            Start::Nothing => {}
            Start::Stop => ctx.stop(),
            Start::Timer(delay) => {
                ctx.start_timer(delay, 0);
            }
            #[expect(clippy::panic, reason = "the test needs an on_start hook that panics")]
            Start::Panic => panic!("on_start failure"),
        }
    }

    async fn handle(&mut self, value: u32, _ctx: &mut Context<u32>) {
        self.record(Event::Handled(value));
    }

    async fn on_shutdown(&mut self) {
        self.record(Event::ShutDown);
    }
}

fn starter(start: Start) -> (Starter, channel::Receiver<Event>) {
    let (events, received) = channel::unbounded();
    (Starter { start, events }, received)
}

fn received(events: &channel::Receiver<Event>) -> Vec<Event> {
    std::iter::from_fn(|| events.try_recv().ok()).collect()
}

#[arty::test]
async fn on_start_runs_before_the_first_message(cx: TaskContext) {
    let (actor, events) = starter(Start::Nothing);
    let spawned = ActorSystem::new(&cx).builder().spawn(actor);
    // The actor task has not run yet, so this message waits in the mailbox.
    spawned.try_tell(1).unwrap();

    spawned.drain().await.unwrap();

    assert_eq!(spawned.exit().await, ActorExit::Drained);
    assert_eq!(received(&events), [Event::Started, Event::Handled(1), Event::ShutDown]);
}

#[arty::test]
async fn stop_in_on_start_ends_the_actor_before_a_queued_message(cx: TaskContext) {
    let (actor, events) = starter(Start::Stop);
    let spawned = ActorSystem::new(&cx).builder().spawn(actor);
    spawned.try_tell(1).unwrap();

    assert_eq!(within_turns(spawned.exit()).await, ActorExit::Stopped);
    assert_eq!(received(&events), [Event::Started, Event::ShutDown]);
}

#[arty::test]
async fn timer_started_in_on_start_sends_its_message(cx: TaskContext, control: ClockControl) {
    let (actor, events) = starter(Start::Timer(Duration::from_secs(1)));
    let _spawned = ActorSystem::new(&cx).builder().spawn(actor);
    // The actor waits for a message once `on_start` returns, so the delay has started.
    assert_eq!(within_turns(events.recv_async()).await.unwrap(), Event::Started);

    control.advance(Duration::from_secs(1));

    assert_eq!(within_turns(events.recv_async()).await.unwrap(), Event::Handled(0));
}

#[arty::test(panic = ignore)]
async fn panic_in_on_start_skips_on_shutdown(cx: TaskContext) {
    let (actor, events) = starter(Start::Panic);
    let spawned = ActorSystem::new(&cx).builder().spawn(actor);
    spawned.try_tell(1).unwrap();

    assert_eq!(within_turns(spawned.exit()).await, ActorExit::Panicked);
    assert_eq!(received(&events), [Event::Started]);
}
