---
name: writing-tests
description: Provides instructions for writing automated tests in Rust workspaces. Use this skill before writing, modifying or reviewing any tests to understand what is expected of you.
---

# Thorough test coverage is expected

Prioritize testing public API contracts. We expect complete test coverage of the public API surface.

In public API crates, all Cargo feature flags define public API surface, including feature flags such as `test-util` - we do not lower expectations for API surface merely because it is behind a feature flag. (`private-test-util` must never appear on a public API crate.)

Behavior that cannot be reached through public API surface must be tested via a suitable private API surface. Mocking should be used to orchestrate logic flows that are otherwise difficult to trigger
through the public API. If insufficient mocking capability exists, it is often a sign that a private API needs a redesign for better testability - do not merely give up and fall back to testing with real dependencies.

Chapter rationale: subjective preference.

# Assert only documented behavior

Any assertion in a test should be justified by one of the following:

* Public API contract or API documentation.
* Design document.
* Private API contract or API documentation.

The rationale may be implicit (e.g. it is obvious that you must open a file before reading from it) but must be justifiable based on one of the sources listed above. The justification does not need to be written down explicitly unless it is difficult to infer from the context.

Incidental implementation details should not be directly or indirectly asserted in tests (e.g. how many times a future is polled in a test, or the exact order of internal operations, unless it is part of the documented behavior). If this results in mutation testing alerting on mutants (e.g. changing the internal order of operations), those specific mutant alerts must be suppressed as they are permitted behavior under the documented API contract. Tests must not ossify implementation details by making valid alternate behavior fail tests.

Deviations from this must be explicitly justified with inline comments in the test code itself. For example, testing macros is often only practical by comparing the generated code against a known-good copy, even though the actual code emitted by a macro is never contractually guaranteed. Exceptions like this are fine as long as justifying comments exist.

Chapter rationale: asserting incidental implementation details is an antipattern that results in unnecessary test suite churn/complexity/size and leads to ossification, creating a situation where legitimate changes that do not break any documented behavior cause test failures.

## Uncaught mutants are not errors

Under mutation testing, suppress a surviving mutation that represents another
contract-valid behavior instead of tightening a test beyond the contract.

## String comparisons

Use exact string equality or `insta` snapshots when the full string or structured
output is contractual. Otherwise, assert only guaranteed properties such as a
prefix, containment, error category, presence, nonemptiness, or a permitted
variant. Accept every outcome the contract allows.

## Verifying macro output

Exact macro output is typically not contractual. Even so, `insta` snapshot testing of
generated code or error output is an accepted practical tradeoff between test
complexity and coverage. This approach intentionally tests implementation
details. Document that intentional dependency in the test comments or in the
macro package's implementation guide.

Do not use `trybuild` to test macro execution. It runs Cargo inside tests and
requires workarounds for those builds. Its diagnostic output varies across
compiler versions and sometimes across machines.

## Errors

Treat the top-level error object as the primary contractual surface. Assert the error
properties guaranteed by the contract. Use `.unwrap_err()` or `.expect_err()` and assert
the typed cause and its fields when the contract guarantees them. When the contract
guarantees only failure, asserting failure is sufficient. Test exact error wording only
when the wording itself is contractual.

The exact error chain structure and its intermediate layers are normally not contractual.
Verify that the API preserves important source errors and root causes so refactoring does
not silently discard them, even when the API does not guarantee their specific types or
messages. For example, verify that a shutdown error preserves an underlying panic or I/O
driver error, or that a wrapper retains its source error. Some APIs explicitly promise to
preserve the root cause; when an assertion inspects non-contractual chain details instead,
it is an intentional implementation-detail dependency and must be justified with an inline
comment in the test.

## Static content in static data sets is not a test

Do not create tests that merely check that some static content exists in a static data set (e.g. that a specific file in the repo contains certain text). Such tests are meaningless and add no value. Tests exist to verify behavior, not the presence of static content.

# Prefer Cargo integration tests

Prefer writing tests in `crates/<crate>/tests/`, structuring them as Cargo integration tests.

Write tests as unit tests in `src/` only when tests require accessing internal APIs unreachable from
the public API surface. All tests that can be written as integration tests should be.

Chapter rationale: subjective preference.

## Feature requirements on integration test binaries

The `required-features` list of a Cargo integration test binary must exactly match the requirements of all tests in that binary. If some tests have looser requirements, put them in a separate integration test binary.

Chapter rationale: over-constraining `required-features` silently skips feature-independent tests in default-feature and `--no-default-features` runs.

# Isolate the system under test

Prefer controlled in-memory fakes and mocks over real interactions with external components
such as the filesystem, network or clock. Do not depend on test order, host state,
random values with uncontrolled seeds, external services, or developer credentials.

To achieve full test coverage, some degree of interaction with real external components may be necessary.
Keep this to a minimum and prefer controlled fakes and mocks wherever possible.

Prefer these tools:

- Use `fakeable` or `mockall` to create controlled fakes and mocks.
- Use `future_assert` to test future behavior without starting a runtime.
- Use a frozen `tick` clock and advance time explicitly.
- Use `insta` snapshots when exact string or structured output is contractual.

Tests must be deterministic, producing the same results every time they are run, even if executed on different systems at different times with different kinds of weather outside. Even when interactions with external components are necessary, these interactions must be controlled and predictable - tests must not take a dependency on getting lucky. For example, tests must not assume that network requests will succeed or that files will be opened by a given deadline. Scripted collaborators should be used to maximize determinism.

Chapter rationale: failure to isolate tests causes loss of determinism which leads to flaky tests, resulting in nobody trusting the test suite and ultimately reducing its value as a signal of quality.

## Prefer loading test data at compile time

Compile-time `include_str!` and `include_bytes!` should be used for loading static test data, avoiding filesystem access during tests.

## Git worktree

Treat the Git worktree as read-only in tests. Do not modify files in the worktree directly; instead, use isolated temporary directories for any file operations required by the tests. Clean up temporary directories at the end of each test, regardless of success or failure.

## Timeouts

Unit tests must not use a real-time clock for measurements or failure timeouts.
When the system under test cannot use a fake clock, set each timeout large enough
that it never triggers (e.g. 3600 seconds), including during failure scenarios.

Tests must use event-based signaling (e.g. barriers, message channels, semaphores)
for coordination rather than relying on real-time delays.

A last-chance watchdog timer can be used to guard CI from a hung test
but such timers must be disabled under mutation testing to avoid false negatives.

## Timed fuzzing campaigns

Bounded fuzzing campaigns may use real-time duration budgets (e.g. fuzz for 60 seconds per run).
Each campaign must use a unique seed or preserve corpus state for later runs.

# Tests must be fast

Keep tests fast.

This means, for example, focusing the scope of each test to only the components that truly need to participate, avoiding unnecessary coordination/setup layers (e.g. not creating thread pools that go unused), and minimizing dependencies on slow external components when external components cannot be avoided.

As a rough target to aim for, the vast majority of tests should complete in less than one second and most tests in mere milliseconds. Not including compile times.

Chapter rationale: slow tests reduce productivity by lengthening the feedback loop and/or causing tests to be skipped, making it harder to quickly identify and fix issues.

## Tests must be fast under Miri

Miri is an interpreter that runs much slower than native execution. Special care is needed to ensure tests are fast also under Miri.

We operate under slightly more relaxed targets with Miri: tests must complete within 10 seconds,
with most tests taking no longer than 2 seconds.

The primary technique to achieve fast tests under Miri is to reduce the work done in each test to the absolute minimum necessary to verify the desired behavior. This can also be beneficial for ordinary test cases, in case it reveals that they were excessively complex. If the logic appears to be appropriate, use `cfg(miri)` to reduce the size of input data sets to a level that produces acceptable performance while still exercising meaningful behavior.

Some scenarios or specific test fixtures may be impractical under Miri. Use `cfg_attr(miri, ignore = "justification")` to skip impractical tests when running under Miri.

Chapter rationale: if tests are slow under Miri, the practicality of running Miri decreases sharply. As it is a very useful development tool when unsafe code is involved, we need to keep Miri workflows usable and productive.

# Isolate tests from each other

Effects caused by one test must never be visible in another test.

Ideally, this is achieved by the system under test taking test-specific unique inputs and generating unique outputs, with no shared state involved. Achieving this may require a redesign of APIs that are not designed for good testability (e.g. lacking mocks/fakes support). See also, [M-MOCKABLE-SYSCALLS](https://microsoft.github.io/rust-guidelines/guidelines/libs/resilience/#M-MOCKABLE-SYSCALLS).

When shared state cannot be avoided (e.g. dependency on true shared resources like network sockets, filesystem state or global state owned by a 3rd party library), tests must explicitly coordinate to achieve mutual exclusion, ensuring that only one test interacts with the shared state at a time. For process-local global state, use a process-level mutex, `#[serial]` on the test, or move each such test to a separate Cargo integration test binary. For shared external resources accessible across processes (such as shared files or network sockets), every reader and writer must hold a common cross-process lock (such as a filesystem-level mutex) through restoration.

Tests must restore any shared state they modify to its original condition before the test ends. This applies both on test success and failure.

It is not acceptable to require process isolation from the test runner (e.g. `nextest`). All tests must successfully operate with plain `cargo test` as the test runner.

Chapter rationale: relying on shared state often leads to test flakiness due to hidden dependencies and interactions between tests.

## Testing logic that uses `tracing`

Deterministic tracing infrastructure with a process-lifetime scope, such as
the global tracing subscriber required by `docs/tracing-tests.md`, is exempt
only from the per-test lock-and-restore rule when repository policy explicitly
requires one shared initialization.

This exception does not waive the other rules. When a test binary uses process-global capture helpers,
every test in that binary must be serialized, for example with `#[serial]`, not only the tests
that emit into the sink. Thread-local capture can remain local to its test.

# Avoid infinite loops and hangs during mutation testing

Mutation testing is easier and faster if logic is not susceptible to timeouts due to infinite loops.

We should try to discover loop nontermination deterministically, for example with progress checks and
debug assertions. That is, in a loop iteration, measure the amount of work done per iteration,
then assert at the end of the iteration that the work done was nonzero.

This is not a universal solution to mutation timeouts but can help extract more value out of otherwise
difficult to test code under mutation testing.

Chapter rationale: mutations that time out are missed opportunities for deterministic testing and
are slower to detect than deterministic failures, leading to overall reduced efficiency of the test
suite.

# Building same-workspace binaries for tests

Never invoke Cargo or `rustc` in test logic.

There are two popular reasons these operations are sometimes attempted, each with its own solution:

* As part of "UI tests" that check for specific compiler output. Do not create such tests - we should not encode specific compiler output into our assertions (it is almost never a contractual guarantee). At most, we might write `compile_fail` doctests to validate that specific patterns refuse to compile (in a `doc(hidden)` module).
* As part of "integration tests" that attempt to build either the current package or a helper package from the same workspace using Cargo or `rustc`. Instead of doing this, have the Just recipe used for starting tests build the necessary test executables before invoking the test command, passing the resulting binary path to the test logic (e.g. via environment variables).

Chapter rationale: invoking the Rust toolchain is extremely slow and can easily introduce nondeterminism and flakiness into the test suite due to conflicts between different tests. This is a special highlighted scenario that already violates the "keep tests fast", "keep tests deterministic", "keep tests isolated from each other" rules.

# Exposing private test helper API

It can sometimes be desirable to expose some API surface that has access to private implementation details but is only meant to be used in tests.

Prefer moving such tests to unit tests in `src/` and exposing the test-only API as `#[cfg(test)] pub(crate)` items.

When using unit tests is impractical (e.g. process isolation requires the logic to be in a dedicated Cargo integration test binary), decide the approach based on the nature of the Cargo package:

* If the current Cargo package exposes a public API, use the "impl crate" pattern to layer a private API crate under a public API facade.
* If the current Cargo package exposes only private API surface, expose the test-only API as `#[cfg(any(test, feature = "private-test-util"))] pub` items.

Chapter rationale: a common antipattern is to expose "internal use only" feature flags, which is confusing to end-users and can lead to misuse or reliance on unstable internal APIs. This chapter exists to provide a path away from that antipattern.

## Is my crate public or private API surface?

How to determine if a crate is public API or private API surface:

* Public API surface must not have `publish = false` in `Cargo.toml`.
* Public API surface must not have `[package.metadata.release-plan] private-api = true` in `Cargo.toml`.
* Public API surface must not have any prose in `lib.rs` or its `Cargo.toml` `package.description` field that describes it as internal or private.

If any of these preconditions is violated, the crate should be considered private API.

## Impl crate pattern

The impl crate pattern creates a two level crate structure:

1. A `foo_impl` private implementation crate that contains the actual implementation as well as any test-only helpers behind a non-default `private-test-util` feature gate. Tests, benchmarks, and examples stay in the facade crate.
1. A `foo` public facade crate that exposes the public API by re-exporting only the public parts of the first layer.

For more details on this pattern, see `docs/private-test-utils.md`.

## How is this different from the `test-util` feature flag?

`test-util` is a non-default public API feature that exists solely to give downstream users controlled fakes and test helpers for testing their own code against our API. Do not add internal-only test hooks, private helpers, or internal test-suite fixtures to `test-util`; use unit tests, `foo_testing`, or the impl crate pattern (`private-test-util`) instead. Because `test-util` is public API surface, it must be documented and exercised in our test suite.

# Shared test logic

If test helper logic shared by multiple integration test binaries does not require access to private implementation details and does not depend on the public crate under test, create a dedicated `publish = false` `foo_testing` package for this logic.

If shared test logic needs either private implementation details or types from the public crate under test, adopt the `impl crate` pattern instead of a `foo_testing` crate to avoid a dev-dependency cycle.

If you are already in a private API crate, you can simply put any shared test logic behind the non-default `private-test-util` feature gate. The separate `foo_testing` crate is primarily useful to avoid creating the `impl crate` layering when it is not necessary to expose private implementation details to shared test logic. As test logic evolves in complexity, it may become necessary to expose private implementation details, at which point the `impl crate` pattern can be adopted, replacing the `foo_testing` crate.

Do not stuff shared logic into `.rs` files that are `#[path]` included into multiple integration test binaries. This results in duplicate compilation and makes it difficult to maintain and reason about the test helper code.

Chapter rationale: using `#[path]` included test helpers is a common antipattern that reduces maintainability of code. This chapter provides a clear path past this pitfall.

# Do not hide tests behind feature flags

Declare integration test feature requirements with Cargo `[[test]] required-features` instead of `#[cfg(feature = "...")]`.

Unit tests must always be enabled, regardless of active feature flags. This also implies that feature-flagged functionality must always be present in test builds regardless of feature flags, using the `cfg(any(test, feature = "foo"))` pattern. This also implies that all required dependency feature flags must be explicitly enabled in dev-dependencies, regardless of their enable-conditions in regular dependencies.

Chapter rationale: hiding tests behind feature flags can lead to incomplete test coverage and make it difficult to reason about which tests are actually being executed.

# Test builds must not be special

Do not add test-only steps to a crate's Cargo build script (`build.rs` or the
path set by `package.build` in `Cargo.toml`). This includes generating ad-hoc
deterministic test fixtures or helpers and probing tools solely for tests.

An API or ecosystem tool may use `build.rs` as the standard way to generate code
for production scenarios. For example, gRPC and protobuf tools generate
production code and benchmark code as well as test code. In these cases, it is
acceptable to use the same `build.rs` pattern to generate code for tests,
including tests in dedicated test crates.

Chapter rationale: test-only build logic is highly unexpected, can be hard to review and reason about,
and complicates the build process in ways that are difficult to manage and review.

# Tested code must be the same as production code

The code being tested must not be conditionally modified in `cfg(test)` builds to behave differently from production builds.
Additive test-only observation hooks are acceptable in `cfg(test)` builds when they only signal that execution reached a point or record internal state for assertions, as long as they do not alter or replace the unconditionally compiled production logic.

Chapter rationale: if we are testing code that is different from production code, we cannot be certain that the observed behavior also applies in production usage. Furthermore, such implicit differences in behavior can be difficult to reason about, making tests harder to maintain.

# Keep tests focused

Put independent contract checks in separate, responsibility-named tests unless
they require shared stateful or expensive setup. Prefer shared immutable
prerequisites or setup helpers over combining unrelated assertions.

Chapter rationale: focused tests make it easier to understand what is the
broken behavior and consume less agent context.

# Keep tests maintainable

Add brief comments that connect complex setup and non-obvious contractual
assertions to the contract.

Chapter rationale: maintainable tests do not require reverse engineering to
understand what conditions they are trying to achieve and how they achieve them.
Having to reverse engineer test logic creates the possibility of mistakes.

# Synchronization primitives require true multithreaded testing and scheduled Miri coverage

For any synchronization primitives created in our code (i.e. anything that uses atomic variables),
we must provide both true multithreaded tests and scheduled many-seeds Miri coverage. The true multithreaded tests exercise synchronization behavior, while scheduled Miri runs explore different thread interleavings to detect data races or deadlocks.

Chapter rationale: synchronization primitives are prone to subtle concurrency bugs that may not manifest under single-threaded execution or one scheduling order.

# Preserve behavior tests during implementation changes

Apply these rules to all behavioral tests, not only integration tests.

If a refactor or performance change preserves public behavior, do not rewrite
existing tests to match internal implementation details. Add tests when the
change needs more coverage.

If a change intentionally alters public behavior, update the affected tests.
Describe the contract and test changes clearly in the pull request.

Do not weaken contractual assertions, skip tests, or delete coverage to make a
change pass. Replacing an overconstrained assertion that enforces undocumented
implementation details with a contractual assertion is a valid fix.

Chapter rationale: subjective preference.

# Doctests are documentation

Doctests exist for documentation purposes, not to test anything.

Doctest code may contain assertions but the only purpose of these is to serve as verifiable documentation
on the expected values produced by a sequence of API calls.

As an exception, `compile_fail` doctests in a `doc(hidden)` module can be a useful
mechanism to validate that our macros fail to compile under certain conditions.

Chapter rationale: doctests are API documentation elements; the fact that they can assert
does not mean they are a mechanism suitable for implementing test logic, especially given
various tooling-related constraints that make them impractical for actual testing.

# Stand-alone examples are documentation

Cargo example binaries under `examples/` are documentation. Do not put any test logic in there.

Example code may contain assertions but the only purpose of these is to serve as verifiable documentation
on the expected values produced by a sequence of API calls.

Chapter rationale: stand-alone examples are API documentation elements; the fact that they can assert
does not mean they are a mechanism suitable for implementing test logic, especially given
various tooling-related constraints that make them impractical for actual testing.

# Fix flaky tests by addressing the root cause

Retries, sleeps, weaker contractual assertions, ignored tests, or nonrecurrence are not fixes for flakiness. Find the root cause of the nondeterminism and address it directly.

A temporary flaky test quarantine (`#[ignore = "justification and end condition"]`) must state its end condition.

Chapter rationale: Flaky tests undermine the reliability of the test suite. Addressing the root cause ensures that tests remain deterministic and trustworthy, rather than masking nondeterminism with temporary workarounds.
