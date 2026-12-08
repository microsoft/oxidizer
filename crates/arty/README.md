<div align="center">
 <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/arty/logo.png" alt="Arty Logo" width="96">

# Arty

[![crate.io](https://img.shields.io/crates/v/arty.svg)](https://crates.io/crates/arty)
[![docs.rs](https://docs.rs/arty/badge.svg)](https://docs.rs/arty)
[![MSRV](https://img.shields.io/crates/msrv/arty)](https://crates.io/crates/arty)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

A thread-aware, extensible, performant runtime for async applications.

Arty is:

* **fast** - steady-state local spawns avoid heap allocations and cross-thread contention.
* **thread-per-core** - tasks never move between threads, and workers can be pinned to cores.
* **modular** - bring your own [thread pool][__link0],
  [event hooks][__link1], and [I/O drivers][__link2], and they fit right in.
* **explicit** - clocks, spawning, and I/O are passed via [`Context`][__link3] instead of
  ambient globals.
* **Tokio compatible** - host a companion Tokio runtime via [`arty_tokio`][__link4]
  so existing code “just works”.

It does this by running an independent, single-threaded executor on each worker thread instead
of work-stealing across a shared pool. Because a task stays on one thread for its entire life,
futures can keep thread-local and non-[`Send`][__link5] state across awaits, and each worker owns its
own task storage, timers, and I/O drivers. When a value moves between workers, it can implement
[`ThreadAware`][__link6] to update its state for the receiving thread or NUMA node,
a process called relocation.

## Quickstart

```sh
cargo add arty
```

```rust
use arty::task::{Context, JoinError};

#[arty::main]
async fn main(cx: Context) -> Result<(), JoinError> {
    let answer = cx.scheduler().spawn(async |_| 6 * 7).await?;
    println!("{answer}");
    Ok(())
}
```

[`main`][__link7] starts the runtime and stops it when `main` returns. Shutdown cancels pending tasks, so
await child tasks before you return. Use [`Scheduler`][__link8] to
[`spawn`][__link9] tasks on the same worker.

## Modules

* [`runtime`][__link10] creates, configures, and stops a runtime.
* [`task`][__link11] starts tasks, selects their workers, and receives their results.
* [`time`][__link12] provides clocks, delays, and simulated time in tests.
* [`io`][__link13] connects I/O libraries to the runtime.
* [`core`][__link14] describes workers and relocation.

## Features

* `rt` (default) enables the [`runtime`][__link15], [`task`][__link16], and [`io`][__link17] modules.
* `macros` (default) enables [`main`][__link18], [`test`][__link19], and `rt`.
* `test-util` enables testing utilities such as [`ClockControl`][__link20].
  Enable it only in dev-dependencies.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/arty">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQb8bF3UKsX8aobYl52SBWntesbTwFgtHUrOdgbtQ14xc3JbPJhYvRhcoQbz5_SynxBCFIb7MtnrL32aygbKj8txR2aWb8bg_DuZynng0RhZIKCZGFydHllMC43LjCCa2FydHlfbWFjcm9zZTAuNy4w
 [__link0]: https://docs.rs/arty/0.7.0/arty/?search=runtime::thread::Pool
 [__link1]: https://docs.rs/arty/0.7.0/arty/?search=runtime::hook
 [__link10]: https://docs.rs/arty/0.7.0/arty/runtime/index.html
 [__link11]: https://docs.rs/arty/0.7.0/arty/task/index.html
 [__link12]: https://docs.rs/arty/0.7.0/arty/time/index.html
 [__link13]: https://docs.rs/arty/0.7.0/arty/io/index.html
 [__link14]: https://docs.rs/arty/0.7.0/arty/core/index.html
 [__link15]: https://docs.rs/arty/0.7.0/arty/runtime/index.html
 [__link16]: https://docs.rs/arty/0.7.0/arty/task/index.html
 [__link17]: https://docs.rs/arty/0.7.0/arty/io/index.html
 [__link18]: https://docs.rs/arty_macros/0.7.0/arty_macros/?search=main
 [__link19]: https://docs.rs/arty_macros/0.7.0/arty_macros/?search=test
 [__link2]: https://docs.rs/arty/0.7.0/arty/io/index.html
 [__link20]: https://docs.rs/arty/0.7.0/arty/?search=time::ClockControl
 [__link3]: https://docs.rs/arty/0.7.0/arty/?search=task::Context
 [__link4]: https://docs.rs/arty_tokio
 [__link5]: https://doc.rust-lang.org/stable/std/marker/trait.Send.html
 [__link6]: https://docs.rs/arty/0.7.0/arty/?search=core::ThreadAware
 [__link7]: https://docs.rs/arty_macros/0.7.0/arty_macros/?search=main
 [__link8]: https://docs.rs/arty/0.7.0/arty/?search=task::Scheduler
 [__link9]: https://docs.rs/arty/0.7.0/arty/?search=task::Scheduler::spawn
