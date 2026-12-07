// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::RefCell;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread;

use many_cpus::SystemHardware;
use vicinal::worker_policy::WorkerGroup;

use crate::runtime::blocking::BlockingTask;
use crate::runtime::blocking::policy::StaticGroupPolicy;
use crate::runtime::config::RuntimeName;

thread_local! {
    /// Active task counter of the `BlockingPool` that owns this blocking worker thread.
    static CURRENT_IN_FLIGHT: RefCell<Option<Arc<AtomicUsize>>> = const { RefCell::new(None) };
}

/// Lazily initialized `vicinal` blocking pool that starts with zero workers and scales dynamically
/// up to `max_workers`.
#[derive(Debug)]
pub(crate) struct BlockingPool {
    pool: Option<vicinal::Pool>,
    scheduler: vicinal::Scheduler,
    group: WorkerGroup,
    max_workers: usize,
    spawned: AtomicUsize,
    in_flight: Arc<AtomicUsize>,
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
        let group_slot = Arc::new(OnceLock::new());
        let pool = vicinal::Pool::builder()
            .name(name.as_str())
            .hardware(hardware)
            .worker_policy(StaticGroupPolicy::new(name.as_str().to_owned(), Arc::clone(&group_slot)))
            .build()
            .expect("the static group policy starts zero workers and cannot fail binding");
        let scheduler = pool.scheduler();
        let group = Arc::into_inner(group_slot)
            .expect("StaticGroupPolicy is dropped during PoolBuilder::build")
            .into_inner()
            .expect("vicinal binds the worker policy during PoolBuilder::build");
        Self {
            pool: Some(pool),
            scheduler,
            group,
            max_workers,
            spawned: AtomicUsize::new(0),
            in_flight: Arc::new(AtomicUsize::new(0)),
            threads: Mutex::new(Vec::new()),
            name,
            stack_size,
        }
    }

    pub(crate) fn execute(&self, task: BlockingTask) {
        if self.spawned.load(Ordering::Relaxed) >= self.max_workers {
            self.scheduler.spawn_and_forget(move || task.run());
            return;
        }
        let active = self.in_flight.fetch_add(1, Ordering::AcqRel) + 1;
        if active > self.spawned.load(Ordering::Acquire) && !self.try_grow() {
            // Zero workers exist and creating the first one failed. Drop `task` so its join handle
            // observes cancellation instead of waiting forever.
            self.in_flight.fetch_sub(1, Ordering::Release);
            return;
        }
        self.scheduler.spawn_and_forget(move || {
            task.run();
            decrement_current_in_flight();
        });
    }

    /// Spawns blocking workers while concurrent demand exceeds `spawned`, up to `max_workers`.
    /// Returns `false` only when zero workers exist and starting the first one failed.
    #[cold]
    fn try_grow(&self) -> bool {
        self.try_grow_with(|builder, worker| {
            let in_flight = Arc::clone(&self.in_flight);
            builder.spawn(move || {
                reset_affinity();
                BlockingTask::mark_worker_thread();
                let _in_flight = CurrentInFlight::enter(in_flight);
                worker.run();
            })
        })
    }

    fn try_grow_with(
        &self,
        mut spawn: impl FnMut(thread::Builder, vicinal::worker_policy::Worker) -> std::io::Result<thread::JoinHandle<()>>,
    ) -> bool {
        let mut threads = self.threads.lock().unwrap_or_else(PoisonError::into_inner);
        while threads.len() < self.max_workers && self.in_flight.load(Ordering::Acquire) > threads.len() {
            let current = threads.len();
            let worker = self.group.add_worker();
            let mut builder = thread::Builder::new().name(self.name.blocking_worker(current));
            if let Some(stack_size) = self.stack_size {
                builder = builder.stack_size(stack_size);
            }
            match spawn(builder, worker) {
                Ok(handle) => {
                    threads.push(handle);
                    self.spawned.store(threads.len(), Ordering::Release);
                }
                Err(_) => break,
            }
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

struct CurrentInFlight;

impl CurrentInFlight {
    fn enter(counter: Arc<AtomicUsize>) -> Self {
        CURRENT_IN_FLIGHT.set(Some(counter));
        Self
    }
}

impl Drop for CurrentInFlight {
    fn drop(&mut self) {
        _ = CURRENT_IN_FLIGHT.try_with(|slot| slot.replace(None));
    }
}

fn decrement_current_in_flight() {
    CURRENT_IN_FLIGHT.with_borrow(|counter| {
        if let Some(counter) = counter {
            counter.fetch_sub(1, Ordering::Release);
        }
    });
}

/// Lets a new blocking thread run on every processor that the process can use.
///
/// On Linux, a new thread copies the affinity mask of the thread that creates it. Blocking pools
/// often grow on a pinned async worker, so without this reset every new blocking thread would
/// share that worker's processor.
// #[gamma::skip(fn_value.unit, reason = "The reset changes nothing outside Linux, and blocking_threads_do_not_inherit_the_affinity_of_a_pinned_worker checks it on Linux.")]
#[cold]
fn reset_affinity() {
    #[cfg(all(target_os = "linux", not(miri)))]
    SystemHardware::current().all_processors().pin_current_thread_to();
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Public runtime construction cannot inject fake hardware or thread creation failures.
mod tests {
    use many_cpus::fake::HardwareBuilder;

    use super::*;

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
        pool.in_flight.store(1, Ordering::Release);

        let started = pool.try_grow_with(|_, _| Err(std::io::Error::other("spawn failed")));
        assert!(!started);
        assert_eq!(pool.spawned.load(Ordering::Acquire), 0);
        assert!(!pool.pool.as_ref().unwrap().is_poisoned());

        assert!(pool.try_grow());
        assert_eq!(pool.spawned.load(Ordering::Acquire), 1);

        pool.in_flight.store(2, Ordering::Release);
        let kept_running = pool.try_grow_with(|_, _| Err(std::io::Error::other("second spawn failed")));
        assert!(kept_running);
        assert_eq!(pool.spawned.load(Ordering::Acquire), 1);
        assert!(!pool.pool.as_ref().unwrap().is_poisoned());
    }

    #[test]
    fn blocking_pool_catches_up_to_concurrent_demand_in_one_growth_call() {
        let pool = BlockingPool::new(RuntimeName::default(), None, NonZeroUsize::new(2), fake_hardware(2));
        pool.in_flight.store(2, Ordering::Release);

        assert!(pool.try_grow());
        assert_eq!(pool.spawned.load(Ordering::Acquire), 2);
    }
}
