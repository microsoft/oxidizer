<div align="center">
 <img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="Enactor Logo" width="96">

# Enactor

[![crate.io](https://img.shields.io/crates/v/enactor.svg)](https://crates.io/crates/enactor)
[![docs.rs](https://docs.rs/enactor/badge.svg)](https://docs.rs/enactor)
[![MSRV](https://img.shields.io/crates/msrv/enactor)](https://crates.io/crates/enactor)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Typed actors for the [Arty][__link0] thread-per-core runtime.

An actor keeps its own state and handles one message at a time. Each actor
runs as one Arty task, so it stays on one worker thread for its whole life.
Use [`ActorRuntime`][__link1] to spawn an actor, [`ActorRef`][__link2] to send it work, and
[`Context`][__link3] inside [`Actor::handle`][__link4] for self-sends and lifecycle requests.

Each actor has two queues. Messages use a bounded mailbox. Stop and drain
requests use a separate control queue. The actor reads the control queue
before the next message, so a full mailbox does not delay a stop.

Message types are usually enums. Tell-style variants carry only their
payload. Ask-style variants end with [`Reply<T>`][__link5], so the actor can
send one value back to the caller.

## Getting started

```rust
use enactor::{Actor, ActorRef, ActorRuntime, Context, Reply};

enum Message {
    Add(u64),
    Total(Reply<u64>),
}

struct Counter {
    total: u64,
}

impl Actor for Counter {
    type Message = Message;

    async fn handle(&mut self, message: Message, _ctx: &mut Context<Message>) {
        match message {
            Message::Add(value) => self.total += value,
            Message::Total(reply) => {
                let _ = reply.send(self.total);
            }
        }
    }
}

#[arty::main]
async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let runtime = ActorRuntime::from_builtins(&cx);
    let counter: ActorRef<Message> = runtime.spawn(Counter { total: 0 });

    counter.tell(Message::Add(2)).await?;
    enactor::tell!(counter, Message::Add(3)).await?;
    assert_eq!(counter.ask(Message::Total).await?, 5);

    counter.stop().await?;
    Ok(())
}
```

Use [`ActorRuntime::spawn`][__link6] for current-thread placement,
[`ActorRuntime::spawn_anywhere`][__link7] for runtime-selected placement, or
[`ActorRuntime::builder`][__link8] for explicit placement, inbox capacity, or a
stream-backed actor. [`ActorRuntime::with_inbox_capacity`][__link9] sets the inbox
capacity for every later spawn from that runtime.

Send fire-and-forget work with [`ActorRef::tell`][__link10] or [`tell!`][__link11].
Use [`ActorRef::tell_owned`][__link12] or [`ActorRef::try_tell`][__link13] when a rejected
message must be returned to the caller.
Request a value back with [`ActorRef::ask`][__link14] for zero-payload ask variants.
[`ask!`][__link15] provides constructor-call syntax when the ask variant
also carries caller-provided payload.

To limit how long an ask waits, use [`ActorRef::ask_timeout`][__link16],
[`ActorRef::ask_with_timeout`][__link17], or [`ask_t!`][__link18]. One deadline
covers the wait for mailbox capacity and the wait for the reply. A request
that timed out can still be handled, because the mailbox may already own it.

[`ActorWithPlacement`][__link19] has the same messaging methods as [`ActorRef`][__link20], and
it can also wait for the actor to end. Its [`actor`][__link21]
accessor returns the [`ActorRef`][__link22] when you need one.

## Lifecycle and supervision

[`ActorWithPlacement::exit`][__link23] reports how an actor ended as an
[`ActorExit`][__link24]: it stopped, it drained, it panicked, or the runtime aborted
it. [`ActorRuntime::monitor`][__link25] sends that exit to a supervisor actor as a
message, so the supervisor can start a new actor after a panic.

[`Actor::on_shutdown`][__link26] runs after the inbox closes and before the actor
ends. Use it to finish work that the actor owns. A stop or drain request
does not wait for the actor to end, so wait with
[`ActorWithPlacement::wait_for_completion`][__link27] or [`ActorWithPlacement::exit`][__link28].

Each actor has an [`ActorId`][__link29] that no other actor in the process has.
[`ActorRef`][__link30] handles compare and hash by that id.

Inside [`Actor::handle`][__link31], [`Context::runtime`][__link32] spawns child actors. A child
spawned with no placement runs on the same worker as its parent.

## Receive loops

An actor can also be an async closure that reads its own [`Inbox`][__link33]. Spawn
it with [`ActorSpawner::spawn_with`][__link34] or [`ActorRuntime::spawn_with`][__link35]. A
protocol with several steps then reads as straight-line code, and the
closure can keep worker-local state, such as an `Rc`, across an `.await`.
The actor ends when the closure returns.

The `examples` folder contains `enactor_ping_pong`, `enactor_counter`,
`enactor_worker_pool`, `enactor_supervisor`, and `enactor_handshake`.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/enactor">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQbVOFA_aQ09_8by8Tzjk0FQ0obSFU74__ZCZAb1wDr6TujPdVhZIKCZGFydHllMC42LjGCZ2VuYWN0b3JlMC4xLjA
 [__link0]: https://crates.io/crates/arty/0.6.1
 [__link1]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRuntime
 [__link10]: https://docs.rs/enactor/0.1.0/enactor/?search=actor::ActorRef::tell
 [__link11]: macro@tell
 [__link12]: https://docs.rs/enactor/0.1.0/enactor/?search=actor::ActorRef::tell_owned
 [__link13]: https://docs.rs/enactor/0.1.0/enactor/?search=actor::ActorRef::try_tell
 [__link14]: https://docs.rs/enactor/0.1.0/enactor/?search=actor::ActorRef::ask
 [__link15]: macro@ask
 [__link16]: https://docs.rs/enactor/0.1.0/enactor/?search=actor::ActorRef::ask_timeout
 [__link17]: https://docs.rs/enactor/0.1.0/enactor/?search=actor::ActorRef::ask_with_timeout
 [__link18]: macro@ask_t
 [__link19]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorWithPlacement
 [__link2]: https://docs.rs/enactor/0.1.0/enactor/?search=actor::ActorRef
 [__link20]: https://docs.rs/enactor/0.1.0/enactor/?search=actor::ActorRef
 [__link21]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorWithPlacement::actor
 [__link22]: https://docs.rs/enactor/0.1.0/enactor/?search=actor::ActorRef
 [__link23]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorWithPlacement::exit
 [__link24]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorExit
 [__link25]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRuntime::monitor
 [__link26]: https://docs.rs/enactor/0.1.0/enactor/?search=actor::Actor::on_shutdown
 [__link27]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorWithPlacement::wait_for_completion
 [__link28]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorWithPlacement::exit
 [__link29]: https://docs.rs/enactor/0.1.0/enactor/?search=actor::ActorId
 [__link3]: https://docs.rs/enactor/0.1.0/enactor/?search=actor::Context
 [__link30]: https://docs.rs/enactor/0.1.0/enactor/?search=actor::ActorRef
 [__link31]: https://docs.rs/enactor/0.1.0/enactor/?search=actor::Actor::handle
 [__link32]: https://docs.rs/enactor/0.1.0/enactor/?search=actor::Context::runtime
 [__link33]: https://docs.rs/enactor/0.1.0/enactor/?search=Inbox
 [__link34]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorSpawner::spawn_with
 [__link35]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRuntime::spawn_with
 [__link4]: https://docs.rs/enactor/0.1.0/enactor/?search=actor::Actor::handle
 [__link5]: https://docs.rs/enactor/0.1.0/enactor/?search=Reply
 [__link6]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRuntime::spawn
 [__link7]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRuntime::spawn_anywhere
 [__link8]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRuntime::builder
 [__link9]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRuntime::with_inbox_capacity
