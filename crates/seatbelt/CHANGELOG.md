# Changelog

## [0.14.0] - 2026-12-09

- Breaking: Emit resilience telemetry through `observed` (`ResilienceContext::sink(sink: Sink)`), removing `ResilienceContext::use_logs()`, `ResilienceContext::use_metrics()`, the `logs` and `metrics` features, and the `tracing`/`opentelemetry` dependencies; add `observed` (`^0.32.0`) as a required dependency and unify attribute keys under the `resilience.` prefix.
- Breaking: Propagate panics during abandoned circuit-breaker call recording instead of discarding them with `catch_unwind`.
- Breaking: Public APIs expose types from `observed` (`0.32.0`) and `tick` (`0.11.0`).
- Declare required features on integration test targets and update inherited workspace dependency requirements.
- Update the local requirement for `layered` from `^0.3.10` to `^0.3.11`.
- Update the local requirement for `recoverable` from `^0.3.1` to `^0.3.2`.
- Update the local requirement for `thread_aware` from `^0.12.3` to `^0.12.4`.
- Update the local requirement for `tick` from `^0.10.0` to `^0.11.0`.

## [0.13.0] - 2026-11-24

- Breaking: Update resilience timing integration to the new Tick contracts.
- Expand timeout, retry, breaker, fallback, and chaos-policy regression coverage.
- Update the local requirement for `layered` from `^0.3.9` to `^0.3.10`.
- Update the local requirement for `thread_aware` from `^0.12.2` to `^0.12.3`.
- Update the local requirement for `tick` from `^0.9.1` to `^0.10.0`.
- Update the local development requirement for `observed_destination_core` from `^0.29.2` to `^0.29.3`.
- Update the local development requirement for `observed_destination_stdout` from `^0.1.1` to `^0.2.0`.

## [0.12.1] - 2026-11-06

- Update published local dependency requirements. No direct source change.
- Update the local `tick` requirement from `0.9.0` to `0.9.1`.

## [0.12.0] - 2026-11-02

- Simplify public resilience documentation. Middleware signatures, serialization, and execution
  behavior do not change.
- Update dependencies to use the tick 0.9.0 API.
- Update the requirement for local package `layered` from `0.3.8` to `0.3.9`.
- Update the requirement for local package `recoverable` from `0.3.0` to `0.3.1`.
- Update the requirement for local package `thread_aware` from `0.12.1` to `0.12.2`.
- Update the requirement for local package `tick` from `0.8.0` to `0.9.0`.
- Update the development requirement for `rstest` from `0.27.0` to `0.28.0`.
- Update the development requirement for `tokio` from `1.48.0` to `1.53.3`.
- Update the development requirement for `gungraun` from `=0.19.4` to `=0.20.0`.

## [0.11.0] - 2026-10-20

- The public API exposes types from `recoverable`; upgrading to its incompatible release changes those public type identities.
- Update local dependency requirements: layered ^0.3.7 -> 0.3.8; recoverable ^0.2.0 -> 0.3.0; thread_aware ^0.12.0 -> 0.12.1; tick ^0.7.1 -> 0.8.0.

## [0.10.0] - 2026-10-05

- ⚠️ Breaking

  - The `metrics` feature now uses OpenTelemetry `0.33` instead of `0.32`.
    `ResilienceContext::use_metrics` requires a `MeterProvider` from the new
    version; providers implementing the `0.32` trait are no longer compatible
    ([#784](https://github.com/microsoft/oxidizer/pull/784)).

- 🔧 Maintenance

  - Now requires `0.7.1` of `tick`

- 🔄 Continuous Integration

  - complete cargo-anvil adoption ([#759](https://github.com/microsoft/oxidizer/pull/759))

## [0.9.0] - 2026-09-10

### Breaking

- adopt thread_aware_core across workspace ([#721](https://github.com/microsoft/oxidizer/pull/721))
- Now requires `0.3.7` of `layered`
- Now requires `0.12.0` of `thread_aware`
- Now requires `0.7.0` of `tick`

## [0.8.0] - 2026-08-27

- ⚠️ Breaking

  - Now requires `0.11.0` of `thread_aware`
  - Now requires `0.6.0` of `tick`

- 🐛 Bug Fixes

  - declare optional dependencies as dev-dependencies ([#658](https://github.com/microsoft/oxidizer/pull/658))
  - declare dependency features where the API is used ([#659](https://github.com/microsoft/oxidizer/pull/659))

## [0.7.0] - 2026-08-09

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))

- ⚠️ Breaking

  - Now requires `0.4.0` of `ohno`
  - Now requires `0.2.0` of `recoverable`
  - Now requires `0.9.0` of `thread_aware`
  - Now requires `0.5.0` of `tick`

## [0.6.1] - 2026-07-24

- 🔧 Maintenance

  - Now requires `0.3.6` of `layered`

- ✨ Features

  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))

- ⚡ Performance

  - use a BTreeMap for circuit breaker partition lookup ([#562](https://github.com/microsoft/oxidizer/pull/562))
  - cache default breaker engine and drop metrics allocation ([#560](https://github.com/microsoft/oxidizer/pull/560))

- 🏗️ Build System

  - adopt cargo-anvil check catalog (github backend) ([#534](https://github.com/microsoft/oxidizer/pull/534))

## [0.6.0] - 2026-07-07

- ⚠️ Breaking

  - Now requires `0.8.0` of `thread_aware`
  - Now requires `0.4.0` of `tick`

- ✨ Features

  - add abandoned execution policy for circuit breaker ([#506](https://github.com/microsoft/oxidizer/pull/506))
  - enable and enforce unreachable_pub lint ([#493](https://github.com/microsoft/oxidizer/pull/493))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release a new version of tick crate (and dependents) ([#542](https://github.com/microsoft/oxidizer/pull/542))
  - upgrade alloc_tracker from 0.5.25 to 0.6.0 ([#513](https://github.com/microsoft/oxidizer/pull/513))
  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))
  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))
  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))
  - bump MSRV to 1.93 and adopt new stdlib helpers ([#474](https://github.com/microsoft/oxidizer/pull/474))

## [0.5.10] - 2026-07-01

- 🔧 Maintenance

  - Now requires `0.3.6` of `tick`

- ✨ Features

  - add abandoned execution policy for circuit breaker ([#506](https://github.com/microsoft/oxidizer/pull/506))
  - enable and enforce unreachable_pub lint ([#493](https://github.com/microsoft/oxidizer/pull/493))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - upgrade alloc_tracker from 0.5.25 to 0.6.0 ([#513](https://github.com/microsoft/oxidizer/pull/513))
  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))
  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))
  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))
  - bump MSRV to 1.93 and adopt new stdlib helpers ([#474](https://github.com/microsoft/oxidizer/pull/474))

## [0.5.9] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.3.5` of `layered`
  - Now requires `0.1.7` of `recoverable`
  - Now requires `0.7.5` of `thread_aware`
  - Now requires `0.3.5` of `tick`

- ✨ Features

  - add abandoned execution policy for circuit breaker ([#506](https://github.com/microsoft/oxidizer/pull/506))
  - enable and enforce unreachable_pub lint ([#493](https://github.com/microsoft/oxidizer/pull/493))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))
  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))
  - bump MSRV to 1.93 and adopt new stdlib helpers ([#474](https://github.com/microsoft/oxidizer/pull/474))

## [0.5.8] - 2026-06-24

- ✨ Features

  - add abandoned execution policy for circuit breaker ([#506](https://github.com/microsoft/oxidizer/pull/506))
  - enable and enforce unreachable_pub lint ([#493](https://github.com/microsoft/oxidizer/pull/493))

- ✔️ Tasks

  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))
  - bump MSRV to 1.93 and adopt new stdlib helpers ([#474](https://github.com/microsoft/oxidizer/pull/474))

## [0.5.7] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.3.4` of `layered`
  - Now requires `0.1.6` of `recoverable`
  - Now requires `0.7.4` of `thread_aware`
  - Now requires `0.7.4` of `thread_aware_macros`
  - Now requires `0.7.3` of `thread_aware_macros_impl`
  - Now requires `0.3.4` of `tick`

- ✔️ Tasks

  - bump MSRV to 1.93 and adopt new stdlib helpers ([#474](https://github.com/microsoft/oxidizer/pull/474))

## [0.5.6] - 2026-06-10

- 🔧 Maintenance

  - Now requires `0.3.3` of `layered`

## [0.5.5] - 2026-06-05

- 🔧 Maintenance

  - bump `recoverable` to 0.1.5

## [0.5.4] - 2026-06-04

- 🔧 Maintenance

  - bump `thread_aware` to 0.7.3 (includes derive macro updates via `thread_aware_macros_impl` 0.7.2)

## [0.5.3] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.3.2` of `layered`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))
  - introduce a new "routing" module ([#389](https://github.com/microsoft/oxidizer/pull/389))

- 🐛 Bug Fixes

  - ensure that `cargo test` passes on a clean checkout ([#441](https://github.com/microsoft/oxidizer/pull/441))

- ✔️ Tasks

  - Release all packages again to unbreak GitHub publishing (part N+1) ([#467](https://github.com/microsoft/oxidizer/pull/467))
  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))
  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))

- 🧩 Miscellaneous

  - Update tool versions ([#462](https://github.com/microsoft/oxidizer/pull/462))

## [0.5.2] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.1.4` of `recoverable`
  - Now requires `0.7.2` of `thread_aware`
  - Now requires `0.7.2` of `thread_aware_macros`
  - Now requires `0.7.1` of `thread_aware_macros_impl`
  - Now requires `0.3.2` of `tick`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))
  - introduce a new "routing" module ([#389](https://github.com/microsoft/oxidizer/pull/389))

- 🐛 Bug Fixes

  - ensure that `cargo test` passes on a clean checkout ([#441](https://github.com/microsoft/oxidizer/pull/441))

- ✔️ Tasks

  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))
  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))

- 🧩 Miscellaneous

  - Update tool versions ([#462](https://github.com/microsoft/oxidizer/pull/462))

## [0.5.1] - 2026-06-01

- 🔧 Maintenance

  - Now requires `0.3.1` of `layered`
  - Now requires `0.1.3` of `recoverable`
  - Now requires `0.7.1` of `thread_aware`
  - Now requires `0.7.1` of `thread_aware_macros`
  - Now requires `0.3.1` of `tick`

- ✨ Features

  - introduce a new "routing" module ([#389](https://github.com/microsoft/oxidizer/pull/389))

- 🐛 Bug Fixes

  - ensure that `cargo test` passes on a clean checkout ([#441](https://github.com/microsoft/oxidizer/pull/441))

- ✔️ Tasks

  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))

## [0.5.0] - 2026-05-14

- ⚠️ Breaking

  - update the `metrics` feature API to use OpenTelemetry 0.32 types ([#417](https://github.com/microsoft/oxidizer/pull/417))

- ✨ Features

  - Improve thread_aware APIs and anyspawn rt compat. ([#403](https://github.com/microsoft/oxidizer/pull/403))
  - support conversion from std::io::error::ErrorKind ([#370](https://github.com/microsoft/oxidizer/pull/370))

- ✔️ Tasks

  - upgrade opentelemetry crates to 0.32.0 ([#417](https://github.com/microsoft/oxidizer/pull/417))
  - run delta subset of examples on PR build ([#394](https://github.com/microsoft/oxidizer/pull/394))
  - release a new version of tick crate ([#387](https://github.com/microsoft/oxidizer/pull/387))

## [0.4.5] - 2026-04-22

- 🔧 Maintenance

  - bump `tick` to 0.2.2

## [0.4.4] - 2026-04-01

- ✨ Features

  - introduce chaos latency ([#345](https://github.com/microsoft/oxidizer/pull/345))

## [0.4.3] - 2026-03-24

- ✨ Features

  - introduce chaos injection middleware ([#335](https://github.com/microsoft/oxidizer/pull/335))

## [0.4.2] - 2026-03-10

- ✨ Features

  - add `RetryConfig::handle_unavailable` and `HedgingConfig::handle_unavailable`

## [0.4.1] - 2026-03-10

- ✨ Features

  - expose `seatbelt::Attempt` and obsolete `seatbelt::retry::Attempt` and `seatbelt::hedging::Attempt`

## [0.4.0] - 2026-03-06

- ⚠️ Breaking

  - no more default features ([#303](https://github.com/microsoft/oxidizer/pull/303))

- ✨ Features

  - introduce hedging resilience middleware ([#298](https://github.com/microsoft/oxidizer/pull/298))
  - introduce fallback middleware ([#294](https://github.com/microsoft/oxidizer/pull/294))
  - introduce config for each middleware ([#302](https://github.com/microsoft/oxidizer/pull/302))
  - improve telemetry ([#297](https://github.com/microsoft/oxidizer/pull/297))
  - improve documentation

## [0.3.1] - 2026-02-27

- ✨ Features

  - ResilienceContext is now ThreadAware

## [0.3.0] - 2026-02-17

- ✨ Features

  - switch to a new major version of `tick` crate
  - add tower-service compatibility to seatbelt ([#252](https://github.com/microsoft/oxidizer/pull/252))

## [0.2.0] - 2026-01-20

Initial release.

- ✨ Features

  - Timeout middleware for canceling long-running operations
  - Retry middleware with constant, linear, and exponential backoff strategies
  - Circuit breaker middleware with health-based failure detection and gradual recovery
  - OpenTelemetry metrics integration (`metrics` feature)
  - Structured logging via tracing (`logs` feature)
  - Shared `Context` for clock and telemetry configuration
