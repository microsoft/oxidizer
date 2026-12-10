# Changelog

## [0.6.0] - 2026-12-09

- Breaking: Require `seismograph` `0.7` and `seismograph_rallocator` `0.7`. Applications must configure the same recorder version as their allocator.
- Update abort test detection and inherited platform dependency requirements.
- Update the local requirement for `seismograph` from `^0.6.0` to `^0.7.0`.
- Update the local requirement for `seismograph_rallocator` from `^0.6.0` to `^0.7.0`.

## [0.5.0] - 2026-11-24

- Breaking: Use backend-backed Rallocator construction and the system-default installation macro.
- Select system, snmalloc, mimalloc, or dynamic personalities.
- Record backend-aware allocation and resize telemetry.
- Update the local requirement for `seismograph` from `^0.5.0` to `^0.6.0`.
- Update the local requirement for `seismograph_rallocator` from `^0.5.0` to `^0.6.0`.

## [0.4.0] - 2026-11-06

- Breaking: Publish native allocation observations independently of recorder sessions and
  accepted event samples. Publish once per lease or requested observation round.
- Breaking: Emit allocator source schema 4. Failed allocations no longer produce allocation
  events for a null address.
- Simplify the thread-local recording fast path.
- Update the local `seismograph` requirement from `0.4.0` to `0.5.0`.
- Update the local `seismograph_rallocator` requirement from `0.4.0` to `0.5.0`.

## [0.3.1] - 2026-11-02

- Update optional dependencies for Seismograph measurements. Allocation behavior and public APIs do
  not change.
- Update the requirement for local package `seismograph` from `0.3.0` to `0.4.0`.
- Update the requirement for local package `seismograph_rallocator` from `0.3.0` to `0.4.0`.

## [0.3.0] - 2026-10-20

- Replace allocator v1 with native v4, add native macOS support, and expose cooperative Seismograph allocator state.
- Update local dependency requirements: seismograph ^0.2.0 -> 0.3.0; seismograph_rallocator ^0.2.0 -> 0.3.0.

## [0.2.0] - 2026-10-05

- ⚠️ Breaking

  - Now requires `0.2.0` of `allocation_hints`
  - Now requires `0.2.0` of `seismograph`
  - Now requires `0.2.0` of `seismograph_rallocator`

- ✨ Features

  - introduce runtime recording ([#733](https://github.com/microsoft/oxidizer/pull/733))

- 🐛 Bug Fixes

  - use paths for workspace dev-dependencies ([#758](https://github.com/microsoft/oxidizer/pull/758))
  - keep stack-grouped allocations on a single call site ([#748](https://github.com/microsoft/oxidizer/pull/748))

- ⚡ Performance

  - consolidate v1 and Seismograph improvements ([#764](https://github.com/microsoft/oxidizer/pull/764))
  - reduce runtime analysis duration ([#767](https://github.com/microsoft/oxidizer/pull/767))

- 🔄 Continuous Integration

  - complete cargo-anvil adoption ([#759](https://github.com/microsoft/oxidizer/pull/759))
  - update to cargo-anvil 0.7.0 ([#728](https://github.com/microsoft/oxidizer/pull/728))

