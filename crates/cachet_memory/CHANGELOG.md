# Changelog

## [0.11.0] - 2026-12-02

- Breaking: Enable instrumentation on Performables 0.6 and configure the matching Seismograph 0.7 recorder. The previous Performables 0.5 feature settings no longer enable cache ownership events.
- Document an equivalent builder-default mutation without changing cache behavior.
- Update the local requirement for `cachet_tier` from `^0.6.2` to `^0.6.3`.
- Use published `ohno` `^0.5.4` instead of local `^0.5.5`.
- Update the local requirement for `performables` from `^0.5.0` to `^0.6.0`.
- Use published `ohno` `^0.5.4` instead of the local path-only dependency in development dependencies.

## [0.10.0] - 2026-11-24

- Breaking: Remove the forwarding `seismograph` feature. Enable instrumentation directly on Performables 0.5 and configure the matching Seismograph 0.6 recorder.
- Keep conditional capacity and removal-listener behavior with deterministic regression coverage.
- Update the local requirement for `cachet_tier` from `^0.6.1` to `^0.6.2`.
- Update the local requirement for `ohno` from `^0.5.4` to `^0.5.5`.
- Update the local requirement for `performables` from `^0.4.0` to `^0.5.0`.
- Update the local requirement for `thread_aware` from `^0.12.2` to `^0.12.3`.

## [0.9.2] - 2026-11-06

- Update published local dependency requirements. No direct source change.
- Update the local `performables` requirement from `0.3.1` to `0.4.0`.

## [0.9.1] - 2026-11-02

- Update cache-tier, synchronization, and test dependencies. This release does not change the memory
  cache's source code.
- Update the requirement for local package `cachet_tier` from `0.6.0` to `0.6.1`.
- Update the requirement for local package `ohno` from `0.5.3` to `0.5.4`.
- Update the requirement for local package `performables` from `0.3.0` to `0.3.1`.
- Update the requirement for local package `thread_aware` from `0.12.1` to `0.12.2`.
- Update the development requirement for `tokio` from `1.48.0` to `1.53.3`.

## [0.9.0] - 2026-10-20

- The public API exposes types from `recoverable`; upgrading to its incompatible release changes those public type identities.
- Update local dependency requirements: cachet_tier ^0.5.1 -> 0.6.0; ohno ^0.5.2 -> 0.5.3; performables ^0.2.0 -> 0.3.0; thread_aware ^0.12.0 -> 0.12.1.

## [0.8.1] - 2026-10-05

- 🔧 Maintenance

  - Now requires `0.2.0` of `performables`

- ⚡ Performance

  - consolidate v1 and Seismograph improvements ([#764](https://github.com/microsoft/oxidizer/pull/764))

- 🔄 Continuous Integration

  - complete cargo-anvil adoption ([#759](https://github.com/microsoft/oxidizer/pull/759))

## [0.8.0] - 2026-09-10

### Maintenance

- Now requires `0.5.1` of `cachet_tier`
- Now requires `0.5.2` of `ohno`
- Now requires `0.12.0` of `thread_aware`

### Breaking

- adopt thread_aware_core across workspace ([#721](https://github.com/microsoft/oxidizer/pull/721))

## [0.7.0] - 2026-08-27

- ⚠️ Breaking

  - Now requires `0.5.0` of `cachet_tier`
  - Now requires `0.5.0` of `ohno`
  - Now requires `0.11.0` of `thread_aware`

## [0.6.0] - 2026-08-09

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))

- ⚠️ Breaking

  - Now requires `0.3.0` of `cachet_tier`
  - Now requires `0.4.0` of `ohno`
  - Now requires `0.9.0` of `thread_aware`

## [0.5.1] - 2026-07-24

- 🔧 Maintenance

  - Now requires `0.2.7` of `cachet_tier`
  - Now requires `0.3.9` of `ohno`

- ✨ Features

  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))

## [0.5.0] - 2026-07-15

- ⚠️ Breaking

  - surface evicted key and value to on_eviction listeners ([#552](https://github.com/microsoft/oxidizer/pull/552))

## [0.4.0] - 2026-07-07

- ⚠️ Breaking

  - Now requires `0.8.0` of `thread_aware`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))
  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))
  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

- 🔄 Continuous Integration

  - run cargo udeps with and without --all-targets; remove unused dev-dependencies ([#527](https://github.com/microsoft/oxidizer/pull/527))

## [0.3.7] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.2.6` of `cachet_tier`
  - Now requires `0.3.8` of `ohno`
  - Now requires `0.7.5` of `thread_aware`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))
  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.3.6] - 2026-06-24

- 🔧 Maintenance

  - Now requires `0.3.7` of `ohno`

- ✔️ Tasks

  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.3.5] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.2.4` of `cachet_tier`
  - Now requires `0.3.6` of `ohno`
  - Now requires `0.3.4` of `ohno_macros`
  - Now requires `0.1.6` of `recoverable`
  - Now requires `0.7.4` of `thread_aware`
  - Now requires `0.7.4` of `thread_aware_macros`
  - Now requires `0.7.3` of `thread_aware_macros_impl`

## [0.3.4] - 2026-06-05

- 🔧 Maintenance

  - bump `cachet_tier` to 0.2.3 (transitively updates `recoverable` to 0.1.5)

## [0.3.3] - 2026-06-04

- 🔧 Maintenance

  - bump `ohno` to 0.3.5 (transitively updates `ohno_macros` to 0.3.3)

## [0.3.2] - 2026-06-04

- 🔧 Maintenance

  - bump `thread_aware` to 0.7.3 (includes derive macro updates via `thread_aware_macros_impl` 0.7.2)

## [0.3.1] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.2.1` of `cachet_tier`
  - Now requires `0.3.4` of `ohno`
  - Now requires `0.3.2` of `ohno_macros`
  - Now requires `0.1.4` of `recoverable`
  - Now requires `0.7.2` of `thread_aware`
  - Now requires `0.7.2` of `thread_aware_macros`
  - Now requires `0.7.1` of `thread_aware_macros_impl`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))

- ✔️ Tasks

  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))

- 🧩 Miscellaneous

  - Update tool versions ([#462](https://github.com/microsoft/oxidizer/pull/462))

## [0.3.0] - 2026-06-01

- ⚠️ Breaking

  - Now requires `0.2.0` of `cachet_tier`
  - Now requires `0.3.3` of `ohno`
  - Now requires `0.3.1` of `ohno_macros`
  - Now requires `0.1.3` of `recoverable`
  - Now requires `0.7.1` of `thread_aware`
  - Now requires `0.7.1` of `thread_aware_macros`

- ✨ Features

  - add configurable ttl on stampede protected cache, eviction telemetry ([#454](https://github.com/microsoft/oxidizer/pull/454))

- ✔️ Tasks

  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))

## [0.2.1] - 2026-05-19

- ✨ Features

  - Add `InMemoryCacheBuilder::on_eviction` for observing entry removals, along with the new public [`RemovalCause`] enum.
  - Add `InMemoryCacheBuilder::with_eviction_telemetry` as a marker for the `cachet` host crate to install built-in eviction telemetry via `CacheBuilder::memory_with`.

## [0.2.0] - 2026-05-19

- ✔️ Tasks

  - release HTTP and bytesbuf dependents
  - release thread-aware-dependent crates

## [0.1.1] - 2026-05-18

- ✨ Features

  - Improve thread_aware APIs and anyspawn rt compat. ([#403](https://github.com/microsoft/oxidizer/pull/403))
  - Add LRU eviction policy for in memory cache ([#369](https://github.com/microsoft/oxidizer/pull/369))

## [0.1.0] - 2026-05-18

Initial release.
