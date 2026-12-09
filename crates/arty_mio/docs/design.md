# `arty_mio` design

`arty_mio` connects Mio readiness to the Arty runtime. Application code owns
each I/O source and performs its protocol operations. Arty observes source
readiness and wakes the task that needs to continue.

## Terms

An Arty worker runs one part of an Arty runtime on a dedicated thread. A source
is a Mio endpoint, such as a TCP or UDP socket. Readiness is a hint that an I/O
operation can make progress. A registration links one source to the driver
that observes it.

## Worker selection

A `MioContext` carries an optional retained worker attachment. A new
registration first uses a driver on the calling worker. If that worker has no
driver, registration uses the retained attachment when it is present.
Registration returns `RegisterError` when neither source provides a driver.
The error is opaque. Its display text and error chain carry the cause.

This order lets a context register on its current worker when possible. It also
lets code on another thread use a retained attachment as a fallback.
Using the calling worker's driver for one registration does not replace the
retained attachment.

Thread-aware relocation tries to update the retained attachment to a driver on
the destination worker. Worker lookup is nonblocking, so relocation is best
effort. The clone keeps its previous attachment if lookup cannot find a
destination driver.

Relocation affects future registrations only. An existing registration keeps
its original worker.

## Source ownership

`MioContext::register` consumes a Mio source. On success, `Registered<S>` owns
that source and provides shared and exclusive references to it. A failed
registration consumes and releases the source. The method returns
`RegisterError` for an unattached context, a closed driver, token exhaustion,
or a failure from the Mio registry.

The caller creates the source, performs its I/O, and decides how to handle
partial results, cancellation, and operation errors. Custom Mio registration
callbacks run on the thread that calls `MioContext::register`.

Driver shutdown does not transfer or remove source ownership. The
`Registered<S>` owner drops the source.

## Readiness

Read and write progress use independent readiness state. Use at most one
pending waiter for each direction. A read waiter and a write waiter can wait at
the same time.

The caller follows one rule:

1. Attempt the source operation.
2. If it returns `WouldBlock`, wait for that operation's readiness direction.
3. Retry the operation after readiness arrives.

Readiness is a hint, not an operation result. A retry can return `WouldBlock`
again. Repeated events for one direction coalesce into one recorded signal.

Cancellation removes no source or protocol state. The caller can stop waiting,
start another operation, reuse the source, or drop the registration.

## Shutdown and closure

Shutdown rejects fresh source access and new registrations. It does not provide
a successful readiness result for a closed registration.

After closure, a readiness poll can still consume one signal that the driver
recorded before closure for that direction. This allowance is per direction,
not per registration. Later polls report `RegistrationClosed`.

A successful readiness poll does not guarantee that a later source access or
operation will succeed. Driver closure can happen between the poll and a fresh
source access. Native or protocol-specific errors still belong to each
operation.

## Driver failure

Operation and registration failures return to the caller. A driver failure
affects every task that depends on that worker's driver. Examples include a
Mio poll failure and a deregistration failure that `Drop` cannot return.

Arty treats driver failure as a runtime failure. It then starts coordinated
runtime shutdown. A panic on the secondary helper thread propagates when
Arty shuts down the helper.

## Scope

`arty_mio` supplies registration and readiness. It does not resolve names,
create protocol policy, perform application I/O, negotiate TLS, or convert
readiness into an operation result. Higher layers own retry, cancellation, and
protocol behavior.

## Design tenets

- Keep each source and its protocol state with the caller.
- Keep read and write progress independent.
- Treat readiness as a hint, not completion.
- Let relocation affect future registrations without moving existing ones.
- Keep primary and secondary Arty drivers equivalent through the public API.
- Return operation and registration errors at the call that produced them.
- Promote fatal driver failures to runtime shutdown.
