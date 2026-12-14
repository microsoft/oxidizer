# Changelog

## [0.12.4] - 2026-12-09

- Update inherited `syn` requirement and align with the `thread_aware` version group at `0.12.4`.
- Update the local requirement for `thread_aware_macros_impl` from `=0.12.3` to `=0.12.4`.

## [0.12.3] - 2026-11-24

- Update the private relocation derive shim and implementation requirement.
- Update the local requirement for `thread_aware_macros_impl` from `=0.12.2` to `=0.12.3`.

## [0.12.2] - 2026-11-02

- Use version 0.12.2 to match the Thread Aware packages. Derive macro behavior does not change.
- Update the requirement for local package `thread_aware_macros_impl` from `=0.12.1` to `=0.12.2`.

## [0.12.1] - 2026-10-20

- Refresh published macro documentation and classify the macro crate as private API.
- Update local dependency requirements: thread_aware_macros_impl =0.12.0 -> 0.12.1.

## [0.12.0] - 2026-09-10

### Maintenance

- Now requires `0.12.0` of `thread_aware_macros_impl`

## [0.11.0] - 2026-08-27

- 🔧 Maintenance

  - Now requires `0.11.0` of `thread_aware_macros_impl`

- ⚠️ Breaking

  - establish the compatibility boundary for macros that derive `thread_aware` 0.11

## [0.7.5] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.7.4` of `thread_aware_macros_impl`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.7.4] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.7.3` of `thread_aware_macros_impl`

## [0.7.3] - 2026-06-04

- 🔧 Maintenance

  - bump `thread_aware_macros_impl` to 0.7.2

## [0.7.2] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.7.1` of `thread_aware_macros_impl`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))

- ✔️ Tasks

  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))
  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))

## [0.7.1] - 2026-06-01

- ✔️ Tasks

  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))

## [0.6.1] - 2026-01-20

- 🧩 Miscellaneous

  - Version bump to match thread_aware crate

## [0.5.0] - 2025-12-11

- ✔️ Tasks

  - Improve documentation and clean up thread_aware crate root. ([#119](https://github.com/microsoft/oxidizer/pull/119))
  - Enable the missing_docs compiler lint. ([#102](https://github.com/microsoft/oxidizer/pull/102))

- 🔄 Continuous Integration

  - Add license check for dependencies ([#105](https://github.com/microsoft/oxidizer/pull/105))

- 🧩 Miscellaneous

  - Enable the allow_attribute lint and fix warnings. ([#111](https://github.com/microsoft/oxidizer/pull/111))

## [0.4.0] - 2025-12-03

- 🧩 Miscellaneous

  - thread_aware 0.4.0 release ([#97](https://github.com/microsoft/oxidizer/pull/97))

## [0.3.0] - 2025-11-27

- 📚 Documentation

  - A few doc-related fixes ([#80](https://github.com/microsoft/oxidizer/pull/80))

## [0.2.0] - 2025-11-26

- ✨ Features

  - Introduce the thread_aware crate ([#72](https://github.com/microsoft/oxidizer/pull/72))

- 🐛 Bug Fixes

  - Fix thread_aware cyclic dependency ([#75](https://github.com/microsoft/oxidizer/pull/75))
