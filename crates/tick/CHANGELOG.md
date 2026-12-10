# Changelog

## [0.11.0] - 2026-12-09

- Breaking: Require `performables` `0.6` (with Seismograph `0.7` recorder compatibility when `performables/seismograph` instrumentation is enabled).
- Declare required features on integration test targets and update inherited workspace dependency requirements.
- Update the local requirement for `performables` from `^0.5.0` to `^0.6.0`.
- Update the local requirement for `thread_aware` from `^0.12.3` to `^0.12.4`.

## [0.10.0] - 2026-11-24

- Breaking: Remove legacy formatting wrappers, SystemTimeExt, and fast-instant configuration.
- Add coarse stopwatch construction and running-state controls with start, stop, reset, and restart.
- Update the local requirement for `performables` from `^0.4.0` to `^0.5.0`.
- Update the local requirement for `thread_aware` from `^0.12.2` to `^0.12.3`.

## [0.9.1] - 2026-11-06

- Update published local dependency requirements. No direct source change.
- Update the local `performables` requirement from `0.3.1` to `0.4.0`.

## [0.9.0] - 2026-11-02

- Breaking: Replace `PeriodicTimer` with `Timer`. Await `Timer::next` for a `TimerTick`, then use
  `observed_at` to read when the tick completed.
- Breaking: If your application needs a stream, adapt `Timer::next` in application code. The timer
  no longer implements `Stream`.
- Breaking: Replace `InactiveClock::default` with `InactiveClock::new_isolated` and use `Timeout<F>`
  instead of `Timeout<F, D>`.
- Breaking: Use `Result<T, tick::Error>` instead of the removed `tick::Result`.
- Add `Error::is_timeout`, `Error::is_out_of_range`, and captured backtraces, which show the calls
  that led to an error.
- Identify unsupported timestamp ranges without matching error text.
- Timers keep their deadlines when callers cancel waits. When the waiting task changes, the timer
  replaces its registered waker, the callback that requests task execution.
- Handle races between replacing a waker and timer completion.
- Wake tasks and drop replaced wakers after releasing clock locks. Their callbacks can then call
  clock operations without deadlocking.
- Advance system timers in batches stored on the stack, without heap allocation. Set controlled time
  under one lock.
- Update the requirement for local package `performables` from `0.3.0` to `0.3.1`.
- Update the requirement for local package `thread_aware` from `0.12.1` to `0.12.2`.
- Update the requirement for `tokio` from `1.48.0` to `1.53.3`.
- Update the development requirement for `tokio` from `1.48.0` to `1.53.3`.

## [0.8.0] - 2026-10-20

- Make timer drivers deadline-driven and require an owner `Waker` when activating an inactive clock.
- Update local dependency requirements: performables ^0.2.0 -> 0.3.0; thread_aware ^0.12.0 -> 0.12.1.

## [0.7.1] - 2026-10-05

- 🔧 Maintenance

  - Now requires `0.2.0` of `performables`

- ⚡ Performance

  - consolidate v1 and Seismograph improvements ([#764](https://github.com/microsoft/oxidizer/pull/764))

- 🔄 Continuous Integration

  - complete cargo-anvil adoption ([#759](https://github.com/microsoft/oxidizer/pull/759))

## [0.7.0] - 2026-09-10

### Maintenance

- Now requires `0.12.0` of `thread_aware`

### Breaking

- adopt thread_aware_core across workspace ([#721](https://github.com/microsoft/oxidizer/pull/721))

## [0.6.0] - 2026-08-27

- ⚠️ Breaking

  - partition relocation storage per affinity ([#681](https://github.com/microsoft/oxidizer/pull/681))
  - Now requires `0.11.0` of `thread_aware`

- ✨ Features

  - add configurable fast instant retrieval ([#648](https://github.com/microsoft/oxidizer/pull/648))

- 🐛 Bug Fixes

  - declare dependency features where the API is used ([#659](https://github.com/microsoft/oxidizer/pull/659))

- ⚡ Performance

  - avoid allocations when deserializing timestamps ([#654](https://github.com/microsoft/oxidizer/pull/654))

## [0.5.0] - 2026-08-09

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))

- ⚠️ Breaking

  - validate fmt values at construction, drop cross-format conversions ([#614](https://github.com/microsoft/oxidizer/pull/614))
  - Now requires `0.4.0` of `ohno`
  - Now requires `0.9.0` of `thread_aware`

- ✨ Features

  - add EcmaScript timestamp format ([#612](https://github.com/microsoft/oxidizer/pull/612))

## [0.4.0] - 2026-07-07

- ⚠️ Breaking

  - Now requires `0.8.0` of `thread_aware`

- ✨ Features

  - add SimpleClock for driver-free time retrieval ([#537](https://github.com/microsoft/oxidizer/pull/537))
  - enable and enforce unreachable_pub lint ([#493](https://github.com/microsoft/oxidizer/pull/493))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release a new version of tick crate (and dependents) ([#542](https://github.com/microsoft/oxidizer/pull/542))
  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))
  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.3.6] - 2026-07-01

- ✨ Features

  - add SimpleClock for driver-free time retrieval ([#537](https://github.com/microsoft/oxidizer/pull/537))
  - enable and enforce unreachable_pub lint ([#493](https://github.com/microsoft/oxidizer/pull/493))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))
  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.3.5] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.7.5` of `thread_aware`

- ✨ Features

  - enable and enforce unreachable_pub lint ([#493](https://github.com/microsoft/oxidizer/pull/493))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.3.4] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.7.4` of `thread_aware`
  - Now requires `0.7.4` of `thread_aware_macros`
  - Now requires `0.7.3` of `thread_aware_macros_impl`

## [0.3.3] - 2026-06-04

- 🔧 Maintenance

  - bump `thread_aware` to 0.7.3 (includes derive macro updates via `thread_aware_macros_impl` 0.7.2)

## [0.3.2] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.7.2` of `thread_aware`
  - Now requires `0.7.2` of `thread_aware_macros`
  - Now requires `0.7.1` of `thread_aware_macros_impl`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))

- 🐛 Bug Fixes

  - examples collision ([#455](https://github.com/microsoft/oxidizer/pull/455))

- ✔️ Tasks

  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))
  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))

- 🧩 Miscellaneous

  - Update tool versions ([#462](https://github.com/microsoft/oxidizer/pull/462))

## [0.3.1] - 2026-06-01

- 🔧 Maintenance

  - Now requires `0.7.1` of `thread_aware`
  - Now requires `0.7.1` of `thread_aware_macros`

- 🐛 Bug Fixes

  - examples collision ([#455](https://github.com/microsoft/oxidizer/pull/455))

- ✔️ Tasks

  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))

## [0.3.0] - 2026-05-11

- ⚠️ Breaking

  - new major version of `thread_aware` ([#403](https://github.com/microsoft/oxidizer/pull/403))

## [0.2.2] - 2026-04-22

- 🐛 Bug Fixes

  - fix `Clock` on Tokio no longer ticking after relocation across threads ([#386](https://github.com/microsoft/oxidizer/pull/386))

## [0.2.1] - 2026-02-27

- ✨ Features

  - custom `Debug` implementation for `Clock` and `ClockControl` ([#275](https://github.com/microsoft/oxidizer/pull/275))

## [0.2.0] - 2026-02-13

- ✨ Features

  - implement thread_aware in tick ([#255](https://github.com/microsoft/oxidizer/pull/255))
  - rename `MIN` to `UNIX_EPOCH` ([#262](https://github.com/microsoft/oxidizer/pull/262))

## [0.1.2] - 2026-01-05

- ✨ Features

  - implement display extension for SystemTime

## [0.1.1] - 2025-12-29

- 🐛 Bug Fixes

  - handle timestamps before Unix epoch in ISO8601 formatting

## [0.1.0] - 2025-12-16

- ✨ Features

  - introduce tick crate ([#106](https://github.com/microsoft/oxidizer/pull/106))

- ✔️ Tasks

  - update Rust version and fix the build ([#139](https://github.com/microsoft/oxidizer/pull/139))
