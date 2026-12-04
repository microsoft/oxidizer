// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Test-only runtime helpers.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::task::Waker;

use performables::arc::Arc;
use thread_aware::Thread;

use crate::runtime::config::RuntimeName;
use crate::runtime::dispatch::{DispatcherClient, DispatcherCore, WorkerEndpoint};
use crate::runtime::monitoring::LateWorkers;
use crate::runtime::shutdown::Shutdown;
use crate::runtime::threads::{BlockingTask, RemoteTask, ThreadError, ThreadRegistry, WorkRequest};
use crate::runtime::worker::asynchronous::{CommandSender, command_channel};
use crate::runtime::worker::blocking::{Pool, Worker};

/// One queue of placed tasks for every worker of a test pool.
///
/// `submit_remote` wakes every registered worker, so that one of them asks for the task.
#[derive(Debug, Default)]
pub(crate) struct JobQueue(Mutex<JobQueueState>);

#[derive(Debug, Default)]
struct JobQueueState {
    jobs: VecDeque<RemoteTask>,
    wakers: Vec<Waker>,
}

impl JobQueue {
    /// Lets `submit_remote` wake the worker of `waker`.
    pub(crate) fn register(&self, waker: &Waker) {
        self.0.lock().unwrap().wakers.push(waker.clone());
    }

    pub(crate) fn submit_remote(&self, task: RemoteTask) {
        let wakers = {
            let mut state = self.0.lock().unwrap();
            state.jobs.push_back(task);
            state.wakers.clone()
        };
        for waker in wakers {
            waker.wake();
        }
    }

    pub(crate) fn next(&self) -> Option<RemoteTask> {
        self.0.lock().unwrap().jobs.pop_front()
    }
}

/// A thread pool that starts no thread, keeps placed tasks in a [`JobQueue`], and runs blocking functions inline.
pub(crate) struct QueuePool(pub(crate) std::sync::Arc<JobQueue>);

impl crate::runtime::threads::Pool for QueuePool {
    fn start(&self, _registry: &ThreadRegistry) -> Result<(), ThreadError> {
        Ok(())
    }

    fn submit_remote(&self, task: RemoteTask) {
        self.0.submit_remote(task);
    }

    fn request_remote(&self, _request: &WorkRequest<'_>) -> Option<RemoteTask> {
        self.0.next()
    }

    fn execute_blocking(&self, task: BlockingTask) {
        task.run();
    }
}

impl DispatcherClient {
    pub(crate) fn for_test(thread: &Thread) -> Self {
        let (commands, _command_rx) = command_channel();
        let shutdown = Shutdown::default();
        let endpoint = worker_endpoint(commands, Waker::noop().clone(), thread.clone(), blocking_worker(shutdown.clone()));
        Self::new(DispatcherCore::new(nonempty::NonEmpty::new(endpoint), shutdown, Vec::new(), None))
    }
}

/// Creates a blocking worker with a built-in pool that starts a thread only when work arrives.
pub(crate) fn blocking_worker(shutdown: Shutdown) -> Arc<Worker> {
    Worker::new(
        Pool::new(RuntimeName::default(), None, None, LateWorkers::closed()),
        shutdown,
        seismograph_runtime::Runtime::disabled(""),
    )
}

pub(crate) fn worker_endpoint(commands: CommandSender, waker: Waker, thread: Thread, blocking_worker: Arc<Worker>) -> WorkerEndpoint {
    WorkerEndpoint::new(commands, waker, thread, blocking_worker)
}
