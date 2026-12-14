# `fetch_mio` design

`fetch_mio` supplies the TCP transport layer that connects the Fetch stack to
the Arty runtime via `arty_mio`. Given an endpoint URI, it validates the
scheme, resolves hostnames without stalling Arty's async workers, establishes
nonblocking TCP connections by starting resolved-address attempts at staggered
intervals (Happy Eyeballs), and adapts the resulting socket into a
Hyper-compatible async stream (`MioStream`).

## Concepts

- **Connector (`MioConnector`)**: A cloneable `Service<BaseUri>` that opens raw
  TCP streams for HTTP and HTTPS endpoints.
- **Address attempt**: A single nonblocking connection attempt targeting one
  resolved `SocketAddr`.
- **Address family**: IPv4 or IPv6.
- **Happy Eyeballs**: Staggered parallel dialing across interleaved address
  families so a slow or black-holed address does not stall connection
  establishment.

## Worker placement and cloning

`MioConnector` is `Clone` to satisfy Hyper's service model and retains a clone
of its `MioContext`. Callers should construct and invoke a connector on its
intended Arty worker: new socket registrations prefer the calling worker's
driver when the context finds one. Registration falls back to the retained
attachment only when the calling thread has no matching driver in the context.

`MioConnector` deliberately does not implement `ThreadAware`; this omission
reflects a worker-scoped usage model rather than enforced thread affinity.
Callers remain responsible for keeping connector usage on the intended worker.
Cloning a connector preserves that retained context. It neither retargets the
clone nor moves existing registrations. Once connected, a `MioStream` stays
bound to the registration selected during its connection for its entire
lifetime.

## Scheme validation and TLS boundary

`MioConnector` accepts only `http` and `https` endpoint URIs and rejects all
other schemes immediately—before performing DNS resolution or creating a
socket—with a non-recoverable error (`scheme_not_allowed`).

For both `http` and `https` endpoints, `MioConnector` always returns a raw,
unencrypted TCP `MioStream`. Negotiating TLS over an `https` stream is strictly
the responsibility of the layer above `fetch_mio` (such as `fetch_hyper`).

## Address resolution, Happy Eyeballs, and error reporting

The connector sends a numeric IPv4 or IPv6 endpoint directly to its exact
`SocketAddr`. For hostnames, it resolves the endpoint host off Arty's async
workers, deduplicates resolved addresses in first-seen order, and interleaves
IPv4 and IPv6 addresses. Whichever address family appears first in the resolver
output takes precedence, while relative order within each family is preserved.

Connections with multiple resolved addresses follow Happy Eyeballs:

- The connector launches the first address immediately. A single resolved
  address starts without the parallel race or a stagger timer.
- While earlier attempts remain in flight, it starts the next address either
  immediately after the connector observes an active attempt fail or once a
  short stagger delay elapses.
- The connector returns the first successful stream it observes. It polls active
  futures in attempt order, so this is not a guarantee of wall-clock handshake
  completion order. Before returning, the race drops its remaining dial
  futures. This local drop does not guarantee when the peer observes
  cancellation.

If every address fails, the connector returns a single aggregate `HttpError`.
Internally, the aggregate retains every attempt failure for diagnostics, while
selecting the *last indexed failure in the reordered attempt list* as the
representative cause. Because selection is keyed to attempt order rather than
raw resolver order or wall-clock completion order, the reported failure stays
deterministic even when concurrent attempts fail in different orders.
`Error::source()` exposes that representative failure and its underlying cause,
rather than separate source chains for every operating-system error.

## Socket options

Through `MioConnectorOptions`, callers can configure receive buffer size, send
buffer size, and `TCP_NODELAY` (controlling whether Nagle's algorithm coalesces
small writes). Every option defaults to unset, leaving socket behavior to the
operating system's TCP defaults unless explicitly requested.

## Stream contract

`MioStream` implements Hyper's asynchronous `Read`, `Write` (including vectored
writes), and `Connection` contracts:

- Partial reads and writes are normal; `poll_flush` completes immediately
  because `MioStream` performs no user-space output buffering; `poll_shutdown`
  shuts down the TCP write half.
- Read and write readiness remain independent and hint-based, so a readiness
  notification is only a hint: if a read or write still returns `WouldBlock`,
  the stream waits for readiness in that direction again.
- Any operation that must consult a registration closed by driver shutdown
  returns `io::ErrorKind::BrokenPipe` with `RegistrationClosed` as its source.
  `poll_flush` and reads with no available buffer space do not consult the
  registration, so they can complete successfully without detecting a closed
  driver registration.

## Layer boundaries

`fetch_mio` owns scheme validation, blocking DNS offloading, address ordering
and Happy Eyeballs dialing, TCP socket creation and options, `arty_mio`
registration, and the Hyper TCP stream adapter. `fetch_hyper` owns TLS, HTTP
framing, connection pooling, and retry/connection policy above this layer.
`fetch_mio` intentionally excludes proxy routing, DNS caching, TLS, HTTP
parsing, and connection pooling.

## Design tenets

- **Keep blocking DNS off async workers**: offload name resolution so slow
  lookups never stall Arty's event loop.
- **Avoid head-of-line stalls across addresses**: interleave address families
  and stagger parallel attempts with Happy Eyeballs.
- **React promptly to failures**: launch the next address immediately when an
  active attempt failure is observed rather than waiting out the stagger timer.
- **Cancel losing attempts deterministically**: drop every remaining dial
  future before returning the successful stream so no local dial futures
  linger.
- **Preserve native errors for recovery classification**: propagate underlying
  I/O and registration causes so higher layers can apply their retry policies.
- **Keep raw TCP separate from TLS**: return an unencrypted TCP stream and
  leave TLS negotiation to the layer above.
