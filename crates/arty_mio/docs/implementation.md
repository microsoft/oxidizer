# `arty_mio` implementation

This guide explains the reasons behind the internal behavior that supports the
public design.

## Worker selection

`MioContext` stores shared worker lookup state and an optional retained worker.
Registration first prefers a retained worker that belongs to the calling
thread. It then searches for any driver on that thread. Finally, it uses the
retained worker as a fallback.

This order handles normal Arty use without requiring a global worker. It also
preserves direct use from another thread when the context already has an
attachment. `relocate` uses a nonblocking worker lookup because blocking
relocation can delay Arty's worker handoff. A failed lookup leaves the retained
attachment unchanged.

## Bounded readiness dispatch

The primary driver polls Mio on the Arty worker. The secondary driver uses one
helper thread because that driver cannot block its Arty worker.

Each driver dispatches at most `256` readiness events during one dispatch pass.
The primary driver can dispatch one pass of up to `256` pending events, poll
Mio, and dispatch another pass of up to `256` events in the same Arty cycle.
The per-pass limit prevents a busy source or a large operating-system event
batch from holding one worker pass for an unbounded time. Larger native event
buffers reduce poll calls, while the smaller dispatch budget keeps work on each
pass predictable.

When work remains, the driver wakes the Arty worker for another cycle. The
secondary helper pauses while the worker owns a queued batch. This backpressure
prevents the helper from growing an unbounded event queue while the Arty worker
does other work.

## Stable registration identity

Each source receives a Mio token with a unique value on its worker. Tokens are
not reused. This rule prevents a delayed event from an old source from resolving
to a later source that reused the same token.

Registration metadata maps the token to a readiness entry. The registration
itself owns the source. This separation lets shutdown close readiness without
touching endpoint state and lets the owner drop the source on its own thread.

## In-flight native registry operations

Mio registration and deregistration calls can run on caller threads while
shutdown runs on the worker. Worker state therefore marks each native call as
active under its registration lock.

Shutdown changes registration state to closed and waits for every active call
to finish. The wait has no timeout. A timeout here would let the poller and
registration metadata disappear while a native operation still used them.

This wait also resolves the registration-versus-shutdown race. If shutdown
wins after Mio accepts a source, the registering call deregisters that source
and returns `BrokenPipe`. The caller never receives an active registration for
state that shutdown already closed.

A later `Registered` drop sees the closed state and skips a native
deregistration. The owner still drops the source. A normal drop races no worse
than another registration operation because it also participates in the active
operation count.

## Wake after unlock

Token resolution takes the registration map lock, then releases it before
notifying entries. A readiness entry takes its own lock to record a signal and
remove the waiter for that direction. It releases that lock before it wakes the
task.

This ordering avoids calling unknown task code while a registration lock is
held. A waker can poll again or drop related state, so holding an internal lock
during the callback could deadlock or delay unrelated registrations.

Polling installs or replaces the waiter for its direction. Notification removes
that waiter and wakes it outside the lock. Read and write waiters use separate
slots, so one direction never replaces the other.

## Closure and readiness ordering

Each readiness entry has one coalesced signal and one waiter for each
direction. Polling checks the recorded signal before it checks closure. This
order lets a task consume one signal that arrived before shutdown.

After that signal is consumed, closure wins. Fresh `source` and `source_mut`
access also checks an atomic closure flag before returning a reference. A
reference returned before closure can remain valid through the borrow's normal
lifetime, but a fresh request fails.

## Failure retention

Native registration failures return directly to the registration caller.
Native deregistration failures cannot return from `Drop`. Each pending failure
slot retains its first failure. The worker has one slot, and the secondary
helper has a separate slot. The next driver cycle reports retained failures to
Arty.

Within each slot, a later failure does not replace the first failure. The
worker and helper slots do not establish a global order between their
failures.

## Secondary helper shutdown

Secondary shutdown requests helper termination and wakes its poller. The
one-second limit applies only to waiting for the helper completion message.
If the helper times out, shutdown returns a driver failure without joining the
helper.

If the helper's completion channel reports a message or disconnects, shutdown
joins the helper. A panic observed during that join becomes a driver failure.
After the helper stops, worker and helper failures remain available to the
driver shutdown result.

Primary shutdown has no helper wait. Both modes close registration state and
account for in-flight native operations before they remove the underlying
poller state.
