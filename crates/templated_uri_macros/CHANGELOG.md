# Changelog

## [0.8.0] - 2026-12-09

- Update exact dependency pin for `templated_uri_macros_impl` and align with the `templated_uri` version group at `0.8.0`.
- Update the local requirement for `templated_uri_macros_impl` from `=0.7.2` to `=0.8.0`.

## [0.7.2] - 2026-11-24

- Update the private URI macro shim and implementation requirement.
- Update the local requirement for `templated_uri_macros_impl` from `=0.7.1` to `=0.7.2`.

## [0.7.1] - 2026-11-02

- Use version 0.7.1 to match the Templated URI packages. Macro behavior does not change.
- Update the requirement for local package `templated_uri_macros_impl` from `=0.7.0` to `=0.7.1`.

## [0.7.0] - 2026-10-20

- Refresh published macro documentation and classify the macro crate as private API.
- Update local dependency requirements: templated_uri_macros_impl =0.6.0 -> 0.7.0.

## [0.6.0] - 2026-09-10

### Maintenance

- Now requires `0.6.0` of `templated_uri_macros_impl`

## [0.5.0] - 2026-08-27

- 🔧 Maintenance

  - Now requires `0.5.0` of `templated_uri_macros_impl`

## [0.4.0] - 2026-08-09

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))

- ⚠️ Breaking

  - establish a compatibility boundary for macros that generate code against `templated_uri` 0.4
  - Now requires `0.4.0` of `templated_uri_macros_impl`

## [0.3.0] - 2026-07-31

- ⚠️ Breaking

  - establish a compatibility boundary for macros that generate code against `templated_uri` 0.3

- 🔧 Maintenance

  - require `templated_uri_macros_impl` 0.3

## [0.2.7] - 2026-07-24

- 🔧 Maintenance

  - Now requires `0.2.7` of `templated_uri_macros_impl`

- ✨ Features

  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))

- 🏗️ Build System

  - adopt cargo-anvil check catalog (github backend) ([#534](https://github.com/microsoft/oxidizer/pull/534))

## [0.2.6] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.2.6` of `templated_uri_macros_impl`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))
  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.2.5] - 2026-06-24

- 🔧 Maintenance

  - Now requires `0.3.7` of `ohno`

- ✔️ Tasks

  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.2.4] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.3.6` of `ohno`
  - Now requires `0.3.4` of `ohno_macros`
  - Now requires `0.2.4` of `templated_uri_macros_impl`

## [0.2.3] - 2026-06-04

- 🔧 Maintenance

  - bump `ohno` to 0.3.5 (transitively updates `ohno_macros` to 0.3.3)

## [0.2.2] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.3.4` of `ohno`
  - Now requires `0.3.2` of `ohno_macros`
  - Now requires `0.2.2` of `templated_uri_macros_impl`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))

- ✔️ Tasks

  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))
  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))

## [0.2.1] - 2026-06-01

- 🔧 Maintenance

  - Now requires `0.3.3` of `ohno`
  - Now requires `0.3.1` of `ohno_macros`
  - Now requires `0.2.1` of `templated_uri_macros_impl`

- ✔️ Tasks

  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))

## [0.2.0] - 2026-05-11

- ⚠️ Breaking

  - API review and overall cleanup ([#391](https://github.com/microsoft/oxidizer/pull/391))

## [0.1.1] - 2026-04-17

- ✔️ Tasks

  - bump `ohno` dependency version

## [0.1.0] - 2026-03-18

- ✨ Features

  - Introduce the templated_uri crate family ([#265](https://github.com/microsoft/oxidizer/pull/265))
