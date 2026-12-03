# Changelog

## [0.5.6] - 2026-12-02

- Keep local macro dependencies exact-pinned while other workspace consumers use the published `ohno` package.
- Remove the compiler probe for compiler-output fixtures and correct feature-gated documentation examples without changing error behavior.
- Update the local requirement for `ohno_macros` from `=0.5.5` to `=0.5.6`.

## [0.5.5] - 2026-11-24

- Probe compiler coverage-attribute support for nested builds.
- Expand backtrace, formatting, and error-macro regression coverage.
- Update the local requirement for `ohno_macros` from `=0.5.4` to `=0.5.5`.

## [0.5.4] - 2026-11-02

- Update the published Tokio test requirement. Use version 0.5.4 for all Ohno packages. Error
  behavior does not change.
- Update the requirement for local package `ohno_macros` from `=0.5.3` to `=0.5.4`.
- Update the development requirement for `tokio` from `1.48.0` to `1.53.3`.

## [0.5.3] - 2026-10-20

- Refresh published documentation and runtime-analysis annotations without changing the supported API.
- Update local dependency requirements: ohno_macros =0.5.2 -> 0.5.3.

## [0.5.2] - 2026-09-10

### Compatibility

- Corrected generated lint attributes can expose `dead_code` warnings for fields
  read only by generated `Debug`. Consumers denying this lint may need a targeted
  allowance. Error constructors, formatting, and trait signatures are unchanged.

### Maintenance

- Now requires `0.5.2` of `ohno_macros`

### Bug Fixes

- correct the syntax context of a rewritten unit struct and the `#[automatically_derived]` placements ([#723](https://github.com/microsoft/oxidizer/pull/723))

### Documentation

- reconcile the design with the two-crate split ([#698](https://github.com/microsoft/oxidizer/pull/698))

## [0.5.0] - 2026-08-27

- 🔧 Maintenance

  - Now requires `0.5.0` of `ohno_macros`

- ⚠️ Breaking

  - document pub(crate) constructors, reject #[no_constructors] under #[ohno::error] ([#653](https://github.com/microsoft/oxidizer/pull/653))

- ✨ Features

  - rewrite the crate from requirements and design ([#656](https://github.com/microsoft/oxidizer/pull/656))

- 📚 Documentation

  - add an example replacing a thiserror error enum ([#691](https://github.com/microsoft/oxidizer/pull/691))
  - document how error text is rendered ([#685](https://github.com/microsoft/oxidizer/pull/685))

## [0.4.0] - 2026-08-09

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))

- ⚠️ Breaking

  - improve `#[display]` and `#[error]` diagnostics ([#634](https://github.com/microsoft/oxidizer/pull/634))
  - Now requires `0.4.0` of `ohno_macros`

## [0.3.9] - 2026-07-24

- ✨ Features

  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))

- 🏗️ Build System

  - adopt cargo-anvil check catalog (github backend) ([#534](https://github.com/microsoft/oxidizer/pull/534))

- 🔄 Continuous Integration

  - add cargo-machete for workspace-wide unused-dependency detection ([#578](https://github.com/microsoft/oxidizer/pull/578))

## [0.3.8] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.3.5` of `ohno_macros`

- ✨ Features

  - enable and enforce unreachable_pub lint ([#493](https://github.com/microsoft/oxidizer/pull/493))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))
  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.3.7] - 2026-06-24

- ✨ Features

  - enable and enforce unreachable_pub lint ([#493](https://github.com/microsoft/oxidizer/pull/493))

- ✔️ Tasks

  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.3.6] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.3.4` of `ohno_macros`

## [0.3.5] - 2026-06-04

- 🔧 Maintenance

  - bump `ohno_macros` to 0.3.3

## [0.3.4] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.3.2` of `ohno_macros`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))
  - Improve thread_aware APIs and anyspawn rt compat. ([#403](https://github.com/microsoft/oxidizer/pull/403))
  - fine grained error labels ([#382](https://github.com/microsoft/oxidizer/pull/382))

- ✔️ Tasks

  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))

- 🧩 Miscellaneous

  - Update tool versions ([#462](https://github.com/microsoft/oxidizer/pull/462))

## [0.3.3] - 2026-06-01

- 🔧 Maintenance

  - Now requires `0.3.1` of `ohno_macros`

- ✨ Features

  - Improve thread_aware APIs and anyspawn rt compat. ([#403](https://github.com/microsoft/oxidizer/pull/403))
  - fine grained error labels ([#382](https://github.com/microsoft/oxidizer/pull/382))

## [0.3.2] - 2026-04-15

- ✨ Features

  - introduce `ohno::ErrorLabel` ([#366](https://github.com/microsoft/oxidizer/pull/366))

## [0.3.1] - 2026-02-17

- 🐛 Bug Fixes

  - capture actual caller location instead of ohno internals ([#260](https://github.com/microsoft/oxidizer/pull/260))

## [0.3.0] - 2026-01-26

- ✨ Features

  - add AppError::downcast_ref and Into<StdError> ([#225](https://github.com/microsoft/oxidizer/pull/225))

## [0.2.1] - 2026-01-16

- ✨ Features

  - add AppError type for application level errors ([#192](https://github.com/microsoft/oxidizer/pull/192))

## [0.2.0] - 2025-12-01

- ⚠️ Breaking

  - rename TraceInfo into EnrichmentEntry ([#92](https://github.com/microsoft/oxidizer/pull/92))
  - rename ohno::error_trace into enrich_err ([#86](https://github.com/microsoft/oxidizer/pull/86))

- ✨ Features

  - make OhnoCore cloneable ([#79](https://github.com/microsoft/oxidizer/pull/79))

- 🧩 Miscellaneous

  - remove recursive dev dependency in ohno crate ([#69](https://github.com/microsoft/oxidizer/pull/69))
  - Enable unwrap_used and panic clippy lints ([#67](https://github.com/microsoft/oxidizer/pull/67))
  - Increase consistency of a few little things here and there ([#65](https://github.com/microsoft/oxidizer/pull/65))

## [0.1.0] - 2025-11-18

- ✨ Features

  - Introduce the ohno and ohno_macros crates ([#53](https://github.com/microsoft/oxidizer/pull/53))
