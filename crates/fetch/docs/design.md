# HTTP client memory

A memory provider allocates buffers for HTTP body data.
Callers select one through `custom::CustomDeps::memory`, `tokio::TokioDeps::memory`, or
`arty::ArtyDeps::memory`.
These fields take `bytesbuf::mem::OpaqueMemory`, which wraps any `MemoryShared` provider.
Client request builders and custom transport factories use the selected provider.
Transports can also accept request bodies that already own storage from another provider.

Production Tokio clients use `TokioDeps::new` and `HttpClient::builder_tokio`.
Production Arty clients use `ArtyDeps::from_context` and `HttpClient::builder_arty`.
Both paths require an application-owned provider. Arty supplies the clock, scheduler, and I/O
service from the task context. The application supplies memory and telemetry. Arty runs directly on
Arty's runtime and I/O services without Tokio or Arty's Tokio compatibility runtime.

`TokioDeps::default`, `TokioDeps::with_clock`, and `HttpClient::new_tokio` are convenience APIs for
examples and demos. They create an instance-local `GlobalPool` instead of using an
application-selected provider. `HttpClient::new_arty(&context)` is the equivalent Arty convenience
path: `From<&Context> for ArtyDeps` creates an instance-local `GlobalPool` and uses `Sink::noop()`.
Passing an existing `ArtyDeps` to `HttpClient::new_arty` retains its caller-supplied memory
provider and telemetry sink. Fake clients can receive a provider through `FakeDeps::new`;
`FakeDeps::default` and `FakeDeps::with_clock` use shared test memory.
The bundled Hyper transport requires an application-owned body builder.

Cloning client dependencies clones their provider.
[Relocation](https://docs.rs/thread_aware/latest/thread_aware/#theory-of-operation) notifies the provider on its destination thread.
The provider decides whether its clones share state.
Transport isolation controls whether a thread gets a new handler or shares an existing handler.
Tokio uses shared pipelines, so its configured connection-pool slots are shared by the client.
A client built on or relocated to an Arty worker uses isolated pipelines with that worker's set of
configured connection-pool slots. Connections from one Arty worker's pools are not available to
another worker's pools. An ordinary client clone continues to use its existing worker partition.

Fetch exposes TCP socket settings through the Tokio builder. The bundled Arty transport uses default
socket settings. A caller must account for that configuration boundary when moving a client between
the runtimes.

Memory selection does not change response buffer limits, timeouts, cancellation, or connection management.
