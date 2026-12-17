# `arty_mio` implementation

This guide explains how `arty_mio` implements the behavior in
[`design.md`](design.md). It focuses on the choices that protect ownership,
readiness, and shutdown across threads.

## Worker lookup and attachment

All clones of a `MioContext` share a map from Arty worker thread IDs to worker
drivers, and each `MioContext` retains one worker driver directly.

Registration uses the retained worker directly without locking the shared map
on the hot path when that worker is still open. It falls back to looking up the
calling thread's active driver only when no open driver is retained yet.
Context relocation uses a blocking lookup on the shared map to switch the
retained driver to the destination worker's driver when that worker already has
one, so lock contention never silently retains the wrong driver. Because Arty
initializes drivers lazily per worker, higher-level I/O libraries that hold an
`arty::io::Io` handle relocate that handle and call `Io::context::<MioContext>`
during relocation to ensure the destination worker's driver is initialized and
attached.

The worker map protects driver installation, lookup, and removal. Removal uses
the worker's identity, so an old driver cannot remove a newer driver for the
same thread.

## Driver roles, bounded dispatch, and backpressure

Arty gives each worker either a primary or secondary driver role. Both roles
use the same worker state and lifecycle. They differ only in where Mio blocks.

The primary driver polls on the Arty worker thread. The secondary driver cannot
block that thread, so a helper thread performs the blocking poll and hands
events to the worker.

Each worker dispatches at most 256 readiness events in one cycle. The limit
returns control to the Arty executor on a busy system. The primary driver's
native event buffer has the same size. If Mio fills that buffer, the driver
wakes its owner to request another cycle.

The secondary helper uses a larger event buffer and queue. After it queues
readiness, it marks the queue paused and wakes the worker. The helper does not
poll again until the worker drains the queue or requests shutdown. This
backpressure keeps a busy source from creating an unbounded queue while the
worker runs tasks.

Both drivers filter the internal driver-wake token before readiness dispatch.
That token wakes a blocked Mio poll but never represents a registered source.

### Primary driver cycle

A primary cycle first returns any retained asynchronous failure. It then polls
Mio. `Duration::MAX` means an indefinite poll; a finite duration passes through
unchanged. An interrupted poll ends the cycle without an error. Other poll
errors become driver failures.

The cycle resolves all collected tokens and dispatches readiness before it
returns to Arty. The worker drops the registration-map lock before it notifies
registration entries. A notification therefore cannot re-enter the map lock
through caller code.

### Secondary driver and helper-thread backpressure

One mutex protects the secondary helper's worker attachment, event queue,
startup failure, paused state, and shutdown state. The condition variable uses
those states as its wait rules. A shutdown transition releases waiters even
when no worker was attached or no event queue drain occurred.

The helper appends filtered events, sets `paused`, and wakes the worker. The
worker drains one bounded batch, updates `paused` to match any remaining queue,
and notifies the helper. If events remain, it also wakes its owner to request
another cycle.

## Monotonic tokens and decoupled ownership

Each worker allocates registration tokens from a monotonic counter. It never
reuses a token. The final values are reserved or used to report token-space
exhaustion, so a token cannot collide with the driver's internal wake token.
The token counter only selects unique numbers; the registration map publishes
the state associated with each number.

Worker state stores readiness metadata in `RegistrationEntry` values keyed by
token. `Registered<S>` owns the source itself. This separation lets shutdown
close readiness without touching or dropping the caller's source. It also lets
the owner drop the registration on any thread.

Non-reused tokens protect event resolution. A stale Mio event for a removed
source cannot address a later registration that received the same numeric
token.

## Coordinating in-flight native registry operations with shutdown

Registration and deregistration call Mio's `Source` methods outside the
registration-map lock. Custom implementations can run arbitrary code on the
calling thread, so the worker must keep those calls and shutdown from
interleaving with poller teardown.

The registration state has three coordinated fields:

- `closed` prevents new native registry operations.
- `active_operations` counts native registration and deregistration calls.
- The map identifies active or provisional registrations.

A condition variable waits until `active_operations` reaches zero. Shutdown
closes admission, waits without a timeout for active calls, removes the map,
and closes each registration. Each operation holds an owned registry clone
while admission remains open and its active-operation permit is held. After
the final permit is released, shutdown removes and drops the worker's last
registry clone. This releases the registry's native handle even when retained
`Registered<S>` values keep worker state alive. It also prevents native poller
teardown from interleaving with a custom source callback.

Source callbacks therefore need to finish without waiting for worker
progress, readiness dispatch, or later driver shutdown. The driver invokes
these callbacks on the registering or dropping thread.

### Registration transaction and rollback

Registration is a transaction. The worker allocates an entry, inserts it into
the map provisionally, and acquires an active-operation permit before it calls
Mio. The native `Source::register` call runs without the map lock.

The transaction checks the result and the shutdown state after that call. A
successful call commits only if the exact entry remains in the map and
registration is still open. Otherwise, the code deregisters the source while
it still holds the permit, closes the private entry, and returns a closed-driver
error.

RAII rollback removes a provisional entry and releases its permit on native
failure or panic. Commit releases the same permit through the normal completion
path. After commit releases the permit, shutdown may close the entry before
registration returns to its caller.

### Deregistration on drop

Dropping `Registered<S>` removes the exact token entry and acquires a permit
only while registration admission remains open. It then calls `Source::deregister`
on the dropping thread. RAII guards release the permit and close readiness state
even if deregistration unwinds.

If shutdown has already closed admission, drop skips native deregistration.
The source still remains owned by the `Registered<S>` value until that value's
normal Rust destruction. A deregistration error becomes an asynchronous worker
failure because `Drop` cannot return it.

## Wake-after-unlock and waker panic safety

Each registration has a mutex-protected read state, write state, and monotonic
waiter-ID counter. A direction holds either no state, one pending waiter (with
an optional waiter ID owned by a pending readiness future), or one coalesced
readiness signal. Read and write waiters do not replace or wake each other.

When a readiness future first polls an idle direction, it allocates a waiter ID
and stores `Waiting { id: Some(id), waker }`. Re-polling the same future
updates its waker in place when `will_wake` is false. Polling a second
concurrent waiter while a waiter is already pending leaves the existing waiter
intact and returns `ReadinessError` immediately. Normal completion clears the
future's waiter ID so `Drop` does not acquire the lock; dropping a pending
future clears the slot only if its stored ID still matches, releasing the
direction for a subsequent waiter.

Event dispatch marks a direction ready and extracts its waiter while holding
the registration lock. It drops the lock before it invokes `wake`. The code
also clones, compares, replaces, and drops wakers without holding that lock when
the operation can call user code. This avoids deadlock and lock poisoning from
a custom `Waker`.

Readiness polling uses a two-lock update. The first lock checks a pending
signal and decides whether to replace the waiter. The code then clones a
replacement outside the lock. The second lock repeats readiness, closure, and
concurrent-waiter checks so a concurrent event cannot be lost. Any unused or
displaced waker is dropped after unlock.

Wake guards continue invoking remaining waiters if one waker panics. This
preserves the first panic and still performs the cleanup owned by the other
waiters.

## Closure ordering and lock-free source checks

Fresh source borrows check an atomic closure flag. This avoids taking the
readiness mutex for ordinary I/O. The release store in closure and the acquire
load in the borrow check form only that source-access gate. A borrow acquired
before closure remains valid for its Rust lifetime.

Closure then takes the readiness mutex, marks readiness closed, and extracts
pending waiters. Readiness polling consumes an existing signal before it checks
closure. A task can therefore observe one signal recorded before shutdown, but
later polls return `ReadinessError`.

## First-cause failure retention and telemetry

Failures that cannot return directly to a caller go into one first-cause slot
on worker state. This includes deregistration failures and secondary poll
failures. The first writer wins. A worker cycle or shutdown removes and returns
the retained cause, and the code wakes the Arty worker when a failure first
enters the slot.

Registration and attachment diagnostics emit for every failed attempt.
Deregistration diagnostics use a one-shot atomic gate to limit repeated
telemetry. The gate elects an emitter; it does not publish telemetry completion.
Relaxed ordering is sufficient because the winner emits from its own error and
the shared sink. Driver lifecycle state also records when a failure was
reported so one failure does not appear during both a cycle and shutdown.

## Secondary startup and shutdown choreography

The secondary helper creates its native poller, wakers, and registry, then sends
one startup result through a bounded channel. It retains a copy of a startup
failure in shared state because the receiving channel may close before the
constructor observes the result. Construction joins a helper that fails during
startup.

The helper exposes a public waker to Arty and retains an independent shutdown
wake handle for the same poll. That shutdown handle remains usable to interrupt
the poll after the public waker is deactivated, including when the helper is
blocked in `Poll::poll`.

Driver shutdown follows one cleanup path:

1. Remove the worker from context lookup.
2. Close registration admission.
3. Wait for native registry operations.
4. Close registrations and wake readiness waiters.
5. Deactivate the public waker.
6. Stop and join the secondary helper, if present.
7. Return a retained failure.

RAII cleanup still requests the final waker and helper cleanup if a user waker
panics during registration closure. If the secondary helper panicked, shutdown
resumes that panic after the join. The primary driver has no helper to join and
returns after dropping its poller.
