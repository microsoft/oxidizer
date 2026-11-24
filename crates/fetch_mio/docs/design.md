# `fetch_mio` design

This document defines the visible behavior of `fetch_mio`.
[implementation.md](implementation.md) describes the internal design and the reasons for it.

The terms connector, dial attempt, and transport stream are used as defined
below.
Worker assignment means the Arty worker attached to an I/O context clone.
An I/O source is an operating-system object that provides nonblocking I/O.
An I/O driver advances I/O operations for one Arty worker.
Registration means the link between a source and its worker's I/O driver.
Readiness reports that an I/O operation can try to make progress.
A name resolver converts a host and port into socket addresses.
An address family identifies the IP version of a socket address.
A blocking pool is an Arty-managed set of threads for blocking functions.
An error label classifies an `HttpError` for policy and diagnostics.
Recovery classification tells the fetch pipeline whether an error can be retried.

## Purpose

`fetch_mio` provides the TCP connection layer for the `fetch` client on the
Arty runtime.
It resolves host names, opens nonblocking TCP connections, and returns streams
that Hyper can drive.
`arty_mio` supplies worker-local readiness.
`fetch_hyper` supplies TLS, HTTP, connection pooling, and request handling.

## Terms

A connector opens a stream for a request endpoint.
A dial attempt opens one resolved TCP address.
Happy Eyeballs starts another address attempt after a delay or a fast failure.
A transport stream implements Hyper's asynchronous read and write contracts.

## Public construction

`MioConnector` requires these values:

- A worker-assigned `arty_mio::MioContext`.
- An Arty `Scheduler`.
- A `tick::Clock`.
- `MioConnectorOptions`.

Create one connector on the Arty worker that owns the worker assignment.
Cloning the connector keeps the same worker assignment.
The connector does not implement `ThreadAware`.

`MioConnectorOptions` controls socket receive-buffer size, send-buffer size,
and `TCP_NODELAY`.
The fields default to `None`.
A `None` value leaves the operating-system choice unchanged.

`fetch` uses this crate through `HttpClient::new_arty` and
`HttpClient::builder_arty`.
Callers that need direct connector control can construct `MioConnector`.

## Supported requests

The connector accepts `http` and `https` endpoints.
It rejects another scheme before it resolves a name or opens a socket.
The error uses the `scheme_not_allowed` label and never-retry recovery.

The connector opens TCP streams.
It does not select HTTP/1.1 or HTTP/2 by itself.
It passes the stream to `fetch_hyper`.
The Hyper transport negotiates and drives the configured protocol.

## Name resolution

The connector resolves names with `ToSocketAddrs`.
It runs that call on Arty's blocking pool.
The call does not block an Arty async worker.

Resolution removes duplicate socket addresses.
It interleaves IPv4 and IPv6 address families.
The first address family returned by name resolution starts first.
The connector preserves that family as the preferred family.

An empty result becomes a DNS error.
A blocking task failure becomes a runtime error.
A system resolution error becomes a DNS error.

## Connection races

The connector starts one dial attempt for the first address.
It starts the next address in either case:

- The current attempt returns an error before the delay ends.
- The fixed 300 millisecond delay ends while attempts still wait.

The connector returns the first successful stream.
It drops pending attempts that did not win.
When every address fails, it retains the attempt failures in one aggregate
error.
The final error classification and recovery behavior come from the last
attempt.

This behavior reduces delay when one address family is unavailable.
It does not create a separate name-resolution cache.
It does not keep idle TCP connections.
`fetch_hyper` owns connection pooling.

## Nonblocking connection establishment

Each dial attempt calls `mio::TcpStream::connect`.
The connector registers the stream for read and write readiness.
It then checks `take_error` and `peer_addr`.

`Interrupted` restarts the check.
`WouldBlock`, `NotConnected`, and the platform in-progress error keep the
attempt pending.
Another error completes the attempt with a failure.

The connector applies receive and send buffer requests before registration.
It applies `TCP_NODELAY` after the connection completes.
The operating system can adjust or reject a requested socket buffer size.

## Stream behavior

`MioStream` implements Hyper's `Read`, `Write`, and `Connection` contracts.
It does not add a user-space read or write buffer.
A normal read or write calls the Mio source directly.

After `WouldBlock`, the stream waits only for the matching readiness
direction.
Readiness is a hint, so the operation can loop and wait again.
The stream supports vectored writes and reports vectored-write support to
Hyper.
Flush returns success because raw TCP writes have no user-space buffer.
Shutdown closes the write side of the socket.

The stream is `Send` and `Unpin`.
It does not implement `ThreadAware`.
The registration keeps the stream on the driver's worker.

## TLS and HTTP

`fetch_mio` returns a raw TCP stream.
It does not perform TLS.
`fetch_hyper` wraps the stream with rustls or native TLS when the endpoint uses
HTTPS.
`fetch_hyper` also owns Hyper, protocol selection, connection pooling, and
connection telemetry.

`fetch` adds its normal request pipeline around the transport.
Timeouts, retry, breaker, hedging, decompression, metrics, and body memory
selection come from the existing fetch pipeline.

## Errors

The public transport error type remains `http_extensions::HttpError`.
The connector assigns these labels:

- `scheme_not_allowed`
- `dns`
- `runtime`
- `connect`
- `connect.registration`
- `connect.socket_option`

An I/O error keeps the operating-system error as its source.
Recovery classification comes from the error kind and the last failed
attempt.
This behavior lets the existing fetch recovery handlers classify network
failure.

## Scope boundaries

The crate supports direct TCP connections.
It does not use proxy configuration.
It does not expose a production DNS resolver injection point.
It does not cache DNS results.
It does not open Unix domain sockets or named pipes.
It does not perform TLS or parse HTTP.
It does not provide connection pooling.

The fetch Arty constructors use the default `MioConnectorOptions`.
Direct connector construction exposes custom socket options.

## Design principles

- Keep Arty worker state inside `arty_mio`.
- Keep HTTP and TLS state inside `fetch_hyper`.
- Keep retry and request policy inside the existing fetch pipeline.
- Move blocking DNS work off an Arty async worker.
- Race address families without hiding failed attempts.
- Use direct source operations after readiness.
- Keep connector clones stable on one worker assignment.
