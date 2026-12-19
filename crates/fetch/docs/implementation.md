# HTTP client memory implementation

## Provider flow

`CustomDeps` and the internal `Transport` store `OpaqueMemory`. This keeps the provider concrete at
the dependency boundary and avoids adding provider type parameters throughout the client and
transport types.

`create_body_builder` clones the selected provider into each `HttpBodyBuilder`. The client uses those
builders for request bodies and pipeline services. Each transport factory receives a builder
through `CustomContext`, so client and transport construction use the same provider choice.

The Tokio constructor copies `TokioDeps::memory` into `CustomDeps`. Its handler passes the context's
body builder to `HyperTransportBuilder`. The standalone Hyper builder still requires a caller-owned
body builder.

Fake constructors copy `FakeDeps::memory`. Their test-only default clones the shared provider from
`HttpBodyBuilder::new_fake`.

## Arty transport construction

The Arty constructor copies `ArtyDeps::memory` into `CustomDeps`. It passes `Scheduler` and `Io`
through `ArtyExtras` to the transport factory. The factory creates the Hyper transport over
`arty_mio` and `fetch_mio`, without Tokio or Arty's Tokio compatibility runtime.

The factory uses `Isolation::Isolated`. Thread-aware relocation moves the scheduler and I/O
dependencies to each destination worker before that worker creates its transport. Each client built
or relocated on a worker gets one Hyper transport for each configured pool slot in that worker's
partition. This design gives each worker local services and prevents workers from sharing
transports or connections.

An ordinary clone does not relocate. It keeps the client's existing worker partition and transports.

## Relocation and reservations

Thread-aware derives include the memory fields. The isolated transport path relocates its stored
dependencies before it creates a handler on a new thread. The shared transport path keeps its
shared handler while the client's own body builder follows client relocation. `OpaqueMemory`
forwards cloning and relocation to the caller's provider.

`HttpClient::reserve` borrows the client's body builder directly. It does not create an owned
provider for each reservation. `HttpClient::memory` returns an independent owned provider for
callers that need to retain it across allocations.
