# Enactor design notes

These notes explain why Enactor works the way it does. The
[crate docs](https://docs.rs/enactor) say what it does. These notes give the
reasons and the trade-offs, so they contain opinions. For facts about other
actor crates, see the [comparison](comparison.md).

## Why use actors at all?

An actor owns its state, and it is the only code that changes that state.
Other code asks for a change by sending the actor a message. The actor handles
one message at a time, so each change finishes before the next one starts.

A lock gives you less. A `Mutex` stops two threads from touching the state at
the same time, but it does not say which code decides how the state changes.
Every holder of the lock can change anything. When several components share a
value behind a lock, the rules for that value spread across all of them: which
component advances it, which cancels it, and which resets it.

A queue between components also gives you these properties:

- The sender does not wait for the work of the receiver. It waits only for
  space in the mailbox.
- The actor handles the messages from one sender in the order that they were
  sent.
- A full mailbox slows the sender, so memory stays bounded.
- A message can go to a chosen thread without a lock.

Actors do not replace streams. A stream fits data that flows through stages.
An actor fits state that several parts of a program must change.
[`ActorBuilder::stream`](https://docs.rs/enactor/latest/enactor/struct.ActorBuilder.html#method.stream)
merges a stream into an actor, for programs that need both.

## Why build on Arty?

Arty runs each task on one worker thread for the whole life of the task.
Enactor runs each actor as one Arty task. So the state of an actor never moves
between threads while the actor runs. Actors that trade messages on one worker
wake no other thread.

The same property lets an actor hold state that cannot move between threads.
`spawn_with` creates the actor on its worker, so the actor does not need to be
`Send`. It can hold an `Rc`, or Arty I/O that belongs to its worker.

## Why one message type for each actor?

Each actor names one message type, usually an enum. A handle, `ActorRef<M>`,
is generic over that message type, not over the actor type. ractor uses the
same model. actix, kameo, and compio-actor instead implement one handler trait
for each message type, and their main handle is generic over the actor.

We chose one message type for three reasons:

- One `match` in `handle` shows every message that the actor accepts.
- Code that holds an `ActorRef<M>` does not see the actor type. You can replace
  the actor without a change to its callers.
- The actor dispatches a message with a plain `match` on the enum.

The cost is that a handle accepts only its own message type. To accept a new
kind of message, add a variant.

## Why do stop and drain requests skip the mailbox?

A stop request must work even when the actor is far behind. If a stop request
goes into the mailbox, a full mailbox makes the caller wait. The actor also
handles every queued message before it sees the request.

So each actor has a second queue, with no limit, for stop and drain requests
only. The actor reads that queue before it takes its next message. A stop takes
effect after the current message, and the messages still in the mailbox are
dropped. A drain closes the mailbox and lets the actor handle every message
already in it. ractor and compio-actor also send stop requests on a separate
channel.

## Why do timers live inside the actor?

A simple timer design starts one task for each timer. The task sleeps, then
sends a message to the actor. ractor works this way. With a bounded mailbox,
this design has costs that grow with the number of timers:

- Each pending timer is one task that holds its message.
- A timer that fires competes with other senders for mailbox space. If the
  mailbox is full, the timer waits.
- A cancel can stop the task, but it cannot take back a message that is already
  in the mailbox. So handlers must ignore old timer messages.

Enactor keeps the timers of an actor inside the actor task, in one map ordered
by deadline, with one wait for the earliest deadline. A timer message does not
use mailbox space. The actor gets it after stop and drain requests and before
mailbox messages. After each timer message, a waiting mailbox message goes
next, so timers cannot hold up the mailbox. A handler that cancels a timer gets
no more messages from it. Akka's
[`TimerScheduler`](https://doc.akka.io/api/akka-core/current/akka/actor/typed/scaladsl/TimerScheduler.html)
gives the same guarantee for cancelled timers.

## Why is `make` a function and not a closure?

`spawn_with` takes data and a plain function, `make`. When the actor goes to
another worker, Arty relocates the data first. To relocate a value, Arty calls
its `ThreadAware::relocate` method on the new worker. The value can then switch
to state that belongs to that worker.

A closure can capture state that Arty does not relocate, and that state then
arrives unchanged on the other worker. With data and a function, everything that
crosses to the other worker is in the data, and Arty relocates all of it. Arty's
own [`Scheduler::spawn_at`](https://docs.rs/arty/latest/arty/task/struct.Scheduler.html#method.spawn_at)
takes data and a function for the same reason.

## Why are there no restart policies?

Enactor tells a supervisor actor when an actor starts and how it ends, through
`ActorBuilder::supervisor` and `ActorSystem::monitor`. It does not restart
actors for you.

A restart must rebuild the state of the actor, and only the application knows
how. Restart rules also tend to grow: limits on how often to restart, delays
between restarts, groups of actors that fail together, and failures that go up
to a parent. These rules differ between applications, so Enactor leaves them to
the supervisor that you write. The
[`enactor_supervisor`](https://github.com/microsoft/oxidizer/blob/main/crates/enactor/examples/enactor_supervisor.rs)
example starts a new worker after the old one panics.

When many actors fail at the same time, their supervisor gets one event for
each. Give each group of related actors its own supervisor, so that a failure
in one group cannot flood the supervisor of another group.

## Why is the default mailbox capacity 64?

kameo and compio-actor use the same default. A mailbox allocates room for
messages only as they queue up, so a large capacity costs memory only after a
burst of messages fills it. To change the capacity, call
`ActorSystem::with_capacity` for every actor of a system, or
`ActorBuilder::capacity` for one actor.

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
