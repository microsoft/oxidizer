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

[`RuntimeBuilder`][__link1] creates a [`Runtime`][__link2]. The runtime owns worker
registrations and creates dedicated [`asynchronous::Worker`][__link3] and
[`blocking::Worker`][__link4] handles.

Asynchronous tasks use the `Task*` event kinds. Blocking tasks use the
`BlockingTask*` event kinds. Task methods return lightweight handles when
runtime task recording is enabled. The caller records queue insertion and
moves each token through execution, poll, and outcome transitions. Dropping
an unfinished queued token records cancellation.

[`TaskIdentity`][__link5] lets the runtime assign an identity before it records the
task. Event recording retains only events emitted after recording starts.
[`model::RuntimeModel`][__link6] reconstructs runtime, worker, and task state from the
retained event ring. A task that predates recording appears only after it
emits a retained event, such as a later poll.

This partial late lifecycle is intentional. A task created while recording
is off has no `TaskSpawned`, `TaskEnqueued`, or `TaskMaterialized` event. If
recording starts later, its polls can emit `TaskReady`, `TaskPollStarted`,
and `TaskPollFinished`. The first recorded poll registers the task identity.
A terminal recorded poll then emits `TaskCompleted`, `TaskCanceled`, or
`TaskPanicked`. Cancellation outside a poll emits `TaskCanceled` only after
at least one poll was recorded. A task that ends before its first recorded
poll emits no lifecycle events. Integrations must not invent the missing
creation events.

## Runtime integration

Create one [`Runtime`][__link7] during runtime startup. Keep it until all runtime
workers stop. Create it even when the application does not start a
Seismograph monitor connection.

Create one [`asynchronous::Worker`][__link8] on each asynchronous worker thread.
Create one [`blocking::Worker`][__link9] on each blocking worker thread. Store each
worker in thread-local runtime state and borrow it for lifecycle callbacks.
Do not clone a worker for each callback.

The runtime integration must pair each executor task identity with its
lifecycle token and pass that token only to workers from the same
[`Runtime`][__link10]. This crate intentionally does not check these invariants during
attachment, activation, polling, or blocking execution. A mismatch is an
integration defect and can attribute events to the wrong task or runtime.
Do not add runtime checks to these transitions. The checks add hot-path work
and cannot repair an invalid integration.

When an asynchronous task is spawned, call [`Runtime::async_task`][__link11] with its
identity and a closure that returns [`TaskProperties`][__link12]. The properties
record the body size, origin worker, and parent in the spawn event. The
runtime calls the closure only when it records the task. The method returns `None` when
runtime-task recording is disabled. Move the handle with the task and call
[`asynchronous::TaskHandle::enqueued`][__link13] when the task enters the executor
queue.

Pass the resulting optional [`asynchronous::QueuedTask`][__link14] into the executor.
On the first poll, call [`asynchronous::QueuedTask::activated`][__link15] and then
[`asynchronous::Task::poll_started`][__link16]. After every poll, call
[`asynchronous::Poll::finished`][__link17] with `None` for a pending poll or with the
terminal outcome.

If a task has no queued handle, keep a dormant executor state. When a later
poll starts, create an active token with [`asynchronous::Task::unrecorded`][__link18].
This records the new poll without inventing queue or activation events.
Read [`asynchronous::Worker::is_recording`][__link19] once at the start of an executor
cycle. Select a recorded or silent poll loop for the full cycle. The silent
loop must transform task state without recorder checks or clock reads.

For blocking work, call [`Runtime::blocking_task`][__link20] at submission. Pass a
closure that returns [`TaskProperties`][__link21] with the origin worker and parent.
Then call [`blocking::TaskHandle::enqueued`][__link22] while the queue lock supplies
the queue length. Call
[`blocking::QueuedTask::started`][__link23] when a worker removes the job, and call
[`blocking::Execution::finished`][__link24] after the function returns or panics.

Call [`asynchronous::Worker::parked`][__link25] before an asynchronous worker waits,
and call [`asynchronous::Worker::unparked`][__link26] after it wakes. Apply the same
rule to blocking workers. Call [`Runtime::stopping`][__link27] when shutdown starts,
and call [`Runtime::stop`][__link28] after all workers stop.

Keep the disabled path short. Runtime and worker handles are always present,
but task handles are optional. Do not add a task registry, provider callback,
mutex, clock read, or shared-reference clone to the disabled task path.

## Example

```rust
use seismograph_runtime::{
    Runtime, TaskIdentity, TaskOutcome, TaskProperties, WorkerMetadata, WorkerRole,
};

seismograph::recorder(seismograph::recorder::Configuration {
    runtime_tasks: seismograph::recorder::Policy::all(false),
    ..seismograph::recorder::Configuration::default()
});
let runtime = Runtime::builder("primary").configured_workers(1).build();
let worker = runtime.async_worker(WorkerMetadata::new(WorkerRole::Core));
let identity = TaskIdentity::from_location(std::panic::Location::caller());
let queued = runtime
    .async_task(identity, TaskProperties::default)
    .unwrap()
    .enqueued(0);
let task = queued.activated(&worker);
let poll = task.poll_started(&worker);
assert!(poll.finished(Some(TaskOutcome::Completed)).is_none());
```


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/seismograph_runtime">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQbnaHgXqGeFhMby-Qc5GXz014bESPzCEIjvsAbLppG9ejPmDhhZIKCa3NlaXNtb2dyYXBoZTAuNi4wgnNzZWlzbW9ncmFwaF9ydW50aW1lZTAuNi4w
 [__link0]: https://crates.io/crates/seismograph/0.6.0
 [__link1]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=RuntimeBuilder
 [__link10]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=Runtime
 [__link11]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=Runtime::async_task
 [__link12]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=TaskProperties
 [__link13]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=asynchronous::TaskHandle::enqueued
 [__link14]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=asynchronous::QueuedTask
 [__link15]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=asynchronous::QueuedTask::activated
 [__link16]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=asynchronous::Task::poll_started
 [__link17]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=asynchronous::Poll::finished
 [__link18]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=asynchronous::Task::unrecorded
 [__link19]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=asynchronous::Worker::is_recording
 [__link2]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=Runtime
 [__link20]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=Runtime::blocking_task
 [__link21]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=TaskProperties
 [__link22]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=blocking::TaskHandle::enqueued
 [__link23]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=blocking::QueuedTask::started
 [__link24]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=blocking::Execution::finished
 [__link25]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=asynchronous::Worker::parked
 [__link26]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=asynchronous::Worker::unparked
 [__link27]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=Runtime::stopping
 [__link28]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=Runtime::stop
 [__link3]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=asynchronous::Worker
 [__link4]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=blocking::Worker
 [__link5]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=TaskIdentity
 [__link6]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=model::RuntimeModel
 [__link7]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=Runtime
 [__link8]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=asynchronous::Worker
 [__link9]: https://docs.rs/seismograph_runtime/0.6.0/seismograph_runtime/?search=blocking::Worker
