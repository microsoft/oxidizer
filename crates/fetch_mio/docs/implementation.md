# `fetch_mio` implementation

This guide explains the internal mechanics, ordering invariants, and design
rationale behind `fetch_mio`'s connection race, socket lifecycle, and Hyper
stream adapter.

## Worker-bound construction and testability

`MioConnector::new` accepts explicit runtime primitives—a `MioContext`, an Arty
`Scheduler`, a `tick::Clock`, and `MioConnectorOptions`—rather than reading
globals or depending on the `fetch` facade. Constructing and invoking the
connector on its intended worker allows `MioContext`'s current-worker lookup to
select that worker's driver. If another thread calls the connector,
`MioContext` uses that thread's active driver when it knows one and falls back
to the retained attachment only when no matching driver is available.
`fetch_mio` therefore does not claim enforced thread affinity. Cloning a
connector preserves its retained context rather than retargeting worker
placement. Once connected, `MioStream` retains its
`Registered<TcpStream>` and stays bound to that worker until dropped.

Internally, `connect_with` is parameterized over private `Resolver` and
`Dialer` traits (`SystemResolver` and `MioDialer` in production). This
abstraction lets tests and benchmarks drive the full Happy Eyeballs state
machine deterministically using a fake `tick::Clock` and scripted dialers
without real sockets or wall-clock delays.

## Name resolution, address ordering, and deterministic failure identity

`MioConnector::execute` recognizes numeric IPv4 and IPv6 literals before name
resolution. It parses the host into an `IpAddr`, including bracketed IPv6
literals, then dials that exact `SocketAddr` directly. This path bypasses
blocking DNS and the Happy Eyeballs race. For hostnames, `SystemResolver`
borrows the connector's scheduler and clones it once when it offloads
`(host, port).to_socket_addrs()` onto Arty's blocking pool via
`Scheduler::spawn_blocking`. A `JoinError` from the blocking pool surfaces as
`LABEL_RUNTIME` with `RecoveryInfo::unavailable()`, while an empty address
iterator produces `io::ErrorKind::AddrNotAvailable` (`NoSocketAddresses`)
under `LABEL_DNS`.

Dropping the connect future, or ending a caller's timeout while name resolution
runs, stops the caller from waiting and prevents later TCP dialing. It does not
cancel a blocking lookup that Arty has already submitted.

Address preparation and connection racing distinguish distinct orderings:

- **Resolver order**: the raw sequence returned by `ToSocketAddrs`.
- **Attempt order**: deduplicated in first-seen order, then interleaved across
  IPv4 and IPv6 starting with the address family of the first unique address
  while preserving relative order within each family.
- **Completion order**: the nondeterministic wall-clock sequence in which
  concurrent dial futures resolve.

The checked address type returned by a successful resolution requires at least
one address, so the resolver boundary owns this invariant. `race_connections`
can accept that type without repeating an empty-success validation.

`order_addresses` returns inputs with zero or one address without allocating
ordering buffers. `race_connections` also handles one address through
`dial_single`, avoiding the `Attempts` and failure-slot collections and the
stagger timer. A single failure passes through `finish_single_failure` to
construct the same public `ConnectFailures` shape as the multi-address race.

For multiple addresses, `race_connections` pre-allocates a
`failures: Vec<Option<AttemptFailure>>` aligned to *attempt order*. Each failed
attempt writes into its own attempt slot. Future and failure slots follow the
address list passed to the race; that list may already differ from raw resolver
order. When all attempts fail,
`ConnectFailures` selects the last populated slot in attempt order as its
representative cause (attached via Ohno's `caused_by` so `Error::source()`
reaches that `AttemptFailure` and its underlying `io::Error` or
`RegisterError`). Keying failure selection to attempt order keeps the public
error, label, and recovery classification deterministic even when concurrent
sockets fail in varying wall-clock orders, while still preserving every
attempt's failure internally on `ConnectFailures`.

## Staggered Happy Eyeballs loop and immediate cancellation

`race_connections` immediately launches attempt `0` and arms a
`clock.delay(HAPPY_EYEBALLS_DELAY)` timer (`250 ms`). This is the recommended
default Connection Attempt Delay from RFC 8305 Section 5. It gives the
preferred address a brief head start without letting a black-holed family stall
the request.

While unlaunched addresses remain, each iteration races `attempts.poll_next(cx)`
against the delay timer inside a single `poll_fn`, polling active attempts
first so a ready completion takes precedence over an expired timer:

- If an active attempt fails, the failure is recorded in its attempt-order slot
  and the next address launches immediately (resetting the stagger timer),
  since the failure already proves that path cannot succeed.
- If the stagger timer expires while active attempts are still pending, the
  next address launches in parallel and the timer resets.
- Once all addresses have been launched, the loop simply drains
  `attempts.next().await` until one succeeds or all fail.

The loop arms another delay only when `next < addresses.len()`. It therefore
does not create a trailing timer after launching the final address.

Because `Attempts` owns every in-flight `MioConnectFuture`, and each future
owns its `Registered<TcpStream>` inside `MioConnectState::Connecting`,
returning `Ok(stream)` from `race_connections` synchronously drops `Attempts`
and every remaining future. A dropped `Registered<TcpStream>` performs the
local cleanup path for its registration and socket, so no losing dial futures
survive after the connector returns. This does not promise when a remote peer
observes cancellation.

On every poll, `MioConnectFuture` moves its state out via
`std::mem::replace(&mut this.state, MioConnectState::Done)` and restores
`Connecting` only on `Poll::Pending`. This guarantees single ownership when
transferring the registration into `MioStream`. Polling the private future
again after it returns `Poll::Ready` violates the future lifecycle and panics.

`MioDialer` borrows the connector's `MioContext`, and each
`MioConnectFuture` borrows that context until its one connection attempt
completes. The `Dialer` associated future carries this borrow, so neither
`MioConnector::execute` nor `MioDialer::connect` clones the context's shared
worker state.

## Socket option staging and nonblocking connect completion

Socket options are staged according to when the kernel can apply them:

- `start_connection` opens a nonblocking `mio::net::TcpStream::connect`,
  applies `receive_buffer_size` and `send_buffer_size` via `socket2::SockRef`
  *before* Mio registration, and registers the socket with
  `Interest::READABLE | Interest::WRITABLE`. This order starts the nonblocking
  connection before setting the options. It does not guarantee that the options
  affect TCP handshake-time negotiation.
- `finish_connection` applies `TCP_NODELAY` only *after* connection completion
  is confirmed, targeting an established socket.

Any failure configuring buffer sizes or `TCP_NODELAY` is classified under
`AttemptPhase::SocketOption`.

Nonblocking `TcpStream::connect` may return before the TCP handshake finishes,
and a single writable readiness signal does not prove completion.
`poll_complete_connect` therefore loops over write readiness and evaluates
socket state via `check_connect`:

1. Call `source.take_error()` to surface any asynchronous kernel connect error.
2. Call `source.peer_addr()` to confirm the socket has transitioned to a
   connected state.

Error handling inside `check_connect` separates transient conditions from
terminal failures: `io::ErrorKind::Interrupted` retries immediately in an inner
loop; `WouldBlock`, `NotConnected`, and platform in-progress codes
(`EINPROGRESS` on Unix, `WSAEINPROGRESS` / `10_036` on Windows) break back to
the outer loop to await another write-readiness notification; all other errors
terminate the attempt as a `Connect` failure.

## Stream readiness loop, closure mapping, and buffer safety

`MioStream` wraps `StreamCore<RegisteredIo>`, factoring the readiness-retry
state machine over a private `StreamIo` trait so production sockets and
scripted test doubles share the exact same polling logic.

For reads, writes, and vectored writes, `StreamCore` executes an eager-attempt
loop:

1. Attempt the nonblocking socket operation directly.
2. Return immediately on success or any error other than `WouldBlock`.
3. On `WouldBlock`, poll readiness for that direction; if readiness arrives,
   loop and retry the native operation.

This structure treats readiness strictly as a hint and absorbs spurious wakeups
without leaking them to Hyper. `poll_flush` returns `Poll::Ready(Ok(()))`
without consulting the registration because raw TCP writes have no user-space
buffer, and `poll_read` similarly short-circuits when `buf.remaining() == 0`.
`poll_shutdown` delegates directly to `TcpStream::shutdown(Shutdown::Write)`.
Every operation that must consult `Registered<TcpStream>` maps
`RegistrationClosed` into `io::Error::new(io::ErrorKind::BrokenPipe, error)`,
preserving `RegistrationClosed` in the error source chain.
`poll_flush` and zero-capacity reads can still complete without detecting a
closed registration because those operations never consult it.

### Reading directly into `ReadBufCursor`

Hyper's `ReadBufCursor` exposes an uninitialized `&mut [MaybeUninit<u8>]`
region. `RegisteredIo::read` calls `socket2::SockRef::recv` inside
`mio::net::TcpStream::try_io` and passes this slice directly to the socket.
`TcpStream::try_io` tells Mio to re-arm operating-system readiness when the
socket operation returns `WouldBlock`; this is required by Windows AFD polling.
`SockRef::recv` initializes the returned prefix, so `StreamCore::poll_read`
advances Hyper's cursor only by that length. This preserves bytes that were
already filled and avoids zeroing the entire remaining capacity. A return
value of `0` advances nothing and represents EOF; `WouldBlock` continues
through the readiness loop.

## Error labels and recovery propagation

`fetch_mio` attaches structured `ErrorLabel`s (`scheme_not_allowed`, `dns`,
`runtime`, `connect`, `connect.registration`, `connect.socket_option`) and
computes `seatbelt::RecoveryInfo` while the concrete causal error is in scope:

- Unsupported schemes use `RecoveryInfo::never()`.
- Direct operating-system I/O errors map via `RecoveryInfo::from(error.kind())`.
- `RegisterError` failures walk their `Error::source()` chain to locate an
  underlying `io::Error` and classify from its `ErrorKind`, falling back to
  `RecoveryInfo::unavailable()` when no I/O error exists (such as an unattached
  context, closed driver, or exhausted token space).
- Blocking-task `JoinError` and internal state-machine errors use
  `RecoveryInfo::unavailable()`.

This gives `fetch_hyper` and the Fetch stack the recovery fidelity they need to
drive retry policies without embedding retry policy inside `fetch_mio`.

## Scripted connection benchmark

The connector benchmark harness runs in the normal unit-test build. It exercises
scripted address ordering and stagger scheduling with a controlled clock and
fake resolver and dialer. It does not measure operating-system DNS, TCP
connection latency, or peer I/O.

## Independence from the Fetch facade

`fetch_mio` intentionally depends only on Arty, `arty_mio`, Hyper's I/O traits,
and transport primitives—not on the `fetch` facade. Higher layers remain
responsible for assembling transport factories, task spawners, request clocks,
connection pools, TLS backends, and `observed::Sink` plumbing, keeping this
layer focused strictly on Arty/Mio TCP transport.
