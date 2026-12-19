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
  `arty_mio` event driver. Moving the connector within the runtime affects new
  connections only. Existing socket registrations stay with their original
  worker's Mio driver. See [worker-bound construction and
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

`fetch_mio` can connect to both DNS names and IP addresses.
Any necessary DNS resolution is performed by `fetch_mio`.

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

When an `arty_mio` event driver shuts down before an operation can use its
registration, the connector reports `io::ErrorKind::BrokenPipe`. Callers can
rely on that error kind. The concrete wrapped source type is not part of the
public error contract.
