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

An actor is a task that owns its state and handles one message at a time.
Other code changes that state only by sending the actor a message, so the
state needs no lock.

## Quick start

Define a message enum and an actor, spawn the actor, then send it work.

```rust
use enactor::{Actor, ActorRef, ActorSystem, Context, Reply};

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
    let system = ActorSystem::new(&cx);
    let counter: ActorRef<Message> = system.spawn(Counter { total: 0 });

    counter.tell(Message::Add(2)).await?;
    counter.tell(Message::Add(3)).await?;
    assert_eq!(counter.ask(Message::Total).await?, 5);

    counter.stop().await?;
    Ok(())
}
```

## Purpose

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
* [`ActorSystem`][__link2] spawns actors onto Arty workers.
* [`ActorRef`][__link3] sends messages and stop or drain requests to one actor.
  Clones of a handle share the same mailbox.
* [`SpawnedActor`][__link4] is the handle that a builder spawn returns. It also
  knows the worker thread of the actor and can wait for the actor to end.
* [`ActorBuilder`][__link5] sets the worker thread, the mailbox capacity, or an extra
  message stream before a spawn.
* [`Context`][__link6] gives a handler its own handle, its [`ActorId`][__link7], the actor
  system for child actors, timers, and stop and drain requests.
* [`TimerHandle`][__link8] cancels a timer.
* [`Reply`][__link9] sends one answer back to an ask.
* [`Inbox`][__link10] is the receive interface of a receive-loop actor. It reads the
  mailbox, the timers, and the stream of the actor.
* [`ActorExit`][__link11] tells how an actor ended.

### Errors

* [`TellError`][__link12]: the mailbox is closed, so the actor did not get the message.
* [`TryTellError`][__link13]: a send that does not wait found the mailbox full or
  closed. It gives the message back.
* [`AskError`][__link14]: an ask failed. Its methods tell you why.
* [`CompletionTimeoutError`][__link15]: the actor did not end before a deadline.
* [`RecvError`][__link16]: an [`Inbox`][__link17] has no message to give.

## Messages

One enum usually holds every message that an actor accepts. A variant that
needs no answer carries only its data. A variant that needs an answer ends
with a [`Reply<T>`][__link18] field, and the handler sends the answer through it.

|To do this|Use|
|----------|---|
|Send and wait for mailbox space|[`ActorRef::tell`][__link19] or [`tell!`][__link20]|
|Send and get the message back if the mailbox is closed|[`ActorRef::tell_owned`][__link21]|
|Send only if the mailbox has space now|[`ActorRef::try_tell`][__link22]|
|Ask with a variant that has only a `Reply`, or with a closure|[`ActorRef::ask`][__link23]|
|Ask with a variant that has one more field|[`ActorRef::ask_with`][__link24]|
|Ask with a variant that has more fields|[`ask!`][__link25]|
|Ask with a deadline|[`ActorRef::ask_timeout`][__link26], [`ActorRef::ask_with_timeout`][__link27], or [`ask_timeout!`][__link28]|

One deadline covers the wait for mailbox space and the wait for the answer.
A timeout does not cancel a request that the mailbox already took, so the
actor can still handle it. If it does, [`Reply::send`][__link29] returns the answer
in its error.

## Mailbox and control queue

Each actor has two queues. Messages go into a mailbox with a fixed capacity.
When the mailbox is full, [`ActorRef::tell`][__link30] waits for space. Stop and drain
requests go into a separate control queue with no limit. The actor reads the
control queue before it takes the next message, so a full mailbox does not
delay a stop.

A mailbox holds 64 messages unless you change it. It allocates room for
messages only as they queue up, and it keeps that room after it empties.
[`ActorSystem::with_capacity`][__link31] sets the capacity for every later spawn
from that system. [`ActorBuilder::capacity`][__link32] sets it for one spawn.

The mailbox and the control queue are channels from `performables`. To
record their activity as Seismograph telemetry, turn on the `seismograph`
feature of `performables` in your own `Cargo.toml`. Enactor has no feature
of its own for this.

## Timers

[`Context::start_timer`][__link33] sends the actor a message once, after a delay.
[`Context::start_interval`][__link34] sends the actor a new message every period.
Each period starts when the actor next waits for a message after it gets
the previous timer message. A slow handler therefore delays the next timer
message, and timer messages do not pile up. The clock of the Arty runtime
measures the time. A delay or a period of less than 1 millisecond counts as
1 millisecond.

A timer message does not use mailbox space. The actor gets it after stop
and drain requests and before mailbox messages. After a timer message, a
mailbox message that waits goes first, so timers cannot keep the mailbox
waiting. After a stop or drain
request, timers give no more messages. Every timer ends when its actor ends.
To end a timer earlier, call [`TimerHandle::cancel`][__link35].

## Worker threads

[`ActorSystem::spawn`][__link36] runs the actor on the worker that the system is bound
to: the worker of the task context that it came from. [`ActorSystem::bind`][__link37]
binds a system to the worker of another task.
[`ActorBuilder::thread`][__link38] puts an actor on another worker of the same Arty
runtime. Pass it the [`SpawnedActor::thread`][__link39] of another actor, so the two
can trade messages without a cross-thread wake-up, or a worker from Arty’s
[`RuntimeControl::workers`][__link40] to
spread actors over the workers.

In a handler, call `ctx.system().spawn(child)` to run a child actor on the
same worker as its parent. See [`Context::system`][__link41].

Arty records the source location of each `spawn` or `spawn_with` call for
the actor task, including calls through a builder or to another worker.
The debug output of [`TaskSpawn`][__link42] shows the
spawn call site, not an internal Enactor line.
Wrappers around these methods must use `#[track_caller]` to preserve their caller’s location.

An actor value moves to its worker as it is: Enactor relocates only its own
context. Create state that belongs to a worker, such as Arty I/O, on that
worker. Start an Arty task there with `spawn_at`, which relocates the task
context and the [`ActorSystem`][__link43] that you pass to it, and spawn the actor
from that task:

```rust
use arty::task::Context as TaskContext;
use enactor::{Actor, ActorRef, ActorSystem, Context};
use thread_aware::{Unaware, unaware};

/// State that must be created on the worker that uses it.
struct Socket;

impl Socket {
    fn open(_cx: &TaskContext) -> Self {
        Self
    }
}

struct Client(Socket);

impl Actor for Client {
    type Message = u32;

    async fn handle(&mut self, _request: u32, _ctx: &mut Context<u32>) {}
}

// Runs on the destination worker, where Arty relocated `cx` and `system`.
async fn start_client((cx, system): (TaskContext, ActorSystem)) -> Unaware<ActorRef<u32>> {
    unaware(system.spawn(Client(Socket::open(&cx))))
}

#[arty::main]
async fn main(cx: TaskContext) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let system = ActorSystem::new(&cx);
    let worker = cx
        .control()
        .workers()
        .last()
        .expect("an Arty runtime has at least one worker");
    let client = cx
        .scheduler()
        .spawn_at(&worker, (cx.clone(), system), start_client)
        .await?
        .into_inner();
    client.tell(1).await?;
    Ok(())
}
```

## Lifecycle and supervision

An actor ends in one of these ways:

* [`ActorRef::stop`][__link44] or [`Context::stop`][__link45] ends it after the current
  message. Messages still in the mailbox are dropped.
* [`ActorRef::drain`][__link46] or [`Context::drain`][__link47] closes the mailbox, lets the
  actor handle every message already in it, then ends it.
* A handler panics.
* The Arty runtime shuts down.

After a stop or a drain, the actor runs [`Actor::on_shutdown`][__link48] to finish
work that it owns. A stop or drain request returns before the actor ends.
To wait for the end, use [`SpawnedActor::wait_for_completion`][__link49] or
[`SpawnedActor::exit`][__link50].

[`ActorSystem::monitor`][__link51] sends the [`ActorExit`][__link52] of one actor to another
actor as a message. A supervisor actor uses it to start a new actor after a
panic.
The monitor task records the source location of the `monitor` call.

## Waits that never end

An actor handles one message at a time, and it reads stop and drain requests
only between two messages. A handler that waits for work that only its own
actor can do therefore waits forever, and a stop does not end the wait. These
handlers never finish:

* A handler that asks its own actor through [`Context::actor_ref`][__link53].
* A handler that tells its own actor while its own mailbox is full.
* Two handlers of two actors that tell each other while both mailboxes are
  full.

To send to your own actor, use [`ActorRef::try_tell`][__link54], or a timer from
[`Context::start_timer`][__link55], which needs no mailbox space. Between two actors
that send to each other, let at least one of them use `try_tell`.

## Receive loops

An actor can also be an async closure that reads its own [`Inbox`][__link56]. Spawn
it with [`ActorSystem::spawn_with`][__link57] or [`ActorBuilder::spawn_with`][__link58]. A
protocol with several steps then reads as straight-line code. The closure
can keep worker-local state, such as an `Rc`, across an `.await`. The actor
ends when the closure returns.

```rust
use enactor::{ActorRef, ActorSystem, Context, Inbox};

#[arty::main]
async fn main(cx: arty::task::Context) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let system = ActorSystem::new(&cx);
    let (sum_tx, sum_rx) = oneshot::channel();

    // This actor adds the first three numbers it gets, then ends.
    let adder: ActorRef<u32> =
        system.spawn_with(async move |inbox: &mut Inbox<u32>, _ctx: &Context<u32>| {
            let mut sum = 0;
            for _ in 0..3 {
                let Ok(value) = inbox.recv().await else {
                    return;
                };
                sum += value;
            }
            let _ = sum_tx.send(sum);
        });

    for value in [1, 2, 3] {
        adder.tell(value).await?;
    }
    assert_eq!(sum_rx.await?, 6);
    Ok(())
}
```

## Testing

Run actor tests with `#[arty::test]`, which gives the test an Arty task
context for [`ActorSystem::new`][__link59]. Methods that take a deadline also take a
[`Clock`][__link60]. In tests, pass a clock from the
[`ClockControl`][__link61]
type of `tick` (feature `test-util`) to move time forward without a real wait.

Timers use the clock of the Arty runtime. If an `#[arty::test]` function
takes a `ClockControl` as its second parameter, the Arty runtime uses that
clock, and the test moves timers forward with `ClockControl::advance`.

## Examples

* [`enactor_ping_pong`][__link62]
  asks one actor for an answer, then drains it.
* [`enactor_counter`][__link63]
  changes actor state with tells, then reads the state back.
* [`enactor_worker_pool`][__link64]
  uses a router actor that sends each request to the next of two worker actors.
* [`enactor_supervisor`][__link65]
  starts a new worker actor after the old one panics.
* [`enactor_handshake`][__link66]
  runs a protocol with two steps as a receive loop.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/enactor">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQb5ATd1E9LpDob9DV86NbvRD4brDJmQXKGDoEbjWzp7zTY-mFhZIOCZGFydHllMC43LjCCZ2VuYWN0b3JlMC4xLjCCZHRpY2tmMC4xMC4w
 [__link0]: https://crates.io/crates/arty/0.7.0
 [__link1]: https://docs.rs/enactor/0.1.0/enactor/?search=Actor
 [__link10]: https://docs.rs/enactor/0.1.0/enactor/?search=Inbox
 [__link11]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorExit
 [__link12]: https://docs.rs/enactor/0.1.0/enactor/?search=TellError
 [__link13]: https://docs.rs/enactor/0.1.0/enactor/?search=TryTellError
 [__link14]: https://docs.rs/enactor/0.1.0/enactor/?search=AskError
 [__link15]: https://docs.rs/enactor/0.1.0/enactor/?search=CompletionTimeoutError
 [__link16]: https://docs.rs/enactor/0.1.0/enactor/?search=RecvError
 [__link17]: https://docs.rs/enactor/0.1.0/enactor/?search=Inbox
 [__link18]: https://docs.rs/enactor/0.1.0/enactor/?search=Reply
 [__link19]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::tell
 [__link2]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorSystem
 [__link20]: macro@tell
 [__link21]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::tell_owned
 [__link22]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::try_tell
 [__link23]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::ask
 [__link24]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::ask_with
 [__link25]: macro@ask
 [__link26]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::ask_timeout
 [__link27]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::ask_with_timeout
 [__link28]: macro@ask_timeout
 [__link29]: https://docs.rs/enactor/0.1.0/enactor/?search=Reply::send
 [__link3]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef
 [__link30]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::tell
 [__link31]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorSystem::with_capacity
 [__link32]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorBuilder::capacity
 [__link33]: https://docs.rs/enactor/0.1.0/enactor/?search=Context::start_timer
 [__link34]: https://docs.rs/enactor/0.1.0/enactor/?search=Context::start_interval
 [__link35]: https://docs.rs/enactor/0.1.0/enactor/?search=TimerHandle::cancel
 [__link36]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorSystem::spawn
 [__link37]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorSystem::bind
 [__link38]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorBuilder::thread
 [__link39]: https://docs.rs/enactor/0.1.0/enactor/?search=SpawnedActor::thread
 [__link4]: https://docs.rs/enactor/0.1.0/enactor/?search=SpawnedActor
 [__link40]: https://docs.rs/arty/0.7.0/arty/?search=runtime::RuntimeControl::workers
 [__link41]: https://docs.rs/enactor/0.1.0/enactor/?search=Context::system
 [__link42]: https://docs.rs/arty/0.7.0/arty/?search=runtime::hook::TaskSpawn
 [__link43]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorSystem
 [__link44]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::stop
 [__link45]: https://docs.rs/enactor/0.1.0/enactor/?search=Context::stop
 [__link46]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::drain
 [__link47]: https://docs.rs/enactor/0.1.0/enactor/?search=Context::drain
 [__link48]: https://docs.rs/enactor/0.1.0/enactor/?search=Actor::on_shutdown
 [__link49]: https://docs.rs/enactor/0.1.0/enactor/?search=SpawnedActor::wait_for_completion
 [__link5]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorBuilder
 [__link50]: https://docs.rs/enactor/0.1.0/enactor/?search=SpawnedActor::exit
 [__link51]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorSystem::monitor
 [__link52]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorExit
 [__link53]: https://docs.rs/enactor/0.1.0/enactor/?search=Context::actor_ref
 [__link54]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorRef::try_tell
 [__link55]: https://docs.rs/enactor/0.1.0/enactor/?search=Context::start_timer
 [__link56]: https://docs.rs/enactor/0.1.0/enactor/?search=Inbox
 [__link57]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorSystem::spawn_with
 [__link58]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorBuilder::spawn_with
 [__link59]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorSystem::new
 [__link6]: https://docs.rs/enactor/0.1.0/enactor/?search=Context
 [__link60]: https://docs.rs/tick/0.10.0/tick/?search=Clock
 [__link61]: https://docs.rs/tick/latest/tick/struct.ClockControl.html
 [__link62]: https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_ping_pong.rs
 [__link63]: https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_counter.rs
 [__link64]: https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_worker_pool.rs
 [__link65]: https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_supervisor.rs
 [__link66]: https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_handshake.rs
 [__link7]: https://docs.rs/enactor/0.1.0/enactor/?search=ActorId
 [__link8]: https://docs.rs/enactor/0.1.0/enactor/?search=TimerHandle
 [__link9]: https://docs.rs/enactor/0.1.0/enactor/?search=Reply
