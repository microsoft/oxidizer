# Changelog

## [0.23.0] - 2026-12-02

- Breaking: Pass a clock, memory provider, and sink to `TokioDeps::new` and `FakeDeps::new`. `FakeDeps` also requires a public `memory` field.
- Use the transport builders with application-owned resources for production. The convenience paths remain for examples and demos.
- Breaking: Use Observed 0.32 types with the public API.
- Breaking: Replace OpenTelemetry meter and tracing configuration with an `observed::Sink` in runtime dependencies.
- Breaking: Replace `Logging` and `Metrics` pipeline handlers with `PipelineContext::telemetry_layer()`. Configure redaction on the sink.
- Request telemetry now comes from `http_telemetry` client layers. Plain request paths no longer become URL template labels.
- Breaking: Update crates that exchange types from `bytesbuf`, `http_extensions`, and `seatbelt_http` together. This release uses incompatible dependency versions.
- Preserve native-TLS default selection through a shared helper and extend backend and borrowed-clock tests.
- Update the local requirement for `anyspawn` from `^0.12.0` to `^0.13.0`.
- Update the local requirement for `bytesbuf` from `^0.15.0` to `^0.16.0`.
- Update the local requirement for `compressors` from `^0.6.0` to `^0.7.0`.
- Update the local requirement for `fetch_hyper` from `^0.13.0` to `^0.14.0`.
- Update the local requirement for `fetch_tls` from `^0.5.2` to `^0.5.3`.
- Update the local requirement for `fundle` from `^0.4.2` to `^0.4.3`.
- Update the local requirement for `http_compression` from `^0.6.0` to `^0.7.0`.
- Update the local requirement for `http_extensions` from `^0.16.0` to `^0.17.0`.
- Update the local requirement for `layered` from `^0.3.10` to `^0.3.11`.
- Use published `ohno` `^0.5.4` instead of local `^0.5.5`.
- Update the local requirement for `performables` from `^0.5.0` to `^0.6.0`.
- Update the local requirement for `seatbelt` from `^0.13.0` to `^0.13.1`.
- Update the local requirement for `seatbelt_http` from `^0.14.0` to `^0.15.0`.
- Update the local requirement for `templated_uri` from `^0.7.2` to `^0.7.3`.
- Update the local requirement for `tick` from `^0.10.0` to `^0.10.1`.
- Use published `ohno` `^0.5.4` instead of the local path-only dependency in development dependencies.

## [0.22.0] - 2026-11-24

- Breaking: Update body construction, compression, resilience, and timing integrations to the new contracts.
- Expand connector and transport regression coverage.
- Remove the forwarding `seismograph` feature. Enable recording directly on instrumented dependencies.
- Update the local requirement for `anyspawn` from `^0.11.0` to `^0.12.0`.
- Update the local requirement for `bytesbuf` from `^0.14.0` to `^0.15.0`.
- Update the local requirement for `compressors` from `^0.5.0` to `^0.6.0`.
- Update the local requirement for `data_privacy` from `^0.13.2` to `^0.13.3`.
- Update the local requirement for `fetch_hyper` from `^0.12.0` to `^0.13.0`.
- Update the local requirement for `fetch_options` from `^0.2.5` to `^0.2.6`.
- Update the local requirement for `fetch_tls` from `^0.5.1` to `^0.5.2`.
- Update the local requirement for `fundle` from `^0.4.1` to `^0.4.2`.
- Update the local requirement for `http_compression` from `^0.5.0` to `^0.6.0`.
- Update the local requirement for `http_extensions` from `^0.15.0` to `^0.16.0`.
- Update the local requirement for `layered` from `^0.3.9` to `^0.3.10`.
- Update the local requirement for `ohno` from `^0.5.4` to `^0.5.5`.
- Update the local requirement for `performables` from `^0.4.0` to `^0.5.0`.
- Update the local requirement for `seatbelt` from `^0.12.1` to `^0.13.0`.
- Update the local requirement for `seatbelt_http` from `^0.13.0` to `^0.14.0`.
- Update the local requirement for `templated_uri` from `^0.7.1` to `^0.7.2`.
- Update the local requirement for `thread_aware` from `^0.12.2` to `^0.12.3`.
- Update the local requirement for `tick` from `^0.9.1` to `^0.10.0`.
- Update the local development requirement for `observed_destination_core` from `^0.29.2` to `^0.29.3`.
- Update the local development requirement for `observed_destination_stdout` from `^0.1.1` to `^0.2.0`.

## [0.21.0] - 2026-11-06

- Use the Tokio runtime active at each spawn call for the default task spawner.
- Breaking: Public APIs expose types from packages with incompatible releases:
  `bytesbuf`, `http_extensions`, `seatbelt_http`, `seismograph`, `seismograph_io`.
- Update the local `anyspawn` requirement from `0.10.0` to `0.11.0`.
- Update the local `bytesbuf` requirement from `0.13.0` to `0.14.0`.
- Update the local `compressors` requirement from `0.4.0` to `0.5.0`.
- Update the local `fetch_hyper` requirement from `0.11.0` to `0.12.0`.
- Update the local `http_compression` requirement from `0.4.0` to `0.5.0`.
- Update the local `http_extensions` requirement from `0.14.0` to `0.15.0`.
- Update the local `performables` requirement from `0.3.1` to `0.4.0`.
- Update the local `seatbelt` requirement from `0.12.0` to `0.12.1`.
- Update the local `seatbelt_http` requirement from `0.12.0` to `0.13.0`.
- Update the local `tick` requirement from `0.9.0` to `0.9.1`.

## [0.20.0] - 2026-11-02

- Breaking: Replace `CustomDeps::global_pool` and `TokioDeps::global_pool` with
  `memory: bytesbuf::mem::OpaqueMemory`.
- Keep the selected memory provider when creating clients, building bodies, and reserving memory.
- Breaking: Use `new(OpaqueMemory::new(provider), clock)` to construct the re-exported
  `HttpBodyBuilder`. `with_custom_memory` is removed.
- Rename runnable examples with the `fetch_` prefix and update their documented commands.
- Simplify public documentation and error messages. Request routing does not change.
- Update the requirement for local package `anyspawn` from `0.9.2` to `0.10.0`.
- Update the requirement for local package `bytesbuf` from `0.12.0` to `0.13.0`.
- Update the requirement for local package `compressors` from `0.3.0` to `0.4.0`.
- Update the requirement for local package `data_privacy` from `0.13.1` to `0.13.2`.
- Update the requirement for local package `fetch_hyper` from `0.10.0` to `0.11.0`.
- Update the requirement for local package `fetch_tls` from `0.5.0` to `0.5.1`.
- Update the requirement for local package `http_compression` from `0.3.0` to `0.4.0`.
- Update the requirement for local package `http_extensions` from `0.13.0` to `0.14.0`.
- Update the requirement for local package `layered` from `0.3.8` to `0.3.9`.
- Update the requirement for local package `ohno` from `0.5.3` to `0.5.4`.
- Update the requirement for local package `performables` from `0.3.0` to `0.3.1`.
- Update the requirement for local package `seatbelt` from `0.11.0` to `0.12.0`.
- Update the requirement for local package `seatbelt_http` from `0.11.0` to `0.12.0`.
- Update the requirement for local package `templated_uri` from `0.7.0` to `0.7.1`.
- Update the requirement for local package `thread_aware` from `0.12.1` to `0.12.2`.
- Update the requirement for local package `tick` from `0.8.0` to `0.9.0`.
- Update the requirement for `tokio` from `1.48.0` to `1.53.3`.
- Update the development requirement for `tokio` from `1.48.0` to `1.53.3`.

## [0.19.0] - 2026-10-20

- Add native-TLS server-name overrides, apply bounded HTTP decompression defaults, and migrate exposed dependency identities to their breaking releases.
- Update local dependency requirements: anyspawn ^0.9.1 -> 0.9.2; bytesbuf ^0.11.0 -> 0.12.0; compressors ^0.2.0 -> 0.3.0; data_privacy ^0.13.0 -> 0.13.1; fetch_hyper ^0.9.0 -> 0.10.0; fetch_options ^0.2.4 -> 0.2.5; fetch_tls ^0.4.1 -> 0.5.0; fundle ^0.4.0 -> 0.4.1; http_compression ^0.2.0 -> 0.3.0; http_extensions ^0.12.0 -> 0.13.0; layered ^0.3.7 -> 0.3.8; ohno ^0.5.2 -> 0.5.3; performables ^0.2.0 -> 0.3.0; seatbelt ^0.10.0 -> 0.11.0; seatbelt_http ^0.10.0 -> 0.11.0; templated_uri ^0.6.0 -> 0.7.0; thread_aware ^0.12.0 -> 0.12.1; tick ^0.7.1 -> 0.8.0.

## [0.18.0] - 2026-10-05

- ⚠️ Breaking

  - Now requires `0.9.1` of `anyspawn`
  - Now requires `0.11.0` of `bytesbuf`
  - Now requires `0.2.0` of `compressors`
  - Now requires `0.9.0` of `fetch_hyper`
  - Now requires `0.2.0` of `http_compression`
  - Now requires `0.12.0` of `http_extensions`
  - Now requires `0.2.0` of `performables`
  - Now requires `0.10.0` of `seatbelt`
  - Now requires `0.10.0` of `seatbelt_http`
  - Now requires `0.7.1` of `tick`

- ⚡ Performance

  - consolidate v1 and Seismograph improvements ([#764](https://github.com/microsoft/oxidizer/pull/764))

- ♻️ Code Refactoring

  - rename _documentation modules to documentation ([#786](https://github.com/microsoft/oxidizer/pull/786))

## [0.17.1] - 2026-09-16

- 🔧 Maintenance

  - Now requires `0.1.1` of `compressors`
  - Now requires `0.8.1` of `fetch_hyper`
  - Now requires `0.1.1` of `http_compression`
  - Now requires `0.11.1` of `http_extensions`
  - Now requires `0.9.1` of `seatbelt_http`

- ✨ Features

  - add HTTP response decompression ([#746](https://github.com/microsoft/oxidizer/pull/746))

## [0.17.0] - 2026-09-10

### Breaking

- adopt thread_aware_core across workspace ([#721](https://github.com/microsoft/oxidizer/pull/721))
- Now requires `0.9.0` of `anyspawn`
- Now requires `0.10.0` of `bytesbuf`
- Now requires `0.13.0` of `data_privacy`
- Now requires `0.8.0` of `fetch_hyper`
- Now requires `0.4.1` of `fetch_tls`
- Now requires `0.4.0` of `fundle`
- Now requires `0.11.0` of `http_extensions`
- Now requires `0.3.7` of `layered`
- Now requires `0.5.2` of `ohno`
- Now requires `0.9.0` of `seatbelt`
- Now requires `0.9.0` of `seatbelt_http`
- Now requires `0.6.0` of `templated_uri`
- Now requires `0.12.0` of `thread_aware`
- Now requires `0.7.0` of `tick`

## [0.16.1] - 2026-08-28

- 🔧 Maintenance

  - Now requires `0.7.1` of `fetch_hyper`
  - Now requires `0.2.4` of `fetch_options`

- ✨ Features

  - add socket tuning and HTTP/2 stream window options ([#637](https://github.com/microsoft/oxidizer/pull/637))

- 🐛 Bug Fixes

  - silence newly-firing clippy lints from Rust 1.98 ([#700](https://github.com/microsoft/oxidizer/pull/700))
  - declare dependency features where the API is used ([#659](https://github.com/microsoft/oxidizer/pull/659))

- ✔️ Tasks

  - cascade thread_aware 0.10.0 through published dependents ([#694](https://github.com/microsoft/oxidizer/pull/694))

## [0.16.0] - 2026-08-27

- ⚠️ Breaking

  - Now requires `0.8.0` of `anyspawn`
  - Now requires `0.9.0` of `bytesbuf`
  - Now requires `0.7.0` of `fetch_hyper`
  - Now requires `0.4.0` of `fetch_tls`
  - Now requires `0.10.0` of `http_extensions`
  - Now requires `0.5.0` of `ohno`
  - Now requires `0.8.0` of `seatbelt`
  - Now requires `0.8.0` of `seatbelt_http`
  - Now requires `0.5.0` of `templated_uri`
  - Now requires `0.11.0` of `thread_aware`
  - Now requires `0.6.0` of `tick`

- ✨ Features

  - add socket tuning and HTTP/2 stream window options ([#637](https://github.com/microsoft/oxidizer/pull/637))

- 🐛 Bug Fixes

  - declare dependency features where the API is used ([#659](https://github.com/microsoft/oxidizer/pull/659))

## [0.15.0] - 2026-08-09

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))

- ⚠️ Breaking

  - hide documentation modules from public API ([#635](https://github.com/microsoft/oxidizer/pull/635))
  - Now requires `0.7.0` of `anyspawn`
  - Now requires `0.8.0` of `bytesbuf`
  - Now requires `0.6.0` of `fetch_hyper`
  - Now requires `0.3.0` of `fetch_tls`
  - Now requires `0.9.0` of `http_extensions`
  - Now requires `0.4.0` of `ohno`
  - Now requires `0.7.0` of `seatbelt`
  - Now requires `0.7.0` of `seatbelt_http`
  - Now requires `0.4.0` of `templated_uri`
  - Now requires `0.9.0` of `thread_aware`
  - Now requires `0.5.0` of `tick`

## [0.14.0] - 2026-07-24

- 🔧 Maintenance

  - Now requires `0.5.0` of `fetch_hyper`
  - Now requires `0.8.0` of `http_extensions`
  - Now requires `0.6.0` of `seatbelt_http`

- ⚠️ Breaking

  - use SimpleClock and add total-duration + http.client.name metrics ([#549](https://github.com/microsoft/oxidizer/pull/549))
  - Now requires `0.7.0` of `bytesbuf`
  - Now requires `0.12.4` of `data_privacy`
  - Now requires `0.2.6` of `fetch_tls`
  - Now requires `0.3.5` of `fundle`
  - Now requires `0.3.6` of `layered`
  - Now requires `0.3.9` of `ohno`
  - Now requires `0.6.1` of `seatbelt`
  - Now requires `0.3.5` of `templated_uri`

- ✨ Features

  - release bytesbuf v0.7.0 and 23 additional packages
  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))

- 🏗️ Build System

  - adopt cargo-anvil check catalog (github backend) ([#534](https://github.com/microsoft/oxidizer/pull/534))

- 🔄 Continuous Integration

  - add cargo-machete for workspace-wide unused-dependency detection ([#578](https://github.com/microsoft/oxidizer/pull/578))

## [0.13.0] - 2026-07-07

- ⚠️ Breaking

  - Now requires `0.6.0` of `anyspawn`
  - Now requires `0.6.0` of `bytesbuf`
  - Now requires `0.4.6` of `fetch_hyper`
  - Now requires `0.7.0` of `http_extensions`
  - Now requires `0.6.0` of `seatbelt`
  - Now requires `0.5.0` of `seatbelt_http`
  - Now requires `0.8.0` of `thread_aware`
  - Now requires `0.4.0` of `tick`

- ✨ Features

  - report fetch.runtime and fetch.transport telemetry attributes ([#510](https://github.com/microsoft/oxidizer/pull/510))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ⚡ Performance

  - avoid allocations in client_scope for borrowed-'static names ([#514](https://github.com/microsoft/oxidizer/pull/514))

- ✔️ Tasks

  - release a new version of tick crate (and dependents) ([#542](https://github.com/microsoft/oxidizer/pull/542))
  - upgrade alloc_tracker from 0.5.25 to 0.6.0 ([#513](https://github.com/microsoft/oxidizer/pull/513))
  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))
  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))

- 🔄 Continuous Integration

  - run cargo udeps with and without --all-targets; remove unused dev-dependencies ([#527](https://github.com/microsoft/oxidizer/pull/527))

## [0.12.2] - 2026-07-01

- 🔧 Maintenance

  - Now requires `0.3.6` of `tick`

- ✨ Features

  - report fetch.runtime and fetch.transport telemetry attributes ([#510](https://github.com/microsoft/oxidizer/pull/510))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ⚡ Performance

  - avoid allocations in client_scope for borrowed-'static names ([#514](https://github.com/microsoft/oxidizer/pull/514))

- ✔️ Tasks

  - upgrade alloc_tracker from 0.5.25 to 0.6.0 ([#513](https://github.com/microsoft/oxidizer/pull/513))
  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))
  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))

- 🔄 Continuous Integration

  - run cargo udeps with and without --all-targets; remove unused dev-dependencies ([#527](https://github.com/microsoft/oxidizer/pull/527))

## [0.12.1] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.5.5` of `anyspawn`
  - Now requires `0.5.6` of `bytesbuf`
  - Now requires `0.12.3` of `data_privacy`
  - Now requires `0.4.4` of `fetch_hyper`
  - Now requires `0.2.3` of `fetch_options`
  - Now requires `0.2.5` of `fetch_tls`
  - Now requires `0.3.4` of `fundle`
  - Now requires `0.6.4` of `http_extensions`
  - Now requires `0.3.5` of `layered`
  - Now requires `0.3.8` of `ohno`
  - Now requires `0.5.9` of `seatbelt`
  - Now requires `0.4.4` of `seatbelt_http`
  - Now requires `0.3.4` of `templated_uri`
  - Now requires `0.7.5` of `thread_aware`
  - Now requires `0.3.5` of `tick`

- ✨ Features

  - report fetch.runtime and fetch.transport telemetry attributes ([#510](https://github.com/microsoft/oxidizer/pull/510))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ⚡ Performance

  - avoid allocations in client_scope for borrowed-'static names ([#514](https://github.com/microsoft/oxidizer/pull/514))

- ✔️ Tasks

  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))

## [0.12.0] - 2026-06-24

- 🔧 Maintenance

  - Now requires `0.3.7` of `ohno`
  - Now requires `0.5.8` of `seatbelt`

- ✨ Features

  - report fetch.runtime and fetch.transport telemetry attributes ([#510](https://github.com/microsoft/oxidizer/pull/510))

## [0.11.2] - 2026-06-18

- 🔧 Maintenance

  - Now requires `0.5.5` of `bytesbuf`

## [0.11.1] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.5.4` of `anyspawn`
  - Now requires `0.5.4` of `bytesbuf`
  - Now requires `0.12.2` of `data_privacy`
  - Now requires `0.1.1` of `data_privacy_core`
  - Now requires `0.10.2` of `data_privacy_macros`
  - Now requires `0.10.2` of `data_privacy_macros_impl`
  - Now requires `0.4.1` of `fetch_hyper`
  - Now requires `0.2.2` of `fetch_options`
  - Now requires `0.2.3` of `fetch_tls`
  - Now requires `0.3.3` of `fundle`
  - Now requires `0.3.3` of `fundle_macros`
  - Now requires `0.3.3` of `fundle_macros_impl`
  - Now requires `0.6.1` of `http_extensions`
  - Now requires `0.3.4` of `layered`
  - Now requires `0.3.6` of `ohno`
  - Now requires `0.3.4` of `ohno_macros`
  - Now requires `0.1.6` of `recoverable`
  - Now requires `0.5.7` of `seatbelt`
  - Now requires `0.4.1` of `seatbelt_http`
  - Now requires `0.3.2` of `templated_uri`
  - Now requires `0.2.4` of `templated_uri_macros`
  - Now requires `0.2.4` of `templated_uri_macros_impl`
  - Now requires `0.7.4` of `thread_aware`
  - Now requires `0.7.4` of `thread_aware_macros`
  - Now requires `0.7.3` of `thread_aware_macros_impl`
  - Now requires `0.3.4` of `tick`

## [0.11.0] - 2026-06-10

- ⚠️ Breaking

  - improve working with response bodies ([#485](https://github.com/microsoft/oxidizer/pull/485))

## [0.10.2] - 2026-06-05

- 🔧 Maintenance

  - bump `fetch_options` to 0.2.1

## [0.10.1] - 2026-06-05

- 🔧 Maintenance

  - bump `seatbelt` to 0.5.5 (transitively updates `recoverable` to 0.1.5)

## [0.10.0] - 2026-06-04

- ✨ Features

  - introduce fetch crate
