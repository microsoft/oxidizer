# `fetch_mio` implementation

This document explains how `fetch_mio` implements the behavior in
[design.md](design.md).
It covers resolution, connection racing, readiness-driven streams, and fetch
integration.

The design document defines connector, dial attempt, transport stream,
registration, and readiness.
This guide uses these additional implementation terms:

- A resolver produces socket addresses for a host and port.
- A dialer creates one connection future for a socket address.
- An attempt slot stores one active connection future.
- A connection future advances one nonblocking TCP dial.
- A stream core contains the readiness retry logic used by `MioStream`.
- An error label classifies an `HttpError` for policy and diagnostics.
- Recovery classification tells the fetch pipeline whether an error can be retried.

## Module layout

The crate has three production modules:

- `connector.rs` resolves names, races dial attempts, and creates streams.
- `stream.rs` adapts a registered Mio TCP socket to Hyper I/O.
- `error.rs` classifies connection failures for the fetch pipeline.

`lib.rs` declares the modules and exports `MioConnector`,
`MioConnectorOptions`, and `MioStream`.
The crate uses `fetch_hyper` only through its public connector and I/O
contracts.

## Connector inputs

`MioConnector` stores:

- `MioContext` for source registration on an Arty worker.
- `Scheduler` for blocking DNS work.
- `Clock` for the Happy Eyeballs delay.
- `MioConnectorOptions` for socket configuration.

These values are clones.
The connector can clone without changing its worker assignment.
The application creates a connector for each worker that needs one.

The connector implements `layered::Service<BaseUri>`.
That shape matches the `fetch_hyper::Connect` trait.
The service output is `Result<MioStream>`.

## Generic test boundaries

The production resolver and dialer implement private traits.
`Resolver::resolve` returns an address list.
`Dialer::connect` returns one unpinned connection future.

These traits exist only to test the connection state machine without DNS or a
real socket.
Public callers cannot replace the resolver or dialer.

The scripted implementations verify:

- Address ordering.
- Resolver arguments and results.
- Delay behavior.
- Fast-failure behavior.
- Cancellation cleanup.
- Final error classification.

## System name resolution

`SystemResolver` clones the Arty task scheduler.
It calls `spawn_blocking` with the host and port.
The blocking closure calls `ToSocketAddrs`.
It returns `AddrNotAvailable` when no address exists.

The scheduler error maps to the `runtime` label.
The resolver error maps to the `dns` label.

`order_addresses` removes duplicate `SocketAddr` values.
It identifies the first address family as preferred.
It then alternates the preferred family and the other family.
Extra addresses stay in resolver order within each family.

## Happy Eyeballs state machine

`race_connections` owns an address vector and an `Attempts` slot array.
It starts the first attempt immediately.
One slot exists for each address.

The loop has two states:

- All addresses started.
- Some addresses remain to start.

When all addresses started, it waits for the next completed attempt.
When some addresses remain, it polls active attempts and a clock delay.
A completed attempt reports a stream or stores a failure.
A delay expiry starts the next address.
A fast attempt failure also starts the next address.

Every new pair of starts resets the delay.
The delay value is 300 milliseconds.
That value gives an unavailable address family time to fail while keeping
latency bounded.

`Attempts::poll_next` scans active slots in address order.
It removes a completed future and returns its address index with the result.
Dropping the race future drops every active future.

The connector returns the first successful stream.
Failure values remain in an indexed vector.
The final error builder receives only completed failures.
It uses the last failure as the recovery and label source.

## Mio dial future

`MioConnectFuture` has these states:

```text
Start(MioContext)
  -> Connecting(Registered<TcpStream>)
  -> Done
```

The first poll creates a `mio::TcpStream`.
It applies receive and send buffer sizes through `socket2::SockRef`.
It then registers the stream for read and write readiness through
`arty_mio::MioContext`.

The future waits for write readiness.
For each wake, it asks the source for `take_error`.
It then asks `peer_addr` to confirm a completed connection.

The code treats these results as pending:

- `WouldBlock`.
- `NotConnected`.
- `EINPROGRESS` on Unix.
- `WSAEINPROGRESS` on Windows.

It retries `Interrupted`.
It reports any other error as a connection failure.

After connection completion, it applies `TCP_NODELAY`.
It moves the `Registered<TcpStream>` into `MioStream`.
The result is `Done`, so polling the future again returns a diagnostic
connection error.

## Socket options

The connector applies send and receive buffer values before it registers the
socket.
This sequence keeps the socket options close to socket creation and avoids
mixing them into the readiness loop.

`TCP_NODELAY` applies after connection establishment.
The socket must be valid before this option is accepted on supported
platforms.

`SocketOptions` contains `u32` byte counts.
The connector converts each value to `usize` through a direct `as` conversion.
Repository target requirements provide pointer widths that can represent this
range.

## Hyper stream adapter

`MioStream` stores one `StreamCore<RegisteredIo>`.
`RegisteredIo` calls methods on its `Registered<TcpStream>`.

The generic `StreamCore<I>` accepts a private `StreamIo` trait.
This trait provides:

- Read.
- Write.
- Vectored write.
- Write shutdown.
- Read readiness.
- Write readiness.

The generic core lets unit tests script `WouldBlock`, spurious readiness,
partial writes, EOF, and waiter replacement.
It does not create a public abstraction.

## Read path

The read method receives Hyper's `ReadBufCursor`.
The code returns immediately for a full cursor.
The standard `Read` trait requires initialized memory.
The adapter initializes the full unfilled region with zero before it creates a
byte slice for the standard library read call.

The safety requirement has two parts.
The adapter initializes every byte before it creates a `&mut [u8]`.
The returned length names the useful prefix.
The code advances the Hyper cursor by only that prefix.

On EOF, the socket returns zero and the cursor remains unchanged.
On `WouldBlock`, the stream polls read readiness.
A ready result retries the read.
A pending result returns `Pending`.
A closed registration becomes `BrokenPipe`.

## Write path

The write method calls the socket first.
It returns a partial or zero write unchanged.
On `WouldBlock`, it polls write readiness and retries.

Vectored writes wait for readiness and retry in the same way as single-buffer
writes.
Flush returns success because the stream has no user-space buffer.
Shutdown writes `Shutdown::Write` to the socket.

## Error mapping

`AttemptFailure` stores:

- The target socket address.
- The connection phase.
- The original `io::Error`.

`connect_failures` returns one `HttpError`.
Its label combines `connect` with the last phase when the phase is
registration or socket-option handling.
Its recovery classification comes from the last `io::ErrorKind`.

Direct DNS and runtime errors use `io_error` or `unavailable`.
The connector wraps `RegistrationClosed` as `BrokenPipe`.

This mapping preserves the error source chain for retry and diagnostic code in
the standard fetch pipeline.

## Integration with `fetch`

`fetch::arty::ArtyDeps` carries a scheduler, clock, Arty I/O handle, and memory
provider.
`fetch::HttpClient::builder_arty` passes them to the existing custom transport
builder.
It selects `Isolation::Isolated`, so the pipeline can materialize one handler
for each worker and configured pool slot.

The handler factory gets a `MioContext` assigned to the current Arty worker.
It creates `MioConnector` and `anyspawn::Spawner::new_arty`.
It then builds the shared `fetch_hyper::HyperTransportBuilder`.

The shared transport layer adds:

- TLS selection and certificate validation.
- Hyper HTTP/1.1 and HTTP/2 handling.
- Connection pooling and connection metrics.
- Connect timeout and request-filter policy.
- Response body allocation.

The `arty` Cargo feature enables `anyspawn`, `arty`, `arty_mio`, `fetch_hyper`,
and `fetch_mio`.
The caller also enables `rustls` or `native-tls`.
The Arty feature does not select a TLS backend.

## Performance boundaries

The connector allocates one slot per resolved address for active attempts.
It deduplicates addresses with a linear scan.
This fits the small address lists that system DNS normally returns.

The stream does not box readiness futures.
It polls `Registered` directly from the Hyper stream.
It writes and reads without copying through a transport buffer.
The Hyper transport owns protocol buffers outside this crate.

Connection benchmarks cover one address, immediate failure, delayed second
addresses, and all-failure paths.
Stream benchmarks cover direct registration reads, direct writes, flush, and
readiness polling.

## Testing strategy

Public tests verify:

- Unsupported-scheme behavior.
- Arty bound, relocated, and blocking task behavior.
- Native TLS requests through Hyper.
- Rustls requests through Hyper.
- Public auto-trait contracts.

Unit tests verify:

- Address ordering.
- Platform connect-pending detection.
- Happy Eyeballs timing and cancellation.
- Attempt failure labels.
- Read and write readiness loops.
- Spurious readiness.
- EOF and partial writes.
- Vectored writes and immediate flush.
- Waker replacement and cleanup.

The in-process TLS server proves that the raw Mio stream reaches the shared
Hyper TLS layer.
Tests for the `fetch_hyper` crate separately cover that transport's broader
protocol and pooling behavior.
