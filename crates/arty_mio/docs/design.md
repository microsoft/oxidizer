# `arty_mio` design

`arty_mio` integrates Mio's I/O readiness notifications into the Arty async
runtime without wrapping sockets in runtime-owned async I/O types.

## Concepts

- **Arty worker**: A dedicated thread that executes async tasks of an Arty runtime
  and is associated with at most one driver.
- **Driver**: A mechanism that processes Mio-issued notifications for a specific
  set of registrations and notifies async tasks of readiness changes.
- **Source**: Any Mio `Source` (such as a TCP or UDP socket) whose I/O readiness
  the operating system can report.
- **Readiness**: An operating-system hint indicating that an I/O operation in a
  given direction has the potential to make progress if attempted.
- **Registration**: A `Registered<S>` handle that associates a source with a driver
  that is observing its readiness notifications.

## Purpose

Mio exposes a readiness-based I/O model. Sources have an API that allows the caller
to attempt an operation, which may fail due to lack of readiness, after which the
caller is expected to retry when readiness is achieved.

A registration allows an async task to use `.await` to suspend the task until
readiness is achieved. The ultimate purpose of this package is to enable Arty
async tasks to perform this await.

## Each worker has its own driver

Every Arty worker gets its own driver. One driver services registrations of one worker.

## Context and Arty workers

`MioContext` is a cloneable, `ThreadAware` handle that is associated with a single driver.
Any new registrations created through a context are bound to the associated driver.

The driver association is updated whenever the context is relocated to a new thread,
always referencing the driver instance local to the new thread.

If the new thread does not have an associated driver, the `MioContext` keeps its old
association. This is an unlikely edge case but may happen if the new thread is from a
different instance of the Arty runtime that has not registered `arty_mio`.

## Source ownership

`MioContext::register` takes ownership of a `Source + Send + 'static` and returns
a `Registered<S>` that wraps the source with its registration metadata.

The owner of the registration can borrow the source to perform I/O operations on it.
The source and any associated I/O resources are released when the owner drops the registration.

## Readiness contract

Read and write readiness are tracked independently. Each direction supports at
most one pending waiter at a time, allowing full-duplex protocols to wait on
read and write readiness concurrently without interfering with one another.

Callers follow a try-then-wait loop:

1. Attempt the I/O operation on the borrowed source.
2. If the operation returns `io::ErrorKind::WouldBlock`, use `.await` to wait
   for readiness on that specific I/O direction.
3. Once readiness is achieved, retry the operation.

Readiness is strictly a potential progress hint, not an operation result. Spurious
readiness signals can occur and a retry may encounter `WouldBlock` again.

## Shutdown

Driver shutdown terminates all registrations.

Once shutdown has started, new registrations fail with `RegisterError`
and operations on existing registrations (e.g. `source_mut()` borrows)
fail with `RegistrationClosed`. Source borrows already acquired before driver
shutdown may continue to be used for their normal Rust lifetime.

Shutdown is eventually consistent. Ongoing awaits may still complete with `Ok(())`
during or shortly after shutdown.
