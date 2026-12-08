// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Basic actor tests.

use std::collections::HashSet;
use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
use std::time::Duration;

use enactor::{
    Actor, ActorExit, ActorId, ActorRef, ActorSystem, AskError, CompletionTimeoutError, Context, Inbox, Reply, SpawnedActor, TellError,
    TimerHandle, TryTellError,
};
use performables::sync::channel;

struct Reset {
    ack: channel::OneshotSender<()>,
}

enum Message {
    Ping(Reply<String>),
    Reset(Reset),
    RoundTrip(Reset, Reply<Reset>),
    Cancel(Reply<()>),
}

struct PongActor {
    count: u64,
}

impl Actor for PongActor {
    type Message = Message;

    async fn handle(&mut self, msg: Message, _ctx: &mut Context<Message>) {
        match msg {
            Message::Ping(reply) => {
                self.count += 1;
                let _ = reply.send(format!("pong #{}", self.count));
            }
            Message::Reset(message) => {
                self.count = 0;
                let _ = message.ack.send(());
            }
            Message::RoundTrip(message, reply) => {
                let _ = reply.send(message);
            }
            Message::Cancel(reply) => drop(reply),
        }
    }
}

#[arty::test]
async fn basic_ping_pong(cx: arty::task::Context) {
    let system = ActorSystem::new(&cx);
    let pong: ActorRef<Message> = system.spawn(PongActor { count: 0 });

    let reply: String = pong.ask(Message::Ping).await.expect("ping failed");
    assert_eq!(reply, "pong #1");

    let (reset_tx, reset_rx) = channel::oneshot();
    enactor::tell!(pong, Message::Reset(Reset { ack: reset_tx }))
        .await
        .expect("reset tell failed");
    reset_rx.await.expect("reset should be processed");

    let reply: String = pong.ask(Message::Ping).await.expect("second ping failed");
    assert_eq!(reply, "pong #1");

    pong.stop().await.expect("stop failed");
}

#[arty::test]
async fn retained_handle_forwards_messaging(cx: arty::task::Context) {
    let system = ActorSystem::new(&cx);
    let pong = system.builder().spawn(PongActor { count: 0 });

    assert_eq!(pong.ask(Message::Ping).await.unwrap(), "pong #1");
    assert_eq!(pong.actor().ask(Message::Ping).await.unwrap(), "pong #2");
    assert_eq!(
        pong.ask_timeout(cx.clock(), Duration::from_secs(5), Message::Ping).await.unwrap(),
        "pong #3"
    );

    let (reset_tx, reset_rx) = channel::oneshot();
    pong.tell(Message::Reset(Reset { ack: reset_tx })).await.unwrap();
    reset_rx.await.unwrap();
    assert_eq!(pong.ask(Message::Ping).await.unwrap(), "pong #1");

    let (reset_tx, reset_rx) = channel::oneshot();
    assert!(pong.tell_owned(Message::Reset(Reset { ack: reset_tx })).await.is_ok());
    reset_rx.await.unwrap();
    assert_eq!(pong.ask(Message::Ping).await.unwrap(), "pong #1");

    let (ack, received) = channel::oneshot();
    let returned = pong.ask_with(Reset { ack }, Message::RoundTrip).await.unwrap();
    returned.ack.send(()).unwrap();
    received.await.unwrap();

    let (ack, received) = channel::oneshot();
    let returned = pong
        .ask_with_timeout(Reset { ack }, cx.clock(), Duration::from_secs(5), Message::RoundTrip)
        .await
        .unwrap();
    returned.ack.send(()).unwrap();
    received.await.unwrap();

    assert!(pong.ask(Message::Cancel).await.unwrap_err().is_canceled());
    assert!(!pong.is_closed());
    pong.stop().await.unwrap();
    pong.wait_for_completion(cx.clock(), Duration::from_secs(5)).await.unwrap();
    assert!(pong.is_closed());

    pong.tell(Message::Cancel(Reply::channel().0)).await.unwrap_err();
    let error = pong.ask(Message::Ping).await.unwrap_err();
    assert!(error.is_closed());
    let (ack, _received) = channel::oneshot();
    let error = pong.ask_with(Reset { ack }, Message::RoundTrip).await.err().unwrap();
    assert!(error.is_closed());
    pong.stop().await.unwrap_err();
    pong.drain().await.unwrap_err();
}

fn assert_send_sync<T: Send + Sync>() {}

fn assert_send<T: Send>(_: &T) {}

#[test]
fn reply_returns_the_unsent_answer_when_the_receiver_is_dropped() {
    let (reply, answer) = Reply::channel();
    drop(answer);

    let error = reply.send(String::from("answer")).unwrap_err();

    assert!(error.is_closed());
    assert_eq!(error.into_inner(), "answer");
}

#[test]
fn dropped_reply_reports_cancellation_to_the_receiver() {
    let (reply, answer) = Reply::<()>::channel();
    drop(reply);

    let error = futures::executor::block_on(answer).unwrap_err();

    assert!(error.is_closed());
    assert!(AskError::from(error).is_canceled());
}

#[test]
fn handles_and_errors_can_move_between_threads() {
    assert_send_sync::<ActorRef<Message>>();
    assert_send_sync::<SpawnedActor<Message>>();
    assert_send_sync::<ActorSystem>();
    assert_send_sync::<TimerHandle>();
    assert_send_sync::<ActorId>();
    assert_send_sync::<ActorExit>();
    assert_send_sync::<TellError>();
    assert_send_sync::<AskError>();
    assert_send_sync::<CompletionTimeoutError>();
    assert_send_sync::<TryTellError<u32>>();
    assert_send::<Reply<String>>(&Reply::channel().0);
}

#[arty::test]
async fn handle_futures_can_move_between_threads(cx: arty::task::Context) {
    let pong = ActorSystem::new(&cx).builder().spawn(PongActor { count: 0 });
    let actor = pong.actor();
    let (ack, _acked) = channel::oneshot();

    // Each future is only created, never polled, so nothing is sent.
    assert_send(&actor.tell(Message::Cancel(Reply::channel().0)));
    assert_send(&actor.tell_owned(Message::Cancel(Reply::channel().0)));
    assert_send(&actor.ask(Message::Ping));
    assert_send(&actor.ask_with(Reset { ack }, Message::RoundTrip));
    assert_send(&actor.ask_timeout(cx.clock(), Duration::from_secs(1), Message::Ping));
    assert_send(&actor.stop());
    assert_send(&actor.drain());
    assert_send(&pong.exit());
    assert_send(&pong.wait_for_completion(cx.clock(), Duration::from_secs(1)));

    pong.stop().await.unwrap();
}

#[arty::test]
async fn ask_takes_a_closure_that_captures_data(cx: arty::task::Context) {
    let pong = ActorSystem::new(&cx).builder().spawn(PongActor { count: 0 });
    let (ack, acked) = channel::oneshot();
    let reset = Reset { ack };

    let echoed = pong.ask(move |reply| Message::RoundTrip(reset, reply)).await.unwrap();

    echoed.ack.send(()).unwrap();
    acked.await.unwrap();
}

fn future_size<A: 'static, F>(_: impl FnOnce(&'static A) -> F) -> usize {
    size_of::<F>()
}

/// A message type with no `Debug` impl.
struct Opaque;

#[arty::test]
async fn handles_print_without_debug_on_the_message(cx: arty::task::Context) {
    let (printed_tx, printed) = channel::oneshot();
    let spawned = ActorSystem::new(&cx)
        .builder()
        .spawn_with(async move |inbox: &mut Inbox<Opaque>, ctx: &Context<Opaque>| {
            let _ = printed_tx.send((format!("{inbox:?}"), format!("{ctx:?}")));
        });
    let id = spawned.id();
    let (inbox, ctx) = printed.await.unwrap();

    assert_eq!(format!("{:?}", spawned.actor()), format!("ActorRef {{ id: {id:?}, .. }}"));
    assert_eq!(
        format!("{spawned:?}"),
        format!("SpawnedActor {{ id: {id:?}, thread: {:?}, .. }}", spawned.thread())
    );
    assert_eq!(ctx, format!("Context {{ id: {id:?}, .. }}"));
    assert_eq!(inbox, "Inbox { state: Running, .. }");
    assert_eq!(format!("{:?}", Reply::<Opaque>::channel().0), "Reply { .. }");
}

#[test]
fn retained_handle_futures_match_actor_ref_sizes() {
    type Payload = [u8; 1024];
    type Request = (Payload, Reply<()>);

    for (method, reference, retained) in [
        (
            "tell",
            future_size(|actor: &'static ActorRef<Payload>| actor.tell([0; 1024])),
            future_size(|actor: &'static SpawnedActor<Payload>| actor.tell([0; 1024])),
        ),
        (
            "tell_owned",
            future_size(|actor: &'static ActorRef<Payload>| actor.tell_owned([0; 1024])),
            future_size(|actor: &'static SpawnedActor<Payload>| actor.tell_owned([0; 1024])),
        ),
        (
            "ask",
            future_size(|actor: &'static ActorRef<Reply<()>>| actor.ask(std::convert::identity)),
            future_size(|actor: &'static SpawnedActor<Reply<()>>| actor.ask(std::convert::identity)),
        ),
        (
            "ask_with",
            future_size(|actor: &'static ActorRef<Request>| actor.ask_with([0; 1024], |payload, reply| (payload, reply))),
            future_size(|actor: &'static SpawnedActor<Request>| actor.ask_with([0; 1024], |payload, reply| (payload, reply))),
        ),
        (
            "stop",
            future_size(|actor: &'static ActorRef<Payload>| actor.stop()),
            future_size(|actor: &'static SpawnedActor<Payload>| actor.stop()),
        ),
        (
            "drain",
            future_size(|actor: &'static ActorRef<Payload>| actor.drain()),
            future_size(|actor: &'static SpawnedActor<Payload>| actor.drain()),
        ),
    ] {
        assert_eq!(retained, reference, "{method} must not add another future state machine");
    }
}

#[arty::test]
async fn retained_handle_requests_remain_lazy(cx: arty::task::Context) {
    let system = ActorSystem::new(&cx);
    let pong = system.builder().spawn(PongActor { count: 0 });
    let stop = pong.stop();
    let drain = pong.drain();
    let ping = pong.ask(Message::Ping);

    assert_eq!(pong.ask(Message::Ping).await.unwrap(), "pong #1");
    drop((stop, drain, ping));
    assert_eq!(pong.ask(Message::Ping).await.unwrap(), "pong #2");

    pong.drain().await.unwrap();
    pong.wait_for_completion(cx.clock(), Duration::from_secs(5)).await.unwrap();
}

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

#[arty::test]
async fn clones_of_a_handle_are_equal(cx: arty::task::Context) {
    let actor: ActorRef<Identify> = ActorSystem::new(&cx).spawn(IdActor);

    let clone = actor.clone();

    assert_eq!(clone, actor);
}

#[arty::test]
async fn handles_of_different_actors_are_not_equal_and_hash_differently(cx: arty::task::Context) {
    let system = ActorSystem::new(&cx);
    let first: ActorRef<Identify> = system.spawn(IdActor);
    let second: ActorRef<Identify> = system.spawn(IdActor);
    let hasher = BuildHasherDefault::<DefaultHasher>::default();

    assert_ne!(first, second);
    assert_eq!(hasher.hash_one(&first), hasher.hash_one(first.clone()));
    assert_ne!(hasher.hash_one(&first), hasher.hash_one(&second));
}

#[arty::test]
async fn spawns_from_different_systems_get_different_ids(cx: arty::task::Context) {
    let first: ActorRef<Identify> = ActorSystem::new(&cx).spawn(IdActor);
    let second: ActorRef<Identify> = ActorSystem::new(&cx).spawn(IdActor);

    assert_ne!(first.id(), second.id());
}

#[arty::test]
async fn hash_set_keeps_one_handle_per_actor(cx: arty::task::Context) {
    let system = ActorSystem::new(&cx);
    let first: ActorRef<Identify> = system.spawn(IdActor);
    let second: ActorRef<Identify> = system.spawn(IdActor);

    #[expect(
        clippy::mutable_key_type,
        reason = "ActorRef compares and hashes only its ActorId, which never changes"
    )]
    let handles: HashSet<ActorRef<Identify>> = [first.clone(), second.clone(), first, second].into_iter().collect();

    assert_eq!(handles.len(), 2);
}

#[arty::test]
async fn ask_macro_accepts_a_borrowed_handle(cx: arty::task::Context) {
    let spawned = ActorSystem::new(&cx).builder().spawn(PongActor { count: 0 });
    let (ack, _ack_rx) = channel::oneshot();

    let ping = enactor::ask!(spawned.actor(), Message::Ping).await.unwrap();
    let returned = enactor::ask!(spawned.actor(), Message::RoundTrip(Reset { ack })).await;

    assert_eq!((ping.as_str(), returned.is_ok()), ("pong #1", true));
}

#[arty::test]
async fn context_id_matches_the_spawned_id(cx: arty::task::Context) {
    let spawned = ActorSystem::new(&cx).builder().spawn(IdActor);

    let id = spawned.actor().ask(Identify::Id).await.unwrap();

    assert_eq!(id, spawned.id());
}
