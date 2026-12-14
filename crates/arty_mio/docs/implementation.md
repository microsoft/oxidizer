# `arty_mio` implementation

This guide explains the internal architecture, synchronization invariants, and
trade-offs that uphold the public contract described in `design.md`.

## Worker lookup and attachment

`MioContext` pairs an `Arc<ContextState>` (shared across all clones in a
runtime) with an optional retained `Arc<WorkerState>`. `ContextState` stores
active drivers in a mutex-guarded `HashMap<ThreadId, Arc<WorkerState>>`.

During registration, `MioContext::registration_worker` resolves the target
worker through a deliberate lookup chain:

1. **Current-thread lookup**: lock `ContextState` and query its active worker
   map for `thread::current().id()`, so a context moved or cloned onto an Arty
   worker still binds new sources to that worker's local driver without
   relying on global state.
2. **Retained fallback**: if the calling thread has no active driver of its
   own, fall back to the retained `WorkerState`, supporting registration from
   helper or blocking threads.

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

Both modes use `EVENT_DISPATCH_BUDGET` (`256`) to bound how many readiness
events one pass dispatches before control returns to the Arty executor.
`PrimaryDriver` uses the same budget to size its native `Events` buffer. This
makes a successful native poll fit in one bounded dispatch. Mio's Windows
poller clears the full `Events` buffer on each call, so a matching buffer
avoids clearing unused slots during sparse wakeups.

`SecondaryDriver` instead uses `EVENT_CAPACITY` (`1_024`) for its native poll
buffer and shared `pending` queue. Its dedicated helper thread can amortize OS
poll syscalls and cross-thread handoffs across larger bursts while the worker
drains the queue in `EVENT_DISPATCH_BUDGET` batches.

Both modes filter out `DRIVER_WAKE_TOKEN` (`Token(usize::MAX)`) before
readiness dispatch. Internal driver wakeups therefore never enter registration
dispatch.

### Primary driver cycle

`PrimaryDriver` polls Mio directly on the worker thread and dispatches the
polled native events without a separate `pending` queue:

1. Check `worker.take_failure()` first so any retained asynchronous failure
   (such as a deregistration error from `Drop`) surfaces immediately.
2. Map `Duration::MAX` to an indefinite wait (`None`) and any finite
   `max_wait` to `Some(max_wait)`.
3. Poll Mio, treating `io::ErrorKind::Interrupted` as a benign no-op cycle.
4. Filter the wake token and copy the remaining native events directly into
   the reusable dispatch batch. The native buffer and batch stay within
   `EVENT_DISPATCH_BUDGET`, so this path dispatches all collected events in
   one bounded pass.
5. If the native `Events` buffer filled to capacity (indicating that the
   kernel may still have queued events), wake `owner_waker` to schedule
   another cycle.

### Secondary driver and helper-thread backpressure

Because a secondary driver cannot block its Arty worker, `SecondaryDriver`
spawns a dedicated helper thread (`arty-mio-secondary`) that owns the blocking
`Poll::poll(&mut events, None)` loop. The helper and worker coordinate through
`SecondaryShared`, a mutex and condvar guarding the shared `pending` queue, a
`paused` flag, a `shutdown` flag, the lazily attached `WorkerState`, and a
first-cause startup failure slot.

Whenever the helper appends non-wake events into `SecondaryShared.pending`, it
sets `paused = true`, wakes the Arty worker via `owner_waker`, and waits on
the condvar until `paused` clears or `shutdown` is requested. Each worker
`execute_cycle` drains up to `EVENT_DISPATCH_BUDGET` events from `pending`,
sets `paused = !remaining_is_empty`, notifies the condvar, and re-wakes
`owner_waker` if more events remain. Pausing the helper while the worker owns
a queued batch creates explicit backpressure: a hot socket cannot spin the
helper thread into unbounded queue growth while the worker is busy executing
tasks.

## Monotonic tokens and decoupled ownership

`WorkerState` allocates tokens monotonically from an `AtomicUsize` starting at
`0` and never recycles them. The last issued token is `usize::MAX - 2`;
`usize::MAX - 1` is the terminal counter state that reports that the worker
has no unused token values left, and `usize::MAX` remains reserved for
`DRIVER_WAKE_TOKEN`. The atomic counter uses `Relaxed` ordering because it
allocates distinct values only. The registration mutex publishes and protects
the metadata associated with those values.

Registration attempts consume a token before native registration, and
deregistration does not reclaim it. Therefore token exhaustion describes the
unused-token value space, not the number of live registrations. Non-reuse
guarantees that a stale OS event already buffered in `Events` or `pending` for
a deregistered source can never resolve to a newer source that happened to
inherit the same token.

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

The `closed` flag closes registration admission. It does not by itself close
existing `RegistrationEntry` values. `WorkerState::close_registrations` sets
`closed = true` and waits on `registrations_idle` until
`active_operations == 0`, with no timeout. A timeout would allow `Poll` and its
underlying OS handle to be torn down while another thread is still executing a
native registry operation against the cloned `Registry`.

Custom `Source::register` and `Source::deregister` callbacks must therefore
finish without waiting for worker progress, readiness dispatch, later
shutdown steps, or synchronous shutdown or destruction of the same driver.
This includes rollback deregistration and drop-time deregistration.
Registration and deregistration callbacks execute on the calling thread; the
worker does not continue the callback while shutdown drains permits.

### Registration transaction and rollback

`register` executes a guarded transaction to make the
registration-versus-shutdown race airtight and unwind-safe:

1. Allocate a fresh token and construct a `RegistrationEntry`.
2. Under `registrations`, reject if `closed`, reserve map capacity, insert the
   provisional `(token, entry)`, and increment `active_operations`
   (`begin_registration`).
3. Arm a `RegistrationRollback` RAII guard, then call
   `registry().register(&mut source, token, interest)` outside the lock. If
   native registration returns an error or unwinds, `RegistrationRollback::drop`
   removes that exact `Arc`-matched entry, uses the common permit-release
   transition to decrement `active_operations` and wake `registrations_idle`
   if zero, and closes the entry.
4. Once native registration succeeds, call `finish_registration` under the lock
   to make the commit decision: the entry must still match and registration
   admission must remain open. If shutdown won the race, `register` immediately
   deregisters the source from Mio *while still holding its
   `active_operations` permit* (retaining any deregistration failure in the
   worker's first-cause slot), drops the rollback guard to release the permit
   and clean up, and returns `RegisterError`
   (`DriverClosedDuringRegistration`).
5. Otherwise, `rollback.commit()` records the successful commit, disarms the
   guard, and delegates to `finish_registry_operation` to release the permit
   and notify a waiter if the counter reaches zero. Permit release is the
   point after which shutdown may close the committed entry, so `register` can
   construct and return `Ok(Registered<S>)` while that entry becomes closed
   before the caller observes the result.

Rollback, successful commit, and deregistration completion all use the same
lock-held permit-release transition. Keeping the decrement and zero-transition
notification in one path preserves the shutdown liveness invariant. Rollback
also performs its exact-`Arc` provisional-entry removal in that critical
section; it drops the removed `Arc` after unlocking.

### Deregistration on drop

`Registered::drop` follows the symmetric protocol. `begin_deregistration`
acquires the lock, verifies that registration admission is open and exact
`Arc` identity still matches, removes the entry, and increments
`active_operations`. A `RegistryOperation` RAII guard ensures
`finish_registry_operation` always applies the common permit release even if
`deregister` unwinds, and a `CloseRegistration` guard ensures the entry is
always closed even if deregistration or telemetry panics. If shutdown already
closed admission, `begin_deregistration` returns `false`; native deregistration
is skipped, and `Registered::drop` still drops `self.source`.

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
their Rust lifetime. This release/acquire pair synchronizes only the early
fresh-source-access gate. Observing `true` rejects a new source borrow; it does
not publish or prove completion of the subsequent mutex-protected closure and
waiter-removal steps. Those later state changes remain governed by the
readiness mutex.

Inside `poll_read` and `poll_write`, `std::mem::take(&mut inner.read_ready)`
(or `write_ready`) runs *before* checking `inner.closed`. That ordering enables
a task to consume one readiness signal recorded prior to shutdown per
direction; once consumed, `inner.closed` wins and all subsequent polls return
`RegistrationClosed`.

## First-cause failure retention and telemetry deduplication

`WorkerState::failure` is a first-write-wins `Mutex<Option<WorkerFailure>>`
slot covering all post-creation failures that cannot be returned directly to a
caller (deregistration errors in `Registered::drop` or rollback, and poll
failures on the secondary helper thread). The first recorded failure stays in
the slot until `take_failure` removes it during a driver cycle or shutdown.
Later records do not overwrite it while it remains there.

The secondary helper calls `wake_owner` directly after it records the first
helper failure. Registration rollback and `Registered::drop` instead use a
source-side `WakeOwner` guard that attempts the wake when the operation leaves
its error-handling scope. Each path records the failure before telemetry and
before it attempts the owner notification. A panic during those later steps
therefore does not replace the retained cause, and the wake attempt does not
claim that owner notification completed.

To prevent tight failure loops from flooding the telemetry sink, `ContextState`
and `WorkerState` gate attachment, registration, and deregistration failure
diagnostics behind one-shot `AtomicBool` flags, and `DriverInner` tracks
`failure_reported` so a single driver failure is not emitted on both cycle and
shutdown.

These relaxed `compare_exchange` operations elect at most one emitter. The
winning caller uses its own inputs and the sink already stored in the shared
state; losing callers neither observe winner-owned data nor wait for the
winning telemetry call. The flag becoming `true` precedes rather than reports
telemetry completion, so these flags are not publication channels or completion
notifications and `Relaxed` ordering is sufficient.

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
`worker.close_registrations()`. That operation first closes registration
admission, waits for active native registry operations, and then closes every
entry before waking its readiness waiters. `ShutdownCleanup` (and its inner
`PollWakeDeactivation` guard)
ensures that `PollWake` is deactivated and the secondary helper receives a
shutdown signal even if a user readiness waker unwinds during
`close_registrations()`.

After closing registrations, `SecondaryDriver::shutdown` requests helper
shutdown, deactivates the public poll waker, and directly joins the helper
thread. If the helper panicked, `join` returns its panic payload and shutdown
passes that payload to `resume_unwind`. After a normal helper exit, shutdown
returns any retained `WorkerFailure`.
