# Changelog

## [0.5.3] - 2026-12-02

- Make native-TLS connector option tests portable through call recording. Production option forwarding remains unchanged.
- Use published `ohno` `^0.5.4` instead of local `^0.5.5`.

## [0.5.2] - 2026-11-24

- Clarify TLS defaults, backend selection, and setup errors.
- Expand identity and native-TLS configuration regression coverage.
- Update the local requirement for `ohno` from `^0.5.4` to `^0.5.5`.

## [0.5.1] - 2026-11-02

- Update error and test dependencies. This release does not change the TLS source code.
- Update the requirement for local package `ohno` from `0.5.3` to `0.5.4`.
- Update the development requirement for `rstest` from `0.27.0` to `0.28.0`.

## [0.5.0] - 2026-10-20

- Add native-TLS endpoint-to-server-name mappings and replace the `TlsBackend::NativeTls` payload with `NativeTlsBackend`.
- Update local dependency requirements: ohno ^0.5.2 -> 0.5.3.

## [0.4.1] - 2026-09-10

### Maintenance

- Now requires `0.5.2` of `ohno`

## [0.4.0] - 2026-08-27

- ⚠️ Breaking

  - Now requires `0.5.0` of `ohno`

## [0.3.0] - 2026-08-09

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))

- ⚠️ Breaking

  - Now requires `0.4.0` of `ohno`

## [0.2.6] - 2026-07-24

- 🔧 Maintenance

  - Now requires `0.3.9` of `ohno`

- ✨ Features

  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))

- 🏗️ Build System

  - adopt cargo-anvil check catalog (github backend) ([#534](https://github.com/microsoft/oxidizer/pull/534))

## [0.2.5] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.3.8` of `ohno`

- ✨ Features

  - enable and enforce unreachable_pub lint ([#493](https://github.com/microsoft/oxidizer/pull/493))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))
  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.2.4] - 2026-06-24

- 🔧 Maintenance

  - Now requires `0.3.7` of `ohno`

- ✨ Features

  - enable and enforce unreachable_pub lint ([#493](https://github.com/microsoft/oxidizer/pull/493))

- ✔️ Tasks

  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.2.3] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.3.6` of `ohno`
  - Now requires `0.3.4` of `ohno_macros`

## [0.2.2] - 2026-06-04

- 🔧 Maintenance

  - bump `ohno` to 0.3.5 (transitively updates `ohno_macros` to 0.3.3)

## [0.2.1] - 2026-06-04

- 🧩 Miscellaneous

  - maintenance version bump

## [0.2.0] - 2026-06-02

- ✨ Features

  - release new `fetch_tls` crate
