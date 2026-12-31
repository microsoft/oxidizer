# Repository verification

This repository uses Cargo Anvil as the source of truth for Rust verification.
Use the generated Anvil recipes locally and the generated Anvil workflows in
CI. Do not maintain parallel implementations of Anvil checks.

Keep repository-specific automation only for capabilities outside Anvil's
scope, such as release tooling and tests for that tooling. Generated Anvil
files are updated with `cargo anvil`, not edited directly.

Generated recipes live in `.anvil/` and the root `justfile` imports
`.anvil/anvil.just`. Tool versions live in `.anvil/setup.just`.
`.anvil/manifest.toml` records generated file ownership.
GitHub actions live in `.anvil/github/actions/`.
Workflow entry points remain in `.github/workflows/`.
The adopted release is Cargo Anvil 0.33.4.
Repository-specific workflows use the generated `.anvil/github/actions/setup` action.
The root `justfile` enables unstable Just features because the generated
recipes use lazy evaluation.

## Upgrading Anvil

Anvil preserves files that differ from their last generated content.
An upgrade can therefore leave an older customized file in place.
The version in `.anvil/manifest.toml` does not prove that all files match the new templates.
An `.anvil-proposed` file contains proposed replacement content.

1. Install the selected release with `cargo install --locked --version VERSION cargo-anvil`.
2. Run `cargo anvil --version` to make sure that the selected release is active.
3. Run `cargo anvil --dry-run` and review every proposed update, refusal, and preserved customization.
4. Compare each customized file with the selected release's template. Prefer the template unless a current repository requirement needs an override.
5. If a file must return to generated content, remove only that file after reviewing its differences. Run `cargo anvil` to recreate it.
6. Run `cargo anvil` to apply the remaining updates.
7. Review the generated changes and `.anvil/manifest.toml`. Run `cargo anvil --dry-run` again and explain every remaining override.

Move repository requirements to supported Anvil configuration where possible.
Do not preserve an entire generated file to retain obsolete pins or comments.
Send general runner fixes upstream rather than maintaining permanent local copies.

External GitHub Actions require full-length commit SHA pins with release-version
comments, including actions with immutable releases.
Local action and workflow references remain local paths.
If an Anvil template still uses an external action tag, resolve that upstream.
Do not claim complete SHA pinning while generated templates still contain tags.

The example runner uses the unmodified Anvil template.
It builds selected examples together, then runs each example through Cargo Each.
The timeout covers each `cargo run` invocation, including any package-specific
rebuild or Cargo lock wait. It is not a runtime-only limit.
The PR workflow also uses the unmodified Anvil template.

The scheduled runtime-analysis group and hosted dispatch use unmodified Anvil
templates. PR and scheduled Miri use the same bounded test inputs and
test-level exclusions. Scheduled validation still runs all four Miri profiles
across the whole workspace. Native tests and `cargo careful` retain exhaustive
input combinations. There is no separate exhaustive Miri flag or wrapper.
PR Miri runs when the impact analysis detects changes to unsafe Rust.
Careful, Loom, and the additional Miri profiles run in scheduled validation.
Miri profile flags reach Cargo Each and its child processes through exported
`MIRIFLAGS` and `RUSTFLAGS` environment variables.

Anvil does not install `cargo-semver-checks`.
The repository release planner still requires this tool to classify API changes.
The repository owns its version pin in `just setup-release-tools`.
This recipe uses Anvil's tool installation helper.

## Verification behavior

The root dependency catalog retains declarations for local workspace members,
even when no member inherits them. Unused registry dependency declarations
remain subject to removal. Cargo Unused Deps 0.3.3 preserves these local paths.
The workspace includes every crate under `crates/`.

Spelling checks use Cargo Spellotron with the shared `.spelling` word list.
Spellotron checks Rust doc comments and crate README prose.
The repository does not keep a second Cargo Spellcheck configuration.
The check covers Rust files and crate README files, not unrelated repository prose.
Rustdoc checks Rust links. Spellotron's filesystem link check is disabled
because generated READMEs retain Rustdoc macro links.

Codecov uses the generated configuration and publishes notifications after
the coverage jobs finish. It displays coverage without project or patch status gates.
The Anvil coverage gate enforces package thresholds.
Codecov displays packages with reduced thresholds instead of hiding them.

The PR dependency gate checks bans, licenses, and sources.
Scheduled validation also checks advisories against the current advisory database.
`just anvil-deny` includes advisories when run directly.

Dependencies used only by tests belong in development dependencies.
Platform-specific benchmark dependencies follow the platform of their callers.
Seismograph declares its direct compression fallback for Miri builds and native
test fixtures, not ordinary native library builds.

Cargo-facing package selectors use Cargo Each's source-qualified output.
This keeps a workspace package distinct from a registry dependency with the
same name and version. Aggregate commands use `{cargo-specs}` and individual
package commands use `{cargo-spec}` where the receiving command accepts Cargo
package IDs. Wrappers with their own selection rules retain their supported
input format.

Formatting, manifest sorting, and license-header checks cover the whole
workspace rather than only modified packages. The fast tier also checks for
test-only features in published dependencies and unused or misplaced dependency
declarations. Formatting runs once per workspace package through Cargo Each
to stay within the Windows command-line length limit.

Loom runs declared model-test targets through Nextest in release mode.
Matching target flags enable `cfg(loom)` alongside target-specific compiler flags.
An empty declared test target fails instead of passing without model execution.
If callers override `RUSTFLAGS` or `CARGO_ENCODED_RUSTFLAGS`, those flags must also
enable `cfg(loom)`.

Coverage collection uses `cargo coverage-gate run` on the pinned nightly toolchain.
It runs both `--all-features` and `--no-default-features` configurations.
The local gate and CI uploads use the same filtered LCOV files, which contain
line-coverage counts, under `target/coverage`.
Ordinary inline `#[cfg(test)]` modules need no `coverage(off)` attribute.
If macros make source ownership uncertain, the filter keeps ambiguous counters.
Keep explicit exclusions for exceptional production paths and helpers that the
filter cannot classify.

Package-isolated all-target checks run in scheduled validation, not in the
generated PR tiers. This division follows the standard Anvil catalog.
`anvil-check-all-targets` checks each package separately with default features
and with default features disabled.
PR Clippy and coverage builds select packages together.
Cargo can combine their features, so these PR builds can miss a dependency or
target requirement that fails in an isolated build.
Scheduled validation detects those failures later.
Run `just anvil-check-all-targets` before publication when a change needs this
isolated check. The package-isolated `http_headers_simd` PR jobs described below
remain in place to test its documented `no_std` configurations.

Anvil runs examples by default. Fetch examples that send real requests use
public endpoints such as `https://example.com`. Automated runs require public
network access and can fail if the endpoint or network is unavailable.
Examples that need developer credentials, manual arguments, or separately
installed profiling tools remain build-only in
`[package.metadata.anvil.examples].no-run`.
Server examples use OS-assigned ports by default. Axum and Routerama stop
after two seconds during automated runs. Fetch streaming uses an unnamed
temporary file. Snapshot examples write their named artifacts to the current
directory.

The handwritten `repository-checks.yml` runs
`just test-feature-regressions --package PACKAGE` for
`compressors` with only `deflate` enabled and for `fetch` with only `tokio,native-tls`
or `arty,native-tls` enabled. These package-isolated runs cover raw-deflate pool resets without `zlib`
and automatic native TLS selection without `rustls`. Neither Anvil's all-features
run nor its no-default-features run selects these combinations. The recipe checks
that each required regression test is present before it runs the tests.
Both jobs participate in `Required repository checks`.

The Metabench native contract job selects Rust 1.95 through `RUSTUP_TOOLCHAIN`
before Anvil setup runs. Setup installs that compiler for both the benchmark
runner installation and the contract tests.

The workflow uses Anvil's affected package set on Linux, Windows, and macOS
before it starts test jobs. It reads newline-separated package identities from
`target/anvil/impact/affected.packages`. An empty file selects no package tests.
It runs the release script tests when the script
inputs change. The required check succeeds when selected jobs succeed and
unselected jobs skip.

The handwritten `repository-checks.yml` also verifies the
`http_headers_simd` `no_std` contract with package-isolated unit and integration
tests on AArch64 and x86-family Linux. The generated Anvil test groups can select the
`http_headers` facade alongside its SIMD dependency, which re-enables the
dependency's `std` feature even in their `--no-default-features` leg. The
isolated jobs cover otherwise-unselected configurations rather than duplicating
an Anvil test group. They use Anvil's selected stable toolchain and participate
in the stable `Required repository checks` fan-in.

| Target | Host | Global CPU baseline |
| --- | --- | --- |
| `aarch64-unknown-linux-gnu` | Native AArch64 Linux | Target defaults |
| `x86_64-unknown-linux-gnu` | Native x86-64 Linux | `x86-64`, including SSE2 |
| `i686-unknown-linux-gnu` | x86-64 Linux, executing 32-bit binaries | `pentium4`, including SSE2 |
| `i586-unknown-linux-gnu` | x86-64 Linux, executing 32-bit binaries | `pentium`, without SSE2 |

`just test-http-headers-simd-no-std-arm` retains the native AArch64 host guard
and requires the no_std NEON detector and differential test names before
executing the suite. `just test-http-headers-simd-no-std-x86 --target TARGET`
requires an x86-64 Linux host, both no_std CPUID-cache tests, and the independent
runtime-feature oracle test. The 32-bit targets additionally require the
no_std SSE2 detector test; unlike x86-64, their SSE2 availability depends on the
compile-time feature. CI installs the corresponding Rust target and 32-bit
linker/runtime where needed.

The x86-family recipe replaces `CARGO_ENCODED_RUSTFLAGS` with the selected
`-Ctarget-cpu` and `-Ctarget-feature=-ssse3,-sse4.2`. Cargo gives these encoded
flags precedence over inherited `RUSTFLAGS`, target-specific flags, and build
flags, intentionally overriding the repository's `x86-64-v3` setting. Explicit
`--target` confines these flags to target compilation rather than host build
scripts and procedural macros. Required test names are checked before the
suite runs, so re-enabling `std` or either compile-time ISA feature cannot
silently omit its cache test and pass.

These jobs do not mask the host's actual CPUID capabilities: they exercise
cached runtime detection, not necessarily the result for a processor lacking
SSSE3 or SSE4.2. Their runtime scope is Linux, not Windows or other operating
systems. These are ordinary correctness tests, not an additional coverage or
mutation requirement for no_std-only code.

Mutation testing uses Cargo Gamma through the generated Anvil recipes.
Anvil provisions Cargo Gamma 0.9.2 (temporarily overridden from Anvil's default until Anvil pins this version or newer).

`anvil-external-types` is temporarily overridden in `.anvil/checks.just` to skip
execution while the workspace targets Rust 1.100: `cargo-check-external-types`
0.5.0 hardcodes `rustdoc-types` 0.57 (`nightly-2026-06-22` / `rustc 1.98.0-nightly`),
which cannot compile a `rust-version = "1.100"` workspace, while `nightly-2026-10-31`
emits rustdoc JSON format 61. Remove this override once `cargo-check-external-types`
supports `rustdoc-types` 0.61+ and Cargo Anvil updates `rust_nightly_external_types`.
`gamma.toml` holds the shared repository configuration.
It enables all features, selects the `mutants` Cargo profile, and requires the lockfile.
Gamma selects unit and integration test targets itself.
Do not add `--tests` to `cargo-args`.
The configuration retains intentional-abort and real-time stress filters.
Type-system contracts remain in the native and careful suites.
Test helpers recognize Gamma's `CARGO_GAMMA` process marker.
They retain the legacy `MUTATION_TESTING=1` opt-in.
Mutation runs keep watchdogs and stdout/file logging disabled.

The `rallocator`, `seismograph_rallocator`, `http_headers`, and `http_headers_simd`
crates remain outside mutation-testing scope on every runner architecture.
The `coseva` crate family (`crates/coseva/**`, `crates/coseva_macros/**`,
`crates/coseva_macros_impl/**`, `crates/coseva_tests/**`, and
`crates/coseva_unsafe/**` in `gamma.toml`) is temporarily deferred from
mutation testing because its size and runtime exceed monorepo CI budgets.
Once the monorepo splits, restore mutation testing for the `coseva` family by
validating its checks and replacing the broad package globs in `gamma.toml`
with narrow, justified suppressions only where needed.
Shared test fixtures and terminal presentation code retain their file exclusions.
Ordinary tests, coverage, and runtime-analysis selection remain unchanged.
Trait exclusions cover diagnostic formatting and redacted output.
Gamma matches the final written trait name, not a resolved trait identity.

Gamma evaluates host and feature conditions during discovery.
Inactive platform code no longer needs duplicated host configurations.
Unknown conditions remain discoverable rather than becoming silent exclusions.
The old `.cargo/mutants*.toml` files and `mutants` dependency are removed.
Gamma does not consume those files or honor `mutants::skip`.
Legacy function-wide skips and cargo-mutants description patterns are not translated into Gamma suppressions.

Do not add mutation suppressions in advance.
Run Gamma first and review its actual findings.
If a finding needs suppression, add a narrow directive beside the source and explain the reason.
Use Gamma's dependency-free comment form in published code.
Run Gamma to validate comment-form directives.
Do not suppress a whole function or file to silence one finding.
Gamma bounds mutant execution with time and memory limits.
A timeout is an undetected mutant, not a successful assertion.
Review hangs against the actual Gamma finding before adding a suppression.

Under Miri, `http_headers` samples repetitive generated inputs and byte
substitutions while retaining fixed regressions and numeric and vector
boundaries. Large WebSocket admission-limit cases run natively and under
`cargo careful` with the actual byte, line, and item limits and both ownership
paths. Compact parser cases remain under Miri. Native test runs keep the full
input corpora and source/mode combinations.

Credential zeroization checks use smaller heap-backed buffers under Miri,
preserving base64 padding shapes, allocation growth, reuse, and full wipe
assertions. Differential checks compare complete errors without repeatedly
formatting them.

The SIMD crate also reduces repeated byte-class combinations under Miri.
Compact library tests retain byte classes, vector boundaries, scanner states,
and backend paths. Repeated byte/lane mutation sweeps run natively and under
`cargo careful`, not Miri. Range grammar enumeration keeps short inputs and
two-specification forms. Fixed longer regressions remain.
Allocation-counter concurrency tests keep all four threads with fewer
updates per thread. Native runs retain the exhaustive input corpora.

Bolero-generated properties run natively, but are ignored under Miri because
Bolero's corpus replay requires filesystem access blocked by Miri isolation.
Fixed regression seeds and deterministic scanner and parser checks still run
under Miri. The in-memory Axum example tests use a runtime without an OS I/O
driver, so they do not require Windows I/O completion port emulation.

## Crate designs

- [`fakeable`](fakeable.md) describes the generated real/fake wrapper model and
  its optional Mockall integration.
- [`offspring`](../../crates/offspring/docs/DESIGN.md) describes child process
  containment, bounded capture, and the fake platform.
