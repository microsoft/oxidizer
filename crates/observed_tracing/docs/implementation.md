# Bridge implementation

## Filtering before construction

The complete subscriber wraps a registry and the event-conversion layer with
an outer global dynamic metadata filter. Rejection returns from subscriber
admission before tracing constructs event fields. This mode intentionally
owns admission for the whole consumer stack.

Advanced layered composition instead wraps event conversion in a per-layer
filter. It preserves independent sibling consumers but only guarantees rejection
before bridge recording, not before caller expression evaluation. Its event-level
admission runs after caller expressions, so nested tracing in those expressions
cannot overwrite the bridge's decision before dispatch.

Both modes share one metadata-admission implementation. Spans bypass event
predicates. Events combine the custom predicate with current sink interest,
short-circuiting before any field visitor is constructed. The sink aggregates
its processors' interest in the event description without constructing fields.

Callsite interest remains dynamic and there is no restrictive maximum-level
hint. This leaves a metadata check on each emission but avoids permanently
caching an answer from a processor or predicate that can change. The event
callback does not repeat the custom predicate.

## Shared metadata and retained routing

A single allocation-free mapping converts tracing metadata into an observed
log-only description. Both the filter and the dynamic event use that mapping.
The dynamic event retains tracing's static metadata for event names and source
information, while its field visitor owns the values required by dispatch.
Accepted events enter the regular observed pipeline, including enrichment and
processor-level routing.
The admission probe does not sample or reserve recipients. Normal emission
samples before selecting recipients and retains those decisions for that
emission, independently of the bridge's earlier probe.

## Destination-interest test ownership

Filtering tests delegate admission to real OpenTelemetry destination processors
and record accepted metadata without invoking SDK log delivery. This keeps
destination-interest and buffering assertions independent of the SDK's delivery
clock. Other integration tests cover exported records. All SDK-backed tests share
the [ownership fixture](../tests/integration/support/mod.rs).

Tracing's interest-cache rebuild temporarily upgrades subscriber
references under its dispatcher-registry lock. If that temporary reference becomes
the last owner, dropping an SDK provider there can emit a diagnostic that tries
to register another tracing callsite under the same lock. Workspace feature
unification can enable these SDK diagnostics even when package-only builds do not.
Keeping a provider until the test scope ends is insufficient because a registry
temporary can outlive that scope. Explicit shutdown is also insufficient: SDK
provider destructors emit diagnostics even after shutdown.

Destination fixtures transfer their final processor ownership through a
nonblocking channel when disposable subscribers release them. The test owns the
receiver until every wrapper has gone away and destroys the returned processors
outside tracing's registry lock. Fixture callbacks own all sinks and delayed
processors; they unwind before receiving starts, including on assertion failure.
Each fixture retains independent admission configuration and recorder state.
This lifecycle control exercises SDK destructors without process-global retention,
disabled diagnostics or serialized filtering tests.

The upstream lifecycle defect remains to be resolved: subscriber destructors must
be able to emit diagnostics without reentering a held tracing registry lock.
The affected paths are
[tracing-core's dispatcher rebuild](https://docs.rs/tracing-core/0.1.36/src/tracing_core/callsite.rs.html)
and [SDK logger-provider destruction](https://docs.rs/opentelemetry_sdk/0.33.1/src/opentelemetry_sdk/logs/logger_provider.rs.html).
Remove the fixture ownership handoff when that registry path releases
temporary subscriber owners outside its lock, and retain concurrent tests with
OpenTelemetry internal diagnostics enabled.

## Performance coverage

The `observed_tracing_early_filter` metabench target shares complete and layered workloads across
Criterion, Callgrind and allocation tracking. It measures warmed rejected TRACE
and accepted INFO emission through a synthetic INFO-interested processor.
Subscriber construction, warm-up and teardown stay outside the measured workload.
The scenarios isolate metadata checks and dispatch from exporter I/O and message
formatting. The numeric field fits inline, so
the rejected/accepted comparison does not primarily measure string allocation.
Its expression is intentionally trivial: the measurements cover bridge overhead,
not workload-specific savings from avoiding expensive caller computation.
Accepted events intentionally recheck interest downstream; these benchmarks
measure a single-processor sink rather than the scaling cost of processor fan-out.
Correctness tests separately count caller expressions and Debug formatting,
including initialization transitions and sibling-layer composition.

Run `cargo bench -p observed_tracing --bench observed_tracing_early_filter -- --gungraun --allocations`
on Linux for instruction and allocation counts, or select `--criterion` for
wall-clock measurements. `--allocations --test` provides a short allocation smoke
run. The Callgrind engine requires `gungraun-runner` 0.20.0, matching the
workspace `gungraun` dependency and the standalone `_cg` targets.
Use `scripts/install-callgrind-tools.ps1` to install that shared runner; no
separate prefix or `PATH` override is needed.
Metabench produces a unified report with matching complete/layered case IDs
for each engine. Compare results produced by the same harness and dependency
versions rather than mixing counts from different benchmark frameworks.
