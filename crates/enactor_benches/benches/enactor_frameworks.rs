// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Compare completed counter updates, not just the time to queue them.

use std::future::poll_fn;
use std::num::NonZeroUsize;
use std::time::Duration;

use arty::runtime::{Runtime, ThreadPool};
use arty::task::Context;
use benchmarking::time_sample_async;
use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use enactor::{ActorExit, ActorSystem, Reply};
use futures::FutureExt;
use futures::future::Either;
use kameo::actor::Spawn;
use performables::sync::channel;

const CAPACITY: NonZeroUsize = NonZeroUsize::new(64).expect("64 is nonzero");

#[derive(kameo::Actor)]
struct Counter(u64);

#[derive(Debug)]
struct Add(u64);

impl Counter {
    fn add(&mut self, Add(value): Add) -> u64 {
        self.0 += value;
        self.0
    }

    fn update(&mut self, msg: Update) {
        match msg {
            Update::Tell(add) => {
                self.add(add);
            }
            Update::Ask(add, reply) => reply.send(self.add(add)).expect("the sender waits for every reply"),
        }
    }
}

enum Update {
    Tell(Add),
    Ask(Add, Reply<u64>),
}

impl enactor::Actor for Counter {
    type Message = Update;

    async fn handle(&mut self, msg: Update, _ctx: &mut enactor::Context<Update>) {
        self.update(msg);
    }
}

struct CounterWithTimer(Counter);

impl enactor::Actor for CounterWithTimer {
    type Message = Update;

    fn on_start(&mut self, ctx: &mut enactor::Context<Update>) {
        // Keep a deadline pending without adding timer messages to the measured work.
        ctx.start_timer(Duration::from_hours(1), Update::Tell(Add(0)));
    }

    async fn handle(&mut self, msg: Update, _ctx: &mut enactor::Context<Update>) {
        self.0.update(msg);
    }
}

impl actix::Actor for Counter {
    type Context = actix::Context<Self>;

    fn started(&mut self, ctx: &mut Self::Context) {
        ctx.set_mailbox_capacity(CAPACITY.get());
    }
}

impl actix::Message for Add {
    type Result = u64;
}

impl actix::Handler<Add> for Counter {
    type Result = u64;

    fn handle(&mut self, msg: Add, _ctx: &mut Self::Context) -> u64 {
        self.add(msg)
    }
}

impl kameo::message::Message<Add> for Counter {
    type Reply = u64;

    async fn handle(&mut self, msg: Add, _ctx: &mut kameo::message::Context<Self, u64>) -> u64 {
        self.add(msg)
    }
}

impl xtra::Actor for Counter {
    type Stop = ();

    async fn stopped(self) {}
}

impl xtra::Handler<Add> for Counter {
    type Return = u64;

    async fn handle(&mut self, message: Add, _ctx: &mut xtra::Context<Self>) -> u64 {
        self.add(message)
    }
}

async fn sample<F: Future<Output = u64> + Send>(
    iters: u64,
    count: u64,
    tell: impl Fn(Add) + Send,
    ask: impl Fn(Add) -> F + Send,
) -> Duration {
    assert_eq!(ask(Add(0)).await, 0);
    time_sample_async(iters, move |i| {
        for _ in 1..count {
            tell(Add(1));
        }
        let reply = ask(Add(1));
        async move {
            let total = reply.await;
            assert_eq!(total, (i + 1) * count);
            total
        }
    })
    .await
}

async fn sample_enactor(cx: Context, iters: u64, count: u64, counter: impl enactor::Actor<Message = Update> + Send) -> Duration {
    let actor = ActorSystem::new(&cx).builder().capacity(CAPACITY).spawn(counter);
    let elapsed = sample(
        iters,
        count,
        |add| actor.try_tell(Update::Tell(add)).expect("the entire batch fits in the mailbox"),
        |add| async { actor.ask_with(add, Update::Ask).await.expect("the counter must reply") },
    )
    .await;
    actor.stop().await.expect("the counter runs until stopped");
    assert_eq!(actor.exit().await, ActorExit::Stopped);
    elapsed
}

async fn sample_actix(iters: u64, count: u64) -> Duration {
    let actor = actix::Actor::start(Counter(0));
    sample(
        iters,
        count,
        |add| actor.try_send(add).expect("the entire batch fits in the mailbox"),
        |add| async { actor.send(add).await.expect("the counter must reply") },
    )
    .await
}

async fn sample_kameo(iters: u64, count: u64) -> Duration {
    let actor = Counter::spawn_with_mailbox(Counter(0), kameo::mailbox::bounded(CAPACITY.get()));
    let elapsed = sample(
        iters,
        count,
        |add| actor.tell(add).try_send().expect("the entire batch fits in the mailbox"),
        |add| async { actor.ask(add).await.expect("the counter must reply") },
    )
    .await;
    actor.stop_gracefully().await.expect("the counter runs until stopped");
    actor.wait_for_shutdown().await;
    elapsed
}

// Match the receiver to the sender's scheduler. Actix uses Tokio local tasks.
enum Worker {
    Arty(Context),
    Tokio,
    Actix,
}

impl Worker {
    fn spawn(self, task: impl Future<Output = ()> + Send + 'static) -> impl Future<Output = ()> {
        let handle = match self {
            Self::Arty(cx) => return Either::Left(cx.scheduler().spawn(move |_| task).map(|r| r.expect("Arty must run the receiver"))),
            Self::Tokio => tokio::spawn(task),
            Self::Actix => actix::spawn(task),
        };
        Either::Right(handle.map(|r| r.expect("Tokio must run the receiver")))
    }
}

async fn sample_plain(worker: Worker, iters: u64, count: u64) -> Duration {
    let (tx, mut rx) = channel::bounded_lazy(CAPACITY.get());
    let receiver = worker.spawn(async move {
        let mut counter = Counter(0);
        while let Ok(msg) = poll_fn(|cx| rx.poll_recv(cx)).await {
            counter.update(msg);
        }
    });
    let ask = async |add| {
        let (reply, answer) = Reply::channel();
        tx.send_async(Update::Ask(add, reply))
            .await
            .expect("the receiver runs until the sender exits");
        answer.await.expect("the counter must reply")
    };
    let elapsed = sample(
        iters,
        count,
        |add| tx.try_send(Update::Tell(add)).expect("the entire batch fits in the mailbox"),
        ask,
    )
    .await;
    drop(tx);
    receiver.await;
    elapsed
}

async fn sample_xtra(worker: Worker, iters: u64, count: u64) -> Duration {
    let (actor, mailbox) = xtra::Mailbox::bounded(CAPACITY.get());
    let receiver = worker.spawn(xtra::run(mailbox, Counter(0)));
    let elapsed = sample(
        iters,
        count,
        |add| {
            // xtra can reorder equal priorities. Process every update before the final request.
            let reply = actor
                .send(add)
                .priority(1)
                .detach()
                .now_or_never()
                .expect("the entire batch fits in the mailbox");
            drop(reply.expect("the counter runs until the sender exits"));
        },
        |add| async { actor.send(add).await.expect("the counter must reply") },
    )
    .await;
    drop(actor);
    receiver.await;
    elapsed
}

fn frameworks(c: &mut Criterion) {
    let arty = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .build()
        .expect("the benchmark requires one Arty worker");
    let actix = actix::System::new();
    let tokio = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the benchmark requires a Tokio runtime");

    let batch_size = u64::try_from(CAPACITY.get()).expect("64 fits in u64");
    for (name, count) in [("request_reply", 1), ("batch", batch_size)] {
        let mut group = c.benchmark_group(format!("enactor_frameworks/{name}"));
        group.throughput(Throughput::Elements(count));
        group.bench_function("enactor", |b| {
            b.iter_custom(|iters| {
                arty.scheduler()
                    .block_on(|cx| sample_enactor(cx, iters, count, Counter(0)))
                    .expect("Arty must run the sender")
            });
        });
        group.bench_function("enactor_with_timer", |b| {
            b.iter_custom(|iters| {
                arty.scheduler()
                    .block_on(|cx| sample_enactor(cx, iters, count, CounterWithTimer(Counter(0))))
                    .expect("Arty must run the sender")
            });
        });
        group.bench_function("actix", |b| {
            b.iter_custom(|iters| {
                actix.block_on(async { actix::spawn(sample_actix(iters, count)).await.expect("Actix must run the sender") })
            });
        });
        group.bench_function("kameo", |b| {
            b.iter_custom(|iters| {
                tokio.block_on(async { tokio::spawn(sample_kameo(iters, count)).await.expect("Tokio must run the sender") })
            });
        });
        for (case, use_xtra) in [("plain", false), ("xtra", true)] {
            let run = |worker, iters| async move {
                if use_xtra {
                    sample_xtra(worker, iters, count).await
                } else {
                    sample_plain(worker, iters, count).await
                }
            };
            group.bench_function(format!("{case}_arty"), |b| {
                b.iter_custom(|iters| {
                    arty.scheduler()
                        .block_on(|cx| run(Worker::Arty(cx), iters))
                        .expect("Arty must run the sender")
                });
            });
            group.bench_function(format!("{case}_tokio"), |b| {
                b.iter_custom(|iters| {
                    tokio.block_on(async { tokio::spawn(run(Worker::Tokio, iters)).await.expect("Tokio must run the sender") })
                });
            });
            group.bench_function(format!("{case}_actix"), |b| {
                b.iter_custom(|iters| {
                    actix.block_on(async { actix::spawn(run(Worker::Actix, iters)).await.expect("Actix must run the sender") })
                });
            });
        }
        group.finish();
    }
    arty.stop().expect("all Arty actors stopped before shutdown");
}

criterion_group!(benches, frameworks);
criterion_main!(benches);
