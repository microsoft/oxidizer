// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::Arc;

use arc_swap::ArcSwapOption;

use crate::runtime::monitoring::{LateWorkers, PoolMonitoring};
use crate::runtime::threads::{BlockingTask, Pool, RemoteTask, ThreadError, ThreadRegistry, WorkRequest};

/// The thread pool of a runtime, shared by everything that reaches the pool.
///
/// Schedulers and contexts can outlive the runtime, and each of them reaches
/// the pool. [`release`](Self::release) lets `Runtime::stop` drop the pool
/// anyway, so that the pool's `Drop` implementation can release its threads.
/// After the release, the pool cancels new tasks and gives workers none.
pub(crate) struct SharedPool {
    pool: ArcSwapOption<Registered>,
    context: Arc<PoolContext>,
}

/// Sized storage for the trait object, as `ArcSwapOption` requires.
struct Registered(Box<dyn Pool>);

/// What the functions of an application pool need while they run.
#[derive(Debug)]
pub(crate) struct PoolContext {
    monitoring: PoolMonitoring,
}

impl PoolContext {
    pub(crate) const fn monitoring(&self) -> &PoolMonitoring {
        &self.monitoring
    }
}

impl SharedPool {
    pub(crate) fn new(pool: Box<dyn Pool>) -> Self {
        let context = PoolContext {
            monitoring: PoolMonitoring::default(),
        };
        Self {
            pool: ArcSwapOption::from_pointee(Registered(pool)),
            context: Arc::new(context),
        }
    }

    /// Creates a pool without a pool, as after a release. For dispatchers that tests create directly.
    #[cfg(test)]
    pub(crate) fn released() -> Self {
        Self {
            pool: ArcSwapOption::empty(),
            context: Arc::new(PoolContext {
                monitoring: PoolMonitoring::default(),
            }),
        }
    }

    pub(crate) const fn context(&self) -> &Arc<PoolContext> {
        &self.context
    }

    /// Records the pool's functions, and the threads that run them, in runtime monitoring.
    pub(crate) fn enable_monitoring(&self, late_workers: LateWorkers) {
        self.context.monitoring.enable(late_workers);
    }

    /// Starts the pool's async workers. The runtime calls this once, before it returns from `build`.
    pub(crate) fn start(&self, registry: &ThreadRegistry) -> Result<(), ThreadError> {
        // A full reference, so that a long start does not hold a guard of the swap.
        self.pool.load_full().map_or(Ok(()), |pool| pool.0.start(registry))
    }

    /// Gives `task` to the pool, or cancels it after the runtime released the pool.
    pub(crate) fn execute_blocking(&self, task: BlockingTask) {
        // The guard keeps the pool alive while `execute_blocking` runs, without a lock. A task that
        // arrives after `release` drops here, which cancels it.
        let pool = self.pool.load();
        let Some(pool) = pool.as_ref() else { return };
        pool.0.execute_blocking(task);
    }

    /// Gives a placed task to the pool, or cancels it after the runtime released the pool.
    pub(crate) fn submit_remote(&self, task: RemoteTask) {
        let pool = self.pool.load();
        let Some(pool) = pool.as_ref() else { return };
        pool.0.submit_remote(task);
    }

    /// Asks the pool for the next task of a worker. After the release, the pool has none.
    pub(crate) fn request_remote(&self, request: &WorkRequest<'_>) -> Option<RemoteTask> {
        self.pool.load().as_ref().and_then(|pool| pool.0.request_remote(request))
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
fn unique(mut pool: Arc<Registered>) -> Registered {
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
            .field("context", &self.context)
            .finish_non_exhaustive()
    }
}
