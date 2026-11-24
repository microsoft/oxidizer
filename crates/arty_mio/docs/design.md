# `arty_mio` design

This document defines the visible behavior of `arty_mio`.
[implementation.md](implementation.md) describes the internal design and the reasons for it.

## Terms

An I/O context gives an application access to one I/O library through Arty.
A driver advances I/O operations for one async worker.
A driver role tells the driver whether it can wait on its worker.
The primary role can wait on the worker.
The secondary role cannot wait on the worker.
An I/O source is an object that provides operating-system I/O readiness.
A registration connects one source to one worker driver.
A token identifies one registration.
Interest selects the readiness events that a registration requests.
Readiness reports that an operation can try to make progress.
A wake tells a waiting async task to try again.
A driver cycle is one call that advances the driver's operations and completions.

## Purpose

`arty_mio` connects Mio to the Arty runtime.
Mio watches operating-system I/O sources and reports when an operation can continue.
Arty runs application tasks on runtime workers.
This crate lets an Arty task register an I/O source and wait for readiness.

An I/O source implements `mio::event::Source`.
Readiness is a hint.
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

Arty registers one `MioContext` type for the runtime.
The first call supplies the `MioOptions` value for that runtime.
Later calls return clones of the same registered context.
They do not replace the `MioOptions` value from the first call.

Arty creates a driver when a worker first requests the context.
The requesting worker receives a ready context before the call returns.
Other workers create their own drivers when they first request the context.

## Worker affinity

`MioContext` follows Arty's thread-aware data model.
A context clone stores the Arty worker that owns its driver.
A relocation changes the stored worker used for later registrations.
Existing registrations stay on the driver that first registered them.

This rule keeps a running source stable when application state moves to another
worker.
The owner can drop or use the source independently from context relocation.

When the calling thread is an Arty worker with a Mio driver, registration uses
that driver's state.
On another thread, registration uses the driver for the worker stored by the
context clone.

The normal Arty workflow always returns an attached context.
`Context::io().context` does not return until Arty creates the requesting
worker's driver.
A caller can instead create a fresh `MioContext` with `IoContext::new`.
That direct construction runs before Arty attaches a driver.
Registration then returns `NotConnected` when the calling thread also has no
Mio driver.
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
The deregistration and source drop both run on that thread.

## Readiness

Call `poll_read_ready` after a read returns `WouldBlock`.
Call `poll_write_ready` after a write returns `WouldBlock`.
Each method takes a task context and returns `Poll<Result<(), RegistrationClosed>>`.

Read and write readiness remain independent.
Repeated signals for one direction coalesce into one ready result.
Only the task that most recently started waiting for each direction receives a
wake.
A caller can poll before an event arrives or after an event arrives.

Mio readiness is only a hint.
A woken operation can still return `WouldBlock`.
The caller must retry the operation and wait again.

Error, read-closed, and write-closed events wake both directions.
Priority, AIO, and LIO events follow the same documented mapping in the
`mio` event contract.
The implementation applies the same mapping to primary and secondary drivers.

## Driver roles

Arty assigns one of two driver roles to a worker.
The Arty runtime supplies the role.
Applications do not select the role through `MioOptions`.

A primary driver waits for I/O on the Arty worker.
A secondary driver cannot wait on the Arty worker.
It uses a helper thread to wait for readiness.
The helper thread queues readiness and wakes the Arty worker.

Both roles expose the same registration and readiness behavior.
Both roles can start, stop, fail, and report telemetry.

## Shutdown

Driver shutdown closes every live registration.
It wakes tasks that wait for read or write readiness.
Pending readiness remains observable once after shutdown.
The next poll returns `RegistrationClosed`.

Shutdown does not take or drop a registered source.
The `Registered<S>` owner keeps the source until it drops the value.
The `source` and `source_mut` methods reject access after closure.

Normal registration drop deregisters the source.
Registration drop after driver shutdown only closes local readiness state.
The driver no longer accepts readiness events at that point.

## Errors and telemetry

Registration returns `std::io::Error` when Mio rejects the source or the
context has no driver on the calling thread or stored worker.
Readiness returns `RegistrationClosed` after the driver closes.
Registration failure remains local to the operation.
A driver cycle or shutdown failure reaches the Arty runtime and starts runtime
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
It does not expose event capacity or I/O wait duration as configuration.
It does not add a custom future type for each operation.

## Design principles

- Keep source ownership with application code.
- Keep registration and readiness state with the worker driver.
- Treat readiness as a hint, not as proof of completion.
- Give read and write operations independent wait states.
- Keep primary and secondary drivers behaviorally equivalent.
- Wake the Arty worker only when new readiness or driver failure requires it.
- Keep successful I/O free from telemetry work.
