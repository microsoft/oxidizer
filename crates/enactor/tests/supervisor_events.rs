// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests for the start and end events that an actor sends to its supervisor.

use std::num::NonZeroUsize;

use arty::task::Context as TaskContext;
use enactor::{Actor, ActorEvent, ActorExit, ActorSystem, Context, SpawnedActor};
use performables::sync::channel;

use crate::support::within_turns;

/// A message to the supervisor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Report {
    /// An event of the child.
    Child(ActorEvent),
    /// A message from the test.
    Note,
}

/// Sends each report that it gets to the test.
struct Reporter {
    reports: channel::Sender<Report>,
}

impl Actor for Reporter {
    type Message = Report;

    async fn handle(&mut self, report: Report, _ctx: &mut Context<Report>) {
        self.reports
            .try_send(report)
            .expect("each test keeps the report receiver until the supervisor ends");
    }
}

fn spawn_reporter(system: &ActorSystem) -> (SpawnedActor<Report>, channel::Receiver<Report>) {
    let (reports, received) = channel::unbounded();
    (system.builder().spawn(Reporter { reports }), received)
}

/// Waits for the next `count` values from `receiver`.
async fn next<T>(receiver: &channel::Receiver<T>, count: usize) -> Vec<T> {
    let mut values = Vec::with_capacity(count);
    for _ in 0..count {
        values.push(
            within_turns(receiver.recv_async())
                .await
                .expect("each test keeps a sender until it has all values"),
        );
    }
    values
}

enum Job {
    Record(u32),
    Panic,
}

/// A supervised actor.
#[derive(Default)]
struct Child {
    /// Gets a value when `on_start` runs.
    started: Option<channel::OneshotSender<()>>,
    /// Gets each value that the child records.
    handled: Option<channel::Sender<u32>>,
    /// Makes `on_start` panic.
    fail_to_start: bool,
}

impl Actor for Child {
    type Message = Job;

    fn on_start(&mut self, _ctx: &mut Context<Job>) {
        assert!(!self.fail_to_start, "child failure in on_start");
        if let Some(started) = self.started.take() {
            let _ = started.send(());
        }
    }

    async fn handle(&mut self, job: Job, _ctx: &mut Context<Job>) {
        match job {
            Job::Record(value) => {
                if let Some(handled) = &self.handled {
                    handled.try_send(value).expect("the test keeps the receiver until the actor ends");
                }
            }
            #[expect(clippy::panic, reason = "the test needs a handler that panics")]
            Job::Panic => panic!("child failure in a handler"),
        }
    }
}

/// A message to [`GatedReporter`].
enum Gated {
    /// Reports that the supervisor handles it, then waits until the test opens the gate.
    Hold(channel::OneshotSender<()>, channel::OneshotReceiver<()>),
    Report(Report),
}

/// Sends each report that it gets to the test, like [`Reporter`].
struct GatedReporter {
    reports: channel::Sender<Report>,
}

impl Actor for GatedReporter {
    type Message = Gated;

    async fn handle(&mut self, message: Gated, _ctx: &mut Context<Gated>) {
        match message {
            Gated::Hold(held, open) => {
                let _ = held.send(());
                let _ = open.await;
            }
            Gated::Report(report) => self
                .reports
                .try_send(report)
                .expect("each test keeps the report receiver until the supervisor ends"),
        }
    }
}

/// Handles every message without a reply.
struct Idle;

impl Actor for Idle {
    type Message = Dropped;

    async fn handle(&mut self, _message: Dropped, _ctx: &mut Context<Dropped>) {}
}

/// A supervisor message that sends its event to the test when it is dropped.
struct Dropped {
    event: ActorEvent,
    dropped: channel::Sender<ActorEvent>,
}

impl Drop for Dropped {
    fn drop(&mut self) {
        let _ = self.dropped.try_send(self.event);
    }
}

const STARTED: Report = Report::Child(ActorEvent::Started);

const fn ended(exit: ActorExit) -> Report {
    Report::Child(ActorEvent::Ended(exit))
}

#[arty::test]
async fn stop_sends_started_then_ended(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let (supervisor, reports) = spawn_reporter(&system);
    let child = system
        .builder()
        .supervisor(supervisor.actor(), Report::Child)
        .spawn(Child::default());

    child.stop().await.unwrap();

    assert_eq!(next(&reports, 2).await, [STARTED, ended(ActorExit::Stopped)]);
}

#[arty::test]
async fn drain_sends_started_then_ended(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let (supervisor, reports) = spawn_reporter(&system);
    let child = system
        .builder()
        .supervisor(supervisor.actor(), Report::Child)
        .spawn(Child::default());

    child.drain().await.unwrap();

    assert_eq!(next(&reports, 2).await, [STARTED, ended(ActorExit::Drained)]);
}

#[arty::test(panic = ignore)]
async fn handler_panic_sends_ended_panicked(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let (supervisor, reports) = spawn_reporter(&system);
    let child = system
        .builder()
        .supervisor(supervisor.actor(), Report::Child)
        .spawn(Child::default());

    child.tell(Job::Panic).await.unwrap();

    assert_eq!(next(&reports, 2).await, [STARTED, ended(ActorExit::Panicked)]);
}

#[arty::test(panic = ignore)]
async fn panic_in_on_start_sends_only_ended(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let (supervisor, reports) = spawn_reporter(&system);

    let child = system.builder().supervisor(supervisor.actor(), Report::Child).spawn(Child {
        fail_to_start: true,
        ..Child::default()
    });

    assert_eq!(within_turns(child.exit()).await, ActorExit::Panicked);
    // `Started` would arrive first, so the first report shows that it was not sent.
    assert_eq!(next(&reports, 1).await, [ended(ActorExit::Panicked)]);
}

#[arty::test]
async fn actor_from_spawn_with_sends_started_then_ended(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let (supervisor, reports) = spawn_reporter(&system);
    let child = system
        .builder()
        .supervisor(supervisor.actor(), Report::Child)
        .spawn_with((), |()| Child::default());

    child.stop().await.unwrap();

    assert_eq!(next(&reports, 2).await, [STARTED, ended(ActorExit::Stopped)]);
}

#[arty::test(panic = ignore)]
async fn panic_in_make_sends_only_ended(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let (supervisor, reports) = spawn_reporter(&system);

    let child = system
        .builder()
        .supervisor(supervisor.actor(), Report::Child)
        .spawn_with((), |()| -> Child { panic!("child failure in make") });

    assert_eq!(child.exit().await, ActorExit::Panicked);
    assert_eq!(next(&reports, 1).await, [ended(ActorExit::Panicked)]);
}

#[arty::test]
async fn started_waits_for_space_in_the_supervisor_mailbox(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let (reports_tx, reports) = channel::unbounded();
    let supervisor = system
        .builder()
        .capacity(NonZeroUsize::MIN)
        .spawn(GatedReporter { reports: reports_tx });
    // The supervisor reads nothing more until the test opens the gate.
    let (held_tx, held) = channel::oneshot();
    let (open_tx, open) = channel::oneshot::<()>();
    supervisor.try_tell(Gated::Hold(held_tx, open)).unwrap();
    held.await.unwrap();
    // This note fills the supervisor mailbox.
    supervisor.try_tell(Gated::Report(Report::Note)).unwrap();
    let (started_tx, started) = channel::oneshot();
    let (handled_tx, handled) = channel::unbounded();
    let child = system
        .builder()
        .supervisor(supervisor.actor(), |event| Gated::Report(Report::Child(event)))
        .spawn(Child {
            started: Some(started_tx),
            handled: Some(handled_tx),
            ..Child::default()
        });
    child.try_tell(Job::Record(1)).unwrap();

    // The child ran `on_start` on this worker, then waited to send `Started`
    // before the test could run again.
    within_turns(started).await.unwrap();
    assert_eq!(handled.try_recv().ok(), None);

    open_tx.send(()).unwrap();

    assert_eq!(within_turns(handled.recv_async()).await.unwrap(), 1);
    assert_eq!(next(&reports, 2).await, [Report::Note, STARTED]);
}

#[arty::test]
async fn closed_supervisor_drops_the_events_and_the_child_still_runs(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    // The supervisor stops, so its mailbox closes.
    let supervisor = system.builder().spawn(Idle);
    supervisor.stop().await.unwrap();
    assert_eq!(supervisor.exit().await, ActorExit::Stopped);
    let (dropped_tx, dropped) = channel::unbounded();
    let (handled_tx, handled) = channel::unbounded();

    let child = system
        .builder()
        .supervisor(supervisor.actor(), move |event| Dropped {
            event,
            dropped: dropped_tx.clone(),
        })
        .spawn(Child {
            handled: Some(handled_tx),
            ..Child::default()
        });
    child.tell(Job::Record(1)).await.unwrap();
    assert_eq!(within_turns(handled.recv_async()).await.unwrap(), 1);
    child.stop().await.unwrap();

    assert_eq!(child.exit().await, ActorExit::Stopped);
    assert_eq!(
        next(&dropped, 2).await,
        [ActorEvent::Started, ActorEvent::Ended(ActorExit::Stopped)]
    );
}
