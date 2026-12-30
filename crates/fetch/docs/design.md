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
memory and telemetry. This integration runs directly on Arty and does not require `fetch`'s
`tokio` feature, a running Tokio runtime, or Arty's Tokio compatibility runtime. Shared transport
or TLS dependencies can still include Tokio crates, including for the native-TLS adapter.

`TokioDeps::default`, `TokioDeps::with_clock`, and `HttpClient::new_tokio` are convenience APIs for
examples and demos. They create an instance-local `GlobalPool` instead of using an
application-owned provider.

`HttpClient::new_arty(&context)` is the equivalent Arty convenience path.
`From<&Context> for ArtyDeps` creates an instance-local `GlobalPool` and uses `Sink::noop()` for
the demo client's Fetch and Hyper telemetry. If that client initializes Mio first, the no-op sink
also becomes the Mio driver sink for the whole Arty runtime. Later clients cannot replace the
selected driver sink.
`HttpClient::new_arty(deps)` keeps the memory provider and telemetry sink in an existing `ArtyDeps`.

Fake clients follow the same memory-selection model. `FakeDeps::new` accepts a provider.
`FakeDeps::default` and `FakeDeps::with_clock` use shared test memory.

## Cloning and thread relocation

Cloning client dependencies also clones the memory provider.
[Thread relocation](https://docs.rs/thread_aware/latest/thread_aware/#theory-of-operation) notifies
the provider on the destination thread. The provider decides whether clones share state.

Tokio clients use shared connection pools. Their configured pool slots remain available to the
client across threads.

Arty clients use isolated connection pools for each worker. A client built on an Arty worker uses
that worker's configured pool slots. Relocation to another active worker in the same Arty runtime
uses the destination worker's slots. Workers do not share those pools or their connections. An
ordinary clone of a client keeps the same worker partition.

## Transport configuration boundaries

The Tokio builder exposes TCP socket settings. The bundled Arty transport does not expose TCP
tuning: its connector leaves send and receive buffer sizes at their operating-system defaults and
enables `TCP_NODELAY`. See the
[Mio connector design](../../fetch_mio/docs/design.md). Callers must account for this difference when
they move a client between runtimes.

## Connection orchestration (open design space)

The current bundled Hyper/Arty path performs blocking name resolution and Layer-4 TCP connection
racing inside `fetch_mio`, below TLS and HTTP. Factoring Domain Name System (DNS) resolution and
multi-protocol connection orchestration remains an open design question to resolve before `fetch`
1.0 stabilization. Motivating scenarios include full Happy Eyeballs v2/v3 with asynchronous DNS,
racing QUIC/HTTP/3 against TCP, HTTPS/SVCB service binding records, and Encrypted Client Hello (ECH)
retries. Broader unknown unknowns may further affect this boundary. See [the stabilization
question](stabilization.md#9-connection-orchestration-and-transport-layer-boundaries) and the
[deferred work item](../TODO.md).
