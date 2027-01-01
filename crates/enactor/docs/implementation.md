# Enactor implementation

This guide is for maintainers. It names the internal choices that keep the
public guarantees of Enactor, and the details that you can change without
breaking them. The [crate docs](../src/lib.rs) and the API docs state the
guarantees. This guide adds no new ones.

## Stop and drain requests have their own queue

The crate docs promise that a full mailbox does not delay a stop or a drain.

`ActorSystem::dispatch_task` in [system.rs](../src/system.rs) creates two
channels for each actor: a bounded mailbox for messages, and an unbounded
control queue for stop and drain requests. These choices keep the promise:

1. The control queue has no limit, so `ActorRef::stop` and `ActorRef::drain`
   never wait for space.
2. `Inbox::poll_recv` in [inbox.rs](../src/inbox/inbox.rs) checks the control
   queue first. An empty queue needs no lock. If no source has a message,
   the inbox registers for a wake-up and reads the control queue again.
   This catches a request that arrived after the first check.
3. A request from a handle goes into the control queue before the handle
   closes the mailbox ([actor_ref.rs](../src/actor/actor_ref.rs)). So when the
   inbox finds the mailbox closed, it can still read the request that closed
   it. `Inbox::poll_recv` uses this order to report a drain as
   `ActorExit::Drained`.

`Context::stop` and `Context::drain` do not use the control queue. After
`Actor::on_start` or a handler returns, the actor loop (`run` in
[system.rs](../src/system.rs)) gives the request to `Inbox::request`.

The public docs also give the order of timer messages and mailbox messages.
After a timer message, the `after_timer` field of `Inbox` makes the next
receive read the mailbox before the timers.

## A drain delivers every message in the mailbox

The `ActorRef::drain` docs promise that the actor handles each message that
the mailbox already holds. When the inbox reads a request, `Inbox::request`
closes the mailbox before the inbox reads the mailbox again. A send on another
thread that races with the drain then either puts its message in the mailbox
before the close, or fails. During a drain, the inbox returns the mailbox
messages without a wait until the mailbox is empty. Then `Inbox::recv`
returns `None`.

## The mailbox allocates as it fills

The mailbox is a `bounded_lazy` channel from `performables::sync::channel`,
wrapped in [channel.rs](../src/inbox/channel.rs). It starts without a message
buffer. When a send needs more room, the channel grows the buffer up to the
configured capacity. It keeps that space when the queue empties.

A replacement channel must also keep these properties:

- A send to a closed channel gives its message back. `ActorRef::tell_owned`
  and `TryTellError::into_message` depend on it.
- A close wakes the sends that wait for space, and each one returns its
  message.
- A send that the caller drops leaves the queue of waiting sends.
- The channel records Seismograph telemetry when the `seismograph` feature of
  `performables` is on. The crate docs state this.

## Every handle sees the same end

The `SpawnedActor::exit` and `SpawnedActor::wait_for_completion` docs promise
that every clone and every later call sees the same `ActorExit`, and that a
wait never panics. `ActorSystem::monitor` and the `ActorEvent::Ended` event of
`ActorBuilder::supervisor` send the same value to a supervisor.

[spawn.rs](../src/spawn.rs) keeps one `Completion` for each actor. It is the
Arty `JoinHandle` of the actor task, mapped to an `ActorExit` by `exit_of`, and
wrapped in `futures::future::Shared`. Every clone of a `SpawnedActor` holds a
clone of it. `monitor` and the task that sends `Ended` wait on one too. These
choices keep the promises:

- `Shared` gives the same value to every waiter, also after the task ended.
- A wait that times out, or that the caller drops, releases only its own
  clone. A dropped Arty `JoinHandle` does not cancel the task.
- `exit_of` turns every join result into an `ActorExit`. A panic becomes
  `ActorExit::Panicked`, and any other join error becomes
  `ActorExit::Aborted`. Arty already gave the panic payload to its `TaskPanic`
  hook, so `exit_of` drops it.
- The actor loop returns a `LoopExit`, which can only be stopped or drained.
  Panics and aborts come only from the join result.

## The data of spawn_with moves to the worker of the actor

`ActorBuilder` tracks stream and thread selection in separate type parameters.
After `thread` sets an explicit worker, only `spawn_with` can spawn the actor.
Adding a stream or changing another option preserves this restriction.

The crate docs promise that `spawn_with` relocates its data when the actor
goes to another worker, and that it does not relocate the data on the
worker that the system is bound to. `Context::system` also promises a system
that is bound to the worker of the actor.

`TaskData` in [system.rs](../src/system.rs) has three slots: the
`ActorSystem`, the data for `make`, and an `Unaware` slot for the inbox,
`make`, the handle, and the supervisor. These choices keep the promises:

1. `ActorSystem::spawn_internal_task` uses the Arty `spawn` for the worker
   that the system is bound to. Arty does not relocate the task data there.
2. For another worker, it uses the Arty `spawn_at`. Arty relocates the
   system and the data to that worker before the task starts. It does not
   relocate the `Unaware` slot, whose values work on any worker.
3. `make` is a function pointer, not a closure, so it carries no state that
   could skip the relocation.
4. `ActorSystem::spawn` puts the ready actor in an `Unaware` in the data
   slot, so Arty moves it as it is.

## A supervisor gets Started before Ended

The `ActorBuilder::supervisor` docs promise that `ActorEvent::Started` arrives
before `ActorEvent::Ended`, and that an actor that ends before it starts sends
only `Ended`. These choices keep the promise:

1. The actor task sends `Started` itself, with an awaited `tell`, after
   `Actor::on_start` and before the actor loop (`run` in
   [system.rs](../src/system.rs)). So `Started` is in the supervisor mailbox
   before the task can end.
2. `SpawnedActor::new` in [spawn.rs](../src/spawn.rs) starts a separate task
   that waits for the `Completion` of the actor, and only then sends `Ended`.
   A mailbox keeps the order of its messages, so `Ended` comes second.
3. A panic in the `make` function of `spawn_with` or in `on_start` ends the
   task before it reaches the send of `Started`.

`Supervisor` in [supervisor.rs](../src/supervisor.rs) hides the message type
of the supervisor behind a closure, so the actor task needs no type parameter
for it.

## Details that you can change

These choices carry no public guarantee:

- `ActorSystem::spawn` boxes an `Actor` before it spawns the task, so each
  future layer does not store its own copy of the actor. `spawn_with` does
  not box the actor, because `make` creates it inside the actor task. The
  actor loop takes both through `BorrowMut`. See `TaskData` in
  [system.rs](../src/system.rs).
- `Context` creates the timer queues only when the actor starts its first
  timer. After the handler or `on_start` returns, `Context::apply` gives
  both receivers to the inbox. The inbox uses one timestamp for all timers
  that start or restart in the same receive. One map orders timers by
  deadline. A second map looks up the deadline by timer ID for cancellation.
  The inbox waits on one `Delay` for the earliest deadline ([timer.rs](../src/timer.rs)).
- `Inbox::recv` yields to the other tasks on the worker once every 64 calls
  (`MESSAGES_PER_YIELD`). The crate docs promise the yield, but not the
  number.
- One receive reads at most 64 stop and drain requests
  (`REQUESTS_PER_RECEIVE`), so handles on other workers cannot hold the worker
  of the actor. You can change the number, but update the `ActorRef::stop`
  docs, which name it.
