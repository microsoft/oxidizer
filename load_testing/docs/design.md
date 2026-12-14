# Load Testing Design

## Purpose

The load-testing tools provide controlled, repeatable experiments for Oxidizer
components and comparable implementations. They support end-to-end scenarios
and focused subsystem benchmarks so performance can be understood at different
levels.

HTTP experiments use the suite's Rust and .NET clients and servers.
Supported combinations follow the workload contracts.

## Comparison integrity

An experiment varies only the dimensions it intends to study. Compared
implementations perform equivalent work, protocol selection is exact, and
unsupported configurations are reported instead of silently substituted.
Failures and empty runs are results, not successes.

## Reproducibility

Inputs are explicit and reusable through presets, overrides, and standalone
benchmark configuration. Results identify the effective configuration and can
be combined without losing attribution, including when client versions expose
different metrics.
Run names are single-line so each result remains one record when merged.

## Measurement

Measurements distinguish throughput, request outcomes, latency, and process
resource consumption. Warmup is separate from measured work, complete
operations define measurement boundaries, and instrumentation is designed to
avoid becoming the bottleneck.

## Execution environments

Platform capabilities, processor placement, dependencies, and network access
are part of the experiment. The tools keep platform limits visible to the
operator. Build outputs use architecture-specific directories for Windows and
Linux.

Linux Rust artifacts build on a Linux host with a matching architecture.
On Windows, the build script uses WSL. The Rust client and server use rustls
with AWS-LC. The .NET server retains HTTP.sys on Windows.
Automatic Linux affinity selects concrete processor IDs from the launching
process's effective allowed set.

## Evolution

New workloads, clients, protocols, and metrics extend the common experiment and
result contracts. Equivalent implementations and documentation evolve
together; specialized benchmarks may use simpler orchestration while retaining
the same principles.

Operational guidance is in the [load-testing README](../README.md). The HTTP
client capability contract is maintained in [AGENTS.md](../AGENTS.md).
