// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::Any;
use std::sync::Arc;

use arc_swap::ArcSwapOption;
use thread_aware::Thread;

use crate::runtime::ThreadPool;
use crate::runtime::thread::{BlockingJob, BlockingMonitor, BlockingTask, Error, Pool, Registry, RemoteRequest, RemoteTask};

/// Either the built-in [`ThreadPool`] (used without virtual dispatch or double task boxing) or a
/// custom application [`Pool`].
#[derive(derive_more::Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "stored once per runtime behind Arc to avoid extra indirection on the default pool"
)]
pub(crate) enum RuntimePool {
    Default(ThreadPool),
    Custom(#[debug(ignore)] Box<dyn Pool>),
}

impl RuntimePool {
    pub(crate) fn from_pool<P: Pool>(mut pool: P) -> Self {
        match (&mut pool as &mut dyn Any).downcast_mut::<ThreadPool>() {
            Some(default) => Self::Default(std::mem::take(default)),
            None => Self::Custom(Box::new(pool)),
        }
    }
}

/// The thread pool of a runtime, shared by everything that reaches the pool.
///
/// Schedulers and contexts can outlive the runtime, and each of them reaches
/// the pool. [`release`](Self::release) lets `Runtime::stop` drop the pool
/// anyway, so that the pool's `Drop` implementation can release its threads.
/// After the release, the pool cancels new tasks and gives workers none.
pub(crate) struct SharedPool {
    pool: ArcSwapOption<RuntimePool>,
}

impl SharedPool {
    pub(crate) fn new(pool: RuntimePool) -> Self {
        Self {
            pool: ArcSwapOption::from_pointee(pool),
        }
    }

    #[cfg(test)]
    pub(crate) fn released() -> Self {
        Self {
            pool: ArcSwapOption::empty(),
        }
    }

    /// Starts the pool's async workers. The runtime calls this once, before it returns from `build`.
    pub(crate) fn start(&self, registry: &Registry) -> Result<(), Error> {
        // A full reference, so that a long start does not hold a guard of the swap.
        self.pool.load_full().map_or(Ok(()), |pool| match &*pool {
            RuntimePool::Default(pool) => pool.start(registry),
            RuntimePool::Custom(pool) => pool.start(registry),
        })
    }

    /// Submits `job` to the pool, or cancels it after the runtime released the pool.
    pub(crate) fn spawn_blocking<F, R, M>(&self, job: BlockingJob<F, R, M>, worker: Option<&Thread>)
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
        M: BlockingMonitor,
    {
        // The guard keeps the pool alive while submission runs, without a lock. A job that arrives
        // after `release` drops here, which cancels it.
        match self.pool.load().as_deref() {
            Some(RuntimePool::Default(pool)) => pool.blocking_pool().execute(move || job.run_on_blocking_thread()),
            Some(RuntimePool::Custom(pool)) => pool.execute_blocking(BlockingTask::from_job(job, worker)),
            None => drop(job),
        }
    }

    /// Gives a placed task to the pool, or cancels it after the runtime released the pool.
    pub(crate) fn submit_remote(&self, task: RemoteTask) {
        match self.pool.load().as_deref() {
            Some(RuntimePool::Default(pool)) => pool.submit_remote(task),
            Some(RuntimePool::Custom(pool)) => pool.submit_remote(task),
            None => {}
        }
    }

    /// Drains up to `limit` placed tasks under one `ArcSwapOption` load.
    // #[gamma::skip(fn_value.one, fn_value.zero, parameter.default_shadow, tag = "timeout", reason = "Without draining placed tasks, async workers never receive remote work, so tests waiting on placed tasks hang.")]
    pub(crate) fn drain_remote(&self, request: &RemoteRequest<'_>, limit: usize, mut on_task: impl FnMut(RemoteTask)) -> usize {
        let pool = self.pool.load();
        // #[gamma::skip(literal.int_increment, tag = "timeout", reason = "A released pool that reports a drained task keeps its worker from waiting, so tests that wait for the worker to wait hang.")]
        let Some(pool) = pool.as_deref() else { return 0 };
        let next = || match pool {
            RuntimePool::Default(pool) => pool.request_remote(request),
            RuntimePool::Custom(pool) => pool.request_remote(request),
        };
        std::iter::from_fn(next).take(limit).fold(0, |taken, task| {
            on_task(task);
            taken + 1
        })
    }

    /// Drops the pool on the calling thread after the last running call into the pool returned.
    ///
    /// The runtime calls this after shutdown started and after every worker
    /// left `run`, so new calls no longer reach the pool. A call that
    /// started earlier can still run, for example a pool that runs a function
    /// on the calling thread.
    pub(crate) fn release(&self) {
        drop(self.pool.swap(None).map(unique));
    }
}
/// Waits until no running call shares `pool`, and returns the pool.
// #[gamma::skip(literal, cond, relational, assign, stmt, reason = "The wait needs a call into the pool that runs while the runtime stops, which a test cannot order without timing.")]
#[cfg_attr(coverage_nightly, coverage(off))] // The wait needs a call into the pool that runs while the runtime stops, which a test cannot order without timing.
fn unique(mut pool: Arc<RuntimePool>) -> RuntimePool {
    // A short call usually returns within a few yields. A pool that runs a
    // function inside `execute_blocking` can take much longer, so sleep after that.
    const YIELDS_BEFORE_SLEEP: u32 = 64;
    let mut attempts = 0_u32;
    loop {
        match Arc::try_unwrap(pool) {
            Ok(pool) => return pool,
            Err(shared) => {
                pool = shared;
                if attempts < YIELDS_BEFORE_SLEEP {
                    attempts += 1;
                    std::thread::yield_now();
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
        }
    }
}

impl std::fmt::Debug for SharedPool {
    #[cfg_attr(coverage_nightly, coverage(off))] // Opaque diagnostic formatting only.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedPool")
            .field("released", &self.pool.load().is_none())
            .finish_non_exhaustive()
    }
}
