// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tell-driven counter updates, then an ask for the total.

use arty::task::Context as TaskContext;
use enactor::{Actor, ActorRef, ActorSystem, Context, Reply};

struct Increment {
    by: u64,
}

enum CounterMessage {
    Increment(Increment),
    Snapshot(Reply<u64>),
}

struct CounterActor {
    total: u64,
}

impl Actor for CounterActor {
    type Message = CounterMessage;

    async fn handle(&mut self, msg: CounterMessage, _ctx: &mut Context<CounterMessage>) {
        match msg {
            CounterMessage::Increment(Increment { by }) => {
                self.total += by;
            }
            CounterMessage::Snapshot(reply) => {
                _ = reply.send(self.total);
            }
        }
    }
}

#[arty::main]
async fn main(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let counter: ActorRef<CounterMessage> = system.spawn(CounterActor { total: 0 });

    counter
        .tell(CounterMessage::Increment(Increment { by: 2 }))
        .await
        .expect("first tell failed");
    enactor::tell!(counter, CounterMessage::Increment(Increment { by: 3 }))
        .await
        .expect("second tell failed");

    let total = counter.ask(CounterMessage::Snapshot).await.expect("snapshot ask failed");
    assert_eq!(total, 5);

    counter.stop().await.expect("stop failed");
}
