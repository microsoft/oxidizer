# TODO

The open work for the `enactor` crate, most of it from the review of the pull
request that added the crate. Completed items are deleted rather than kept as
history.

## Contents

### Testing

- [T1](#t1) — Add bounded sequence fuzzing for inbox lifecycle transitions
- [T2](#t2) — Add bounded sequence fuzzing for channel receive registration

### Style and structure

- [S19](#s19) — Add an inline hint to TryTellError::into_message
- [S20](#s20) — Add inline hints to trivial public actor accessors
- [S21](#s21) — Add inline hints to thin public Enactor wrappers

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

## Style and structure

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
