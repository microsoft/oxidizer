// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use seismograph::recorder::event::EventKind;
use seismograph::recorder::{Configuration, Policy};
use seismograph::snapshot::SnapshotOptions;
use seismograph_runtime::snapshot::RuntimeState;

use crate::runtime::policy::MonitorPolicy;
use crate::runtime::{Runtime, RuntimeBuilder};

struct RecorderGuard;

impl RecorderGuard {
    fn new() -> Self {
        seismograph::recorder(Configuration::default());
        Self
    }
}

impl Drop for RecorderGuard {
    fn drop(&mut self) {
        seismograph::recorder(Configuration::default());
    }
}

fn runtime(name: &str) -> Runtime {
    RuntimeBuilder::new()
        .name(name)
        .monitor(MonitorPolicy::enabled())
        .thread_pool(crate::runtime::ThreadPool::new().async_workers(1))
        .build()
        .unwrap()
}

fn events(runtime: seismograph::recorder::runtime::RuntimeId) -> Vec<seismograph::recorder::event::Event> {
    let bytes = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    seismograph::snapshot::decode(bytes.as_bytes())
        .unwrap()
        .events
        .events
        .into_iter()
        .filter(|event| event.runtime().is_some_and(|payload| payload.runtime_id == runtime))
        .collect()
}

fn runtimes() -> Vec<seismograph_runtime::snapshot::Runtime> {
    let bytes = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    let decoded = seismograph::snapshot::decode(bytes.as_bytes()).unwrap();
    let source = decoded
        .sources
        .iter()
        .find(|source| source.id == seismograph_runtime::snapshot::source::ID)
        .map(|source| seismograph_runtime::snapshot::decode(&source.data).unwrap());
    source.map_or_else(Vec::new, |source| source.runtimes)
}

#[test]
fn enabled_monitoring_registers_runtime() {
    let _monitoring = super::TEST_LOCK.lock().unwrap();
    let _recording = RecorderGuard::new();
    let runtime = runtime("registered-workers");
    let monitoring = runtime.monitoring();
    let active = monitoring.capture();

    assert_eq!(active.name, "registered-workers");
    assert_eq!(active.state, RuntimeState::Running);

    runtime.stop().unwrap();
    let stopped = monitoring.capture();
    assert_eq!(stopped.state, RuntimeState::Stopped);
}

#[test]
fn disabled_monitoring_registers_no_runtime() {
    let _monitoring = super::TEST_LOCK.lock().unwrap();
    let _recording = RecorderGuard::new();
    let runtime = Runtime::builder()
        .name("disabled-monitor")
        .monitor(MonitorPolicy::disabled())
        .build()
        .unwrap();

    let value = runtime.scheduler().block_on(async |_| 42).unwrap();
    let registered = runtimes().iter().any(|runtime| runtime.name == "disabled-monitor");
    runtime.stop().unwrap();

    assert_eq!((value, registered), (42, false));
}

#[test]
fn newly_recorded_async_tasks_emit_the_complete_lifecycle() {
    let _monitoring = super::TEST_LOCK.lock().unwrap();
    let _recording = RecorderGuard::new();
    seismograph::recorder(Configuration::default().runtime_tasks(Policy::enabled()));
    let runtime = runtime("complete-lifecycle");
    let runtime_id = runtime.monitoring().id();

    assert_eq!(runtime.scheduler().spawn_anywhere((), |_, ()| async { 42 }).join().unwrap(), 42);
    let events = events(runtime_id);

    for kind in [
        EventKind::TaskSpawned,
        EventKind::TaskPollStarted,
        EventKind::TaskPollFinished,
        EventKind::TaskCompleted,
    ] {
        assert!(events.iter().any(|event| event.kind == kind), "missing {kind:?}");
    }
    runtime.stop().unwrap();
}

#[test]
fn blocking_tasks_use_the_execution_worker_for_terminal_events() {
    let _monitoring = super::TEST_LOCK.lock().unwrap();
    let _recording = RecorderGuard::new();
    seismograph::recorder(Configuration::default().runtime_tasks(Policy::enabled()));
    let runtime = runtime("blocking-lifecycle");
    let runtime_id = runtime.monitoring().id();

    assert_eq!(runtime.scheduler().spawn_blocking(|| 42).join().unwrap(), 42);
    let events = events(runtime_id);
    let started = events.iter().find(|event| event.kind == EventKind::BlockingTaskStarted).unwrap();
    let completed = events.iter().find(|event| event.kind == EventKind::BlockingTaskCompleted).unwrap();

    assert_eq!(started.thread_id, completed.thread_id);
    runtime.stop().unwrap();
}

#[test]
fn monitored_jobs_run_both_monitored_and_unmonitored_bodies() {
    let _monitoring = super::TEST_LOCK.lock().unwrap();
    let _recording = RecorderGuard::new();
    seismograph::recorder(Configuration::default().runtime_tasks(Policy::enabled()));
    let runtime = seismograph_runtime::Runtime::builder("blocking-job-transitions").build();
    let monitoring = runtime.blocking_task(seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller()));
    let pool = crate::task::handle::JoinHandlePool::new(crate::runtime::shutdown::Shutdown::default());
    let (job, handle) = crate::runtime::threads::BlockingTask::prepare(&pool, || 1, monitoring, None);
    job.run();
    assert_eq!(futures::executor::block_on(handle).unwrap(), 1);
    let (job, handle) = crate::runtime::threads::BlockingTask::prepare(&pool, || 2, None, None);
    job.run();
    assert_eq!(futures::executor::block_on(handle).unwrap(), 2);
}

#[test]
fn dropping_a_monitored_job_records_cancellation() {
    let _monitoring = super::TEST_LOCK.lock().unwrap();
    let _recording = RecorderGuard::new();
    seismograph::recorder(Configuration::default().runtime_tasks(Policy::enabled()));
    let runtime = seismograph_runtime::Runtime::builder("blocking-job-cancellation").build();
    let identity = seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller());
    let mut monitoring = runtime.blocking_task(identity);
    if let Some(task) = &mut monitoring {
        task.spawned(seismograph_runtime::TaskProperties::default);
    }
    let pool = crate::task::handle::JoinHandlePool::new(crate::runtime::shutdown::Shutdown::default());
    let (job, _handle) = crate::runtime::threads::BlockingTask::prepare(&pool, || 1, monitoring, None);

    drop(job);

    let encoded = seismograph::snapshot(SnapshotOptions::new()).unwrap();
    let decoded = seismograph::snapshot::decode(encoded.as_bytes()).unwrap();
    assert!(
        decoded
            .events
            .events
            .into_iter()
            .any(|event| event.kind == EventKind::BlockingTaskCanceled
                && event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
    );
}
