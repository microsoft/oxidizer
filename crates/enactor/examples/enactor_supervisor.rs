// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! A supervisor that restarts a worker after the worker panics.
//!
//! The supervisor asks the actor system to monitor its worker. When the worker
//! panics, the supervisor gets the actor system from its handler context,
//! starts a new worker, monitors it, and replaces its reference to the old
//! worker.

use arty::task::Context as TaskContext;
use enactor::{Actor, ActorExit, ActorRef, ActorSystem, Context, Reply};
use performables::sync::channel::{Sender as RestartSender, unbounded as restart_channel};

const RESTARTS: u32 = 3;

enum SupervisorMessage {
    Forward(WorkerMessage),
    WorkerExited(ActorExit),
}

struct Supervisor {
    worker: ActorRef<WorkerMessage>,
    restarts: u32,
    restarted: RestartSender<u32>,
}

impl Actor for Supervisor {
    type Message = SupervisorMessage;

    async fn handle(&mut self, msg: SupervisorMessage, ctx: &mut Context<SupervisorMessage>) {
        match msg {
            SupervisorMessage::Forward(message) => {
                self.worker.tell(message).await.expect("main forwards only to a running worker");
            }
            SupervisorMessage::WorkerExited(ActorExit::Panicked) => {
                let system = ctx.system();
                let worker = system.builder().spawn(Worker);
                system.monitor(&worker, ctx.actor_ref(), SupervisorMessage::WorkerExited);
                self.worker = worker.into();
                self.restarts += 1;
                println!(
                    "restart {}: the worker panicked, so the supervisor started a new one",
                    self.restarts
                );
                self.restarted.try_send(self.restarts).expect("main waits for every restart");
            }
            SupervisorMessage::WorkerExited(_) => {}
        }
    }
}

enum WorkerMessage {
    Square(u64, Reply<u64>),
    Poison,
}

struct Worker;

impl Actor for Worker {
    type Message = WorkerMessage;

    async fn handle(&mut self, msg: WorkerMessage, _ctx: &mut Context<WorkerMessage>) {
        match msg {
            WorkerMessage::Square(value, reply) => {
                _ = reply.send(value * value);
            }
            #[expect(clippy::panic, reason = "the example worker fails on purpose")]
            WorkerMessage::Poison => panic!("the worker received a poison message"),
        }
    }
}

#[arty::main(panic = ignore)]
async fn main(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let (restarted, restart_count) = restart_channel();
    let worker = system.builder().spawn(Worker);
    let supervisor: ActorRef<SupervisorMessage> = system.spawn(Supervisor {
        worker: worker.actor().clone(),
        restarts: 0,
        restarted,
    });
    system.monitor(&worker, &supervisor, SupervisorMessage::WorkerExited);

    for expected in 1..=RESTARTS {
        supervisor
            .tell(SupervisorMessage::Forward(WorkerMessage::Poison))
            .await
            .expect("the supervisor accepts work");
        let restarts = restart_count.recv_async().await.expect("the supervisor reports each restart");
        assert_eq!(restarts, expected);
    }

    let (reply, square) = Reply::channel();
    supervisor
        .tell(SupervisorMessage::Forward(WorkerMessage::Square(7, reply)))
        .await
        .expect("the supervisor accepts work");
    assert_eq!(square.await.expect("the newest worker answers"), 49);

    supervisor.stop().await.expect("supervisor stop failed");
}
