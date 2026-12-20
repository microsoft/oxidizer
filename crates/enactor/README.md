<div align="center">
 <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/enactor/logo.png" alt="Enactor Logo" width="96">

# Enactor

[![crate.io](https://img.shields.io/crates/v/enactor.svg)](https://crates.io/crates/enactor)
[![docs.rs](https://docs.rs/enactor/badge.svg)](https://docs.rs/enactor)
[![MSRV](https://img.shields.io/crates/msrv/enactor)](https://crates.io/crates/enactor)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Actors for the [Arty][__link0] thread-per-core runtime.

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
Enactor runs each actor as one Arty task, and it adds what a plain task and
a channel do not give you:

* Request and reply (“ask”) without a hand-made reply channel.
* Stop and drain requests that do not wait behind a full mailbox.
* Timers that send messages to their own actor and end with it.
* Events that tell a supervisor actor when an actor starts and how it ends.

## Overview

### Core types

* [`Actor`][__link1] defines the message type and the handler of an actor.
* [`ActorSystem`][__link2] spawns actors onto Arty workers.
* [`ActorRef`][__link3] sends messages and stop or drain requests to one actor.
  Clones of a handle share the same mailbox.
* [`SpawnedActor`][__link4] is the handle that a spawn through a builder returns.
  It has the same send methods as [`ActorRef`][__link5]. It also knows which worker
  thread runs the actor, and it can wait for the actor to end.
* [`ActorBuilder`][__link6] sets the worker thread, the mailbox capacity, an extra
  message stream, or a supervisor before a spawn.
* [`Context`][__link7] gives a handler its own handle, its [`ActorId`][__link8], the actor
  system for child actors, timers, and stop and drain requests.
* [`TimerHandle`][__link9] cancels a timer.
* [`Reply`][__link10] sends one answer back to an ask.
* [`ActorExit`][__link11] tells how an actor ended.
* [`ActorEvent`][__link12] is a start or end event that an actor sends to its
  supervisor.

### Errors

* [`TellError`][__link13]: the mailbox is closed, so the actor did not get the message.
* [`TryTellError`][__link14]: a send that does not wait found the mailbox full or
  closed. It gives the message back.
* [`AskError`][__link15]: an ask failed. Its methods tell you why.
* [`CompletionTimeoutError`][__link16]: the actor did not end before a deadline.

## Messages

One enum usually holds every message that an actor accepts. A variant that
needs no answer carries only its data. A variant that needs an answer ends
with a [`Reply<T>`][__link17] field, and the handler sends the answer through it.

|To do this|Use|
|----------|---|
|Send and wait for mailbox space|[`ActorRef::tell`][__link18] or [`tell!`][__link19]|
|Send and get the message back if the mailbox is closed|[`ActorRef::tell_owned`][__link20]|
|Send only if the mailbox has space now|[`ActorRef::try_tell`][__link21]|
|Ask with a variant that has only a `Reply`, or with a closure|[`ActorRef::ask`][__link22]|
|Ask with a variant that has one more field|[`ActorRef::ask_with`][__link23]|
|Ask with a variant that has more fields|[`ask!`][__link24]|
|Ask with a deadline|[`ActorRef::ask_timeout`][__link25], [`ActorRef::ask_with_timeout`][__link26], or [`ask_timeout!`][__link27]|

One deadline covers the wait for mailbox space and the wait for the answer.
A timeout does not cancel a request that the mailbox already took, so the
actor can still handle it. In that case, [`Reply::send`][__link28] returns the answer
in its error.

## Mailbox and control queue

Each actor has two queues. Messages go into a mailbox with a fixed capacity.
When the mailbox is full, [`ActorRef::tell`][__link29] waits for space. Stop and drain
requests go into a separate control queue with no limit. The actor reads the
control queue before it takes the next message, so a full mailbox does not
delay a stop.

A mailbox holds 64 messages unless you change it. It allocates room for
messages only as they queue up, and it keeps that room after it empties.
[`ActorSystem::with_capacity`][__link30] sets the capacity for every later spawn
from that system. [`ActorBuilder::capacity`][__link31] sets it for one spawn.

A busy actor does not keep its worker to itself. Between two messages, it
lets the other tasks on its worker run from time to time, even when its
next message is ready.

The mailbox and the control queue are channels from `performables`. To
record their activity as Seismograph telemetry, turn on the `seismograph`
feature of `performables` in your own `Cargo.toml`. Enactor has no feature
of its own for this.

## Timers

[`Context::start_timer`][__link32] sends the actor a message once, after a delay.
[`Context::start_interval`][__link33] sends the actor a new message every period.
Each period starts when the actor finishes the handler for the previous
timer message and waits for its next message. So a slow handler delays the
next timer message, and timer messages do not pile up. Timers use the clock
of the Arty runtime. A delay or a period of less than 1 millisecond counts
as 1 millisecond.

A timer message does not use mailbox space. The actor gets timer messages
after stop and drain requests and before mailbox messages. After each timer
message, a waiting mailbox message goes next, so timers cannot hold up the
mailbox. Once the actor gets a stop or drain request, its timers send no
more messages. Every timer ends when its actor ends. To end a timer
earlier, call [`TimerHandle::cancel`][__link34].

## Worker threads

Each actor system is bound to one worker, the worker of the task context
that you create it with. [`ActorSystem::spawn`][__link35] runs the actor on that
worker. [`ActorSystem::bind`][__link36] returns a system with the same settings,
bound to the worker of another task.

To put an actor on another worker of the same Arty runtime, call
[`ActorBuilder::thread`][__link37]. Pass it the [`SpawnedActor::thread`][__link38] of another
actor to put the two actors on one worker, so that they trade messages
without a cross-thread wake-up. To spread actors over the workers, pass a
worker from Arty’s
[`RuntimeControl::workers`][__link39]
instead.

After [`ActorBuilder::thread`][__link40], the builder has `spawn_with` but no `spawn`
method, even if you pick the worker that the system is bound to. The next
section tells why.

In a handler, call `ctx.system().spawn(child)` to run a child actor on the
same worker as its parent. See [`Context::system`][__link41].

## Create the actor on its worker

[`ActorSystem::spawn`][__link42] moves the actor value to its worker as it is, so the
actor must be `Send`. Arty does not relocate the actor. To relocate a
value, Arty calls its
[`ThreadAware::relocate`][__link43] method on the
new worker. The value can then switch to state that belongs to that worker.
Enactor relocates only its own context.

To create the actor on its worker instead, use [`ActorSystem::spawn_with`][__link44]
or [`ActorBuilder::spawn_with`][__link45]. Both take some data and a plain function,
`make`. `make` runs inside the actor task, on the worker of the actor, and
builds the actor from the data. So the actor does not need to be `Send`.
Use `spawn_with` for state that cannot move between threads, such as an
`Rc`, or for state that belongs to one worker, such as Arty I/O.

When the actor goes to another worker, Arty relocates the data to that
worker before `make` runs. Arty does the same for the data of
[`Scheduler::spawn_at`][__link46]. `make` is a
function, not a closure, so it cannot capture state. A closure can capture
state that Arty does not relocate. With data and a function, everything
that reaches the other worker travels in the data, and Arty relocates all
of it. To use the state of the worker in `make`, put a clone of the Arty
task context or of an [`ActorSystem`][__link47] in the data:

```rust
use arty::task::Context as TaskContext;
use enactor::{Actor, ActorSystem, Context};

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

#[arty::main]
async fn main(cx: TaskContext) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let worker = cx
        .control()
        .workers()
        .last()
        .expect("an Arty runtime has at least one worker");
    // Arty relocates the task context to `worker`, and `make` runs there.
    let client = ActorSystem::new(&cx)
        .builder()
        .thread(worker)
        .spawn_with(cx.clone(), |cx| Client(Socket::open(&cx)));
    client.tell(1).await?;
    Ok(())
}
```

An [`ActorRef`][__link48] can go in the data as it is. Its channels work from any
thread, so relocation leaves it unchanged, and the new actor can send
messages to that actor.

## Lifecycle and supervision

Before its first message, an actor runs [`Actor::on_start`][__link49] on its worker.
The hook can start timers, or it can stop or drain the actor before any
message.

An actor ends in one of these ways:

* [`ActorRef::stop`][__link50] or [`Context::stop`][__link51] ends it after the current
  message. Messages still in the mailbox are dropped.
* [`ActorRef::drain`][__link52] or [`Context::drain`][__link53] closes the mailbox, lets the
  actor handle every message already in it, then ends it.
* The actor panics: in a handler, in `on_start`, or in the `make` function
  of `spawn_with`.
* The Arty runtime shuts down.

After a stop or a drain, the actor runs [`Actor::on_shutdown`][__link54] to finish
work that it owns. A stop or drain request returns before the actor ends.
To wait for the end, use [`SpawnedActor::wait_for_completion`][__link55] or
[`SpawnedActor::exit`][__link56].

[`ActorSystem::monitor`][__link57] sends the [`ActorExit`][__link58] of one actor to another
actor as a message. A supervisor actor can use it to start a new actor
after a panic.

[`ActorBuilder::supervisor`][__link59] sets a supervisor before the spawn. The new
actor then sends the supervisor an [`ActorEvent`][__link60] when it starts and when
it ends. `Started` comes after `on_start` and before the first message.
`Ended` carries the same [`ActorExit`][__link61] that `monitor` sends. Use `monitor`
for an actor that already runs, and `supervisor` to also learn when an
actor starts.

## Avoid deadlocks

A deadlock is a wait that can never end. An actor handles one message at a
time, and it reads stop and drain requests only between messages. So if a
handler waits for work that only its own actor can do, the handler never
finishes. A stop request cannot end that wait either. These handlers
deadlock:

* A handler that asks its own actor through [`Context::actor_ref`][__link62].
* A handler that tells its own actor while its own mailbox is full.
* The handlers of two actors that tell each other while both mailboxes are
  full.
* A handler that spawns an actor with its own actor as supervisor, then
  waits for the new actor while its own mailbox is full. The new actor
  handles no message until its `Started` event finds space in that mailbox.

To send a message to your own actor, use [`ActorRef::try_tell`][__link63], or a timer
from [`Context::start_timer`][__link64], which needs no mailbox space. If two actors
send to each other, let at least one of them use `try_tell`.

## Spawn locations in debug output

For each actor task, Arty records the source location of the `spawn` or
`spawn_with` call, including calls through a builder or to another worker.
So the debug output of [`TaskSpawn`][__link65] shows
your call site, not a line inside Enactor. The task that
[`ActorSystem::monitor`][__link66] starts records the location of the `monitor` call.
The task that sends `Ended` to a supervisor records the location of the
spawn call. Wrappers around these methods must use `#[track_caller]` to
keep the location of their caller.

## Performance

Each actor is one Arty task. These are the costs to know about:

* A send to an actor on the same worker wakes no other thread. A send to an
  actor on another worker wakes that worker. Put actors that trade many
  messages on one worker with [`ActorBuilder::thread`][__link67].
* Each ask creates a one-shot channel for its answer, which costs one
  allocation. A tell creates nothing.
* A mailbox allocates room for messages only as they queue up, and it keeps
  that room after it empties. A large capacity costs memory only after a
  burst of messages fills it.
* Timers run inside the actor task. A new timer adds one entry to a map
  that is ordered by deadline. It does not start a task.
* [`ActorSystem::monitor`][__link68] starts one task for each call, and
  [`ActorBuilder::supervisor`][__link69] starts one task for each supervised actor.
  Each of these tasks waits for the actor to end, then sends one message.
* [`ActorRef::try_tell`][__link70] never waits. [`ActorRef::tell`][__link71] waits while the
  mailbox is full, so a fast sender slows to the pace of the actor.

The `enactor_overhead` benchmark measures an ask round trip through an
actor. It compares the result with the same round trip through a plain Arty
task that uses the same channels. The difference is the cost of the actor
layer. Run it with `cargo bench -p enactor --bench enactor_overhead`.

## Testing

Run actor tests with `#[arty::test]`, which gives the test an Arty task
context for [`ActorSystem::new`][__link72]. Methods that take a deadline also take a
[`Clock`][__link73]. In tests, get that clock from a `tick`
[`ClockControl`][__link74]
(feature `test-util`), and move time forward without a real wait.

Timers use the clock of the Arty runtime instead. If an `#[arty::test]`
function takes a `ClockControl` as its second parameter, the Arty runtime
uses that clock, and the test moves timers forward with
`ClockControl::advance`.

## Examples

* [`enactor_ping_pong`][__link75]
  asks one actor for an answer, then drains it.
* [`enactor_counter`][__link76]
  changes actor state with tells, then reads the state back.
* [`enactor_worker_pool`][__link77]
  uses a router actor that sends each request to the next of two worker actors.
* [`enactor_supervisor`][__link78]
  starts a new worker actor after the old one panics.

## Further reading

* The [design notes][__link79]
  explain why Enactor works the way it does.
* The [comparison][__link80]
  sets Enactor next to actix, kameo, ractor, and compio-actor, fact by fact.
* The [implementation guide][__link81]
  is for maintainers. It names the internal choices that keep the
  guarantees on this page.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/enactor">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQbPTp3K12xoq0biX-aGTYyb3AbSoAMzPxstf0bSr3SkQYGI9thYvRhcoQbruEurm4mxaUb9YyJxqPSc6gb4OOvyYqw6jAbYWuwBNLpVdZhZISCZGFydHllMC45LjCCZ2VuYWN0b3JlMC40LjCCbHRocmVhZF9hd2FyZWYwLjEyLjWCZHRpY2tmMC4xMS4x
 [__link0]: https://crates.io/crates/arty/0.9.0
 [__link1]: https://docs.rs/enactor/0.4.0/enactor/?search=Actor
 [__link10]: https://docs.rs/enactor/0.4.0/enactor/?search=Reply
 [__link11]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorExit
 [__link12]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorEvent
 [__link13]: https://docs.rs/enactor/0.4.0/enactor/?search=TellError
 [__link14]: https://docs.rs/enactor/0.4.0/enactor/?search=TryTellError
 [__link15]: https://docs.rs/enactor/0.4.0/enactor/?search=AskError
 [__link16]: https://docs.rs/enactor/0.4.0/enactor/?search=CompletionTimeoutError
 [__link17]: https://docs.rs/enactor/0.4.0/enactor/?search=Reply
 [__link18]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorRef::tell
 [__link19]: macro@tell
 [__link2]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorSystem
 [__link20]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorRef::tell_owned
 [__link21]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorRef::try_tell
 [__link22]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorRef::ask
 [__link23]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorRef::ask_with
 [__link24]: macro@ask
 [__link25]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorRef::ask_timeout
 [__link26]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorRef::ask_with_timeout
 [__link27]: macro@ask_timeout
 [__link28]: https://docs.rs/enactor/0.4.0/enactor/?search=Reply::send
 [__link29]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorRef::tell
 [__link3]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorRef
 [__link30]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorSystem::with_capacity
 [__link31]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorBuilder::capacity
 [__link32]: https://docs.rs/enactor/0.4.0/enactor/?search=Context::start_timer
 [__link33]: https://docs.rs/enactor/0.4.0/enactor/?search=Context::start_interval
 [__link34]: https://docs.rs/enactor/0.4.0/enactor/?search=TimerHandle::cancel
 [__link35]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorSystem::spawn
 [__link36]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorSystem::bind
 [__link37]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorBuilder::thread
 [__link38]: https://docs.rs/enactor/0.4.0/enactor/?search=SpawnedActor::thread
 [__link39]: https://docs.rs/arty/0.9.0/arty/?search=runtime::RuntimeControl::workers
 [__link4]: https://docs.rs/enactor/0.4.0/enactor/?search=SpawnedActor
 [__link40]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorBuilder::thread
 [__link41]: https://docs.rs/enactor/0.4.0/enactor/?search=Context::system
 [__link42]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorSystem::spawn
 [__link43]: https://docs.rs/thread_aware/0.12.5/thread_aware/?search=ThreadAware::relocate
 [__link44]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorSystem::spawn_with
 [__link45]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorBuilder::spawn_with
 [__link46]: https://docs.rs/arty/0.9.0/arty/?search=task::Scheduler::spawn_at
 [__link47]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorSystem
 [__link48]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorRef
 [__link49]: https://docs.rs/enactor/0.4.0/enactor/?search=Actor::on_start
 [__link5]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorRef
 [__link50]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorRef::stop
 [__link51]: https://docs.rs/enactor/0.4.0/enactor/?search=Context::stop
 [__link52]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorRef::drain
 [__link53]: https://docs.rs/enactor/0.4.0/enactor/?search=Context::drain
 [__link54]: https://docs.rs/enactor/0.4.0/enactor/?search=Actor::on_shutdown
 [__link55]: https://docs.rs/enactor/0.4.0/enactor/?search=SpawnedActor::wait_for_completion
 [__link56]: https://docs.rs/enactor/0.4.0/enactor/?search=SpawnedActor::exit
 [__link57]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorSystem::monitor
 [__link58]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorExit
 [__link59]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorBuilder::supervisor
 [__link6]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorBuilder
 [__link60]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorEvent
 [__link61]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorExit
 [__link62]: https://docs.rs/enactor/0.4.0/enactor/?search=Context::actor_ref
 [__link63]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorRef::try_tell
 [__link64]: https://docs.rs/enactor/0.4.0/enactor/?search=Context::start_timer
 [__link65]: https://docs.rs/arty/0.9.0/arty/?search=runtime::hook::TaskSpawn
 [__link66]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorSystem::monitor
 [__link67]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorBuilder::thread
 [__link68]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorSystem::monitor
 [__link69]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorBuilder::supervisor
 [__link7]: https://docs.rs/enactor/0.4.0/enactor/?search=Context
 [__link70]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorRef::try_tell
 [__link71]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorRef::tell
 [__link72]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorSystem::new
 [__link73]: https://docs.rs/tick/0.11.1/tick/?search=Clock
 [__link74]: https://docs.rs/tick/latest/tick/struct.ClockControl.html
 [__link75]: https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_ping_pong.rs
 [__link76]: https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_counter.rs
 [__link77]: https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_worker_pool.rs
 [__link78]: https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_supervisor.rs
 [__link79]: https://github.com/microsoft/oxidizer/blob/main/crates/enactor/docs/design.md
 [__link8]: https://docs.rs/enactor/0.4.0/enactor/?search=ActorId
 [__link80]: https://github.com/microsoft/oxidizer/blob/main/crates/enactor/docs/comparison.md
 [__link81]: https://github.com/microsoft/oxidizer/blob/main/crates/enactor/docs/implementation.md
 [__link9]: https://docs.rs/enactor/0.4.0/enactor/?search=TimerHandle
