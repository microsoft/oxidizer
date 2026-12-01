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

## Quick start

Define a message enum and an actor, spawn the actor, then send it work.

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
            // The caller can stop waiting, so a failed reply is not an error.
            Message::Total(reply) => {
                let _ = reply.send(self.total);
            }
        }
    }
}

#[arty::main]
async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let runtime = ActorRuntime::new(&cx);
    let counter: ActorRef<Message> = runtime.spawn(Counter { total: 0 });

    counter.tell(Message::Add(2)).await?;
    counter.tell(Message::Add(3)).await?;
    assert_eq!(counter.ask(Message::Total).await?, 5);

    counter.stop().await?;
    Ok(())
}
```

## Purpose

An actor is a task that owns its state and handles one message at a time.
Other code changes that state only by sending the actor a message, so the
state needs no lock.

Arty runs each task on one worker thread for the whole life of the task.
Enactor runs each actor as one Arty task. This crate adds the parts that a
plain task and a channel do not give you:

* A typed mailbox with a fixed capacity, so a slow actor slows its senders.
* Request and reply (“ask”) without a hand-made reply channel.
* Stop and drain requests that do not wait behind a full mailbox.
* Timers that send messages to their own actor and end with it.
* A report of how each actor ended, which a supervisor actor can receive.

## Overview

### Core types

* [`Actor`][__link1] defines the message type and the handler of an actor.
* [`ActorRuntime`][__link2] spawns actors onto Arty workers.
* [`ActorRef`][__link3] sends messages and stop or drain requests to one actor.
  Clones of a handle share the same mailbox.
* [`SpawnedActor`][__link4] is the handle that a builder spawn returns. It also
  knows the worker thread of the actor and can wait for the actor to end.
* [`ActorSpawner`][__link5] sets the worker thread, the mailbox capacity, or an extra
  message stream before a spawn.
* [`Context`][__link6] gives a handler its own handle, its [`ActorId`][__link7], a runtime for
  child actors, timers, and stop and drain requests.
* [`TimerHandle`][__link8] cancels a timer.
* [`Reply`][__link9] sends one answer back to an ask.
* [`Inbox`][__link10] is the mailbox that a receive-loop actor reads.
* [`ActorExit`][__link11] tells how an actor ended.

### Errors

* [`TellError`][__link12]: the mailbox is closed, so the actor did not get the message.
* [`TryTellError`][__link13]: a send that does not wait found the mailbox full or
  closed. It gives the message back.
* [`AskError`][__link14]: an ask failed. Its methods tell you why.
* [`CompletionTimeoutError`][__link15]: the actor did not end before a deadline.
* [`RecvError`][__link16] and [`TryRecvError`][__link17]: an [`Inbox`][__link18] has no message to give.

## Messages

One enum usually holds every message that an actor accepts. A variant that
needs no answer carries only its data. A variant that needs an answer ends
with a [`Reply<T>`][__link19] field, and the handler sends the answer through it.

|To do this|Use|
|----------|---|
|Send and wait for mailbox space|[`ActorRef::tell`][__link20] or [`tell!`][__link21]|
|Send and get the message back if the mailbox is closed|[`ActorRef::tell_owned`][__link22]|
|Send only if the mailbox has space now|[`ActorRef::try_tell`][__link23]|
|Ask with a variant that has only a `Reply`, or with a closure|[`ActorRef::ask`][__link24]|
|Ask with a variant that has one more field|[`ActorRef::ask_with`][__link25]|
|Ask with a variant that has more fields|[`ask!`][__link26]|
|Ask with a deadline|[`ActorRef::ask_timeout`][__link27], [`ActorRef::ask_with_timeout`][__link28], or [`ask_timeout!`][__link29]|

One deadline covers the wait for mailbox space and the wait for the answer.
If the deadline passes after the mailbox took the request, the actor still
handles it and the answer is dropped.

## Mailbox and control queue

Each actor has two queues. Messages go into a mailbox with a fixed capacity.
When the mailbox is full, [`ActorRef::tell`][__link30] waits for space. Stop and drain
requests go into a separate control queue with no limit. The actor reads the
control queue before it takes the next message, so a full mailbox does not
delay a stop.

A mailbox holds 31 messages unless you change it. It allocates room for
messages only as they queue up, and it keeps that room after it empties.
[`ActorRuntime::with_capacity`][__link31] sets the capacity for every later spawn
from that runtime. [`ActorSpawner::capacity`][__link32] sets it for one spawn.

The mailbox and the control queue are channels from `performables`. To
record their activity as Seismograph telemetry, turn on the `seismograph`
feature of `performables` in your own `Cargo.toml`. Enactor has no feature
of its own for this.

## Timers

[`Context::start_timer`][__link33] sends the actor a message once, after a delay.
[`Context::start_interval`][__link34] sends the actor a new message every period.
The clock of the Arty runtime measures the time. A delay or a period of less
than 1 millisecond counts as 1 millisecond.

A timer message does not use mailbox space. The actor gets it after stop
and drain requests and before mailbox messages. After a stop or drain
request, timers give no more messages. Every timer ends when its actor ends.
To end a timer earlier, call [`TimerHandle::cancel`][__link35].

## Worker threads

[`ActorRuntime::spawn`][__link36] runs the actor on the worker of the runtime.
[`ActorSpawner::thread`][__link37] puts an actor on another worker of the same Arty
runtime. Pass it the [`SpawnedActor::thread`][__link38] of another actor, so the two
can trade messages without a cross-thread wake-up, or a worker from Arty’s
[`RuntimeControl::workers`][__link39] to
spread actors over the workers.

Inside a handler, [`Context::runtime`][__link40] spawns child actors. A child that is
spawned without a thread runs on the worker of its parent.

## Lifecycle and supervision

An actor ends in one of these ways:

* [`ActorRef::stop`][__link41] or [`Context::stop`][__link42] ends it after the current
  message. Messages still in the mailbox are dropped.
* [`ActorRef::drain`][__link43] or [`Context::drain`][__link44] closes the mailbox, lets the
  actor handle every message already in it, then ends it.
* A handler panics.
* The Arty runtime shuts down.

After a stop or a drain, the actor runs [`Actor::on_shutdown`][__link45] to finish
work that it owns. A stop or drain request returns before the actor ends.
To wait for the end, use [`SpawnedActor::wait_for_completion`][__link46] or
[`SpawnedActor::exit`][__link47].

[`ActorRuntime::monitor`][__link48] sends the [`ActorExit`][__link49] of one actor to another
actor as a message. A supervisor actor uses it to start a new actor after a
panic.

## Waits that never end

An actor handles one message at a time, and it reads stop and drain requests
only between two messages. A handler that waits for work that only its own
actor can do therefore waits forever, and a stop does not end the wait. These
handlers never finish:

* A handler that asks its own actor through [`Context::actor_ref`][__link50].
* A handler that tells its own actor while its own mailbox is full.
* Two handlers of two actors that tell each other while both mailboxes are
  full.

To send to your own actor, use [`ActorRef::try_tell`][__link51], or a timer from
[`Context::start_timer`][__link52], which needs no mailbox space. Between two actors
that send to each other, let at least one of them use `try_tell`.

## Receive loops

An actor can also be an async closure that reads its own [`Inbox`][__link53]. Spawn
it with [`ActorRuntime::spawn_with`][__link54] or [`ActorSpawner::spawn_with`][__link55]. A
protocol with several steps then reads as straight-line code. The closure
can keep worker-local state, such as an `Rc`, across an `.await`. The actor
ends when the closure returns.

```rust
use enactor::{ActorRef, ActorRuntime, Context, Inbox};

let runtime = ActorRuntime::new(&cx);
let (sum_tx, sum_rx) = oneshot::channel();

// This actor adds the first three numbers it gets, then ends.
let adder: ActorRef<u32> = runtime.spawn_with(async move |inbox: &mut Inbox<u32>, _ctx: &Context<u32>| {
    let mut sum = 0;
    for _ in 0..3 {
        let Ok(value) = inbox.recv().await else { return };
        sum += value;
    }
    let _ = sum_tx.send(sum);
});

for value in [1, 2, 3] {
    adder.tell(value).await?;
}
assert_eq!(sum_rx.await?, 6);
```

## Testing

Run actor tests with `#[arty::test]`, which gives the test an Arty task
context for [`ActorRuntime::new`][__link56]. Methods that take a deadline also take a
[`Clock`][__link57]. In tests, pass a clock from the
[`ClockControl`][__link58]
type of `tick` (feature `test-util`) to move time forward without a real wait.

Timers use the clock of the Arty runtime. If an `#[arty::test]` function
takes a `ClockControl` as its second parameter, the runtime uses that
clock, and the test moves timers forward with `ClockControl::advance`.

## Examples

* [`enactor_ping_pong`][__link59]
  asks one actor for an answer, then drains it.
* [`enactor_counter`][__link60]
  changes actor state with tells, then reads the state back.
* [`enactor_worker_pool`][__link61]
  uses a router actor that sends each request to the next of two worker actors.
* [`enactor_supervisor`][__link62]
  starts a new worker actor after the old one panics.
* [`enactor_handshake`][__link63]
  runs a protocol with two steps as a receive loop.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/enactor">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQbfjKgi3PEIk0bUBGP9qZsyiMbC-z-y5W-7DIbAa1h_CHAk3VhZIOCZGFydHllMC43LjCCZ2VuYWN0b3JlMC4xLjCCZHRpY2tmMC4xMC4w
 [__link0]: https://crates.io/crates/arty/0.7.0
 [__link1]: https://docs.rs/enactor/0.1.0/enactor/?search=Actor
 [__link10]: https://docs.rs/enactor/0.1.0/enactor/?search=Inbox
 [__link11]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorExit
 [__link12]: https://docs.rs/enactor/0.1.0/enactor/?search=TellError
 [__link13]: https://docs.rs/enactor/0.1.0/enactor/?search=TryTellError
 [__link14]: https://docs.rs/enactor/0.1.0/enactor/?search=AskError
 [__link15]: https://docs.rs/enactor/0.1.0/enactor/?search=CompletionTimeoutError
 [__link16]: https://docs.rs/enactor/0.1.0/enactor/?search=RecvError
 [__link17]: https://docs.rs/enactor/0.1.0/enactor/?search=TryRecvError
 [__link18]: https://docs.rs/enactor/0.1.0/enactor/?search=Inbox
 [__link19]: https://docs.rs/enactor/0.1.0/enactor/?search=Reply
 [__link2]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRuntime
 [__link20]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::tell
 [__link21]: macro@tell
 [__link22]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::tell_owned
 [__link23]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::try_tell
 [__link24]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::ask
 [__link25]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::ask_with
 [__link26]: macro@ask
 [__link27]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::ask_timeout
 [__link28]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::ask_with_timeout
 [__link29]: macro@ask_timeout
 [__link3]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef
 [__link30]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::tell
 [__link31]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRuntime::with_capacity
 [__link32]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorSpawner::capacity
 [__link33]: https://docs.rs/enactor/0.1.0/enactor/?search=Context::start_timer
 [__link34]: https://docs.rs/enactor/0.1.0/enactor/?search=Context::start_interval
 [__link35]: https://docs.rs/enactor/0.1.0/enactor/?search=TimerHandle::cancel
 [__link36]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRuntime::spawn
 [__link37]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorSpawner::thread
 [__link38]: https://docs.rs/enactor/0.1.0/enactor/?search=SpawnedActor::thread
 [__link39]: https://docs.rs/arty/0.7.0/arty/?search=runtime::RuntimeControl::workers
 [__link4]: https://docs.rs/enactor/0.1.0/enactor/?search=SpawnedActor
 [__link40]: https://docs.rs/enactor/0.1.0/enactor/?search=Context::runtime
 [__link41]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::stop
 [__link42]: https://docs.rs/enactor/0.1.0/enactor/?search=Context::stop
 [__link43]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::drain
 [__link44]: https://docs.rs/enactor/0.1.0/enactor/?search=Context::drain
 [__link45]: https://docs.rs/enactor/0.1.0/enactor/?search=Actor::on_shutdown
 [__link46]: https://docs.rs/enactor/0.1.0/enactor/?search=SpawnedActor::wait_for_completion
 [__link47]: https://docs.rs/enactor/0.1.0/enactor/?search=SpawnedActor::exit
 [__link48]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRuntime::monitor
 [__link49]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorExit
 [__link5]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorSpawner
 [__link50]: https://docs.rs/enactor/0.1.0/enactor/?search=Context::actor_ref
 [__link51]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::try_tell
 [__link52]: https://docs.rs/enactor/0.1.0/enactor/?search=Context::start_timer
 [__link53]: https://docs.rs/enactor/0.1.0/enactor/?search=Inbox
 [__link54]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRuntime::spawn_with
 [__link55]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorSpawner::spawn_with
 [__link56]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRuntime::new
 [__link57]: https://docs.rs/tick/0.10.0/tick/?search=Clock
 [__link58]: https://docs.rs/tick/latest/tick/struct.ClockControl.html
 [__link59]: https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_ping_pong.rs
 [__link6]: https://docs.rs/enactor/0.1.0/enactor/?search=Context
 [__link60]: https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_counter.rs
 [__link61]: https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_worker_pool.rs
 [__link62]: https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_supervisor.rs
 [__link63]: https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_handshake.rs
 [__link7]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorId
 [__link8]: https://docs.rs/enactor/0.1.0/enactor/?search=TimerHandle
 [__link9]: https://docs.rs/enactor/0.1.0/enactor/?search=Reply
