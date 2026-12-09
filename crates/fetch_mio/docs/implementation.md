# `fetch_mio` implementation

This guide explains why `fetch_mio` orders, starts, cancels, and completes
connection work in its current form.

## Worker-bound construction

Direct callers give `MioConnector` an Arty `Scheduler`, a `tick::Clock`, a
`MioContext`, and connector options. Constructing and using that connector on
the intended worker makes the context's current-worker preference select the
expected driver.

The connector retains a context clone. Registration can still use that
context's retained fallback on another calling thread, but `fetch_mio` does not
promise enforced thread affinity. An established `MioStream` always keeps the
registration selected during its connection.

## Address ordering and error identity

The system resolver uses `ToSocketAddrs` on an Arty blocking worker. The
connector then removes duplicate addresses in first-seen order. It uses the
first unique address's family as the preferred family and interleaves that
family with the other family. It preserves resolver order inside each family.

Three orders therefore exist:

- Resolver order is the sequence returned by `ToSocketAddrs`.
- Attempt order is the deduplicated and family-interleaved sequence.
- Completion order is the sequence in which active futures finish.

Failures are stored in attempt-order slots. The last indexed failure in that
reordered list becomes the representative failure. This choice keeps the final
error stable when attempts finish in a different wall-clock order.

The public aggregate stores all failed attempts for internal diagnostics.
`Error::source()` exposes only the representative `AttemptFailure`, and that
failure exposes its original registration or operating-system error. It does
not expose every operating-system error as a separate source chain.

## Why attempts start in stages

The connector starts one address immediately. It starts another address when an
active attempt fails or when a short delay expires. The current delay is
`300` milliseconds. Each new launch resets it.

Staggering attempts gives the preferred address an opportunity to finish. It
also avoids waiting forever for one slow address family. Starting promptly
after failure is important because the failure already proves that the current
path will not become useful.

The delay is an internal tuning value. A change affects endpoint latency and
parallel socket work. It needs endpoint-latency evidence rather than a change
to the public contract.

## Why losing attempts are dropped

The first successful connection returns its stream. At that point, all
remaining futures are dropped. Each future owns its pending registration or
socket state, so dropping the future closes that path.

This cancellation happens inside the connection race. It prevents a later
losing connection from remaining registered after the connector returned.

## Socket option timing

Receive and send buffer requests are applied before Mio registration. The
socket is not yet connected in the useful sense, so these buffer requests do
not depend on completion.

`TCP_NODELAY` is applied after the peer address confirms connection completion.
This timing requests the option from a connected stream. An option failure is
retained as a `socket_option` attempt failure.

## Completion after writable readiness

Nonblocking `TcpStream::connect` can return before the connection has completed.
The connector waits for write readiness, then calls `take_error` and
`peer_addr`.

`take_error` can reveal the native connection failure. `peer_addr` confirms
that the peer exists only after the socket reaches a connected state.

An `Interrupted` error causes an immediate retry. `WouldBlock`, `NotConnected`,
and the platform in-progress code cause another readiness wait. On Unix, the
platform check uses `EINPROGRESS`. On Windows, it uses `WSAEINPROGRESS`.
Other errors fail the attempt.

One readiness signal does not prove completion. The connector checks completion
after each signal and continues to wait when the native state remains pending.

## Stream retry and closure

The stream follows the same operation rule for reads and writes:

1. Attempt native I/O.
2. Return a successful count or a terminal error.
3. After `WouldBlock`, wait for that direction's readiness.
4. Retry native I/O.

This rule keeps readiness as a hint and handles spurious signals. Flush returns
success because raw TCP writes have no user-space output buffer. Shutdown
affects the write side.

An operation that needs a registration maps a closed Arty Mio registration to
`BrokenPipe`. It keeps the original `RegistrationClosed` as the I/O error
source. Flush and empty reads can succeed without consulting the
registration.

## Read buffer safety

Hyper supplies a `ReadBufCursor` backed by uninitialized memory. `std::io::Read`
requires an initialized byte slice. The adapter initializes the full unfilled
region before it passes the slice to the standard read operation.

The read returns a byte count. The adapter then advances Hyper's cursor only by
that count. It never treats bytes outside the reported prefix as data read from
the socket. A zero count advances nothing and represents EOF.

## Error labels and recovery

The connector reports `scheme_not_allowed`, `dns`, `runtime`, and connection
errors. Connection errors use `connect`, `connect.registration`, or
`connect.socket_option` according to the attempt phase.

Recovery classification comes from the representative attempt's operating
system error when available. Registration failures search their error source
chain for an operating system error and use unavailable recovery when none
exists.
Blocking-task unavailability uses the unavailable classification. This mapping
gives `fetch_hyper` and Fetch enough information to apply their existing retry
policy without making `fetch_mio` choose that policy.

## Independence from the Fetch facade

`fetch_mio` exposes the connector, options, and stream without depending on the
`fetch` facade. Higher layers build their own transport factory, spawner,
request clock, connection pool, TLS backend, and `observed::Sink`.

This boundary lets layer two operate with only Arty, Hyper's I/O contracts, and
transport dependencies. It also keeps facade-specific assembly from becoming
part of this crate's implementation.
