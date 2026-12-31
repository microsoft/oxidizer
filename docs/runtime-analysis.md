# Runtime analysis

The runtime-analysis tier complements the ordinary test, coverage, and mutation
tiers. It does not need to repeat every behavioral assertion under every
interpreter. Each check should retain the cases that can expose failures unique
to that check:

- Miri executes code that owns `unsafe` invariants or supplies a distinct input
  path into such code.
- `cargo careful` runs the native suite against a standard library built with
  additional runtime checks. Harness-free subprocess tests dispatch their
  controlled child roles directly without invoking `cargo build` or `cargo
  check`.
- Loom exhaustively explores the small concurrency models selected by the
  dedicated `required-features = ["loom"]` targets.
- Bolero exercises operation sequences that hand-written tests do not cover.

## Miri selection

PR and scheduled Miri use the same bounded workloads and test-level exclusions.
PR Miri runs when changed Rust files contain unsafe code.
Scheduled validation runs all four Miri profiles across the whole workspace.
Careful and Loom run in scheduled validation, not in the PR tier.
Native tests retain the exhaustive input combinations, and `cargo careful`
runs the same native suite.
The generated helper exports profile-specific `MIRIFLAGS` and `RUSTFLAGS`.
Cargo Each passes both variables to compilation and test execution.

Use `[package.metadata.anvil.miri] exclude = true` when a package contains no
runtime `unsafe` code, does not provide a unique path into an unsafe dependency,
and interpreting its suite would mostly repeat functional coverage. The package
continues to compile when selected packages depend on it, and its test suite
continues to run natively and under `cargo careful`.

Packages excluded because they have no runtime `unsafe` code enforce that
restriction with `#![forbid(unsafe_code)]`. `cachet` applies the prohibition to
non-test builds because its test-only tracing initializer uses `ctor`, which carries an internal
`allow(unsafe_code)` attribute. Its shipped library retains the prohibition.
See [the tracing initialization rule](tracing-tests.md).

Prefer a test-level `#[cfg_attr(miri, ignore = "...")]` when only one
integration scenario lacks Miri-specific value. The reason must name the
coverage retained elsewhere. When an entire pure-safe integration target (or
a pure-behavioral sub-module inside an integration suite) duplicates coverage
that the crate's `--lib` and core `unsafe`-covering integration tests already
retain under Miri, `#![cfg(not(miri))]` (or `#[cfg(not(miri))]` on the
sub-module) with a comment naming the retained Miri coverage avoids compiling
and interpreting hundreds of safe behavioral tests. Use `cfg(miri)` to reduce
a stress-test cardinality instead of ignoring the test when a smaller case
reaches the same unsafe or concurrency path. Native test cardinalities must
remain unchanged.

Miri-specific reductions should preserve the transition or boundary that makes
the test valuable rather than preserving an arbitrary native workload size:

- depth and length guards run just beyond their enforced bound;
- oversized-allocation tests use a lower configurable threshold when the
  physical chunk boundary itself is not the subject of the test;
- statistical and differential tests retain representative samples while their
  full populations continue to run natively;
- synchronization tests retain every participating role and at least one
  complete state transition;
- recorder tests use the minimum supported event-ring capacity unless ring
  sizing or wraparound is the behavior under test.

Pure runtime limits, stack-safety stress, formatting breadth, code generation,
and safe integration scenarios may be excluded from Miri when direct tests
continue to exercise the unsafe implementation or dependency path they cover.
The native and `cargo careful` suites remain authoritative for the excluded
stress breadth.

The `multitude` slice-ownership matrix uses a 4-KiB normal-allocation limit
under Miri. Its largest input still crosses that limit. The separate
chunk-boundary tests retain allocations over 64 KiB.
The `http_headers` authorization unit tests keep compact `BasicCredentials`
and scheme-parsing coverage under Miri while ignoring the exhaustive base64
quantum and basic-auth oracle sweeps (`basic_last_quantum_matches_independent_base64_decoding`,
`basic_validator_matches_the_decoder_and_colon_oracle`).
Its exhaustive quality and basic-auth matrices run natively and under `cargo careful`.
Native tests and `cargo careful` retain every original input.

The `rest_over_grpc` runtime transcoding tests and fast pure build-time unit
tests run under Miri, including path, decode-error, accessor, binding, and token
checks. Slow in-memory `protox::Compiler`, OpenAPI schema generation,
descriptor-building code generation, and `resolver_rejects_unknown_imports` are
ignored per test. Those tests run natively and under `cargo careful`.

A crate does not become dispensable merely because its own source forbids
`unsafe`. Consumer tests remain under Miri when they provide a distinct route
into an unsafe dependency, such as typed header parsing entering SIMD scanners.
Exclude only duplicated breadth around that route: real production-sized
capacity limits, exhaustive grammar products, and benchmark corpora may stay
native while compact consumer cases retain every accelerated operation and
important block, tail, and parser-state transition.

The `http_headers_simd` library tests separate byte classification from lane
placement under Miri: all byte values run at representative first, final, and
vector-boundary lanes, while lane-placement sweeps sample vector-boundary lanes
(`0`, `1`, `15`, `16`, `31`, `32`, and final positions) across representative
block and overlapping-tail lengths (including `17` and `31`). Block lengths,
overlapping tails, backend selection, and state transitions remain covered.
The large mutation-regression sweeps in `scanner_boundaries` and
`vector_lane_boundaries` are ignored under Miri because the library tests
retain the unsafe lane, tail, mask, and backend invariants; compiled tests and
`cargo careful` keep the exhaustive combinations. Test buffers are reused and
assertion diagnostics are formatted only on failure to avoid interpreting
allocation and formatting work unrelated to the scanner.
Range-grammar sweeps retain two-specification inputs under Miri without
repeating every digit/whitespace combination; direct grammar tests and the
short-input sweep retain those classes. Ordering probes retain equal,
ascending, and descending pairs around decimal-width boundaries.
Its process-wide `#[global_allocator]` integration test
(`tests/http_headers_simd_tracking_global_allocator.rs`) runs natively, under
`cargo careful`, and under non-Windows Miri; it is gated out on Windows Miri
only (`#![cfg(not(all(miri, windows)))]`) to avoid Windows `System`
allocation-header Stacked Borrows false positives inside libtest, while
`tracking.rs` unit tests retain direct Miri coverage of `TrackingAllocator`'s
`GlobalAlloc` methods on every platform.

Safe default-constructor, preallocation, formatting, allocation-count, and
hash-table rollback tests do not gain additional value merely by running under
Miri. Prefer a reasoned test-level ignore for those cases while retaining a
smaller test that reaches the package's actual unsafe storage or lifecycle
path. Platform-emulation matrices similarly retain representative Miri cases
for each unsafe callback/lifecycle transition while leaving exhaustive option
and validation combinations to native tests.

The following package-level exclusions are intentional:

- The `coseva` family (`coseva`, `coseva_unsafe`, `coseva_macros`,
  `coseva_macros_impl`, and `coseva_tests`) is temporarily excluded from
  routine Miri selection because its size and test runtime exceed monorepo CI
  budgets (mirroring its temporary mutation-testing deferral, per agreement
  with Martin K). Focused manual Miri runs (`miri_unsafe` across baseline
  x86-64, AVX2/BMI2, and AArch64 NEON, plus targeted unsafe storage and
  synchronization suites) validated the unsafe paths prior to landing, while
  native tests, coverage, fuzzing, Loom concurrency tests, and scheduled
  `cargo careful` remain enabled in CI. Once the monorepo splits, revisit this
  exception and re-enable Miri starting with the bounded unsafe and
  concurrency suites.
- Code-generation and benchmark orchestration packages are covered through
  generated code in consuming crates or by native process-level tests.
  `metabench_macros` is excluded because its consumer fixtures install benchmark
  global allocators whose Windows teardown does not have a Miri-safe path.
- `cachet` and `ohno` contain no runtime `unsafe` code. Their behavioral suites
  run natively and under `cargo careful`; their dependencies retain their own
  Miri coverage.
- `seismograph_cli` and `seismograph_runtime` are safe integration layers over
  `seismograph`. The unsafe recorder and snapshot implementations remain in the
  Miri-selected `seismograph` package.
- `rallocator` provides Rust snmalloc and mimalloc backends for Windows x64/ARM64 MSVC, Linux
  x64/AArch64 with 4-KiB kernel pages, and macOS 14.4+ on x64/native ARM64
  with 4/16-KiB pages respectively. Darwin reclamation is lazy.
  The backends clear dirty reused blocks for zeroed requests rather than relying on recommit.
  Its native allocator and event-bridge suites run on all three platforms,
  including Linux
  runtime analysis through `cargo careful`. Its manifest explicitly excludes
  Miri because native VM reservations and CPU prefetch instructions have no
  interpreter backend. The portable mimalloc bitmap, publication-copy, and shared
  resize-ordering tests can run directly under Miri. Run the cached-TLS lifetime
  test under Linux Miri. Its Windows path reads native thread information through
  assembly, which Miri cannot interpret. Native VM scenarios retain explicit
  ignores and run natively and under `cargo careful`.
  Miri is not a supported allocator backend.
  `seismograph` retains its independent portable runtime-analysis coverage,
  and the current native owner/backend inventory codec in
  `seismograph_rallocator` is platform-independent, as is its separate
  allocation-event projection. Neither requires the native allocator backend
  to run under Miri.
  Its custom-global-allocator allocation-count fixture (`borrowed_allocator`)
  runs natively and under `cargo careful`, not Miri, because its counting
  wrapper is not installed during interpreter runs. The `tests/native.rs`
  suite runs `compact_inventory_round_trips`,
  `duplicate_validation_crosses_stack_chunk_boundary`, and the remaining
  codec validation tests under Miri. `inventory_validation_rejects_oversized_rows`,
  `maximum_valid_inventory_round_trips`,
  `borrowed_duplicate_detection_covers_chunk_boundaries`, the exhaustive
  truncation sweeps in `every_truncation_is_rejected` and
  `codec_overwrites_poison_and_preserves_borrowed_fields`, and
  `tests/borrowed_allocator.rs` remain native and `cargo careful`-only.
  `seismograph_rallocator` retains borrowed encoding, snapshot, event,
  publication-control, and error-path coverage under Miri in its unit
  tests and remaining integration suites. This avoids exercising Windows
  `std::alloc::System` allocation-header bookkeeping through the counting
  wrapper during interpreter test-harness teardown and limits pure-safe
  production-sized codec sweeps under Miri.
- `templated_uri` remains selected because it is a consumer-facing integration
  surface; its exhaustive ASCII/Unicode and pseudo-random differential fuzz
  sweeps are ignored under Miri while the remaining `EscapedString` and
  template tests run under Miri.
- `internity` keeps unchecked storage and resolution paths under Miri. Native
  tests retain default-constructor, preallocation, and hash-table rollback
  breadth, while a bounded long-string case forces storage growth before
  resolving every handle under Miri.
- `http_extensions` remains selected as an integration surface, but its native
  allocation-count test is not interpreted by Miri.
- `performables` retains direct ownership and synchronization coverage. Its
  channel telemetry integration uses the minimum supported event-ring capacity
  only under Miri; ring-capacity behavior remains covered in `seismograph`.
- `seismograph` retains direct recorder and snapshot coverage. Under Miri its
  object-sampling population, repeated snapshot count, and default test event
  ring capacity are reduced while still exercising selection, capture, and
  buffer lifecycle transitions. Interpreter-only lock timeouts are shortened;
  every timeout and recovery branch still runs, while native and `cargo
  careful` retain the production two-second duration. The pure-safe mocked
  monitor I/O integration suite (`tests/monitor_io.rs`) runs natively and
  under `cargo careful`, not Miri; `seismograph::lib` and
  `seismograph_protocol::lib` retain Miri coverage.
- `arty` and `arty_executor` retain unit-test and core integration Miri
  coverage across scheduling, spawning, scoped destruction, cancellation,
  waker lifetimes, stop races, thread teardown, timers, worker wait guards,
  and `io::cycles`. Pure-safe high-level integration suites
  (`behavior_contracts`, `construction`, `join_failures`, `relocation`,
  `runtime_contracts`, `runtime_hooks`, `test_macro`, `worker_pool`,
  `io::{external, failures, registration}`, and high-level `panic` policy and
  diagnostic modules) run natively and under `cargo careful`, not Miri.
  High-cardinality spawn loops and worker-bootstrap sweeps use smaller counts
  and timeouts under Miri while keeping state transitions and cross-thread
  handoffs active.
- `bytesbuf` retains full unsafe buffer and view coverage under Miri; high-cardinality
  multi-span hashing matrices use representative lengths and segment sizes.
- `observed_destination_core` retains formatting and write-error propagation
  coverage under Miri by sampling output truncation positions instead of
  iterating every byte offset.
- `process_health` retains unit-test coverage in `process_health::lib` under
  Miri; its pure-safe `tests/aggregation.rs` contract suite runs natively and
  under `cargo careful`.
- `tick` retains controlled-clock and timer-advancement coverage under Miri
  with reduced sequential-deadline counts.
- `fetch_winhttp_impl` retains callback, raw-context, handle, operation-buffer,
  and foreign-thread lifecycle coverage. Native tests keep exhaustive TLS,
  protocol, and port-option matrices; Miri executes representative cases.
- `routerama` remains selected so its unsafe scanned-path and query-scanning
  helpers execute under Miri. Deep-trie iterative-drop and deep-path
  segment-limit tests are ignored under Miri and run natively and under
  `cargo careful`, while query-scan sweeps sample vector-boundary positions
  under Miri.
- `multitude` retains direct Miri coverage across its unsafe allocation,
  ownership, destructor, and chunk-lifecycle paths. Tests use smaller
  configurable oversized thresholds, smaller refill populations, or bulk
  initialization when per-element repetition does not add another unsafe state
  transition. Box/Arc, shared/local, alignment, relocation, last-reference
  teardown, and drop-entry fallback paths remain represented.
- `http_headers` forbids unsafe code. Its two `http::HeaderMap`
  capacity-exhaustion tests fill the dependency's fixed 24,576-entry limit to
  reach safe error mapping; under Miri each fill dominates the package's
  interpreted wall time without reaching an unsafe path. They run natively and
  under `cargo careful`. The same applies to real 64-KiB, 128-line, and
  1,024-item source-limit stress and benchmark-corpus breadth. Compact typed
  header cases remain interpreted and enter each token-list, range, URI, and
  byte-class SIMD scanner; direct `http_headers_simd` tests retain the unsafe
  lane, tail, mask, and backend invariants.
- `compressors` cannot run all backends under Miri; its manifest records the
  backend-specific rationale.

Do not infer that a safe package is automatically dispensable.
`rest_over_grpc`, for example, remains selected because its runtime tests
provide the workspace's Miri coverage for the transcoding buffer path over
`bytes` and `hyper`.

## Target-level selection limitations

The current cargo-anvil catalog supports only package-level Miri exclusion:

```toml
[package.metadata.anvil.miri]
exclude = true
```

It does not expose supported package metadata for excluding individual test
targets. Consequently, `--all-features --tests` may compile and replay empty
Loom or Bolero executables whose source is disabled by `cfg(loom)` or
`cfg(not(miri))`. Do not hand-edit generated `.anvil/checks.just` to remove
them. Target-level omission requires a cargo-anvil catalog enhancement.

The Bolero recipe likewise has no supported manifest target-exclusion metadata.
On Linux it discovers every selected `bolero::check!` target and runs each with
libFuzzer. Fuzzing runs in the separate `anvil-pr-fuzzing` group.
The PR campaign uses 30,000 iterations per target and the fixed seed `2027`.
The scheduled campaign uses 90 seconds per target without a fixed seed.
`anvil-scheduled-test` selects that campaign and the whole workspace.
Non-Linux hosts skip these campaigns, but the coverage tier still runs the
harnesses as ordinary tests.
Repository code must not silently shorten or remove attacker-facing and
unsafe-lifecycle campaigns to work around the target-selection limitation.

## Whole-workspace measurement

Use the generated recipe with impact analysis disabled when evaluating the
complete validation boundary:

```powershell
$env:ANVIL_IMPACT = 'off'
just anvil-scheduled-runtime-analysis
```

Run the whole-workspace PR fuzzing campaign separately:

```powershell
$env:ANVIL_IMPACT = 'off'
just anvil-pr-fuzzing
```

Compare warm runs on the same host and toolchain. Report compilation separately
when a clean build is relevant; otherwise, runtime comparisons should not claim
compiler-cache changes as test improvements.
