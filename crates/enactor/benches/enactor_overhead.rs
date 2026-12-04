// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Request-reply overhead of an actor, compared with a plain task.
//!
//! The workload follows the `overhead` benchmark of the kameo actor library.
//! Each iteration sends one `u32` and waits until the same value comes back.
//!
//! - `actor` uses [`ActorRef::ask_with`](enactor::ActorRef::ask_with).
//! - `bounded_ask_timeout` uses [`ActorRef::ask_with_timeout`](enactor::ActorRef::ask_with_timeout)
//!   with a deadline that never passes, so it shows the cost of the deadline.
//! - `bounded_ask_receive_loop` uses `ActorRef::ask_with` on an actor written
//!   as a receive loop with [`ActorBuilder::spawn_with`](enactor::ActorBuilder::spawn_with).
//! - `plain_task` uses a task that reads a bounded `performables` channel with
//!   `poll_recv` and replies through a `oneshot` channel. These are the same
//!   channels that the actor uses, and the task keeps one receive registration
//!   between requests as the actor does, so the difference between `actor` and
//!   `plain_task` is the cost of the actor layer.
//!
//! Every mailbox holds 10 messages, as in the kameo benchmark. Each sample
//! spawns its receiver and sends one request before measurement starts.

#![allow(
    clippy::unwrap_used,
    reason = "a failure of the actor runtime, a request, or a reply makes the measurement invalid, so the benchmark must stop instead of recovering"
)]

use std::future::poll_fn;
use std::num::NonZeroUsize;
use std::time::Duration;

use arty::runtime::Runtime;
use arty::task::RuntimeScheduler;
use benchmarking::time_sample_async;
use criterion::{Criterion, criterion_group, criterion_main};
use enactor::{Actor, ActorRef, ActorSystem, Context, Inbox, Reply};
use performables::sync::channel;

const CAPACITY: usize = 10;

/// The actor inbox capacity, equal to the plain task's channel capacity.
const INBOX_CAPACITY: NonZeroUsize = NonZeroUsize::new(CAPACITY).expect("CAPACITY is a non-zero literal");

/// A deadline far longer than any sample, so no ask times out.
const ASK_TIMEOUT: Duration = Duration::from_mins(1);

enum Echo {
    Ask(u32, Reply<u32>),
}

struct EchoActor;

impl Actor for EchoActor {
    type Message = Echo;

    async fn handle(&mut self, msg: Echo, _ctx: &mut Context<Echo>) {
        let Echo::Ask(value, reply) = msg;
        _ = reply.send(value);
    }
}

fn sample_actor(scheduler: &RuntimeScheduler, iters: u64) -> Duration {
    scheduler
        .block_on(async move |cx| {
            let actor: ActorRef<Echo> = ActorSystem::new(&cx).builder().capacity(INBOX_CAPACITY).spawn(EchoActor).into();
            actor.ask_with(0, Echo::Ask).await.unwrap();

            let elapsed = time_sample_async(iters, |_| actor.ask_with(0, Echo::Ask)).await;

            actor.stop().await.unwrap();
            elapsed
        })
        .unwrap()
}

fn sample_actor_timeout(scheduler: &RuntimeScheduler, iters: u64) -> Duration {
    scheduler
        .block_on(async move |cx| {
            let actor: ActorRef<Echo> = ActorSystem::new(&cx).builder().capacity(INBOX_CAPACITY).spawn(EchoActor).into();
            actor.ask_with_timeout(0, cx.clock(), ASK_TIMEOUT, Echo::Ask).await.unwrap();

            let elapsed = time_sample_async(iters, |_| actor.ask_with_timeout(0, cx.clock(), ASK_TIMEOUT, Echo::Ask)).await;

            actor.stop().await.unwrap();
            elapsed
        })
        .unwrap()
}

fn sample_receive_loop(scheduler: &RuntimeScheduler, iters: u64) -> Duration {
    scheduler
        .block_on(async move |cx| {
            let actor: ActorRef<Echo> = ActorSystem::new(&cx)
                .builder()
                .capacity(INBOX_CAPACITY)
                .spawn_with(async |inbox: &mut Inbox<Echo>, _ctx: &Context<Echo>| {
                    while let Ok(Echo::Ask(value, reply)) = inbox.recv().await {
                        _ = reply.send(value);
                    }
                })
                .into();
            actor.ask_with(0, Echo::Ask).await.unwrap();

            let elapsed = time_sample_async(iters, |_| actor.ask_with(0, Echo::Ask)).await;

            actor.stop().await.unwrap();
            elapsed
        })
        .unwrap()
}

fn sample_plain_task(scheduler: &RuntimeScheduler, iters: u64) -> Duration {
    scheduler
        .block_on(async move |cx| {
            let (requests, inbox) = channel::bounded_lazy::<(u32, oneshot::Sender<u32>)>(INBOX_CAPACITY);
            let _task = cx.scheduler().spawn(move |_| async move {
                let mut inbox = inbox;
                // Keep one receive registration between requests, as the actor inbox does.
                while let Ok((value, reply)) = poll_fn(|task_cx| inbox.poll_recv(task_cx)).await {
                    _ = reply.send(value);
                }
            });
            let ask = async |value: u32| {
                let (reply, response) = oneshot::channel();
                requests.send_async((value, reply)).await.unwrap();
                response.await.unwrap()
            };
            ask(0).await;

            time_sample_async(iters, |_| ask(0)).await
        })
        .unwrap()
}

fn overhead(c: &mut Criterion) {
    let runtime = Runtime::new().unwrap();
    let scheduler = runtime.scheduler();

    let mut group = c.benchmark_group("enactor_overhead/bounded_ask");
    group.bench_function("actor", |b| b.iter_custom(|iters| sample_actor(scheduler, iters)));
    group.bench_function("bounded_ask_timeout", |b| {
        b.iter_custom(|iters| sample_actor_timeout(scheduler, iters));
    });
    group.bench_function("bounded_ask_receive_loop", |b| {
        b.iter_custom(|iters| sample_receive_loop(scheduler, iters));
    });
    group.bench_function("plain_task", |b| b.iter_custom(|iters| sample_plain_task(scheduler, iters)));
    group.finish();

    runtime.stop().unwrap();
}

criterion_group!(benches, overhead);
criterion_main!(benches);
