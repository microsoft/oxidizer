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

`MioContext` is a cloneable, `ThreadAware` handle with shared worker-driver
lookup and a retained driver fallback. Registration checks the calling thread's
active driver first. It uses the retained driver only when the calling thread
has no initialized driver.

Relocation uses a nonblocking lookup for the destination worker's driver. The
context keeps its prior retained driver if the destination has no initialized
driver or if the lookup is contended.

Arty initializes each worker driver lazily when that worker first requests
`Io::context::<MioContext>`. A `MioContext` relocated to another worker in the
same runtime can therefore use its retained fallback until that destination
worker requests `MioContext`.

## Source ownership

`MioContext::register` takes ownership of a `Source + Send + 'static` and returns
a `Registered<S>` that wraps the source with its registration metadata.

The owner of the registration can borrow the source to perform I/O operations on it.
The source and any associated I/O resources are released when the owner drops the registration.

Errors that occur while creating a registration are non-fatal. Native
registration I/O errors and token exhaustion return `RegisterError` without
failing the driver. Fatal post-registration driver or bookkeeping failures
record a driver failure and terminate the Arty runtime. These failures include
native source deregistration errors when the owner drops a `Registered<S>`.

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
