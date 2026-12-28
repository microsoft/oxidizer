# Changelog

## [0.6.3] - 2026-12-09

- Update integration test naming and local dependency requirements.
- Update the local requirement for `cachet_tier` from `^0.6.2` to `^0.6.3`.
- Update the local requirement for `layered` from `^0.3.10` to `^0.3.11`.

## [0.6.2] - 2026-11-24

- Expand cache-service adapter and response-validation regression coverage.
- Update the local requirement for `cachet_tier` from `^0.6.1` to `^0.6.2`.
- Update the local requirement for `layered` from `^0.3.9` to `^0.3.10`.

## [0.6.1] - 2026-11-02

- Update cache-tier, service, and test dependencies. This release does not change the service
  cache's source code.
- Update the requirement for local package `cachet_tier` from `0.6.0` to `0.6.1`.
- Update the requirement for local package `layered` from `0.3.8` to `0.3.9`.
- Update the development requirement for `tokio` from `1.48.0` to `1.53.3`.

## [0.6.0] - 2026-10-20

- The public API exposes types from `recoverable`; upgrading to its incompatible release changes those public type identities.
- Update local dependency requirements: cachet_tier ^0.5.1 -> 0.6.0; layered ^0.3.7 -> 0.3.8.

## [0.5.1] - 2026-09-10

### Maintenance

- Now requires `0.5.1` of `cachet_tier`
- Now requires `0.3.7` of `layered`

## [0.5.0] - 2026-08-27

- ⚠️ Breaking

  - Now requires `0.5.0` of `cachet_tier`

## [0.3.0] - 2026-08-09

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))

- ⚠️ Breaking

  - Now requires `0.3.0` of `cachet_tier`

## [0.2.9] - 2026-07-24

- 🔧 Maintenance

  - Now requires `0.2.7` of `cachet_tier`
  - Now requires `0.3.6` of `layered`

- ✨ Features

  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))

- 🏗️ Build System

  - adopt cargo-anvil check catalog (github backend) ([#534](https://github.com/microsoft/oxidizer/pull/534))

## [0.2.8] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.2.6` of `cachet_tier`
  - Now requires `0.3.5` of `layered`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))
  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.2.7] - 2026-06-24

- 🔧 Maintenance

  - Now requires `0.3.7` of `ohno`

- ✔️ Tasks

  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.2.6] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.2.4` of `cachet_tier`
  - Now requires `0.3.4` of `layered`
  - Now requires `0.3.6` of `ohno`
  - Now requires `0.3.4` of `ohno_macros`
  - Now requires `0.1.6` of `recoverable`

## [0.2.5] - 2026-06-10

- 🔧 Maintenance

  - Now requires `0.3.3` of `layered`

## [0.2.4] - 2026-06-05

- 🔧 Maintenance

  - bump `cachet_tier` to 0.2.3 (transitively updates `recoverable` to 0.1.5)

## [0.2.3] - 2026-06-04

- 🔧 Maintenance

  - bump `ohno` to 0.3.5 (transitively updates `ohno_macros` to 0.3.3)

## [0.2.2] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.3.2` of `layered`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))
  - add configurable ttl on stampede protected cache, eviction telemetry ([#454](https://github.com/microsoft/oxidizer/pull/454))

- ✔️ Tasks

  - Release all packages again to unbreak GitHub publishing (part N+1) ([#467](https://github.com/microsoft/oxidizer/pull/467))
  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))

## [0.2.1] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.2.1` of `cachet_tier`
  - Now requires `0.3.4` of `ohno`
  - Now requires `0.3.2` of `ohno_macros`
  - Now requires `0.1.4` of `recoverable`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))
  - add configurable ttl on stampede protected cache, eviction telemetry ([#454](https://github.com/microsoft/oxidizer/pull/454))

- ✔️ Tasks

  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))

## [0.2.0] - 2026-06-01

- ⚠️ Breaking

  - Now requires `0.2.0` of `cachet_tier`
  - Now requires `0.3.1` of `layered`
  - Now requires `0.3.3` of `ohno`
  - Now requires `0.3.1` of `ohno_macros`
  - Now requires `0.1.3` of `recoverable`

- ✨ Features

  - add configurable ttl on stampede protected cache, eviction telemetry ([#454](https://github.com/microsoft/oxidizer/pull/454))

- ✔️ Tasks

  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))

## [0.1.0]

Initial release.
