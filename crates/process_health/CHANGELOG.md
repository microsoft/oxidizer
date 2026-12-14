# Changelog

## [0.2.0] - 2026-12-09

- Breaking: Require `performables` `0.6` (with Seismograph `0.7` recorder compatibility when `performables/seismograph` instrumentation is enabled); public APIs expose types from `observed` (`0.32.0`) and `tick` (`0.11.0`).
- Split internal `ProcessState` out of `AggregatorShared` to avoid retaining the worker join handle in worker turns.
- Update inherited `futures` dependency requirement.
- Update the local requirement for `data_privacy` from `^0.13.3` to `^0.13.4`.
- Update the local requirement for `observed` from `^0.31.0` to `^0.32.0`.
- Update the local requirement for `performables` from `^0.5.0` to `^0.6.0`.
- Update the local requirement for `thread_aware` from `^0.12.3` to `^0.12.4`.
