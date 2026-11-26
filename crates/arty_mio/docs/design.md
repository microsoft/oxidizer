# `arty_mio` design

`arty_mio` connects Mio readiness to Arty workers.
It lets callers use operating-system readiness without making Arty depend on a
specific endpoint type.

The implementation guide at [implementation.md](implementation.md) explains
the queues, synchronization, and object ownership that preserve this design.

## Terms

This document uses these terms:

| Term | Meaning |
|---|---|
| Caller | Code that owns an I/O endpoint and decides how to perform an operation. |
| I/O endpoint | An object that performs operating-system I/O. A `TcpListener` or file is one example. |
| I/O context | Caller access to operating-system functionality needed for I/O operations. |
| Driver | The component for one Arty worker that consumes operating-system notifications and updates readiness state. |
| Source | An object that Mio can register with the operating system. A socket is one example. |
| Registration | The link between one source and one driver. |
| Operation | One read, write, or related action started by caller code. |
| Readiness | A hint that an I/O operation can try to make progress. |
| Worker | A thread that executes one part of an Arty runtime. |

## Goals

`arty_mio` connects Mio-based endpoints to the I/O support for one Arty worker.
The caller keeps control of its endpoints, protocol state, and application
operations.
The driver consumes Mio notifications and updates the Rust application with
readiness state.

This separation supports these outcomes:

- An Arty task can use an I/O object without a global I/O thread or global
  readiness queue.
- A caller can preserve non-`Send` protocol state in the task that owns it.
- A moved task-context clone can select another worker for new registrations.
- Existing registrations remain stable when related application state moves.
- Arty owns driver startup, progress, failure, and shutdown.

## Scope

`arty_mio` supplies registration and readiness.
It does not resolve names, open sockets, negotiate protocols, perform TLS, or
execute application I/O.

The crate does not select an Arty worker.
It uses the worker identified by Arty's I/O system.
The caller decides which source to create, which operation to start, and how to
interpret a result.

The crate does not turn Mio readiness into protocol-level completion.
The caller still performs each read or write and handles partial or `WouldBlock`
results.

## Relevant use cases

`arty_mio` fits code that owns a Mio source and exposes a protocol-specific
operation.
A TCP connector can register each new socket, wait for connection readiness,
and return a stream to a higher protocol layer.
A server can register listeners and accepted sockets without moving
their protocol state out of the Arty task.
A caller can use the driver cycle to connect another Mio-based endpoint to Arty.

`fetch_mio` is the first consumer in this workspace.
It owns TCP connection setup and Hyper stream adaptation.
It uses `arty_mio` only for registration and readiness.

## System model

```text
Caller
      |
      | owns source and performs read or write
      v
Mio source <---registration---> Arty Mio driver
      |                               |
      | native I/O                    | waits for readiness on behalf of worker
      v                               v
Operating system <----readiness---- Mio driver
                                      |
                                      +----wakes waiting task
```

The caller owns the source and the operation.
The driver owns the registration table and readiness state.
Mio communicates with the operating system.
Arty decides when the driver runs.

The driver does not read, write, connect, or parse data.
This keeps protocol policy in the caller.
It also keeps source ownership visible to application code.

## Runtime integration

An application gets a `MioContext` through an Arty task context.
Arty creates one context value for the runtime and clones that value for
callers.
The first call selects the options for that context type.
Later calls reuse the same options.

Each worker creates its driver when the worker first requests the context.
The request returns only after that worker's driver is ready.
This sequence gives callers a simple rule.
If Arty returns the context, the requesting worker has an active driver.

A fresh context created directly with `IoContext::new` has no driver yet.
Such a context can exist in low-level endpoint setup.
Registration fails with `NotConnected` until a driver exists on the calling
thread or on the worker stored by the context.
Normal Arty context lookup does not expose this state.

## Driver roles

Arty assigns each I/O context type a driver role.
The primary role can wait for readiness on its worker.
Each later context type receives the secondary role.
A secondary role cannot block its worker.

`arty_mio` supports both roles with one public behavior.
Primary drivers poll Mio on the Arty worker.
Secondary drivers use a helper thread to wait for Mio events.
The helper reports events back to the Arty worker.

Applications do not configure the role.
This keeps the interaction model stable when the runtime includes another I/O
endpoint integration before or after Mio.

## Worker movement

Arty values can move to another worker through thread-aware relocation.
A relocated `MioContext` uses the destination worker for new registrations.
The move does not transfer an existing registration.
Existing registrations stay with the driver that created them.

This rule separates two lifetimes:

- Application state can move with the task context.
- A registered source stays attached to its original worker and driver.

The source owner can continue to operate it while other state moves.
The source does not need a synchronization wrapper for the driver's benefit.
The owner still controls access to the source through normal Rust ownership.

If the caller is on an Arty worker that already has a Mio driver, registration
uses that worker.
If the caller is outside an Arty worker, the context uses the worker stored in
the clone.
This permits a caller to retain a clone and submit setup from an external
thread.

## Registration and operation lifecycle

Registering a source starts its driver lifetime.
The returned registration owns the source.
The driver owns only the registration identity and readiness state needed to
notify the registration.

The caller then follows one operation pattern:

1. Start an operating-system read or write.
2. Use a completed result when the operation makes progress.
3. When the operation returns `WouldBlock`, wait for the matching readiness
   direction.
4. Try the operation again after readiness arrives.

Read and write readiness remain independent.
One source can wait for each direction without one wait state replacing the
other.
Repeated signals for the same direction coalesce.
Readiness can arrive before the task starts waiting, so the driver retains one
pending signal for each direction.

Readiness is a hint.
The operating-system state can change before the next operation.
Caller code must tolerate spurious readiness and repeated `WouldBlock`.

## Cancellation

If an endpoint operation stops waiting, the registration stays active.
The owner decides whether to continue, drop, or reuse the source.

Dropping the registration ends its driver lifetime.
The driver no longer reports readiness for that registration.
The source then drops on the thread that drops the registration.

This model lets callers choose their own cancellation policy.
It avoids coupling registration lifetime to one task future.

## Failure policy

The design separates operation failure, registration failure, and driver
failure.

An operation failure remains a caller-defined result.
For example, a failed socket read belongs to the read operation.
`arty_mio` does not classify or retry it.

A registration failure belongs to the registration call.
The caller receives an `io::Error`.
The failed call releases the source because registration consumes ownership.
Mio can reject a source, and an unattached low-level context can report
`NotConnected`.
A deregistration failure cannot return through `Drop`.
The driver records that failure and lets Arty treat it as a runtime failure.

A driver failure is a runtime failure.
A Mio wait error, registration cleanup failure, or helper-thread failure means
the driver cannot continue safely.
The driver returns that failure to Arty.
Arty starts runtime shutdown because other tasks can depend on the same driver.

Shutdown does not convert driver failure into a readiness result.
It closes live registrations and wakes their tasks with `RegistrationClosed`.
Application code can still decide how to handle that terminal result while
Arty performs coordinated shutdown.

## Shutdown

Arty keeps each driver alive while that worker can run I/O cycles.
Driver shutdown starts after Arty stops those cycles.

Shutdown performs these actions:

1. Reject new registrations.
2. Wait for registration and deregistration calls already in progress.
3. Close readiness for live registrations.
4. Stop the primary or secondary polling work.
5. Report cleanup failure without discarding the failure.

The driver does not take or drop source objects during shutdown.
The registration owner retains each source.
This rule prevents shutdown from racing with application-owned source state.

A registration can consume readiness that arrived before shutdown.
After that pending signal is consumed, later waits return
`RegistrationClosed`.

Secondary-driver shutdown has a finite time limit.
A helper thread that does not stop within the limit reports a driver failure.

## Concurrency and ownership principles

The design applies these ownership rules:

- The caller owns the source and protocol state.
- The registration owns the source lifetime only while the caller keeps that
  registration value.
- The driver owns registration metadata and readiness state.
- Arty owns driver creation, progress, failure, and shutdown.
- A moved context selects drivers for future registrations, not existing ones.

Source access uses ordinary Rust references.
The driver does not place the source behind a mutex.
This keeps I/O calls direct and prevents the driver from calling user code while
it holds registration state.

Driver state can synchronize across threads.
Source state follows Rust ownership and the caller's policy.

## Diagnostic behavior

`arty_mio` emits diagnostics for boundaries that Arty or an operator must
notice:

- Driver startup and stop.
- Driver creation, cycle, or shutdown failure.
- Source registration or deregistration failure.
- Context use before driver attachment.

The crate does not emit diagnostics for successful registration, ordinary
readiness, or successful I/O.
This keeps normal data-plane work free from observability calls.

Applications can provide an `observed::Sink`.
The default sink records no events.

## Scope boundaries

`arty_mio` is a runtime adapter.
It is not a network protocol, socket abstraction, or async I/O
future type.

It does not provide:

- Name resolution or socket creation.
- Automatic retry, backoff, or cancellation.
- TLS or protocol negotiation.
- A way to change requested readiness after registration.
- Configurable event capacity or I/O wait policy.
- Cross-runtime reuse outside Arty.

Callers and higher layers own those concerns.
For example, `fetch_mio` owns TCP connection setup and delegates readiness to
`arty_mio`.

## Design tenets

- Keep endpoint state with its caller.
- Keep native readiness delivery in the worker driver.
- Keep operation decisions at the operation layer.
- Treat readiness as a hint, not as completion.
- Keep read and write progress independent.
- Keep primary and secondary driver behavior equivalent.
- Keep source ownership explicit through Rust values.
- Return local failure to its caller and promote driver failure to runtime
  shutdown.
- Use diagnostics at lifecycle and failure boundaries, not on the ordinary
  I/O path.
