<!-- Customized override of the cargo-anvil default template to align with repository and contract-based testing policy. -->

# Test review rules

Scope: every test target that `cargo test` runs (unit tests in `src/`, integration tests under `tests/`, and doctests), their helpers, and tests in Cargo example targets under `<crate>/examples/`. Benchmarks are out of scope. End-to-end or system tests that need provisioned services, credentials, or dedicated CI jobs are also out of scope: such coverage requires a separate design document that defines its purpose, boundaries, prerequisites, isolation, and runtime budget. Do not suggest this coverage ad hoc.

This guide is the repository's test policy. Within its scope it takes precedence over the convention rule in `SKILL.md`: request these forms even where Clippy permits alternatives. Apply them to new or changed test behavior and setup, including test-only work in Cargo crate build scripts. Adding an entry to an existing test's data does not require rewriting its setup. Do not request cleanup of unrelated existing tests.

## Determinism first

**Determinism is the primary focus.** A test must reach the same verdict from the same controlled inputs, independent of test order, parallel tests, host state, and timing. Ordinary scenario matrices should use controlled doubles so they stay fast, deterministic, and free from uncontrolled I/O. A test may use real operating-system interactions when those interactions are the implementation detail or API contract that the test owns.

Code that performs I/O or system calls, reads clocks, or uses randomness must support controlled test doubles through an abstraction ([M-MOCKABLE-SYSCALLS](https://microsoft.github.io/rust-guidelines/guidelines/libs/resilience/#M-MOCKABLE-SYSCALLS)). When no existing abstraction controls a dependency, recommend adding one.

A private crate is always private API. A crate is private when it has `publish = false`, or when its documentation defines its API as internal-only. This remains true when the crate is published so that a public facade crate can re-export parts of it.

Use these rules to expose test support:

- A public API crate exposes a non-default `test-util` feature only for customer-facing fakes that help users test their own code. The crate must not expand its API only to support its own integration tests.
- A separate `publish = false` crate such as `foo_testing` hosts shared internal integration-test helpers that do not depend on the public crate under test. Add that crate only as a dev-dependency. Its whole API is private test-only API, so it does not need a feature gate.
- A private implementation crate hosts shared internal fixtures needed by the public facade's tests. The fixtures use implementation-owned types directly; they do not depend on the public facade. Expose them behind `private-test-util`, and let the facade's tests enable that feature on the implementation crate through a dev-dependency. This avoids a dependency cycle.
- A private API crate can expose shared internal helpers as `pub` items behind a non-default `private-test-util` feature. A dedicated `publish = false` testing-only crate can expose those helpers directly.
- Unit-test mocks stay in `#[cfg(test)]` in every crate.

Do not expand a public crate's API only for its own tests. These crate boundaries keep public customer support separate from private test support.

Conditionally compiled test-only code must not change what unconditionally compiled production code does.

## Doctests

Doctests are documentation, not the test suite of record. They are compiled and run so that every example is something a user can copy, paste, and run. Review them for that purpose:

- **The example runs as shown.** Use `no_run` only when running it needs something the test environment must not use, such as a network service or real time. Do not use `ignore`, which skips compilation too.
- **Behavior is covered by tests, not doctests.** An assertion in an example shows the reader the result; it is not coverage. When an example demonstrates behavior that no unit or integration test covers, request a test. Do not make the doctest more elaborate.
- **The visible code matches normal user code.** Hide only setup the reader does not need and feature gates.
- **Feature gates.** Doctests compile with the features of each `cargo test` invocation, so they must build with all features and with default features. An example that needs a non-default feature, such as a `test-util` API, gates its body with a hidden `cfg` so it runs only when that feature is enabled and the gate stays out of rendered documentation:

  ````rust
  /// ```
  /// # #[cfg(feature = "test-util")]
  /// # {
  /// let clock = tick::Clock::new_frozen();
  /// // ...
  /// # }
  /// ```
  ````

- **Determinism when run.** Do not use network access, processes, fixture writes, random values, sleeps, or delays. Reading the real clock is acceptable when a realistic example needs it. Do not assert on wall-clock values.

## Review sequence

1. Read the changed tests, their setup and cleanup, and the exercised production path. Identify the contract and every uncontrolled dependency.
2. Check input control, state isolation, and synchronization first, then assertions.
3. Exercise the contract through the narrowest API that owns it, with collaborators mocked. Use unit tests in `src/` for private implementation contracts that public APIs cannot exercise, and use `tests/` for public API contracts and explicit process isolation. For concurrency, verify invariants across explored schedules, not one fixed schedule.
4. Report only evidenced defects: cite the source, name the wrong outcome or uncontrolled dependency, and recommend the smallest fix that preserves coverage. Skip style nits.

Passing CI, stable snapshots, stress reruns, or a closed bug do not prove determinism or a root-cause fix. Distinguish harness defects from product races, and preserve security checks and meaningful assertions.

Markers are search hints, not proof of a defect; check actual usage and imported aliases.

## Control inputs and state

### Network and host dependencies

Tests must not depend on network services, host configuration, installed tools, sign-in, browsers, or developer credentials. Mock service and host dependencies, and derive expectations from controlled inputs, not machine configuration.

Markers: `reqwest::`, `TcpStream::connect`, `UdpSocket::bind`.

### Processes

Mock the process runner, or call the library entry point that the binary wraps in-process, for ordinary scenario matrices. Pass explicit arguments, environment, working directory, and I/O to that entry point.

Real subprocess tests are allowed in unit tests when they exercise private operating-system or process implementation details. They are also allowed in integration tests for public API contracts or explicit process isolation. For these tests, prepare shared test executables before invoking the test runner and pass their exact paths. Tests and fixture constructors must never invoke Cargo or `rustc`.

Do not spawn processes for unrelated scenario matrices. Mock the process runner for those cases.

Markers: `Command::new`, `.spawn()`, `.output()`, `CARGO_BIN_EXE_`, `assert_cmd`, `.success()`, `.failure()`, `.sh`, `.bat`.

### Unscripted collaborators

Mocks must not fall through to the host or silently succeed on uncontrolled external effects. Reject unexpected calls when the interaction is part of the contract or when acceptance permits an uncontrolled side effect. Do not enforce unspecified call counts, ordering, or internal caching.

### Time and randomness

Unit tests must not use a real-time clock for measurements or timeouts. Inject a [tick](https://docs.rs/tick/latest/tick/) clock: use `tick::Clock::new_frozen` (feature `test-util`) for fixed time, and `ClockControl` to advance time explicitly in timer tests. Seed or script randomness. Synchronize with channels, barriers, or notifications.

Tests must not wait for a timeout to fail. When a test cannot use a fake clock, set each timeout large enough that it never triggers during normal execution or failure handling.

A last-chance watchdog timer can guard CI from a hang. It must be orders of magnitude larger than the expected runtime, and the test must disable it under mutation testing.

Bounded fuzzing campaigns may use real-time duration budgets. Each campaign must use a unique seed or preserve corpus state for later runs.

Tests must not assert on random values, and they must not use sleeps for ordering.

Markers: `SystemTime::now`, `Instant::now`, `Utc::now`, `thread_rng`, `rand::rng`, `sleep`, `timeout`.

### Fixtures

Prefer in-memory values, byte buffers, `include_str!`, or `include_bytes!` for ordinary test inputs.

Real filesystem tests may be unit tests of private operating-system implementation details or integration tests of public API contracts. They must create isolated operating-system temporary directories, such as `tempfile::TempDir`, and clean them up when the test ends.

Treat everything under the Git worktree, including gitignored paths, as read-only in tests.

Markers: `fs::write`, `File::create`, `create_dir_all`.

### Cargo crate build scripts

Do not add test-only steps to a crate's Cargo build script (`build.rs` or the path set by `package.build` in `Cargo.toml`). This includes generating ad-hoc deterministic test fixtures or helpers and probing tools solely for tests. Flag each added or changed test-only step that falls outside the exception below, and cite the test code that consumes its output or setting.

An API or ecosystem tool can use `build.rs` as the standard way to generate code for production scenarios. For example, gRPC and protobuf tools generate production code and benchmark code as well as test code. In these cases, the same `build.rs` pattern can generate code for tests, including tests in dedicated test crates.

Prepare shared integration-test executables through test orchestration before invoking the test runner. Do not prepare them inside crate build scripts or fixture constructors. Pass their exact paths to the tests.

Request in-memory inputs, checked-in fixtures, ordinary test helper code, or injected configuration and tool results. Moving a prohibited fixture write or subprocess from a test into a build step is not a fix.

Markers: `OUT_DIR`, `rustc-env`, `rustc-cfg`.

### Shared mutable state

Tests must use test-local state, even when this requires redesigning the code under test. Share only immutable inputs.

Unit tests must not modify thread-global or process-global state. Prefer a design that does not depend on global state. When a test must modify global state and refactoring is impractical, isolate it in a dedicated Cargo integration test binary under `tests/` so that it runs in its own process. Serialize it with other global-state-modifying tests in the same binary. Every reader and writer must hold mutual exclusion from setup through cleanup. Restore the original state before releasing the lock, whether the test succeeds or fails.

If that isolated integration test also needs private implementation details, use the private implementation crate pattern described in `docs/private-test-utils.md`: the `foo` facade declares a dev-dependency on `foo_impl` with `private-test-util`, and its integration tests under `tests/` use that dependency to reach private test hooks. Do not expose `private-test-util` from a public API crate for this purpose.

A same-process lock, such as `#[serial(resource)]`, only serializes tests within one process. If an isolated test uses a shared mutable external resource that processes can access concurrently, such as under `cargo nextest`, every accessing process must use cross-process synchronization. For example, use `serial_test`'s `file_serial` with the same lock file in every accessing process.

For real filesystem behavior, give each test its own temporary directory, such as a `tempfile::TempDir`, that the test removes when it ends.

### Global state

Inject owned state where possible. Unit tests must not modify thread-global or process-global state. Design production logic without global state whenever practical. When modification is unavoidable and refactoring is impractical, place the test in a dedicated Cargo integration test binary under `tests/`. Use a dedicated binary per independently mutable global resource, or serialize the modifying tests that share a binary. Every same-process reader and writer of an isolated test's shared global state must hold mutual exclusion from setup through cleanup. Restore the original state before releasing the lock, whether the test succeeds or fails.

Deterministic infrastructure with a process-lifetime scope, such as the global tracing subscriber required by `docs/tracing-tests.md`, is an exception to the per-test lock-and-restore rule when repository policy explicitly requires one shared initialization. When a test binary uses process-global capture helpers, every test in that binary must be serialized, for example with `#[serial]`, not only the tests that emit into the sink. Thread-local capture can remain local to its test.

Atomics, save-and-restore without mutual exclusion, and partial locks do not provide isolation. Thread-local state works only when all observed work stays on that thread.

Tests must produce the same result under `cargo test` and `cargo nextest`. They must not rely on runner-specific execution order. Put tests that require process isolation in separate Cargo integration test binaries under `tests/`.

Markers: `static`, `AtomicUsize`, `thread_local!`, `set_hook`, `set_global_default`.

### Process environment and paths

Ordinary tests must not mutate the process environment or working directory, or depend on host-specific fixture paths. Pass environment and working directory as explicit inputs; use synthetic paths for mocked I/O or stable checked-in fixture paths. Environment and working-directory mutation is process-global state, so a test that must exercise that real behavior belongs in an isolated Cargo integration test binary and must restore the original state through cleanup.

Markers: `set_var`, `remove_var`, `set_current_dir`, `current_dir`.

### Permissions and filesystem metadata

Ordinary tests must prefer mocked filesystem and metadata operations. They must not depend on permission changes, lock races, mandatory privileges, or host-specific metadata.

Real filesystem and metadata tests may be unit tests of private operating-system implementation details or integration tests of public API contracts. Keep them in isolated OS temporary directories and preserve production security checks instead of relaxing them for fixtures.

Markers: `set_permissions`, `symlink`.

## Assert contractual outcomes

Assert every relevant documented API contract guarantee. Do not enforce behavior the contract leaves unspecified. Tests must not ossify implementation details.

Accept every outcome the contract permits. Under mutation testing, suppress a surviving mutation that represents another contract-valid behavior. Do not tighten the test beyond the contract.

### Strings

Match assertion precision to the documented contract. Use exact equality or full `insta` snapshots when the full string or structured output is contractual. Use `starts_with` for a prefix contract. Use `contains` when containment is the contract. Do not assert exact formatting or wording that the API does not guarantee.

Macro output is rarely contractual. Even so, accept `insta` snapshots of generated macro output as a practical tradeoff between test complexity and coverage. The test comments or the macro package's implementation guide must document the intentional dependency on implementation details. Do not flag these documented macro snapshots as overconstrained.

Markers: `assert!(x.contains(...))`.

### Errors

Assert the error properties guaranteed by the contract. Use `.unwrap_err()` or `.expect_err()` and assert the typed cause and its fields when the contract guarantees them. When the contract guarantees only failure, asserting failure is sufficient. Test exact error wording only when the wording itself is contractual.

Markers: `.is_err()`, `.unwrap_err().to_string()`.

### Values

Match the assertion to the contractual guarantee. When the contract specifies the returned value, use `.unwrap()` or `.expect()` and compare the value. Do not discard it with `.is_ok()` or `.is_some()`.

When the contract guarantees only success, presence, or nonemptiness, asserting only that guarantee is valid. Put independent contract checks in separate, responsibility-named tests unless they require shared stateful or expensive setup. Prefer shared immutable prerequisites or setup helpers over combining unrelated assertions.

Markers: `.is_ok()`, `.is_some()`, `assert!(!x.is_empty())`.

### Variants

When the contract specifies one variant for the given inputs, assert that variant directly. Use `assert!(matches!(actual, Enum::A(_)))`, or bind the payload with `let Enum::A(x) = actual else { panic!("expected A") };`.

Split distinct expected outcomes into separate cases. When the contract permits multiple valid variants for the same inputs, accept every permitted variant and verify its contractual invariants.

Markers: `match` or `if let` on the value under test, wildcard arms.

### Behavior exercised

Tests must exercise system behavior or compiler behavior through static assertions. Do not inspect static file or field contents without exercising functionality.

Add brief comments to non-obvious setup and contractual assertions. The comments must connect the setup or assertion to the contract.

### Compiler implementation details

Assert observable behavior that holds in both debug and release builds, not assumed stack layout, allocation counts, or call sites. Require such properties only when they are the explicit API contract; `black_box` does not guarantee them.

Markers: allocation counts, `Backtrace`, `#[inline]` or `#[inline(...)]`, `black_box`.

## Keep tests cheap and in place

### Tests in examples

Do not embed tests in Cargo example targets under `<crate>/examples/`. Keep examples focused on demonstration, and put regression tests in test modules or `tests/` targets. `cargo test` compiles example targets but does not run their tests unless the target sets `test = true`, so example-embedded tests are not coverage.

Markers: `#[test]`, `#[tokio::test]`, or `#[cfg(test)]` under `examples/`.

### Test subject

Do not require a full pipeline to test a utility; call the utility directly with deterministic mocked collaborators. Conversely, do not mock the behavior being asserted: mock only dependencies and run the real code under test. Reports, probes, and policies can be mocked when they are dependencies, not the subject.

### Test helpers

A private crate is always private API. A crate is private when it has `publish = false`, or when its documentation defines its API as internal-only. This remains true when the crate is published so that a public facade crate can re-export parts of it. A published crate that users are meant to use directly is a public API crate.

Apply these rules:

- A public API crate exposes a non-default `test-util` feature only for customer-facing fakes. These fakes help users test their own code. Do not expand this crate's public API only to support its own integration tests.
- A separate `publish = false` crate such as `foo_testing` hosts shared internal integration-test helpers that do not depend on the public crate under test. Add that crate only as a dev-dependency. Its whole API is private test-only API, so it does not need a feature gate.
- A private implementation crate hosts shared internal fixtures needed by the public facade's tests. The fixtures use implementation-owned types directly; they do not depend on the public facade. Expose them as `pub` items behind a non-default `private-test-util` feature, and let the facade's tests enable that feature on the implementation crate through a dev-dependency. This avoids a dependency cycle.
- A private API crate can expose shared internal test helpers as `pub` items behind a non-default `private-test-util` feature. Its `pub` items are still private API.
- A dedicated `publish = false` testing-only crate such as `foo_testing` can expose its test helpers directly without a feature gate.
- Unit-test mocks stay in `#[cfg(test)]` in every crate.

Do not compile a shared helper module under `tests/` into multiple integration test binaries. Use a shared support crate instead.

Prefer a dedicated `publish = false` `foo_testing` crate, or `private-test-util` on a private crate, over merging integration test binaries with different feature requirements. Merge integration test binaries only when all consumers have the exact same Cargo `required-features`. Do not gate test cases in an integration test binary with `#[cfg(feature = "...")]`, because this hides skipped tests when the feature is disabled. Declare feature requirements with Cargo `[[test]] required-features` instead.

Markers: Expected: customer-facing fakes behind a non-default `test-util` feature on a public API crate, `pub` test helpers in a `publish = false` testing-only crate, or `pub` helpers behind `private-test-util` on a private API crate. Violations: other test-only `pub` items on a public API crate outside `#[cfg(test)]`, or test features enabled by `default =` in `[features]`.

### Runtime

Target less than one second per test, excluding compilation. Reduce fixtures and work, and mock expensive dependencies. Bound loops and explored schedules while preserving the invariant, and state exploration limits. Assert work bounds, not machine speed or wall-clock cutoffs; deadlines are only safety limits.

A mutation must not cause an infinite loop or a hung test. Catch nontermination deterministically, for example with progress checks or debug assertions, or skip the mutation. Disable last-chance watchdog timers under mutation testing. Mutation verdicts must not depend on test execution order.

Complex state machines and parsers must have bounded fuzz targets.

Markers: `.elapsed()`, `timeout`, large iteration counts, `loom::model`.

### Miri

Miri tests must finish within 10 seconds. Reduce workloads with `cfg(miri)` before considering an exclusion. Prefer a reasoned `#[cfg_attr(miri, ignore = "...")]` for an individual scenario. This includes a pure-safe scenario that only duplicates retained safe coverage and has no Miri-specific value, as well as a scenario that requires a large dataset or an unsupported dependency. Name the retained coverage in the reason.

Use a reasoned `cfg(not(miri))` exclusion for an entire pure-safe module or integration target only when it duplicates coverage retained by other selected Miri tests. The reason must identify the retained tests and the relevant unsafe path. Preserve a small invariant-focused Miri case when possible.

Hand-rolled synchronization requires multithreaded tests under Miri. It also requires many-seeds Miri coverage in a scheduled run.

Markers: `cfg(not(miri))` without a retained-coverage reason, `cfg_attr(miri, ignore)` without a reason, `stress`, large iteration counts.

### Flaky test fixes

Retries, sleeps, weaker contractual assertions, ignored tests, or nonrecurrence are not fixes for flakiness. Remove the evidenced uncontrolled dependency while preserving coverage, and keep unresolved product races under investigation.

Replacing an overconstrained assertion that enforces an undocumented implementation detail with a contractual assertion is a valid fix. Do not preserve assertions that go beyond the contract.

A temporary quarantine must name the lost coverage, an owner, and the restoration condition.

Markers: `retry`, `#[ignore]`.
