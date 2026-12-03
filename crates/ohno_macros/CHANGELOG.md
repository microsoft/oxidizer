# Changelog

## [0.5.6] - 2026-12-02

- Replace compiler-rendered diagnostic fixtures with direct output tests without changing accepted invocations or generated errors.
- Update the local requirement for `ohno_macros_impl` from `=0.5.5` to `=0.5.6`.

## [0.5.5] - 2026-11-24

- Update the private error macro shim and mutation-testing guidance.
- Update the local requirement for `ohno_macros_impl` from `=0.5.4` to `=0.5.5`.

## [0.5.4] - 2026-11-02

- Use version 0.5.4 to match the Ohno packages. Macro behavior does not change.
- Update the requirement for local package `ohno_macros_impl` from `=0.5.3` to `=0.5.4`.

## [0.5.3] - 2026-10-20

- Refresh published macro documentation and classify the macro crate as private API.
- Update local dependency requirements: ohno_macros_impl =0.5.2 -> 0.5.3.

## [0.5.2] - 2026-09-10

### Maintenance

- Now requires `0.5.2` of `ohno_macros_impl`

### Bug Fixes

- correct the syntax context of a rewritten unit struct and the `#[automatically_derived]` placements ([#723](https://github.com/microsoft/oxidizer/pull/723))

### Documentation

- reconcile the design with the two-crate split ([#698](https://github.com/microsoft/oxidizer/pull/698))

## [0.5.0] - 2026-08-27

- 🔧 Maintenance

  - Now requires `0.5.1` of `ohno_macros_impl`

- ⚠️ Breaking

  - document pub(crate) constructors, reject #[no_constructors] under #[ohno::error] ([#653](https://github.com/microsoft/oxidizer/pull/653))

- ✨ Features

  - rewrite the crate from requirements and design ([#656](https://github.com/microsoft/oxidizer/pull/656))

- 🐛 Bug Fixes

  - declare dependency features where the API is used ([#659](https://github.com/microsoft/oxidizer/pull/659))

- ♻️ Code Refactoring

  - split the implementation into ohno_macros_impl ([#683](https://github.com/microsoft/oxidizer/pull/683))

## [0.4.0] - 2026-08-09

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))

- ⚠️ Breaking

  - improve `#[display]` and `#[error]` diagnostics ([#634](https://github.com/microsoft/oxidizer/pull/634))

- 🏗️ Build System

  - adopt cargo-anvil check catalog (github backend) ([#534](https://github.com/microsoft/oxidizer/pull/534))

## [0.3.5] - 2026-06-26

- ✨ Features

  - enable and enforce unreachable_pub lint ([#493](https://github.com/microsoft/oxidizer/pull/493))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.3.3] - 2026-06-05

- ✔️ Tasks

  - Technical release

## [0.3.2] - 2026-06-02

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))
  - improve ergonomics of BytesView::as_read() ([#272](https://github.com/microsoft/oxidizer/pull/272))

- 🐛 Bug Fixes

  - remove redundant `}}` arm in parse_display_template ([#395](https://github.com/microsoft/oxidizer/pull/395))
  - address some correctness and usability findings ([#278](https://github.com/microsoft/oxidizer/pull/278))

- ✔️ Tasks

  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))
  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - Improve our crate's repository property. ([#246](https://github.com/microsoft/oxidizer/pull/246))

## [0.3.1] - 2026-06-01

- ✨ Features

  - improve ergonomics of BytesView::as_read() ([#272](https://github.com/microsoft/oxidizer/pull/272))

- 🐛 Bug Fixes

  - remove redundant `}}` arm in parse_display_template ([#395](https://github.com/microsoft/oxidizer/pull/395))
  - address some correctness and usability findings ([#278](https://github.com/microsoft/oxidizer/pull/278))

- ✔️ Tasks

  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - Improve our crate's repository property. ([#246](https://github.com/microsoft/oxidizer/pull/246))

## [0.3.0] - 2026-01-26

- ✨ Features

  - add AppError::downcast_ref and Into<StdError> ([#225](https://github.com/microsoft/oxidizer/pull/225))

## [0.2.0] - 2025-12-01

- ⚠️ Breaking

  - rename TraceInfo into EnrichmentEntry ([#92](https://github.com/microsoft/oxidizer/pull/92))
  - rename ohno::error_trace into enrich_err ([#86](https://github.com/microsoft/oxidizer/pull/86))

- 🧩 Miscellaneous

  - Enable unwrap_used and panic clippy lints ([#67](https://github.com/microsoft/oxidizer/pull/67))
  - Increase consistency of a few little things here and there ([#65](https://github.com/microsoft/oxidizer/pull/65))

## [0.1.0] - 2025-11-18

- ✨ Features

  - Introduce the ohno and ohno_macros crates ([#53](https://github.com/microsoft/oxidizer/pull/53))
