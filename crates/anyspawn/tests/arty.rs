// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg(not(miri))]
// pure safe anyspawn-to-arty adapter integration is covered natively and under cargo careful; anyspawn's other integration suites (handle, spawner, spawner_selection, types) and arty's unit and core integration suites cover Miri.
#![allow(missing_docs, reason = "test code")]
#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

testing_aids::init_tracing!();

use std::error::Error as _;
use std::future;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, ThreadId};
use std::time::Duration;

use anyspawn::{JoinHandle, Spawner};
use arty::runtime::hook::{HookFn, TaskPanic, TaskSpawn};
use arty::runtime::thread::{BlockingTask, Error, Pool, Registry, RemoteRequest, RemoteTask};
use arty::runtime::{Runtime, ThreadPool};
use futures::future::join_all;
use thread_aware::{Thread, ThreadAware, Unaware};

static_assertions::assert_impl_all!(Spawner: Send, Sync, ThreadAware);

// This is a generous scheduling allowance for ordering checks, not an API completion-time guarantee.
const TEST_TIMEOUT: Duration = Duration::from_secs(10);

struct RelocationProbe(Option<ThreadId>);

impl ThreadAware for RelocationProbe {
    fn relocate(&mut self, _source: Option<&Thread>, destination: &Thread) {
        self.0 = Some(destination.id());
    }
}

fn runtime_and_spawner() -> (Runtime, Spawner) {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();
    let spawner = Spawner::new_arty(scheduler);
    (runtime, spawner)
}

#[test]
fn arty_spawn_and_clone_dispatch_tasks() {
    let (runtime, spawner) = runtime_and_spawner();
    let clone = spawner.clone();

    let original_result = futures::executor::block_on(spawner.spawn(async { String::from("original") })).unwrap();
    let clone_result = futures::executor::block_on(clone.spawn(async { String::from("clone") })).unwrap();

    assert_eq!((original_result.as_str(), clone_result.as_str()), ("original", "clone"));
    let task_error = futures::executor::block_on(spawner.spawn(async { Err::<(), _>("task failed") })).unwrap();
    assert_eq!(task_error, Err("task failed"));
    runtime.stop().unwrap();
}

#[test]
fn arty_spawn_methods_preserve_the_callers_source_location() {
    let locations = Arc::new(Mutex::new(Vec::new()));
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(HookFn::<TaskSpawn, _>::new(Unaware(Arc::clone(&locations)), |event, locations| {
            locations.lock().unwrap().push(format!("{event:?}"));
            Ok(())
        }))
        .build()
        .unwrap();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();
    let plain = Spawner::new_arty(scheduler.clone());
    #[cfg(not(feature = "observed"))]
    let spawners = [plain];
    #[cfg(feature = "observed")]
    let spawners = [
        plain,
        Spawner::builder_arty(scheduler)
            .sink(observed::Sink::builder("caller_tracking").build())
            .build(),
    ];

    for spawner in spawners {
        locations.lock().unwrap().clear();
        let spawn_line = line!() + 1;
        let task = spawner.spawn(async {});
        futures::executor::block_on(task).unwrap();
        let anywhere_line = line!() + 1;
        let task = spawner.spawn_anywhere((), |()| async {});
        futures::executor::block_on(task).unwrap();

        let observed = locations.lock().unwrap();
        assert_eq!(observed.len(), 2);
        for (event, line) in observed.iter().zip([spawn_line, anywhere_line]) {
            assert!(event.contains(&format!("file: {:?}, line: {line},", file!())), "{event}");
        }
    }
    runtime.stop().unwrap();
}

#[test]
fn dropping_arty_join_handle_does_not_cancel_task() {
    let (runtime, spawner) = runtime_and_spawner();
    let (sender, receiver) = std::sync::mpsc::channel();
    let (release, released) = futures::channel::oneshot::channel();

    let handle = spawner.spawn(async move {
        released.await.unwrap();
        sender.send(42).unwrap();
    });
    drop(handle);
    release.send(()).unwrap();

    assert_eq!(receiver.recv_timeout(TEST_TIMEOUT).unwrap(), 42);
    runtime.stop().unwrap();
}

#[test]
fn arty_spawn_anywhere_returns_thread_aware_output() {
    let (runtime, spawner) = runtime_and_spawner();

    let result = futures::executor::block_on(spawner.spawn_anywhere(21_u32, |value| async move { value * 2 })).unwrap();

    assert_eq!(result, 42);
    runtime.stop().unwrap();
}

#[test]
fn arty_relocation_round_trip_rebinds_to_destination_worker() {
    if many_cpus::SystemHardware::current().processors().len() < 2 {
        return;
    }
    let runtime_a = Runtime::builder().thread_pool(ThreadPool::new().async_workers(2)).build().unwrap();
    let (mut spawner, source, destination) = runtime_a
        .scheduler()
        .block_on(async |cx| {
            let source = cx.thread().clone();
            let scheduler = cx.scheduler().clone();
            let threads =
                join_all((0..2).map(|_| scheduler.spawn_anywhere(cx.clone(), |worker| async move { worker.thread().clone() }))).await;
            let destination = threads.into_iter().map(Result::unwrap).find(|thread| thread != &source).unwrap();
            (Spawner::new_arty(scheduler), source, destination)
        })
        .unwrap();
    let original = spawner.clone();

    let runtime_b = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
    let foreign = runtime_b.scheduler().block_on(async |cx| cx.thread().clone()).unwrap();

    spawner.relocate(Some(&source), &foreign);
    spawner.relocate(Some(&foreign), &destination);
    let original_worker = futures::executor::block_on(original.spawn(async { thread::current().id() })).unwrap();
    let relocated_worker = futures::executor::block_on(spawner.spawn(async { thread::current().id() })).unwrap();

    assert_eq!((original_worker, relocated_worker), (source.id(), destination.id()));
    runtime_b.stop().unwrap();
    runtime_a.stop().unwrap();
}

#[test]
fn arty_spawn_anywhere_relocates_payload_before_factory() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();
    let spawner = Spawner::new_arty(scheduler);

    let relocated = futures::executor::block_on(spawner.spawn_anywhere(RelocationProbe(None), |probe| async move {
        probe.0 == Some(thread::current().id())
    }))
    .unwrap();

    assert!(relocated);
    runtime.stop().unwrap();
}

#[test]
fn arty_spawn_blocking_returns_output() {
    let (runtime, spawner) = runtime_and_spawner();

    let result = futures::executor::block_on(spawner.spawn_blocking(|| 6 * 7)).unwrap();

    assert_eq!(result, 42);
    runtime.stop().unwrap();
}

#[test]
fn arty_task_panics_return_join_errors() {
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(TaskPanic::ignore())
        .build()
        .unwrap();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();
    let spawner = Spawner::new_arty(scheduler);
    let handles: [JoinHandle<()>; 3] = [
        spawner.spawn(async { panic!("async task failed") }),
        spawner.spawn_anywhere((), |()| async { panic!("anywhere task failed") }),
        spawner.spawn_blocking(|| panic!("blocking task failed")),
    ];
    for handle in handles {
        let error = futures::executor::block_on(handle).unwrap_err();
        assert!(error.is_panic());
        assert!(!error.is_cancelled());
        assert!(error.source().unwrap().downcast_ref::<arty::task::JoinError>().unwrap().is_panic());
        assert!(error.to_string().contains("task panicked"));
    }
    runtime.stop().unwrap();
}

#[test]
fn arty_shutdown_cancels_pending_task() {
    let (runtime, spawner) = runtime_and_spawner();
    let (started, task_started) = std::sync::mpsc::channel();
    let handle = spawner.spawn(async move {
        started.send(()).unwrap();
        future::pending::<()>().await;
    });
    task_started.recv_timeout(TEST_TIMEOUT).unwrap();
    runtime.stop().unwrap();

    let error = futures::executor::block_on(handle).unwrap_err();

    assert!(error.is_cancelled());
    assert!(!error.is_panic());
    assert!(
        error
            .source()
            .unwrap()
            .downcast_ref::<arty::task::JoinError>()
            .unwrap()
            .is_shutdown()
    );
}

/// A `ThreadPool` that also gives its registry to the test, so that the test thread can attach.
struct Attachable(ThreadPool, Arc<OnceLock<Registry>>);

impl Pool for Attachable {
    fn start(&self, registry: &Registry) -> Result<(), Error> {
        _ = self.1.set(registry.clone());
        self.0.start(registry)
    }

    fn submit_remote(&self, task: RemoteTask) {
        self.0.submit_remote(task);
    }

    fn request_remote(&self, request: &RemoteRequest<'_>) -> Option<RemoteTask> {
        self.0.request_remote(request)
    }

    fn execute_blocking(&self, task: BlockingTask) {
        self.0.execute_blocking(task);
    }
}

#[test]
fn arty_worker_detach_cancels_pending_task() {
    let registry = Arc::new(OnceLock::new());
    let runtime = Runtime::builder()
        .thread_pool(Attachable(ThreadPool::new(), Arc::clone(&registry)))
        .build()
        .unwrap();
    let worker = registry.get().unwrap().attach_worker().unwrap();
    let spawner = Spawner::new_arty(worker.context().scheduler().clone());
    let handle = spawner.spawn(future::pending::<()>());

    drop(worker);

    let error = futures::executor::block_on(handle).unwrap_err();
    assert!(error.is_cancelled());
    assert!(!error.is_panic());
    let source = error.source().unwrap().downcast_ref::<arty::task::JoinError>().unwrap();
    assert!(source.is_cancelled());
    assert!(!source.is_shutdown());
    runtime.stop().unwrap();
}

#[test]
fn arty_scheduler_does_not_keep_runtime_alive() {
    let (runtime, spawner) = runtime_and_spawner();
    runtime.stop().unwrap();

    let handle = spawner.spawn(async { 42 });
    let error = futures::executor::block_on(handle).unwrap_err();

    assert!(error.is_cancelled());
    assert!(!error.is_panic());
    assert!(error.to_string().contains("runtime is shutting down"));
}

#[test]
fn arty_spawner_debug_names_the_runtime() {
    let (runtime, spawner) = runtime_and_spawner();

    let debug = format!("{spawner:?}");

    assert_eq!(debug, "Spawner(\"arty\")");
    runtime.stop().unwrap();
}

#[test]
fn arty_builder_preserves_the_worker_association() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
    let (scheduler, expected) = runtime
        .scheduler()
        .block_on(async |cx| (cx.scheduler().clone(), thread::current().id()))
        .unwrap();
    let builder = Spawner::builder_arty(scheduler);
    assert!(format!("{builder:?}").contains("arty"));
    for spawner in [builder.clone().build(), builder.build()] {
        assert_eq!(
            futures::executor::block_on(spawner.spawn(async { thread::current().id() })).unwrap(),
            expected
        );
        assert_eq!(
            futures::executor::block_on(spawner.spawn_anywhere(21_u32, |value| async move { value * 2 })).unwrap(),
            42
        );
        assert_eq!(futures::executor::block_on(spawner.spawn_blocking(|| 6 * 7)).unwrap(), 42);
    }
    runtime.stop().unwrap();
}
