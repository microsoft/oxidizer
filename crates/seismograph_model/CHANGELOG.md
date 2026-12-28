# Changelog

## [0.2.0] - 2026-12-09

- Breaking: Replace `stack_id()`, `TaskLocation`, `InitialQueueWait`, `worker_id()`, `configured_workers()`, `role()`, and `processor_index()` with `CallSite`, `CallSiteKind`, `QueueTime`, `thread_id()`, and `WorkerState`.
- Breaking: Add `Semaphore` and `AtomicWaker` variants to `Family` and `Operation` (expanding `Family::PRIMITIVES` and `Operation::ALL`).
- Breaking: Public APIs expose types from `seismograph`, `seismograph_rallocator`, and `seismograph_runtime`, which move to `0.7.0`.
- Add event source-location support across model reports and hotspot analysis, add single-pass `BusyPeriod` and `ExecutorCycle` worker summaries (`BusyPeriodSummary`, `CycleSummary`), and document the utility-library notice.
- Update the local requirement for `seismograph` from `^0.6.0` to `^0.7.0`.
- Update the local requirement for `seismograph_rallocator` from `^0.6.0` to `^0.7.0`.
- Update the local requirement for `seismograph_runtime` from `^0.6.0` to `^0.7.0`.
