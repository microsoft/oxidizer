// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! A router actor that takes turns sending work to two worker actors.
//!
//! All three actors run on the same Arty worker thread. `main` spawns each
//! of them with `ActorSystem::spawn`, which uses the worker thread of `main`.

use arty::task::Context as TaskContext;
use enactor::{Actor, ActorRef, ActorSystem, Context, Reply};

struct Dispatch(u32, Reply<String>);

struct Router {
    workers: [ActorRef<Describe>; 2],
    next: usize,
}

impl Actor for Router {
    type Message = Dispatch;

    async fn handle(&mut self, Dispatch(value, reply): Dispatch, _ctx: &mut Context<Dispatch>) {
        let worker = &self.workers[self.next % self.workers.len()];
        self.next += 1;

        let response = enactor::ask!(worker, Describe(value)).await.expect("worker ask failed");
        let _ = reply.send(response);
    }
}

struct Describe(u32, Reply<String>);

struct Worker {
    id: u8,
}

impl Actor for Worker {
    type Message = Describe;

    async fn handle(&mut self, Describe(value, reply): Describe, _ctx: &mut Context<Describe>) {
        let _ = reply.send(format!("worker-{} handled {value}", self.id));
    }
}

#[arty::main]
async fn main(cx: TaskContext) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let system = ActorSystem::new(&cx);

    let worker_a = system.spawn(Worker { id: 1 });
    let worker_b = system.spawn(Worker { id: 2 });
    let router = system.spawn(Router {
        workers: [worker_a.clone(), worker_b.clone()],
        next: 0,
    });

    for (value, expected) in [(3, "worker-1 handled 3"), (5, "worker-2 handled 5"), (8, "worker-1 handled 8")] {
        assert_eq!(enactor::ask!(router, Dispatch(value)).await?, expected);
    }

    router.stop().await?;
    worker_a.stop().await?;
    worker_b.stop().await?;
    Ok(())
}
