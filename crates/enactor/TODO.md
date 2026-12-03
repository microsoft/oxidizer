# TODO

The open work for the `enactor` crate, most of it from the review of the pull
request that added the crate. Completed items are deleted rather than kept as
history.

## Contents

### Bugs

- [BUG1](#bug1) — Recheck control requests when try_recv observes mailbox closure
- [BUG2](#bug2) — Complete receiver cleanup before cancellation runs waker callbacks
- [BUG3](#bug3) — Avoid cyclic mailbox waits in the peer handshake example
- [BUG4](#bug4) — Bound each synchronous `try_recv` batch
- [BUG5](#bug5) — Preserve the nonzero mailbox capacity in the Enactor wrapper
- [BUG6](#bug6) — Restore recorder state and release the lock before resuming test panics

### Decisions

- [DEC1](#dec1) — Preserve stop priority across the control-request budget
- [DEC2](#dec2) — Validate lazy channel capacity without panicking
- [DEC3](#dec3) — Use one opaque error type for inbox receives
- [DEC4](#dec4) — Keep one spelling for sending a constructed message

### API and packaging

- [API1](#api1) — Store the AskError category separately from its diagnostic source
- [API2](#api2) — Restrict the internal ask error causes to crate visibility
- [API3](#api3) — Store the concrete mapped completion future in shared state
- [API4](#api4) — Use Signal directly for inbox control requests
- [API5](#api5) — Exclude Enactor integration tests from the published crate
- [API6](#api6) — Declare each new Enactor dependency feature in one place

### Testing

- [T1](#t1) — Add bounded sequence fuzzing for inbox lifecycle transitions
- [T2](#t2) — Add bounded sequence fuzzing for channel receive registration
- [T3](#t3) — Move the future-size check out of the behavior tests
- [T4](#t4) — Avoid pinning unpromised TryTellError formatting
- [T5](#t5) — Assert AskError classifications through the public API
- [T6](#t6) — Test spawn options through actor behavior rather than builder fields
- [T7](#t7) — Replace the task-layout assertions with a real spawn-path check
- [T8](#t8) — Remove the unequal-hash assertion for distinct actor handles
- [T9](#t9) — Stop testing undocumented Debug text
- [T10](#t10) — Remove the retained-handle future-size equality test
- [T11](#t11) — Test eager and unbounded queue behavior through the public contract
- [T12](#t12) — Check that the lazy first send allocates without requiring one allocator call
- [T13](#t13) — Make poll_recv tests independent of wait-queue selection order
- [T14](#t14) — Add cross-thread coverage for waker replacement during send
- [T15](#t15) — Queue a fallback mailbox message in the timer-priority test
- [T16](#t16) — Make the drop-count test fail without waiting for a blocked receiver
- [T17](#t17) — Make the closed-supervisor test observe the generated notice
- [T18](#t18) — Give each producer send a distinct test value
- [T19](#t19) — Keep one name across the builder handle conversion
- [T20](#t20) — Keep channel endpoint clones next to their closures
- [T21](#t21) — Name the Enactor integration test target for its package
- [T22](#t22) — Avoid hard-coded stream marker names in the builder debug assertion
- [T23](#t23) — Pin local test futures with `pin!`
- [T24](#t24) — Extend the public ActorId auto-trait assertions
- [T25](#t25) — Assert the public Inbox limits on sharing and panic recovery
- [T26](#t26) — Check the intended panic-boundary traits of Enactor's public types
- [T27](#t27) — Run channel contention telemetry checks in ordinary package tests
- [T28](#t28) — Run the polling recorder test in an isolated integration-test target
- [T29](#t29) — Remove redundant coverage exclusions from unit test modules
- [T30](#t30) — Skip the wake deletion mutant at the cooperative yield
- [T31](#t31) — Skip the lifecycle-application deletion mutant

### Documentation

- [D1](#d1) — Explain Enactor's lifecycle guarantees in an implementation guide
- [D2](#d2) — Distinguish the Inbox receive interface from the mailbox queue
- [D3](#d3) — Describe the yield budget in receive calls
- [D4](#d4) — Document why relaxed ordering is sufficient for actor ID allocation
- [D5](#d5) — Explain the ordering contract of the queued-state check
- [D6](#d6) — Clarify that slow interval handlers delay the next period
- [D7](#d7) — Qualify the `poll_recv` allocation guarantee
- [D8](#d8) — Remove the real-time wait from the SpawnedActor doctest
- [D9](#d9) — Limit the self-tell warning to a full mailbox
- [D10](#d10) — Clarify that the actor may still handle a request after a timeout
- [D11](#d11) — Explain what an actor is before the Quick start
- [D12](#d12) — Avoid duplicating the size of the SpawnedActor method list
- [D13](#d13) — Explain what timeout means to the reply sender
- [D14](#d14) — Name the call that spawns a child on the parent's worker
- [D15](#d15) — Document the yield behavior without fixing its cadence
- [D16](#d16) — Keep messaging equivalence without promising wrapper-free futures
- [D17](#d17) — Show the Arty entrypoint in the receive-loop example
- [D18](#d18) — Show the Arty task context in the ActorRef store example
- [D19](#d19) — Cancel the existing deadline before replacing a job timer
- [D20](#d20) — Show the caller context in the examples
- [D21](#d21) — Forward the task context in the poll_recv example
- [D22](#d22) — Separate the receive-loop case in the `ActorExit::Stopped` summary
- [D23](#d23) — Summarize `ActorSystem::dispatch` before explaining its inbox stream
- [D24](#d24) — State the inherited mailbox capacity in the spawner constructor summary
- [D25](#d25) — Explain why benchmark failures must panic
- [D26](#d26) — Reuse the batch buffer in the `try_recv` example
- [D27](#d27) — Describe the timeout accessor as a duration, not a deadline
- [D28](#d28) — Separate both poll_recv summaries from their wake-up conditions

### Examples

- [EX1](#ex1) — Clarify that the router sends work to two actors on one Arty worker
- [EX2](#ex2) — Move the focal actors before the supporting workers in the examples
- [EX3](#ex3) — Show whether worker-pool actors run on distinct Arty workers
- [EX4](#ex4) — Place the worker pool actors on distinct runtime workers
- [EX5](#ex5) — Use `ask` for the counter snapshot reply
- [EX6](#ex6) — Import channel types and constructors in the Enactor examples
- [EX7](#ex7) — Alias the Arty task context in the Enactor examples
- [EX8](#ex8) — Use a static string for the fixed reply
- [EX9](#ex9) — Use a two-element array for the example router's workers
- [EX10](#ex10) — Use the handler context to restart the supervised worker

### Style and structure

- [S1](#s1) — Move the Inbox implementation into a mailbox submodule
- [S2](#s2) — Move supporting module declarations after the parent module's direct members
- [S3](#s3) — Place TryTellError after the ActorRef API it supports
- [S4](#s4) — Lead spawn.rs with the public spawn configuration API
- [S5](#s5) — Share the send-and-reply sequence across untimed ask methods
- [S6](#s6) — Share the receive-wait cancellation rule
- [S7](#s7) — Use the minimum memory ordering needed by the wake test helper
- [S8](#s8) — Use direct result discard syntax for ignored reply sends
- [S9](#s9) — Use direct discard syntax for channel close results
- [S10](#s10) — Format ActorSystem with a compact Debug representation
- [S11](#s11) — Name the closed actor inbox in TellError's display text
- [S12](#s12) — Import Enactor's public types from the crate root
- [S13](#s13) — Use inbox-root paths for internal inbox imports
- [S14](#s14) — Import Enactor public runtime types from the crate root
- [S15](#s15) — Import the Reply channel transport symbols at module scope
- [S16](#s16) — Import shutdown test dependencies explicitly
- [S17](#s17) — Import oneshot gate types in Enactor integration tests
- [S18](#s18) — Import the standard-library names used by the new tests
- [S19](#s19) — Add an inline hint to TryTellError::into_message
- [S20](#s20) — Add inline hints to trivial public actor accessors
- [S21](#s21) — Add inline hints to thin public Enactor wrappers
- [S22](#s22) — Give the wrapped Performables channel endpoints distinct names
- [S23](#s23) — Derive actor spawn debug labels from their types

## Bugs

<a id="bug1"></a>
### BUG1 — Recheck control requests when try_recv observes mailbox closure

**Area:** `enactor/src/inbox/mod.rs` · **Priority:** High · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784624398)

When `try_recv` sees the mailbox closed, it does not read the control queue
again as `recv` does. A drain that closes the mailbox is then missed, and the
loop reports `Stopped` instead of `Drained`. Read the control queue again when
the mailbox reports closure.

- `crates/enactor/src/inbox/mod.rs:172-182`
- `crates/enactor/src/inbox/mod.rs:230-234`
- `crates/enactor/src/actor/actor_ref.rs:556-559`
- `crates/enactor/src/system.rs`
- `crates/enactor/src/inbox/mod.rs:176-185`
- `crates/enactor/src/actor/actor_ref.rs:552-560`
- `crates/enactor/src/system.rs:386-400`

<a id="bug2"></a>
### BUG2 — Complete receiver cleanup before cancellation runs waker callbacks

**Area:** `performables/src/sync/channel.rs` · **Priority:** High · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784636993)

If a waker panics while `Receiver::drop` cancels its registration, the receiver
count is never decremented, and the channel never closes. Update the count and
close the channel first, then cancel the waiter.

- `crates/performables/src/sync/channel.rs:495-509`
- `crates/performables/src/sync/channel.rs:621-633`
- `crates/performables/src/sync/channel.rs:621-637`
- `crates/performables/src/sync/wait_queue.rs:251-266`
- `crates/performables/src/sync/wait_queue.rs:377-394`

<a id="bug3"></a>
### BUG3 — Avoid cyclic mailbox waits in the peer handshake example

**Area:** `enactor/src/actor/context.rs` · **Priority:** High · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784628543)

The peer handshake example can wait forever: both handlers `tell` each other
while both mailboxes are full. Use `try_tell` in the example.

- `crates/enactor/src/actor/context.rs:108-111`

<a id="bug4"></a>
### BUG4 — Bound each synchronous `try_recv` batch

**Area:** `enactor/src/inbox/mod.rs` · **Priority:** High · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784628817)

The `try_recv` batch example has no limit, so busy senders can keep it running.
Cap the batch at 64 messages.

- `crates/enactor/src/inbox/mod.rs:216-228`

<a id="bug5"></a>
### BUG5 — Preserve the nonzero mailbox capacity in the Enactor wrapper

**Area:** `enactor/src/inbox/channel.rs` · **Priority:** High · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784639386)

The capacity loses its `NonZeroUsize` type before the internal channel wrapper.
Take `NonZeroUsize` in `channel::bounded`.

- `crates/enactor/src/inbox/channel.rs:141-145`
- `crates/enactor/src/system.rs:241-252`
- `crates/performables/src/sync/channel.rs:57-77`
- `crates/enactor/src/system.rs:238-254`

<a id="bug6"></a>
### BUG6 — Restore recorder state and release the lock before resuming test panics

**Area:** `performables/tests/gamma_survivor_telemetry.rs` · **Priority:** Medium · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784637183)

The test holds `RECORDING_LOCK` and resets the recorder only on success, so a
failure poisons the lock. Reset the recorder in a drop guard.

- `crates/performables/tests/gamma_survivor_telemetry.rs:108-131`

## Decisions

<a id="dec1"></a>
### DEC1 — Preserve stop priority across the control-request budget

**Area:** `enactor/src/inbox/mod.rs` · **Priority:** Medium · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784641545)

This comes from the cap of 64 requests per receive. A stop behind more than 64
drain requests lets one more buffered message through. Either document this on
`ActorRef::stop`, or remove the cap and accept the starvation risk again.

- `crates/enactor/src/inbox/mod.rs:262-266`
- `crates/enactor/src/inbox/mod.rs:230-232`
- `crates/enactor/src/inbox/mod.rs:390-406`
- `crates/enactor/src/lib.rs:216-217`
- `crates/enactor/src/inbox/mod.rs:150-165`
- `crates/enactor/src/inbox/mod.rs:205-209`
- `crates/enactor/src/inbox/mod.rs:349-369`
- `crates/enactor/src/inbox/mod.rs:389-406`
- `crates/enactor/src/actor/actor_ref.rs:503-513`

<a id="dec2"></a>
### DEC2 — Validate lazy channel capacity without panicking

**Area:** `performables/src/sync/channel.rs` · **Priority:** Medium · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784626989)

`bounded_lazy(0)` panics, as `bounded(0)` does. Either keep `usize` to match
`bounded`, or take `NonZeroUsize` in the new constructor only.

- `crates/performables/src/sync/channel.rs:76-78`
- `crates/enactor/src/system.rs:241`
- `crates/enactor/src/system.rs:251-252`

<a id="dec3"></a>
### DEC3 — Use one opaque error type for inbox receives

**Area:** `enactor/src/error.rs` · **Priority:** Medium · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784626420)

Merge `RecvError` and `TryRecvError` into one error with `is_closed` and
`is_empty`.

- `crates/enactor/src/error.rs:33-64`
- `crates/enactor/src/inbox/mod.rs:130-141`
- `crates/enactor/src/inbox/mod.rs:211-235`
- `crates/enactor/src/lib.rs:322`

<a id="dec4"></a>
### DEC4 — Keep one spelling for sending a constructed message

**Area:** `enactor/src/macros.rs` · **Priority:** Medium · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784640311)

Remove the `tell!` macro. An earlier review asked the same, and the macro was
kept. Decide whether to keep it.

- `crates/enactor/src/macros.rs:73-90`
- `crates/enactor/src/lib.rs`
- `crates/enactor/examples/enactor_counter.rs:42-52`
- `crates/enactor/tests/basic.rs:59-63`

## API and packaging

<a id="api1"></a>
### API1 — Store the AskError category separately from its diagnostic source

**Area:** `enactor/src/error.rs` · **Priority:** Medium · **Effort:** Medium
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784626694)

The `AskError` predicates check the type of the immediate source, so an error
that wraps the source for context breaks the rule that exactly one predicate is
true. Store the kind in a field.

- `crates/enactor/src/error.rs:102-162`
- `crates/enactor/src/error.rs:108-134`
- `crates/enactor/src/error.rs:137-162`
- `crates/ohno/examples/comprehensive_from_syntax.rs:9-13`

<a id="api2"></a>
### API2 — Restrict the internal ask error causes to crate visibility

**Area:** `enactor/src/error.rs` · **Priority:** Medium · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784631820)

Change both declarations to `pub(crate)`. Keep their construction, wrapping, and
`AskError` predicate behavior unchanged, and keep the concrete types unavailable
through the crate root and therefore unnameable by downstream callers.

- `crates/enactor/src/error.rs:91`
- `crates/enactor/src/error.rs:96`

<a id="api3"></a>
### API3 — Store the concrete mapped completion future in shared state

**Area:** `enactor/src/spawn.rs` · **Priority:** Medium · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784636518)

Store `Shared<Map<JoinHandle, fn>>` instead of a boxed future, to save one
allocation for each builder spawn.

- `crates/enactor/src/spawn.rs:25-29`

<a id="api4"></a>
### API4 — Use Signal directly for inbox control requests

**Area:** `enactor/src/inbox/control.rs` · **Priority:** Medium · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784639980)

`Control` has one variant that only wraps `Signal`. Use `Signal` directly.

- `crates/enactor/src/inbox/control.rs:12-44`
- `crates/enactor/src/inbox/mod.rs:253-256`
- `crates/enactor/src/actor/context.rs:278-299`

<a id="api5"></a>
### API5 — Exclude Enactor integration tests from the published crate

**Area:** `enactor/Cargo.toml` · **Priority:** Medium · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784615825)

The integration tests use path-only dev-dependencies that publishing removes, so
`cargo test` fails on the published crate. Leave `tests/` out of the `enactor`
package.

- `crates/enactor/Cargo.toml:17-55`
- `crates/enactor/tests/ask_timeout.rs:12`
- `crates/enactor/tests/ask_timeout.rs:55-60`
- `crates/enactor/tests/ask_timeout.rs:81`

<a id="api6"></a>
### API6 — Declare each new Enactor dependency feature in one place

**Area:** `Cargo.toml` · **Priority:** Medium · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784640891)

Keep the workspace entries for the shared versions and disabled default
features. Declare `std` and `async` on Enactor's normal `oneshot` dependency and
`async` on its `flume` development dependency only. Remove the duplicate
`oneshot` development entry. This uses member-level settings for member-specific
needs and leaves today's enabled features and benchmark dependency unchanged.

- `Cargo.toml:144`
- `Cargo.toml:220`
- `crates/enactor/Cargo.toml:39`
- `crates/enactor/Cargo.toml:48-50`

## Testing

<a id="t1"></a>
### T1 — Add bounded sequence fuzzing for inbox lifecycle transitions

**Area:** `enactor/src/inbox/mod.rs` · **Priority:** Medium · **Effort:** Large
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784622541)

Add a Bolero target that runs random sequences of send, receive, stop, and drain
against a simple model of the inbox.

- `crates/enactor/src/inbox/mod.rs:150-182`
- `crates/enactor/src/inbox/mod.rs:329-420`
- `crates/enactor/src/inbox/control.rs:23-27`
- `crates/enactor/src/inbox/delivery.rs:30-51`
- `crates/enactor/tests/timers.rs:116-128`
- `crates/enactor/src/inbox/mod.rs:150-185`
- `crates/enactor/src/inbox/mod.rs:389-421`

<a id="t2"></a>
### T2 — Add bounded sequence fuzzing for channel receive registration

**Area:** `performables/src/sync/channel.rs` · **Priority:** Medium · **Effort:** Large
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784622748)

Add a Bolero target for the `poll_recv` registration across polls, sends,
closes, and receiver drops.

- `crates/performables/src/sync/channel.rs:482-523`
- `crates/performables/tests/channel.rs:367-457`
- `crates/performables/tests/loom_sync_primitives.rs:1202-1288`

<a id="t3"></a>
### T3 — Move the future-size check out of the behavior tests

**Area:** `enactor/src/actor/actor_ref.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784612826)

Remove this relative future-size assertion from the behavior tests. Keep the
existing tests for delivery, ownership, and capacity waiting. If the team needs
future size as a performance metric, track it in a benchmark or another
performance-specific check. Keep that metric separate from the contract tests.
**References**: - [Public send methods and forwarding
rationale](https://github.com/microsoft/oxidizer/blob/dbc811d388287a4be79ddf788b88651b94405317/crates/enactor/src/actor/actor_ref.rs#L238-L295)

- `crates/enactor/src/actor/actor_ref.rs:662-673`
- `crates/enactor/src/actor/actor_ref.rs:262-295`

<a id="t4"></a>
### T4 — Avoid pinning unpromised TryTellError formatting

**Area:** `enactor/src/actor/actor_ref.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784613140)

Keep formatting the error with the opaque payload. For `Debug`, check for the
`Full` kind name without requiring the exact punctuation or placeholder. For
`Display`, exercise the formatter without comparing its result with a fixed
sentence. **References**: - [TryTellError
documentation](https://github.com/microsoft/oxidizer/blob/dbc811d388287a4be79ddf788b88651b94405317/crates/enactor/src/actor/actor_ref.rs#L22-L26)

- `crates/enactor/src/actor/actor_ref.rs:761-763`
- `crates/enactor/src/actor/actor_ref.rs:756-764`
- `crates/enactor/src/actor/actor_ref.rs:22-25`

<a id="t5"></a>
### T5 — Assert AskError classifications through the public API

**Area:** `enactor/src/actor/actor_ref.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784613418)

- In the unit tests, assert `is_closed()` for the closed-mailbox case and
`is_canceled()` for the dropped-reply case. - Replace timed-ask uses of
`is_tell_error()` with the public `is_closed()` check, and remove the duplicate
closed-state check where the test already asserts it. **References**: -
crates/enactor/src/error.rs documents the AskError classification contract. -
crates/enactor/tests/basic.rs:106-117 demonstrates the public classification
checks.

- `crates/enactor/src/actor/actor_ref.rs:814-816`
- `crates/enactor/src/actor/actor_ref.rs:839-844`
- `crates/enactor/tests/ask_timeout.rs:63-65`
- `crates/enactor/tests/ask_timeout.rs:96-99`
- `crates/enactor/tests/ask_timeout.rs:127-129`

<a id="t6"></a>
### T6 — Test spawn options through actor behavior rather than builder fields

**Area:** `enactor/src/spawn.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784613796)

Remove the private-field checks. Retain the mailbox capacity cases in
`tests/lifecycle.rs` and the thread-selection cases in `tests/pinning.rs`.

- `crates/enactor/src/spawn.rs:624-641`
- `crates/enactor/tests/lifecycle.rs`
- `crates/enactor/tests/pinning.rs`
- `crates/enactor/src/spawn.rs:625-640`

<a id="t7"></a>
### T7 — Replace the task-layout assertions with a real spawn-path check

**Area:** `enactor/src/system.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784614094)

Remove the misleading layout assertions. If spawn footprint merits a regression
check, measure the real production spawn path in a separate performance check
instead.

- `crates/enactor/src/system.rs:21-30`
- `crates/enactor/src/system.rs:210-221`
- `crates/enactor/src/system.rs:427-433`
- `crates/enactor/src/system.rs:208-221`

<a id="t8"></a>
### T8 — Remove the unequal-hash assertion for distinct actor handles

**Area:** `enactor/tests/basic.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784614348)

Remove the unequal-hash assertion and rename the test to describe the
distinct-handle equality and equal-clone hash checks that remain. Keep the
existing set test. **References**: - [ActorRef equality and hashing
contract](https://github.com/microsoft/oxidizer/blob/dbc811d388287a4be79ddf788b88651b94405317/crates/enactor/src/actor/actor_ref.rs#L113-L117)
- ActorRef hash implementation at crates/enactor/src/actor/actor_ref.rs:162-165
- [Rust Hash and Eq
contract](https://doc.rust-lang.org/std/hash/trait.Hash.html#hash-and-eq)

- `crates/enactor/tests/basic.rs:282-291`
- `crates/enactor/tests/basic.rs:291`
- `crates/enactor/tests/basic.rs:302-314`

<a id="t9"></a>
### T9 — Stop testing undocumented Debug text

**Area:** `enactor/tests/pinning.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784614546)

Remove the assertions on undocumented `Debug` text. Keep the existing behavior
tests, the typed lifecycle check, and the separate `Display` coverage. If a test
needs to verify that formatting succeeds, format the value without comparing the
text. If it only needs to verify that the type supports `Debug`, use a
compile-time trait check.

- `crates/enactor/tests/pinning.rs:93-101`
- `crates/enactor/tests/lifecycle.rs:400-403`

<a id="t10"></a>
### T10 — Remove the retained-handle future-size equality test

**Area:** `enactor/tests/basic.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784614793)

Remove `retained_handle_futures_match_actor_ref_sizes` and its `future_size`
helper from the behavior suite. Keep the forwarding and laziness tests. If the
overhead merits a performance guarantee, measure it separately.

- `crates/enactor/tests/basic.rs:173-175`
- `crates/enactor/tests/basic.rs:201-239`
- `crates/enactor/src/spawn.rs:134-258`

<a id="t11"></a>
### T11 — Test eager and unbounded queue behavior through the public contract

**Area:** `performables/src/sync/channel.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784615049)

Remove the private-capacity assertions from
`eager_and_unbounded_queues_keep_their_growth`. Use the existing allocation test
in `crates/performables/tests/ready_blocking_allocations.rs` and the unbounded
behavior test in `crates/performables/tests/channel.rs`. If the eager path needs
additional coverage, measure successful ready sends through the public endpoint
until the configured limit. **References**: - [Existing eager allocation
coverage](crates/performables/tests/ready_blocking_allocations.rs#L61-L66) -
[Existing unbounded channel behavior
coverage](crates/performables/tests/channel.rs#L250)

- `crates/performables/src/sync/channel.rs:2073-2086`
- `crates/performables/tests/ready_blocking_allocations.rs:61-66`
- `crates/performables/tests/channel.rs:250`

<a id="t12"></a>
### T12 — Check that the lazy first send allocates without requiring one allocator call

**Area:** `performables/tests/ready_blocking_allocations.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784615308)

Keep the zero-allocation assertion for the eager queue. Assert that `lazy_send`
is greater than zero instead of asserting equality with one.

- `crates/performables/tests/ready_blocking_allocations.rs:66`

<a id="t13"></a>
### T13 — Make poll_recv tests independent of wait-queue selection order

**Area:** `performables/tests/channel.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784615574)

Record wake-ups for both receivers and choose each test role from the receiver
that was actually woken. For the value case, poll the unwoken receiver to
consume the value, then send another value and verify that the remaining woken
receiver progresses. For the drop case, drop the woken receiver without
consuming the value and verify that the other receiver wakes and receives it. In
the consumed-value case, consume through the woken receiver and verify that
dropping that receiver produces no additional wake. This tests the handoff and
cleanup behavior without requiring a particular registration order.

- `crates/performables/tests/channel.rs:439-452`
- `crates/performables/tests/channel.rs:464-481`

<a id="t14"></a>
### T14 — Add cross-thread coverage for waker replacement during send

**Area:** `performables/src/sync/channel.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784619255)

Add one bounded cross-thread case to `crates/performables/tests/channel.rs`.
First establish a pending poll. Then send from another thread while the receiver
polls with a replacement waker. Verify that the poll returns the value or that
the receiving task receives a wake notification and can retrieve the value on
its next poll. Accept either waker outcome when the send wins before
replacement, rather than requiring a particular waker to win. Run this case
through the existing scheduled Miri coverage so different thread schedules are
sampled. Reuse the existing drain validation rather than asking for it to be
repeated.

- `crates/performables/tests/channel.rs:381-481`
- `crates/enactor/tests/exit.rs:283-311`

<a id="t15"></a>
### T15 — Queue a fallback mailbox message in the timer-priority test

**Area:** `enactor/tests/timers.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784622076)

Queue a second, distinct mailbox value before advancing the controlled clock.
Use `try_tell` for both mailbox values so both are queued before the actor runs
again. Keep the `(Some(7), Some(1))` assertion. Correct timer priority returns
the timer and the first mailbox value; a missing timer returns the two mailbox
values instead. **References**: - [Timer-priority
test](https://github.com/microsoft/oxidizer/blob/dbc811d388287a4be79ddf788b88651b94405317/crates/enactor/tests/timers.rs#L323-L342)

- `crates/enactor/tests/timers.rs:323-342`
- `crates/enactor/src/timer.rs:149-179`
- `crates/enactor/src/timer.rs:188-215`

<a id="t16"></a>
### T16 — Make the drop-count test fail without waiting for a blocked receiver

**Area:** `performables/tests/channel.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784622309)

Exercise the drop-count contract with `try_send` and `try_recv` in the same
thread. For every handed-over value, send it, receive it with `try_recv`, and
drop it. Then use the same-thread sender to queue the leftover values and retain
the existing assertions before and after dropping the endpoints. Keep both
constructor variants. Leave concurrent delivery to adjacent tests that
specifically cover multiple threads.

- `crates/performables/tests/channel.rs:1047-1051`
- `crates/performables/tests/channel.rs:80-88`
- `crates/performables/src/sync/channel.rs:169`
- `justfiles/anvil/checks/mutants-full.just:19`

<a id="t17"></a>
### T17 — Make the closed-supervisor test observe the generated notice

**Area:** `enactor/tests/supervision.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784624675)

Make the test observe an event that can occur only after the notice exists. For
example, give `Tracked` an optional oneshot sender and implement `Drop` to send
an explicit value through that sender. Have the notification closure create that
sender's `Tracked` value, then assert that the receiver receives the explicit
drop event. Dropping an uncalled closure would leave the observer without an
explicit value, so that path would fail the test. Keep this change focused on
the closed-supervisor case; the finding concerns test coverage, not a claim that
the current monitor implementation violates the contract. **References**: -
[ActorRuntime::monitor documents that a notice is dropped when the supervisor
mailbox is closed](crates/enactor/src/runtime.rs)

- `crates/enactor/tests/supervision.rs:177-182`
- `crates/enactor/src/system.rs`

<a id="t18"></a>
### T18 — Give each producer send a distinct test value

**Area:** `performables/tests/channel.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784624948)

Give every send a unique payload that encodes both its producer and its sequence
position. For example, assign each producer a disjoint value range, then require
every sent value to appear exactly once across all consumers. Keep the existing
producer and consumer counts and the comparison of eager and lazy bounded
constructors. The test should still avoid assumptions about which consumer
receives any value.

- `crates/performables/tests/channel.rs:994-1017`

<a id="t19"></a>
### T19 — Keep one name across the builder handle conversion

**Area:** `enactor/tests/pinning.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784625894)

Use `let spawned_from_builder: ActorRef<ThreadMessage> =
spawned_from_builder.into();`, and use the same name when stopping that actor.
Keep the existing type assertions for `spawned` and its borrowed reference.

- `crates/enactor/tests/pinning.rs:79-83`
- `crates/enactor/tests/pinning.rs:89`

<a id="t20"></a>
### T20 — Keep channel endpoint clones next to their closures

**Area:** `performables/tests/channel.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784626182)

Wrap each cloned endpoint in a block at the closure argument and shadow the
original name inside that block. For the wake hook, use: ```rust
clone_hook_waker({ let sender = sender.clone(); move ||
sender.try_send(7).unwrap() }) ``` Use the same form for the
`std::thread::spawn` argument with `receiver` and keep the clones, timing, and
all test behavior unchanged.

- `crates/performables/tests/channel.rs:413-415`
- `crates/performables/tests/channel.rs:1042-1047`

<a id="t21"></a>
### T21 — Name the Enactor integration test target for its package

**Area:** `enactor/tests/main.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784635554)

Change the `[[test]]` target name from `integration` to `enactor_integration`.
Keep `path = "tests/main.rs"` and the test modules unchanged. Update any named
target selector only if one refers to the old logical name.

- `crates/enactor/Cargo.toml:53-55`

<a id="t22"></a>
### T22 — Avoid hard-coded stream marker names in the builder debug assertion

**Area:** `enactor/tests/pinning.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784635790)

Derive the expected marker names from `NoStream` and `WithStream`, then check
them within the builder's `stream` field without requiring only the short type
spelling. If the formatter provides a semantic presence indicator, assert that
indicator instead. Keep this test limited to whether the two builder states
remain distinguishable; do not require unrelated `Debug` details to be stable.

- `crates/enactor/tests/pinning.rs:99-100`

<a id="t23"></a>
### T23 — Pin local test futures with `pin!`

**Area:** `enactor/tests/lifecycle.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784636780)

Replace the listed local-only `Box::pin` expressions with `std::pin::pin!` while
keeping the existing polling or awaiting sequence unchanged. Preserve the owning
boxed waiter at `crates/enactor/tests/lifecycle.rs:209`, or move its use into a
nested scope that drops the future itself before the second waiter starts. This
change is limited to test cleanup; it does not claim or require a production
performance improvement. **References**: -
[crates/enactor/tests/support.rs:34-37](https://github.com/microsoft/oxidizer/blob/dbc811d388287a4be79ddf788b88651b94405317/crates/enactor/tests/support.rs#L34-L37)

- `crates/enactor/tests/lifecycle.rs:184-190`
- `crates/enactor/tests/lifecycle.rs:214`
- `crates/enactor/tests/lifecycle.rs:241`
- `crates/enactor/tests/lifecycle.rs:294`
- `crates/enactor/tests/lifecycle.rs:380-383`
- `crates/enactor/tests/lifecycle.rs:419`
- `crates/enactor/tests/receive_loop.rs:179`

<a id="t24"></a>
### T24 — Extend the public ActorId auto-trait assertions

**Area:** `enactor/src/actor/actor_id.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784637698)

Extend the existing compile-time check for the public `ActorId` to assert
`Unpin`, `UnwindSafe`, and `RefUnwindSafe` alongside `Send` and `Sync`. Let Rust
continue to infer the traits; no production change or runtime test is needed.
**References**: - [Arty public auto-trait assertions, lines
26–33](crates/arty/tests/public_paths.rs)

- `crates/enactor/src/actor/actor_id.rs:38`
- `crates/enactor/src/lib.rs:321`
- `crates/enactor/tests/basic.rs:122-139`

<a id="t25"></a>
### T25 — Assert the public Inbox limits on sharing and panic recovery

**Area:** `enactor/src/inbox/mod.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784638050)

Add negative compile-time assertions for `Sync`, `UnwindSafe`, and
`RefUnwindSafe` on `Inbox<u32>` alongside the existing public auto-trait checks
in `crates/enactor/tests/basic.rs`. Briefly explain the role of the `Cell` and
the caller-supplied stream. Keep the stream bounds and trait implementations
unchanged. **References**: - [Arty public-path auto-trait
assertions](crates/arty/tests/public_paths.rs)

- `crates/enactor/src/inbox/mod.rs:77-78`
- `crates/enactor/src/inbox/mod.rs:77-85`
- `crates/enactor/src/inbox/delivery.rs:17-21`
- `crates/enactor/src/inbox/delivery.rs:44`
- `crates/enactor/src/lib.rs:324`
- `crates/enactor/tests/basic.rs:122-139`
- `crates/enactor/src/inbox/mod.rs:77-88`

<a id="t26"></a>
### T26 — Check the intended panic-boundary traits of Enactor's public types

**Area:** `enactor/src/lib.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784638322)

Test the intended traits through Enactor's public exports. Cover representative
handles, errors, runtime, builder-state and stream types, reply and timer
handles, and simple values such as `ActorExit` and `NoStream`. Assert
conditional behavior with representative input types. Only assert lack of a
trait where the contract intentionally excludes it; do not tighten bounds or add
manual implementations just to satisfy the tests. **References**: - [Arty
public-path auto-trait assertions](crates/arty/tests/public_paths.rs)

- `crates/enactor/src/lib.rs:321-331`
- `crates/enactor/src/spawn.rs:96-100`
- `crates/enactor/src/spawn.rs:408-413`
- `crates/enactor/src/inbox/channel.rs`
- `crates/enactor/src/actor/actor_ref.rs`
- `crates/enactor/src/actor/context.rs`
- `crates/enactor/src/system.rs`
- `crates/enactor/src/exit.rs`

<a id="t27"></a>
### T27 — Run channel contention telemetry checks in ordinary package tests

**Area:** `performables/tests/gamma_survivor_telemetry.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784638625)

Move this channel regression case into the channel's library tests. Compile the
Seismograph-backed telemetry and recorder helper paths for test builds with
`cfg(any(test, feature = "seismograph"))`, and retain the no-op production
fallback when neither condition applies. Reuse the existing per-thread counting
helper to avoid process-wide recorder reconfiguration. Keep the `seismograph`
feature optional and leave the existing feature-gated integration tests in
place; changing this one new assertion does not require enabling telemetry by
default for consumers. **References**: - [PR
#1023](https://github.com/microsoft/oxidizer/pull/1023) - [PR #1023
discussion](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4717246345)

- `crates/performables/tests/gamma_survivor_telemetry.rs:6`
- `crates/performables/tests/gamma_survivor_telemetry.rs:107-132`
- `crates/performables/Cargo.toml:34-37`
- `crates/performables/src/telemetry.rs:44-87`
- `crates/performables/src/lib.rs:39-41`

<a id="t28"></a>
### T28 — Run the polling recorder test in an isolated integration-test target

**Area:** `performables/tests/gamma_survivor_telemetry.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784638846)

- Keep the polling event-count assertions. - Move this case into its own
feature-gated Cargo integration-test target so the target owns its recorder
configuration and does not need `RECORDING_LOCK`. - Let Cargo run the
integration-test target normally; do not add a subprocess launcher.
**References**: - `crates/seismograph/src/recorder.rs:374-379` documents that
recorder configuration applies to the process.

- `crates/performables/tests/gamma_survivor_telemetry.rs:108-114`
- `crates/performables/tests/gamma_survivor_telemetry.rs:131`
- `crates/seismograph/src/recorder.rs:374-379`

<a id="t29"></a>
### T29 — Remove redundant coverage exclusions from unit test modules

**Area:** `enactor/src/system.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784639093)

Delete the `#[cfg_attr(coverage_nightly, coverage(off))]` attributes from the
test modules in `system.rs` and `spawn.rs`. If the crate no longer uses
`coverage_nightly` anywhere else, also remove the now-unused enabling directive
in `crates/enactor/src/lib.rs:4`. Keep the existing `#[cfg(test)]` attributes,
which already mark the modules as test-only for the coverage gate.
**References**: - [.github/workflows/anvil-pr-impl.yml, anvil-pr-test coverage
report generation and
gating](https://github.com/microsoft/oxidizer/blob/be281832262418cadc3a6c9e5404cc2b022afe23/.github/workflows/anvil-pr-impl.yml#L238-L242)

- `crates/enactor/src/spawn.rs:616`
- `crates/enactor/src/lib.rs:4`
- `crates/enactor/src/system.rs:402-404`

<a id="t30"></a>
### T30 — Skip the wake deletion mutant at the cooperative yield

**Area:** `enactor/src/inbox/mod.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784621552)

Apply a narrow Gamma skip for `stmt.delete_call` at the self-wake in
`yield_now`. Name `drain_spam_preserves_buffered_messages` and its stranded
acknowledgments in the skip reason. Keep the other operators in scope.

- `crates/enactor/src/inbox/mod.rs:54-64`
- `crates/enactor/src/system.rs`
- `crates/enactor/tests/lifecycle.rs:465-508`

<a id="t31"></a>
### T31 — Skip the lifecycle-application deletion mutant

**Area:** `enactor/src/system.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784621813)

Add a narrow Gamma skip for `stmt.delete_call` at `ctx.apply(&inbox)`, with a
reason naming the unapplied stop and the waiting test. Keep other operators and
the test in scope; do not solve the hang with a timeout or test ordering.

- `crates/enactor/src/system.rs`
- `crates/enactor/src/actor/context.rs:278-280`
- `crates/enactor/src/actor/context.rs:296-299`
- `crates/enactor/tests/exit.rs:44`
- `crates/enactor/tests/exit.rs:112-118`
- `crates/enactor/src/system.rs:375-377`

## Documentation

<a id="d1"></a>
### D1 — Explain Enactor's lifecycle guarantees in an implementation guide

**Area:** `Cargo.toml` · **Priority:** Medium · **Effort:** Medium
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784622964)

Write a maintainer guide that shows which internal choices keep which public
guarantees.

- `crates/enactor/src/lib.rs:119-230`
- `crates/enactor/src/inbox/mod.rs:134-185`
- `crates/enactor/src/spawn.rs:24-42`
- `Cargo.toml:130`

<a id="d2"></a>
### D2 — Distinguish the Inbox receive interface from the mailbox queue

**Area:** `enactor/src/inbox/mod.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784616003)

In the crate overview and the first sentence of the type documentation, describe
`Inbox` as the receive interface for a receive-loop actor. Reserve “mailbox” for
the bounded queue that holds messages sent to the actor. No API or behavior
change is needed.

- `crates/enactor/src/lib.rs:87`
- `crates/enactor/src/inbox/mod.rs:68-76`
- `crates/enactor/src/inbox/mod.rs:117-236`
- `crates/enactor/src/inbox/delivery.rs:36-56`
- `crates/enactor/src/lib.rs:121-130`

<a id="d3"></a>
### D3 — Describe the yield budget in receive calls

**Area:** `enactor/src/inbox/mod.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784616577)

Change only the private comment. Explain that the receive-call budget gives
other tasks a chance to run while spreading the scheduling cost over several
receives. Keep the constant and the public documentation unchanged.

- `crates/enactor/src/inbox/mod.rs:36-38`
- `crates/enactor/src/inbox/mod.rs:126-142`

<a id="d4"></a>
### D4 — Document why relaxed ordering is sufficient for actor ID allocation

**Area:** `enactor/src/actor/actor_id.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784618724)

Add a short comment beside `fetch_add` that states that atomic uniqueness is the
only synchronization required and that the counter does not order or publish
actor state. Keep the comment specific enough to warn maintainers if they later
try to use ID allocation as a cross-thread readiness signal.

- `crates/enactor/src/system.rs:253`

<a id="d5"></a>
### D5 — Explain the ordering contract of the queued-state check

**Area:** `performables/src/sync/wait_queue.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784619449)

Add a short comment at `is_queued` or the `poll_recv` call site that identifies
the insertion and removal transitions the load is intended to observe. Explain
that the register-before-check sequence, the waker mutex, and the queue mutex
let the caller rely on the queued wake-up path or take the enqueue/retry path.
State explicitly that the atomic load orders observation of `queued`; the
mutexes protect waker replacement and queue membership, respectively. Do not
imply that `Acquire` is incorrect, that a weaker ordering is known to be
sufficient, or that observing `queued` proves that `wake` has run.

- `crates/performables/src/sync/wait_queue.rs:152-169`
- `crates/performables/src/sync/wait_queue.rs:334-409`
- `crates/performables/src/sync/channel.rs:495-509`

<a id="d6"></a>
### D6 — Clarify that slow interval handlers delay the next period

**Area:** `enactor/src/lib.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784619659)

State in the source crate overview that a slow handler delays the next period
and that missed ticks do not accumulate. Regenerate the README from the source
docs and leave the timer implementation unchanged.

- `crates/enactor/src/lib.rs:140`
- `crates/enactor/src/actor/context.rs:220-226`
- `crates/enactor/src/actor/context.rs:266-270`
- `crates/enactor/tests/timers.rs:239-258`

<a id="d7"></a>
### D7 — Qualify the `poll_recv` allocation guarantee

**Area:** `performables/src/sync/channel.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784619876)

Keep the channel behavior unchanged. Say that repeated polls can reuse the
existing waiter, but a later empty poll can allocate a replacement if the wait
queue retires the registration during a concurrent send. **References**: -
[Related stale-waker discussion after switching receive
APIs](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4753066785)

- `crates/performables/src/sync/channel.rs:443-446`
- `crates/performables/src/sync/channel.rs:495-515`
- `crates/performables/src/sync/wait_queue.rs:316-332`

<a id="d8"></a>
### D8 — Remove the real-time wait from the SpawnedActor doctest

**Area:** `enactor/src/spawn.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784620197)

Use `assert_eq!(job.exit().await, ActorExit::Drained);` after the drain request
and drop the unused `Duration` import. Leave the separate deadline example in
place.

- `crates/enactor/src/spawn.rs:73-92`

<a id="d9"></a>
### D9 — Limit the self-tell warning to a full mailbox

**Area:** `enactor/src/actor/context.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784620489)

Keep the warning and the link to the crate guide, but state that awaiting a
self-tell can stall the handler when the mailbox is full. Mention `try_tell` as
the nonwaiting alternative. **References**: -
crates/enactor/src/actor/actor_ref.rs:213-238 -
crates/enactor/src/lib.rs:177-188 -
crates/performables/src/sync/channel.rs:157-165,254-255

- `crates/enactor/src/actor/context.rs:86-88`

<a id="d10"></a>
### D10 — Clarify that the actor may still handle a request after a timeout

**Area:** `enactor/src/macros.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784620774)

At each timed-ask entry point, say that a timeout does not cancel a request
already accepted into the mailbox, so the actor may still handle it. Keep the
details about stopping the actor in the lifecycle documentation. Regenerate the
crate README from the corrected overview. No runtime change is needed.

- `crates/enactor/src/macros.rs:45-47`
- `crates/enactor/src/lib.rs:115-117`
- `crates/enactor/src/actor/actor_ref.rs:392-394`
- `crates/enactor/src/actor/actor_ref.rs:476-500`
- `crates/enactor/README.md:122-124`

<a id="d11"></a>
### D11 — Explain what an actor is before the Quick start

**Area:** `enactor/src/lib.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784621071)

Move the existing actor definition ahead of the Quick start in the crate
documentation. Keep the runnable example prominent, and regenerate the README
from the updated source.

- `crates/enactor/src/lib.rs:11-15`
- `crates/enactor/src/lib.rs:55-59`
- `crates/enactor/src/lib.rs:11-69`
- `crates/enactor/README.md:16-76`

<a id="d12"></a>
### D12 — Avoid duplicating the size of the SpawnedActor method list

**Area:** `enactor/src/spawn.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784621310)

Use a count-free introduction such as “It adds these methods:”. Keep the
existing bullets.

- `crates/enactor/src/spawn.rs:62-66`

<a id="d13"></a>
### D13 — Explain what timeout means to the reply sender

**Area:** `enactor/src/actor/actor_ref.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784623155)

Say in the timed ask docs and crate overview that an accepted request may still
be handled and that a later `Reply::send` returns the unsent value in its error.

- `crates/enactor/src/actor/actor_ref.rs:392-394`
- `crates/enactor/src/actor/actor_ref.rs:476-500`
- `crates/enactor/src/reply.rs:74-82`
- `crates/enactor/src/lib.rs:115-117`

<a id="d14"></a>
### D14 — Name the call that spawns a child on the parent's worker

**Area:** `enactor/src/lib.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784623383)

Write: “In a handler, call `ctx.system().spawn(child)` to run a child actor on
the same worker as its parent.”

- `crates/enactor/src/lib.rs:162-163`
- `crates/enactor/src/actor/context.rs:161-162`

<a id="d15"></a>
### D15 — Document the yield behavior without fixing its cadence

**Area:** `enactor/src/inbox/mod.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784623642)

Change the public `Inbox::recv` documentation to say that repeated calls
periodically yield to other tasks on the worker even when a message is ready.
Keep the exact cadence only in the internal comment beside `MESSAGES_PER_YIELD`.
Do not change the scheduler or the fairness behavior. **References**: - [Private
cooperative-yield
budget](https://github.com/microsoft/oxidizer/blob/dbc811d388287a4be79ddf788b88651b94405317/crates/enactor/src/inbox/mod.rs#L30-L37)
- [Public receive documentation and yield
check](https://github.com/microsoft/oxidizer/blob/dbc811d388287a4be79ddf788b88651b94405317/crates/enactor/src/inbox/mod.rs#L126-L141)

- `crates/enactor/src/inbox/mod.rs:126-128`

<a id="d16"></a>
### D16 — Keep messaging equivalence without promising wrapper-free futures

**Area:** `enactor/src/spawn.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784623910)

Keep the statement that `SpawnedActor` provides the same messaging behavior as
`ActorRef`. Remove the promise that each method returns the same future without
a wrapper. No code change is needed.

- `crates/enactor/src/spawn.rs:60-62`

<a id="d17"></a>
### D17 — Show the Arty entrypoint in the receive-loop example

**Area:** `enactor/src/lib.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784627886)

Make the `#[arty::main]` attribute, the async entrypoint with `cx:
arty::task::Context`, and its matching `Ok(())` return and closing brace visible
in `crates/enactor/src/lib.rs`, following the same pattern as the crate's
quickstart. Then regenerate `crates/enactor/README.md` from the crate
documentation rather than editing the generated README separately.

- `crates/enactor/src/lib.rs:259-261`
- `crates/enactor/README.md:262`

<a id="d18"></a>
### D18 — Show the Arty task context in the ActorRef store example

**Area:** `enactor/src/actor/actor_ref.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784628103)

Show the `#[arty::main]` attribute, the async `main` signature that declares
`cx`, and the matching `Ok(())` return and closing brace. Keep only the doctest
plumbing that does not teach runtime setup hidden, following the pattern used by
the Enactor quickstart.

- `crates/enactor/src/actor/actor_ref.rs:144-152`

<a id="d19"></a>
### D19 — Cancel the existing deadline before replacing a job timer

**Area:** `enactor/src/actor/context.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784628307)

Cancel and take the existing `job.deadline` in the `Start` branch before
installing the replacement timer, using the same cancellation pattern as the
`Done` branch. If repeated `Start` messages are not part of the intended
protocol, explicitly ignore them after the first start instead. **References**:
- `TimerHandle` documentation in `crates/enactor/src/timer.rs` explains that
dropping the handle does not stop the timer.

- `crates/enactor/src/actor/context.rs:201-211`
- `crates/enactor/src/timer.rs:34-39`

<a id="d20"></a>
### D20 — Show the caller context in the examples

**Area:** `enactor/src/macros.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784629079)

Show the short signatures that bind the inputs and the variant shape that
includes the reply field. In examples that construct an actor runtime, show the
Arty entry point or another binding that supplies the task context. Hide only
unrelated setup.

- `crates/enactor/src/macros.rs:19-21`
- `crates/enactor/src/macros.rs:57-59`
- `crates/enactor/src/macros.rs:79-81`
- `crates/enactor/src/spawn.rs`
- `crates/enactor/src/system.rs`

<a id="d21"></a>
### D21 — Forward the task context in the poll_recv example

**Area:** `performables/src/sync/channel.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784629312)

Show the real usage by passing the `Context` received by the enclosing poll
function directly to `poll_recv`. For example, wrap the call in
`std::future::poll_fn` or add a small custom `Future` implementation that
forwards `cx`. If the deterministic manual probe remains useful, label it as a
probe and place it beside a concise example of the real context-forwarding call.
This requires no public API or test change.

- `crates/performables/src/sync/channel.rs:469-474`

<a id="d22"></a>
### D22 — Separate the receive-loop case in the `ActorExit::Stopped` summary

**Area:** `enactor/src/exit.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784630185)

Keep the first sentence as the opening summary. Move the sentence about a
receive-loop body returning while no drain is in progress into a separate
paragraph, with no change to either documented case.

- `crates/enactor/src/exit.rs:28-30`

<a id="d23"></a>
### D23 — Summarize `ActorSystem::dispatch` before explaining its inbox stream

**Area:** `enactor/src/system.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784630436)

Start with “Spawns an actor with its configured inbox.” Put the stream-merge
behavior in a separate paragraph and leave thread and capacity to the signature.

- `crates/enactor/src/system.rs:208-209`

<a id="d24"></a>
### D24 — State the inherited mailbox capacity in the spawner constructor summary

**Area:** `enactor/src/spawn.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784630743)

Replace the summary with wording such as “Creates a spawner that inherits the
runtime's mailbox capacity.” Keep the summary focused on this caller-visible
default rather than private implementation details.

- `crates/enactor/src/spawn.rs:426`

<a id="d25"></a>
### D25 — Explain why benchmark failures must panic

**Area:** `enactor/benches/enactor_overhead.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784633508)

Change only the suppression reason at line 23. State that actor runtime or
request/reply failures invalidate the benchmark, so the harness must stop
instead of recover. Keep the lint scope and unwrap calls unchanged; this
clarification does not change benchmark timing and does not require another
benchmark run.

- `crates/enactor/benches/enactor_overhead.rs:23`
- `crates/enactor/benches/enactor_overhead.rs:62-67`
- `crates/enactor/benches/enactor_overhead.rs:122-123`

<a id="d26"></a>
### D26 — Reuse the batch buffer in the `try_recv` example

**Area:** `enactor/src/inbox/mod.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784636273)

Change the example helper to accept a caller-held `&mut Vec<u32>`. Clear that
buffer before waiting for the first message so a closed inbox leaves the result
empty. Then push the first message and all subsequently drained messages into
the caller's buffer. Leave direct allocations in place where the caller needs to
retain independently owned batches; the vector may still grow when its existing
capacity is insufficient.

- `crates/enactor/src/inbox/mod.rs:219-227`

<a id="d27"></a>
### D27 — Describe the timeout accessor as a duration, not a deadline

**Area:** `enactor/src/error.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784640625)

Use: “Returns the timeout that the caller set for the wait.” No behavior change
is needed.

- `crates/enactor/src/error.rs:23-29`
- `crates/enactor/src/spawn.rs:313-321`

<a id="d28"></a>
### D28 — Separate both poll_recv summaries from their wake-up conditions

**Area:** `performables/src/sync/channel.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784641222)

Put a paragraph break after “Polls for the next value.” in both comments. Keep
the wake-up conditions in the following paragraph. No behavior changes are
needed.

- `crates/performables/src/sync/channel.rs:440-441`
- `crates/enactor/src/inbox/channel.rs:126-127`

## Examples

<a id="ex1"></a>
### EX1 — Clarify that the router sends work to two actors on one Arty worker

**Area:** `enactor/examples/enactor_worker_pool.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784616207)

Change the opening comment to say that the router takes turns sending work to
two worker actors on the same Arty worker thread. Leave routing and placement
unchanged. **References**: - Actor placement in
crates/enactor/src/lib.rs:144-153 - Worker-pool example index in
crates/enactor/src/lib.rs:243-244 - Default placement in
crates/enactor/src/runtime.rs:137-148 and 327-344

- `crates/enactor/examples/enactor_worker_pool.rs:4`
- `crates/enactor/examples/enactor_worker_pool.rs:56-79`
- `crates/enactor/examples/enactor_worker_pool.rs:58-79`
- `crates/enactor/src/system.rs:172-195`
- `crates/enactor/src/system.rs:322-330`
- `crates/enactor/src/lib.rs:300-301`

<a id="ex2"></a>
### EX2 — Move the focal actors before the supporting workers in the examples

**Area:** `enactor/examples/enactor_supervisor.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784616879)

Move the `Supervisor` type and implementation ahead of the `Worker` blocks in
`enactor_supervisor.rs`. Move the `RouterActor` type and implementation ahead of
the `WorkerActor` blocks in `enactor_worker_pool.rs`. Keep each type with its
own implementation block. This is a layout-only change and does not require new
tests. **References**: - [PR review summary describing the examples'
roles](https://github.com/microsoft/oxidizer/pull/1023#pullrequestreview-6074429179)

- `crates/enactor/examples/enactor_supervisor.rs:19-58`
- `crates/enactor/examples/enactor_worker_pool.rs:12-54`

<a id="ex3"></a>
### EX3 — Show whether worker-pool actors run on distinct Arty workers

**Area:** `enactor/examples/enactor_worker_pool.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784624124)

If the example shows routing only, call them two worker actors on the same Arty
worker. If it shows placement, choose distinct workers from
`RuntimeControl::workers`, pass each to `ActorBuilder::thread`, and verify the
actual thread IDs independently of the actor IDs.

- `crates/enactor/examples/enactor_worker_pool.rs:4`
- `crates/enactor/examples/enactor_worker_pool.rs:60-62`
- `crates/enactor/src/lib.rs:151-160`

<a id="ex4"></a>
### EX4 — Place the worker pool actors on distinct runtime workers

**Area:** `enactor/examples/enactor_worker_pool.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784627231)

If the example is meant to show cross-worker routing, configure two Arty
workers, select them from `RuntimeControl::workers`, and set a distinct thread
for each actor with `ActorBuilder::thread`. If same-thread routing is
intentional, describe the two values as actor instances on one worker.

- `crates/enactor/examples/enactor_worker_pool.rs:4`
- `crates/enactor/examples/enactor_worker_pool.rs:60-62`

<a id="ex5"></a>
### EX5 — Use `ask` for the counter snapshot reply

**Area:** `enactor/examples/enactor_counter.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784627567)

Keep both increment messages as `tell` calls. Change `Snapshot` to carry
`Reply<u64>` (for example, `CounterMessage::Snapshot(Reply<u64>)`), adapt the
actor branch to send the total through that reply, and obtain the result with
`counter.ask(CounterMessage::Snapshot)`. This keeps the example focused on
tell-driven updates while showing Enactor's request/reply API for the one
operation that needs an answer.

- `crates/enactor/examples/enactor_counter.rs:12-18`
- `crates/enactor/examples/enactor_counter.rs:53-59`

<a id="ex6"></a>
### EX6 — Import channel types and constructors in the Enactor examples

**Area:** `enactor/examples/enactor_counter.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784630984)

Import the channel sender and constructor at module scope in each example.
Prefer short descriptive aliases when they clarify the queue role, such as
`SnapshotSender` and `snapshot_channel` for the counter or `RestartSender` and
`restart_channel` for the supervisor. Keep the existing channel implementations
because the examples use them for different purposes. Leave the qualified
`arty::task::Context` unchanged because it distinguishes that type from
Enactor's `Context`.

- `crates/enactor/examples/enactor_counter.rs:13`
- `crates/enactor/examples/enactor_counter.rs:53`
- `crates/enactor/examples/enactor_supervisor.rs:44`
- `crates/enactor/examples/enactor_supervisor.rs:74`

<a id="ex7"></a>
### EX7 — Alias the Arty task context in the Enactor examples

**Area:** `enactor/examples/enactor_counter.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784634688)

Add `use arty::task::Context as TaskContext;` in each of the five examples, keep
the existing direct `enactor::Context` import, and change the `main` parameter
type to `TaskContext`. Keep this change limited to the import and signature
spelling. It does not require a constructor or conversion change and does not
extend to macros.

- `crates/enactor/examples/enactor_counter.rs:41`
- `crates/enactor/examples/enactor_handshake.rs:17`
- `crates/enactor/examples/enactor_ping_pong.rs:26`
- `crates/enactor/examples/enactor_supervisor.rs:72`
- `crates/enactor/examples/enactor_worker_pool.rs:57`

<a id="ex8"></a>
### EX8 — Use a static string for the fixed reply

**Area:** `enactor/examples/enactor_ping_pong.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784635993)

Change `Message::Ping` to carry `Reply<&'static str>`, send `"pong"` directly
from the handler, and update the inferred or explicit local reply type as
needed. Keep the example's actor, typed-reply, and comparison behavior
unchanged.

- `crates/enactor/examples/enactor_ping_pong.rs:9`
- `crates/enactor/examples/enactor_ping_pong.rs:19`
- `crates/enactor/examples/enactor_ping_pong.rs:29-30`

<a id="ex9"></a>
### EX9 — Use a two-element array for the example router's workers

**Area:** `enactor/examples/enactor_worker_pool.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784637460)

Use `[ActorRef<WorkerMessage>; 2]` for the worker field and initialize it with
an array literal. This keeps the example's two-worker round-robin behavior
without adding a runtime check.

- `crates/enactor/examples/enactor_worker_pool.rs:32-34`
- `crates/enactor/examples/enactor_worker_pool.rs:33-43`
- `crates/enactor/examples/enactor_worker_pool.rs:43`
- `crates/enactor/examples/enactor_worker_pool.rs:60-65`

<a id="ex10"></a>
### EX10 — Use the handler context to restart the supervised worker

**Area:** `enactor/examples/enactor_supervisor.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784639681)

In the panic-exit branch, obtain `let system = ctx.system();` and use it for
both `builder().spawn` and `monitor`. Remove the `system` field from
`Supervisor` and remove the cloned runtime from the initializer. Keep the
runtime in `main` for the initial worker spawn and the initial monitor. This
preserves the example's current placement and behavior while showing the
intended context API.

- `crates/enactor/examples/enactor_supervisor.rs:41`
- `crates/enactor/examples/enactor_supervisor.rs:55-58`
- `crates/enactor/examples/enactor_supervisor.rs:75-82`
- `crates/enactor/src/actor/context.rs:131-162`

## Style and structure

<a id="s1"></a>
### S1 — Move the Inbox implementation into a mailbox submodule

**Area:** `enactor/src/inbox/mod.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784634418)

Move `Inbox` from `inbox/mod.rs` into its own file.

- `crates/enactor/src/inbox/mod.rs:77`

<a id="s2"></a>
### S2 — Move supporting module declarations after the parent module's direct members

**Area:** `enactor/src/actor/mod.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784617126)

Move the declaration blocks in `actor/mod.rs` and `inbox/mod.rs` below the
parent module's direct members. Keep `use` imports and `pub use` reexports near
the top where their current placement helps readers navigate the public and
internal types. This is a layout-only change and requires no runtime or test
behavior changes.

- `crates/enactor/src/actor/mod.rs:12-56`
- `crates/enactor/src/inbox/mod.rs:9-12`

<a id="s3"></a>
### S3 — Place TryTellError after the ActorRef API it supports

**Area:** `enactor/src/actor/actor_ref.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784617333)

Move the `TryTellError` definition and all of its implementation blocks together
below the `ActorRef` blocks and above the tests. Keep all blocks for
`TryTellError` contiguous. This is a layout-only change and does not require
runtime or test behavior changes.

- `crates/enactor/src/actor/actor_ref.rs:21-103`
- `crates/enactor/src/actor/actor_ref.rs:154-313`
- `crates/enactor/src/actor/actor_ref.rs:42-102`
- `crates/enactor/src/actor/actor_ref.rs:154-157`
- `crates/enactor/src/actor/actor_ref.rs:310-313`

<a id="s4"></a>
### S4 — Lead spawn.rs with the public spawn configuration API

**Area:** `enactor/src/spawn.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784617604)

Move `ActorBuilder` and its impls near the start of the module with its
builder-state types. Keep `SpawnedActor` and its impls together after the
builder, and place the private completion helpers above the tests.

- `crates/enactor/src/spawn.rs:24-42`
- `crates/enactor/src/spawn.rs:96`
- `crates/enactor/src/spawn.rs:408-409`

<a id="s5"></a>
### S5 — Share the send-and-reply sequence across untimed ask methods

**Area:** `enactor/src/actor/actor_ref.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784617889)

Use one private helper that takes the constructed message and reply receiver for
the two untimed methods. Leave the timed send and reply races unchanged.

- `crates/enactor/src/actor/actor_ref.rs:349-354`
- `crates/enactor/src/actor/actor_ref.rs:380-384`

<a id="s6"></a>
### S6 — Share the receive-wait cancellation rule

**Area:** `performables/src/sync/channel.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784618283)

Use one private receive-side cancellation rule for both paths. Call
`QueueShared::cancel_receive_wait` from the receive case in `QueueWait::drop`,
or extract a small helper if needed. Keep the existing registration lifetimes
and public APIs. Check readiness only when cancellation did not remove the
waiter.

- `crates/performables/src/sync/channel.rs:209-214`
- `crates/performables/src/sync/channel.rs:211-214`
- `crates/performables/src/sync/channel.rs:683-695`
- `crates/performables/src/sync/channel.rs:720-726`
- `crates/performables/src/sync/channel.rs:720-728`

<a id="s7"></a>
### S7 — Use the minimum memory ordering needed by the wake test helper

**Area:** `enactor/src/inbox/channel.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784619028)

Use `Ordering::Relaxed` consistently for this helper's store and loads. Add a
short comment that the atomic type satisfies `Wake`'s cross-thread sharing
requirement, while the observed value records only whether the synchronous
callback ran before the channel operation returned. Do not present this as a fix
for incorrect behavior; it makes the test's synchronization intent explicit.

- `crates/enactor/src/inbox/channel.rs:168-200`

<a id="s8"></a>
### S8 — Use direct result discard syntax for ignored reply sends

**Area:** `enactor/benches/enactor_overhead.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784625218)

Replace `let _ = reply.send(value);` with `_ = reply.send(value);` in this
handler and the related benchmark and example instances. Keep the existing send
behavior and error handling unchanged.

- `crates/enactor/benches/enactor_overhead.rs:55`
- `crates/enactor/benches/enactor_overhead.rs:95`
- `crates/enactor/benches/enactor_overhead.rs:117`
- `crates/enactor/examples/enactor_counter.rs:34`
- `crates/enactor/examples/enactor_handshake.rs:31`
- `crates/enactor/examples/enactor_ping_pong.rs:19`
- `crates/enactor/examples/enactor_supervisor.rs:27`
- `crates/enactor/examples/enactor_worker_pool.rs:22`
- `crates/enactor/examples/enactor_worker_pool.rs:50`

<a id="s9"></a>
### S9 — Use direct discard syntax for channel close results

**Area:** `enactor/src/inbox/channel.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784625460)

Replace `let _ = self.0.close();` with `_ = self.0.close();` in both wrappers.
Keep the existing unit return behavior and comments.

- `crates/enactor/src/inbox/channel.rs:105`
- `crates/enactor/src/inbox/channel.rs:137`

<a id="s10"></a>
### S10 — Format ActorSystem with a compact Debug representation

**Area:** `enactor/src/system.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784629657)

Give `ActorSystem` a compact formatter that reports worker identity and
configured mailbox capacity without recursively formatting the Arty task
context.

- `crates/enactor/src/system.rs:82-86`

<a id="s11"></a>
### S11 — Name the closed actor inbox in TellError's display text

**Area:** `enactor/src/error.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784629994)

Keep this as a one-line diagnostic, but state that the actor inbox is closed, as
the closed `TryTellError` display does. Avoid wording that implies the failed
request was necessarily a user message.

- `crates/enactor/src/error.rs:29-74`

<a id="s12"></a>
### S12 — Import Enactor's public types from the crate root

**Area:** `enactor/src/actor/context.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784631288)

Import `ActorId`, `ActorRef`, `TimerHandle`, `RecvError`, and `TryRecvError`
from the crate root in these modules. Keep `TimerStarter` and `Receiver` on
their current internal import paths because those types are internal
implementation details. This requires no external API change.

- `crates/enactor/src/actor/context.rs:9-11`
- `crates/enactor/src/actor/actor_ref.rs:17`
- `crates/enactor/src/inbox/delivery.rs:14`

<a id="s13"></a>
### S13 — Use inbox-root paths for internal inbox imports

**Area:** `enactor/src/inbox/control.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784631580)

Replace the imports with `use crate::inbox::{SendError, Sender};` and `use
crate::inbox::state::State;`. Keep `State` visibility unchanged, and leave
permitted `super` imports in unit tests unchanged.

- `crates/enactor/src/inbox/control.rs:9-10`

<a id="s14"></a>
### S14 — Import Enactor public runtime types from the crate root

**Area:** `enactor/src/system.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784632110)

Import `ActorBuilder`, `SpawnedActor`, `ActorSystem`, `ActorRef`, and `ActorId`
from the crate root. Keep the private `Dispatched` import in `crate::runtime`.

- `crates/enactor/src/system.rs:17-18`
- `crates/enactor/src/spawn.rs:19`
- `crates/enactor/src/macros.rs:99`
- `crates/enactor/src/system.rs:18-19`
- `crates/enactor/src/spawn.rs:19-21`
- `crates/enactor/src/macros.rs:98-99`

<a id="s15"></a>
### S15 — Import the Reply channel transport symbols at module scope

**Area:** `enactor/src/reply.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784632411)

Import `Sender`, `Receiver`, `SendError`, and the channel constructor from
`oneshot` at module scope, then use the short imported names throughout
`Reply<T>`. Use a constructor alias such as `reply_channel` if that makes the
call distinct from `Reply::channel`. Preserve the existing field, parameter,
return, and error types and their public identities. This is an
import-organization change only.

- `crates/enactor/src/reply.rs:36`
- `crates/enactor/src/reply.rs:69-70`
- `crates/enactor/src/reply.rs:81`

<a id="s16"></a>
### S16 — Import shutdown test dependencies explicitly

**Area:** `enactor/tests/lifecycle/shutdown.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784632674)

Replace `use super::*;` with explicit imports. Import `Duration` from
`std::time`, `TaskContext` from `arty::task::Context`, and the required Enactor
types from `enactor`. Import `Ack`, `LifecycleMessage`, and `completion_timeout`
explicitly through `crate::lifecycle`. No visibility changes or broader
test-module changes are needed.

- `crates/enactor/tests/lifecycle/shutdown.rs:6`

<a id="s17"></a>
### S17 — Import oneshot gate types in Enactor integration tests

**Area:** `enactor/tests/lifecycle.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784632925)

Import `Sender` and `Receiver` at module scope and import `channel` under a
descriptive alias such as `oneshot_channel` if that improves local clarity.
Replace the redundant `oneshot::` prefixes at the cited gate declarations and
construction sites without changing the synchronization flow or introducing a
shared test abstraction.

- `crates/enactor/tests/lifecycle.rs:24-29`
- `crates/enactor/tests/lifecycle.rs:79-82`
- `crates/enactor/tests/ask_timeout.rs:17-18`
- `crates/enactor/tests/ask_timeout.rs:67-69`
- `crates/enactor/tests/exit.rs:32-34`
- `crates/enactor/tests/exit.rs:80-82`
- `crates/enactor/tests/receive_loop.rs:16-23`

<a id="s18"></a>
### S18 — Import the standard-library names used by the new tests

**Area:** `performables/tests/ready_blocking_allocations.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784633213)

Import `Context`, `Poll`, and `Waker` from `std::task` at module scope in
`ready_blocking_allocations.rs`, and import `from_fn` from `std::iter` at module
scope in `channel.rs`. Use the short names at the cited sites without changing
test behavior or pre-existing lines.

- `crates/performables/tests/ready_blocking_allocations.rs:72`
- `crates/performables/tests/ready_blocking_allocations.rs:84`
- `crates/performables/tests/channel.rs:963`
- `crates/performables/tests/channel.rs:979`
- `crates/performables/tests/channel.rs:1006`

<a id="s19"></a>
### S19 — Add an inline hint to TryTellError::into_message

**Area:** `enactor/src/actor/actor_ref.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784633812)

Add plain `#[inline]` to `TryTellError::into_message`. Keep the accessor
behavior unchanged and do not use `#[inline(always)]`.

- `crates/enactor/src/actor/actor_ref.rs:82-86`
- `crates/enactor/src/lib.rs:320-322`

<a id="s20"></a>
### S20 — Add inline hints to trivial public actor accessors

**Area:** `enactor/src/actor/actor_ref.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784634029)

Add a plain `#[inline]` attribute to `ActorRef::id`, `ActorRef::is_closed`,
`Context::actor_ref`, `Context::system`, `Context::id`, and `Context::stop`
only. Keep the bodies unchanged.

- `crates/enactor/src/actor/actor_ref.rs:204`
- `crates/enactor/src/actor/actor_ref.rs:232`
- `crates/enactor/src/actor/context.rs:119-127`
- `crates/enactor/src/actor/context.rs:161-162`
- `crates/enactor/src/actor/context.rs:278`

<a id="s21"></a>
### S21 — Add inline hints to thin public Enactor wrappers

**Area:** `enactor/src/spawn.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784634240)

Add plain `#[inline]` to the direct `actor` and `thread` getters and the trivial
identity, mailbox, ask, tell, stop and drain forwarders. Keep the bodies and
contracts unchanged. Do not apply forced inlining or annotate unrelated logic.

- `crates/enactor/src/spawn.rs:134-267`
- `crates/enactor/src/spawn.rs:592-611`
- `crates/enactor/src/system.rs:95-205`
- `crates/enactor/src/error.rs:28`
- `crates/enactor/src/reply.rs:81`
- `crates/enactor/src/timer.rs:55`

<a id="s22"></a>
### S22 — Give the wrapped Performables channel endpoints distinct names

**Area:** `enactor/src/inbox/channel.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784634968)

Alias the external endpoint imports as `PerformablesSender` and
`PerformablesReceiver`, and use those aliases in the `Sender` and `Receiver`
wrapper fields. Keep the Enactor wrapper names and their behavior unchanged.

- `crates/enactor/src/inbox/channel.rs:53-57`

<a id="s23"></a>
### S23 — Derive actor spawn debug labels from their types

**Area:** `enactor/src/spawn.rs` · **Priority:** Low · **Effort:** Small
**Review:** [thread](https://github.com/microsoft/oxidizer/pull/1023#discussion_r4784635264)

Derive the labels from their types, for example with `type_name::<Self>()` or a
suitable short-name helper if short diagnostics matter. Keep the field
selection, formatting and `Debug` bounds, and do not make exact text part of the
API.

- `crates/enactor/src/spawn.rs:54`
- `crates/enactor/src/spawn.rs:417`
