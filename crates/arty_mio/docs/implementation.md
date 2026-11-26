# `arty_mio` implementation

This guide describes how `arty_mio` implements the behavior defined in [design.md](design.md).

## Implementation terms

The design document defines the main concepts. This guide adds the following implementation terms:

- A poller is a `mio::Poll` object that waits for operating-system events.
- A registry is a Mio `Registry` that adds and removes native sources.
- A token maps a Mio event to one registration.
- A registration entry stores readiness, waiters, and closure state.
- A waiter is the latest task waker stored for one readiness direction.
- Worker state contains the worker identity, registry clone, registrations, and recorded failure.
- The owner waker wakes the Arty worker that owns a driver.
- The poll waker interrupts a Mio poller through Mio's native wake mechanism.
- A completion budget limits the number of events dispatched in one Arty cycle.

## Module layout

The crate separates its responsibilities into these modules:

- `context.rs` exposes `MioContext` and implements Arty's `IoContext`.
- `driver/mod.rs` owns the driver lifecycle and selects a driver role implementation.
- `driver/primary.rs` polls Mio directly on an Arty worker.
- `driver/secondary.rs` polls Mio on a helper thread.
- `driver/poll_wake.rs` adapts Mio wake notifications to a task waker.
- `registration.rs` owns source access, readiness state, and registration lifetime.
- `worker.rs` owns registration identity, worker lookup, operation coordination, and failures.
- `telemetry.rs` emits lifecycle and failure events.
- `options.rs` stores the telemetry sink.

This division keeps Arty integration separate from native event processing. It also allows readiness and synchronization tests to use scripted sources without a complete protocol stack.

## Context construction

`MioContext` implements `arty_io_core::IoContext`.

`IoContext::new` creates shared `ContextState`. Every clone of the context shares this state. The state contains:

- A map from worker thread identity to `Arc<WorkerState>`.
- The telemetry sink.
- A flag that limits repeated unattached-context diagnostics.

Arty relocates the context to a requesting worker before it asks the context to create a driver. `MioContext::relocate` looks up the destination worker in the shared map.

When the destination has a driver, relocation stores that destination's `WorkerState`. When it does not, the context keeps its previous worker. This behavior allows relocation after initial initialization to remain a driver-selection hint rather than a hard transfer of endpoint state.

## Driver creation

`MioDriver::new` must run on the thread named by `DriverOptions`. A call from another thread fails. This check prevents the native poller from being associated with the wrong worker.

### Primary construction

A primary driver:

1. Creates `mio::Poll`.
2. Creates the `PollWake` object from the poller's registry.
3. Clones the Mio registry for registration calls.
4. Creates one `WorkerState`.
5. Installs that state in `ContextState`.

The poller stays on the Arty worker.

### Secondary construction

A secondary driver:

1. Starts the named `arty-mio-secondary` helper thread.
2. Waits for the helper to create `mio::Poll`.
3. Receives the helper's poll waker and cloned registry.
4. Creates one `WorkerState`.
5. Attaches that worker state to the helper.
6. Installs the worker state in `ContextState`.

Driver construction waits for the secondary helper's startup message. The driver therefore returns only after its polling mechanism exists.

If worker installation fails, construction closes registrations, stops a secondary helper, deactivates the poll waker, and returns a `DriverError`.

## Poll wake handling

`PollWake` owns a `mio::Waker` and implements the standard task `Waker` protocol.

It reserves `Token(usize::MAX)` for poll interruption. Neither driver dispatches an event with that token as user readiness.

Arty uses the exposed task waker to interrupt a blocked poll. Registry operations do not wake the owner through this path because the code that registered or deregistered a source is already able to continue.

`PollWake::deactivate` removes the native waker during driver destruction. Task waker clones can outlive the driver, but a deactivated waker no longer interrupts a poller.

## Primary event loop

The primary driver owns reusable storage for:

- A Mio event buffer with capacity `1,024`.
- A pending event queue.
- One dispatch batch buffer.
- One token-to-registration resolution buffer.

Each cycle begins by dispatching pending events. Dispatch processes at most `256` events.

If pending events remain after one batch:

- The driver wakes its Arty worker.
- It returns without entering another blocking poll.

The dispatch budget bounds how much readiness work one Arty cycle can perform. The larger Mio buffer lets one native poll collect a larger operating-system event batch.

After pending dispatch, the poll timeout is selected as follows:

- If the cycle already dispatched pending events, use a zero timeout.
- If Arty allows an unlimited wait, poll without a timeout.
- Otherwise, pass Arty's `max_wait` value to Mio.

An `Interrupted` poll result ends that cycle without error. Other poll errors become `DriverError` values.

Wake-token events are removed before user event processing. All remaining events enter the pending queue. The driver dispatches one batch and wakes the worker again when pending events remain or the Mio event buffer was filled.

## Secondary event loop

The secondary helper owns the native Mio `Poll`.

The helper loops as follows:

1. Wait for the attached worker or shutdown.
2. Stop if shutdown was requested.
3. Poll Mio without a timeout.
4. Copy non-wake events into the shared event queue.
5. Mark the queue paused when it contains events.
6. Wake the Arty worker.
7. Wait until the worker has drained the queue.

The helper therefore cannot continually append events while the Arty worker handles other work.

During each Arty cycle, the secondary driver drains at most `256` events. If events remain, it wakes the worker for another cycle. If the queue becomes empty, it marks the helper resumable and signals the helper's condition variable.

The helper stores its first fatal I/O error and wakes the worker. The next cycle transfers that error into Arty's driver cycle as a `DriverError`.

## Registration identity

Every source receives a monotonically increasing Mio token. Allocation starts at zero and stops before the reserved wake token.

If no source token remains, allocation returns an I/O error. Allocated tokens are not reused after deregistration or failed registration.

`Registered<S>` stores:

- The owned Mio source.
- `Arc<WorkerState>`.
- The assigned token.
- `Arc<RegistrationEntry>`.

`WorkerState` stores only registration metadata. It does not store source objects. This separation supports two requirements:

- The driver can close readiness without touching application-owned source state.
- The source is destroyed on the thread that drops the registration.

The source remains behind ordinary Rust references rather than a mutex.

## Registration and shutdown coordination

`WorkerState::begin_registration` performs these actions under its registration mutex:

1. Reject the operation when registration state is closed.
2. Increment the active native-operation count.
3. Insert the entry in the token map.

The native Mio registration call runs after this state transition.

On return, `finish_registration` decides whether the registration remains active. It requires:

- The native registration call to have succeeded.
- Registration state to remain open.
- The token map to still reference the same entry.

When registration fails:

1. The token-map entry is removed.
2. Readiness is closed.
3. Failure telemetry is emitted.
4. The source is released as the function returns.

If shutdown wins after Mio accepted the source, the registration call deregisters the newly registered source and returns `BrokenPipe`. A deregistration failure from this cleanup path is also recorded as a driver failure.

A small guard decrements the active native-operation count on every exit path. This includes errors and unwinding-free early returns.

## Deregistration

Normal registration drop follows this sequence:

1. Remove the matching entry while incrementing the active-operation count.
2. Call `Registry::deregister` through the cloned registry.
3. Record a deregistration failure if Mio rejects the call.
4. Close readiness.
5. Finish the active operation.

A native deregistration failure cannot escape `Drop`. `WorkerState` therefore records the first failure and wakes the Arty worker. The next driver cycle returns that failure to Arty.

Shutdown may race with drop. After shutdown closes registration state, a later drop does not call native deregistration. The driver is already tearing down its poller lifecycle. The registration entry still closes, and the owner still drops the source normally.

## Readiness state

`RegistrationEntry` stores readiness state in a mutex:

- One read-ready bit.
- One write-ready bit.
- The latest read waiter.
- The latest write waiter.
- A closed bit.

It also stores an atomic closed flag. `Registered::source` and `Registered::source_mut` check this flag before locking detailed readiness state.

Mio event flags map to readiness directions:

| Mio signal | Read readiness | Write readiness |
|---|---|---|
| Readable | Yes | No |
| Writable | No | Yes |
| Error | Yes | Yes |
| Read closed | Yes | Yes |
| Write closed | Yes | Yes |
| Priority | Yes | No |
| AIO | Yes | Yes |
| LIO | Yes | Yes |

The dispatcher resolves tokens to entries under the registration map lock. It releases that lock before notifying entries. `RegistrationEntry::notify` then:

1. Locks its readiness state.
2. Ignores events after closure.
3. Sets each applicable ready bit.
4. Removes the waiters for applicable directions.
5. Releases the mutex.
6. Wakes the removed waiters.

Waking therefore occurs without holding registration readiness state.

## Readiness polling

`poll_read_ready` and `poll_write_ready` follow the same state rule:

1. Consume this direction's ready bit when one is present.
2. Otherwise, return `RegistrationClosed` when the entry is closed.
3. Otherwise, store the newest waker when it differs from the stored waker.
4. Return `Pending`.

Ready-state checks occur before closure checks. This order permits one readiness signal recorded before shutdown to be consumed after shutdown begins. After that signal is consumed, later polls return `RegistrationClosed`.

Read and write polling consume only their own bit. Repeated signals for one direction coalesce because that direction has only one pending bit.

Waking a task replaces only the waiter for the matching direction. Read and write waiters are independent.

## Context worker selection

Registration chooses a worker through `MioContext::registration_worker`.

The implementation first selects a stored worker when it matches the calling thread. Otherwise, it searches shared context state for a driver created on the calling thread. If neither applies, it uses the worker stored in the clone.

This permits direct registration from:

- The worker that currently owns the task context.
- A worker that has independently initialized a Mio driver.
- An external thread through a clone with a retained worker attachment.

If no worker is available, registration returns `NotConnected` and releases the source.

## Driver failure handling

Source registration failures return to their caller. The worker emits at most one registration-failure event per worker and records the failure for the caller only.

Deregistration failures follow a different path because `Drop` cannot return a result. `WorkerState` stores the first such failure, emits at most one deregistration-failure event per worker, and wakes the owner.

The next `execute_cycle` returns the stored failure. Arty then treats it as a runtime I/O failure and begins shutdown.

The secondary helper also stores only its first failure. Its shutdown path reports failures from:

- The worker state's recorded failure.
- The helper state's recorded failure.
- A helper-thread panic.
- Failure to stop within the shutdown limit.

Driver creation, cycle, and shutdown failures are emitted at the first boundary where that lifecycle phase becomes visible.

## Shutdown

Driver shutdown starts by removing the worker from shared context state. New worker lookups can no longer select it.

`close_registrations` then:

1. Marks registration state closed.
2. Waits until no native registration or deregistration call remains active.
3. Drains all registration entries.
4. Closes each entry and wakes its waiters.

The primary mode returns any failure already recorded by the worker. It then deactivates the poll waker and drops the Mio poller.

The secondary mode:

1. Requests helper shutdown.
2. Wakes the poller.
3. Waits up to one second for completion.
4. Joins the helper.
5. Returns any worker or helper failure.

A timeout or helper panic becomes a `DriverError`.

`MioDriver`'s `Drop` implementation performs the same shutdown path when Arty has not already consumed the driver through `Driver::shutdown`.

## Context and worker state lifetime

The context holds shared `ContextState` and may retain an `Arc<WorkerState>` for a selected worker. Driver shutdown removes that worker from the shared map and closes its registrations.

Existing context clones can outlive the driver. Those clones reject operations after closure because the selected worker state has closed registration readiness.

The driver does not own registration source objects. Dropping a context or driver therefore does not directly drop those endpoints.

## Telemetry

Telemetry records use `data_privacy` classifications:

- Worker, role, operation, and result labels use the Arty system-metadata class.
- Error messages use the I/O driver error-message class.

The event set contains:

| Event | Meaning |
|---|---|
| `arty.mio.driver.started` | A worker driver was created. |
| `arty.mio.driver.failed` | Creation, cycling, or shutdown failed. |
| `arty.mio.driver.stopped` | A driver finished shutdown. |
| `arty.mio.source.operation_failed` | Native registration or deregistration failed. |
| `arty.mio.context.attachment_failed` | Registration used a context with no worker driver. |

Driver events include role and worker identity. Failure events include operation, error kind, and classified error text.

Source registration and deregistration failures are coalesced independently per worker. Attachment failure is coalesced per shared context.

The default `MioOptions` sink is `observed::Sink::noop`. Successful registration, readiness delivery, polling, and endpoint I/O produce no event.

## Testing

Public integration tests cover:

- Source ownership.
- Readiness consumption and coalescing.
- Independent read and write state.
- Waker replacement.
- Relocation and external-thread registration.
- Registration and deregistration on the caller's drop thread.
- Primary and secondary dispatch.
- Shutdown races.
- Pending-readiness consumption before closure.
- Failed registration cleanup.
- Driver-visible deregistration failure.
- Successful TCP and UDP I/O through the public Arty context path.

The network tests use real loopback TCP and UDP endpoints. The TCP test verifies accept, read, half-close, response write, and final EOF. The UDP test verifies request and response datagrams.

Scripted `Source` implementations test thread and failure contracts without a global Mio state. The suite does not test regular files because Mio does not provide a portable readiness model for them.

Unit tests cover:

- Event signal mapping.
- Token reservation and exhaustion.
- Event budgets.
- Secondary event draining.
- Helper-thread and shutdown failures.
- Telemetry dimensions and coalescing.

Benchmarks cover:

- Event dispatch.
- Registration and deregistration.
- Direct source access.

These benchmarks keep synchronization and readiness costs measurable without depending on real network timing.
