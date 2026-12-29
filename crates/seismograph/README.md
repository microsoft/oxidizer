<div align="center">
 <img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="Seismograph Logo" width="96">

# Seismograph

[![crate.io](https://img.shields.io/crates/v/seismograph.svg)](https://crates.io/crates/seismograph)
[![docs.rs](https://docs.rs/seismograph/badge.svg)](https://docs.rs/seismograph)
[![MSRV](https://img.shields.io/crates/msrv/seismograph)](https://crates.io/crates/seismograph)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Runtime insights for Rust applications.

`seismograph` collects allocation, synchronization, I/O, cache, and task events
to help investigate memory use, contention, and scheduling. Crates such as
[`arty`][__link0], [`performables`][__link1],
and [`rallocator`][__link2] provide instrumentation.

## Recording

The preferred way to use Seismograph is through [`arty`][__link3],
which has built-in support. The example below is for manual recording and
snapshot capture:

```rust
use seismograph::recorder::{Configuration, Policy};

seismograph::recorder(Configuration::new().general_events(Policy::enabled()));
// Run application code that uses instrumented crates.
let snapshot = seismograph::snapshot(Default::default())?;
```

Inspect saved snapshots with `seismograph view` from the
[Seismograph CLI][__link4].

## Live monitoring

Enable the `monitor` feature, start the local monitor, and keep the handle alive:

```rust
let monitor = seismograph::monitor::Monitor::builder().start()?;
```

Run `seismograph monitor` from the [Seismograph CLI][__link5] to connect.

<img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/seismograph/docs/images/seismograph-monitor.png" alt="Seismograph live monitor connected to an Arty runtime, showing live event rates, connection info, and worker thread activity" />

## Features

* **`monitor`**: Enables the OS-authorized local monitor server.
* **`serde`**: Enables configuration serialization and deserialization.
* **`test-util`**: Enables `monitor`, the protocol’s mock I/O controls,
  `monitor::Builder::isolated` for native tests using a temporary registry,
  `recorder::current_thread_events` for assertions on events retained by the
  calling thread. Use snapshots for multi-thread assertions. The feature
  also provides controlled snapshot construction and symbol resolution.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/seismograph">source code</a>.
</sub>

 [__link0]: https://docs.rs/arty
 [__link1]: https://docs.rs/performables
 [__link2]: https://docs.rs/rallocator
 [__link3]: https://docs.rs/arty
 [__link4]: https://crates.io/crates/seismograph_cli
 [__link5]: https://crates.io/crates/seismograph_cli
