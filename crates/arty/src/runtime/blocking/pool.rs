// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError, mpsc};
use std::thread;

use many_cpus::SystemHardware;
use vicinal::worker_policy::WorkerGroup;

use crate::runtime::blocking::BlockingTask;
use crate::runtime::blocking::policy::StaticGroupPolicy;
use crate::runtime::config::RuntimeName;

/// Lazily initialized `vicinal` blocking pool that starts with zero workers and scales dynamically
/// up to `max_workers`.
#[derive(Debug)]
pub(crate) struct BlockingPool {
    pool: Option<vicinal::Pool>,
    scheduler: vicinal::Scheduler,
    group: WorkerGroup,
    max_workers: usize,
    spawned: AtomicUsize,
    threads: Mutex<Vec<thread::JoinHandle<()>>>,
    name: RuntimeName,
    stack_size: Option<usize>,
}

impl BlockingPool {
    pub(crate) fn new(
        name: RuntimeName,
        stack_size: Option<usize>,
        max_blocking_threads: Option<NonZeroUsize>,
        hardware: SystemHardware,
    ) -> Self {
        let max_workers = max_blocking_threads.map_or_else(|| hardware.processors().len(), NonZeroUsize::get);
        let (group_tx, group_rx) = mpsc::channel();
        let pool = vicinal::Pool::builder()
            .name(name.as_str())
            .hardware(hardware)
            .worker_policy(StaticGroupPolicy::new(group_tx))
            .build()
            .expect("the static group policy starts zero workers and cannot fail binding");
        let scheduler = pool.scheduler();
        let group = group_rx
            .try_recv()
            .expect("vicinal binds the worker policy synchronously during PoolBuilder::build");
        Self {
            pool: Some(pool),
            scheduler,
            group,
            max_workers,
            spawned: AtomicUsize::new(0),
            threads: Mutex::new(Vec::new()),
            name,
            stack_size,
        }
    }

    pub(crate) fn execute(&self, task: BlockingTask) {
        let spawned = self.spawned.load(Ordering::Relaxed);
        if (spawned == 0 || (spawned < self.max_workers && self.group.queue_len() > 0)) && !self.try_grow() {
            // Zero workers exist and creating the first one failed. Drop `task` so its join handle
            // observes cancellation instead of waiting forever.
            return;
        }
        self.scheduler.spawn_and_forget(move || task.run());
    }

    /// Spawns a blocking worker when none exist yet or queued backlog is waiting, up to `max_workers`.
    /// Returns `false` only when zero workers exist and starting the first one failed.
    #[cold]
    fn try_grow(&self) -> bool {
        self.try_grow_with(|builder, worker| {
            #[cfg(all(target_os = "linux", not(miri)))]
            let worker = worker.on_update(reset_affinity);
            builder.spawn(move || worker.run())
        })
    }

    fn try_grow_with(
        &self,
        spawn: impl FnOnce(thread::Builder, vicinal::worker_policy::Worker) -> std::io::Result<thread::JoinHandle<()>>,
    ) -> bool {
        let mut threads = self.threads.lock().unwrap_or_else(PoisonError::into_inner);
        let current = threads.len();
        if current >= self.max_workers || (current > 0 && self.group.queue_len() == 0) {
            return current > 0;
        }
        let worker = self.group.add_worker();
        let mut builder = thread::Builder::new().name(self.name.blocking_worker(current));
        if let Some(stack_size) = self.stack_size {
            builder = builder.stack_size(stack_size);
        }
        if let Ok(handle) = spawn(builder, worker) {
            threads.push(handle);
            self.spawned.store(threads.len(), Ordering::Release);
        }
        !threads.is_empty()
    }
}

impl Drop for BlockingPool {
    fn drop(&mut self) {
        // Stop `vicinal` first so every worker leaves `Worker::run` before we join its OS thread.
        // Runtime shutdown never drops the pool from one of its own blocking worker threads.
        drop(self.pool.take());
        let threads = self.threads.get_mut().unwrap_or_else(PoisonError::into_inner).drain(..);
        for thread in threads {
            if let Err(panic) = thread.join() {
                arty_executor::discard_task_panic_payload(panic);
            }
        }
    }
}

/// Lets a new blocking thread run on every processor that the process can use.
///
/// On Linux, a new thread copies the affinity mask of the thread that creates it. Blocking pools
/// often grow on a pinned async worker, so without this reset every new blocking thread would
/// share that worker's processor.
#[cfg(all(target_os = "linux", not(miri)))]
#[cold]
fn reset_affinity() {
    SystemHardware::current().all_processors().pin_current_thread_to();
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Public runtime construction cannot inject fake hardware or thread creation failures.
mod tests {
    use many_cpus::fake::HardwareBuilder;
    use testing_aids::TEST_TIMEOUT;

    use super::*;
    use crate::runtime::shutdown::Shutdown;
    use crate::task::handle::JoinHandlePool;

    fn fake_hardware(count: usize) -> SystemHardware {
        SystemHardware::fake(HardwareBuilder::from_counts(
            NonZeroUsize::new(count).unwrap(),
            NonZeroUsize::new(1).unwrap(),
        ))
    }

    #[test]
    fn blocking_pool_defaults_to_available_processors_and_starts_zero_workers() {
        let default_pool = BlockingPool::new(RuntimeName::default(), None, None, fake_hardware(4));
        assert_eq!(default_pool.max_workers, 4);
        assert_eq!(default_pool.spawned.load(Ordering::Relaxed), 0);

        let capped_pool = BlockingPool::new(RuntimeName::default(), None, NonZeroUsize::new(2), fake_hardware(8));
        assert_eq!(capped_pool.max_workers, 2);
        assert_eq!(capped_pool.spawned.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn blocking_pool_spawn_failure_does_not_poison_or_advance_worker_count() {
        let pool = BlockingPool::new(RuntimeName::default(), None, NonZeroUsize::new(2), fake_hardware(2));
        let mut first_called = false;
        let started = pool.try_grow_with(|_, _| {
            first_called = true;
            Err(std::io::Error::other("spawn failed"))
        });
        assert!(first_called);
        assert!(!started);
        assert_eq!(pool.spawned.load(Ordering::Acquire), 0);
        assert!(!pool.pool.as_ref().unwrap().is_poisoned());

        assert!(pool.try_grow());
        assert_eq!(pool.spawned.load(Ordering::Acquire), 1);

        // Hold worker 0 busy and queue another task so the second growth attempt exercises `spawn`.
        let results = JoinHandlePool::new(Shutdown::default());
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (blocker, blocker_handle) = BlockingTask::prepare(
            &results,
            move || {
                started_tx.send(()).unwrap();
                release_rx.recv_timeout(TEST_TIMEOUT).unwrap();
            },
            None,
            None,
        );
        pool.scheduler.spawn_and_forget(move || blocker.run());
        started_rx.recv_timeout(TEST_TIMEOUT).unwrap();

        let (queued, queued_handle) = BlockingTask::prepare(&results, || 42, None, None);
        pool.scheduler.spawn_and_forget(move || queued.run());

        let mut second_called = false;
        let kept_running = pool.try_grow_with(|_, _| {
            second_called = true;
            Err(std::io::Error::other("second spawn failed"))
        });
        assert!(second_called);
        assert!(kept_running);
        assert_eq!(pool.spawned.load(Ordering::Acquire), 1);
        assert!(!pool.pool.as_ref().unwrap().is_poisoned());

        release_tx.send(()).unwrap();
        blocker_handle.join().unwrap();
        assert_eq!(queued_handle.join().unwrap(), 42);
    }
}
