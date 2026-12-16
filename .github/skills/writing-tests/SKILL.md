---
name: writing-tests
description: |
  Apply this repository's test policy when you add or change tests. Test public
  behavior through public APIs and test utilities. Keep tests deterministic,
  fast, and independent of real I/O. Use unit tests for internal component
  contracts that public APIs cannot exercise.
---

# Writing tests

This skill is the repository guide for developer agents that write tests.
Review agents apply the companion review rules in
`.github/skills/code-review/test-review.md`.

## Test behavior through public APIs

Test public behavior and API contracts through public APIs under
`crates/<crate>/tests/`.

Unit tests must run strictly in-process. They must not access the filesystem,
network, or subprocesses. Compile-time `include_str!` and `include_bytes!` reads
are allowed.

Integration tests must inject controlled collaborators for ordinary scenario
matrices. Keep real subprocess and I/O integration tests when process behavior
or OS-resource behavior is the documented contract. Prepare shared test
executables before invoking the test runner and pass their exact paths. Keep all
runtime filesystem writes in isolated OS temporary directories outside the Git
worktree.

Expose a public `test-util` feature only for customer-useful fakes. Keep this
feature disabled by default. Keep internal unit-test mocks private with
`#[cfg(test)]`.

Host shared internal fixtures that depend on the crate under test in the
implementation package behind `private-test-util`. This avoids a dependency
cycle. For shared internal fixtures that do not depend on the crate under test,
use a separate `publish = false` testing package for a public package. Use
`private-test-util` for a private package. Do not compile a shared helper module
under `tests/` into multiple integration test binaries.

Never let conditionally compiled test-only code alter unconditional production
behavior.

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

Target less than one second for each test, excluding compilation. Prefer
in-memory values and injected collaborators. Bound loops and explored schedules,
and enforce work bounds rather than machine timing.

Miri tests must finish within 10 seconds. Reduce workloads first, including
workloads changed with `cfg(miri)`. Use
`#[cfg_attr(miri, ignore = "...")]` only as a last resort when a test truly
requires a large dataset or an unsupported dependency. Keep hand-rolled
synchronization tests multithreaded and run them under Miri, including many-seeds
coverage in scheduled runs.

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
