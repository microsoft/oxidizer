# Load Testing Implementation

## Responsibilities

Operator scripts describe experiments, expand sweeps, select compatible
executables, manage processes, and assemble results. Load-test executables own
workload behavior, transport configuration, validation, and measurement.
The manual Azure scripts own machines, dependencies, connectivity, and guest
policy.

## Experiment planning

Defaults, presets, and operator overrides resolve into validated run
specifications. The engine expands each specification into concrete
combinations, filters them against explicit capability data, and assigns stable
run identity before execution. Direct executable invocation validates the same
essential constraints at the process boundary.

HTTP capability checks describe supported experiments between the suite's
clients and servers, not general HTTP interoperability. Scripted and direct
invocation enforce the same workload constraints.

## Comparable execution

Equivalent clients and servers share workload and wire-level contracts while
remaining independent enough to expose runtime and transport differences.
Shared models, constants, and conformance data protect behavior that must remain
aligned across languages. Exact protocol configuration prevents fallback from
changing the experiment.

## Measurement and results

Workers synchronize the transition from warmup to measured work. Request-level
outcomes and latency are combined with process-wide resource measurements after
concurrent work completes. Contention-aware collectors limit measurement
distortion, and all implementations emit a compatible, self-describing result
schema. Histogram buckets and sample totals use the same observation-count
range so combining worker results does not discard bucket weight prematurely.

Result projection is independent of process-wide allocator selection, so
conformance checks exercise the same formatting as executable runs without
requiring native allocator initialization.

## Platform execution

Capability data isolates platform-specific support from general orchestration.
Only WinHTTP requires Windows. Executable resolution preserves the
platform's filename extension, including an empty extension on Linux, through
both planning and execution.
Build tooling replaces the deployment directory for each invocation, resolves
explicit executable selections, and publishes each target under its architecture directory. On a
Windows build host, an automatically resolved or operator-selected WSL
distribution owns native Linux Rust compilation because its system-library
compatibility is part of the benchmark environment. Linux Rust compilation runs
only at the WSL distribution's native architecture because dependencies such as
native libraries do not reliably expose target-matched files across architectures.
The host owns Linux .NET publication. Launchers derive the same architecture directory
from the runtime host and preserve the platform-specific executable extension.
The managed environment is provisioned declaratively and bootstrapped with the
required native tools and network policy. Connection and affinity wrappers keep
machine-level setup outside benchmark binaries.

## Automated cloud orchestration

The automated cloud workflow compiles a bundle on the client VM for the selected
VM architecture. It uploads one content-addressed bundle to Blob Storage. Both
VMs independently verify the payload's SHA-256 hash and install it in parallel.

The local state records the deployed hash only as an indication that both VMs
completed the same installation. A deploy clears `deployedSha256` before it
dispatches guest installation commands and writes the hash only after both VMs
succeed.

Guest installation is not transactional and does not roll back. A failed deploy
can therefore update one VM and leave the other VM unchanged. Because the failed
deploy retains no valid `deployedSha256`, the next `Deploy` reconciles and
re-verifies the payload on both VMs.

See the [cloud load-testing guide](../../docs/cloud-load-testing.md) for
operator commands and examples.

Focused subsystem benchmarks may bypass the shared HTTP planner when its
abstractions do not fit, but keep explicit configuration, bounded execution,
and attributable results.
