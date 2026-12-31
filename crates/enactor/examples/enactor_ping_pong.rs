// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Ask round trip with a single actor.

use arty::task::Context as TaskContext;
use enactor::{Actor, ActorSystem, Context, Reply};

struct Ping(Reply<&'static str>);

struct Pong;

impl Actor for Pong {
    type Message = Ping;

    async fn handle(&mut self, Ping(reply): Ping, _ctx: &mut Context<Ping>) {
        let _ = reply.send("pong");
    }
}

#[arty::main]
async fn main(cx: TaskContext) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let system = ActorSystem::new(&cx);
    let pong = system.spawn(Pong);
    let reply = enactor::ask!(pong, Ping).await?;
    assert_eq!(reply, "pong");
    pong.drain().await?;
    Ok(())
}
