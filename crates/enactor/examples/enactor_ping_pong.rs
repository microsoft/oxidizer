// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Ask round trip with a single actor.

use arty::task::Context as TaskContext;
use enactor::{Actor, ActorRef, ActorSystem, Context, Reply};

enum Message {
    Ping(Reply<&'static str>),
}

struct PongActor;

impl Actor for PongActor {
    type Message = Message;
    async fn handle(&mut self, msg: Message, _ctx: &mut Context<Message>) {
        match msg {
            Message::Ping(reply) => {
                _ = reply.send("pong");
            }
        }
    }
}

#[arty::main]
async fn main(cx: TaskContext) {
    let system = ActorSystem::new(&cx);
    let pong: ActorRef<Message> = system.spawn(PongActor);
    let reply: &str = enactor::ask!(pong, Message::Ping).await.expect("ask failed");
    assert_eq!(reply, "pong");
    pong.drain().await.expect("drain failed");
}
