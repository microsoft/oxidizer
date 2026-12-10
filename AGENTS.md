# AI Agents Guidelines

Code in this repository should follow the guidelines specified in the [Microsoft Rust Guidelines](https://microsoft.github.io/rust-guidelines/agents/all.txt).

## README Files

Crate README files are auto-generated via `just anvil-readme --fix`. Do not manually update them. Because they are generated, do not edit them by hand and do not raise their formatting, wording, or casing (for example the title-cased crate name) as issues in code review - such content is not authored here and is regenerated from the crate's doc comments.

## Writing tests

Use the project `writing-tests` skill when you add or change tests.

## Executing `just` commands

Use each Anvil recipe's `--package PACKAGE_NAME` option when it supports package
scoping. The package name is the Cargo.toml `[package].name`, which may differ
from the directory name.

## Pre-commit Checklist

- Run `just anvil-clippy` to verify the code compiles without linter errors.
- Run `just anvil-fmt --fix` to format code.
- Run `just anvil-readme --fix` to regenerate crate-level README files.
- Run `just anvil-spellcheck` to check spelling in code comments and docs.

## Spelling

The spell checker dictionary is in the `.spelling` file, one word per line in arbitrary order.

## Changelogs

The changelogs are updated by `scripts/release-packages.ps1` at release time, based on Git history. It is not necessary to make manual edits
to the changelogs, though you are permitted to do so if explicitly instructed.

## Releasing Packages

See [docs/releasing.md](docs/releasing.md) for the release tooling
reference: glossary (direct/transitive dependent vs dependency, cascade
direction, change type vs version component, release set, pending
release, elevation), the cascade-organisation invariants, and the
workflow for `scripts/release-packages.ps1`.

## Packaging

What ships in each published `.crate` is controlled by an explicit `include`
allowlist in `[workspace.package]` (each crate opts in via
`include = { workspace = true }`). The key rule: **never place a Git LFS-tracked
binary (logos, diagrams, etc.) in a packaged path** — it makes the package
non-reproducible and breaks docs.rs. Reference such assets by absolute URL
instead. See [docs/packaging-guidelines.md](docs/packaging-guidelines.md) for
the full policy, the LFS pitfall it prevents, and how to verify a crate's
packaged contents.

## Pull Requests

Pull request titles must follow [Conventional Commits](https://www.conventionalcommits.org/) naming, e.g. `feat(bytesbuf): add new metric` or `fix(cachet): correct eviction logic`.

This repository squash-merges pull requests and uses the pull request title as
the commit subject. The release script generates changelog entries from commit
subjects for each package directory with `git log --pretty=format:%s`.

For a commit-derived changelog entry, mark a breaking change with `!` before
the `:` in the pull request title, for example `feat(api)!: ...`. A
`BREAKING CHANGE:` footer in the pull request or commit body does not mark the
generated entry as breaking.

For eligible commit types, the optional `(scope)` in the title does not limit
which packages receive the breaking entry. The entry appears in a package's
changelog if the commit changes that package's directory and falls within its
release range. The script still omits ignored commit types such as `test`,
even when the title includes `!`.

These rules apply only to commit-derived changelog entries. The release planner
handles version increments and dependency cascades separately. See
[docs/releasing.md](docs/releasing.md).

## Convenience constructors and default values

Convenience constructors and `Default` implementations exist for examples, demos, and
quick experiments. They may create an instance-local resource pool when this keeps the
usage short.

If a type has a builder, production services must use that builder and supply
application-owned resources. A convenience constructor or `Default` implementation must
not be the documented production setup.

When an affected convenience constructor or `Default` implementation creates or selects
resources, document this on the type, the convenience constructor, and the `Default`
implementation. Direct production users to the builder and state that the convenience
path is for examples and demos.

## Doctests

Write realistic, copyable, runnable examples and hide only incidental setup and feature gates.
Use `no_run` only when execution requires external resources or real time that the test
environment prohibits. Do not use `ignore`, because it skips compilation. Cover the
demonstrated behavior with separate unit or integration tests rather than expanding the
doctest, except for hidden `compile_fail` doctests that verify macro compile-time errors.

Keep runnable examples deterministic. Do not use network access, subprocesses, fixture
writes, uncontrolled randomness, sleeps, or delays. Real-clock reads are permitted when
realistic examples require them, but examples must never assert wall-clock values.

Doctests that reference items behind a Cargo feature must compile both with and without
that feature. Wrap their bodies in hidden `#[cfg(...)]` shims as described in
[docs/feature-gated-doctests.md](docs/feature-gated-doctests.md).

## Optional Dependencies in Test Builds

Feature-dependent code is gated behind `cfg(any(test, feature = "foo"))` so that a crate's test build compiles it without enumerating features. Features must therefore be additive. Because `cfg(test)` does not activate Cargo features, every optional dependency must also be declared as a non-optional dev-dependency, carrying whatever dependency features the feature activates. See [docs/optional-deps-in-test-builds.md](docs/optional-deps-in-test-builds.md).

## Publishing Private Test, Bench and Example Utils

Shared fixtures that a crate's own tests, benchmarks and examples need - mock servers, scripted backends - must not become public API. When the fixtures themselves depend on the crate under test, they also must not live in a package that depends on that crate, because that is a dependency cycle; host them in the crate's implementation package behind a `private-test-util` feature that the public facade enables through a dev-dependency. When the fixtures do not need the crate under test, a `publish = false` fixture package remains the simpler answer.

This pattern follows "Optional Dependencies in Test Builds" above: gate the fixture module with `cfg(any(test, feature = "private-test-util"))`. Also declare each optional fixture dependency as a non-optional dev-dependency of the implementation crate. Carry the same dependency features into the dev-dependency. This rule lets the implementation crate compile its fixtures in unit-test builds. See [docs/private-test-utils.md](docs/private-test-utils.md).

## `no_std` Support

`no_std` support is optional when deciding whether to adopt or expand it. Support for constrained targets must not justify disproportionate implementation complexity, such as extensive `cfg` branching or specialized fallbacks for platforms without pointer-width atomics.

Once a crate documents a `no_std` configuration as supported, that configuration is a real compatibility promise, not best-effort support. It must work correctly, be tested in CI, and be documented with its actual prerequisites and support boundary, including requirements such as `alloc`, pointer-width atomics, or specific target capabilities.

### `no_std`-only code is exempt from coverage and mutation testing

Code selected by the *absence* of `std` — `#[cfg(not(feature = "std"))]` and equivalents — is excluded from the coverage gate and from mutation testing. Neither harness guarantees a `no_std` configuration. Gamma runs with all features enabled. Cargo feature unification can also re-enable `std` in the coverage run's `--no-default-features` leg. Such code can be absent from the measured build entirely.

Mark the coverage exclusion:

```rust
#[cfg(not(feature = "std"))]
#[cfg_attr(coverage_nightly, coverage(off))] // no_std-only path (AGENTS.md, "no_std Support").
fn capture() -> Self {
    Self::Disabled
}
```

`coverage(off)` needs `#![cfg_attr(coverage_nightly, feature(coverage_attribute))]` in the crate root.

Attach the exclusion to the `no_std` arm alone, splitting the item into per-configuration definitions where the two arms share one function. The `std` arm keeps its full coverage and mutation obligations. The exemption covers only code that a `no_std` build selects *instead of* a `std` build; ungated code that merely also compiles under `no_std` is tested normally.

## Mutation testing

Gamma evaluates conditional compilation during discovery.
Do not add mutation suppressions in advance.
Run Gamma first and review its actual findings.
If a finding needs suppression, add a narrow directive beside the source and explain the reason.
Use Gamma's dependency-free comment form in published code.
Run Gamma to validate comment-form directives.
Do not suppress a whole function or file to silence one finding.

## GitHub Actions Pinning

Pin every external GitHub Action to a full-length commit SHA with a version
comment, including actions with immutable releases. Tags are not a pinning
exception. References to local actions and reusable workflows remain local paths.

Make sure that each SHA matches the stated release. Resolve annotated tags to
their target commits. Keep all `github/codeql-action/*` steps on the same SHA.
Replace obsolete tag-pinning explanations with accurate version comments.

Anvil owns pins in its generated workflows. Update the upstream templates and
adopt a release that contains the required pins. Do not edit generated workflows
to maintain a separate pinning policy.

## Upgrading Anvil

Follow the upgrade procedure in [docs/design/README.md](docs/design/README.md#upgrading-anvil).
Run generation after installing the selected release. A newer `tool_version` in
`.anvil/manifest.toml` does not prove that every generated file matches that release.

Review every preserved customization and proposed file against the new template.
Do not silently retain old action pins or carry an entire workflow override
through an upgrade. Keep only explicitly justified overrides that the current
Anvil configuration cannot express.

## Required CI Checks

The generated Anvil workflow publishes the `Required Anvil checks` fan-in.
Repository-specific checks outside Anvil publish `Required repository checks`.
Treat both display names as ruleset interfaces and keep them stable.

## Maintainability

While it is fine to use `.expect()`, the precondition is that it is either a programming error (the caller did something wrong)
or a situation that can never happen (in the absence of bugs). The expect-message must document either what the caller did wrong
in their code or why we believe the situation could never happen.

This is bad code: `self_span.get(self_offset..).expect("self_offset out of bounds")` - it does not explain what the caller did
wrong and it does not explain why we believe this access can never be out of bounds.

This is good code: `self_span.get(self_offset..).expect("guarded by min() above to never exceed span length")` - this explains
why we believe the operation can never cause an out of bounds access.

In test code, use `.unwrap()` instead of `.expect()` because the backtrace will be informative enough already.

In example code, prefer `.expect()` unless it gets too verbose - `.unwrap()` is fine if you need to condense the text for readability.

# [Testing tracing events](docs/tracing-tests.md)

How to test `tracing` output without cross-test pollution. In packages that declare
a direct normal or dev-dependency on `tracing`, every Cargo unit-test and
integration-test executable must invoke `testing::init_tracing!()` before tests run.
Also initialize specific targets that explicitly test or capture tracing through a
dependency. Build-only and procedural-macro host dependencies do not qualify a consumer.
Apply the rule across declared features and platforms. Transitive presence alone
does not qualify. Each integration target needs its own initializer.
The guide defines isolated exceptions for disabled tracing and custom subscribers.

**Open this when**: writing or moving any test that inspects `tracing` output;
adding a log/event emission that needs coverage; adding a test target or changing
dependencies that can introduce tracing; tempted to install a global subscriber
in a unit test.

# [Benchmarks](docs/benchmarks.md)

Criterion benchmark design (single-threaded by default, elementary operations,
`black_box`) plus the `Box::pin` → `pin!` exception on the measured path, and
a pointer to the Callgrind chapter. Cross-links to `naming.md`.

**Open this when**: adding or modifying any file in `crates/<crate>/benches/`;
deciding how to pin a future inside an `iter` closure.

# [Callgrind benchmarks](docs/callgrind-benchmarks.md)

Deep reference for Callgrind / Gungraun instruction-count benchmarks: which
operations to cover, scenario selection, the bench file template, Cargo.toml
setup, Gungraun syntax gotchas, the Criterion-pairing convention, and how to
interpret results.

**Open this when**: adding a `*_cg.rs` benchmark file or deciding whether a hot
path warrants Callgrind coverage.

# [Naming](docs/naming.md)

Naming conventions for benchmark files, Criterion groups, and Callgrind
identifiers — the rules that keep wall-clock and instruction-count benchmarks
in lockstep and prevent name collisions in `target/.../deps/`.

**Open this when**: naming a new benchmark file, group, or function; pairing a
Callgrind file with its Criterion counterpart.

# [Performance](docs/performance.md)

Workspace-wide performance principles: when to add `#[inline]`, the bias
toward surgical interventions over architectural rewrites, preserving
defensive runtime checks, staying idiomatic Rust, deprioritizing
first-insert/teardown optimizations, the no-allocation-on-the-hot-path
reminder, and the rule on justifying deviations from standard ecosystem
patterns.

**Open this when**: considering an `#[inline]` annotation; proposing or
reviewing a performance optimization PR or issue; tempted to reach for a
hand-rolled construct instead of an ecosystem default.

# [Runtime analysis](docs/runtime-analysis.md)

How Miri, `cargo careful`, Loom, and Bolero divide validation responsibility,
including when package/test exclusions or reduced Miri stress cardinalities are
appropriate.

**Open this when**: changing runtime-analysis coverage; adding
`package.metadata.anvil.miri`; ignoring a test under Miri; reducing a test's
workload only under Miri.

# [Cloud load testing](docs/cloud-load-testing.md)

Run automated HTTP load tests on two private Azure VMs. This guide covers cloud
prerequisites, one-shot and warm-VM workflows, result files, cost, and cleanup.

**Open this when**: running or changing the automated cloud HTTP load-testing
environment under `load_testing/environment/cloud/`.
