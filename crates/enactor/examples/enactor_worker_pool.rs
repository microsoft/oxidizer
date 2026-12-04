// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! A router actor that takes turns sending work to two worker actors.
//!
//! All three actors run on the same Arty worker thread. `main` spawns each
//! of them with `ActorSystem::spawn`, which uses the worker thread of `main`.

use arty::task::Context as TaskContext;
use enactor::{Actor, ActorRef, ActorSystem, Context, Reply};

enum RouterMessage {
    Dispatch(u32, Reply<String>),
}

struct RouterActor {
    workers: [ActorRef<WorkerMessage>; 2],
    next: usize,
}

impl Actor for RouterActor {
    type Message = RouterMessage;

    async fn handle(&mut self, msg: RouterMessage, _ctx: &mut Context<RouterMessage>) {
        match msg {
            RouterMessage::Dispatch(value, reply) => {
                let worker = &self.workers[self.next % self.workers.len()];
                self.next += 1;

                let response = enactor::ask!(worker, WorkerMessage::Describe(value))
                    .await
                    .expect("worker ask failed");

                _ = reply.send(response);
            }
        }
    }
}

enum WorkerMessage {
    Describe(u32, Reply<String>),
}

struct WorkerActor {
    id: u8,
}

impl Actor for WorkerActor {
    type Message = WorkerMessage;

    async fn handle(&mut self, msg: WorkerMessage, _ctx: &mut Context<WorkerMessage>) {
        match msg {
            WorkerMessage::Describe(value, reply) => {
                _ = reply.send(format!("worker-{} handled {value}", self.id));
            }
        }
    }
}

#[arty::main]
async fn main(cx: TaskContext) {
    let system = ActorSystem::new(&cx);

    let worker_a: ActorRef<WorkerMessage> = system.spawn(WorkerActor { id: 1 });
    let worker_b: ActorRef<WorkerMessage> = system.spawn(WorkerActor { id: 2 });
    let router: ActorRef<RouterMessage> = system.spawn(RouterActor {
        workers: [worker_a.clone(), worker_b.clone()],
        next: 0,
    });

    let first: String = enactor::ask!(router, RouterMessage::Dispatch(3))
        .await
        .expect("first dispatch failed");
    let second: String = enactor::ask!(router, RouterMessage::Dispatch(5))
        .await
        .expect("second dispatch failed");
    let third: String = enactor::ask!(router, RouterMessage::Dispatch(8))
        .await
        .expect("third dispatch failed");

    assert_eq!(first, "worker-1 handled 3");
    assert_eq!(second, "worker-2 handled 5");
    assert_eq!(third, "worker-1 handled 8");

    router.stop().await.expect("router stop failed");
    worker_a.stop().await.expect("worker A stop failed");
    worker_b.stop().await.expect("worker B stop failed");
}
