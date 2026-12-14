# Changelog

## [0.11.0] - 2026-12-09

- Breaking: Public APIs expose types from `performables`, which moves to `0.6.0`.
- Update test coverage and inherited `futures-util` dependency requirement.
- Update the local requirement for `performables` from `^0.5.0` to `^0.6.0`.
- Update the local requirement for `thread_aware` from `^0.12.3` to `^0.12.4`.

## [0.10.0] - 2026-11-24

- Breaking: Use Performables 0.5 strategy types in the public merger API. Remove the forwarding `seismograph` feature.
- Make merger cancellation and follower regression tests deterministic.
- Update shared synchronization requirements.
- Update the local requirement for `performables` from `^0.4.0` to `^0.5.0`.
- Update the local requirement for `thread_aware` from `^0.12.2` to `^0.12.3`.

## [0.9.0] - 2026-11-06

- Update published local dependency requirements. No direct source change.
- Breaking: Public APIs expose types from packages with incompatible releases:
  `performables`.
- Update the local `performables` requirement from `0.3.1` to `0.4.0`.

## [0.8.1] - 2026-11-02

- Update synchronization and published Tokio test requirements. The behavior that combines
  concurrent requests does not change.
- Update the requirement for local package `performables` from `0.3.0` to `0.3.1`.
- Update the requirement for local package `thread_aware` from `0.12.1` to `0.12.2`.
- Update the development requirement for `tokio` from `1.48.0` to `1.53.3`.

## [0.8.0] - 2026-10-20

- The public API exposes types from `performables`; upgrading to its incompatible release changes those public type identities.
- Update local dependency requirements: performables ^0.2.0 -> 0.3.0; thread_aware ^0.12.0 -> 0.12.1.

## [0.7.0] - 2026-10-05

- ⚠️ Breaking

  - Now requires `0.2.0` of `performables`

- ⚡ Performance

  - consolidate v1 and Seismograph improvements ([#764](https://github.com/microsoft/oxidizer/pull/764))

- 🔄 Continuous Integration

  - complete cargo-anvil adoption ([#759](https://github.com/microsoft/oxidizer/pull/759))

## [0.6.0] - 2026-09-10

### Breaking

- adopt thread_aware_core across workspace ([#721](https://github.com/microsoft/oxidizer/pull/721))
- Now requires `0.12.0` of `thread_aware`

## [0.5.0] - 2026-08-27

- ⚠️ Breaking

  - partition relocation storage per affinity ([#681](https://github.com/microsoft/oxidizer/pull/681))
  - Now requires `0.11.0` of `thread_aware`

## [0.4.0] - 2026-08-09

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))

- ⚠️ Breaking

  - Now requires `0.9.0` of `thread_aware`

## [0.3.0] - 2026-07-07

- ⚠️ Breaking

  - Now requires `0.8.0` of `thread_aware`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))
  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

- 🔄 Continuous Integration

  - run cargo udeps with and without --all-targets; remove unused dev-dependencies ([#527](https://github.com/microsoft/oxidizer/pull/527))

## [0.2.5] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.7.5` of `thread_aware`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.2.4] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.7.4` of `thread_aware`
  - Now requires `0.7.4` of `thread_aware_macros`
  - Now requires `0.7.3` of `thread_aware_macros_impl`

## [0.2.3] - 2026-06-04

- 🔧 Maintenance

  - bump `thread_aware` to 0.7.3 (includes derive macro updates via `thread_aware_macros_impl` 0.7.2)

## [0.2.2] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.7.2` of `thread_aware`
  - Now requires `0.7.2` of `thread_aware_macros`
  - Now requires `0.7.1` of `thread_aware_macros_impl`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))

- ✔️ Tasks

  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))

- 🧩 Miscellaneous

  - Update tool versions ([#462](https://github.com/microsoft/oxidizer/pull/462))

## [0.2.1] - 2026-06-01

- 🔧 Maintenance

  - Now requires `0.7.1` of `thread_aware`
  - Now requires `0.7.1` of `thread_aware_macros`

## [0.2.0] - 2026-05-18

- ⚠️ Breaking

  - update task coalescing thread-awareness APIs to `thread_aware` 0.7

## [0.1.0] - 2025-12-10

- 🧩 Miscellaneous

  - Initial commit of uniflight
