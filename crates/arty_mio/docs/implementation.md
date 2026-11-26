# `arty_mio` implementation

This document explains how `arty_mio` implements the behavior in
[design.md](design.md).
It covers ownership, worker selection, event dispatch, shutdown, and testing.

## Terms

The design document defines I/O context, driver, driver role, registration,
and readiness.
This guide uses these additional implementation terms:

- A poller is the concrete `mio::Poll` object that waits for operating-system events.
- A registry is the Mio object that registers and deregisters sources.
- A token identifies a registration in a Mio event.
- A registration entry stores the readiness state and waiters for one source.
- A waiter is the latest task waker for one readiness direction.
- Worker state contains the registry, registrations, failures, and worker identity.
- An owner waker wakes the Arty worker that owns a driver.
- A poll waker interrupts a waiting Mio poller.

## Module layout

The crate separates its roles into these modules:

- `context.rs` exposes `MioContext` and implements Arty's `IoContext`.
- `driver/mod.rs` owns each worker's Mio lifecycle.
- `driver/primary.rs` polls on an Arty worker.
- `driver/secondary.rs` polls on a helper thread.
- `registration.rs` owns source readiness and registration lifetime.
- `worker.rs` stores driver state by Arty worker and manages tokens,
  registrations, and failures.
- `telemetry.rs` converts lifecycle and failure data into observed events.
- `options.rs` stores the telemetry sink.

This split keeps Arty integration separate from Mio event processing.
It also lets tests exercise worker state and readiness without a complete
network stack.

## Arty integration

`MioContext` implements `arty_io_core::IoContext`.
Its `new` method creates one shared `ContextState`.
Its `driver` method creates a `MioDriver` for the worker supplied in
`DriverOptions`.

Arty relocates the context before it asks for a driver.
`MioContext::relocate` finds a known `WorkerState` for the destination.
It keeps the previous stored worker when that destination has no driver.
Driver creation stores the new worker in the context.

`ContextState` maps `ThreadId` values to `Arc<WorkerState>` values.
The map uses a mutex because contexts and external threads can access worker
lookups.
The runtime keeps the driver in the I/O host for that worker.
The context keeps a reference to worker state, not the driver itself.

## Driver construction

`MioDriver::new` runs on the worker named by `DriverOptions`.
It rejects construction on another thread.
This check prevents a Mio poller from binding to the wrong worker.

A primary driver creates a `mio::Poll` in the worker constructor.
A secondary driver starts a named helper thread.
The helper thread creates its poller and sends the cloned registry and
poll waker back to the worker.
Construction waits for that startup message.

Both modes create one `WorkerState`.
The state receives the cloned registry, owner waker, worker identity, and
telemetry sink.
The context installs the state before the driver returns.
If installation fails, construction closes registrations, stops a secondary
thread, and reports a driver error.

## Poll wake path

`PollWake` owns a `mio::Waker`.
It reserves `Token(usize::MAX)` for poll interruption.
The driver exposes a standard task `Waker` backed by `PollWake`.
Arty can wake the driver without sending through the task scheduler.

The primary driver removes the reserved wake event from user event processing.
The secondary helper also removes that event.
Successful registry operations do not wake the Arty worker that owns the
driver.
They already return to code that can continue without an extra worker cycle.

`PollWake::deactivate` removes the native waker before driver drop.
Cloned task wakers can outlive the driver, but they become inert.

## Primary event loop

The primary driver owns:

- One Mio `Events` buffer with capacity 1,024.
- One pending event queue.
- One dispatch batch buffer.
- One resolved registration buffer.

Each cycle first dispatches queued events.
The cycle processes at most 256 events.
If events remain, it wakes the Arty worker and returns without entering
another blocking poll.

If the cycle processed some queued events, it polls with a zero timeout.
If the Arty cycle allows an infinite wait, it polls with no timeout.
Otherwise, it passes Arty's `max_wait` value to Mio.

The dispatch limit prevents one event burst from consuming an unbounded Arty
cycle.
The larger event buffer gives Mio room to collect an operating-system batch.
Both driver modes use the capacity and completion budget above.

## Secondary event loop

The secondary helper thread owns the native `mio::Poll`.
It waits for events and copies them into a shared queue.
It then pauses.
It wakes the Arty worker so that the worker can dispatch the queued events.

The worker drains at most 256 events per cycle.
When the queue becomes empty, it signals the helper thread to resume polling.
If more events remain, the worker wakes itself for another cycle.

This pause prevents the helper from building an unbounded event queue while the
Arty worker runs other work.
It also updates source readiness during an Arty worker cycle.

The helper stores its first fatal `io::Error` in shared state.
It wakes the worker after failure.
The next cycle returns that error as a driver error.

Shutdown sets a shared stop flag and wakes the poller.
The Arty worker waits up to one second for the helper to finish.
A timeout becomes a `DriverError`.
A helper panic becomes a `DriverError`.
After the thread stops, shutdown returns any recorded helper or registration
failure.

## Registration ownership

`Registered<S>` stores:

- The owned Mio source.
- One `Arc<WorkerState>`.
- The source token.
- One `Arc<RegistrationEntry>`.

`WorkerState` stores the registration entries, but it does not store the
sources.
This ownership split lets the driver close readiness without accessing user
source data.
It also keeps the source's destructor on the caller's drop thread.

Each source receives a monotonic token.
The implementation refuses to allocate the reserved wake token.
Token exhaustion returns an `io::Error`.

## Registration race control

`WorkerState::begin_registration` adds the entry to a token map and increments
an active-operation count.
Mio registration runs after the map insertion.
`finish_registration` removes the entry if the driver closed during the Mio
call.
An operation guard decrements the active count on every exit path.

Shutdown sets the worker's registration state to closed.
It waits for the active-operation count to reach zero.
It then drains entries and closes their readiness.
This order prevents a source from becoming registered after readiness closes.

If registration fails, the code removes the entry, closes it, reports telemetry,
and returns the error.
If shutdown won the race, the code deregisters the newly registered source and
returns `BrokenPipe`.

Normal registration drop calls `begin_deregistration`.
It removes the entry and performs the Mio deregistration through the cloned
registry.
Shutdown can race this drop.
Once shutdown closes the registration state, a later drop skips native
deregistration because the driver already owns the closed poller lifecycle.

## Readiness state

`RegistrationEntry` owns a mutex-protected state:

- One read-ready bit.
- One write-ready bit.
- One latest read waiter.
- One latest write waiter.
- One closed bit.

The code also stores a closed flag in an atomic.
That flag lets read-only source access reject work after shutdown before it
locks the readiness state.

Event flags map to read or write signals.
Readable and priority events wake reads.
Writable events wake writes.
Error and close events wake both directions.
Mio's AIO and LIO events also follow the read and write mapping used by this
crate.

The poll methods consume only their direction's ready bit.
They store the newest waker only when it differs from the old one.
They release the mutex before they wake a task.

The ready check runs before the closed check.
This rule lets a caller consume readiness that arrived before shutdown.
After that ready value is consumed, the next poll returns `RegistrationClosed`.

## Failure handling

Registration failure returns directly to the caller.
It records source-failure telemetry once per operation category and worker.

Deregistration failure cannot return through `Drop`.
The worker state records the first failure, wakes the Arty worker, and reports
telemetry.
The next `execute_cycle` returns that failure to the Arty runtime.
Arty then starts runtime shutdown.

The helper thread stores poll errors in shared state and wakes the Arty
worker.
Shutdown checks both the worker failure and helper failure before it completes.
The driver reports each lifecycle failure at its first visible boundary.

The owner waker and poll waker are outside the worker's shutdown state.
This separation lets cleanup and failure delivery finish without locking them
into shutdown state.

## Telemetry

Telemetry types classify data with `data_privacy`.
The event set contains:

- Driver start, stop, and failure.
- Source registration and deregistration failure.
- Context attachment failure.

Each driver failure carries a role, worker ID, operation, error kind, and
error message.
Atomic guards coalesce repeated registration and deregistration failure
events.
Attachment failure uses a separate guard.

The default `MioOptions` value uses `observed::Sink::noop`.
This keeps normal users free from telemetry configuration.
Applications that need diagnostics pass a real sink.

## Testing strategy

Public integration tests cover source ownership, readiness, relocation,
registration and deregistration threads, and shutdown races.
Driver unit tests cover event budgets and helper-thread failures.
Telemetry tests verify event names, dimensions, and coalescing.

The integration target uses real loopback UDP and TCP endpoints.
The UDP case sends a request datagram and receives a response datagram through
the Arty context.
The TCP case registers a listener, accepts a connection, reads until the client
half-closes the stream, writes a response, and verifies the final EOF on the
standard client endpoint.
These cases exercise the public Arty context path, Mio registration, operating
system readiness, source I/O, and source closure together.
They use scripted `Source` implementations for thread and failure contracts.
They avoid a global Mio test state.
The suite does not test regular files.
Mio does not provide a portable readiness model for those files.

Benchmarks cover:

- Driver event dispatch.
- Registration and deregistration.
- Direct source access.

These benchmarks keep the ownership and readiness paths measurable without
real network timing.
