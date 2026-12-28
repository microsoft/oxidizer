# `arty_mio` design

`arty_mio` is an I/O subsystem implementation for the Arty asynchronous runtime
using the Mio I/O API. It integrates Mio readiness notifications without
wrapping sockets in runtime-owned asynchronous I/O types.

## Concepts

- **Arty worker**: A dedicated thread that executes asynchronous tasks of an
  Arty runtime and is associated with at most one `arty_mio` event driver.
- **`arty_mio` event driver**: A mechanism that processes notifications from
  the Mio I/O API for a set of registrations and notifies asynchronous tasks
  of readiness changes.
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

Arty initializes drivers lazily per worker. Libraries built on `arty_mio` should
store the `arty::io::ContextHandle<MioContext>` returned by `arty::io::Io::context`
inside their `ThreadAware` endpoints and clients rather than unwrapping a bare
`MioContext`. When an endpoint relocates to another worker in the same runtime,
`ContextHandle<MioContext>` initializes that worker's driver if needed and
switches to it so subsequent registrations attach to the destination worker.
Existing `Registered<S>` handles remain with their original driver.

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

Read and write readiness are tracked independently, and each direction stores
at most one pending waiter at a time. Readiness methods (`read_ready`,
`write_ready`, `poll_read_ready`, and `poll_write_ready`) require `&mut self`
so the Rust borrow checker statically prevents concurrent waiters on the same
`Registered<S>`. Callers that drive both directions simultaneously (for
example, a custom full-duplex `Future` over one socket) can interleave
`poll_read_ready` and `poll_write_ready` without one direction disturbing the
other. Re-polling a direction with a new waker replaces the stored waker for
that direction.

Callers follow a try-then-wait loop:

1. Attempt the I/O operation on the borrowed source.
2. If the operation returns `io::ErrorKind::WouldBlock`, use `.await` to wait
   for readiness on that specific I/O direction.
3. Once readiness is achieved, retry the operation.

Readiness is strictly a potential progress hint, not an operation result. Spurious
readiness signals can occur and a retry may encounter `WouldBlock` again.

## Shutdown

Driver shutdown terminates all registrations.

Once shutdown has started, new registrations fail with `RegisterError`, and
source borrows (`source()` and `source_mut()`) and readiness waits fail with
`RegistrationClosed`. Source borrows already acquired before driver shutdown
may continue to be used for their normal Rust lifetime.

Shutdown is eventually consistent. Ongoing awaits may still complete with `Ok(())`
during or shortly after shutdown.
