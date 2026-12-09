# `fetch_mio` design

`fetch_mio` provides the TCP transport that the Fetch stack uses on Arty. It
resolves endpoint names, connects nonblocking sockets, and returns streams that
Hyper can use.

## Terms

A connector opens a transport stream for one endpoint. An address attempt is
one connection attempt to one resolved address. An address family is IPv4 or
IPv6. Happy Eyeballs means trying another address while an earlier attempt is
still pending.

## Worker use

Construct and use a connector on its intended Arty worker. Cloning a connector
retains its context, but registration prefers a driver on the calling worker.
Existing streams keep the registration selected when they connected.

The connector does not implement `ThreadAware`. That absence does not enforce
thread affinity. The caller must use the connector on its intended worker.

## Supported endpoints

The connector accepts endpoint addresses with the `http` and `https` schemes.
It rejects other schemes before it resolves the host or creates a socket.

A direct caller always receives a raw TCP stream. For an `https` endpoint, the
stream is not already secured by TLS. The layer above `fetch_mio` must add TLS.

## Address fallback

The connector resolves the host, removes duplicate addresses, and interleaves
IPv4 and IPv6 addresses. The first resolved address family receives the first
attempt. Attempts preserve the reordered position assigned before connection
starts.

The connector uses Happy Eyeballs to avoid waiting only on the first address.
It starts the next address after a prompt failure or a delay while earlier
work is still pending.

The first successful stream wins. The connector then drops the losing attempts.
This behavior cancels pending sockets and leaves no background dial that can
race with the returned stream.

When all attempts fail, the connector returns one aggregate `HttpError`. The
aggregate retains every attempt failure internally. Its representative failure
is the last indexed failure in the reordered attempt list. That failure can
differ from the last raw resolver result and from the last failure to complete.

`Error::source()` exposes the representative failure and that failure's source.
It does not expose a separate chain for every operating-system error.

## Socket options

Direct callers can request a receive buffer size, a send buffer size, and
`TCP_NODELAY`. `TCP_NODELAY` controls whether the Nagle algorithm delays small
writes.

Every option is unset by default. An unset option leaves the behavior to the
operating system and the default TCP configuration.

## Stream behavior

`MioStream` implements Hyper's asynchronous read and write contracts. It
supports partial reads and writes, vectored writes, and shutdown of the write
side. Flush completes because the stream has no user-space output buffer.

Read and write readiness remain independent. Readiness is a hint, so a later
operation can still return `WouldBlock`.

If an operation needs a registration that driver shutdown closed, the stream
returns `BrokenPipe`. The stream keeps its original registration until it is
dropped.

## Layer boundaries

`fetch_mio` owns DNS, address fallback, TCP creation, socket options, Mio
registration, and the Hyper TCP adapter. `fetch_hyper` owns TLS, HTTP, pooling,
and connection policy above this layer.

`fetch_mio` does not provide proxy support, DNS caching, TLS, HTTP parsing, or
connection pooling.

## Design tenets

- Move blocking name resolution away from Arty async workers.
- Try another address before a slow address decides the whole request.
- Start another attempt immediately after a relevant failure.
- Cancel all losing sockets when one address succeeds.
- Preserve native I/O errors for recovery classification.
- Keep the TLS boundary in the layer above the raw TCP connector.
