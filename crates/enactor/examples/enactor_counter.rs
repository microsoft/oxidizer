// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tell-driven counter updates, then an ask for the total.

use arty::task::Context as TaskContext;
use enactor::{Actor, ActorSystem, Context, Reply};

enum CounterMessage {
    Increment(u64),
    Snapshot(Reply<u64>),
}

struct CounterActor {
    total: u64,
}

impl Actor for CounterActor {
    type Message = CounterMessage;

    async fn handle(&mut self, msg: CounterMessage, _ctx: &mut Context<CounterMessage>) {
        match msg {
            CounterMessage::Increment(by) => {
                self.total += by;
            }
            CounterMessage::Snapshot(reply) => {
                _ = reply.send(self.total);
            }
        }
    }
}

#[arty::main]
async fn main(cx: TaskContext) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let system = ActorSystem::new(&cx);
    let counter = system.spawn(CounterActor { total: 0 });

    counter.tell(CounterMessage::Increment(2)).await?;
    enactor::tell!(counter, CounterMessage::Increment(3)).await?;

    let total = counter.ask(CounterMessage::Snapshot).await?;
    assert_eq!(total, 5);

    counter.stop().await?;
    Ok(())
}
