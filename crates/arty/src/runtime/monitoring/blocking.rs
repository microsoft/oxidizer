// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use seismograph_runtime::blocking::Task;

use crate::task::preparation::BlockingTask;

pub(crate) enum BlockingJob {
    Plain(Box<dyn FnOnce() + Send + 'static>),
    Monitored(Box<dyn MonitoredBlockingJob>),
}

impl BlockingJob {
    pub(crate) fn prepare<F, R>(task: BlockingTask<F, R>, monitoring: Option<Task>) -> Self
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        match monitoring {
            Some(monitoring) => Self::Monitored(Box::new(MonitoredTask {
                task: Some(task),
                monitoring: Some(monitoring),
            })),
            None => Self::Plain(Box::new(move || task.run(|_| {}))),
        }
    }

    pub(crate) fn enqueue(&mut self, queue_len: u64) {
        if let Self::Monitored(body) = self {
            body.enqueue(queue_len);
        }
    }

    pub(crate) fn started(&mut self) {
        if let Self::Monitored(body) = self {
            body.started();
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
    fn started(&mut self);
    fn run(self: Box<Self>);
}

struct MonitoredTask<F, R: Send + 'static> {
    task: Option<BlockingTask<F, R>>,
    monitoring: Option<Task>,
}

impl<F, R> MonitoredBlockingJob for MonitoredTask<F, R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    fn enqueue(&mut self, queue_len: u64) {
        self.monitoring
            .as_mut()
            .expect("a blocking task retains monitoring until completion")
            .enqueued(queue_len);
    }

    fn started(&mut self) {
        self.monitoring
            .as_mut()
            .expect("a blocking task retains monitoring until completion")
            .started();
    }

    fn run(mut self: Box<Self>) {
        let task = self.task.take().expect("a blocking callback runs exactly once");
        let monitoring = self.monitoring.take();
        task.run(move |outcome| {
            if let Some(task) = monitoring {
                task.complete(outcome);
            }
        });
    }
}

impl<F, R: Send + 'static> Drop for MonitoredTask<F, R> {
    fn drop(&mut self) {
        if self.task.is_some()
            && let Some(task) = self.monitoring.take()
        {
            task.complete(seismograph_runtime::TaskOutcome::Cancelled);
        }
    }
}

#[cfg(test)]
mod tests {
    use seismograph::recorder::{Configuration, Policy};
    use seismograph_runtime::{Runtime, TaskIdentity};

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
        let monitoring = runtime.blocking_task(TaskIdentity::from_location(std::panic::Location::caller()));
        let pool = JoinHandlePool::new(Shutdown::default());
        let (mut job, handle) = prepare_blocking(&pool, || 1, monitoring);
        job.started();
        job.run(false).unwrap();
        assert_eq!(futures::executor::block_on(handle).unwrap(), 1);

        seismograph::recorder(Configuration::default());
    }
}
