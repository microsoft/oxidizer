// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests for asks with a deadline.

use std::error::Error;
use std::num::NonZeroUsize;
use std::pin::pin;
use std::time::Duration;

use arty::task::Context as TaskContext;
use enactor::{Actor, ActorRef, ActorSystem, AskError, Context, Reply, TellError};
use futures::poll;
use performables::sync::channel;
use tick::{Clock, ClockControl};

const TIMEOUT: Duration = Duration::from_secs(1);

struct Gate {
    started: channel::OneshotSender<()>,
    release: channel::OneshotReceiver<()>,
}

enum Request {
    Echo(u32, Reply<u32>),
    Ping(Reply<()>),
    Hold(Reply<u32>),
    Cancel(Reply<u32>),
    Block(Gate),
}

#[derive(Default)]
struct Responder {
    held: Vec<Reply<u32>>,
}

impl Actor for Responder {
    type Message = Request;

    async fn handle(&mut self, request: Request, _ctx: &mut Context<Request>) {
        match request {
            Request::Echo(value, reply) => {
                let _ = reply.send(value);
            }
            Request::Ping(reply) => {
                let _ = reply.send(());
            }
            Request::Hold(reply) => self.held.push(reply),
            Request::Cancel(reply) => drop(reply),
            Request::Block(gate) => {
                let _ = gate.started.send(());
                let _ = gate.release.await;
            }
        }
    }
}

/// A clock that never moves, so a deadline never passes.
fn frozen_clock() -> Clock {
    ClockControl::new().to_clock()
}

/// A clock that jumps to each timer deadline, so a deadline passes as soon as it is set.
fn rushing_clock() -> Clock {
    ClockControl::new().auto_advance_timers(true).to_clock()
}

fn is_tell_error(error: &AskError) -> bool {
    error.source().and_then(|source| source.downcast_ref::<TellError>()).is_some()
}

async fn block(actor: &ActorRef<Request>) -> channel::OneshotSender<()> {
    let (started, started_rx) = channel::oneshot();
    let (release, release_rx) = channel::oneshot();
    actor
        .tell(Request::Block(Gate {
            started,
            release: release_rx,
        }))
        .await
        .expect("the actor accepts the blocking request");
    started_rx.await.expect("the actor starts the blocking request");
    release
}

#[arty::test]
async fn reply_before_the_deadline_is_returned(cx: TaskContext) {
    let actor: ActorRef<Request> = ActorSystem::new(&cx).spawn(Responder::default());

    let value = actor.ask_with_timeout(7, &frozen_clock(), TIMEOUT, Request::Echo).await.unwrap();

    assert_eq!(value, 7);
}

#[arty::test]
async fn dropped_reply_before_the_deadline_is_canceled(cx: TaskContext) {
    let actor: ActorRef<Request> = ActorSystem::new(&cx).spawn(Responder::default());

    let error = actor.ask_timeout(&frozen_clock(), TIMEOUT, Request::Cancel).await.unwrap_err();

    assert_eq!(
        (error.is_canceled(), error.is_timeout(), error.is_closed(), is_tell_error(&error)),
        (true, false, false, false)
    );
}

#[arty::test]
async fn missing_reply_times_out(cx: TaskContext) {
    let actor: ActorRef<Request> = ActorSystem::new(&cx).spawn(Responder::default());
    let control = ClockControl::new();
    let clock = control.to_clock();
    let mut ask = pin!(actor.ask_timeout(&clock, TIMEOUT, Request::Hold));
    // The mailbox takes the request, and the actor holds its reply.
    assert!(poll!(ask.as_mut()).is_pending());

    control.advance(TIMEOUT);
    let error = ask.await.unwrap_err();

    assert_eq!(
        (error.is_timeout(), error.is_canceled(), error.is_closed(), is_tell_error(&error)),
        (true, false, false, false)
    );
}

#[arty::test]
async fn full_mailbox_past_the_deadline_times_out(cx: TaskContext) {
    let actor: ActorRef<Request> = ActorSystem::new(&cx)
        .builder()
        .capacity(NonZeroUsize::MIN)
        .spawn(Responder::default())
        .into();
    let release = block(&actor).await;
    let (queued, _queued_rx) = Reply::channel();
    actor.try_tell(Request::Echo(0, queued)).map_err(|_full| ()).unwrap();

    let error = actor
        .ask_with_timeout(1, &rushing_clock(), TIMEOUT, Request::Echo)
        .await
        .unwrap_err();

    assert!(error.is_timeout());
    release.send(()).unwrap();
}

#[arty::test]
async fn stopped_actor_is_not_a_timeout(cx: TaskContext) {
    let actor: ActorRef<Request> = ActorSystem::new(&cx).spawn(Responder::default());
    actor.stop().await.unwrap();

    let error = actor.ask_timeout(&frozen_clock(), TIMEOUT, Request::Hold).await.unwrap_err();

    assert_eq!((error.is_timeout(), is_tell_error(&error)), (false, true));
}

#[arty::test]
async fn ask_timeout_macro_appends_the_reply_to_a_payload_variant(cx: TaskContext) {
    let actor: ActorRef<Request> = ActorSystem::new(&cx).spawn(Responder::default());
    let clock = frozen_clock();

    let value = enactor::ask_timeout!(actor, Request::Echo(5), &clock, TIMEOUT).await.unwrap();

    assert_eq!(value, 5);
}

#[arty::test]
async fn ask_timeout_macro_accepts_a_zero_payload_variant(cx: TaskContext) {
    let actor: ActorRef<Request> = ActorSystem::new(&cx).spawn(Responder::default());
    let clock = frozen_clock();

    enactor::ask_timeout!(actor, Request::Ping, &clock, TIMEOUT).await.unwrap();
}

#[arty::test]
async fn ask_timeout_macro_works_on_a_spawned_handle(cx: TaskContext) {
    let actor = ActorSystem::new(&cx).builder().spawn(Responder::default());
    let clock = frozen_clock();

    let value = enactor::ask_timeout!(actor, Request::Echo(5), &clock, TIMEOUT).await.unwrap();

    assert_eq!(value, 5);
}
