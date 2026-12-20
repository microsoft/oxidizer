---
name: writing-tests
description: |
  Apply this repository's test policy when you add or change tests. Test public
  behavior through public APIs and test utilities. Keep tests deterministic,
  fast, and independent of uncontrolled external state. Use unit tests for
  internal component contracts that public APIs cannot exercise.
---

# Writing tests

This skill is the repository guide for developer agents that write tests.
Review agents apply the companion review rules in
`.github/skills/code-review/test-review.md`.

## Test behavior through public APIs

Test public behavior and API contracts through public APIs under
`crates/<crate>/tests/`.

Use unit tests in `src/` for private implementation details and internal
component contracts that public APIs cannot exercise. If those details interact
with the operating system, unit tests may exercise filesystem, network, or
subprocess behavior when that interaction is the subject of the test. Use
integration tests in `tests/` to exercise public API usage and to provide
explicit process isolation.

Prefer controlled in-memory fakes and doubles for ordinary scenario matrices.
Keep tests fast and deterministic, and exercise real operating-system
interactions only where they provide the private implementation or public API
coverage that the test owns. Tests must never depend on external network
services, host configuration, or credentials. Runtime filesystem writes and tests exercising real filesystem behavior must
use isolated operating-system temporary directories that clean up when the
test ends. Treat the Git worktree as read-only. Compile-time `include_str!` and
`include_bytes!` reads remain useful for ordinary fixtures.

Never invoke Cargo or `rustc` inside a test or fixture constructor. Prepare
shared test executables before invoking the test runner and pass their exact
paths.

A private crate is always private API. A crate is private when it has
`publish = false`, or when its documentation defines its API as internal-only.
This remains true when the crate is published so that a public facade crate can
re-export parts of it. A published crate that users are meant to use directly is
a public API crate.

Follow these rules when the tests need shared support:

- A public API crate exposes a non-default `test-util` feature only for
  customer-facing fakes. These fakes help users test their own code. Do not
  expand the public API only to support the crate's own integration tests.
- Put shared internal integration-test helpers that do not depend on the public
  API crate under test in a separate `publish = false` testing crate, such as
  `foo_testing`. Add this crate only as a dev-dependency. The whole crate is
  private test-only API, so it does not need a feature gate.
- Put shared internal fixtures needed by the public facade's tests in the
  private implementation crate. The fixtures use implementation-owned types
  directly; they do not depend on the public facade. Expose them as `pub` items
  behind a non-default `private-test-util` feature, and let the facade's tests
  enable that feature on the implementation crate through a dev-dependency.
  This avoids a dependency cycle.
- A private API crate can expose shared internal test helpers as `pub` items
  behind a non-default `private-test-util` feature. A dedicated `publish = false`
  testing-only crate can expose those helpers directly without a feature gate.
- Keep unit-test mocks in `#[cfg(test)]` in every crate.

Do not compile a shared helper module under `tests/` into multiple integration
test binaries. Use a shared support crate instead.

Prefer a dedicated `publish = false` `foo_testing` crate, or `private-test-util`
on a private crate, over merging integration test binaries with different
feature requirements. Merge integration test binaries only when all consumers
have the exact same Cargo `required-features`. Do not gate test cases in an
integration test binary with `#[cfg(feature = "...")]`, because this hides
skipped tests when the feature is disabled. Declare feature requirements with
Cargo `[[test]] required-features` instead.

Never let conditionally compiled test-only code alter unconditional production
behavior.

Do not add test-only steps to a crate's Cargo build script (`build.rs` or the
path set by `package.build` in `Cargo.toml`). This includes generating ad-hoc
deterministic test fixtures or helpers and probing tools solely for tests.

An API or ecosystem tool can use `build.rs` as the standard way to generate code
for production scenarios. For example, gRPC and protobuf tools generate
production code and benchmark code as well as test code. In these cases, the
same `build.rs` pattern can generate code for tests, including tests in
dedicated test crates.

Unit tests cover internal component contracts that public APIs cannot exercise.
Test each internal contract, not incidental implementation details.

## Assert contractual outcomes

Assert every documented contract guarantee. Do not enforce behavior the
contract leaves unspecified. Tests must not ossify implementation details.

Use exact string equality or `insta` snapshots when the full string or structured
output is contractual. Otherwise, assert only guaranteed properties such as a
prefix, containment, error category, presence, nonemptiness, or a permitted
variant. Accept every outcome the contract allows.

Macro output has an exception to this rule. See
`## Test macro output directly`.

Put independent contract checks in separate, responsibility-named tests unless
they require shared stateful or expensive setup. Prefer shared immutable
prerequisites or setup helpers over combining unrelated assertions.

Exercise real behavior, or use static assertions to check compiler behavior.
Do not inspect static file or field contents without exercising functionality.

Add brief comments that connect complex setup and non-obvious contractual
assertions to the contract.

## Test macro output directly

Do not use `trybuild` in this workspace. It runs Cargo inside tests and
requires workarounds for those builds. Its diagnostic output varies across
compiler versions and sometimes across machines.

Macro output is rarely contractual. Even so, `insta` snapshot testing of
generated code or error output is an accepted practical tradeoff between test
complexity and coverage. This approach intentionally tests implementation
details. Document that intentional dependency in the test comments or in the
macro package's implementation guide.

Use direct assertions when the exact macro output is contractual.

Do not compare diagnostics rendered by rustc. Keep one test if another test
already covers the same behavior.

## Keep tests deterministic and fast

Control all inputs and dependencies. Do not depend on test order, host state,
wall-clock time, random values, external services, or developer credentials.

Prefer these workspace tools:

- Use `fakeable` to create controlled fakes and mocks.
- Use `future_assert` to test future behavior without starting a runtime.
- Use a frozen `tick` clock and advance time explicitly.
- Use `insta` snapshots when exact string or structured output is contractual.

Unit tests must not use a real-time clock for measurements or failure timeouts.
When a test cannot use a fake clock, set each timeout large enough that it
never triggers, including during failure handling. A last-chance watchdog can
guard CI from a hang, but disable it under mutation testing.

Bounded fuzzing campaigns may use real-time duration budgets. Each campaign must
use a unique seed or preserve corpus state for later runs.

Tests must remain order-independent and produce the same result under
`cargo test` and `cargo nextest`.

Unit tests must not modify thread-global or process-global state. Design logic
not to depend on global state whenever practical. If a test must modify global
state and refactoring is impractical, put it in a dedicated Cargo integration
test binary under `tests/` so that it runs in its own process. Serialize it with
other global-state-modifying tests when the binary can contain more than one
such test. Every reader and writer must hold mutual exclusion from setup
through cleanup. Restore the original state before releasing the lock, whether
the test succeeds or fails. If multiple processes may concurrently access a
shared mutable external resource, every process must use cross-process
synchronization.

An isolated integration test that also needs private implementation details
may require a private implementation crate pattern: a `foo` facade with a
`foo_impl` crate that exposes test access through `private-test-util`, as
described in `docs/private-test-utils.md`. Do not add `private-test-util` to a
public API crate only for these tests. Preferring a design without global state
avoids this extra crate split when it is not otherwise useful.

Deterministic tracing infrastructure with a process-lifetime scope, such as
the global tracing subscriber required by `docs/tracing-tests.md`, is exempt
only from the per-test lock-and-restore rule when repository policy explicitly
requires one shared initialization. This exception does not waive the other
rules. When a test binary uses process-global capture helpers, every test in
that binary must be serialized, for example with `#[serial]`, not only the tests
that emit into the sink. Thread-local capture can remain local to its test.

Target less than one second for each test, excluding compilation. Prefer
in-memory values and injected collaborators. Bound loops and explored schedules,
and enforce work bounds rather than machine timing.

Miri tests must finish within 10 seconds. Reduce workloads first, including
workloads changed with `cfg(miri)`. Prefer a reasoned
`#[cfg_attr(miri, ignore = "...")]` for an individual scenario. This includes a
pure-safe scenario that only duplicates retained safe coverage and has no
Miri-specific value, as well as a scenario that requires a large dataset or an
unsupported dependency. Name the retained coverage in the reason.

Use `cfg(not(miri))` for an entire duplicated pure-safe module or integration
target, and explain which selected Miri tests retain the relevant unsafe path.
Keep hand-rolled synchronization tests multithreaded and run them under Miri,
including many-seeds coverage in scheduled runs.

Add bounded fuzz targets for complex state machines and parsers.

## Preserve behavior tests during implementation changes

Apply these rules to all behavioral tests, not only integration tests.

If a refactor or performance change preserves public behavior, do not rewrite
existing tests to match internal implementation details. Add tests when the
change needs more coverage.

If a change intentionally alters public behavior, update the affected tests.
Describe the contract and test changes clearly in the pull request.

Do not weaken contractual assertions, skip tests, or delete coverage to make a
change pass. Replacing an overconstrained assertion that enforces undocumented
implementation details with a contractual assertion is a valid fix.

Under mutation testing, suppress a surviving mutation that represents another
contract-valid behavior instead of tightening a test beyond the contract. A
mutation must not cause an infinite loop or a hung test. Catch nontermination
deterministically, for example with progress checks or debug assertions, or skip
the mutation.
