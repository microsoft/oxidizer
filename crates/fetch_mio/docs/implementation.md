# `fetch_mio` implementation

This guide explains how `fetch_mio` implements the behavior in [design.md](design.md).

## Implementation terms

The design document defines the connector, dial attempt, registration, transport stream, and readiness. This guide adds these implementation terms:

- A resolver produces socket addresses for a host and port.
- A dialer creates a connection future for one socket address.
- An attempt slot stores one active dial future.
- A connection future advances one nonblocking TCP connection.
- A stream core implements the common readiness retry loop.
- `RegisteredIo` adapts one registered Mio source to stream operations.
- A connection phase identifies the stage at which one dial attempt failed.

## Module layout

The crate contains these production modules:

- `connector.rs` resolves names, races connection attempts, applies socket options, and creates streams.
- `stream.rs` adapts a registered Mio TCP socket to Hyper I/O.
- `error.rs` classifies connection failures for Fetch.
- `lib.rs` declares the modules and exports `MioConnector`, `MioConnectorOptions`, and `MioStream`.

The connector implements the `layered::Service<BaseUri>` shape required by `fetch_hyper::Connect`.

## Connector state

`MioConnector` stores cloned values for:

- `MioContext`, which selects the Arty worker and registers sockets.
- `Scheduler`, which runs blocking name resolution.
- `Clock`, which times Happy Eyeballs launches.
- `MioConnectorOptions`, which contains socket configuration.

Cloning a connector duplicates these handles but does not change the connector's worker assignment.

The connector is created for one worker. A client can clone it for Hyper service use, but the connector intentionally does not support thread-aware relocation.

## Service execution

`Service::execute` receives a `BaseUri` and performs these steps:

1. Validate the URI scheme.
2. Obtain the effective port.
3. Resolve the host and port.
4. Race dial attempts for the resolved addresses.
5. Return the first successful `MioStream`.

Only `http` and `https` pass validation.

An unsupported scheme returns an `HttpError` before any name resolution or socket creation. The error uses the `scheme_not_allowed` label and `RecoveryInfo::never()`.

## Generic connection boundaries

The connector uses two private traits:

```rust
trait Resolver {
    fn resolve(...) -> impl Future<Output = Result<Vec<SocketAddr>>>;
}

trait Dialer {
    fn connect(...) -> impl Future<
        Output = Result<Stream, AttemptFailure>
    >;
}
```

`Resolver` creates address lists. `Dialer` creates one unpinned connection future.

Production code uses `SystemResolver` and `MioDialer`. These traits are not public injection points. Tests use scripted implementations to control resolution, timing, completion, and failure.

The traits let tests verify the connection state machine without performing DNS or opening native sockets.

## System name resolution

`SystemResolver` clones the Arty scheduler and calls `spawn_blocking`.

The blocking closure performs:

```rust
(host.as_str(), port).to_socket_addrs()
```

It collects the results into a vector, rejects an empty list with `AddrNotAvailable`, and passes nonempty results through address ordering.

A scheduler or blocking-task failure maps to the `runtime` label with unavailable recovery behavior. An error from system resolution maps to the `dns` label with recovery derived from the I/O error kind.

## Address ordering

`order_addresses` first deduplicates the resolver output with a first-seen linear scan.

It then examines the first remaining address:

- The first address's family becomes preferred.
- A separate iterator reads IPv4 addresses.
- Another iterator reads IPv6 addresses.
- The output alternates preferred and other-family addresses.
- Exhausted families contribute no entry.
- Addresses within each family remain in resolver order.

The linear deduplication is acceptable for the small address lists typically returned by the system resolver.

## Happy Eyeballs state machine

`race_connections` receives the resolved address vector and stores:

- One slot for every address.
- One indexed failure slot for every address.
- The index of the next address to start.
- A delay future with a `300` millisecond duration.

The first address starts immediately.

When addresses remain to launch, the race polls two readiness sources:

- The next completed active attempt.
- The delay future.

The attempt set is checked before the delay in each poll. If an active attempt completes with failure, its failure is stored and the next address starts immediately. The delay is then reset.

If the delay completes first, the next address starts and the delay is reset. Multiple addresses can therefore be active.

When every address has started, the race waits only for active attempts.

The first successful result returns its stream immediately. Dropping the connection-race future drops every active attempt slot.

The `Attempts` structure stores futures in resolver-order slots. `poll_next` scans those slots in index order and returns the first ready result. One scan can wake multiple futures through their pollers, but it returns only one completed future to the state machine.

## Delay policy

`HAPPY_EYEBALLS_DELAY` is `300` milliseconds.

This initial value gives a slow or unavailable address family a short opportunity to fail or complete. It also bounds the additional wait before another address begins.

Changing the value changes endpoint latency and the amount of parallel connection work. The value should therefore change only with measured endpoint-latency evidence.

## Connection failures

Each active address stores its own `AttemptFailure`, which contains:

- The socket address.
- The connection phase.
- The original `io::Error`.

The phases are:

- `Connect`: native socket connection or completion check.
- `Registration`: Mio registration.
- `SocketOption`: buffer or `TCP_NODELAY` configuration.

Failures are inserted by the address's resolver-order index. After all attempts fail, the connector flattens the indexed failure vector and constructs an aggregate.

The aggregate display identifies:

- The number of attempts.
- The last failed attempt in the ordered failure vector.

Because the vector is indexed by address, this "last" failure is the highest-index address that was attempted, not necessarily the last failure observed in wall-clock order.

Recovery classification uses that final attempt's I/O error kind. The label uses:

- `connect` for a native connection failure.
- `connect.registration` for registration failure.
- `connect.socket_option` for option failure.

If no attempt produced a result, the connector reports an unavailable `runtime` error.

## Dial future ownership

`MioConnectFuture` has three ownership states:

```text
Start(MioContext)
  -> Connecting(Registered<TcpStream>)
  -> Done
```

### Start

On the first poll, the future:

1. Replaces its start state with `Done`.
2. Creates `mio::TcpStream`.
3. Applies receive and send buffer requests.
4. Registers the stream for read and write interest.
5. Stores the registration in `Connecting`.

Any immediate failure returns an `AttemptFailure` with the phase that produced it.

### Connecting

A connecting future waits for write readiness. For each wake, it calls:

1. `take_error`.
2. `peer_addr`.

This loop distinguishes retryable interruption, pending connection state, and terminal failure.

A `take_error` or `peer_addr` value with `Interrupted` retries immediately. `WouldBlock`, `NotConnected`, `EINPROGRESS`, and `WSAEINPROGRESS` wait for another write-readiness event.

Other errors complete the attempt as a connection failure.

A closed Mio registration becomes `BrokenPipe`.

### Done

After connection completion, the future applies `TCP_NODELAY` when requested. It then moves the registration into `MioStream` and returns success.

A completed future cannot be meaningfully polled again. A later poll returns a diagnostic `AttemptFailure` that identifies the address and records that the completed dial future was reused.

## Connect readiness loop

Connection establishment does not assume that one readiness signal means one completed connection.

`poll_complete_connect` can perform several native checks for one task poll:

1. Poll write readiness.
2. Inspect `take_error`.
3. Inspect `peer_addr`.
4. Wait again if the connection remains pending.

If `take_error` returns an error:

- `Interrupted` retries the check.
- A connect-pending error waits for readiness.
- Any other error fails the attempt.

If `take_error` returns no error, `peer_addr` provides the completion check. Its result uses the same retry and pending classification.

On Unix, platform-in-progress detection compares the raw error with `EINPROGRESS`. On Windows, it compares the raw error with `WSAEINPROGRESS`.

## Socket option application

Receive and send buffer sizes are applied through `socket2::SockRef` before registration. This keeps native socket setup close to socket creation.

The public values use `u32`. The connector converts them to `usize` because repository target requirements support pointer widths that can represent that range.

`TCP_NODELAY` is applied after the connection completes. The option therefore uses the connected stream rather than a stream that is still in progress.

A socket-option error becomes an attempt failure with the `SocketOption` phase.

## Hyper stream adapter

`MioStream` stores one `StreamCore<RegisteredIo>`.

`RegisteredIo` owns `Registered<TcpStream>` and implements a private `StreamIo` trait. That trait defines:

- Read.
- Write.
- Vectored write.
- Write shutdown.
- Read readiness polling.
- Write readiness polling.

The generic `StreamCore<I>` contains the readiness retry logic. It is private and exists to let unit tests script endpoint behavior without a public abstraction.

## Read path

Hyper provides a `ReadBufCursor`.

`StreamCore::poll_read` immediately succeeds when the cursor has no remaining capacity. Otherwise, it calls the endpoint read operation.

Hyper's output region is uninitialized memory, but `std::io::Read` requires an initialized `&mut [u8]`. The adapter therefore initializes the entire unfilled region with zero before it creates the standard slice.

The standard read returns a byte count. The adapter advances Hyper's cursor by exactly that reported length.

The safety contract has two parts:

- Every byte in the slice passed to `Read` is initialized.
- Only the useful prefix reported by `Read` becomes initialized data visible to Hyper.

A zero-length read indicates EOF and leaves the cursor unchanged.

On `WouldBlock`, the stream polls read readiness. A ready readiness result retries the native read. `Pending` returns to Hyper. A terminal I/O error returns directly.

## Write path

`StreamCore::poll_write` calls the endpoint write operation immediately.

A partial or zero-length successful write returns unchanged. Hyper can interpret the byte count and call the stream again.

On `WouldBlock`, the stream polls write readiness, then retries. Spurious readiness can lead to another immediate `WouldBlock` and another wait.

Vectored writes use the same loop through a closure around `write_vectored`.

`MioStream` reports vectored-write support to Hyper by returning `true` from `is_write_vectored`.

Flush returns ready success. Raw TCP writes go directly to the socket and this adapter owns no buffered user-space output.

Shutdown calls `TcpStream::shutdown(Shutdown::Write)`.

## Registration closure mapping

Every stream operation first accesses the registered source.

If driver shutdown closed the registration, `arty_mio` returns `RegistrationClosed`. `fetch_mio` converts that value to an `io::Error` with `BrokenPipe`.

The original `RegistrationClosed` value remains the source of that I/O error.

This mapping applies consistently to:

- Read.
- Write.
- Vectored write.
- Shutdown.
- Readiness polling.
- Connection completion checks.

## Error representation

`AttemptPhase` classifies where an attempt failed. `AttemptFailure` preserves the phase, address, and original I/O error.

`ConnectFailures` aggregates completed attempt failures. Its error source points to the final failure in resolver order.

`io_error` combines an `io::Error`, its derived `RecoveryInfo`, and a label.

`unavailable` combines an error with an unavailable recovery classification.

`connect_failures` derives:

- Recovery from the final attempt's `io::ErrorKind`.
- `connect` for connection phases.
- Compound `connect.registration` or `connect.socket_option` labels for those phases.

This preserves the error chain needed by Fetch's recovery and diagnostic code.

## Arty Fetch integration

`fetch::arty::ArtyDeps` carries:

- A request clock.
- An Arty task scheduler.
- An Arty I/O handle.
- A global body-memory pool.

`HttpClient::builder_arty` passes these dependencies into Fetch's custom transport builder with `Isolation::Isolated`. Fetch can therefore materialize one handler for each worker and configured pool slot.

The Arty handler factory:

1. Obtains `MioContext` from the worker's Arty I/O handle.
2. Creates `MioConnector` with default `MioConnectorOptions`.
3. Creates `anyspawn::Spawner::new_arty`.
4. Builds the shared `fetch_hyper::HyperTransportBuilder`.
5. Attaches the TLS backend, body builder, pool index, and meter.

The shared transport layer adds:

- TLS selection and certificate validation.
- Hyper HTTP/1.1 and HTTP/2.
- Connection pooling.
- Connection metrics.
- Connect timeout behavior.
- Request-filter policy.
- Response body allocation.

The Fetch `arty` feature enables `anyspawn`, `arty`, `arty_mio`, `fetch_hyper`, and `fetch_mio`. It does not choose between rustls and native TLS.

## Performance boundaries

The connector allocates one attempt slot and one failure slot per resolved address. DNS normally supplies small lists, so indexed storage keeps cancellation and result handling direct.

The stream polls `Registered<TcpStream>` directly. It does not box readiness futures and does not copy data through a transport buffer.

`fetch_hyper` owns HTTP and TLS buffers outside this crate.

Connection benchmarks cover:

- One address.
- A successful first address among multiple addresses.
- A delayed second launch.
- Fast failure followed by success.
- All attempts failing.

Stream benchmarks cover direct reads, direct writes, flush, and readiness polling.

## Testing

Public tests cover:

- Rejection of unsupported schemes.
- Connector creation on an Arty worker.
- Blocking name-resolution execution.
- Arty-bound behavior.
- Native TLS requests through Hyper.
- Rustls requests through Hyper.
- Public auto-trait contracts.

The in-process TLS server proves that `MioStream` reaches the shared Hyper TLS layer.

Unit tests cover:

- Address deduplication and family ordering.
- Platform-specific pending-connect detection.
- Happy Eyeballs delay behavior.
- Fast-failure fallback.
- Cancellation and active-future cleanup.
- Final error labels and recovery behavior.
- Read and write readiness loops.
- Spurious readiness.
- Waker replacement.
- EOF and partial writes.
- Vectored writes.
- Immediate flush.
- Socket shutdown.

`fetch_hyper` owns separate tests for its broader HTTP, TLS, protocol-selection, and pooling behavior.
