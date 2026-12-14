# Changelog

## [0.13.0] - 2026-12-09

- Breaking: Public APIs expose types from `fetch`, `bytesbuf`, `http_extensions`, `http_telemetry`, `seismograph`, and `templated_uri`, which release incompatible versions.
- Update test configuration and inherited workspace dependency requirements.
- Update the local requirement for `bytesbuf` from `^0.15.0` to `^0.16.0`.
- Update the local requirement for `fetch` from `^0.22.0` to `^0.23.0`.
- Update the local requirement for `layered` from `^0.3.10` to `^0.3.11`.

## [0.12.0] - 2026-11-24

- Breaking: Update Azure HTTP adapters for the new Fetch and body contracts.
- Update the local requirement for `bytesbuf` from `^0.14.0` to `^0.15.0`.
- Update the local requirement for `fetch` from `^0.21.0` to `^0.22.0`.
- Update the local requirement for `layered` from `^0.3.9` to `^0.3.10`.

## [0.11.0] - 2026-11-06

- Simplify documentation for the Azure SDK transport backed by Fetch.
- Breaking: Public APIs expose types from packages with incompatible releases:
  `bytesbuf`, `fetch`, `http_extensions`, `seatbelt_http`, `seismograph`, `seismograph_io`.
- Update the local `bytesbuf` requirement from `0.13.0` to `0.14.0`.
- Update the local `fetch` requirement from `0.20.0` to `0.21.0`.

## [0.10.0] - 2026-11-02

- Update the Azure client integration to use Fetch 0.20.0 and Bytesbuf 0.13.0. This release does not
  change the transport implementation.
- Update the requirement for local package `bytesbuf` from `0.12.0` to `0.13.0`.
- Update the requirement for local package `fetch` from `0.19.0` to `0.20.0`.
- Update the requirement for local package `layered` from `0.3.8` to `0.3.9`.
- Update the development requirement for `tokio` from `1.48.0` to `1.53.3`.

## [0.9.0] - 2026-10-20

- The public API exposes types from `bytesbuf`; upgrading to its incompatible release changes those public type identities.
- Update local dependency requirements: bytesbuf ^0.11.0 -> 0.12.0; fetch ^0.18.0 -> 0.19.0; layered ^0.3.7 -> 0.3.8.

## [0.8.0] - 2026-10-05

- ⚠️ Breaking

  - Now requires `0.11.0` of `bytesbuf`
  - Now requires `0.18.0` of `fetch`

## [0.7.1] - 2026-09-16

- 🔧 Maintenance

  - Now requires `0.17.1` of `fetch`

## [0.7.0] - 2026-09-10

### Breaking

- Now requires `0.10.0` of `bytesbuf`
- Now requires `0.17.0` of `fetch`
- Now requires `0.3.7` of `layered`

## [0.6.1] - 2026-08-28

- 🔧 Maintenance

  - Now requires `0.16.1` of `fetch`

- ✔️ Tasks

  - cascade thread_aware 0.10.0 through published dependents ([#694](https://github.com/microsoft/oxidizer/pull/694))

## [0.6.0] - 2026-08-27

- ⚠️ Breaking

  - Now requires `0.9.0` of `bytesbuf`
  - Now requires `0.16.0` of `fetch`

## [0.5.0] - 2026-08-09

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))

- ⚠️ Breaking

  - Now requires `0.8.0` of `bytesbuf`
  - Now requires `0.15.0` of `fetch`

## [0.4.0] - 2026-07-24

- 🔧 Maintenance

  - Now requires `0.7.0` of `bytesbuf`
  - Now requires `0.14.0` of `fetch`
  - Now requires `0.3.6` of `layered`

- ✨ Features

  - release bytesbuf v0.7.0 and 23 additional packages
  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))

- 📚 Documentation

  - fix changelog missing release dates and garbled ellipsis ([#576](https://github.com/microsoft/oxidizer/pull/576))

- 🏗️ Build System

  - adopt cargo-anvil check catalog (github backend) ([#534](https://github.com/microsoft/oxidizer/pull/534))

## [0.3.0] - 2026-07-07

- ⚠️ Breaking

  - Now requires `0.6.0` of `bytesbuf`
  - Now requires `0.13.0` of `fetch`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release a new version of tick crate (and dependents) ([#542](https://github.com/microsoft/oxidizer/pull/542))
  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))
  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))

## [0.2.2] - 2026-07-01

- 🔧 Maintenance

  - Now requires `0.3.6` of `tick`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))
  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))

## [0.2.1] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.5.6` of `bytesbuf`
  - Now requires `0.12.1` of `fetch`
  - Now requires `0.3.5` of `layered`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))

## [0.2.0] - 2026-06-24

- ⚠️ Breaking

  - Now requires `0.12.0` of `fetch`
  - Now requires `0.3.7` of `ohno`
  - Now requires `0.5.8` of `seatbelt`

## [0.1.1] - 2026-06-18

- 🔧 Maintenance

  - Now requires `0.5.5` of `bytesbuf`
  - Now requires `0.11.2` of `fetch`

## [0.1.0] - 2026-06-18

- ✨ Features

  - introduce `fetch_azure`, adapting a `fetch::HttpClient` into an Azure SDK
    HTTP transport: `HttpClient` implements `azure_core::http::HttpClient`
    on top of a `fetch::HttpClient`.
