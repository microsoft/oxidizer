// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::mem;
use std::rc::Rc;
use std::task::Waker;

use performables::sync::channel;
use plurality::MultiPool;

use crate::monitoring::{Monitored, Unmonitored};
use crate::wake::RemoteWake;
use crate::{
    ExecutorContext, PanicPolicy, Shutdown, TaskCompletion, TaskHandle, TaskIdentity, TaskObserver, TaskPtr, WakeShared, WakeSignal,
    allocate_task,
};

/// Cloneable handle to state used by reentrant task submissions.
#[derive(Clone, Debug)]
pub(crate) struct ExecutorShared {
    inner: Rc<ExecutorSharedInner>,
}

#[derive(Debug)]
struct ExecutorSharedInner {
    new_tasks: RefCell<VecDeque<TaskHandle>>,
    awakened: RefCell<VecDeque<TaskHandle>>,
    executing: Cell<bool>,
    task_storage: MultiPool,
    task_count: Cell<usize>,
    current: Cell<Option<TaskIdentity>>,
    shutdown: Shutdown,
    wake: WakeShared,
    // Owner-only reception breaks the wake queue -> task -> shared wake state ownership cycle.
    remote_wakes: channel::Receiver<RemoteWake>,
    panic_policy: PanicPolicy,
    monitoring: Option<seismograph_runtime::Runtime>,
}

impl ExecutorShared {
    pub(crate) fn new<C: ExecutorContext>(
        owner_waker: Waker,
        panic_policy: PanicPolicy,
        monitoring: Option<seismograph_runtime::Runtime>,
    ) -> Self {
        let shutdown = Shutdown::new(owner_waker.clone());
        let (wake, remote_wakes) = WakeShared::new::<C>(owner_waker);
        Self {
            inner: Rc::new(ExecutorSharedInner {
                new_tasks: RefCell::new(VecDeque::new()),
                awakened: RefCell::new(VecDeque::with_capacity(AWAKENED_CAPACITY)),
                executing: Cell::new(false),
                task_storage: MultiPool::new(),
                task_count: Cell::new(0),
                current: Cell::new(None),
                shutdown,
                wake,
                remote_wakes,
                panic_policy,
                monitoring,
            }),
        }
    }

    pub(crate) fn wake(&self) -> &WakeShared {
        &self.inner.wake
    }

    pub(crate) fn current(&self) -> Option<TaskIdentity> {
        self.inner.current.get()
    }

    pub(crate) fn with_current<R>(&self, identity: TaskIdentity, body: impl FnOnce() -> R) -> R {
        let _current = CurrentTask {
            slot: &self.inner.current,
            previous: self.inner.current.replace(Some(identity)),
        };
        body()
    }

    pub(crate) fn drain_remote_wakes(&self) {
        self.inner.wake.drain_remote_wakes(&self.inner.remote_wakes, self);
    }

    pub(crate) fn enter_execution(&self) -> ExecutionGuard {
        assert!(
            !self.inner.executing.replace(true),
            "Executor::execute_cycle cannot be called reentrantly"
        );
        ExecutionGuard(self.clone())
    }

    pub(crate) fn is_executing(&self) -> bool {
        self.inner.executing.get()
    }

    pub(crate) fn enqueue(&self, task: TaskHandle) {
        self.inner.awakened.borrow_mut().push_back(task);
    }

    pub(crate) fn append_wakes(&self, target: &mut VecDeque<TaskHandle>) {
        target.append(&mut self.inner.awakened.borrow_mut());
    }

    pub(crate) fn has_wakes(&self) -> bool {
        !self.inner.awakened.borrow().is_empty()
    }

    pub(crate) fn remove_wake(&self, task: TaskPtr) -> Option<TaskHandle> {
        let mut queue = self.inner.awakened.borrow_mut();
        let index = queue.iter().position(|queued| queued.as_ptr() == task)?;
        queue.remove(index)
    }

    pub(crate) fn clear_wakes(&self) {
        drop(self.inner.awakened.take());
    }

    pub(crate) fn close_remote_wakes(&self) {
        self.inner.wake.close_remote_wakes(&self.inner.remote_wakes);
    }

    pub(crate) fn shutdown(&self) -> &Shutdown {
        &self.inner.shutdown
    }

    pub(crate) fn monitoring(&self) -> Option<&seismograph_runtime::Runtime> {
        self.inner.monitoring.as_ref()
    }

    pub(crate) fn accept_new_tasks(&self, active: &mut VecDeque<TaskHandle>) -> usize {
        let mut new_tasks = self.inner.new_tasks.borrow_mut();
        let accepted = new_tasks.len();
        if accepted == 0 {
            return 0;
        }
        debug_assert!(active.is_empty(), "active tasks are drained at the end of each cycle");
        mem::swap(active, &mut new_tasks);
        accepted
    }

    pub(crate) fn has_new_tasks(&self) -> bool {
        !self.inner.new_tasks.borrow().is_empty()
    }

    pub(crate) fn drain_new_tasks(&self, target: &mut VecDeque<TaskHandle>) {
        target.extend(self.inner.new_tasks.borrow_mut().drain(..));
    }

    pub(crate) fn decrement_task_count(&self, count: usize) {
        self.inner.task_count.set(
            self.inner
                .task_count
                .get()
                .checked_sub(count)
                .expect("completed task count cannot exceed live task count"),
        );
    }

    pub(crate) fn task_count(&self) -> usize {
        self.inner.task_count.get()
    }

    pub(crate) fn queued_task_count(&self) -> usize {
        self.inner.new_tasks.borrow().len()
    }

    pub(crate) fn shutdown_complete(&self) -> bool {
        let shutdown_requested = self.shutdown().is_triggered();
        debug_assert!(!shutdown_requested || self.inner.new_tasks.borrow().is_empty());
        shutdown_requested && self.inner.task_count.get() == 0
    }

    pub(crate) fn add_task<F, T, I>(
        &self,
        identity: TaskIdentity,
        future: F,
        observer: I,
        monitoring: Option<seismograph_runtime::asynchronous::Task>,
        completion: T,
    ) where
        F: IntoFuture + 'static,
        F::Output: 'static,
        T: TaskCompletion<F::Output>,
        I: TaskObserver,
    {
        let mut monitoring = monitoring;
        if self.shutdown().is_triggered() {
            Self::reject_task::<F::Output, _, _>(observer, monitoring.take(), completion, self.shutdown().cause());
            return;
        }
        let future = future.into_future();
        if self.shutdown().is_triggered() {
            Self::reject_task::<F::Output, _, _>(observer, monitoring.take(), completion, self.shutdown().cause());
            return;
        }
        if let Some(monitoring) = monitoring {
            self.register_task(identity, future, observer, Monitored::new(monitoring), completion);
        } else {
            self.register_task(identity, future, observer, Unmonitored, completion);
        }
    }

    fn reject_task<R, T, I>(
        observer: I,
        monitoring: Option<seismograph_runtime::asynchronous::Task>,
        completion: T,
        cause: crate::ShutdownCause,
    ) where
        R: 'static,
        T: TaskCompletion<R>,
        I: TaskObserver,
    {
        // TaskObserver requires non-panicking cleanup. Do not add containment
        // for an observer that violates that contract.
        drop(observer);
        if let Some(mut task) = monitoring {
            task.complete(seismograph_runtime::TaskOutcome::Cancelled);
        }
        completion.cancelled(cause);
    }

    #[inline]
    fn register_task<F, T, I, M>(&self, identity: TaskIdentity, future: F, observer: I, monitoring: M, completion: T)
    where
        F: Future + 'static,
        F::Output: 'static,
        T: TaskCompletion<F::Output>,
        I: TaskObserver,
        M: crate::monitoring::MonitoringState,
    {
        let task = allocate_task(&self.inner.task_storage, identity, future, observer, monitoring, completion);
        // Keep the concrete type at this boundary so task setup can use direct calls.
        let task_handle = TaskHandle::new(task);
        let wake_signal = WakeSignal::new(self.inner.wake.clone(), task_handle.as_ptr());

        // SAFETY: The new pinned task has one live owner and no aliases have been exposed.
        let task = unsafe { task_handle.as_task() };
        task.initialize(wake_signal);
        self.inner.new_tasks.borrow_mut().push_back(task_handle);
        self.inner
            .task_count
            .set(self.inner.task_count.get().checked_add(1).expect("live task count cannot overflow"));
    }

    pub(crate) fn has_tasks(&self) -> bool {
        self.inner.task_count.get() != 0
    }

    pub(crate) fn panic_policy(&self) -> &PanicPolicy {
        &self.inner.panic_policy
    }
}

// Initial capacity for the synchronization-free owner-thread wake queue.
#[cfg(not(miri))]
const AWAKENED_CAPACITY: usize = 1024;
// Miri performance scales with memory access count.
#[cfg(miri)]
const AWAKENED_CAPACITY: usize = 4;

pub(crate) struct ExecutionGuard(ExecutorShared);

impl Drop for ExecutionGuard {
    fn drop(&mut self) {
        self.0.inner.executing.set(false);
    }
}

struct CurrentTask<'a> {
    slot: &'a Cell<Option<TaskIdentity>>,
    previous: Option<TaskIdentity>,
}

impl Drop for CurrentTask<'_> {
    fn drop(&mut self) {
        self.slot.set(self.previous);
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use super::*;

    #[test]
    fn decrement_rejects_more_completions_than_live_tasks() {
        let shared = ExecutorShared::new::<crate::TestContext>(Waker::noop().clone(), PanicPolicy::IGNORE, None);
        assert!(catch_unwind(AssertUnwindSafe(|| shared.decrement_task_count(1))).is_err());
    }

    #[test]
    fn new_executor_preallocates_an_empty_wake_queue() {
        let shared = ExecutorShared::new::<crate::TestContext>(Waker::noop().clone(), PanicPolicy::default(), None);
        assert_eq!(shared.inner.awakened.borrow().capacity(), AWAKENED_CAPACITY);
        assert!(!shared.has_wakes());
        assert!(!shared.is_executing());
    }
}
