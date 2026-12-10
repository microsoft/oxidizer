# Changelog

## [0.6.0] - 2026-12-09

- Breaking: Require `seismograph` `0.7` for the optional `seismograph` feature. Applications must configure the same recorder version as their instrumented dependencies.
- Breaking: Add a mode type parameter to `OnceLock<T, M>` (with `Async` mode supporting `get_or_init_async` and `get_or_try_init_async`) and align its `Debug` output with `std::sync::OnceLock`.
- Add `Semaphore<M>` (with `Sync` and `Async` modes and owned permits), `AtomicWaker`, and optional `futures-sink` and `futures-stream` features implementing `Sink` and `Stream` for queue endpoints.
- Move queue channel waits to slot lists without per-wait allocation and use a lock-free atomic state word for oneshot channels.
- Record caller source locations (`#[track_caller]`) on synchronization, channel, semaphore, `AtomicWaker`, and async `OnceLock` operations, and add `bounded_lazy` and `Receiver::poll_recv`.
- Update the local requirement for `seismograph` from `^0.6.0` to `^0.7.0`.
- Update the local requirement for `thread_aware_core` from `^0.1.4` to `^0.1.5`.

## [0.5.0] - 2026-11-24

- Breaking: Require Seismograph 0.6 for the optional `seismograph` feature. Applications must configure the same recorder version as their instrumented dependencies.
- Expand deterministic contention, wakeup, timeout, cancellation, and final-owner synchronization regression coverage.
- Update the local requirement for `seismograph` from `^0.5.0` to `^0.6.0`.
- Update the local requirement for `thread_aware_core` from `^0.1.3` to `^0.1.4`.
- Update the local development requirement for `metabench` from `^0.3.0` to `^0.3.1`.

## [0.4.0] - 2026-11-06

- Breaking: Seal `MakeMutTarget`. Downstream crates can no longer implement this trait.
- Breaking: Remove the hidden public `Arc::telemetry_object_id` method.
- Update the local `seismograph` requirement from `0.4.0` to `0.5.0`.

## [0.3.1] - 2026-11-02

- Add `Notify` for blocking, timed, and async waits. It retains at most one notification permit, a
  stored right to complete a wait.
- Use `NotifyWait::enable` to register before examining work protected by separate synchronization.
  Canceling a notified wait transfers or retains its permit.
- Reduce the work needed for locks, channels, and operations that are ready to complete. Poisoning,
  timeout limits, and notification behavior do not change.
- Avoid cloning an `Arc` handle again when relocating it to a previously used destination.
- Emit Seismograph events for notification waits, waits without an available permit, and signals.
- Update the requirement for local package `seismograph` from `0.3.0` to `0.4.0`.
- Update the requirement for local package `thread_aware_core` from `0.1.2` to `0.1.3`.
- Update the development requirement for local package `metabench` from `0.2.1` to `0.3.0`.

## [0.3.0] - 2026-10-20

- Consolidate diagnostics into `performables::Error`, flatten synchronization modes, return opaque acquisition futures, and support unsized `Arc::from_std` values.
- Update local dependency requirements: seismograph ^0.2.0 -> 0.3.0; thread_aware_core ^0.1.1 -> 0.1.2; metabench ^0.2.0 -> 0.2.1.

## [0.2.0] - 2026-10-05

- ⚠️ Breaking

  - Now requires `0.2.0` of `seismograph`

- ⚡ Performance

  - consolidate v1 and Seismograph improvements ([#764](https://github.com/microsoft/oxidizer/pull/764))
  - reduce runtime analysis duration ([#767](https://github.com/microsoft/oxidizer/pull/767))

- 🔄 Continuous Integration

  - complete cargo-anvil adoption ([#759](https://github.com/microsoft/oxidizer/pull/759))

