// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::{Arc, OnceLock, mpsc};
use std::time::Duration;

use arty::runtime::threads::{BlockingTask, Pool, RemoteTask, ThreadError, ThreadRegistry, WorkRequest};
use arty::runtime::{Runtime, RuntimeBuilder, ThreadPool};

pub(crate) const TEST_TIMEOUT: Duration = Duration::from_secs(10);

/// A `ThreadPool` that also gives its registry to the test, so that a test thread can attach.
struct Attachable {
    pool: ThreadPool,
    registry: Arc<OnceLock<ThreadRegistry>>,
}

impl Pool for Attachable {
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

/// Builds a runtime with a `ThreadPool`, and returns it with its thread registry.
pub(crate) fn build_attachable(builder: RuntimeBuilder) -> (Runtime, ThreadRegistry) {
    let registry = Arc::new(OnceLock::new());
    let runtime = builder
        .thread_pool(Attachable {
            pool: ThreadPool::new(),
            registry: Arc::clone(&registry),
        })
        .build()
        .unwrap();
    let registry = registry.get().unwrap().clone();
    (runtime, registry)
}

const _: fn(RuntimeBuilder) -> (Runtime, ThreadRegistry) = build_attachable;

pub(crate) fn stop_bounded(runtime: Runtime) {
    let (finished, completion) = mpsc::sync_channel(1);
    let shutdown = std::thread::spawn(move || {
        let result = runtime.stop();
        let _send_result = finished.send(result);
    });
    completion.recv_timeout(TEST_TIMEOUT).unwrap().unwrap();
    shutdown.join().unwrap();
}
