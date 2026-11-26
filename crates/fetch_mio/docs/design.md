# `fetch_mio` design

`fetch_mio` provides the TCP connection layer used by the Fetch client on the Arty runtime. It resolves endpoint names, opens nonblocking TCP sockets, and returns streams that Hyper can drive.

The [implementation guide](implementation.md) explains the resolver, connection-racing state machine, stream adapter, and error mapping.

## Terms

| Term | Meaning |
|---|---|
| Connector | A service that opens a transport stream for one endpoint. |
| Dial attempt | One attempt to connect to one resolved socket address. |
| Address family | The IP version of a socket address, either IPv4 or IPv6. |
| Name resolver | A component that converts a host and port into socket addresses. |
| Registration | The link between a Mio source and an Arty worker's driver. |
| Readiness | A hint that a native I/O operation can try again. |
| Transport stream | A stream that implements Hyper's asynchronous read and write contracts. |
| Arty blocking worker | A worker that runs blocking work on behalf of an Arty async worker. |
| Error label | A stable string that classifies an `HttpError` for policy and diagnostics. |
| Recovery classification | Metadata that tells Fetch policy whether and how an error can be retried. |

## Purpose and boundaries

`fetch_mio` occupies the TCP layer between Fetch and `fetch_hyper`:

```text
Fetch request pipeline
        |
        v
fetch_hyper
  TLS and HTTP
        |
        v
fetch_mio
  DNS and TCP
        |
        v
arty_mio
  worker-local readiness
```

`fetch_mio` owns:

- System name resolution.
- Address ordering.
- Parallel connection attempts.
- TCP socket creation.
- Socket options.
- Mio registration.
- Adaptation of raw TCP I/O to Hyper.

`arty_mio` owns worker-local registration and readiness.

`fetch_hyper` owns:

- TLS selection and setup.
- HTTP/1.1 and HTTP/2.
- Hyper execution.
- Connection pooling.
- Connection telemetry.

The Fetch pipeline above those crates owns request-level concerns such as timeouts, retry, breaker policy, hedging, decompression, metrics, and response memory selection.

## Public construction

A connector requires:

- An `arty_mio::MioContext` assigned to an Arty worker.
- An Arty `Scheduler`.
- A `tick::Clock`.
- `MioConnectorOptions`.

Create a `MioConnector` in a task on the worker associated with its `MioContext`. The connector is cloneable. Clones retain the same worker assignment.

`MioConnector` does not implement `ThreadAware`. Do not relocate a connector between workers. Create one connector for each worker that uses it.

Fetch's `HttpClient::new_arty` and `HttpClient::builder_arty` constructors create the worker-specific connector through the standard Arty transport factory. Direct callers can construct `MioConnector` when they need control over the connector itself.

## Connector options

`MioConnectorOptions` contains `SocketOptions` for every outbound connection.

The available requests are:

- Kernel receive-buffer size.
- Kernel send-buffer size.
- `TCP_NODELAY`, which controls whether the Nagle algorithm delays small writes.

Each socket option defaults to `None`. A `None` value leaves the transport and operating system to choose the behavior.

Receive and send buffer values are requests rather than guarantees. The operating system can accept, adjust, or reject them.

The Fetch Arty client constructors use default connector options. Direct connector construction can provide custom socket options.

## Supported endpoints

The connector accepts `http` and `https` endpoint schemes.

It rejects another scheme before name resolution or socket creation. The resulting `HttpError` uses the `scheme_not_allowed` label and a never-retry recovery classification.

The connector always opens a raw TCP stream. It does not select HTTP/1.1 or HTTP/2.

For HTTPS, `fetch_hyper` wraps the TCP stream in the configured TLS backend. `fetch_mio` does not perform TLS itself.

## Name resolution

The connector resolves names with `std::net::ToSocketAddrs`.

System name resolution can block. The connector runs it on the Arty blocking worker associated with its scheduler, not on an Arty async worker.

Resolution produces a list of unique `SocketAddr` values. Duplicate addresses are removed in first-seen order.

The address family of the first unique result becomes the preferred family. The connector alternates that family with the other family while preserving resolver order within each family.

Examples include:

```text
IPv6, IPv4, IPv6, IPv4
IPv4, IPv6, IPv4
```

Extra addresses from one family remain available after the other family is exhausted.

An empty result becomes a DNS error. A system resolver I/O error also becomes a DNS error. Failure to run or schedule the blocking task becomes a runtime error.

## Happy Eyeballs connection racing

The connector starts the first resolved address immediately.

It starts the next address when either condition occurs:

- An active attempt fails before the current delay expires.
- The fixed `300` millisecond delay expires while at least one attempt remains pending.

Every new launch resets the delay.

This policy gives the preferred address a brief opportunity to succeed while limiting the delay before trying another address family. A fast failure allows fallback without waiting for the full delay.

The first successful stream wins. When a stream wins, the connector drops all remaining attempts.

When no address succeeds, Fetch receives one aggregate `HttpError` that retains the individual attempt failures. Final error labeling and recovery classification come from the last failed address in resolver-order alignment, which is not necessarily the last failure to complete in time.

The connector creates no DNS cache, TCP connection cache, or idle connection pool. `fetch_hyper` owns connection reuse and pooling.

## Nonblocking connection establishment

Each dial attempt uses `mio::TcpStream::connect`.

The receive and send buffer requests are applied before Mio registration. The socket is then registered for both read and write readiness.

Connection completion waits for write readiness and checks:

1. `take_error`.
2. `peer_addr`.

`Interrupted` causes an immediate retry.

The following results keep the connection pending:

- `WouldBlock`.
- `NotConnected`.
- `EINPROGRESS` on Unix.
- `WSAEINPROGRESS` on Windows.

Another error completes the attempt with a failure.

After the peer address confirms that the connection completed, the connector applies `TCP_NODELAY` when configured. The resulting registration becomes a `MioStream`.

## Transport stream behavior

`MioStream` implements Hyper's `Read`, `Write`, and `Connection` contracts.

It contains no user-space I/O buffer. Each normal read or write calls the Mio source directly.

After `WouldBlock`, the stream waits for only the matching readiness direction and then retries the operation. Read and write readiness remain independent.

Readiness is a hint. The stream can receive another `WouldBlock` after a wake and wait again.

Additional stream behavior includes:

- Partial reads and writes are returned to Hyper without reinterpretation.
- EOF leaves the Hyper read buffer unchanged.
- Vectored writes are supported.
- Flush returns success because raw TCP writes have no user-space buffer.
- Shutdown closes the write side of the socket.
- `RegistrationClosed` becomes a `BrokenPipe` I/O error.

`MioStream` is `Send` and `Unpin`. It does not implement `ThreadAware`; its registration remains associated with the Arty worker that created it.

## Error behavior

The public transport error type is `http_extensions::HttpError`.

The connector uses these labels:

- `scheme_not_allowed`
- `dns`
- `runtime`
- `connect`
- `connect.registration`
- `connect.socket_option`

An aggregate connection error preserves the operating-system errors from the attempted addresses in its source chain. The displayed error identifies the last failed attempt after attempts are aligned with resolver order.

Recovery classification comes from the relevant I/O error kind. Blocking-task unavailability uses an unavailable recovery classification. The resulting metadata allows the existing Fetch recovery handlers to apply their policies consistently.

## Integration with Fetch

Fetch's `builder_arty` path materializes an isolated transport for each Arty worker and configured pool slot.

The handler factory:

1. Obtains a worker-bound `MioContext`.
2. Creates `MioConnector`.
3. Creates an Arty `anyspawn::Spawner`.
4. Builds the shared `fetch_hyper::HyperTransportBuilder`.

The connector therefore provides raw TCP connections while the shared Hyper transport provides TLS, HTTP, pooling, metrics, and request transport integration.

The Fetch `arty` feature enables the Arty, `arty_mio`, `fetch_mio`, `fetch_hyper`, and spawning dependencies. It does not select a TLS backend. The caller enables `rustls` or `native-tls`.

## Scope boundaries

`fetch_mio` does not provide:

- Proxy support.
- Public resolver injection for production use.
- DNS caching.
- Connection pooling.
- Unix domain sockets.
- Named pipes.
- TLS.
- HTTP parsing.
- HTTP/1.1 or HTTP/2 selection.

Higher layers own those concerns.

## Design principles

- Keep worker state in `arty_mio`.
- Keep TLS and HTTP in `fetch_hyper`.
- Keep request policy in Fetch's existing pipeline.
- Move blocking DNS away from Arty async workers.
- Race address families without discarding attempt evidence.
- Use direct source operations after readiness.
- Keep connector and stream registrations attached to one Arty worker.
- Preserve native I/O errors for Fetch recovery policy.
