# `arty_mio` implementation

This guide explains the internal architecture, synchronization invariants, and
trade-offs that uphold the public contract described in `design.md`.

## Worker lookup and attachment

`MioContext` pairs an `Arc<ContextState>` (shared across all clones in a
runtime) with an optional retained `Arc<WorkerState>`. `ContextState` stores
active drivers in a mutex-guarded `HashMap<ThreadId, Arc<WorkerState>>`.

During registration, `MioContext::registration_worker` resolves the target
worker through a deliberate lookup chain:

1. **Fast path**: if the retained `WorkerState` already belongs to
   `thread::current().id()`, reuse it without acquiring `ContextState`'s lock.
2. **Current-thread lookup**: query `ContextState::worker(current)` so a
   context moved or cloned onto an Arty worker still binds new sources to that
   worker's local driver without relying on global state.
3. **Retained fallback**: if the calling thread has no driver of its own, fall
   back to the retained `WorkerState`, supporting registration from helper or
   blocking threads.

`ThreadAware::relocate` uses `ContextState::try_worker` (`try_lock_result`)
rather than a blocking lock acquisition. Blocking during relocation could stall
Arty's worker-handoff path under contention; if the lock is busy or no driver
is registered for the destination thread, the context keeps its prior retained
attachment.

## Driver roles, bounded dispatch, and backpressure

Arty assigns each worker driver either `DriverRole::Primary` (which owns the
worker thread's idle wait) or `DriverRole::Secondary` (which must never block
`execute_cycle`). `MioDriver` delegates to `PrimaryDriver` or `SecondaryDriver`
accordingly while exposing one uniform lifecycle.

Both modes use `COMPLETION_BUDGET` (`256`) to bound how much wake work runs in
one pass before control returns to the Arty executor. `PrimaryDriver` uses this
same budget to size its native `Events` buffer and `pending` queue. This makes
the poll match the per-cycle dispatch limit. Mio's Windows poller clears the
full `Events` buffer on each call, so a matching buffer avoids clearing unused
slots during sparse wakeups.

`SecondaryDriver` instead uses `EVENT_CAPACITY` (`1_024`) for its native poll
buffer and shared event queue. Its dedicated helper thread can amortize OS poll
syscalls and cross-thread handoffs across larger bursts.

Both modes filter out `DRIVER_WAKE_TOKEN` (`Token(usize::MAX)`) before they
enqueue readiness events. Internal driver wakeups therefore never enter
registration dispatch.

### Primary driver cycle

`PrimaryDriver` polls Mio directly on the worker thread and keeps overflow
events in a `VecDeque<Event>` (`pending`):

1. Check `worker.take_failure()` first so any retained asynchronous failure
   (such as a deregistration error from `Drop`) surfaces immediately.
2. Drain and dispatch up to `256` events already queued in `pending`. If
   overflow remains after this pass, wake the worker via `owner_waker` and
   return `Ok(())` without polling Mio—otherwise a busy source could starve
   ready tasks on the worker.
3. Compute the OS poll timeout: if the pre-poll pass dispatched any pending
   events, force `Duration::ZERO` (nonblocking) so tasks just woken are not
   delayed behind a blocking kernel wait; otherwise map `Duration::MAX` to an
   indefinite wait (`None`) and any finite `max_wait` to `Some(max_wait)`.
4. Poll Mio, treating `io::ErrorKind::Interrupted` as a benign no-op cycle.
5. Dispatch up to `256` newly collected events. If overflow remains, or if the
   native `Events` buffer filled to capacity (indicating the kernel may still
   have queued events), wake `owner_waker` to schedule another cycle.

### Secondary driver and helper-thread backpressure

Because a secondary driver cannot block its Arty worker, `SecondaryDriver`
spawns a dedicated helper thread (`arty-mio-secondary`) that owns the blocking
`Poll::poll(&mut events, None)` loop. The helper and worker coordinate through
`SecondaryShared`, a mutex and condvar guarding the shared event queue, a
`paused` flag, a `shutdown` flag, the lazily attached `WorkerState`, and a
first-cause startup failure slot.

Whenever the helper appends non-wake events into `SecondaryShared.events`, it
sets `paused = true`, wakes the Arty worker via `owner_waker`, and waits on the
condvar until `paused` clears or `shutdown` is requested. Each worker
`execute_cycle` drains up to `256` events, sets `paused = !remaining_is_empty`,
notifies the condvar, and re-wakes `owner_waker` if more events remain. Pausing
the helper while the worker owns a queued batch creates explicit backpressure:
a hot socket cannot spin the helper thread into unbounded queue growth while
the worker is busy executing tasks.

## Monotonic tokens and decoupled ownership

`WorkerState` allocates tokens monotonically from an `AtomicUsize` starting at
`0` up to `usize::MAX - 1` (leaving `usize::MAX` reserved for
`DRIVER_WAKE_TOKEN`), and never recycles them. Non-reuse guarantees that a
stale OS event already buffered in `Events` or `pending` for a deregistered
source can never resolve to a newer source that happened to inherit the same
token.

`WorkerState` maps `Token -> Arc<RegistrationEntry>`, whereas `Registered<S>`
owns `S` directly. Decoupling readiness metadata from the I/O endpoint allows
shutdown to invalidate every registration on the worker thread without touching
caller-owned sockets, and allows callers to drop `Registered<S>` on any thread.

## Coordinating in-flight native registry operations with shutdown

Callers may invoke `MioContext::register` or drop `Registered<S>` on arbitrary
threads concurrently with driver shutdown on the worker thread. Because native
`mio::Registry::register` and `deregister` calls run outside the registration
map lock (and can execute user-defined `Source` callbacks), `WorkerState`
tracks them with a `closed` flag, an `active_operations` counter, and a
`registrations_idle` condvar inside `registrations`.

`WorkerState::close_registrations` sets `closed = true` and waits on
`registrations_idle` until `active_operations == 0`, with no timeout. A timeout
would allow `Poll` and its underlying OS handle to be torn down while another
thread is still executing a native registry operation against the cloned
`Registry`.

### Registration transaction and rollback

`register` executes a guarded transaction to make the registration-versus-shutdown
race airtight and unwind-safe:

1. Allocate a fresh token and construct a `RegistrationEntry`.
2. Under `registrations`, reject if `closed`, reserve map capacity, insert the
   provisional `(token, entry)`, and increment `active_operations`
   (`begin_registration`).
3. Arm a `RegistrationRollback` RAII guard, then call
   `registry().register(&mut source, token, interest)` outside the lock. If
   native registration returns an error or unwinds, `RegistrationRollback::drop`
   removes that exact `Arc`-matched entry, decrements `active_operations`
   (waking `registrations_idle` if zero), and closes the entry.
4. Once native registration succeeds, call `finish_registration` under the lock
   to verify that shutdown did not intervene (`!closed` and the exact entry is
   still present). If shutdown won the race, `register` immediately deregisters
   the source from Mio *while still holding its `active_operations` permit*
   (retaining any deregistration failure in the worker's first-cause slot),
   drops the rollback guard to release the permit and clean up, and returns
   `RegisterError` (`DriverClosedDuringRegistration`). No caller ever receives
   an active `Registered<S>` for a driver that shutdown has already closed.
5. Otherwise, `rollback.commit()` decrements `active_operations` (notifying
   `registrations_idle` if zero) and disarms the guard.

### Deregistration on drop

`Registered::drop` follows the symmetric protocol. `begin_deregistration`
acquires the lock, verifies `!closed` and exact `Arc` identity, removes the
entry, and increments `active_operations`. A `RegistryOperation` RAII guard
ensures `finish_registry_operation` always releases the permit even if
`deregister` unwinds, and a `CloseRegistration` guard ensures the entry is
always closed even if deregistration or telemetry panics. If shutdown already
closed the driver, `begin_deregistration` returns `false` and native
deregistration is skipped while `Registered::drop` still drops `self.source`.

## Wake-after-unlock and waker panic safety

Event dispatch (`WorkerState::dispatch_batch`) locks `registrations` only to
clone the matching `Arc<RegistrationEntry>` handles into a reusable `resolved`
buffer, then drops the map lock before notifying any entry.

Inside `RegistrationEntry::notify_signals`, Mio event flags map onto
independent directional bitmasks: `READ_SIGNALS` covers readable, error,
read-closed, write-closed, priority, AIO, and LIO; `WRITE_SIGNALS` covers
writable, error, read-closed, write-closed, AIO, and LIO. Under the entry's
mutex, `notify_signals` sets `read_ready` / `write_ready` and takes any
installed `Waker` for the signaled direction(s), then releases the lock before
calling `wake()`. Never holding internal locks across arbitrary user `Waker`
callbacks prevents re-entrant deadlocks and avoids blocking unrelated
registrations.

`poll_read` and `poll_write` use a two-phase lock protocol so that neither
`Waker::clone` nor `Waker::drop` ever executes under the entry mutex:

1. Lock, consume a pending directional signal if present, check `closed`, or
   check `will_wake` to decide whether the stored waiter needs replacement;
   release the lock.
2. If replacement is needed, clone the caller's `Waker` outside the lock.
3. Re-lock and re-check readiness, closure, and `will_wake`, returning any
   unused clone or displaced `Waker` in a `WaiterUpdate` enum to be dropped
   after unlock.

Because custom `Waker` implementations can panic in `clone` or `drop`, keeping
both outside the mutex prevents lock poisoning and preserves `UnwindSafe` and
`RefUnwindSafe`.

## Closure ordering and lock-free source checks

`RegistrationEntry` mirrors closure in an `AtomicBool` written with `Release`
ordering in `close_and_take_waiters` (before setting `inner.closed = true`
under the mutex) and read with `Acquire` ordering in `source()` and
`source_mut()`. Fresh source borrows therefore avoid acquiring the readiness
mutex on the hot path, while borrows acquired prior to closure remain valid for
their Rust lifetime.

Inside `poll_read` and `poll_write`, `std::mem::take(&mut inner.read_ready)`
(or `write_ready`) runs *before* checking `inner.closed`. That ordering enables
a task to consume one readiness signal recorded prior to shutdown per
direction; once consumed, `inner.closed` wins and all subsequent polls return
`RegistrationClosed`.

## First-cause failure retention and telemetry deduplication

`WorkerState::failure` is a first-write-wins `Mutex<Option<WorkerFailure>>`
slot covering all post-creation failures that cannot be returned directly to a
caller (deregistration errors in `Registered::drop` or rollback, and poll
failures on the secondary helper thread). The first failure populates the slot
and schedules an owner wake via a `WakeOwner` RAII guard; later failures never
overwrite the original root cause. Recording the failure before running
telemetry or waking the owner ensures a panic in either cannot drop the root
cause or leave the worker unnotified.

To prevent tight failure loops from flooding the telemetry sink, `ContextState`
and `WorkerState` gate attachment, registration, and deregistration failure
diagnostics behind one-shot `AtomicBool` flags, and `DriverInner` tracks
`failure_reported` so a single driver failure is not emitted on both cycle and
shutdown.

## Secondary startup and shutdown choreography

During secondary creation, the helper thread creates its `Poll`, `PollWake`,
`shutdown_waker`, and cloned `Registry`, then sends them (or the creation
error) over a bounded `sync_channel(1)`. If the channel disconnects before
delivering a result, `receive_started` inspects `SecondaryShared`'s first-cause
`creation_failure` slot before falling back to
`SecondaryThreadStoppedDuringCreation`. If `ContextState::install` subsequently
rejects the worker (for example, due to a duplicate driver on the same thread),
`MioDriver::new` tears down the provisional driver and preserves the original
install error rather than masking it with any cleanup error.

`PollWake` wraps `Arc<mio::Waker>` in a `Mutex<Option<Arc<mio::Waker>>>` so
shutdown can deactivate the public waker cleanly. `SecondaryDriver` also keeps
its own `Arc<mio::Waker>` (`shutdown_waker`) independently of `PollWake` so it
can still interrupt a blocked helper `poll.poll` after the public waker is
deactivated.

In both driver modes, `DriverInner::shutdown` removes the worker from
`ContextState`, arms a `ShutdownCleanup` RAII guard, and calls
`worker.close_registrations()` (which closes every entry before waking any
waiters). `ShutdownCleanup` (and its inner `PollWakeDeactivation` guard)
ensures that `PollWake` is deactivated and the secondary helper receives a
shutdown signal even if a user readiness waker unwinds during
`close_registrations()`.

After closing registrations, `SecondaryDriver::shutdown` waits up to
`SHUTDOWN_LIMIT` (one second) on the helper's `finished` channel:

- If the helper reports completion or disconnects within the deadline, shutdown
  joins the thread and re-raises any helper panic via `resume_unwind`.
- If the deadline expires, shutdown returns `SecondaryShutdownTimeout` without
  blocking indefinitely on `join()`.
- In all cases, any retained `WorkerFailure` takes precedence as the final
  shutdown result.
