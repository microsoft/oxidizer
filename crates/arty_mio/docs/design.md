# `arty_mio` design

`arty_mio` connects Mio operating-system readiness to the Arty runtime. It lets application and protocol code own its I/O endpoints while Arty owns the driver that observes those endpoints.

The [implementation guide](implementation.md) explains the synchronization, event delivery, worker selection, and object ownership behind this design.

## Terms

| Term | Meaning |
|---|---|
| Arty worker | A thread that executes one part of an Arty runtime. |
| Caller | Code that owns an endpoint and decides when to perform I/O. |
| I/O endpoint | An object that performs operating-system I/O, such as a TCP socket or file. |
| Source | A Mio endpoint that can be registered with the operating system. |
| I/O context | A worker-aware handle through which an application requests an I/O integration. |
| Driver | The worker-local component that consumes operating-system readiness notifications. |
| Registration | The relationship between one source, one driver, and the source's readiness state. |
| Operation | One read, write, connection check, or related endpoint action. |
| Readiness | A hint that an I/O operation can retry and make progress. |
| Driver role | Arty's `Primary` or `Secondary` scheduling policy for an I/O driver. |

## Purpose

`arty_mio` provides Mio registration and readiness for one Arty worker.

The caller retains control of:

- Source creation and ownership.
- Protocol state.
- Each read, write, accept, connect, or related operation.
- Partial results, `WouldBlock`, and endpoint-specific errors.
- Cancellation and retry policy.

The driver retains control of:

- Native Mio registration state.
- The worker's Mio poller.
- Read and write readiness notifications.
- Driver startup, progress, failure, and shutdown.

This separation prevents Arty from depending on a particular endpoint or protocol type.

## Goals

The design has these goals:

- A task can use an I/O endpoint without a global I/O thread or global readiness queue.
- A task can keep protocol state that is not `Send`.
- Source access uses ordinary Rust references rather than a mutex.
- A relocated task context can select another worker for future registrations.
- Existing registrations remain attached to the driver that created them.
- Read and write readiness progress independently.
- Arty owns driver lifecycle and promotes fatal driver failures to runtime shutdown.
- Registration shutdown does not take ownership of the caller's source.

## Scope

`arty_mio` supplies native registration and readiness. It does not:

- Resolve names.
- Open or accept sockets automatically.
- Read, write, or connect on behalf of the caller.
- Negotiate protocols.
- Perform TLS.
- Parse protocol data.
- Convert readiness into an operation-level completion.
- Implement automatic retry, backoff, or cancellation.
- Change a source's Mio interest set after registration.

The crate does not choose an Arty worker. Arty assigns a worker through the I/O context. The caller selects the endpoint and performs its operations.

`fetch_mio` is the first consumer in this workspace. It owns TCP connection setup and adapts registered TCP sockets to Hyper. It uses `arty_mio` only for registration and readiness.

## System model

```text
Caller
  | owns source
  | performs read, write, or related operation
  v
Registered source <---registration---> WorkerState
        |                                    |
        | native I/O                         | token and readiness state
        v                                    v
Operating system <---- Mio events ---- Mio driver
                                             |
                                             +---- task wakeup
```

The `Registered` value owns the source. The driver owns native polling state and registration metadata.

The driver never performs application I/O. It also never parses protocol data or calls application code while holding registration state.

## Context acquisition

Applications normally obtain `MioContext` through an Arty task context:

```rust
let io = context
    .io()
    .context::<MioContext>(&MioOptions::default());
```

Arty creates one `MioContext` value for each concrete context type in the runtime. The options from the first successful request determine the shared configuration. Later requests return clones and ignore different options.

Each Arty worker creates its driver when that worker first requests the context. The driver is ready before the context request returns. Normal Arty context acquisition therefore guarantees that the returned clone has an active driver for the requesting worker.

A low-level context created directly with `IoContext::new` has no attached driver. Registration through that context fails with `NotConnected` until it gains a worker attachment.

## Worker selection and relocation

A `MioContext` clone stores the most recently selected worker state.

Registration follows this selection order:

1. Use the stored worker when it belongs to the calling thread.
2. Otherwise, use a driver for the calling thread when one exists.
3. Otherwise, use the worker stored in the clone.

This rule supports two kinds of use:

- A task on an Arty worker registers with that worker's driver.
- An external thread that owns a context clone can use the clone's stored worker.

A context can move to another worker through Arty's thread-aware relocation. Relocation changes the worker selected for new registrations when the destination already has a Mio driver. If the destination has no driver, the context keeps its previous worker assignment.

Relocation never moves an existing registration. A registered source stays attached to the driver and worker that created it. Application state can move while the source remains at its original registration site.

This split produces two separate lifetimes:

- The task context and surrounding application state can move.
- The registered endpoint remains linked to its original driver.

## Driver roles

Arty assigns one I/O context type the primary driver role when that type is the first I/O context registered in the runtime. Later context types receive the secondary role.

A primary driver may wait for operating-system I/O on its Arty worker. Mio can therefore block that worker's driver cycle for the worker's permitted wait duration.

A secondary driver must not block its Arty worker. It uses a helper thread to wait for Mio events. The helper reports events to the worker and wakes the worker for dispatch.

Applications do not configure the role. `arty_mio` provides the same registration and readiness behavior for both roles.

## Registration

`MioContext::register` consumes a Mio source and an `Interest` value. On success, it returns `Registered<S>`.

`Registered<S>` owns the source and provides shared and exclusive references to it. The source is not stored behind a mutex. Application code controls source access through ordinary Rust ownership.

Registration consumes ownership even when it fails. A failed registration therefore releases the source rather than returning it to the caller.

Registration runs through a cloned Mio registry on the thread that calls `MioContext::register`. Dropping the registration also deregisters on the thread that drops it, while the driver remains open.

## Read and write operations

Callers use this operation pattern:

1. Attempt the native operation.
2. Use the result when the operation succeeds or returns a terminal error.
3. After `WouldBlock`, wait for the matching readiness direction.
4. Retry the native operation after readiness arrives.

Example:

```rust
loop {
    match registration
        .source_mut()
        .map_err(io::Error::other)?
        .recv(&mut buffer)
    {
        Ok(length) => return Ok(length),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            std::future::poll_fn(|cx| {
                registration.poll_read_ready(cx)
            })
            .await
            .map_err(io::Error::other)?;
        }
        Err(error) => return Err(error),
    }
}
```

Readiness is a hint, not completion. The operating-system state can change after Mio reports an event. A retry can therefore return `WouldBlock` again.

A registration retains one pending readiness signal for reads and one for writes. A signal received before the caller begins waiting remains available for a later poll.

Repeated events for the same direction coalesce. Read readiness and write readiness do not replace or consume each other.

## Cancellation

Waiting for readiness does not give ownership of the registration to one future.

If an operation stops waiting, the caller can:

- Keep the registration and start another operation.
- Reuse the source later.
- Drop the registration and end its driver lifetime.

The crate does not impose a cancellation policy. Protocol and application code choose how to handle a cancelled operation.

## Failure policy

The design separates three kinds of failure.

### Operation failure

A read, write, or endpoint-specific failure belongs to the operation. `arty_mio` does not classify, retry, or translate it.

### Registration failure

A registration failure belongs to the registration call. The caller receives an `io::Error`.

Examples include:

- Mio rejecting the source.
- A driver closing during registration.
- An unattached low-level context.
- Token-space exhaustion.

Because `Drop` cannot return an error, a deregistration failure is recorded as a driver failure and reported on a later driver cycle.

### Driver failure

A driver failure affects every task that depends on the worker's driver. Examples include:

- A Mio poll error.
- A recorded deregistration failure.
- A secondary helper failure.
- A secondary helper that fails to stop within its shutdown limit.
- A registration-state cleanup failure.

Arty treats a driver failure as a runtime failure and begins coordinated runtime shutdown.

Shutdown closes readiness for live registrations. It does not fabricate a successful readiness result. A registration can consume one readiness signal that arrived before closure. After that signal is consumed, later readiness polls return `RegistrationClosed`.

## Shutdown

Driver shutdown follows this order:

1. Remove the worker from the context's worker lookup.
2. Reject new registrations.
3. Wait for native registration and deregistration calls already in progress.
4. Close readiness for live registrations.
5. Stop the primary poller or the secondary helper thread.
6. Report any cleanup failure.

Shutdown does not take or drop source objects. Each `Registered` owner retains its source and drops it on its own thread.

A closed registration rejects new source access. Readiness already recorded before shutdown remains available once. Subsequent waits report closure.

Secondary-driver shutdown gives its helper thread a finite time to stop. A helper that exceeds that limit produces a driver failure.

## Diagnostics

Applications can provide an `observed::Sink` through `MioOptions`.

The crate reports lifecycle and failure boundaries that Arty or an operator must observe:

- Driver creation and startup.
- Driver cycles.
- Driver shutdown.
- Driver failure.
- Source registration and deregistration failure.
- Context use without an attached driver.

The default sink is a no-op sink. Successful registration, successful I/O, readiness delivery, and normal polling do not emit events.

## Ownership principles

The design uses explicit ownership boundaries:

- The caller owns endpoint and protocol state.
- `Registered<S>` owns the source while the registration remains live.
- The driver owns native registration metadata and readiness state.
- Arty owns driver creation, progress, failure, and shutdown.
- A moved context selects the driver for future registrations.
- Existing registrations remain with their original driver.

Driver state can synchronize across threads. Source state does not use a driver mutex. Source synchronization, when needed, remains the caller's responsibility.

## Design principles

- Keep endpoint state with the caller.
- Keep protocol policy outside the driver.
- Deliver native readiness on the source's worker.
- Treat readiness as a hint rather than completion.
- Keep read and write progress independent.
- Preserve equivalent public behavior for primary and secondary drivers.
- Use explicit Rust ownership for source lifetime.
- Return local operation and registration failures to their callers.
- Promote driver failures to runtime shutdown.
- Emit diagnostics at lifecycle and failure boundaries, not on the normal I/O path.
