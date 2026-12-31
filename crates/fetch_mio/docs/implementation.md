# `fetch_mio` implementation

This guide explains how `fetch_mio` provides connection racing, socket
ownership, and Hyper stream adaptation.

## Worker-bound construction and testability

`MioConnector::new` accepts a `ContextHandle<MioContext>`, an Arty `Scheduler`,
a `tick::Clock`, and `MioConnectorOptions`. The connector therefore uses
runtime primitives owned by its caller instead of process-wide state.
`ContextHandle<MioContext>` holds a single worker-bound `MioContext` and
dereferences to it for registrations. `MioConnector` is `Clone` for Hyper's
service model. Cloning preserves the current worker attachment and does not
move existing sockets or registrations. `ThreadAware::relocate` delegates to
`ContextHandle<MioContext>`, `Scheduler`, and `Clock`. It lazily initializes the
destination Arty worker's `arty_mio` event driver when needed, then binds
subsequent connector operations to it. Relocation does not move existing
`MioStream` registrations.

`MioStream` does not implement `ThreadAware`. It keeps its
`Registered<TcpStream>` pinned to the registration worker for its full
lifetime.

Private `Resolver` and `Dialer` traits separate external I/O from the shared
connection path. Production uses `SystemResolver` and `MioDialer`; tests and
benchmarks use a controlled clock and scripted implementations. This keeps
address ordering and race behavior deterministic without operating-system DNS
or wall-clock delay.

## Name resolution, address ordering, and deterministic failure identity

`execute` parses numeric IPv4 and bracketed or unbracketed IPv6 hosts before
name resolution. Numeric endpoints dial their exact `SocketAddr`, without DNS or
a race. Host names resolve through `Scheduler::spawn_blocking`.

`SystemResolver` owns the non-empty-address invariant:

- A panic from a blocking lookup task resumes with
  `std::panic::resume_unwind` instead of becoming an error result.
- A non-panic blocking-task join failure, such as runtime shutdown or
  cancellation, becomes a `runtime` error with unavailable recovery.
- An empty result becomes an `AddrNotAvailable` I/O error labeled `dns`.
- A successful result enters `ResolvedAddresses`, which the race can use
  without another empty check.

Resolution output passes through distinct orderings. Resolver order is
the raw iterator order. Attempt order is deduplicated in first-seen order and
interleaved by address family, with the first family leading. Interleaving
preserves the relative order within each family. Completion order is the order
in which concurrent futures become ready.

Both `http` and `https` URIs produce an unencrypted `MioStream`. Higher layers
own TLS.

The race delays failure-slot allocation until an attempt fails, then creates
one slot for each attempt-order index. Each failed future writes only to its
own slot. When all attempts fail, `finish_failures` removes empty slots but
preserves attempt order. `connect_failures` and the aggregate `Debug` output use
the same deterministic representative: a registration failure takes
precedence, with the earliest such attempt winning a tie; otherwise, the
attempt with the highest recoverability is selected in the order `Retry`,
`Unavailable`, `Unknown`, and `Never`, with the earliest attempt winning a
tie. The representative supplies the source, label phase, and recovery
classification. Failure reporting is therefore independent of completion
order without discarding the other attempt failures.

Zero- and one-address preparation does not allocate ordering buffers. A
single address uses `dial_single`, avoiding attempt and failure-slot
collections, then wraps its result in the same public aggregate error shape.
For host names, dropping the outer future stops the wait and prevents later
dialing but does not cancel an already-submitted blocking lookup.

## Staggered Happy Eyeballs loop and immediate cancellation

For multiple addresses, the race launches attempt zero immediately and creates
a delay using the RFC 8305 recommended Connection Attempt Delay. Pending
attempts retain the 250 ms stagger. After a fast failure, the race enforces the
10 ms minimum delay between connection attempts from RFC 8305 section 5 before
starting the next address. While another address remains, it polls active
attempts and that delay together. Attempts are polled first and in attempt
order, so a ready result wins over a delay that is ready in the same poll. The
connector returns the first success observed during polling. It does not
guarantee that this is the address whose handshake completed first in
wall-clock time.

An observed attempt failure records its indexed error and starts the next
address as soon as the minimum delay permits. An expired delay starts the next
address while earlier attempts remain active. The race creates another delay
only when an address remains. Once all addresses have started, it drains active
attempts until one succeeds or all fail.

`Attempts` owns every active `MioConnectFuture`, and each connecting future
owns its registration. A successful return therefore drops `Attempts` and
synchronously releases every losing local future and its socket. This cleans up
local dialing state without specifying when the peer observes cancellation.

Every `MioConnectFuture` poll first replaces `MioConnectState` with `Done`.
It restores `Connecting(registration)` only when the poll remains pending.
This transfer gives either the future or the completed `MioStream` sole
ownership of the registration. A poll after `Ready` violates the future
contract and reaches the terminal panic branch.

The dialer and active futures borrow `&MioContext` through the connector's
`ContextHandle` dereference. They do not clone the handle or worker state
during the race.

## Socket option staging and nonblocking connect completion

Socket options are applied at the earliest stage at which the kernel accepts
them. `start_connection` calls `TcpStream::connect`, applies configured receive
and send buffer sizes through `socket2::SockRef`, and registers the socket with
read and write interest. This order does not promise that buffer settings
affect handshake-time negotiation.

After readiness and socket inspection confirm connection completion,
`finish_connection` unconditionally enables `TCP_NODELAY`. Callers do not
configure this setting. A buffer or `TCP_NODELAY` failure becomes an attempt
failure in the `SocketOption` phase. A closed registration discovered before
the socket-option call becomes an attempt failure in the `Register` phase with
an `io::ErrorKind::BrokenPipe` cause and non-recoverable recovery.

Write readiness alone does not prove that a nonblocking handshake completed.
The connection loop polls readiness, then inspects the socket:

1. `take_error` exposes an asynchronous kernel connection failure.
2. `peer_addr` confirms that the socket has a connected peer.

An `Interrupted` check retries immediately. `WouldBlock`, `NotConnected`, and a
platform in-progress code wait for another write-ready event. Other errors
finish the attempt. A retry watchdog runs only under `cfg(test)` with a
generous, arbitrary bound. This turns progress-breaking mutations into
deterministic failures during unit tests and mutation testing while leaving
ordinary debug builds unaffected.

## Stream readiness loop, closure mapping, and buffer safety

`MioStream` implements Hyper's `Read`, `Write` (including vectored writes), and
`Connection` traits. Partial reads and writes are normal and callers must
handle them. `MioStream` wraps `StreamCore<RegisteredIo>`. `StreamCore`
performs the same eager-attempt loop for scripted endpoints and production
sockets:

1. Attempt the nonblocking operation.
2. Return success or any error other than `WouldBlock`.
3. For `WouldBlock`, wait for readiness in that direction and retry the native
   operation.

The loop treats readiness as a hint, so spurious wakeups do not leak to Hyper.
Read and write waiters remain independent. Flush succeeds without registration
access because raw TCP writes have no user-space output buffer. A zero-capacity
read also completes without registration access. Because flush and zero-capacity
reads skip registration state, they can still complete after the `arty_mio`
event driver shuts down. Shutdown calls `TcpStream::shutdown(Shutdown::Write)`.

Source borrows and readiness waits that encounter a closed registration map to
`io::ErrorKind::BrokenPipe`. The public error contract guarantees the kind, not
the concrete wrapped source type.

### Reading directly into `ReadBufCursor`

Hyper supplies read capacity as `&mut [MaybeUninit<u8>]`. `RegisteredIo::read`
passes that storage directly to `SockRef::recv` inside `TcpStream::try_io`.
`try_io` re-arms operating-system readiness after `WouldBlock`, which Windows
AFD polling requires.

The unsafe `StreamIo` contract allows an adapter to overwrite values in the
writable slice. The adapter must not deinitialize any slot that was initialized
before entry, including when it returns an error. On `Ok(n)`, it must report an
in-bounds initialized prefix of `n` bytes. `SockRef::recv` is the production
mechanism that reads into that storage without zero-filling spare capacity.
`StreamCore` advances Hyper's cursor by exactly the returned prefix length.
Zero length advances nothing and represents EOF. This preserves bytes
initialized by earlier partial reads.

## Error labels and recovery propagation

The connector attaches labels while constructing each public `HttpError`:
`scheme_not_allowed`, `dns`, `runtime`, `tcp`, `registration`, and
`socket_option`. These single-segment labels combine with an upper TLS
connector's `connect` label. It computes `RecoveryInfo` while the concrete
cause remains available:

- An unsupported scheme uses non-recoverable classification.
- Direct I/O errors classify from their `ErrorKind`.
- `arty_mio::RegisterError` implements `Recovery` and reports
  `RecoveryInfo::never()` for every registration failure.
- `SocketOptionFailure` captures `RecoveryInfo` directly from the native
  `io::ErrorKind`, without walking an `Error::source()` chain.
- Non-panic blocking-task join failures and impossible state-machine results
  use unavailable recovery. Blocking-task panics resume as panics.

Upper layers can inspect the preserved source and recovery information without
`fetch_mio` implementing HTTP retry policy.
