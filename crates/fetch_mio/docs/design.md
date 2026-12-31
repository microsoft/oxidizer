# `fetch_mio` design

`fetch_mio` lets the Fetch stack open nonblocking TCP connections on the Arty
runtime through `arty_mio`, which is an I/O subsystem implementation for Arty
using the Mio I/O API. These connections are exposed as Hyper asynchronous streams.

## Concepts

- **Connector**: A cloneable service that turns an endpoint URI into a raw TCP
  stream compatible with Hyper I/O traits.
- **Address attempt**: One connection attempt to one resolved socket address.
- **Address family**: IPv4 or IPv6.
- **Happy Eyeballs**: Concurrent connection attempts to different IP addresses
  and across address families, with the first successful connection the
  connector observes winning.
- **Arty**: The asynchronous runtime that executes Fetch stack work.
- **`arty_mio`**: An I/O subsystem implementation for Arty that uses the Mio
  I/O API.
- **Mio**: The readiness-based I/O API that `arty_mio` uses for socket
  registration and notifications.
- **Registration**: The association between a socket and an Arty worker's
  `arty_mio` event driver. Relocating the connector with
  `ThreadAware::relocate` binds future connections to the destination worker's
  driver. Existing socket registrations stay with their original worker's Mio
  driver. See [worker-bound construction and
  testability](implementation.md#worker-bound-construction-and-testability)
  for the mechanics.

## Purpose

This library provides a multiplatform TCP I/O capability for `fetch`. Its goal is
reasonable performance and maximum platform compatibility.

Other TCP APIs may exist that provide platform-specific higher-efficiency TCP I/O.

This library owns raw TCP connectivity. Higher layers in `fetch` own TLS,
HTTP framing, pooling, request retry policy and other concerns.

## Private API

This is a private API only intended to be used by `fetch`. Usage in any other
scenario is not supported. This API is permanently unstable (`0.x`).

## DNS

`fetch_mio` can connect to both Domain Name System (DNS) names and IP addresses.
Any necessary DNS resolution is performed by `fetch_mio`.

For host names that resolve to multiple addresses, `fetch_mio` staggers
connection attempts so it can try a later address while an earlier attempt is
still pending. See [Staggered Happy Eyeballs loop and immediate
cancellation](implementation.md#staggered-happy-eyeballs-loop-and-immediate-cancellation)
for the pacing rules.

The blocking name resolution and Layer-4 TCP Happy Eyeballs subset in `fetch_mio`
reflect the current TCP-only connector boundary. Whether DNS resolution and full
multi-protocol connection racing move above raw TCP is an open `fetch` 1.0
stabilization question. See [Connection orchestration and transport-layer
boundaries](../../fetch/docs/stabilization.md#9-connection-orchestration-and-transport-layer-boundaries).

## Scheme validation

`MioConnector` accepts only `http` and `https` URIs. It rejects another scheme
before name resolution or socket creation and marks the failure as non-recoverable.

## Socket options

`MioConnectorOptions` supplies optional receive and send buffer sizes. Each
buffer size is unset by default. An unset buffer size leaves the operating
system's TCP default unchanged.

`MioConnector` always enables `TCP_NODELAY` on outbound connections. There is no
configuration option to disable `TCP_NODELAY` as that would almost certainly be
a mistake - this option should always be enabled for TCP connections. HTTP
clients frequently write small request headers and frames. Nagle's algorithm
can then interact with the peer's delayed acknowledgements and add tens of
milliseconds of latency. The connector therefore favors low-latency request
dispatch over Nagle coalescing.

## Closed event driver

A direct `MioStream` operation that encounters a closed registration reports
`io::ErrorKind::BrokenPipe`. During connection establishment, encountering an
existing registration that has closed records a `BrokenPipe` attempt cause.
Shutdown that prevents initial registration instead produces a registration
error. For connection establishment, the connector exposes the representative
attempt's `registration` label and non-recoverable recovery when it selects a
registration failure as the representative; the public `HttpError` does not
guarantee a nested `BrokenPipe` `io::Error` in that case.
