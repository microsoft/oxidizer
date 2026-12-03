<div align="center">
 <img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="Seismograph Runtime Logo" width="96">

# Seismograph Runtime

[![crate.io](https://img.shields.io/crates/v/seismograph_runtime.svg)](https://crates.io/crates/seismograph_runtime)
[![docs.rs](https://docs.rs/seismograph_runtime/badge.svg)](https://docs.rs/seismograph_runtime)
[![MSRV](https://img.shields.io/crates/msrv/seismograph_runtime)](https://crates.io/crates/seismograph_runtime)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Runtime diagnostics and task lifecycle reporting for [`seismograph`][__link0].

[`RuntimeBuilder`][__link1] creates a [`Runtime`][__link2]. Asynchronous tasks use the `Task*`
event kinds. Blocking tasks use the `BlockingTask*` event kinds. Each task
uses one handle for its complete lifecycle. Observation methods mutably borrow the
handle. [`asynchronous::Task::complete`][__link3] and [`blocking::Task::complete`][__link4]
consume it. Dropping a spawned or enqueued task records cancellation.

The recorder thread that emits materialization, poll, or blocking execution
events identifies the logical worker. The producer does not assign a second
worker identity.

## Contract

Call a lifecycle method when its named action occurs. The method records
that observation on the current recorder thread. You do not register or
pass a worker identity.

Lifecycle methods do not validate event order. They do not return errors.
They do not panic because an earlier event is missing, repeated, or out of
order. Each method records only its named observation. For example,
[`asynchronous::Task::complete`][__link5] does not record a poll finish.

[`TaskIdentity`][__link6] lets the runtime assign an identity before it records the
task. Event recording retains only events emitted after recording starts.
Runtime lifecycle reconstruction belongs to the `seismograph_model` crate.
This partial late lifecycle is intentional.

## Runtime integration

Create one [`Runtime`][__link7] during runtime startup. Keep it until runtime shutdown
completes. Create it even when the application does not start a Seismograph
monitor connection.

When an asynchronous task is spawned, call [`Runtime::async_task`][__link8]. Call
[`asynchronous::Task::enqueued`][__link9] when the task enters the executor queue.
Call [`asynchronous::Task::materialized`][__link10] on its first execution. Call
[`asynchronous::Task::poll_started`][__link11] before each poll. Call
[`asynchronous::Task::poll_finished`][__link12] after a pending poll. Call
[`asynchronous::Task::complete`][__link13] after a terminal poll.

Task creation returns `None` when runtime-task recording is off. If
recording starts for an existing executor task, create a handle before its
next recorded observation. The model accepts missing earlier events.

For blocking work, call [`Runtime::blocking_task`][__link14] at submission. Call
[`blocking::Task::enqueued`][__link15] while the queue lock supplies the queue length.
Call [`blocking::Task::started`][__link16] when execution starts. Call
[`blocking::Task::complete`][__link17] after the function returns or panics.

Keep the disabled path short. Do not add a task registry, provider callback,
mutex, clock read, or shared-reference clone to the disabled task path.

## Example

```rust
use seismograph_runtime::{Runtime, TaskIdentity, TaskOutcome, TaskProperties};

seismograph::recorder(seismograph::recorder::Configuration {
    runtime_tasks: seismograph::recorder::Policy::all(false),
    ..seismograph::recorder::Configuration::default()
});
let runtime = Runtime::builder("primary").build();
let identity = TaskIdentity::from_location(std::panic::Location::caller());
let mut task = runtime
    .async_task(identity)
    .expect("runtime task recording is enabled");
task.spawned(TaskProperties::default);
task.enqueued(0);
task.materialized();
task.poll_started();
task.poll_finished();
task.complete(TaskOutcome::Completed);
```


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/seismograph_runtime">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQbxvMnhVRwcBEbbZPsIIyDzL8bc_P2YbroxfwbRbwyCo-1NnBhZIKCa3NlaXNtb2dyYXBoZTAuNi4wgnNzZWlzbW9ncmFwaF9ydW50aW1lZTAuNi4w
 [__link0]: https://crates.io/crates/seismograph/0.6.0
 [__link1]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=RuntimeBuilder
 [__link10]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=asynchronous::Task::materialized
 [__link11]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=asynchronous::Task::poll_started
 [__link12]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=asynchronous::Task::poll_finished
 [__link13]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=asynchronous::Task::complete
 [__link14]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=Runtime::blocking_task
 [__link15]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=blocking::Task::enqueued
 [__link16]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=blocking::Task::started
 [__link17]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=blocking::Task::complete
 [__link2]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=Runtime
 [__link3]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=asynchronous::Task::complete
 [__link4]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=blocking::Task::complete
 [__link5]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=asynchronous::Task::complete
 [__link6]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=TaskIdentity
 [__link7]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=Runtime
 [__link8]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=Runtime::async_task
 [__link9]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=asynchronous::Task::enqueued
