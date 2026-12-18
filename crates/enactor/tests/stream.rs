// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use arty::task::Context as TaskContext;
use enactor::{Actor, ActorRef, ActorSystem, Context};
use futures::stream;
use performables::sync::channel;

use crate::support::{within_turns, yield_now};

#[derive(Debug)]
struct SinkActor {
    tx: channel::Sender<u32>,
}

impl Actor for SinkActor {
    type Message = u32;

    async fn handle(&mut self, message: Self::Message, _ctx: &mut Context<Self::Message>) {
        self.tx
            .send_async(message)
            .await
            .expect("sink receiver should stay open during the test");
    }
}

#[arty::test]
async fn stream_merges_channel_and_stream(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let (tx, rx) = channel::bounded(8);
    let actor: ActorRef<u32> = system
        .builder()
        .stream(stream::iter([10_u32, 20, 30]))
        .spawn(SinkActor { tx })
        .into();

    actor.tell(1).await.expect("direct message should send");

    // One channel message plus three stream items reach the same handler.
    let mut received = Vec::new();
    for _ in 0..4 {
        received.push(within_turns(rx.recv_async()).await.expect("item should arrive"));
    }
    received.sort_unstable();
    assert_eq!(received, [1, 10, 20, 30]);

    // The actor still receives messages after the stream is exhausted.
    actor.tell(2).await.expect("actor should remain addressable after the stream ends");
    assert_eq!(rx.recv_async().await.expect("post-stream message should arrive"), 2);

    actor.stop().await.expect("merged actor should stop cleanly");
}

#[arty::test]
async fn stream_delivers_all_stream_items(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let (tx, rx) = channel::bounded(8);
    let actor: ActorRef<u32> = system.builder().stream(stream::iter(0_u32..5)).spawn(SinkActor { tx }).into();

    // With no channel traffic, every stream item still reaches the handler.
    let mut received = Vec::new();
    for _ in 0..5 {
        received.push(within_turns(rx.recv_async()).await.expect("stream item should arrive"));
    }
    received.sort_unstable();
    assert_eq!(received, [0, 1, 2, 3, 4]);

    actor.stop().await.expect("stream actor should stop cleanly");
}

#[arty::test]
async fn empty_stream_actor(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let (tx, rx) = channel::bounded(8);
    let actor: ActorRef<u32> = system.builder().stream(stream::empty::<u32>()).spawn(SinkActor { tx }).into();

    // The stream ends immediately; the actor still serves its mailbox.
    actor.tell(7).await.expect("channel message should send");
    assert_eq!(rx.recv_async().await.expect("message should arrive"), 7);

    actor.stop().await.expect("actor should stop cleanly");
}

/// Counts the messages that it handles.
struct CountingActor {
    handled: Arc<AtomicUsize>,
}

impl Actor for CountingActor {
    type Message = u32;

    async fn handle(&mut self, _message: u32, _ctx: &mut Context<u32>) {
        self.handled.fetch_add(1, Ordering::Relaxed);
    }
}

#[arty::test]
async fn busy_actor_yields_the_worker_after_every_64_messages(cx: TaskContext) {
    const MESSAGE_COUNT: u32 = if cfg!(miri) { 129 } else { 256 };
    let handled = Arc::new(AtomicUsize::new(0));
    let actor = ActorSystem::new(&cx)
        .builder()
        .stream(stream::iter(0..MESSAGE_COUNT))
        .spawn(CountingActor {
            handled: Arc::clone(&handled),
        });

    // This task shares the worker with the actor, which always has a message
    // ready. The worker gives each of the two tasks one turn in each round, so
    // every turn of this task sees the messages of one turn of the actor.
    let mut seen = Vec::new();
    for _ in 0..100 {
        let count = handled.load(Ordering::Relaxed);
        seen.push(count);
        if count == MESSAGE_COUNT as usize {
            break;
        }
        yield_now().await;
    }
    let started = seen.iter().position(|&count| count != 0).unwrap_or(seen.len());

    let expected: &[usize] = if cfg!(miri) { &[64, 128, 129] } else { &[64, 128, 192, 256] };
    assert_eq!(seen[started..], *expected);
    actor.stop().await.unwrap();
}
