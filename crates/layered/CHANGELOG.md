# Changelog

## [0.3.11] - 2026-12-02

- Use published `plurality` `^0.2.4` instead of local `^0.2.5`.
- Use published `plurality` `^0.2.4` instead of the local path-only dependency in development dependencies.

## [0.3.10] - 2026-11-24

- Update mutation-test configuration and the Plurality requirement.
- Update the local requirement for `plurality` from `^0.2.4` to `^0.2.5`.

## [0.3.9] - 2026-11-02

- Simplify public documentation and clarify the documentation for optional features. Service
  signatures, layer execution, and Tower behavior do not change.
- Update the requirement for local package `plurality` from `0.2.3` to `0.2.4`.
- Update the development requirement for `tokio` from `1.48.0` to `1.53.3`.

## [0.3.8] - 2026-10-20

- Refresh published documentation and inherited package metadata.
- Update local dependency requirements: plurality ^0.2.2 -> 0.2.3.

## [0.3.7] - 2026-09-10

### Bug Fixes

- silence newly-firing clippy lints from Rust 1.98 ([#700](https://github.com/microsoft/oxidizer/pull/700))
- declare optional dependencies as dev-dependencies ([#658](https://github.com/microsoft/oxidizer/pull/658))

## [0.3.6] - 2026-07-24

- ✨ Features

  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))
  - support type erasure of pooled handles to unsized types ([#585](https://github.com/microsoft/oxidizer/pull/585))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - upgrade alloc_tracker from 0.5.25 to 0.6.0 ([#513](https://github.com/microsoft/oxidizer/pull/513))
  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))

- 🏗️ Build System

  - adopt cargo-anvil check catalog (github backend) ([#534](https://github.com/microsoft/oxidizer/pull/534))

## [0.3.5] - 2026-06-26

- ✨ Features

  - enable and enforce unreachable_pub lint ([#493](https://github.com/microsoft/oxidizer/pull/493))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.3.3] - 2026-06-10

- ⚡ Performance

  - dynamic service does not allocate anymore ([#480](https://github.com/microsoft/oxidizer/pull/480))

## [0.3.2] - 2026-06-02

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))
  - improve ergonomics of BytesView::as_read() ([#272](https://github.com/microsoft/oxidizer/pull/272))

- ✔️ Tasks

  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - Improve our crate's repository property. ([#246](https://github.com/microsoft/oxidizer/pull/246))

## [0.3.1] - 2026-06-01

- ✨ Features

  - improve ergonomics of BytesView::as_read() ([#272](https://github.com/microsoft/oxidizer/pull/272))

- ✔️ Tasks

  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - Improve our crate's repository property. ([#246](https://github.com/microsoft/oxidizer/pull/246))

## [0.3.0] - 2026-01-22

- ✨ Features

  - rename Stack::build into Stack::into_service
  - documentation improvements

## [0.2.0] - 2026-01-21

- ✨ Features

  - add typed InterceptFuture for tower Service impl ([#207](https://github.com/microsoft/oxidizer/pull/207))

## [0.1.0] - 2026-01-12

- ✨ Features

  - introduce layered crate ([#189](https://github.com/microsoft/oxidizer/pull/189))
