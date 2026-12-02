# Changelog

## [0.14.0] - 2026-12-02

- Breaking: Pass `HttpBodyBuilder` to `HyperTransportBuilder::new` instead of its removed setter. The transport no longer creates an implicit memory pool.
- Breaking: Use Observed 0.32 types with the public API.
- Breaking: Pass an `observed::Sink` instead of an OpenTelemetry meter to the transport builder.
- Emit connection events and metrics through the supplied sink with runtime, transport, and client-name attributes.
- Breaking: Update crates that exchange types from `anyspawn`, `bytesbuf`, and `http_extensions` together. This release uses incompatible dependency versions.
- Update the local requirement for `anyspawn` from `^0.12.0` to `^0.13.0`.
- Update the local requirement for `bytesbuf` from `^0.15.0` to `^0.16.0`.
- Update the local requirement for `fetch_tls` from `^0.5.2` to `^0.5.3`.
- Update the local requirement for `http_extensions` from `^0.16.0` to `^0.17.0`.
- Update the local requirement for `layered` from `^0.3.10` to `^0.3.11`.
- Use published `ohno` `^0.5.4` instead of local `^0.5.5`.
- Update the local requirement for `seatbelt` from `^0.13.0` to `^0.13.1`.
- Update the local requirement for `templated_uri` from `^0.7.2` to `^0.7.3`.
- Update the local requirement for `tick` from `^0.10.0` to `^0.10.1`.
- Use published `ohno` `^0.5.4` instead of the local path-only dependency in development dependencies.

## [0.13.0] - 2026-11-24

- Breaking: Update Hyper transport body, task, telemetry, and timing integration.
- Update http-body-util and expand connection regression coverage.
- Update the local requirement for `anyspawn` from `^0.11.0` to `^0.12.0`.
- Update the local requirement for `bytesbuf` from `^0.14.0` to `^0.15.0`.
- Update the local requirement for `fetch_options` from `^0.2.5` to `^0.2.6`.
- Update the local requirement for `fetch_tls` from `^0.5.1` to `^0.5.2`.
- Update the local requirement for `http_extensions` from `^0.15.0` to `^0.16.0`.
- Update the local requirement for `layered` from `^0.3.9` to `^0.3.10`.
- Update the local requirement for `ohno` from `^0.5.4` to `^0.5.5`.
- Update the local requirement for `seatbelt` from `^0.12.1` to `^0.13.0`.
- Update the local requirement for `templated_uri` from `^0.7.1` to `^0.7.2`.
- Update the local requirement for `tick` from `^0.9.1` to `^0.10.0`.

## [0.12.0] - 2026-11-06

- Use the Tokio runtime active at each spawn call for background transport tasks.
- Breaking: Public APIs expose types from packages with incompatible releases:
  `anyspawn`, `bytesbuf`, `http_extensions`, `seismograph`, `seismograph_io`.
- Update the local `anyspawn` requirement from `0.10.0` to `0.11.0`.
- Update the local `bytesbuf` requirement from `0.13.0` to `0.14.0`.
- Update the local `http_extensions` requirement from `0.14.0` to `0.15.0`.
- Update the local `seatbelt` requirement from `0.12.0` to `0.12.1`.
- Update the local `tick` requirement from `0.9.0` to `0.9.1`.

## [0.11.0] - 2026-11-02

- Use `OpaqueMemory` to construct body builders. Keep `GlobalPool` as the default provider.
- Update transport dependencies to use the new Anyspawn, HTTP Extensions, and tick APIs.
- Update the requirement for local package `anyspawn` from `0.9.2` to `0.10.0`.
- Update the requirement for local package `bytesbuf` from `0.12.0` to `0.13.0`.
- Update the requirement for local package `fetch_tls` from `0.5.0` to `0.5.1`.
- Update the requirement for local package `http_extensions` from `0.13.0` to `0.14.0`.
- Update the requirement for local package `layered` from `0.3.8` to `0.3.9`.
- Update the requirement for local package `ohno` from `0.5.3` to `0.5.4`.
- Update the requirement for local package `seatbelt` from `0.11.0` to `0.12.0`.
- Update the requirement for local package `templated_uri` from `0.7.0` to `0.7.1`.
- Update the requirement for local package `tick` from `0.8.0` to `0.9.0`.
- Update the development requirement for `tokio` from `1.48.0` to `1.53.3`.

## [0.10.0] - 2026-10-20

- Route native-TLS clients through the override-capable connector and migrate exposed Fetch TLS and Tick identities.
- Update local dependency requirements: anyspawn ^0.9.1 -> 0.9.2; bytesbuf ^0.11.0 -> 0.12.0; fetch_options ^0.2.4 -> 0.2.5; fetch_tls ^0.4.1 -> 0.5.0; http_extensions ^0.12.0 -> 0.13.0; layered ^0.3.7 -> 0.3.8; ohno ^0.5.2 -> 0.5.3; seatbelt ^0.10.0 -> 0.11.0; templated_uri ^0.6.0 -> 0.7.0; tick ^0.7.1 -> 0.8.0.

## [0.9.0] - 2026-10-05

- ⚠️ Breaking

  - Now requires `0.9.1` of `anyspawn`
  - Now requires `0.11.0` of `bytesbuf`
  - Now requires `0.12.0` of `http_extensions`
  - Now requires `0.10.0` of `seatbelt`
  - Now requires `0.7.1` of `tick`

## [0.8.1] - 2026-09-16

- 🔧 Maintenance

  - Now requires `0.11.1` of `http_extensions`

## [0.8.0] - 2026-09-10

### Breaking

- Now requires `0.9.0` of `anyspawn`
- Now requires `0.10.0` of `bytesbuf`
- Now requires `0.4.1` of `fetch_tls`
- Now requires `0.11.0` of `http_extensions`
- Now requires `0.3.7` of `layered`
- Now requires `0.5.2` of `ohno`
- Now requires `0.9.0` of `seatbelt`
- Now requires `0.6.0` of `templated_uri`
- Now requires `0.7.0` of `tick`

## [0.7.1] - 2026-08-28

- 🔧 Maintenance

  - Now requires `0.2.4` of `fetch_options`

- ✨ Features

  - add socket tuning and HTTP/2 stream window options ([#637](https://github.com/microsoft/oxidizer/pull/637))

- 🐛 Bug Fixes

  - silence newly-firing clippy lints from Rust 1.98 ([#700](https://github.com/microsoft/oxidizer/pull/700))
  - declare optional dependencies as dev-dependencies ([#658](https://github.com/microsoft/oxidizer/pull/658))

- ✔️ Tasks

  - cascade thread_aware 0.10.0 through published dependents ([#694](https://github.com/microsoft/oxidizer/pull/694))

## [0.7.0] - 2026-08-27

- ⚠️ Breaking

  - Now requires `0.8.0` of `anyspawn`
  - Now requires `0.9.0` of `bytesbuf`
  - Now requires `0.4.0` of `fetch_tls`
  - Now requires `0.10.0` of `http_extensions`
  - Now requires `0.5.0` of `ohno`
  - Now requires `0.8.0` of `seatbelt`
  - Now requires `0.5.0` of `templated_uri`
  - Now requires `0.6.0` of `tick`

- ✨ Features

  - add socket tuning and HTTP/2 stream window options ([#637](https://github.com/microsoft/oxidizer/pull/637))

- 🐛 Bug Fixes

  - declare optional dependencies as dev-dependencies ([#658](https://github.com/microsoft/oxidizer/pull/658))

## [0.6.0] - 2026-08-09

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))

- ⚠️ Breaking

  - Now requires `0.7.0` of `anyspawn`
  - Now requires `0.8.0` of `bytesbuf`
  - Now requires `0.3.0` of `fetch_tls`
  - Now requires `0.9.0` of `http_extensions`
  - Now requires `0.4.0` of `ohno`
  - Now requires `0.7.0` of `seatbelt`
  - Now requires `0.4.0` of `templated_uri`
  - Now requires `0.5.0` of `tick`

## [0.5.0] - 2026-07-24

- ⚠️ Breaking

  - `fetch_hyper` 0.4.6 unintentionally broke compatibility while staying on the 0.4.x line by adopting incompatible major versions of `http_extensions`, `anyspawn`, and `tick`. Consumers combining it with `fetch` 0.11.2 (with `tokio` and `native-tls`) can encounter duplicate-version type and trait errors; 0.5.0 makes that break explicit as a major-line bump.

- 🔧 Maintenance

  - Now requires `0.7.0` of `bytesbuf`
  - Now requires `0.2.6` of `fetch_tls`
  - Now requires `0.8.0` of `http_extensions`
  - Now requires `0.3.6` of `layered`
  - Now requires `0.3.9` of `ohno`
  - Now requires `0.6.1` of `seatbelt`
  - Now requires `0.3.5` of `templated_uri`

- ✨ Features

  - release bytesbuf v0.7.0 and 23 additional packages
  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))

- 🏗️ Build System

  - adopt cargo-anvil check catalog (github backend) ([#534](https://github.com/microsoft/oxidizer/pull/534))

## [0.4.6] - 2026-07-07

- 🔧 Maintenance

  - Now requires `0.6.0` of `anyspawn`
  - Now requires `0.6.0` of `bytesbuf`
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

  - Now requires `0.5.5` of `anyspawn`
  - Now requires `0.5.6` of `bytesbuf`
  - Now requires `0.2.3` of `fetch_options`
  - Now requires `0.2.5` of `fetch_tls`
  - Now requires `0.6.4` of `http_extensions`
  - Now requires `0.3.5` of `layered`
  - Now requires `0.3.8` of `ohno`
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

  - Now requires `0.5.4` of `anyspawn`
  - Now requires `0.5.4` of `bytesbuf`
  - Now requires `0.12.2` of `data_privacy`
  - Now requires `0.1.1` of `data_privacy_core`
  - Now requires `0.10.2` of `data_privacy_macros`
  - Now requires `0.10.2` of `data_privacy_macros_impl`
  - Now requires `0.2.2` of `fetch_options`
  - Now requires `0.2.3` of `fetch_tls`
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

  - Now requires `0.12.1` of `data_privacy`
  - Now requires `0.10.1` of `data_privacy_macros_impl`
  - Now requires `0.6.0` of `http_extensions`
  - Now requires `0.3.3` of `layered`

## [0.3.4] - 2026-06-05

- 🔧 Maintenance

  - bump `fetch_options` to 0.2.1

## [0.3.3] - 2026-06-05

- 🔧 Maintenance

  - bump `recoverable` to 0.1.5

## [0.3.2] - 2026-06-04

- 🔧 Maintenance

  - bump `ohno` to 0.3.5 (transitively updates `ohno_macros` to 0.3.3)

## [0.3.1] - 2026-06-04

- 🔧 Maintenance

  - bump `thread_aware` to 0.7.3 (includes derive macro updates via `thread_aware_macros_impl` 0.7.2)

## [0.3.0] - 2026-06-04

- 🔧 Maintenance

  - bump `http_extensions` to 0.5.0
  - bump `templated_uri` to 0.3.0
  - bump `fetch_tls` to 0.2.1
  - depends on `fetch_options` and drop duplicate types

## [0.2.0] - 2026-06-02

  - depend on `fetch_tls` crate

- 🔧 Maintenance

  - Now requires `0.3.2` of `layered`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))
  - introduce fetch_hyper ([#437](https://github.com/microsoft/oxidizer/pull/437))

- ✔️ Tasks

  - Release all packages again to unbreak GitHub publishing (part N+1) ([#467](https://github.com/microsoft/oxidizer/pull/467))
  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))
  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - bump templated_uri version ([#444](https://github.com/microsoft/oxidizer/pull/444))

- 🧩 Miscellaneous

  - Update tool versions ([#462](https://github.com/microsoft/oxidizer/pull/462))

## [0.1.3] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.5.2` of `anyspawn`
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
  - introduce fetch_hyper ([#437](https://github.com/microsoft/oxidizer/pull/437))

- ✔️ Tasks

  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))
  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - bump templated_uri version ([#444](https://github.com/microsoft/oxidizer/pull/444))

- 🧩 Miscellaneous

  - Update tool versions ([#462](https://github.com/microsoft/oxidizer/pull/462))

## [0.1.2] - 2026-06-01

- 🔧 Maintenance

  - Now requires `0.5.1` of `anyspawn`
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

  - introduce fetch_hyper ([#437](https://github.com/microsoft/oxidizer/pull/437))

- ✔️ Tasks

  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - bump templated_uri version ([#444](https://github.com/microsoft/oxidizer/pull/444))

## [0.1.1] - 2026-05-25

- 🔧 Maintenance

  - bump `templated_uri` to 0.2.1
