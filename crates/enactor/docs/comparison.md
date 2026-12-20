# How Enactor compares with other Rust actor crates

This page lists facts about Enactor and four other Rust actor crates. It does
not rank them. For the reasons behind the design of Enactor, see the
[design notes](design.md).

The table describes these versions, which were the latest on crates.io in
December 2026:

- Enactor 0.4.0
- [actix](https://docs.rs/actix/0.13.6/actix/) 0.13.6
- [kameo](https://docs.rs/kameo/0.22.2/kameo/) 0.22.2
- [ractor](https://docs.rs/ractor/0.16.6/ractor/) 0.16.6
- [compio-actor](https://docs.rs/compio-actor/0.2.0-beta.1/compio_actor/)
  0.2.0-beta.1, a prerelease. Its latest stable version is 0.1.0.

"Not documented" means that the API docs of that version do not describe the
feature. The crate can still offer it in another way.

## Summary

| | Enactor | actix | kameo | ractor | compio-actor |
| --- | --- | --- | --- | --- | --- |
| Async runtime | Arty | Tokio, through actix-rt | Tokio | Tokio, or async-std with a feature | compio |
| The main handle is generic over | The message type (`ActorRef<M>`) | The actor (`Addr<A>`) | The actor (`ActorRef<A>`) | The message type (`ActorRef<Msg>`) | The actor (`Mailbox<A>`) |
| Messages | One message type for each actor | One `Handler<M>` impl for each message type | One `Message<M>` impl for each message type | One `Msg` type for each actor | One `Handler<M>` impl for each message type |
| Default mailbox | Bounded, 64 | Bounded, 16 | Bounded, 64 | Unbounded | Bounded, 64 |
| Unbounded mailbox | No | `Addr::do_send` ignores the limit | `mailbox::unbounded` | The default | Not documented |
| Actor must be `Send` | With `spawn`, but not with `spawn_with` | No | Yes | Yes, but not a `ThreadLocalActor` | No |
| Create the actor on its thread | `spawn_with` | `start_in_arbiter` | In `on_start`, but the actor must still be `Send` | `ThreadLocalActor::spawn` | `Cluster::spawn` runs a factory on the worker |
| Choose the thread | `ActorBuilder::thread` | `Arbiter` with `start_in_arbiter` | `spawn_in_thread` starts a new thread | `ThreadLocalActorSpawner` | Through the configuration of the dispatcher |
| Stop that skips queued messages | `stop`, on a separate queue | No stop method on `Addr`. The actor calls `Context::stop`. | `kill` | `stop`, on a priority channel | `Mailbox::stop`, on a separate channel |
| Stop that handles queued messages first | `drain` | Not documented | `stop_gracefully` | `drain` | Not documented |
| Dropping every handle stops the actor | No | Yes, when the actor has no other work | Yes | No | No |
| Ask with a timeout | `ask_timeout`, `ask_with_timeout` | `send(...).timeout(...)` | `mailbox_timeout`, `reply_timeout` | `call` with a timeout, `call_t!` | Not documented |
| Timers | `start_timer`, `start_interval`, kept inside the actor | `notify_later`, `run_later`, `run_interval` | No | `send_after`, `send_interval`, one task for each timer | Not documented |
| Learn when another actor ends | `ActorSystem::monitor`, `ActorBuilder::supervisor` | Not documented | `link` with `on_link_died` | `spawn_linked` with `handle_supervisor_evt` | `with_supervisor` |
| Built-in restarts | No | `Supervisor` | `supervise` with restart policies | `Factory` replaces failed workers | Not documented |
| Remote actors | No | No | Yes, with the `remote` feature | Yes, with the `ractor_cluster` crate | Not documented |
| A handler panics | The actor ends with `ActorExit::Panicked` | Not documented | The actor stops, unless `on_panic` says to continue | The actor ends, and its supervisor is told | Not documented |
| Lifecycle hooks | `on_start`, `on_shutdown` | `started`, `stopping`, `stopped` | `on_start`, `on_stop` | `pre_start`, `post_start`, `post_stop` | `pre_start`, `post_start`, `pre_stop`, `post_stop` |

## Sources

actix 0.13.6:

- [`Actor`](https://docs.rs/actix/0.13.6/actix/trait.Actor.html): handlers,
  hooks, `start_in_arbiter`, and the
  [lifecycle](https://docs.rs/actix/0.13.6/actix/trait.Actor.html#actor-lifecycle).
- [`Addr`](https://docs.rs/actix/0.13.6/actix/struct.Addr.html): `send`,
  `do_send`, and `try_send`. The type has no stop method.
- [`Context`](https://docs.rs/actix/0.13.6/actix/struct.Context.html):
  `set_mailbox_capacity`, `stop`, `notify_later`, `run_later`, and
  `run_interval`.
- [`Supervisor`](https://docs.rs/actix/0.13.6/actix/struct.Supervisor.html).

kameo 0.22.2:

- [`Spawn`](https://docs.rs/kameo/0.22.2/kameo/actor/trait.Spawn.html):
  `spawn_with_mailbox`, `spawn_in_thread`, and `supervise`.
- [`ActorRef`](https://docs.rs/kameo/0.22.2/kameo/actor/struct.ActorRef.html):
  `kill`, `stop_gracefully`, and `link`.
- [`AskRequest`](https://docs.rs/kameo/0.22.2/kameo/request/struct.AskRequest.html):
  `mailbox_timeout` and `reply_timeout`.
- [`Actor`](https://docs.rs/kameo/0.22.2/kameo/actor/trait.Actor.html): hooks,
  `on_panic`, and `on_link_died`.
- [`supervision`](https://docs.rs/kameo/0.22.2/kameo/supervision/) and
  [`remote`](https://docs.rs/kameo/0.22.2/kameo/remote/).

ractor 0.16.6:

- [Crate docs](https://docs.rs/ractor/0.16.6/ractor/): stop, kill, and
  supervision.
- [`ActorCell::drain`](https://docs.rs/ractor/0.16.6/ractor/actor/actor_cell/struct.ActorCell.html#method.drain).
- [`ThreadLocalActor`](https://docs.rs/ractor/0.16.6/ractor/thread_local/trait.ThreadLocalActor.html).
- [`rpc`](https://docs.rs/ractor/0.16.6/ractor/rpc/) and
  [`time`](https://docs.rs/ractor/0.16.6/ractor/time/).
- [`factory`](https://docs.rs/ractor/0.16.6/ractor/factory/) and
  [`ractor_cluster`](https://docs.rs/ractor_cluster/0.16.6/ractor_cluster/).

compio-actor 0.2.0-beta.1:

- [Crate docs](https://docs.rs/compio-actor/0.2.0-beta.1/compio_actor/):
  handles and supervision.
- [`Actor`](https://docs.rs/compio-actor/0.2.0-beta.1/compio_actor/trait.Actor.html)
  and [`Handler`](https://docs.rs/compio-actor/0.2.0-beta.1/compio_actor/trait.Handler.html).
- [`Spawn::with_capacity`](https://docs.rs/compio-actor/0.2.0-beta.1/compio_actor/cluster/struct.Spawn.html#method.with_capacity).
- [`Mailbox`](https://docs.rs/compio-actor/0.2.0-beta.1/compio_actor/struct.Mailbox.html):
  `call` and `stop`.
