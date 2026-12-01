// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::thread::{AccessError, LocalKey};

use arty_executor::{Executor, ExecutorContext, ExecutorSlot};
use plurality::MultiPool;
use seismograph_runtime::TaskIdentity;

use super::{asynchronous, blocking};
use crate::runtime::dispatch::DispatcherCore;
use crate::runtime::hook::{self, TaskObservers};
use crate::runtime::monitoring::PoolWorker;

thread_local! {
    static CURRENT: ThreadContext = const { ThreadContext::new() };
    // Destructor-free state that stays available during thread-local teardown
    // and on single-instruction fast checks.
    static FLAGS: ThreadFlags = const { ThreadFlags::new() };
}

pub(crate) type WorkerExecutor = Executor<ThreadContext>;

pub(crate) struct ThreadContext {
    worker: RefCell<Option<AttachedWorker>>,
    pool_workers: RefCell<Vec<Rc<PoolWorker>>>,
    factories: OnceCell<MultiPool>,
    executor: ExecutorSlot,
}

struct ThreadFlags {
    attached: Cell<bool>,
    running_blocking_tasks: Cell<usize>,
    pool_slot: Cell<Option<(usize, usize)>>,
}

impl ThreadFlags {
    const fn new() -> Self {
        Self {
            attached: Cell::new(false),
            running_blocking_tasks: Cell::new(0),
            pool_slot: Cell::new(None),
        }
    }
}

#[expect(
    clippy::large_enum_variant,
    reason = "one inline slot per thread avoids allocating and dereferencing a boxed async worker"
)]
pub(crate) enum AttachedWorker {
    Async(asynchronous::LocalWorker),
    Blocking(blocking::LocalWorker),
}

impl ExecutorContext for ThreadContext {
    fn key() -> &'static LocalKey<Self> {
        &CURRENT
    }

    fn executor_slot(&self) -> &ExecutorSlot {
        &self.executor
    }
}

impl ThreadContext {
    const fn new() -> Self {
        Self {
            worker: RefCell::new(None),
            pool_workers: RefCell::new(Vec::new()),
            factories: OnceCell::new(),
            executor: ExecutorSlot::new(),
        }
    }

    pub(crate) fn try_with<R>(f: impl FnOnce(&Self) -> R) -> Result<R, AccessError> {
        CURRENT.try_with(f)
    }

    pub(crate) fn attach_worker(worker: AttachedWorker) {
        CURRENT.with(|ctx| {
            let mut slot = ctx.worker.borrow_mut();
            assert!(slot.is_none(), "a local worker is already attached to this thread");
            FLAGS.with(|flags| {
                assert!(!flags.attached.replace(true), "a local worker is already attached to this thread");
            });
            *slot = Some(worker);
        });
    }

    pub(crate) fn take_worker() -> Option<AttachedWorker> {
        CURRENT.try_with(|ctx| ctx.worker.borrow_mut().take()).ok().flatten()
    }

    pub(crate) fn detach_flag() {
        FLAGS.with(|flags| flags.attached.set(false));
    }

    pub(crate) fn is_attached_worker() -> bool {
        FLAGS.with(|flags| flags.attached.get())
    }

    pub(crate) fn enter_blocking_task() {
        FLAGS.with(|flags| {
            flags
                .running_blocking_tasks
                .set(flags.running_blocking_tasks.get().saturating_add(1));
        });
    }

    pub(crate) fn exit_blocking_task() {
        FLAGS.with(|flags| {
            flags
                .running_blocking_tasks
                .set(flags.running_blocking_tasks.get().saturating_sub(1));
        });
    }

    #[cfg(test)]
    pub(crate) fn is_running_blocking_task() -> bool {
        FLAGS.with(|flags| flags.running_blocking_tasks.get() > 0)
    }

    pub(crate) fn is_on_runtime_thread() -> bool {
        // #[gamma::skip(logical.or_remove_right, tag = "timeout", reason = "Without the blocking check, a runtime that a blocking function drops waits for that function, so the regression test hangs.")]
        FLAGS.with(|flags| flags.attached.get() || flags.running_blocking_tasks.get() > 0)
    }

    pub(crate) fn pool_slot() -> Option<(usize, usize)> {
        FLAGS.with(|flags| flags.pool_slot.get())
    }

    pub(crate) fn set_pool_slot(slot: Option<(usize, usize)>) {
        FLAGS.with(|flags| flags.pool_slot.set(slot));
    }

    pub(crate) fn try_with_pool_workers<R>(f: impl FnOnce(&RefCell<Vec<Rc<PoolWorker>>>) -> R) -> Result<R, AccessError> {
        CURRENT.try_with(|ctx| f(&ctx.pool_workers))
    }

    pub(crate) const fn worker(&self) -> &RefCell<Option<AttachedWorker>> {
        &self.worker
    }

    #[inline]
    pub(crate) fn factories(&self) -> &MultiPool {
        self.factories.get_or_init(MultiPool::new)
    }

    pub(crate) fn current_task(&self) -> Option<TaskIdentity> {
        let worker = self.worker.borrow();
        let AttachedWorker::Async(local) = worker.as_ref()? else {
            return None;
        };
        local.scheduler()?.tasks().current()
    }

    pub(crate) fn try_on_spawn_if_owned(
        &self,
        dispatcher: &DispatcherCore,
        identity: TaskIdentity,
    ) -> Option<Result<Option<TaskObservers>, hook::Error>> {
        let (origin, hooks) = {
            let worker = self.worker.borrow();
            let AttachedWorker::Async(local) = worker.as_ref()? else {
                return None;
            };
            let current = local.scheduler()?;
            if !dispatcher.owns(current.thread()) {
                return None;
            }
            let Some(hooks) = current.spawn_hooks().snapshot() else {
                return Some(Ok(None));
            };
            (current.thread().clone(), hooks)
        };
        Some(asynchronous::execute_spawn_hook_snapshot(&hooks, Some(origin), identity))
    }

    #[cfg(test)]
    pub(crate) fn factories_chunks_allocated(&self) -> u64 {
        self.factories.get().map_or(0, MultiPool::chunks_allocated)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Public APIs cannot inspect private thread-local context flags, teardown state, or factory chunk counts.
mod tests {
    use performables::arc::Arc;

    use super::*;
    use crate::runtime::{Runtime, ThreadPool};

    struct CheckTeardown(Cell<bool>);

    impl Drop for CheckTeardown {
        fn drop(&mut self) {
            ThreadContext::try_with(|_| ()).unwrap_err();
            assert_eq!(ThreadContext::is_attached_worker(), self.0.get());
        }
    }

    #[test]
    fn thread_flags_has_no_drop_glue() {
        assert!(!std::mem::needs_drop::<ThreadFlags>());
    }

    #[test]
    fn teardown_distinguishes_workers_from_external_threads_after_context_destruction() {
        thread_local! {
            static CHECK: CheckTeardown = const { CheckTeardown(Cell::new(false)) };
        }
        for worker in [false, true] {
            std::thread::spawn(move || {
                CHECK.with(|check| check.0.set(worker));
                if worker {
                    let monitoring = seismograph_runtime::Runtime::builder("").build();
                    monitoring.thread_started();
                    blocking::LocalWorker::install(Arc::new(()), Some(monitoring));
                } else {
                    _ = ThreadContext::try_with(|_| {});
                }
                assert_eq!(ThreadContext::is_attached_worker(), worker);
            })
            .join()
            .unwrap();
        }
    }

    #[test]
    fn async_worker_can_detach_and_attach_again() {
        std::thread::spawn(|| {
            for _ in 0..2 {
                assert!(!ThreadContext::is_attached_worker());
                assert!(!asynchronous::LocalWorker::is_current());
                asynchronous::LocalWorker::attach();
                assert!(ThreadContext::is_attached_worker());
                assert!(asynchronous::LocalWorker::is_current());
                asynchronous::LocalWorker::detach();
            }
            assert!(!ThreadContext::is_attached_worker());
            assert!(!asynchronous::LocalWorker::is_current());
        })
        .join()
        .unwrap();
    }

    #[test]
    fn local_submission_does_not_allocate_remote_factory_chunks() {
        let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
        runtime
            .scheduler()
            .block_on(async |cx| {
                let chunks = || ThreadContext::try_with(ThreadContext::factories_chunks_allocated).unwrap();
                assert_eq!(chunks(), 0);
                cx.scheduler().spawn(async |_| {}).await.unwrap();
                assert_eq!(chunks(), 0);
                cx.scheduler().spawn_at(cx.thread(), (), |()| async {}).await.unwrap();
                assert_ne!(chunks(), 0);
            })
            .unwrap();
        runtime.stop().unwrap();
    }
}
