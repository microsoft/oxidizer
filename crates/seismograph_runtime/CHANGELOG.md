# Changelog

## [0.7.0] - 2026-12-02

- Breaking: Replace `register_runtime` and `RuntimeMetadata` with `RuntimeBuilder` and `Runtime`.
- Breaking: Replace the old `task` and `worker` modules with task lifecycle tokens and `TaskIdentity`.
- Breaking: Reconstruct task state from retained events instead of collecting current task snapshots.
- Handle partial task lifecycles recorded after task creation without inventing creation events.
- Keep task paths lightweight when recording is disabled.
- Update the local requirement for `seismograph` from `^0.6.0` to `^0.7.0`.

## [0.6.0] - 2026-11-24

- Breaking: Read only wire version 1 and runtime source schema 9.
- Add task-size availability, running-worker attribution, and deterministic capture timeout controls.
- Update the local requirement for `seismograph` from `^0.5.0` to `^0.6.0`.
- Update the local requirement for `tick` from `^0.9.1` to `^0.10.0`.

## [0.5.0] - 2026-11-06

- Breaking: Replace per-task diagnostic registration and lifetime counters with bounded
  requests to native task providers. Remove `TaskHandle` instrumentation APIs.
- Add `RuntimeHandle::capture` and `CaptureOptions` for collection limits, timeouts, and
  optional poll-measurement windows.
- Breaking: Make task creation times optional, remove source-derived creation stacks,
  and report task collection availability and measurement scope explicitly.
- Breaking: Emit runtime source schema 8. Continue reading schemas 2 through 6 and 8.
- Remove the `backtrace` requirement.
- Breaking: Public APIs expose types from packages with incompatible releases:
  `seismograph`.
- Update the local `seismograph` requirement from `0.4.0` to `0.5.0`.
- Add the local `tick` requirement at `0.9.1`.

## [0.4.0] - 2026-11-02

- Store live tasks by task ID so removing a completed task no longer requires a scan of every live
  task. Snapshots remain sorted by task ID.
- Update the Seismograph dependency to use the 0.4.0 packages.
- Update the requirement for local package `seismograph` from `0.3.0` to `0.4.0`.

## [0.3.0] - 2026-10-20

- The public API exposes types from `seismograph`; upgrading to its incompatible release changes those public type identities.
- Update local dependency requirements: seismograph ^0.2.0 -> 0.3.0.

## [0.2.0] - 2026-10-05

- ⚠️ Breaking

  - Now requires `0.2.0` of `seismograph`

- ⚡ Performance

  - consolidate v1 and Seismograph improvements ([#764](https://github.com/microsoft/oxidizer/pull/764))
  - reduce runtime analysis duration ([#767](https://github.com/microsoft/oxidizer/pull/767))

- 🔄 Continuous Integration

  - complete cargo-anvil adoption ([#759](https://github.com/microsoft/oxidizer/pull/759))
