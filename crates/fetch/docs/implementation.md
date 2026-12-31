# HTTP client memory implementation

## Allocator flow

`CustomDeps` and the internal `Transport` store `BufferAllocator`. This keeps the allocator concrete
at the dependency boundary and avoids adding allocator type parameters throughout the client and
transport types.

`create_body_builder` clones the selected allocator into each `HttpBodyBuilder`. The client uses those
builders for request bodies and pipeline services. Each transport factory receives a builder
through `CustomContext`, so client and transport construction use the same allocator choice.

The Tokio constructor copies `TokioDeps::allocator` into `CustomDeps`. Its handler passes the
context's body builder to `HyperTransportBuilder`. The standalone Hyper builder still requires a
caller-owned body builder.

Fake constructors copy `FakeDeps::allocator`. Their test-only default uses
`BufferAllocator::global()`.

## Arty transport construction

The Arty constructor copies `ArtyDeps::allocator` into `CustomDeps`. It passes `Scheduler` and `Io`
through `ArtyExtras` to the transport factory. The factory creates the Hyper transport over
`arty_mio` and `fetch_mio`. It requires neither `fetch`'s `tokio` feature, a running Tokio runtime,
nor Arty's Tokio compatibility runtime. Shared transport or TLS dependencies can still include
Tokio crates.

The factory uses `Isolation::Isolated`. Thread-aware relocation moves the scheduler and I/O
dependencies to another active worker in the same Arty runtime. The destination reuses its cached
transport partition when one exists. If the destination has no cached partition, its worker
materializes the pipeline and creates one Hyper transport for each configured pool slot. This
design gives each worker local services and prevents workers from sharing transports or
connections.

An ordinary clone does not relocate. It keeps the client's existing worker partition and transports.

## Relocation and reservations

The isolated transport path relocates its stored thread-aware dependencies before it creates a
handler on a new thread. The shared transport path keeps its shared handler while the client's own
body builder follows client relocation.

Callers needing direct buffer allocation can borrow the client's `HttpBodyBuilder` via
`AsRef<HttpBodyBuilder>` and access its `BufferAllocator`.
