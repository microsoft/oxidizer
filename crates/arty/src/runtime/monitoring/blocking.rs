// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use seismograph_runtime::blocking::{Execution, QueuedTask, TaskHandle, Worker};

use crate::task::preparation::BlockingTask;

pub(crate) enum BlockingJob {
    Plain(Box<dyn FnOnce() + Send + 'static>),
    Monitored(Box<dyn MonitoredBlockingJob>),
}

impl BlockingJob {
    pub(crate) fn prepare<F, R>(task: BlockingTask<F, R>, monitoring: Option<TaskHandle>) -> Self
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        match monitoring {
            Some(monitoring) => Self::Monitored(Box::new(MonitoredTask {
                task: Some(task),
                monitoring: Some(monitoring),
                queued: None,
                execution: None,
            })),
            None => Self::Plain(Box::new(move || task.run(|_| {}))),
        }
    }

    pub(crate) fn enqueue(&mut self, queue_len: u64) {
        if let Self::Monitored(body) = self {
            body.enqueue(queue_len);
        }
    }

    pub(crate) fn started_on(&mut self, worker: &Worker) {
        if let Self::Monitored(body) = self {
            body.started_on(worker);
        }
    }

    pub(crate) fn run(self, canceled: bool) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if canceled {
                drop(self);
            } else {
                match self {
                    Self::Plain(body) => body(),
                    Self::Monitored(body) => body.run(),
                }
            }
        }))
    }
}

pub(crate) trait MonitoredBlockingJob: Send {
    fn enqueue(&mut self, queue_len: u64);
    fn started_on(&mut self, worker: &Worker);
    fn run(self: Box<Self>);
}

struct MonitoredTask<F, R: Send + 'static> {
    task: Option<BlockingTask<F, R>>,
    monitoring: Option<TaskHandle>,
    queued: Option<QueuedTask>,
    execution: Option<Execution>,
}

impl<F, R> MonitoredBlockingJob for MonitoredTask<F, R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    fn enqueue(&mut self, queue_len: u64) {
        let monitoring = self.monitoring.take().expect("a blocking task enters its queue once");
        self.queued = Some(monitoring.enqueued(queue_len));
    }

    fn started_on(&mut self, worker: &Worker) {
        let _ = self.queued.take().map(|queued| {
            self.execution = Some(queued.started(worker));
        });
    }

    fn run(mut self: Box<Self>) {
        let task = self.task.take().expect("a blocking callback runs exactly once");
        let execution = self.execution.take();
        task.run(move |outcome| {
            let _ = execution.map(|execution| {
                execution.finished(outcome);
            });
        });
    }
}

impl<F, R: Send + 'static> Drop for MonitoredTask<F, R> {
    // #[gamma::skip(fn_value.unit, cond.always_false, cond.always_true, cond.negate, option.is_some_to_is_none, tag = "equivalent", reason = "Rust drops every remaining field after Drop returns, so these mutations only change unsupported destructor ordering.")]
    fn drop(&mut self) {
        if self.task.is_some() {
            drop(self.execution.take());
            drop(self.queued.take());
        }
    }
}

#[cfg(test)]
mod tests {
    use seismograph::recorder::{Configuration, Policy};
    use seismograph_runtime::{Runtime, TaskIdentity, WorkerMetadata, WorkerRole};

    use crate::runtime::shutdown::Shutdown;
    use crate::task::handle::JoinHandlePool;
    use crate::task::preparation::prepare_blocking;

    #[test]
    fn monitored_jobs_tolerate_missing_queue_and_execution_transitions() {
        let _monitoring = crate::runtime::monitoring::TEST_LOCK.lock().unwrap();
        seismograph::recorder(Configuration {
            runtime_tasks: Policy::all(false),
            ..Configuration::default()
        });
        let runtime = Runtime::builder("blocking-job-transitions").build();
        let worker = runtime.blocking_worker(WorkerMetadata::new(WorkerRole::Blocking));
        let monitoring = runtime.blocking_task(
            TaskIdentity::from_location(std::panic::Location::caller()),
            seismograph_runtime::TaskProperties::default,
        );
        let pool = JoinHandlePool::new(Shutdown::default());
        let (mut job, handle) = prepare_blocking(&pool, || 1, monitoring);
        job.started_on(&worker);
        job.run(false).unwrap();
        assert_eq!(futures::executor::block_on(handle).unwrap(), 1);

        seismograph::recorder(Configuration::default());
    }
}
