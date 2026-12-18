# HTTP client design

## Memory selection

A memory provider allocates buffers for HTTP body data. Callers select a provider through
`custom::CustomDeps::memory`, `tokio::TokioDeps::memory`, or `arty::ArtyDeps::memory`.
Each field accepts `bytesbuf::mem::OpaqueMemory`, which can wrap any `MemoryShared` provider.

The client and custom transport factories use the selected provider to build request bodies.
Transports can also process request bodies that own storage from another provider. The bundled
Hyper transport requires the caller to supply a body builder.

Memory selection does not change response buffer limits, timeouts, cancellation, or connection
management.

## Production and convenience setup

Production Tokio clients use `TokioDeps::new` with `HttpClient::builder_tokio`. Production Arty
clients use `ArtyDeps::from_context` with `HttpClient::builder_arty`. Both paths require the
application to own the memory provider.

Arty takes its clock, scheduler, and I/O service from the task context. The application supplies
memory and telemetry. This integration runs directly on Arty. It does not use Tokio or Arty's Tokio
compatibility runtime.

`TokioDeps::default`, `TokioDeps::with_clock`, and `HttpClient::new_tokio` are convenience APIs for
examples and demos. They create an instance-local `GlobalPool` instead of using an
application-owned provider.

`HttpClient::new_arty(&context)` is the equivalent Arty convenience path.
`From<&Context> for ArtyDeps` creates an instance-local `GlobalPool` and uses `Sink::noop()`.
`HttpClient::new_arty(deps)` keeps the memory provider and telemetry sink in an existing `ArtyDeps`.

Fake clients follow the same memory-selection model. `FakeDeps::new` accepts a provider.
`FakeDeps::default` and `FakeDeps::with_clock` use shared test memory.

## Cloning and thread relocation

Cloning client dependencies also clones the memory provider.
[Thread relocation](https://docs.rs/thread_aware/latest/thread_aware/#theory-of-operation) notifies
the provider on the destination thread. The provider decides whether clones share state.

Tokio clients use shared connection pools. Their configured pool slots remain available to the
client across threads.

Arty clients use isolated connection pools for each worker. A client built or relocated on an Arty
worker uses that worker's configured pool slots. Workers do not share those pools or their
connections. An ordinary clone of a client keeps the same worker partition.

## Transport configuration boundaries

The Tokio builder exposes TCP socket settings. The bundled Arty transport does not expose TCP
tuning: its connector leaves send and receive buffer sizes at their operating-system defaults and
enables `TCP_NODELAY`. See the
[Mio connector design](../../fetch_mio/docs/design.md). Callers must account for this difference when
they move a client between runtimes.
