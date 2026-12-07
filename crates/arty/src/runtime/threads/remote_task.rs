// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::type_name;
use std::fmt;

use arty_executor::TaskSet;
use thread_aware::Owner;

use crate::runtime::blocking::as_blocking_task;
use crate::runtime::worker::QueuedFactory;
use crate::task::Context;

/// An async task that the runtime places, before a worker starts it.
///
/// Arty creates a remote task for each task from `spawn_anywhere` and
/// [`RuntimeScheduler::block_on`](crate::task::RuntimeScheduler::block_on), and passes it to
/// [`Pool::submit_remote`](crate::runtime::threads::Pool::submit_remote). The worker that receives
/// it from [`Pool::request_remote`](crate::runtime::threads::Pool::request_remote) creates the future
/// of the task, so the future does not have to be [`Send`]. Tasks from `spawn` and `spawn_at` never
/// become remote tasks.
///
/// Dropping a remote task cancels it, and its `JoinHandle` reports
/// [`JoinError::is_cancelled`](crate::task::JoinError::is_cancelled), or shutdown if runtime shutdown
/// started. A worker of another runtime also cancels it.
pub struct RemoteTask {
    /// The task until a worker starts it.
    factory: Option<QueuedFactory>,
    owner: Owner,
}

impl RemoteTask {
    pub(crate) const fn new(factory: QueuedFactory, owner: Owner) -> Self {
        Self {
            factory: Some(factory),
            owner,
        }
    }

    /// Starts the task on the worker of `context`, or cancels it if it belongs to another runtime.
    pub(crate) fn start(mut self, context: &Context, tasks: &TaskSet) {
        if context.thread().owner() == &self.owner {
            let factory = self
                .factory
                .take()
                .expect("only this method takes the factory before the drop, and it consumes the task");
            factory.into_inner().register(context.clone(), tasks);
        }
    }
}

impl Drop for RemoteTask {
    fn drop(&mut self) {
        // The task can own the last `Runtime`, in its factory or in an observer from a `TaskSpawn`
        // hook. A pool can drop the task inside `submit_remote`, and that runtime must not wait on
        // this thread for the pool call. The queued factory contains the panic of such a drop.
        if let Some(factory) = self.factory.take() {
            as_blocking_task(|| drop(factory));
        }
    }
}

impl fmt::Debug for RemoteTask {
    #[cfg_attr(coverage_nightly, coverage(off))] // Diagnostic formatting only.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>()).finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use thread_aware::ThreadBuilder;

    use super::*;
    use crate::runtime::threads::BlockingTask;
    use crate::task::preparation::RemoteFutureFactory;

    /// Sends whether its thread runs a blocking task when it drops.
    struct SendsRunningJobOnDrop(mpsc::Sender<bool>);

    impl Drop for SendsRunningJobOnDrop {
        fn drop(&mut self) {
            self.0.send(BlockingTask::is_running_here()).unwrap();
        }
    }

    #[test]
    fn a_job_that_does_not_start_drops_its_task_as_a_job() {
        let (dropped, running) = mpsc::channel();
        let probe = SendsRunningJobOnDrop(dropped);
        let factory = RemoteFutureFactory::new(move |_, _| drop(probe));
        let owner = ThreadBuilder::default().build(std::thread::current().id()).owner().clone();

        drop(RemoteTask::new(QueuedFactory::new(factory), owner));

        assert!(running.recv().unwrap());
        assert!(!BlockingTask::is_running_here());
    }
}
