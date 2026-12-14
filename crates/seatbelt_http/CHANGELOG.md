# Changelog

## [0.15.0] - 2026-12-09

- Breaking: Public APIs expose types from `bytesbuf`, `http_extensions`, `seismograph`, and `templated_uri`, which release incompatible versions.
- Use `Origin::try_from_parts` when building circuit breaker IDs so URIs with userinfo or invalid ports fall back to `"default"`.
- Update the local requirement for `http_extensions` from `^0.16.0` to `^0.17.0`.
- Update the local requirement for `seatbelt` from `^0.13.0` to `^0.14.0`.
- Update the local requirement for `templated_uri` from `^0.7.2` to `^0.8.0`.
- Update the local requirement for `tick` from `^0.10.0` to `^0.11.0`.

## [0.14.0] - 2026-11-24

- Breaking: Update HTTP resilience middleware to the new body and timing contracts.
- Update the local requirement for `http_extensions` from `^0.15.0` to `^0.16.0`.
- Update the local requirement for `seatbelt` from `^0.12.1` to `^0.13.0`.
- Update the local requirement for `templated_uri` from `^0.7.1` to `^0.7.2`.
- Update the local requirement for `tick` from `^0.9.1` to `^0.10.0`.

## [0.13.0] - 2026-11-06

- Update published local dependency requirements. No direct source change.
- Breaking: Public APIs expose types from packages with incompatible releases:
  `bytesbuf`, `http_extensions`, `seismograph`, `seismograph_io`.
- Update the local `http_extensions` requirement from `0.14.0` to `0.15.0`.
- Update the local `seatbelt` requirement from `0.12.0` to `0.12.1`.
- Update the local `tick` requirement from `0.9.0` to `0.9.1`.

## [0.12.0] - 2026-11-02

- Update HTTP resilience dependencies to use HTTP Extensions 0.14.0, Seatbelt 0.12.0, and tick
  0.9.0. Middleware behavior does not change.
- Update the requirement for local package `http_extensions` from `0.13.0` to `0.14.0`.
- Update the requirement for local package `seatbelt` from `0.11.0` to `0.12.0`.
- Update the requirement for local package `templated_uri` from `0.7.0` to `0.7.1`.
- Update the requirement for local package `tick` from `0.8.0` to `0.9.0`.

## [0.11.0] - 2026-10-20

- The public API exposes types from `bytesbuf`; upgrading to its incompatible release changes those public type identities.
- Update local dependency requirements: http_extensions ^0.12.0 -> 0.13.0; seatbelt ^0.10.0 -> 0.11.0; templated_uri ^0.6.0 -> 0.7.0; tick ^0.7.1 -> 0.8.0.

## [0.10.0] - 2026-10-05

- ⚠️ Breaking

  - Now requires `0.12.0` of `http_extensions`
  - Now requires `0.10.0` of `seatbelt`
  - Now requires `0.7.1` of `tick`

## [0.9.1] - 2026-09-16

- 🔧 Maintenance

  - Now requires `0.11.1` of `http_extensions`

## [0.9.0] - 2026-09-10

### Breaking

- Now requires `0.11.0` of `http_extensions`
- Now requires `0.9.0` of `seatbelt`
- The `breaker` feature now requires `0.6.0` of `templated_uri`
- The `timeout`, `retry`, `hedging`, and `breaker` features now require `0.7.0` of `tick`

## [0.8.0] - 2026-08-27

- ⚠️ Breaking

  - Now requires `0.10.0` of `http_extensions`
  - Now requires `0.8.0` of `seatbelt`
  - Now requires `0.5.0` of `templated_uri`
  - Now requires `0.6.0` of `tick`

- 🐛 Bug Fixes

  - declare optional dependencies as dev-dependencies ([#658](https://github.com/microsoft/oxidizer/pull/658))

## [0.7.0] - 2026-08-09

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))

- ⚠️ Breaking

  - Now requires `0.9.0` of `http_extensions`
  - Now requires `0.4.0` of `ohno`
  - Now requires `0.7.0` of `seatbelt`
  - Now requires `0.4.0` of `templated_uri`
  - Now requires `0.5.0` of `tick`

## [0.6.0] - 2026-07-24

- 🔧 Maintenance

  - Now requires `0.8.0` of `http_extensions`
  - Now requires `0.6.1` of `seatbelt`
  - Now requires `0.3.5` of `templated_uri`

- ✨ Features

  - release bytesbuf v0.7.0 and 23 additional packages
  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))

- 🏗️ Build System

  - adopt cargo-anvil check catalog (github backend) ([#534](https://github.com/microsoft/oxidizer/pull/534))

## [0.5.0] - 2026-07-07

- ⚠️ Breaking

  - Now requires `0.7.0` of `http_extensions`
  - Now requires `0.6.0` of `seatbelt`
  - Now requires `0.4.0` of `tick`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release a new version of tick crate (and dependents) ([#542](https://github.com/microsoft/oxidizer/pull/542))
  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))
  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))

## [0.4.5] - 2026-07-01

- 🔧 Maintenance

  - Now requires `0.3.6` of `tick`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))
  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))

## [0.4.4] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.6.4` of `http_extensions`
  - Now requires `0.5.9` of `seatbelt`
  - Now requires `0.3.4` of `templated_uri`
  - Now requires `0.3.5` of `tick`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))

## [0.4.3] - 2026-06-24

- 🔧 Maintenance

  - Now requires `0.3.7` of `ohno`
  - Now requires `0.5.8` of `seatbelt`

## [0.4.2] - 2026-06-18

- 🔧 Maintenance

  - Now requires `0.5.5` of `bytesbuf`

## [0.4.1] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.5.4` of `bytesbuf`
  - Now requires `0.12.2` of `data_privacy`
  - Now requires `0.1.1` of `data_privacy_core`
  - Now requires `0.10.2` of `data_privacy_macros`
  - Now requires `0.10.2` of `data_privacy_macros_impl`
  - Now requires `0.6.1` of `http_extensions`
  - Now requires `0.3.4` of `layered`
  - Now requires `0.3.6` of `ohno`
  - Now requires `0.3.4` of `ohno_macros`
  - Now requires `0.1.6` of `recoverable`
  - Now requires `0.5.7` of `seatbelt`
  - Now requires `0.3.2` of `templated_uri`
  - Now requires `0.2.4` of `templated_uri_macros`
  - Now requires `0.2.4` of `templated_uri_macros_impl`
  - Now requires `0.7.4` of `thread_aware`
  - Now requires `0.7.4` of `thread_aware_macros`
  - Now requires `0.7.3` of `thread_aware_macros_impl`
  - Now requires `0.3.4` of `tick`

## [0.4.0] - 2026-06-10

- ⚠️ Breaking

  - improve working with response bodies ([#485](https://github.com/microsoft/oxidizer/pull/485))
  - Now requires `0.12.1` of `data_privacy`
  - Now requires `0.10.1` of `data_privacy_macros_impl`
  - Now requires `0.6.0` of `http_extensions`
  - Now requires `0.3.3` of `layered`

## [0.3.1] - 2026-06-05

- 🔧 Maintenance

  - bump `seatbelt` to 0.5.5 (transitively updates `recoverable` to 0.1.5)

## [0.3.0] - 2026-06-04

- 🔧 Maintenance

  - bump `ohno` to 0.3.5 (transitively updates `ohno_macros` to 0.3.3)
  - bump `thread_aware` to 0.7.3 (includes derive macro updates via `thread_aware_macros_impl` 0.7.2)
  - bump `http_extensions` to 0.5.0
  - bump `templated_uri` to 0.3.0

## [0.2.4] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.3.2` of `layered`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))
  - introduce seatbelt_http crate ([#428](https://github.com/microsoft/oxidizer/pull/428))

- ✔️ Tasks

  - Release all packages again to unbreak GitHub publishing (part N+1) ([#467](https://github.com/microsoft/oxidizer/pull/467))
  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))
  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - bump templated_uri version ([#444](https://github.com/microsoft/oxidizer/pull/444))

## [0.2.3] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.5.2` of `bytesbuf`
  - Now requires `0.11.2` of `data_privacy`
  - Now requires `0.9.2` of `data_privacy_macros`
  - Now requires `0.9.2` of `data_privacy_macros_impl`
  - Now requires `0.4.3` of `http_extensions`
  - Now requires `0.3.4` of `ohno`
  - Now requires `0.3.2` of `ohno_macros`
  - Now requires `0.1.4` of `recoverable`
  - Now requires `0.5.2` of `seatbelt`
  - Now requires `0.2.3` of `templated_uri`
  - Now requires `0.2.2` of `templated_uri_macros`
  - Now requires `0.2.2` of `templated_uri_macros_impl`
  - Now requires `0.7.2` of `thread_aware`
  - Now requires `0.7.2` of `thread_aware_macros`
  - Now requires `0.7.1` of `thread_aware_macros_impl`
  - Now requires `0.3.2` of `tick`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))
  - introduce seatbelt_http crate ([#428](https://github.com/microsoft/oxidizer/pull/428))

- ✔️ Tasks

  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))
  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - bump templated_uri version ([#444](https://github.com/microsoft/oxidizer/pull/444))

## [0.2.2] - 2026-06-01

- 🔧 Maintenance

  - Now requires `0.11.1` of `data_privacy`
  - Now requires `0.9.1` of `data_privacy_macros`
  - Now requires `0.9.1` of `data_privacy_macros_impl`
  - Now requires `0.4.2` of `http_extensions`
  - Now requires `0.3.1` of `layered`
  - Now requires `0.3.3` of `ohno`
  - Now requires `0.3.1` of `ohno_macros`
  - Now requires `0.1.3` of `recoverable`
  - Now requires `0.5.1` of `seatbelt`
  - Now requires `0.2.2` of `templated_uri`
  - Now requires `0.2.1` of `templated_uri_macros`
  - Now requires `0.2.1` of `templated_uri_macros_impl`
  - Now requires `0.7.1` of `thread_aware`
  - Now requires `0.7.1` of `thread_aware_macros`
  - Now requires `0.3.1` of `tick`

- ✨ Features

  - introduce seatbelt_http crate ([#428](https://github.com/microsoft/oxidizer/pull/428))

- ✔️ Tasks

  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - bump templated_uri version ([#444](https://github.com/microsoft/oxidizer/pull/444))

## [0.2.1] - 2026-05-25

- 🔧 Maintenance

  - bump `templated_uri` to 0.2.1

## [0.2.0] - 2026-05-19

- ✨ Features

  - introduce seatbelt_http crate
