# Changelog

## [0.9.0] - 2026-12-02

- Breaking: Use Observed 0.32 types with the public API.
- Breaking: Update crates that exchange types from `anyspawn` together. This release uses incompatible dependency versions.
- Update the local requirement for `anyspawn` from `^0.12.0` to `^0.13.0`.
- Update the local requirement for `tick` from `^0.10.0` to `^0.10.1`.

## [0.8.0] - 2026-11-24

- Breaking: Update Azure task adapters to the new Anyspawn runtime and event contracts.
- Update the local requirement for `anyspawn` from `^0.11.0` to `^0.12.0`.
- Update the local requirement for `tick` from `^0.9.1` to `^0.10.0`.

## [0.7.0] - 2026-11-06

- Return task panic and cancellation as a boxed Anyspawn `JoinError` instead of restarting
  the panic in the joining task. Convert shutdown rejection to an I/O error.
- Breaking: Public APIs expose types from packages with incompatible releases:
  `anyspawn`.
- Update the local `anyspawn` requirement from `0.10.0` to `0.11.0`.
- Update the local `tick` requirement from `0.9.0` to `0.9.1`.

## [0.6.0] - 2026-11-02

- Update the Azure integration to use the new Anyspawn and tick versions. This release does not
  change the package's source code.
- Update the requirement for local package `anyspawn` from `0.9.2` to `0.10.0`.
- Update the requirement for local package `tick` from `0.8.0` to `0.9.0`.
- Update the development requirement for `tokio` from `1.48.0` to `1.53.3`.

## [0.5.0] - 2026-10-20

- The public API exposes types from `tick`; upgrading to its incompatible release changes those public type identities.
- Update local dependency requirements: anyspawn ^0.9.1 -> 0.9.2; tick ^0.7.1 -> 0.8.0.

## [0.4.1] - 2026-10-05

- 🔧 Maintenance

  - Now requires `0.9.1` of `anyspawn`
  - Now requires `0.7.1` of `tick`

- 🔄 Continuous Integration

  - complete cargo-anvil adoption ([#759](https://github.com/microsoft/oxidizer/pull/759))

## [0.4.0] - 2026-09-10

### Breaking

- Now requires `0.9.0` of `anyspawn`
- Now requires `0.7.0` of `tick`

## [0.3.0] - 2026-08-27

- ⚠️ Breaking

  - Now requires `0.8.0` of `anyspawn`
  - Now requires `0.6.0` of `tick`

- 🐛 Bug Fixes

  - declare optional dependencies as dev-dependencies ([#658](https://github.com/microsoft/oxidizer/pull/658))

## [0.2.0] - 2026-08-09

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))

- ⚠️ Breaking

  - Now requires `0.7.0` of `anyspawn`
  - Now requires `0.5.0` of `tick`

## [0.1.3] - 2026-07-07

- 🔧 Maintenance

  - Now requires `0.6.0` of `anyspawn`
  - Now requires `0.4.0` of `tick`

- ✨ Features

  - adapt fetch HttpClient to Azure's HttpClient ([#494](https://github.com/microsoft/oxidizer/pull/494))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release a new version of tick crate (and dependents) ([#542](https://github.com/microsoft/oxidizer/pull/542))
  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))

## [0.1.2] - 2026-07-01

- 🔧 Maintenance

  - Now requires `0.3.6` of `tick`

- ✨ Features

  - adapt fetch HttpClient to Azure's HttpClient ([#494](https://github.com/microsoft/oxidizer/pull/494))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))

## [0.1.1] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.5.5` of `anyspawn`
  - Now requires `0.3.5` of `tick`

- ✨ Features

  - adapt fetch HttpClient to Azure's HttpClient ([#494](https://github.com/microsoft/oxidizer/pull/494))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

## [0.1.0]

- ✨ Features

  - introduce `anyspawn_azure`, adapting Oxidizer primitives to Azure SDK
    runtime abstractions:
    - `Runtime` implements `azure_core::async_runtime::AsyncRuntime` on top
      of an `anyspawn::Spawner` (spawning) and a `tick::Clock` (sleeping).
    - with the optional `azure-identity` feature, `Runtime` also implements
      `azure_identity::Executor`, running credential commands on the
      `anyspawn::Spawner`.
