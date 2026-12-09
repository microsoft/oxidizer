// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests Tokio behavior through the public extension API.

#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

mod support;

use std::future::poll_fn;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::task::{Context as TaskContext, Poll, Wake, Waker};
use std::time::Duration;

use arty::core::{Thread, ThreadAware};
use arty::runtime::thread::Registry;
use arty::runtime::{Runtime, ThreadPool};
use arty::task::Context;
use arty_tokio::TokioCompatExt as _;
use static_assertions::assert_impl_all;
use support::{build_attachable, stop_bounded};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::runtime::{Builder, Handle};

assert_impl_all!(arty_tokio::TokioHandle: Send, Sync);
assert_impl_all!(arty_tokio::TokioCompat: Send, Sync, Unpin);

struct Sender<T>(mpsc::SyncSender<T>);

impl<T: Send> ThreadAware for Sender<T> {
    fn relocate(&mut self, _: Option<&Thread>, _: &Thread) {}
}

struct WakeCount(AtomicUsize);

impl Wake for WakeCount {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

async fn probe_tokio() -> tokio::runtime::Id {
    poll_fn(|task| {
        if let Ok(handle) = Handle::try_current() {
            return Poll::Ready(handle.id());
        }
        task.waker().wake_by_ref();
        Poll::Pending
    })
    .await
}

async fn worker_runtime_ids(cx: &Context) -> Vec<String> {
    let tasks = cx
        .control()
        .workers()
        .map(|worker| {
            cx.scheduler()
                .spawn_at(&worker, (), |()| async { Handle::current().id().to_string() })
        })
        .collect::<Vec<_>>();
    let mut contexts = Vec::with_capacity(tasks.len());
    for task in tasks {
        contexts.push(task.await.unwrap());
    }
    contexts
}

#[test]
fn builder_supports_tokio_on_every_worker() {
    let tokio = Builder::new_multi_thread().enable_all().build().unwrap();
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(2))
        .tokio_compat_with(tokio.handle())
        .build()
        .unwrap();

    let observations = runtime
        .scheduler()
        .block_on(async |cx| {
            let workers = cx.control().workers().collect::<Vec<_>>();
            let tasks = workers
                .iter()
                .map(|worker| {
                    cx.scheduler().spawn_at(worker, (), |()| async {
                        let current = Handle::try_current().is_ok();
                        let spawned = tokio::spawn(async { 40 + 2 }).await.unwrap();
                        let blocking = tokio::task::spawn_blocking(|| 6 * 7).await.unwrap();
                        (current, spawned, blocking)
                    })
                })
                .collect::<Vec<_>>();

            let mut observations = Vec::with_capacity(tasks.len());
            for task in tasks {
                observations.push(task.await.unwrap());
            }
            observations
        })
        .unwrap();

    assert_eq!(observations, vec![(true, 42, 42); 2]);
    stop_bounded(runtime);
}

#[test]
fn repeated_support_for_the_same_runtime_is_idempotent() {
    let tokio = Builder::new_multi_thread().enable_all().build().unwrap();
    let runtime = Runtime::builder()
        .tokio_compat_with(tokio.handle())
        .tokio_compat_with(tokio.handle())
        .build()
        .unwrap();

    let value = runtime
        .scheduler()
        .block_on(async |_| tokio::spawn(async { 42 }).await.unwrap())
        .unwrap();

    assert_eq!(value, 42);
    stop_bounded(runtime);
}

#[test]
fn first_builder_initialization_wins_with_different_runtimes() {
    let first = Builder::new_multi_thread().worker_threads(1).build().unwrap();
    let second = Builder::new_multi_thread().worker_threads(1).build().unwrap();
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(2))
        .tokio_compat_with(first.handle())
        .tokio_compat_with(second.handle())
        .build()
        .unwrap();

    let ids = runtime.scheduler().block_on(async |cx| worker_runtime_ids(&cx).await).unwrap();

    assert_eq!(ids, vec![first.handle().id().to_string(); 2]);
    stop_bounded(runtime);
}

#[test]
fn first_control_initialization_wins_with_different_runtimes() {
    let first = Builder::new_multi_thread().worker_threads(1).build().unwrap();
    let second = Builder::new_current_thread().build().unwrap();
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(2)).build().unwrap();

    let ids = runtime
        .scheduler()
        .block_on(async |cx| {
            cx.control().tokio_compat_with(first.handle()).await;
            cx.control().tokio_compat_with(second.handle()).await;
            worker_runtime_ids(&cx).await
        })
        .unwrap();

    assert_eq!(ids, vec![first.handle().id().to_string(); 2]);
    stop_bounded(runtime);
}

#[test]
fn owned_default_runtime_supports_tokio_tasks() {
    let runtime = Runtime::builder().tokio_compat().build().unwrap();

    let value = runtime
        .scheduler()
        .block_on(async |_| tokio::spawn(async { 42 }).await.unwrap())
        .unwrap();

    assert_eq!(value, 42);
    stop_bounded(runtime);
}

#[test]
fn owned_custom_runtime_supports_tokio_tasks() {
    let tokio = Builder::new_multi_thread().worker_threads(2).build().unwrap();
    let expected_runtime = tokio.handle().id().to_string();
    let runtime = Runtime::builder()
        .tokio_compat_with(arty_tokio::TokioHandle::from(tokio))
        .build()
        .unwrap();

    let (actual_runtime, value) = runtime
        .scheduler()
        .block_on(async |_| {
            let runtime = Handle::current().id().to_string();
            (runtime, tokio::spawn(async { 42 }).await.unwrap())
        })
        .unwrap();

    assert_eq!(actual_runtime, expected_runtime);
    assert_eq!(value, 42);
    stop_bounded(runtime);
}

#[test]
fn independent_arty_runtimes_use_independent_tokio_runtimes() {
    let first_tokio = Builder::new_multi_thread().worker_threads(1).build().unwrap();
    let first_tokio_id = first_tokio.handle().id().to_string();
    let first = Runtime::builder()
        .tokio_compat_with(arty_tokio::TokioHandle::from(first_tokio))
        .build()
        .unwrap();

    let second_tokio = Builder::new_multi_thread().worker_threads(1).build().unwrap();
    let second_tokio_id = second_tokio.handle().id().to_string();
    let second = Runtime::builder()
        .tokio_compat_with(arty_tokio::TokioHandle::from(second_tokio))
        .build()
        .unwrap();

    let first_result = first
        .scheduler()
        .block_on(async |_| (Handle::current().id().to_string(), tokio::spawn(async { 21 }).await.unwrap()))
        .unwrap();
    let second_result = second
        .scheduler()
        .block_on(async |_| (Handle::current().id().to_string(), tokio::spawn(async { 42 }).await.unwrap()))
        .unwrap();

    assert_eq!(first_result, (first_tokio_id, 21));
    assert_eq!(second_result, (second_tokio_id, 42));
    stop_bounded(first);
    stop_bounded(second);
}

#[test]
fn a_thread_that_attaches_again_uses_the_tokio_runtime_of_its_new_arty_runtime() {
    let first_tokio = Builder::new_multi_thread().worker_threads(1).build().unwrap();
    let second_tokio = Builder::new_multi_thread().worker_threads(1).build().unwrap();
    let (first, first_registry) = build_attachable(Runtime::builder().tokio_compat_with(first_tokio.handle()));
    let (second, second_registry) = build_attachable(Runtime::builder().tokio_compat_with(second_tokio.handle()));

    let inside_first = run_until_its_task_stops_the_runtime(&first_registry);
    let after_detach = Handle::try_current().is_ok();
    let inside_second = run_until_its_task_stops_the_runtime(&second_registry);

    assert_eq!(inside_first, first_tokio.handle().id());
    assert!(!after_detach);
    assert_eq!(inside_second, second_tokio.handle().id());
    stop_bounded(first);
    stop_bounded(second);
}

/// Runs a worker of `registry` on this thread. Its task returns the current Tokio
/// runtime, and then stops the Arty runtime, so that `run` returns.
fn run_until_its_task_stops_the_runtime(registry: &Registry) -> tokio::runtime::Id {
    let worker = registry.attach_worker().unwrap();
    let (id_tx, id) = mpsc::channel();
    drop(worker.context().scheduler().spawn(move |cx| async move {
        id_tx.send(Handle::current().id()).unwrap();
        cx.control().shutdown();
    }));
    worker.run();
    id.recv_timeout(Duration::from_secs(5)).unwrap()
}

#[test]
fn a_task_continues_inside_the_tokio_context_after_it_awaits_runtime_control_support() {
    let tokio = Builder::new_multi_thread().worker_threads(1).build().unwrap();
    let with_handle = Runtime::builder().build().unwrap();
    let with_default = Runtime::builder().build().unwrap();

    let supplied = with_handle
        .scheduler()
        .block_on(async |cx| {
            cx.control().tokio_compat_with(tokio.handle()).await;
            Handle::current().id()
        })
        .unwrap();
    let created = with_default
        .scheduler()
        .block_on(async |cx| {
            cx.control().tokio_compat().await;
            Handle::try_current().is_ok()
        })
        .unwrap();

    assert_eq!(supplied, tokio.handle().id());
    assert!(created);
    stop_bounded(with_handle);
    stop_bounded(with_default);
}

#[test]
fn runtime_control_support_waits_for_the_tokio_context_also_when_polled_twice_in_one_poll() {
    let runtime = Runtime::builder().build().unwrap();

    let inside = runtime
        .scheduler()
        .block_on(async |cx| {
            let mut support = pin!(cx.control().tokio_compat());
            // A parent future can poll its child again before the task returns to the worker.
            poll_fn(|task| {
                _ = support.as_mut().poll(task);
                support.as_mut().poll(task)
            })
            .await;
            Handle::try_current().is_ok()
        })
        .unwrap();

    assert!(inside);
    stop_bounded(runtime);
}

#[test]
fn runtime_control_support_waits_for_every_captured_live_worker() {
    let tokio = Builder::new_multi_thread().worker_threads(1).build().unwrap();
    let (runtime, registry) = build_attachable(Runtime::builder());
    let control = runtime.control().clone();
    let pool_worker = control.workers().next().unwrap();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();
    let (attached, worker_attached) = mpsc::sync_channel(1);
    let (run, run_worker) = mpsc::sync_channel(1);
    let (inside, observation) = mpsc::sync_channel(1);

    let worker_thread = std::thread::spawn(move || {
        let worker = registry.attach_worker().unwrap();
        drop(worker.context().scheduler().spawn(move |_| async move {
            inside.send(Handle::try_current().is_ok()).unwrap();
        }));
        attached.send(()).unwrap();
        run_worker.recv_timeout(support::TEST_TIMEOUT).unwrap();
        worker.run();
    });
    worker_attached.recv_timeout(support::TEST_TIMEOUT).unwrap();

    let mut support = pin!(control.tokio_compat_with(tokio.handle()));
    let (pool_inside, pool_observation) = mpsc::sync_channel(1);
    drop(scheduler.spawn_at(&pool_worker, Sender(pool_inside), |pool_inside| async move {
        _ = probe_tokio().await;
        pool_inside.0.send(()).unwrap();
    }));
    pool_observation.recv_timeout(support::TEST_TIMEOUT).unwrap();

    let wake_count = Arc::new(WakeCount(AtomicUsize::new(0)));
    let task_waker = Waker::from(Arc::clone(&wake_count));
    let mut task = TaskContext::from_waker(&task_waker);
    assert!(support.as_mut().poll(&mut task).is_pending());
    assert_eq!(wake_count.0.load(Ordering::Relaxed), 1);
    assert!(support.as_mut().poll(&mut task).is_pending());
    assert_eq!(wake_count.0.load(Ordering::Relaxed), 1);

    run.send(()).unwrap();
    assert!(observation.recv_timeout(support::TEST_TIMEOUT).unwrap());
    assert_eq!(wake_count.0.load(Ordering::Relaxed), 2);
    tokio.block_on(support.as_mut());

    control.shutdown();
    worker_thread.join().unwrap();
    stop_bounded(runtime);
}

#[test]
fn runtime_control_support_stops_waiting_for_a_worker_that_detaches_before_running() {
    let tokio = Builder::new_multi_thread().worker_threads(1).build().unwrap();
    let (runtime, registry) = build_attachable(Runtime::builder());
    let control = runtime.control().clone();
    let pool_worker = control.workers().next().unwrap();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();
    let (attached, worker_attached) = mpsc::sync_channel(1);
    let (detach, detach_worker) = mpsc::sync_channel(1);

    let worker_thread = std::thread::spawn(move || {
        let worker = registry.attach_worker().unwrap();
        attached.send(()).unwrap();
        detach_worker.recv_timeout(support::TEST_TIMEOUT).unwrap();
        drop(worker);
    });
    worker_attached.recv_timeout(support::TEST_TIMEOUT).unwrap();

    let mut support = pin!(control.tokio_compat_with(tokio.handle()));
    let (pool_inside, pool_observation) = mpsc::sync_channel(1);
    drop(scheduler.spawn_at(&pool_worker, Sender(pool_inside), |pool_inside| async move {
        _ = probe_tokio().await;
        pool_inside.0.send(()).unwrap();
    }));
    pool_observation.recv_timeout(support::TEST_TIMEOUT).unwrap();

    let wake_count = Arc::new(WakeCount(AtomicUsize::new(0)));
    let task_waker = Waker::from(Arc::clone(&wake_count));
    let mut task = TaskContext::from_waker(&task_waker);
    assert!(support.as_mut().poll(&mut task).is_pending());
    assert_eq!(wake_count.0.load(Ordering::Relaxed), 1);
    assert!(support.as_mut().poll(&mut task).is_pending());
    assert_eq!(wake_count.0.load(Ordering::Relaxed), 1);

    detach.send(()).unwrap();
    worker_thread.join().unwrap();
    assert_eq!(wake_count.0.load(Ordering::Relaxed), 2);
    assert!(support.as_mut().poll(&mut task).is_ready());

    stop_bounded(runtime);
}

#[test]
fn a_worker_attached_after_runtime_control_support_enters_tokio_before_its_first_task() {
    let tokio = Builder::new_multi_thread().worker_threads(1).build().unwrap();
    let (runtime, registry) = build_attachable(Runtime::builder());
    let control = runtime.control().clone();

    let mut support = pin!(control.tokio_compat_with(tokio.handle()));
    tokio.block_on(support.as_mut());
    let wake_count = Arc::new(WakeCount(AtomicUsize::new(0)));
    let task_waker = Waker::from(Arc::clone(&wake_count));
    assert!(support.as_mut().poll(&mut TaskContext::from_waker(&task_waker)).is_ready());

    let (inside, observation) = mpsc::sync_channel(1);
    let worker_thread = std::thread::spawn(move || {
        let worker = registry.attach_worker().unwrap();
        drop(worker.context().scheduler().spawn(move |cx| async move {
            inside.send(Handle::try_current().is_ok()).unwrap();
            cx.control().shutdown();
        }));
        worker.run();
    });

    assert!(observation.recv_timeout(support::TEST_TIMEOUT).unwrap());
    assert_eq!(wake_count.0.load(Ordering::Relaxed), 0);
    worker_thread.join().unwrap();
    stop_bounded(runtime);
}

#[test]
fn runtime_control_supports_tokio_on_every_worker() {
    let tokio = Builder::new_multi_thread().enable_all().build().unwrap();
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(2)).build().unwrap();

    let contexts = runtime
        .scheduler()
        .block_on(async |cx| {
            cx.control().tokio_compat_with(tokio.handle()).await;
            worker_runtime_ids(&cx).await
        })
        .unwrap();

    assert_eq!(contexts, vec![tokio.handle().id().to_string(); 2]);
    stop_bounded(runtime);
}

#[test]
fn runtime_control_default_supports_tokio_on_every_worker() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(2)).build().unwrap();

    let contexts = runtime
        .scheduler()
        .block_on(async |cx| {
            cx.control().tokio_compat().await;
            worker_runtime_ids(&cx).await
        })
        .unwrap();

    assert_eq!(contexts.len(), 2);
    assert_eq!(contexts[0], contexts[1]);
    stop_bounded(runtime);
}

#[test]
fn tokio_compat_includes_tasks_and_in_memory_io() {
    let tokio = Builder::new_multi_thread().enable_all().build().unwrap();
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(2))
        .tokio_compat_with(tokio.handle())
        .build()
        .unwrap();

    let response = runtime
        .scheduler()
        .block_on(async |_| {
            let (mut client, mut server) = tokio::io::duplex(4);
            let server = tokio::spawn(async move {
                let mut request = [0; 4];
                server.read_exact(&mut request).await.unwrap();
                assert_eq!(&request, b"ping");
                server.write_all(b"pong").await.unwrap();
            });

            client.write_all(b"ping").await.unwrap();
            let mut response = [0; 4];
            client.read_exact(&mut response).await.unwrap();
            server.await.unwrap();
            response
        })
        .unwrap();

    assert_eq!(&response, b"pong");
    stop_bounded(runtime);
}

#[test]
fn tokio_join_handles_keep_native_panic_semantics() {
    let tokio = Builder::new_multi_thread().enable_all().build().unwrap();
    let runtime = Runtime::builder().tokio_compat_with(tokio.handle()).build().unwrap();

    let error = runtime
        .scheduler()
        .block_on(async |_| tokio::spawn(async { panic!("Tokio task panic") }).await.unwrap_err())
        .unwrap();

    assert!(error.is_panic());
    stop_bounded(runtime);
}

#[test]
fn tokio_handle_debug_is_opaque() {
    let tokio = Builder::new_multi_thread().build().unwrap();
    assert_eq!(format!("{:?}", arty_tokio::TokioHandle::from(tokio.handle())), "TokioHandle { .. }");
}
