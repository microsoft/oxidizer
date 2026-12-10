// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::pin::Pin;

use arty::task::Scheduler as ArtyScheduler;
use ohno::AppError;

use crate::common::TaskSpawn;

#[derive(Debug, Clone)]
pub(crate) struct Scheduler {
    mode: Mode,
    task_spawn: TaskSpawn,
}

impl Scheduler {
    pub(crate) fn new_arty(scheduler: ArtyScheduler, task_spawn: TaskSpawn) -> Self {
        Self {
            mode: Mode::Arty(scheduler),
            task_spawn,
        }
    }

    pub(crate) fn new_tokio(task_spawn: TaskSpawn) -> Self {
        Self {
            mode: Mode::Tokio,
            task_spawn,
        }
    }

    pub(crate) async fn spawn<F, T>(&self, fut: F) -> Result<T, AppError>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        self.mode.spawn(fut, self.task_spawn).await
    }

    /// Starts a task and hands back a handle instead of waiting for it.
    ///
    /// Open-loop arrival needs requests to overlap, so this always spawns and ignores
    /// [`TaskSpawn::Limited`], which exists to keep the closed-loop path free of task creation
    ///     overhead. Running the future inline there would serialize arrivals and quietly turn the
    /// run back into a closed loop.
    pub(crate) fn spawn_detached<F, T>(&self, fut: F) -> TaskHandle<T>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        match &self.mode {
            Mode::Arty(scheduler) => {
                let handle = scheduler.spawn(move |_| fut);
                Box::pin(async move { Ok(handle.await?) })
            }
            Mode::Tokio => {
                let handle = tokio::task::spawn(fut);

                Box::pin(async move { Ok(handle.await?) })
            }
        }
    }
}

/// A task that is already running, awaited later for its result.
pub(crate) type TaskHandle<T> = Pin<Box<dyn Future<Output = Result<T, AppError>> + Send>>;

#[derive(Debug, Clone)]
enum Mode {
    Arty(ArtyScheduler),
    Tokio,
}

impl Mode {
    async fn spawn<F, T>(&self, fut: F, spawn: TaskSpawn) -> Result<T, AppError>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        match spawn {
            TaskSpawn::Limited => Ok(fut.await),
            TaskSpawn::Frequent => match self {
                Self::Arty(scheduler) => Ok(scheduler.spawn(move |_| fut).await?),
                Self::Tokio => Ok(tokio::task::spawn(fut).await?),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::task::Poll;

    use super::*;

    fn failing_task() -> impl Future<Output = ()> {
        poll_fn(|_| -> Poll<()> { panic!("load task failed") })
    }

    #[test]
    fn task_failures_are_returned_to_the_load_runner() {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(async {
                let scheduler = Scheduler::new_tokio(TaskSpawn::Frequent);
                assert!(scheduler.spawn(failing_task()).await.is_err());
                assert!(scheduler.spawn_detached(failing_task()).await.is_err());
            });
    }
}
