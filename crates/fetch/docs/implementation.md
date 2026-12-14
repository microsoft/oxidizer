# HTTP client memory implementation

`CustomDeps` and the internal `Transport` store `OpaqueMemory`.
`create_body_builder` clones that provider into each `HttpBodyBuilder`.
The client uses these builders for request bodies and pipeline services.
Each transport factory receives a builder through `CustomContext`.
This path keeps one provider choice across client and transport construction without adding provider type parameters.

The Tokio constructor copies `TokioDeps::memory` into `CustomDeps`.
Its handler passes the context's body builder to `HyperTransportBuilder`.
The standalone Hyper builder requires a caller-supplied body builder.
Production setup goes through `HttpClient::builder_tokio` with dependencies
from `TokioDeps::new`. `TokioDeps::default`, `TokioDeps::with_clock`, and
`HttpClient::new_tokio` only support short examples and demos and create their
own provider.

The Arty constructor copies `ArtyDeps::memory` into `CustomDeps`. It passes the `Scheduler` and
`Io` services through `ArtyExtras` to the transport factory. The factory builds the Arty Hyper
transport directly over `arty_mio` and `fetch_mio`. It does not use Tokio or Arty's Tokio
compatibility runtime.
The factory runs under `Isolation::Isolated`. Thread-aware relocation moves the scheduler and I/O
dependencies to each destination worker before that worker constructs its transport. A client
built on or relocated to a worker gets one Hyper transport for every configured pool slot in that
worker's partition; workers do not share those transports or their connections. An ordinary clone
retains the client's existing partition.

Production setup goes through `HttpClient::builder_arty` with dependencies from
`ArtyDeps::from_context`. That constructor takes the clock, scheduler, and I/O service from the Arty
task context while the application supplies the memory provider and telemetry sink.
`HttpClient::new_arty(&context)` only supports examples and demos: `From<&Context> for ArtyDeps`
creates an instance-local global pool and a no-op telemetry sink. Passing an existing `ArtyDeps` to
`HttpClient::new_arty` retains its caller-supplied memory provider and telemetry sink.

Fake constructors copy `FakeDeps::memory`. The test-only default clones the
shared provider from `HttpBodyBuilder::new_fake`.

Thread-aware derives include the memory fields.
The isolated transport path relocates its stored dependencies before it creates a handler on a new thread.
The shared transport path retains its shared handler while the client's own body builder follows client relocation.
`OpaqueMemory` forwards cloning and relocation to the caller's provider.

`HttpClient::reserve` borrows its stored body builder directly.
It does not acquire an owned provider for each reservation.
`HttpClient::memory` returns an independent owned provider for callers that need one.
Callers can retain that result across allocations.
