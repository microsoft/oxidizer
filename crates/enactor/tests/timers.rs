// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Timers that an actor starts through its context.

use std::time::Duration;

use arty::task::Context as TaskContext;
use enactor::{Actor, ActorExit, ActorRef, ActorSystem, Context, Reply, TimerHandle};
use performables::sync::channel;
use tick::ClockControl;

use crate::support::{within_turns, yield_now};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    Fired,
    Tick(u32),
    Mailbox(u32),
}

enum Message {
    StartTimer(Duration),
    /// Starts a timer and does not keep its handle, so `Cancel` cannot reach it.
    StartOther(Duration),
    StartInterval(Duration),
    StartAndCancel,
    Cancel,
    /// Records `Fired`, then starts a zero-delay timer that sends this message again.
    Again,
    Record(Event),
    Sync(Reply<()>),
}

struct TimerActor {
    events: channel::Sender<Event>,
    timer: Option<TimerHandle>,
}

impl Actor for TimerActor {
    type Message = Message;

    async fn handle(&mut self, message: Message, ctx: &mut Context<Message>) {
        match message {
            Message::StartTimer(delay) => self.timer = Some(ctx.start_timer(delay, Message::Record(Event::Fired))),
            Message::StartOther(delay) => {
                ctx.start_timer(delay, Message::Record(Event::Fired));
            }
            Message::StartInterval(period) => {
                let mut ticks = 0;
                self.timer = Some(ctx.start_interval(period, move || {
                    ticks += 1;
                    Message::Record(Event::Tick(ticks))
                }));
            }
            Message::StartAndCancel => ctx.start_timer(Duration::ZERO, Message::Record(Event::Fired)).cancel(),
            Message::Cancel => {
                if let Some(timer) = &self.timer {
                    timer.cancel();
                }
            }
            Message::Again => {
                self.events
                    .try_send(Event::Fired)
                    .expect("each test keeps the event receiver until the actor ends");
                ctx.start_timer(Duration::ZERO, Message::Again);
            }
            Message::Record(event) => self
                .events
                .try_send(event)
                .expect("each test keeps the event receiver until the actor ends"),
            Message::Sync(reply) => {
                let _ = reply.send(());
            }
        }
    }
}

fn spawn_timer_actor(system: &ActorSystem) -> (ActorRef<Message>, channel::Receiver<Event>) {
    let (events, received) = channel::unbounded();
    (system.spawn(TimerActor { events, timer: None }), received)
}

/// Returns after the actor handled every message that was sent before this call.
async fn sync(actor: &ActorRef<Message>) {
    actor
        .ask(Message::Sync)
        .await
        .expect("the actor runs until the test ends, and it answers every Sync");
}

fn received(events: &channel::Receiver<Event>) -> Vec<Event> {
    std::iter::from_fn(|| events.try_recv().ok()).collect()
}

#[arty::test]
async fn timer_sends_its_message_once_after_the_delay(cx: TaskContext, control: ClockControl) {
    let (actor, events) = spawn_timer_actor(&ActorSystem::new(&cx));
    actor.tell(Message::StartTimer(Duration::from_secs(5))).await.unwrap();
    sync(&actor).await;

    control.advance(Duration::from_secs(4));
    sync(&actor).await;
    assert_eq!(received(&events), Vec::<Event>::new());

    control.advance(Duration::from_secs(1));
    sync(&actor).await;
    assert_eq!(received(&events), [Event::Fired]);

    control.advance(Duration::from_secs(5));
    sync(&actor).await;
    assert_eq!(received(&events), Vec::<Event>::new());
}

#[arty::test]
async fn timer_message_comes_before_waiting_mailbox_messages(cx: TaskContext, control: ClockControl) {
    let (actor, events) = spawn_timer_actor(&ActorSystem::new(&cx));
    actor.tell(Message::StartTimer(Duration::from_secs(1))).await.unwrap();
    sync(&actor).await;

    control.advance(Duration::from_secs(1));
    actor.tell(Message::Record(Event::Mailbox(1))).await.unwrap();
    actor.tell(Message::Record(Event::Mailbox(2))).await.unwrap();
    sync(&actor).await;

    assert_eq!(received(&events), [Event::Fired, Event::Mailbox(1), Event::Mailbox(2)]);
}

#[arty::test]
async fn timer_with_an_earlier_deadline_wakes_a_waiting_actor(cx: TaskContext, control: ClockControl) {
    let (actor, events) = spawn_timer_actor(&ActorSystem::new(&cx));
    actor.tell(Message::StartOther(Duration::from_secs(5))).await.unwrap();
    // The actor then waits for the 5 second timer.
    sync(&actor).await;
    actor.tell(Message::StartTimer(Duration::from_secs(1))).await.unwrap();
    sync(&actor).await;

    // Nothing else wakes the actor, so only the 1 second timer can.
    control.advance(Duration::from_secs(1));

    assert_eq!(within_turns(events.recv_async()).await.unwrap(), Event::Fired);
}

#[arty::test]
async fn interval_keeps_sending_while_the_mailbox_stays_empty(cx: TaskContext, control: ClockControl) {
    let (actor, events) = spawn_timer_actor(&ActorSystem::new(&cx));
    actor.tell(Message::StartInterval(Duration::from_secs(1))).await.unwrap();
    sync(&actor).await;

    control.advance(Duration::from_secs(1));
    let first = within_turns(events.recv_async()).await.unwrap();
    control.advance(Duration::from_secs(1));
    let second = within_turns(events.recv_async()).await.unwrap();

    assert_eq!((first, second), (Event::Tick(1), Event::Tick(2)));
}

enum Turn {
    /// From a timer. The handler of the first one starts the second timer.
    Timer(u32),
    /// From the mailbox. The handler waits until the test sends on the channel.
    Hold(u32, channel::OneshotReceiver<()>),
    Sync(Reply<()>),
}

/// Starts its first timer in `on_start`, and records each timer and mailbox message.
struct TurnActor {
    events: channel::Sender<Event>,
}

impl TurnActor {
    fn record(&self, event: Event) {
        self.events
            .try_send(event)
            .expect("each test keeps the event receiver until the actor ends");
    }
}

impl Actor for TurnActor {
    type Message = Turn;

    fn on_start(&mut self, ctx: &mut Context<Turn>) {
        ctx.start_timer(Duration::from_secs(1), Turn::Timer(1));
    }

    async fn handle(&mut self, turn: Turn, ctx: &mut Context<Turn>) {
        match turn {
            Turn::Timer(number) => {
                self.record(Event::Tick(number));
                if number == 1 {
                    ctx.start_timer(Duration::from_secs(1), Turn::Timer(2));
                }
            }
            Turn::Hold(value, release) => {
                self.record(Event::Mailbox(value));
                let _ = release.await;
            }
            Turn::Sync(reply) => {
                let _ = reply.send(());
            }
        }
    }
}

#[arty::test]
async fn timer_started_before_a_mailbox_message_starts_at_that_receive(cx: TaskContext, control: ClockControl) {
    let (events_tx, events) = channel::unbounded();
    let actor = ActorSystem::new(&cx).spawn(TurnActor { events: events_tx });
    // The actor ran `on_start` and waits for a message, so the delay of the first timer has started.
    actor.ask(Turn::Sync).await.unwrap();
    control.advance(Duration::from_secs(1));
    let (release_tx, release) = channel::oneshot::<()>();
    actor.tell(Turn::Hold(100, release)).await.unwrap();
    let first = within_turns(events.recv_async()).await.unwrap();
    let second = within_turns(events.recv_async()).await.unwrap();
    assert_eq!((first, second), (Event::Tick(1), Event::Mailbox(100)));

    // The second timer started at the receive that gave the mailbox message,
    // so it is due once the mailbox handler has taken a second.
    control.advance(Duration::from_secs(1));
    release_tx.send(()).unwrap();

    assert_eq!(within_turns(events.recv_async()).await.unwrap(), Event::Tick(2));
}

#[arty::test]
async fn timer_due_before_the_first_message_comes_before_a_waiting_mailbox_message(cx: TaskContext, control: ClockControl) {
    let (events_tx, events) = channel::unbounded();
    let actor = ActorSystem::new(&cx).spawn(TurnActor { events: events_tx });
    // The actor runs `on_start` and waits for its first message, so the delay of its timer has started.
    yield_now().await;

    // The timer is due, and a mailbox message waits, before the actor got any message.
    control.advance(Duration::from_secs(1));
    let (release_tx, release) = channel::oneshot::<()>();
    actor.tell(Turn::Hold(100, release)).await.unwrap();
    let first = within_turns(events.recv_async()).await.unwrap();
    let second = within_turns(events.recv_async()).await.unwrap();
    release_tx.send(()).unwrap();

    assert_eq!((first, second), (Event::Tick(1), Event::Mailbox(100)));
}

#[arty::test]
async fn cancelling_one_timer_keeps_the_other_running(cx: TaskContext, control: ClockControl) {
    let (actor, events) = spawn_timer_actor(&ActorSystem::new(&cx));
    actor.tell(Message::StartTimer(Duration::from_secs(1))).await.unwrap();
    actor.tell(Message::StartOther(Duration::from_secs(5))).await.unwrap();
    actor.tell(Message::Cancel).await.unwrap();
    sync(&actor).await;

    control.advance(Duration::from_secs(1));
    sync(&actor).await;
    let after_one_second = received(&events);
    control.advance(Duration::from_secs(4));
    sync(&actor).await;

    assert_eq!((after_one_second, received(&events)), (Vec::new(), vec![Event::Fired]));
}

#[arty::test]
async fn cancelling_a_timer_that_fired_does_nothing(cx: TaskContext, control: ClockControl) {
    let (actor, events) = spawn_timer_actor(&ActorSystem::new(&cx));
    actor.tell(Message::StartTimer(Duration::from_secs(1))).await.unwrap();
    sync(&actor).await;
    control.advance(Duration::from_secs(1));
    sync(&actor).await;

    actor.tell(Message::Cancel).await.unwrap();
    actor.tell(Message::Record(Event::Mailbox(1))).await.unwrap();
    sync(&actor).await;

    assert_eq!(received(&events), [Event::Fired, Event::Mailbox(1)]);
}

#[arty::test]
async fn timer_and_mailbox_messages_take_turns(cx: TaskContext, control: ClockControl) {
    let (actor, events) = spawn_timer_actor(&ActorSystem::new(&cx));
    actor.tell(Message::StartTimer(Duration::from_secs(1))).await.unwrap();
    actor.tell(Message::StartOther(Duration::from_secs(1))).await.unwrap();
    sync(&actor).await;

    // Both timers are due, and two mailbox messages wait.
    control.advance(Duration::from_secs(1));
    actor.tell(Message::Record(Event::Mailbox(1))).await.unwrap();
    actor.tell(Message::Record(Event::Mailbox(2))).await.unwrap();
    sync(&actor).await;

    assert_eq!(
        received(&events),
        [Event::Fired, Event::Mailbox(1), Event::Fired, Event::Mailbox(2)]
    );
}

#[arty::test]
async fn timer_past_the_range_of_the_clock_never_fires(cx: TaskContext, control: ClockControl) {
    let (actor, events) = spawn_timer_actor(&ActorSystem::new(&cx));
    actor.tell(Message::StartTimer(Duration::MAX)).await.unwrap();
    actor.tell(Message::Record(Event::Mailbox(1))).await.unwrap();
    sync(&actor).await;

    control.advance(Duration::from_hours(24 * 365));
    sync(&actor).await;
    assert_eq!(received(&events), [Event::Mailbox(1)]);
}

#[arty::test]
async fn interval_repeats_without_a_catch_up_burst(cx: TaskContext, control: ClockControl) {
    let (actor, events) = spawn_timer_actor(&ActorSystem::new(&cx));
    actor.tell(Message::StartInterval(Duration::from_secs(1))).await.unwrap();
    sync(&actor).await;

    control.advance(Duration::from_secs(1));
    sync(&actor).await;
    control.advance(Duration::from_secs(1));
    sync(&actor).await;
    assert_eq!(received(&events), [Event::Tick(1), Event::Tick(2)]);

    // Ten missed periods give one message, and the next period starts after it.
    control.advance(Duration::from_secs(10));
    sync(&actor).await;
    assert_eq!(received(&events), [Event::Tick(3)]);
}

#[arty::test]
async fn cancelled_timer_sends_nothing(cx: TaskContext, control: ClockControl) {
    let (actor, events) = spawn_timer_actor(&ActorSystem::new(&cx));
    actor.tell(Message::StartAndCancel).await.unwrap();
    actor.tell(Message::StartInterval(Duration::from_secs(1))).await.unwrap();
    sync(&actor).await;
    control.advance(Duration::from_secs(1));
    sync(&actor).await;
    assert_eq!(received(&events), [Event::Tick(1)]);

    actor.tell(Message::Cancel).await.unwrap();
    sync(&actor).await;
    control.advance(Duration::from_secs(5));
    sync(&actor).await;
    assert_eq!(received(&events), Vec::<Event>::new());
}

#[arty::test]
async fn zero_delay_counts_as_one_millisecond(cx: TaskContext, control: ClockControl) {
    let (actor, events) = spawn_timer_actor(&ActorSystem::new(&cx));

    // The timer of `Again` is not due at once, so the mailbox message gets through.
    actor.tell(Message::Again).await.unwrap();
    actor.tell(Message::Record(Event::Mailbox(1))).await.unwrap();
    within_turns(sync(&actor)).await;
    assert_eq!(received(&events), [Event::Fired, Event::Mailbox(1)]);

    control.advance(Duration::from_millis(1));
    within_turns(sync(&actor)).await;
    assert_eq!(received(&events), [Event::Fired]);
}

#[arty::test]
async fn zero_period_counts_as_one_millisecond(cx: TaskContext, control: ClockControl) {
    let (actor, events) = spawn_timer_actor(&ActorSystem::new(&cx));

    actor.tell(Message::StartInterval(Duration::ZERO)).await.unwrap();
    actor.tell(Message::Record(Event::Mailbox(1))).await.unwrap();
    within_turns(sync(&actor)).await;
    assert_eq!(received(&events), [Event::Mailbox(1)]);

    control.advance(Duration::from_millis(1));
    within_turns(sync(&actor)).await;
    assert_eq!(received(&events), [Event::Tick(1)]);
}

#[arty::test]
async fn drain_ends_the_timers(cx: TaskContext, control: ClockControl) {
    let system = ActorSystem::new(&cx);
    let (events_tx, events) = channel::unbounded();
    let actor = system.builder().spawn(TimerActor {
        events: events_tx,
        timer: None,
    });
    actor.tell(Message::StartTimer(Duration::from_secs(1))).await.unwrap();
    sync(actor.actor()).await;
    actor.tell(Message::Record(Event::Mailbox(1))).await.unwrap();

    // The timer is due, but the actor reads the drain request first.
    control.advance(Duration::from_secs(1));
    actor.drain().await.unwrap();

    assert_eq!(actor.exit().await, ActorExit::Drained);
    assert_eq!(received(&events), [Event::Mailbox(1)]);
}

/// Starts an interval in `on_start` whose message factory holds a sender.
struct IntervalOwner {
    factory_alive: Option<channel::OneshotSender<()>>,
}

impl Actor for IntervalOwner {
    type Message = u32;

    fn on_start(&mut self, ctx: &mut Context<u32>) {
        let factory_alive = self.factory_alive.take();
        ctx.start_interval(Duration::from_secs(1), move || {
            let _ = &factory_alive;
            0
        });
    }

    async fn handle(&mut self, _value: u32, _ctx: &mut Context<u32>) {}
}

#[arty::test]
async fn ended_actor_drops_its_timers(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let (factory_alive, factory_dropped) = channel::oneshot::<()>();
    let actor = system.builder().spawn(IntervalOwner {
        factory_alive: Some(factory_alive),
    });

    actor.stop().await.unwrap();

    assert_eq!(actor.exit().await, ActorExit::Stopped);
    factory_dropped.await.unwrap_err();
}
