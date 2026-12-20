# Enactor design notes

These notes explain why Enactor handles messages, timers, and shutdown the way
it does. See the [crate docs](https://docs.rs/enactor) for the API and the
[comparison](comparison.md) for how other Rust actor crates work.

## Why use actors at all?

Suppose several parts of a program can advance, cancel, or reset a job.
A `Mutex` lets one caller at a time change the job. If every caller can
change it directly, each caller needs to know which changes are legal.

An actor can keep those rules in one place. It owns the job and handles one
message at a time. If a handler pauses at `.await`, the actor waits for it to
finish before it handles the next message. The actor needs no lock for its
private state. The channel that carries messages uses a lock internally.

The actor reads from its inbox. One part of the inbox is a message queue,
called the mailbox in the API docs. The inbox also checks for stop and
drain requests, timers, and items from an optional stream.

The actor takes messages from the queue in the order they entered it.
The sender chooses what to wait for:

- `tell` waits for space in the queue, then returns without waiting for the
  handler to finish.
- `try_tell` never waits for space. If the queue is full or closed, the
  error contains the message.
- `ask` waits for space and then for a reply.

A stream fits data that flows through stages. An actor fits state that
several parts of a program need to change.
[`ActorBuilder::stream`](https://docs.rs/enactor/latest/enactor/struct.ActorBuilder.html#method.stream)
lets the inbox read from a stream alongside the message queue. If both
have a message ready, the queue goes first.

## Why build on Arty?

Enactor runs each actor as one Arty task. Arty keeps that task on one worker
thread for its whole life. If two actors often exchange messages, you can put
them on the same worker. The sender then needs no cross-thread wake-up to
run the receiver.

An actor that stays on one worker can hold state that cannot move between
threads. `spawn_with` creates the actor on its worker, so the actor does not
need to be `Send`. It can hold an `Rc` or Arty I/O that belongs to its worker.

## Why one message type for each actor?

Each actor names one message type, usually an enum. A handle, `ActorRef<M>`,
is generic over that message type, not over the actor type. ractor uses the
same model. actix, kameo, and compio-actor instead implement one handler trait
for each message type, and their main handle is generic over the actor.

Callers that take an `ActorRef<M>` can work with any actor that accepts `M`.
With an enum, one `match` in `handle` can show every message the actor
accepts. The trade-off is that a new kind of message needs a new variant.
Every actor that matches all variants explicitly must then handle it.

## Why do stop and drain requests skip the message queue?

Putting a stop request at the back of a full message queue delays shutdown
twice. The caller has to wait for space. The actor then has to handle every
message ahead of the request.

`ActorRef::stop` and `ActorRef::drain` use a separate, unbounded control
queue. Both close the message queue to new sends. Neither interrupts a
running handler. Once the inbox applies either request, it stops delivering
timer and stream messages. A stop discards queued messages. A drain lets
the actor finish them unless a stop cuts the drain short.

The inbox checks the control queue first. It reads up to 64 requests per
receive so that a flood of requests cannot keep the worker busy forever.
For example, if 64 drains precede a stop, the actor can handle one queued
message before it sees the stop. ractor and compio-actor also use a separate
channel for stop requests.

## Why do timers live inside the actor?

One way to implement a timer is to start a task that sleeps and then sends
the actor a message. [ractor](https://docs.rs/ractor/0.16.6/src/ractor/time.rs.html)
does this with an unbounded queue. With a bounded queue, a timer task that
uses `tell` must wait for space when the queue fills. Cancelling the task
cannot recall a message already in the queue.

Enactor handles all timers inside the actor task instead. The inbox keeps
running timers in a map ordered by deadline. One `Delay` wakes the actor
at the earliest deadline. A second map lets the inbox find a timer by its
id when a handler cancels it.

Timer messages use no space in the message queue. The inbox normally checks
due timers before the queue. After a timer message, it checks the queue
first so that a series of due timers cannot starve queued messages.

If a handler cancels a timer, the actor gets no more messages from it.
Akka's
[`TimerScheduler`](https://doc.akka.io/api/akka-core/current/akka/actor/typed/scaladsl/TimerScheduler.html)
gives the same guarantee inside the actor. Enactor also lets another task
cancel a timer. In that case, the actor can still handle one timer message
that it took before the cancellation.

## Why is `make` a function and not a closure?

`spawn_with` takes data and a function, `make`. A closure can capture an
`ActorSystem` from the caller. If the closure runs on another worker, that
system still spawns actors on the original worker by default. A function
pointer cannot capture the system, so the caller must pass it in `data`.

If you choose a different worker from the one the system is bound to,
Enactor uses Arty's [`Scheduler::spawn_at`](https://docs.rs/arty/latest/arty/task/struct.Scheduler.html#method.spawn_at).
On the new worker, Arty calls `ThreadAware::relocate` on `data` before
`make` runs. This lets the `ActorSystem` in `data` switch to the new worker.
On the original worker, Enactor skips relocation.

Each type decides what relocation does. For example, an `ActorRef` still
points to the same actor from any worker. Enactor also moves the inbox and
the supervisor handle unchanged.

## Why are there no restart policies?

Only the application knows how to rebuild an actor's state, how often to
retry, and when to give up. Enactor reports what happened and leaves the
restart decision to your supervisor.

If you set `ActorBuilder::supervisor`, the actor sends `Started` after
`on_start` returns. If `make` or `on_start` panics, the actor skips `Started`.
A separate task sends `Ended` when the actor ends. `ActorSystem::monitor`
reports only the end, once per call.

Each notice waits for space in the supervisor's message queue. A new actor
waits for the `Started` send to finish before it handles its first message.
If the queue closes, Enactor drops the notice. Giving each group of actors
its own supervisor keeps failures in one group from filling another group's
queue.

By default, `#[arty::main]` shuts down the runtime when Arty catches a task
panic. The
[`enactor_supervisor`](https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_supervisor.rs)
example uses `#[arty::main(panic = ignore)]` to keep the runtime running.
The supervisor can then receive `ActorExit::Panicked` and start a new worker.

## Why limit the message queue to 64 by default?

A queue of 64 lets senders get ahead of a busy actor during a short burst.
A larger queue lets more work pile up before senders have to wait.
kameo and compio-actor also default to 64.

The queue starts without a message buffer. It allocates space as messages
arrive and keeps that space when it empties. The limit counts queued
messages, not bytes. Each pending send still holds its message, and timers
and control requests use memory outside the queue.

Use `ActorSystem::with_capacity` to change the default for future spawns
from that system, or `ActorBuilder::capacity` for one actor.

## Further reading

Enactor's design draws on these sources:

- Alice Ryhl, [Actors with Tokio](https://ryhl.io/blog/actors-with-tokio/).
- [ractor](https://github.com/slawlor/ractor), an actor framework for Rust.
- Carl Hewitt, Peter Bishop, and Richard Steiger, "A Universal Modular Actor
  Formalism for Artificial Intelligence" (1973), which defined the actor model.
- Gul Agha, "Actors: A Model of Concurrent Computation in Distributed Systems"
  (1986).
- Erlang/OTP,
  [Supervision principles](https://www.erlang.org/doc/system/sup_princ.html).
- Akka, [Fault tolerance](https://doc.akka.io/libraries/akka-core/current/typed/fault-tolerance.html).
