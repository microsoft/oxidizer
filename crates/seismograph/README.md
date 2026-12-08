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

Runtime telemetry for Rust applications.

`seismograph` collects allocation, synchronization, I/O, cache, and task events
to help investigate memory use, contention, and scheduling. Crates such as
`rallocator` and `performables` provide instrumentation.

Recording is off by default, with sampling and optional backtraces to control
its cost. Events are kept in bounded per-thread buffers. Snapshots combine
those events with state supplied by registered sources, such as allocators
and runtimes.
Each snapshot resolves captured stack addresses inside the application.
The file stores available function names and source locations for offline use.
This does not require an allocator or runtime source. Missing debug information
remains unknown, and events recorded without backtraces cannot gain them later.

Producers can attach a source location to an event through
[`recorder::event::Record::location`][__link0]. Location attachment does not require
backtraces or a separate policy flag. Events store attached locations during
recording and encode each unique location once in a snapshot.

## Usage

Enable the event categories you need, run your workload, then capture a
snapshot. For ownership and synchronization events:

```rust
use seismograph::recorder::event::{EventClass, EventKind, ObjectId, Record};
use seismograph::recorder::{Configuration, Policy};

let configuration = Configuration::new().general_events(Policy::enabled());
seismograph::recorder(configuration);

// Run application code that uses instrumented libraries.
// To emit an event directly:
seismograph::record(EventClass::General, || {
    Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
});
let snapshot = seismograph::snapshot(Default::default())?;
```

Inspect saved snapshots with `seismograph view` from the
[Seismograph CLI][__link1].

## Live monitoring

Enable `monitor`, call `seismograph::monitor::Monitor::builder().start()?`, and keep the returned handle alive.
Run `seismograph monitor` to connect.

## Features

* **`monitor`**: Enables the OS-authorized local monitor server.
* **`serde`**: Enables configuration serialization and deserialization.
* **`test-util`**: Enables `monitor`, the protocol’s mock I/O controls,
  `monitor::Builder::isolated` for native tests using a temporary registry,
  and `recorder::current_thread_events` for thread-local event assertions.
  It also provides controlled snapshot construction and symbol resolution.

## Configuration files

With `serde`, omitted fields use their defaults. Serialized output includes
default values. Backtrace capture uses a Boolean. Sampling deterministically
selects approximately one in every X distinct object identities, with a
denominator from 1 through 1,048,576. Repeated events for one identity get
the same sampling decision. Buffer capacity defaults to 65,536 events per
participating thread and must be a power of two from 64 through 1,048,576.

For example, this JSON records approximately one percent of distinct object identities
for general events:

```json
{
  "general_events": {
    "enabled": true,
    "capture_backtraces": true,
    "event_sampling": 100
  }
}
```


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/seismograph">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQbagt9KRaMR_cbz-x-KjdMBckbpw3OluOi7sAbLHmYKMp6h9FhZIGCa3NlaXNtb2dyYXBoZTAuNi4w
 [__link0]: https://docs.rs/seismograph/0.6.0/seismograph/?search=recorder::event::Record::location
 [__link1]: https://crates.io/crates/seismograph_cli
