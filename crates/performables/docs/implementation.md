---
title: Performables synchronization implementation
uid: performables_sync_implementation
---

# Synchronization implementation

These are implementation choices, not additional public guarantees. The
[design guide](design.md) describes observable behavior and links to the API
contracts.

## Owned platform locks

The [mutex HAL](../src/sync/mutex/hal/mod.rs) uses an atomic ownership word and
address-based parking on Windows and Linux. The
[reader-writer HAL](../src/sync/lock/hal/mod.rs) similarly counts readers and
represents exclusive ownership and potential sleepers in one word.

Wrapping `std` locks would retain another owning guard and poison snapshot.
The owned backends avoid that guard and result-copying overhead while retaining
the existing safe platform adapters. Other targets keep the standard-library
fallback. Neither choice is a claim that Performables always beats `std`.

Raw ownership is retained across telemetry callbacks by cleanup guards. Their
destructors release ownership if a callback unwinds; successful handoffs disarm
the cleanup. [RawMutex](../src/sync/raw_mutex.rs) uses the same HAL without
recording internal channel operations recursively. Its exclusive guard is the
access boundary around its `UnsafeCell`.

## Reusable waiter slots

[SlotList](../src/sync/slot_list.rs) uses indexed links and a free list.
Unlike removing a known waiter from `VecDeque`, unlinking does not scan or shift
the remaining queue. Registration keys include generations so ordinary slot
reuse does not let cancellation remove a different registration.

Links are 32-bit indices, so a list header takes 40 bytes on 64-bit targets.
Generations are 32-bit, so a key takes 8 bytes and the endpoints and futures
that keep one stay small. A slot whose generation reaches `u32::MAX` retires
instead of returning to the free list, so a stale key cannot match a reused
slot. The first registration reserves one slot, because most primitives have
one waiter at a time.

The tradeoff is retained peak capacity. Removal drops the stored task or waker
reference, but does not shrink the slot vector. Registration, repolling,
cancellation, and wake delivery must preserve that distinction.

## Queue channel waits

A [queue channel](../src/sync/channel.rs) keeps its receive and send waiters in
two slot lists inside its locked state. One lock acquisition therefore orders a
value change with the selection of the waiter that it wakes. A waiting future
keeps its slot key. A wake removes the slot, so a missing key tells the future
that it was notified.

An empty receive that a send completes takes three lock acquisitions: one to
register, one to send, and one to take the value. The future takes the value in
its completing poll and removes any slot that it still holds. After that, the
future has nothing to cancel. A future that was notified but is dropped passes
the wake to the next waiter while a value or free capacity remains.

Waker clones and drops run caller code, so they happen while no lock is held. A
first wait clones its waker before it locks. A later poll compares wakers with
`will_wake` under the lock and clones only when the task changed. Dropping a
replaced waker can change the queue, so the future checks readiness again.

An atomic status word mirrors four flags of the locked state: the queue holds a
value, a bounded queue is full, senders are closed, and receivers are closed.
Code that holds the lock stores the word only when a flag changes. A queue that
keeps a backlog therefore does not write the cache line that other threads
read. Empty, full, and closed checks read the word without the lock. The length
is not in the word, so `len` takes the lock. A `bounded` queue allocates its
whole buffer when the channel is created. A `bounded_lazy` queue allocates
buffer space as values arrive. When its buffer is full, the buffer doubles, but
it never grows past the capacity.

The first poll of a send or receive future tries the operation before it
prepares to wait. Waiting, cancellation, and blocking code stays out of line, so
a ready operation runs a short code path.

A sink reservation from `poll_ready` counts as occupied capacity until
`start_send` fills it or the sink releases it.

`Receiver::poll_recv` and the `Stream` implementation keep their slot key in
the receiver. A repeated poll keeps the place of the receiver in the wait list,
and dropping the receiver removes the slot.

## Oneshot state word

The [oneshot channel](../src/sync/channel.rs) has no lock. One atomic byte
records three facts: the receiver published a waker, the sender completed, and
the receiver closed the channel. Each transition is one read-modify-write
operation, so the three transitions have a total order.

That order decides which endpoint may touch each slot. The sender writes the
value only before it completes. The receiver reads it only after completion.
The receiver owns the waker slot until a completion observes a published waker.
After that, the sender takes the waker and wakes it. If the completion observes
that the receiver closed the channel, the sender takes its value back and does
not touch the waker slot.

The receiver remembers the identity of the waker that it published: the
addresses that `will_wake` compares. A later poll from the same task then reads
the state byte and nothing else. The identity comes from the published clone,
not from the waker of the polling task. The clone keeps its addresses alive
while it is published, so a new task cannot reuse them. A task can reuse the
addresses of a waker that another task dropped.

## Blocking waits and stored wakers

Blocking adapters reuse one waker per thread. A primitive can keep a clone of
that waker after a blocking call returns. A later wake through that clone only
causes a spurious unpark, and every blocking loop polls again after a park.

A blocking send to a full queue waits for a short time before its first poll.
It spins with up to 127 pause hints, then yields twice, and checks the status
word after each step. When producers outpace a receiver, the receiver usually
frees space in that time. The producer then does not park, and the receiver
does not need to unpark it. The channels of crossbeam and the standard library
use the same bounded backoff. Other blocking waits park at once.

[AtomicWaker](../src/sync/waker.rs) protects its waker slot with the internal
mutex. Waking always takes the lock. A lock-free check before waking could miss
a registration whose caller has not yet seen the condition that the waking
thread set.

## Watch registration and publication

[Broadcast](../src/sync/broadcast.rs) partitions watch waiters across eight
cache-separated shards. Watch has no global FIFO delivery requirement, allowing
independent registration/cancellation locks. A thread-local selector is only a
load-balancing hint; a moved future retains its token's original shard.

Registration installs or refreshes a waker under its shard lock, publishes the
pending hint, then rechecks readiness. Its sequentially consistent fence pairs
with the producer's publication fence: either the receiver observes publication
or the producer observes a pending registration. Waker cloning and destruction
occur outside the lock because caller code can re-enter the channel.

A broadcast drains waiter slots, but a future can retain its registration token
until repolling or destruction. Generation checks reject ordinary reused slots;
repolling can create a replacement registration. Sharding and padding increase
idle storage, justified by the high-core cancellation workload. The shard count
and measured object sizes are not stable layout promises.

The [watch metadata](../src/sync/channel.rs) is separate from the value mutex.
Release version updates publish replacements, and acquire reads observe that
publication. Final-sender release joins preceding sender drops before setting
closure in the same status word. Relaxed endpoint increments account for
already-owned endpoints; they do not publish values. Observed-version
compare-exchange operations serialize claims on a shared receiver. Borrowing or
modifying the generic value still acquires the value mutex.

## Notification storage

[Notify](../src/sync/notify.rs) keeps an empty, retained-permit, or waiting state
in its header. A lazily initialized queue keeps the ready path compact without a
primitive-owned waiter allocation. Queue initialization precedes publication of
the waiting state.

A notifier selects a waiter under the queue lock, marks its notification
assigned, releases the lock, and only then invokes its thread or task wake
target. Cancellation removes a queued registration by identity and forwards an
already assigned notification. The notified flag is distinct from queue
membership because selection removes the slot before the consumer runs.

## Asynchronous one-time initialization

An [OnceLock](../src/sync/once.rs) stores its value in `std::sync::OnceLock`, so
a read of a stored value is one acquire load. In the `Async` mode, a `RawMutex`
protects the initializer turn and a first-in, first-out list of task wakers.
The list is boxed when the first caller waits, so a cell without waiters stays
small. A blocking `get_or_init` runs the same turn protocol on the thread
waker of the caller.

A turn that ends without a value passes directly to the earliest waiter. The
turn stays taken until that waiter resumes, so a new caller cannot start a
second initializer first. If that waiter is dropped before it resumes, its
destructor passes the turn on. A guard ends every turn, so an error, a panic,
and cancellation take the same path.

After a value is stored, the storing call wakes the waiters one at a time and
releases the lock before each wake. The cell also clones wakers and drops
replaced wakers outside the lock, because waker code can re-enter the cell. A
blocking `wait` waits in the standard library cell, which every store wakes.

## Semaphore state

A [Semaphore](../src/sync/semaphore.rs) keeps its free count and a waiter flag
in one atomic word in both modes. Without waiters, acquisition and release each
update that word with a compare-exchange loop and do not take a lock. Only
holders of the wait lock of the mode set or clear the flag.

In the `Async` mode, a set flag means that the free count is zero. A release
that sees the flag therefore takes the queue lock and grants the queue head
directly. Each waiting future keeps the key of its slot in a list of wakers. A
grant pops the head slot, so a missing key means that the future owns a permit.
One lock acquisition commits up to eight grants, and their tasks wake after the
lock is released. Waker clones, drops, and wakes always run outside the lock
because they can re-enter the semaphore.

In the `Sync` mode, a waiting thread holds the native wait lock while it sets
the flag and checks for a free permit, and until its condition-variable wait
starts. A release that finds the flag takes that lock before it notifies, so the
notification cannot fall between the check and the wait. One returned permit
wakes one thread, and more permits wake every thread. The free count can be
nonzero while the flag is set, so a thread that does not wait can take a permit
first. The last waiting thread clears the flag, and releases are lock-free
again. The [semaphore models](../tests/loom_semaphore.rs) explore handoff
publication, registration racing a release, cancellation racing a grant, and
the native waits.

## Time budgets and measurements

Blocking adapters carry elapsed-time budgets rather than overflowing absolute
deadlines. Ready results are checked before expiry. Individual parks stay below
Windows' infinite-timeout sentinel, without resetting the original budget after
a spurious wake.

The [ready benchmarks](../../performables_benches/benches/performables_ready.rs) separate setup and
teardown from measured operations. The
[watch benchmarks](../../performables_benches/benches/performables_watch.rs) retain workers between
samples and include dispatch barriers equally for every control.
`std::time::Instant` measures that interval. The standard watch control is a
mutex-backed fixture, not a watch primitive provided by `std`. Its semantics and
cancellation cost must remain explicit when interpreting comparisons.

## Mutation watchdogs

Progress deadlines are test scaffolding, not behavioral timeout contracts.
They are disabled with `testing::watchdogs_disabled()` under Miri, which avoids
fixed-deadline failures from interpreter overhead, and during mutation testing,
which lets Gamma report non-termination as a timeout. Test-only clock setup
inside a production adapter belongs in a `cfg(test)` helper rather than in its
mutation-selected body. The mutation runner still fails on non-termination.
Review progress-breaking variants from actual Gamma findings before adding narrow
source suppressions with a reason. Do not report a hang as caught because a
test-local clock panicked.
