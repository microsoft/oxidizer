# HTTP client design

## Memory selection

An allocator supplies buffers for HTTP body data. Callers select an allocator through
`custom::CustomDeps::allocator`, `tokio::TokioDeps::allocator`, or `arty::ArtyDeps::allocator`.
Each field accepts `bytesbuf::alloc::BufferAllocator`, which defaults to `BufferAllocator::global()`
or wraps any `alloc::alloc::Allocator`.

The client and custom transport factories use the selected allocator to build request bodies.
Transports can also process request bodies that own storage from another allocator. The bundled
Hyper transport requires the caller to supply a body builder.

Allocator selection does not change response buffer limits, timeouts, cancellation, or connection
management.

## Production and convenience setup

Production Tokio clients use `TokioDeps::new` (or `TokioDeps::new_in`) with
`HttpClient::builder_tokio`. Production Arty clients use `ArtyDeps::from_context` (or
`ArtyDeps::from_context_in`) with `HttpClient::builder_arty`.

Arty takes its clock, scheduler, and I/O service from the task context. The application supplies
telemetry and an optional custom allocator. This integration runs directly on Arty and does not
require `fetch`'s `tokio` feature, a running Tokio runtime, or Arty's Tokio compatibility runtime.
Shared transport or TLS dependencies can still include Tokio crates, including for the native-TLS
adapter.

`TokioDeps::default`, `TokioDeps::with_clock`, and `HttpClient::new_tokio` are convenience APIs for
examples and demos. They use `BufferAllocator::global()` and default telemetry/clock resources.

`HttpClient::new_arty(&context)` is the equivalent Arty convenience path.
`From<&Context> for ArtyDeps` uses `BufferAllocator::global()` and `Sink::noop()` for
the demo client's Fetch and Hyper telemetry. If that client initializes Mio first, the no-op sink
also becomes the Mio driver sink for the whole Arty runtime. Later clients cannot replace the
selected driver sink.
`HttpClient::new_arty(deps)` keeps the allocator and telemetry sink in an existing `ArtyDeps`.

Fake clients follow the same allocator-selection model. `FakeDeps::new` accepts an allocator.
`FakeDeps::default` and `FakeDeps::with_clock` use `BufferAllocator::global()`.

## Cloning and thread relocation

Cloning client dependencies also clones the `BufferAllocator` handle.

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
