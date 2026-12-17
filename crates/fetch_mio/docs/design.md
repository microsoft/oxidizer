# `fetch_mio` design

`fetch_mio` lets the Fetch stack open nonblocking TCP connections through the Arty Mio runtime and expose them as Hyper asynchronous streams.

## Concepts

- **Connector**: A cloneable service that turns an endpoint URI into a raw TCP
  stream.
- **Address attempt**: One connection attempt to one resolved socket address.
- **Address family**: IPv4 or IPv6.
- **Happy Eyeballs**: Parallel connection attempts that start at staggered
  intervals across address families.
- **Registration**: The association between a socket and an Arty Mio worker's event driver.

## Purpose

Name resolution can block, and one unreachable address can delay a connection
even when another address works. `fetch_mio` moves name resolution off Arty's
asynchronous workers and races suitable addresses so the caller can use the
first successful TCP connection. It also connects that socket to Arty readiness
events and adapts it to Hyper's I/O traits.

The crate owns raw TCP setup. A higher layer owns TLS negotiation, HTTP
framing, pooling, and request retry policy.

## Scheme validation and TLS boundary

`MioConnector` accepts only `http` and `https` URIs. It rejects another scheme
before name resolution or socket creation and marks the failure as
non-recoverable.

An accepted `https` URI still produces an unencrypted `MioStream`. The caller
must add TLS in a higher transport layer, such as `fetch_hyper`, before sending
HTTP data that requires it.

## Worker placement and cloning

`MioConnector` retains a `ContextHandle<MioContext>`, scheduler, and clock
bound to a worker. New connections register with that retained driver.

`MioConnector` is cloneable for Hyper's service model. A clone preserves the
current worker attachment without moving existing sockets. `MioConnector`
implements `ThreadAware`, so relocating it to another worker in the same
runtime updates its context, scheduler, and clock for subsequent connections.
Relocation lazily initializes the destination worker's Mio driver if needed.
It does not move existing `MioStream` registrations.

`MioStream` does not implement `ThreadAware`. A connected stream stays with its
registration for its full lifetime.

## Address resolution and Happy Eyeballs

The connector dials numeric IPv4 and IPv6 literals directly. It resolves a host
name through Arty's blocking pool, removes duplicate addresses, and alternates
the available address families. The family that appears first in resolver
output leads, while order inside each family remains stable.

For multiple addresses, the connector starts the first attempt immediately.
It starts another attempt when the stagger delay expires or when it observes an
active attempt fail. One address uses a direct dial without race state.

The connector returns the first success it observes while polling attempts in
attempt order. This is not a guarantee of wall-clock handshake completion
order. It drops all remaining local dial futures before returning the stream;
the peer does not have a specified deadline for observing that cancellation.

If every attempt fails, one aggregate error reports all attempt failures while
selecting the last failure in attempt order as its source and recovery
classification.

## Socket options

`MioConnectorOptions` supplies receive buffer size, send buffer size, and
`TCP_NODELAY`. Each option is unset by default. An unset option leaves the
operating system's TCP default unchanged.

## Stream contract

`MioStream` implements Hyper's asynchronous read, write, vectored write, and
connection traits. Partial reads and writes are normal. Flush completes
immediately because raw TCP writes have no user-space output buffer. Shutdown
closes the TCP write half.

Readiness is a hint. Read and write readiness are tracked independently, and
the stream retries a `WouldBlock` operation after readiness for that direction.
An operation that borrows a closed registration returns `BrokenPipe` and retains
the `RegistrationClosed` cause. A readiness wait that finds a closed
registration returns `BrokenPipe` and retains `ReadinessError`, whose source is
`RegistrationClosed`. Flush and a read with no destination capacity do not
consult registration state, so they can still complete after driver shutdown.

## Using the connector

1. Obtain a `ContextHandle<MioContext>`, scheduler, and clock on the intended Arty worker.
2. Construct `MioConnector` with those values and the desired socket options.
3. Pass the endpoint `BaseUri` to the connector service.
4. Use the returned `MioStream` as Hyper's raw connection, or add TLS above it.
5. Use the stream until the caller drops it or shuts down its write half.

Dropping a connect future stops the caller from waiting and prevents later dialing.
It does not cancel a blocking lookup that Arty has already started.
