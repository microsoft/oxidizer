# Changelog

## [0.8.0] - 2026-12-02

- Update transport lifecycle and memory regression fixtures to share application-owned providers.
- Breaking: Use Observed 0.32 types with the public API.
- Breaking: Update crates that exchange types from `fetch_winhttp_impl` together. This release uses incompatible dependency versions.
- Align the version with the `fetch_winhttp` package family.
- Update the local requirement for `fetch_winhttp_impl` from `=0.7.0` to `=0.8.0` on `cfg(windows)`.
- Use published `ohno` `^0.5.4` instead of the local path-only dependency in development dependencies on `cfg(windows)`.

## [0.7.0] - 2026-11-24

- Breaking: Update the WinHTTP facade to the new HTTP, runtime, and telemetry contracts.
- Expand backend integration coverage and update inherited dependencies.
- Update the local requirement for `fetch_winhttp_impl` for `cfg(windows)` from `=0.6.0` to `=0.7.0`.

## [0.6.0] - 2026-11-06

- The re-exported `WinHttpDeps::builder` accepts convertible memory providers such as
  `GlobalPool`, without an explicit conversion to `OpaqueMemory`.
- Breaking: Public APIs expose types from packages with incompatible releases:
  `anyspawn`, `bytesbuf`, `bytesbuf_io`, `compressors`, `fetch`, `fetch_hyper`,
  `fetch_winhttp_impl`, `http_compression`, `http_extensions`, `performables`, `seatbelt_http`,
  `seismograph`, `seismograph_io`.
- Update the local `fetch_winhttp_impl` requirement from `0.5.0` to `0.6.0`.

## [0.5.0] - 2026-11-02

- Breaking: Pass `OpaqueMemory` instead of `GlobalPool` to the re-exported `WinHttpDeps::builder`.
- Use the selected memory provider for WinHTTP request and response bodies through the updated
  implementation package.
- Update the requirement for local package `fetch_winhttp_impl` from `=0.4.0` to `=0.5.0`.
- Update the development requirement for `tokio` from `1.48.0` to `1.53.3`.

## [0.4.0] - 2026-10-20

- The public API exposes types from `bytesbuf`; upgrading to its incompatible release changes those public type identities.
- Update local dependency requirements: fetch_winhttp_impl =0.3.0 -> 0.4.0.

## [0.3.0] - 2026-10-05

- ⚠️ Breaking

  - Now requires `0.3.0` of `fetch_winhttp_impl`

- 🐛 Bug Fixes

  - exclude inactive platform mutants ([#777](https://github.com/microsoft/oxidizer/pull/777))

## [0.2.1] - 2026-09-16

- 🔧 Maintenance

  - Now requires `0.2.1` of `fetch_winhttp_impl`

## [0.2.0] - 2026-09-10

### Breaking

- adopt thread_aware_core across workspace ([#721](https://github.com/microsoft/oxidizer/pull/721))
- Now requires `0.2.0` of `fetch_winhttp_impl`

## [0.1.1] - 2026-09-01

- 🔧 Maintenance

  - Now requires `0.1.1` of `fetch_winhttp_impl`

- ✨ Features

  - add a WinHTTP-backed fetch transport for Windows ([#687](https://github.com/microsoft/oxidizer/pull/687))
