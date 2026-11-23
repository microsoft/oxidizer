# `arty_mio` design

This document defines the visible behavior of `arty_mio`.
[implementation.md](implementation.md) describes the internal design and the reasons for it.

## Purpose

`arty_mio` connects Mio to the Arty runtime.
Mio watches operating-system I/O sources and reports when an operation can continue.
Arty runs application tasks on runtime workers.
This crate lets an Arty task register an I/O source and wait for Mio readiness.

An I/O source is an object that implements `mio::event::Source`.
A Mio poller watches registered sources and returns their readiness events.
A registration binds one source to one Mio poller.
Readiness is a hint that a read or write operation can make progress.
The operation still needs to handle `WouldBlock` and partial completion.

## Public workflow

An application gets `MioContext` through an Arty task context:

```rust,no_run
use arty::task::Context;
use arty_mio::{MioContext, MioOptions};
use mio::Interest;

fn register_socket(context: &Context, socket: mio::net::TcpStream) {
    let mio = context
        .io()
        .context::<MioContext>(&MioOptions::default());
    let _registration = mio
        .register(socket, Interest::READABLE | Interest::WRITABLE)
        .expect("the worker has an active Mio driver");
}
```

Arty creates one `MioContext` type registration for the runtime.
The first call supplies the `MioOptions` value for that runtime.
Later calls return clones of the same registered context.
They do not replace the `MioOptions` value from the first call.

Arty creates a driver when a worker first requests the context.
The requesting worker receives a ready context before the call returns.
Other workers create their own drivers when they first request the context.

## Worker affinity

`MioContext` follows Arty's thread-aware data model.
A context clone retains a worker route.
A relocation changes the route used for later registrations.
Existing registrations stay on the Mio poller that first registered them.

This rule keeps a running source stable when application state moves to another
worker.
The owner can drop or use the source independently from context relocation.

The context can register a source on the calling thread when that thread has an
active worker.
If the calling thread does not have a worker, the context uses its retained worker
route.
Registration fails with `NotConnected` when the context has no route.
Registration fails with `BrokenPipe` when the selected driver closed.

## Source ownership

`MioContext::register` accepts an owned source.
The source type must implement `mio::event::Source`, implement `Send`, and live
for `'static`.
The returned `Registered<S>` value owns that source.
The driver owns the readiness state and the Mio token.
The driver does not own the source.

The caller gets shared or exclusive references through `source` and
`source_mut`.
The source is not stored behind a mutex.
This design keeps normal operating-system I/O calls direct.
It also lets the caller select any source type that implements Mio's `Source`
trait and can move between threads.

Dropping a registration deregisters the source on the thread that drops it.
The Mio registry clone makes this operation valid away from the poll thread.
The source then drops on the caller's thread.

## Readiness

Call `poll_read_ready` after a read returns `WouldBlock`.
Call `poll_write_ready` after a write returns `WouldBlock`.
Each method takes a task context and returns `Poll<Result<(), RegistrationClosed>>`.

Read and write readiness remain independent.
Repeated signals for one direction coalesce into one ready result.
Only the latest waiter for each direction receives a wake.
A caller can poll before an event arrives or after an event arrives.

Mio readiness is only a hint.
A woken operation can still return `WouldBlock`.
The caller must retry the operation and wait again.

Error, read-closed, and write-closed events wake both directions.
Priority and asynchronous I/O events follow Mio's signal mapping.
The implementation applies the same mapping to primary and secondary drivers.

## Driver roles

Arty assigns one of two driver roles to a worker.
The role comes from Arty's I/O host.
Applications do not select the role through `MioOptions`.

A primary driver calls `mio::Poll::poll` from the Arty worker cycle.
A secondary driver uses a helper thread for the blocking poll call.
The helper thread queues readiness and wakes the Arty worker.

Both roles expose the same registration and readiness behavior.
Both roles can start, stop, fail, and report telemetry.

## Shutdown

Driver shutdown closes every live registration.
It wakes read and write waiters.
Pending readiness remains observable once after shutdown.
The next poll returns `RegistrationClosed`.

Shutdown does not take or drop a registered source.
The `Registered<S>` owner keeps the source until it drops the value.
The `source` and `source_mut` methods reject access after closure.

Normal registration drop deregisters the source.
Registration drop after driver shutdown only closes local readiness state.
The native poller no longer exists at that point.

## Errors and telemetry

Registration returns `std::io::Error` when Mio rejects the source or the
context cannot route it.
Readiness returns `RegistrationClosed` after the driver closes.
Registration failure remains local to that call.
A driver cycle or shutdown failure reaches the Arty I/O host and starts runtime
shutdown.

`MioOptions` accepts an `observed::Sink`.
The default sink records no events.
The crate emits events for driver lifecycle, driver failure, source
registration failure, source deregistration failure, and context attachment
failure.
It does not emit events for successful registration, ordinary readiness, or
ordinary I/O.

## Scope boundaries

`arty_mio` does not open sockets, resolve names, parse network protocols, or
perform TLS.
It does not execute application I/O operations for the caller.
It supplies source registration and readiness.

The crate does not expose a public interest-change API.
It does not expose driver capacity or poll timing as configuration.
It does not add a custom future type for each operation.

## Design principles

- Keep source ownership with application code.
- Keep registry and readiness state with the worker driver.
- Treat readiness as a hint, not as proof of completion.
- Give read and write operations independent wait states.
- Keep primary and secondary drivers behaviorally equivalent.
- Wake the Arty worker only when new readiness or driver failure requires it.
- Keep successful I/O free from telemetry work.
