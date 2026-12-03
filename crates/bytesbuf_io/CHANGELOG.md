# Changelog

## [0.16.0] - 2026-12-02

- Use shared memory providers in reader and stream regression tests without changing production I/O behavior.
- Breaking: Update crates that exchange types from `bytesbuf` together. This release uses incompatible dependency versions.
- Extend `Null` reader tests for reads, end of input, pending operations, and errors without changing reader behavior.
- Update the local requirement for `bytesbuf` from `^0.15.0` to `^0.16.0`.
- Use published `ohno` `^0.5.4` instead of local `^0.5.5`.

## [0.15.0] - 2026-11-24

- Breaking: Update buffer I/O to the new BytesBuf contracts.
- Keep active reader storage stable and avoid formatting it during an active read.
- Update the local requirement for `bytesbuf` from `^0.14.0` to `^0.15.0`.
- Update the local requirement for `ohno` from `^0.5.4` to `^0.5.5`.

## [0.14.0] - 2026-11-06

- Accept convertible memory providers in the public `FakeRead`, `FakeWrite`, `Null`,
  and `Pending` test builders. Callers can pass `GlobalPool` directly.
- Breaking: Public APIs expose types from packages with incompatible releases:
  `bytesbuf`, `seismograph`, `seismograph_io`.
- Update the local `bytesbuf` requirement from `0.13.0` to `0.14.0`.

## [0.13.0] - 2026-11-02

- Update the I/O adapters to use Bytesbuf 0.13.0 and the Seismograph 0.4.0 packages. This release
  does not change the package's source code.
- Update the requirement for local package `bytesbuf` from `0.12.0` to `0.13.0`.
- Update the requirement for local package `ohno` from `0.5.3` to `0.5.4`.

## [0.12.0] - 2026-10-20

- Update exposed Bytesbuf identities for Bytesbuf 0.12 and use the published future polling assertion helper in test utilities.
- Update local dependency requirements: bytesbuf ^0.11.0 -> 0.12.0; ohno ^0.5.2 -> 0.5.3.

## [0.11.0] - 2026-10-05

- ⚠️ Breaking

  - Now requires `0.11.0` of `bytesbuf`

- 🔄 Continuous Integration

  - complete cargo-anvil adoption ([#759](https://github.com/microsoft/oxidizer/pull/759))

## [0.10.0] - 2026-09-10

### Breaking

- Now requires `0.10.0` of `bytesbuf`
- Now requires `0.5.2` of `ohno`

### Documentation

- Correct the `bytesbuf` documentation link to use `docs.rs`.

## [0.9.0] - 2026-08-27

- ⚠️ Breaking

  - Now requires `0.9.0` of `bytesbuf`
  - Now requires `0.5.0` of `ohno`

- ✨ Features

  - add manual future-polling test helpers ([#655](https://github.com/microsoft/oxidizer/pull/655))

- 🐛 Bug Fixes

  - declare optional dependencies as dev-dependencies ([#658](https://github.com/microsoft/oxidizer/pull/658))
  - declare dependency features where the API is used ([#659](https://github.com/microsoft/oxidizer/pull/659))

## [0.8.0] - 2026-08-09

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))

- ⚠️ Breaking

  - Now requires `0.8.0` of `bytesbuf`
  - Now requires `0.4.0` of `ohno`

## [0.7.0] - 2026-07-24

- 🔧 Maintenance

  - Now requires `0.7.0` of `bytesbuf`
  - Now requires `0.3.9` of `ohno`

- ✨ Features

  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))
  - support type erasure of pooled handles to unsized types ([#585](https://github.com/microsoft/oxidizer/pull/585))

- 🐛 Bug Fixes

  - make ReadAsFuturesStream Send ([#592](https://github.com/microsoft/oxidizer/pull/592))

- 🏗️ Build System

  - adopt cargo-anvil check catalog (github backend) ([#534](https://github.com/microsoft/oxidizer/pull/534))

## [0.6.0] - 2026-07-07

- ⚠️ Breaking

  - Now requires `0.6.0` of `bytesbuf`
  - make MemoryShared thread-aware ([#539](https://github.com/microsoft/oxidizer/pull/539))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))
  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))

## [0.5.8] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.5.6` of `bytesbuf`
  - Now requires `0.3.8` of `ohno`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))

## [0.5.7] - 2026-06-24

- 🔧 Maintenance

  - Now requires `0.3.7` of `ohno`

## [0.5.6] - 2026-06-18

- 🔧 Maintenance

  - Now requires `0.5.5` of `bytesbuf`

## [0.5.5] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.5.4` of `bytesbuf`
  - Now requires `0.3.6` of `ohno`
  - Now requires `0.3.4` of `ohno_macros`
  - Now requires `0.7.4` of `thread_aware`
  - Now requires `0.7.4` of `thread_aware_macros`
  - Now requires `0.7.3` of `thread_aware_macros_impl`

## [0.5.4] - 2026-06-04

- 🔧 Maintenance

  - bump `ohno` to 0.3.5 (transitively updates `ohno_macros` to 0.3.3)

## [0.5.3] - 2026-06-04

- 🔧 Maintenance

  - bump `thread_aware` to 0.7.3 (includes derive macro updates via `thread_aware_macros_impl` 0.7.2)

## [0.5.2] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.5.2` of `bytesbuf`
  - Now requires `0.3.4` of `ohno`
  - Now requires `0.3.2` of `ohno_macros`
  - Now requires `0.7.2` of `thread_aware`
  - Now requires `0.7.2` of `thread_aware_macros`
  - Now requires `0.7.1` of `thread_aware_macros_impl`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))

- 🐛 Bug Fixes

  - ensure that `cargo test` passes on a clean checkout ([#441](https://github.com/microsoft/oxidizer/pull/441))

- ✔️ Tasks

  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))

## [0.5.1] - 2026-06-01

- 🔧 Maintenance

  - Now requires `0.3.3` of `ohno`
  - Now requires `0.3.1` of `ohno_macros`
  - Now requires `0.7.1` of `thread_aware`
  - Now requires `0.7.1` of `thread_aware_macros`

- 🐛 Bug Fixes

  - ensure that `cargo test` passes on a clean checkout ([#441](https://github.com/microsoft/oxidizer/pull/441))

## [0.5.0] - 2026-05-18

- ⚠️ Breaking

  - update asynchronous I/O byte buffer types to `bytesbuf` 0.5

## [0.3.0] - 2026-02-16

- ✔️ Tasks

  - Improve our crate's repository property. ([#246](https://github.com/microsoft/oxidizer/pull/246))

- 🔄 Continuous Integration

  - automatically publish release notes ([#247](https://github.com/microsoft/oxidizer/pull/247))

## [0.2.0] - 2026-01-28

- 📚 Documentation

  - Add cross-crate link to `bytesbuf` in `bytesbuf_io` ([#186](https://github.com/microsoft/oxidizer/pull/186))

- ✔️ Tasks

  - Update ohno dependency ([#239](https://github.com/microsoft/oxidizer/pull/239))

## [0.1.1] - 2026-01-07

- ✨ Features

  - Migrate bytesbuf_io from private repo ([#181](https://github.com/microsoft/oxidizer/pull/181))

- 🧩 Miscellaneous

  - Reduce keyword count in bytesbuf_io to 5 so crates.io will accept it ([#185](https://github.com/microsoft/oxidizer/pull/185))
