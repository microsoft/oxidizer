// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::{Arc, OnceLock, mpsc};

use arty::runtime::threads::{BlockingTask, Pool, RemoteTask, ThreadError, ThreadRegistry, WorkRequest};
use arty::runtime::{Runtime, RuntimeBuilder, RuntimeControl, ThreadPool};
use arty::task::{Context, JoinError, JoinHandle};
use testing_aids::TEST_TIMEOUT;

/// A thread pool that also gives its registry to the test, so that a test thread can attach.
///
/// The inner pool decides where placed tasks run. A `ThreadPool` gives them only to
/// the threads that it started, so an attached test thread runs only the tasks that
/// start on it or that name it.
struct Attachable<P> {
    pool: P,
    registry: Arc<OnceLock<ThreadRegistry>>,
}

impl<P: Pool> Pool for Attachable<P> {
    fn start(&self, registry: &ThreadRegistry) -> Result<(), ThreadError> {
        _ = self.registry.set(registry.clone());
        self.pool.start(registry)
    }

    fn submit_remote(&self, task: RemoteTask) {
        self.pool.submit_remote(task);
    }

    fn request_remote(&self, request: &WorkRequest<'_>) -> Option<RemoteTask> {
        self.pool.request_remote(request)
    }

    fn execute_blocking(&self, task: BlockingTask) {
        self.pool.execute_blocking(task);
    }
}

/// Builds a runtime with `pool`, and returns it with its thread registry.
pub(crate) fn build_attachable<P: Pool>(builder: RuntimeBuilder, pool: P) -> (Runtime, ThreadRegistry) {
    let registry = Arc::new(OnceLock::new());
    let runtime = builder
        .thread_pool(Attachable {
            pool,
            registry: Arc::clone(&registry),
        })
        .build()
        .expect("the test runtime starts");
    let registry = registry.get().expect("build starts the pool").clone();
    (runtime, registry)
}

/// Builds a runtime with one `ThreadPool` worker, and returns it with its thread registry.
pub(crate) fn attachable_runtime() -> (Runtime, ThreadRegistry) {
    build_attachable(Runtime::builder(), ThreadPool::new())
}

/// Makes a new thread a worker of `registry`'s runtime, and runs it until runtime shutdown.
///
/// Returns the context of the worker and the thread, which ends after shutdown.
pub(crate) fn spawn_worker(registry: &ThreadRegistry) -> (Context, std::thread::JoinHandle<()>) {
    let registry = registry.clone();
    let (attached_tx, attached) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let worker = registry.attach_worker().expect("the test runtime accepts workers");
        attached_tx.send(worker.context().clone()).expect("the test waits for the worker");
        worker.run();
    });
    let context = attached.recv_timeout(TEST_TIMEOUT).expect("the worker attaches");
    (context, thread)
}

const _: fn(RuntimeBuilder, ThreadPool) -> (Runtime, ThreadRegistry) = build_attachable::<ThreadPool>;
const _: fn() -> (Runtime, ThreadRegistry) = attachable_runtime;
const _: fn(&ThreadRegistry) -> (Context, std::thread::JoinHandle<()>) = spawn_worker;

pub(crate) fn runtime_control(runtime: &Runtime) -> RuntimeControl {
    runtime
        .scheduler()
        .block_on(async |cx| cx.control().clone())
        .expect("runtime remains active while acquiring test control")
}

const _: fn(&Runtime) -> RuntimeControl = runtime_control;

/// Starts the async workers of a `ThreadPool`, and runs blocking functions with `execute`.
pub(crate) struct WithBlocking<F> {
    pub(crate) workers: ThreadPool,
    pub(crate) execute: F,
}

impl<F: Fn(BlockingTask) + Send + Sync + 'static> Pool for WithBlocking<F> {
    fn start(&self, registry: &ThreadRegistry) -> Result<(), ThreadError> {
        self.workers.start(registry)
    }

    fn submit_remote(&self, task: RemoteTask) {
        self.workers.submit_remote(task);
    }

    fn request_remote(&self, request: &WorkRequest<'_>) -> Option<RemoteTask> {
        self.workers.request_remote(request)
    }

    fn execute_blocking(&self, task: BlockingTask) {
        (self.execute)(task);
    }
}

/// A pool that runs each blocking function on the thread that submits it.
type RunsInline = WithBlocking<fn(BlockingTask)>;

const _: fn(ThreadPool) -> RunsInline = |workers| WithBlocking {
    workers,
    execute: BlockingTask::run,
};

pub(crate) trait JoinHandleExt {
    type Output;

    fn join(self) -> Result<Self::Output, JoinError>;
}

impl<R> JoinHandleExt for JoinHandle<R>
where
    R: Send + 'static,
{
    type Output = R;

    fn join(self) -> Result<Self::Output, JoinError> {
        futures::executor::block_on(self)
    }
}

const _: fn(JoinHandle<()>) -> Result<(), JoinError> = <JoinHandle<()> as JoinHandleExt>::join;
