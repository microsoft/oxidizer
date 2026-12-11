<div align="center">
 <img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="Performables Logo" width="96">

# Performables

[![crate.io](https://img.shields.io/crates/v/performables.svg)](https://crates.io/crates/performables)
[![docs.rs](https://docs.rs/performables/badge.svg)](https://docs.rs/performables)
[![MSRV](https://img.shields.io/crates/msrv/performables)](https://crates.io/crates/performables)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Shared ownership and synchronization with thread-aware runtime and
`seismograph` integration.

`performables` provides [`Arc`][__link0], mutex and reader-writer locks,
barriers, condition variables, retained notifications, semaphores, one-time
initialization, channels, and a waker slot for custom futures.
Synchronization supports blocking callers and executor-independent async
waits.

## Why use this instead of `std` or `tokio`?

The crate offers:

* **Uncontended performance.** Optimized for uncontended access, which is
  common in thread-per-core environments.
* **Allocation-free waiting.** Queue channel waits reuse their wait-list
  storage, blocking waits reuse one waker per thread, and a oneshot reply
  needs one allocation in total.
* **`seismograph` telemetry.** The optional `seismograph` feature records
  ownership, lock and semaphore contention, waits, and channel activity
  through Seismograph’s recorder. Every primitive records its events. Normal
  operations supply the events without manual instrumentation at each call
  site.
* **Thread-aware ownership.** `Arc` with [`PerThread`][__link1] or
  [`PerNuma`][__link2] implements
  [`ThreadAware`][__link3] when its pointee is
  `Send + Sync`. A thread-aware runtime can relocate the pointer to a value
  local to the destination thread or NUMA node, rather than sharing one
  process-wide value as `std::sync::Arc` does.

See [`arc`][__link4] and [`sync`][__link5] for the available types and their full APIs.

## Features

* `futures-sink`: queue [`Sender`][__link6] implements
  `futures_sink::Sink`.
* `futures-stream`: queue [`Receiver`][__link7] implements
  `futures_core::Stream`.
* `seismograph`: records telemetry through Seismograph.
* `serde`: implements `Serialize` and `Deserialize` for `Arc` and `Mutex`.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/performables">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQb8bF3UKsX8aobYl52SBWntesbTwFgtHUrOdgbtQ14xc3JbPJhYvRhcoQbLfLPIewTWIUb61o9xiQBuVkb0PjYbeMGhPcbcNty4ZJrGT9hZIKCbHBlcmZvcm1hYmxlc2UwLjYuMIJxdGhyZWFkX2F3YXJlX2NvcmVlMC4xLjU
 [__link0]: https://docs.rs/performables/0.6.0/performables/?search=arc::Arc
 [__link1]: https://docs.rs/performables/0.6.0/performables/?search=arc::PerThread
 [__link2]: https://docs.rs/performables/0.6.0/performables/?search=arc::PerNuma
 [__link3]: https://docs.rs/thread_aware_core/0.1.5/thread_aware_core/?search=ThreadAware
 [__link4]: https://docs.rs/performables/0.6.0/performables/arc/index.html
 [__link5]: https://docs.rs/performables/0.6.0/performables/sync/index.html
 [__link6]: https://docs.rs/performables/0.6.0/performables/?search=sync::channel::Sender
 [__link7]: https://docs.rs/performables/0.6.0/performables/?search=sync::channel::Receiver
