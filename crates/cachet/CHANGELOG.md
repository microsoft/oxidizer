# Changelog

## [0.20.0] - 2026-12-02

- Update serialization examples and regression fixtures to use application-owned memory providers without changing cache behavior.
- Breaking: Use Observed 0.32 types with the public API.
- Breaking: Update crates that exchange types from `anyspawn`, `bytesbuf`, and `seismograph` together. This release uses incompatible dependency versions.
- Update the local requirement for `anyspawn` from `^0.12.0` to `^0.13.0`.
- Update the local requirement for `bytesbuf` from `^0.15.0` to `^0.16.0`.
- Update the local requirement for `cachet_memory` from `^0.10.0` to `^0.11.0`.
- Update the local requirement for `cachet_service` from `^0.6.2` to `^0.6.3`.
- Update the local requirement for `cachet_tier` from `^0.6.2` to `^0.6.3`.
- Update the local requirement for `layered` from `^0.3.10` to `^0.3.11`.
- Update the local requirement for `seismograph` from `^0.6.0` to `^0.7.0`.
- Update the local requirement for `tick` from `^0.10.0` to `^0.10.1`.
- Update the local requirement for `uniflight` from `^0.10.0` to `^0.11.0`.

## [0.19.0] - 2026-11-24

- Breaking: Update task, serialized-buffer, telemetry, and timing integrations to the new workspace contracts.
- Expand cache pipeline and expiry regression coverage.
- Limit the `seismograph` feature to direct cache recording. Enable recording separately on instrumented dependencies.
- Update the local requirement for `anyspawn` from `^0.11.0` to `^0.12.0`.
- Update the local requirement for `bytesbuf` from `^0.14.0` to `^0.15.0`.
- Update the local requirement for `cachet_memory` from `^0.9.2` to `^0.10.0`.
- Update the local requirement for `cachet_service` from `^0.6.1` to `^0.6.2`.
- Update the local requirement for `cachet_tier` from `^0.6.1` to `^0.6.2`.
- Update the local requirement for `layered` from `^0.3.9` to `^0.3.10`.
- Update the local requirement for `seismograph` from `^0.5.0` to `^0.6.0`.
- Update the local requirement for `tick` from `^0.9.1` to `^0.10.0`.
- Update the local requirement for `uniflight` from `^0.9.0` to `^0.10.0`.

## [0.18.0] - 2026-11-06

- Accept `impl Into<OpaqueMemory>` in serialization builders. Callers can pass `GlobalPool`
  directly without an explicit conversion.
- Breaking: Public APIs expose types from packages with incompatible releases:
  `anyspawn`, `bytesbuf`, `seismograph`, `seismograph_io`.
- Update the local `anyspawn` requirement from `0.10.0` to `0.11.0`.
- Update the local `bytesbuf` requirement from `0.13.0` to `0.14.0`.
- Update the local `cachet_memory` requirement from `0.9.1` to `0.9.2`.
- Update the local `seismograph` requirement from `0.4.0` to `0.5.0`.
- Update the local `tick` requirement from `0.9.0` to `0.9.1`.
- Update the local `uniflight` requirement from `0.8.1` to `0.9.0`.

## [0.17.0] - 2026-11-02

- Breaking: Pass `bytesbuf::mem::OpaqueMemory` to `CacheBuilder::serialize` and
  `FallbackBuilder::serialize` to select the memory provider.
- Use the selected provider to encode keys and values. The postcard payload and serialization format
  version do not change.
- Update the requirement for local package `anyspawn` from `0.9.2` to `0.10.0`.
- Update the requirement for local package `bytesbuf` from `0.12.0` to `0.13.0`.
- Update the requirement for local package `cachet_memory` from `0.9.0` to `0.9.1`.
- Update the requirement for local package `cachet_service` from `0.6.0` to `0.6.1`.
- Update the requirement for local package `cachet_tier` from `0.6.0` to `0.6.1`.
- Update the requirement for local package `layered` from `0.3.8` to `0.3.9`.
- Update the requirement for local package `seismograph` from `0.3.0` to `0.4.0`.
- Update the requirement for local package `tick` from `0.8.0` to `0.9.0`.
- Update the requirement for local package `uniflight` from `0.8.0` to `0.8.1`.
- Update the requirement for `parking_lot` from `0.12.5` to `0.13.0`.
- Update the development requirement for `tokio` from `1.48.0` to `1.53.3`.

## [0.16.0] - 2026-10-20

- Update exposed Bytesbuf, Recoverable, Seismograph, and Tick identities to their breaking releases.
- Update local dependency requirements: anyspawn ^0.9.1 -> 0.9.2; bytesbuf ^0.11.0 -> 0.12.0; cachet_memory ^0.8.1 -> 0.9.0; cachet_service ^0.5.1 -> 0.6.0; cachet_tier ^0.5.1 -> 0.6.0; layered ^0.3.7 -> 0.3.8; seismograph ^0.2.0 -> 0.3.0; tick ^0.7.1 -> 0.8.0; uniflight ^0.7.0 -> 0.8.0.

## [0.15.0] - 2026-10-05

- ⚠️ Breaking

  - Now requires `0.9.1` of `anyspawn`
  - Now requires `0.11.0` of `bytesbuf`
  - Now requires `0.8.1` of `cachet_memory`
  - Now requires `0.2.0` of `seismograph`
  - Now requires `0.7.1` of `tick`
  - Now requires `0.7.0` of `uniflight`

- ⚡ Performance

  - consolidate v1 and Seismograph improvements ([#764](https://github.com/microsoft/oxidizer/pull/764))
  - reduce runtime analysis duration ([#767](https://github.com/microsoft/oxidizer/pull/767))

- 🔄 Continuous Integration

  - complete cargo-anvil adoption ([#759](https://github.com/microsoft/oxidizer/pull/759))

## [0.14.0] - 2026-09-10

### Breaking

- Now requires `0.9.0` of `anyspawn`
- Now requires `0.10.0` of `bytesbuf`
- Now requires `0.8.0` of `cachet_memory`
- Now requires `0.5.1` of `cachet_service`
- Now requires `0.5.1` of `cachet_tier`
- Now requires `0.3.7` of `layered`
- Now requires `0.7.0` of `tick`
- Now requires `0.6.0` of `uniflight`

## [0.13.0] - 2026-08-27

- ⚠️ Breaking

  - Now requires `0.8.0` of `anyspawn`
  - Now requires `0.9.0` of `bytesbuf`
  - Now requires `0.7.0` of `cachet_memory`
  - Now requires `0.5.0` of `cachet_service`
  - Now requires `0.5.0` of `cachet_tier`
  - Now requires `0.6.0` of `tick`
  - Now requires `0.5.0` of `uniflight`

## [0.11.0] - 2026-08-09

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))

- ⚠️ Breaking

  - Now requires `0.7.0` of `anyspawn`
  - Now requires `0.8.0` of `bytesbuf`
  - Now requires `0.6.0` of `cachet_memory`
  - Now requires `0.3.0` of `cachet_service`
  - Now requires `0.3.0` of `cachet_tier`
  - Now requires `0.5.0` of `tick`
  - Now requires `0.4.0` of `uniflight`

## [0.10.0] - 2026-07-24

- 🔧 Maintenance

  - Now requires `0.7.0` of `bytesbuf`
  - Now requires `0.5.1` of `cachet_memory`
  - Now requires `0.2.9` of `cachet_service`
  - Now requires `0.2.7` of `cachet_tier`
  - Now requires `0.3.6` of `layered`

- ✨ Features

  - release bytesbuf v0.7.0 and 23 additional packages
  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))

## [0.9.0] - 2026-07-15

- 🔧 Maintenance

  - Now requires `0.5.0` of `cachet_memory`

- ⚠️ Breaking

  - surface evicted key and value to on_eviction listeners ([#552](https://github.com/microsoft/oxidizer/pull/552))

## [0.8.0] - 2026-07-07

- ⚠️ Breaking

  - Now requires `0.6.0` of `anyspawn`
  - Now requires `0.6.0` of `bytesbuf`
  - Now requires `0.4.0` of `cachet_memory`
  - Now requires `0.4.0` of `tick`
  - Now requires `0.3.0` of `uniflight`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release a new version of tick crate (and dependents) ([#542](https://github.com/microsoft/oxidizer/pull/542))
  - upgrade alloc_tracker from 0.5.25 to 0.6.0 ([#513](https://github.com/microsoft/oxidizer/pull/513))
  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))
  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))

- 🔄 Continuous Integration

  - run cargo udeps with and without --all-targets; remove unused dev-dependencies ([#527](https://github.com/microsoft/oxidizer/pull/527))

## [0.7.4] - 2026-07-01

- 🔧 Maintenance

  - Now requires `0.3.6` of `tick`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - upgrade alloc_tracker from 0.5.25 to 0.6.0 ([#513](https://github.com/microsoft/oxidizer/pull/513))
  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))
  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))

- 🔄 Continuous Integration

  - run cargo udeps with and without --all-targets; remove unused dev-dependencies ([#527](https://github.com/microsoft/oxidizer/pull/527))

## [0.7.3] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.5.5` of `anyspawn`
  - Now requires `0.5.6` of `bytesbuf`
  - Now requires `0.3.7` of `cachet_memory`
  - Now requires `0.2.8` of `cachet_service`
  - Now requires `0.2.6` of `cachet_tier`
  - Now requires `0.3.5` of `layered`
  - Now requires `0.3.8` of `ohno`
  - Now requires `0.3.5` of `tick`
  - Now requires `0.2.5` of `uniflight`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))

## [0.7.2] - 2026-06-24

- 🔧 Maintenance

  - Now requires `0.3.7` of `ohno`

## [0.7.1] - 2026-06-18

- 🔧 Maintenance

  - Now requires `0.5.5` of `bytesbuf`

## [0.7.0] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.5.4` of `anyspawn`
  - Now requires `0.5.4` of `bytesbuf`
  - Now requires `0.3.5` of `cachet_memory`
  - Now requires `0.2.6` of `cachet_service`
  - Now requires `0.2.4` of `cachet_tier`
  - Now requires `0.3.4` of `layered`
  - Now requires `0.3.6` of `ohno`
  - Now requires `0.3.4` of `ohno_macros`
  - Now requires `0.1.6` of `recoverable`
  - Now requires `0.7.4` of `thread_aware`
  - Now requires `0.7.4` of `thread_aware_macros`
  - Now requires `0.7.3` of `thread_aware_macros_impl`
  - Now requires `0.3.4` of `tick`
  - Now requires `0.2.4` of `uniflight`

- ✨ Features

  - structured telemetry with correlated events, and handler API ([#460](https://github.com/microsoft/oxidizer/pull/460))

## [0.6.6] - 2026-06-10

- 🔧 Maintenance

  - Now requires `0.3.3` of `layered`

## [0.6.5] - 2026-06-05

- 🔧 Maintenance

  - bump `recoverable` to 0.1.5

## [0.6.4] - 2026-06-04

- 🔧 Maintenance

  - bump `ohno` to 0.3.5 (transitively updates `ohno_macros` to 0.3.3)

## [0.6.3] - 2026-06-04

- 🔧 Maintenance

  - bump `thread_aware` to 0.7.3 (includes derive macro updates via `thread_aware_macros_impl` 0.7.2)

## [0.6.2] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.3.2` of `layered`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))

- ✔️ Tasks

  - Release all packages again to unbreak GitHub publishing (part N+1) ([#467](https://github.com/microsoft/oxidizer/pull/467))
  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))

- 🧩 Miscellaneous

  - Update tool versions ([#462](https://github.com/microsoft/oxidizer/pull/462))

## [0.6.1] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.5.2` of `anyspawn`
  - Now requires `0.5.2` of `bytesbuf`
  - Now requires `0.3.1` of `cachet_memory`
  - Now requires `0.2.1` of `cachet_tier`
  - Now requires `0.3.4` of `ohno`
  - Now requires `0.3.2` of `ohno_macros`
  - Now requires `0.1.4` of `recoverable`
  - Now requires `0.7.2` of `thread_aware`
  - Now requires `0.7.2` of `thread_aware_macros`
  - Now requires `0.7.1` of `thread_aware_macros_impl`
  - Now requires `0.3.2` of `tick`
  - Now requires `0.2.2` of `uniflight`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))

- ✔️ Tasks

  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))

- 🧩 Miscellaneous

  - Update tool versions ([#462](https://github.com/microsoft/oxidizer/pull/462))

## [0.6.0] - 2026-06-01

- ⚠️ Breaking

  - Now requires `0.5.1` of `anyspawn`
  - Now requires `0.2.0` of `cachet_service`
  - Now requires `0.2.0` of `cachet_tier`
  - Now requires `0.3.1` of `layered`
  - Now requires `0.3.3` of `ohno`
  - Now requires `0.3.1` of `ohno_macros`
  - Now requires `0.1.3` of `recoverable`
  - Now requires `0.7.1` of `thread_aware`
  - Now requires `0.7.1` of `thread_aware_macros`
  - Now requires `0.3.1` of `tick`

- ✨ Features

  - add configurable ttl on stampede protected cache, eviction telemetry ([#454](https://github.com/microsoft/oxidizer/pull/454))

- ✔️ Tasks

  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))

## [0.5.1] - 2026-05-21

- ✨ Features

  - Add `get_or_insert_with` and `try_get_or_insert_with` methods that accept closures returning `CacheEntry<V>`, enabling per-entry TTL control on cache-miss computations.
  - Add eviction telemetry via `cache.eviction` and `cache.expired`, opt-in through `InMemoryCacheBuilder::with_eviction_telemetry` together with the new `CacheBuilder::memory_with` helper.

## [0.5.0] - 2026-05-19

- ✔️ Tasks

  - release HTTP and bytesbuf dependents
  - release thread-aware-dependent crates

## [0.4.0] - 2026-05-18

- 🔧 Maintenance

  - bump `cachet_memory` to 0.1.1

- ⚠️ Breaking

  - Simplify cachet builder return type ([#422](https://github.com/microsoft/oxidizer/pull/422))
  - Make cachet telemetry more user-friendly ([#420](https://github.com/microsoft/oxidizer/pull/420))

- ✨ Features

  - introduce a new "routing" module ([#389](https://github.com/microsoft/oxidizer/pull/389))

## [0.3.0] - 2026-05-14

- ⚠️ Breaking

  - update the `metrics` and `logs` feature APIs to use OpenTelemetry 0.32 types ([#417](https://github.com/microsoft/oxidizer/pull/417))

- ✨ Features

  - add serialization support with PostcardEncoder/PostcardCodec ([#377](https://github.com/microsoft/oxidizer/pull/377))

- ✔️ Tasks

  - enforce nightly formatting ([#407](https://github.com/microsoft/oxidizer/pull/407))
  - upgrade opentelemetry crates to 0.32.0 ([#417](https://github.com/microsoft/oxidizer/pull/417))

## [0.2.0] - 2026-05-06

- ✔️ Tasks

  - release a new version of tick crate ([#387](https://github.com/microsoft/oxidizer/pull/387))

- ♻️ Code Refactoring

  - Rename FallbackPromotionPolicy to InsertPolicy and move it to CacheWrapper instead of on the FallbackCache ([#397](https://github.com/microsoft/oxidizer/pull/397))

## [0.1.1] - 2026-04-22

- 🔧 Maintenance

  - bump `tick` to 0.2.2

## [0.1.0]

Initial release.
