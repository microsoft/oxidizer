// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::Cell;
use std::num::NonZeroUsize;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicUsize, Ordering, fence};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::task::Waker;
use std::thread;

use many_cpus::{ProcessorSet, SystemHardware};
use performables::sync::channel;
use vicinal::worker_policy::{BindContext, BindError, BoundPolicy, WorkerGroup, WorkerGroupId, WorkerGroups, WorkerPolicy};

use crate::runtime::config::RuntimeName;
use crate::runtime::error::Error;
use crate::runtime::threads::{self, BlockingTask, RemoteTask, ThreadError, ThreadRegistry, WorkRequest};

/// The default stack size of an async worker thread. A larger `RUST_MIN_STACK` value overrides it.
// Match Rust's Tier-1 thread-stack baseline instead of platform-native defaults.
const DEFAULT_STACK_SIZE: NonZeroUsize = NonZeroUsize::new(2 * 1024 * 1024).expect("the default stack size is nonzero");

/// Default thread limit for the blocking pool.
const DEFAULT_MAX_BLOCKING_THREADS: NonZeroUsize = NonZeroUsize::new(64).expect("the default blocking thread limit is nonzero");

/// Queued tasks per worker that trigger adding another blocking thread.
const MAX_TASKS_PER_THREAD: usize = 5;

/// The thread pool that Arty provides.
///
/// [`Runtime::new`](crate::runtime::Runtime::new) and a builder without
/// [`thread_pool`](crate::runtime::RuntimeBuilder::thread_pool) use `ThreadPool::new()`.
///
/// Each async worker runs on its own thread, pinned to one processor. Workers share processors if
/// there are more workers than processors. The pool gives placed tasks to its workers in turn, and
/// each worker runs its queue in order.
///
/// Blocking functions run on a `vicinal` pool with a dynamic scaling policy. The pool starts with
/// zero blocking threads and adds threads as functions queue up, up to
/// [`max_blocking_threads`](Self::max_blocking_threads). Monitoring records these functions.
///
/// # Examples
///
/// ```
/// # use arty::runtime::{Runtime, ThreadPool};
/// let pool = ThreadPool::new().async_workers(4).max_blocking_threads(16);
/// let runtime = Runtime::builder().thread_pool(pool).build()?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug)]
pub struct ThreadPool {
    async_workers: AsyncWorkers,
    max_blocking_threads: Option<NonZeroUsize>,
    stack_size: Option<NonZeroUsize>,
    runtime_name: OnceLock<RuntimeName>,
    // `start` only appends threads that started, and `drop` joins them. A panic
    // between these steps leaves a list of real threads, so the pool stays usable.
    threads: Mutex<Vec<thread::JoinHandle<()>>>,
    // Lazily created on the first blocking task using a dynamic `vicinal` pool.
    blocking: AssertUnwindSafe<OnceLock<vicinal::Pool>>,
    placement: Placement,
}

impl ThreadPool {
    /// Creates a pool with one async worker and up to 64 blocking threads.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            async_workers: AsyncWorkers::Count(1),
            max_blocking_threads: None,
            stack_size: None,
            runtime_name: OnceLock::new(),
            threads: Mutex::new(Vec::new()),
            blocking: AssertUnwindSafe(OnceLock::new()),
            placement: Placement::new(),
        }
    }

    /// Creates a pool with one async worker for each processor that the process can use.
    ///
    /// The pool counts the processors when the runtime starts. The operating system can limit the
    /// process to fewer processors than the system has, for example in a container.
    #[must_use]
    pub const fn per_processor() -> Self {
        let mut pool = Self::new();
        pool.async_workers = AsyncWorkers::PerProcessor;
        pool
    }

    /// Starts `count` async workers.
    ///
    /// Each worker runs on its own thread, pinned to one processor. Workers share processors if
    /// `count` is larger than the number of available processors. With zero, the pool starts no
    /// thread, and cancels the tasks that the runtime places.
    #[must_use]
    pub const fn async_workers(mut self, count: usize) -> Self {
        self.async_workers = AsyncWorkers::Count(count);
        self
    }

    /// Limits the number of blocking threads. The default limit is 64.
    ///
    /// # Panics
    ///
    /// Panics if `count` is zero.
    #[must_use]
    pub const fn max_blocking_threads(mut self, count: usize) -> Self {
        assert!(count > 0, "the blocking thread limit must be greater than zero");
        self.max_blocking_threads = NonZeroUsize::new(count);
        self
    }

    /// Sets the stack size of each thread that the pool starts, in bytes.
    ///
    /// By default, async workers use 2 MiB, and blocking threads use the default of Rust threads. A
    /// larger value of the `RUST_MIN_STACK` environment variable overrides the size.
    ///
    /// # Panics
    ///
    /// Panics if `bytes` is zero.
    #[must_use]
    pub const fn stack_size(mut self, bytes: usize) -> Self {
        assert!(bytes > 0, "the stack size must be greater than zero");
        self.stack_size = NonZeroUsize::new(bytes);
        self
    }

    fn blocking_pool(&self) -> &vicinal::Pool {
        self.blocking.get_or_init(|| {
            let name = self.runtime_name.get().cloned().unwrap_or_default();
            let stack_size = self.stack_size.map(|size| select_stack_size(size, |key| std::env::var(key).ok()));
            let max_workers = self.max_blocking_threads.unwrap_or(DEFAULT_MAX_BLOCKING_THREADS);
            let policy = DynamicScalingPolicy {
                name: name.clone(),
                stack_size,
                max_workers,
            };
            vicinal::Pool::builder()
                .name(name.as_str())
                .hardware(available_hardware())
                .worker_policy(policy)
                .build()
                .expect("dynamic scaling policy starts zero workers and cannot fail binding")
        })
    }

    /// Returns the stack size of async worker threads. `environment` reads `RUST_MIN_STACK`.
    fn async_stack_size(&self, environment: impl FnOnce(&str) -> Option<String>) -> usize {
        select_stack_size(self.stack_size.unwrap_or(DEFAULT_STACK_SIZE), environment)
    }
}

impl Default for ThreadPool {
    fn default() -> Self {
        Self::new()
    }
}

/// Starts async workers and runs blocking tasks on a dynamically scaled `vicinal` pool.
///
/// [`request_remote`](threads::Pool::request_remote) returns `None` for a worker that this pool did
/// not start.
impl threads::Pool for ThreadPool {
    fn start(&self, registry: &ThreadRegistry) -> Result<(), ThreadError> {
        let placements = self.async_workers.placements(&available_processors());
        let stack_size = self.async_stack_size(|name| std::env::var(name).ok());
        let name = registry.runtime_name();
        _ = self.runtime_name.set(name.clone());
        let slots = self.placement.create(placements.len())?;
        // Workers attach one after another, so that their order in the runtime
        // matches the index in their thread names.
        for (index, processor) in placements.into_iter().enumerate() {
            let registry = registry.clone();
            let slots = Arc::clone(&slots);
            // #[gamma::skip(literal.int_decrement, literal.int_increment, reason = "Each worker sends one message, and this thread waits for it, so any capacity works.")]
            let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), Error>>(1);
            // #[gamma::skip(try.propagate_to_unwrap, reason = "Only a failure to create a thread reaches this error, and no test can make thread creation fail.")]
            let thread = spawn_thread(&name.async_worker(index), stack_size, move || {
                // Pin first, so that the worker records the memory region of its processor.
                processor.pin_current_thread_to();
                match registry.attach_worker() {
                    Ok(worker) => {
                        let _slot = CurrentSlot::enter(&slots, index, worker.waker());
                        _ = ready_tx.send(Ok(()));
                        drop(ready_tx);
                        // Returns when runtime shutdown reaches this worker.
                        worker.run();
                    }
                    Err(error) => _ = ready_tx.send(Err(error)),
                }
            })?;
            self.threads.lock().unwrap_or_else(PoisonError::into_inner).push(thread);
            // A closed channel without a message means that the thread panicked before it attached.
            ready_rx.recv().unwrap_or_else(|_| Err(Error::worker_panicked()))?;
        }
        Ok(())
    }

    fn submit_remote(&self, task: RemoteTask) {
        self.placement.submit_remote(task);
    }

    fn request_remote(&self, _request: &WorkRequest<'_>) -> Option<RemoteTask> {
        self.placement.next()
    }

    fn execute_blocking(&self, task: BlockingTask) {
        self.blocking_pool().scheduler().spawn_and_forget(move || task.run());
    }
}

impl Drop for ThreadPool {
    fn drop(&mut self) {
        // The runtime drops its thread pool after every worker stopped, on a thread that is
        // not one of the pool's workers. A drop on a worker must not join its own thread.
        let current = thread::current().id();
        let threads = self.threads.get_mut().unwrap_or_else(PoisonError::into_inner).drain(..);
        for thread in threads.filter(|thread| thread.thread().id() != current) {
            if let Err(panic) = thread.join() {
                // The runtime already recorded the failure as its shutdown cause.
                arty_executor::discard_task_panic_payload(panic);
            }
        }
        // The blocking pool drops with its field after this, which shuts down vicinal.
    }
}

/// Gives the tasks that the runtime places to the async workers of a [`ThreadPool`] in turn.
#[derive(Debug)]
struct Placement {
    slots: OnceLock<Arc<[Slot]>>,
    next: AtomicUsize,
}

/// The queue and the waker of one async worker of a [`ThreadPool`].
#[derive(Debug)]
struct Slot {
    sender: channel::Sender<RemoteTask>,
    receiver: channel::Receiver<RemoteTask>,
    waker: OnceLock<Waker>,
}

thread_local! {
    /// The slot of the `ThreadPool` worker on this thread: the address of the slots of its pool, and its index.
    static CURRENT_SLOT: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
}

impl Placement {
    const fn new() -> Self {
        Self {
            slots: OnceLock::new(),
            next: AtomicUsize::new(0),
        }
    }

    /// Creates one slot for each of `count` workers.
    fn create(&self, count: usize) -> Result<Arc<[Slot]>, ThreadError> {
        let slots: Arc<[Slot]> = (0..count)
            .map(|_| {
                let (sender, receiver) = channel::unbounded();
                Slot {
                    sender,
                    receiver,
                    waker: OnceLock::new(),
                }
            })
            .collect();
        if self.slots.set(Arc::clone(&slots)).is_err() {
            return Err(ThreadError::new("a ThreadPool can start only once"));
        }
        Ok(slots)
    }

    /// Queues `task` for the next worker in turn, and wakes that worker.
    fn submit_remote(&self, task: RemoteTask) {
        let Some(slots) = self.slots.get() else { return };
        let Some(count) = NonZeroUsize::new(slots.len()) else { return };
        // This counter only chooses a worker; it does not publish any worker state.
        let index = self.next.fetch_add(1, Ordering::Relaxed) % count;
        let slot = &slots[index];
        // The pool keeps the receiver, so the channel never closes.
        _ = slot.sender.send(task);
        // A worker asks again before it sleeps, so its own submissions need no wake.
        if
        // #[gamma::skip(cond.always_true, call.replace_with_default, call_result.default, tag = "equivalent", reason = "A worker that its own submission wakes asks its pool once more before it sleeps, so the extra wake changes nothing.")]
        CURRENT_SLOT.get() != Some((slots_address(slots), index)) {
            slot.wake();
        }
    }

    /// Returns the next task in the queue of the worker on this thread.
    fn next(&self) -> Option<RemoteTask> {
        let slots = self.slots.get()?;
        let (address, index) = CURRENT_SLOT.get()?;
        if address != slots_address(slots) {
            return None;
        }
        slots[index].receiver.try_recv().ok()
    }
}

impl Slot {
    fn wake(&self) {
        // The worker stores its waker right after it attaches, then asks for its first
        // task. Before that, the fences make sure that either this thread sees the
        // waker, or the worker sees the job when it asks.
        let waker = self.waker.get().or_else(|| {
            // #[gamma::skip(stmt.delete_call, reason = "The fence orders the job against a waker that the worker stores at the same time. Only a concurrency model checker can observe a missing fence.")]
            fence(Ordering::SeqCst);
            self.waker.get()
        });
        if let Some(waker) = waker {
            waker.wake_by_ref();
        }
    }
}

fn slots_address(slots: &Arc<[Slot]>) -> usize {
    // #[gamma::skip(expr.decrement, expr.increment, tag = "equivalent", reason = "Every caller compares two results of this function, so the same offset on both sides changes nothing.")]
    Arc::as_ptr(slots).cast::<Slot>().addr()
}

/// Marks this thread as the worker of one slot, until the worker stops.
struct CurrentSlot<'a>(&'a Slot);

impl<'a> CurrentSlot<'a> {
    // #[gamma::skip(parameter.default_shadow, tag = "timeout", reason = "When every worker marks slot 0, the workers of the other slots never receive their tasks, so the test run hangs.")]
    fn enter(slots: &'a Arc<[Slot]>, index: usize, waker: &Waker) -> Self {
        let slot = &slots[index];
        _ = slot.waker.set(waker.clone());
        // Pairs with the fence in `Slot::wake`.
        // #[gamma::skip(stmt.delete_call, reason = "The fence orders the waker against a job that another thread queues at the same time. Only a concurrency model checker can observe a missing fence.")]
        fence(Ordering::SeqCst);
        CURRENT_SLOT.set(Some((slots_address(slots), index)));
        Self(slot)
    }
}

impl Drop for CurrentSlot<'_> {
    // #[gamma::skip(fn_value.unit, reason = "The worker empties its queue with cancel_jobs before it leaves run. This drop only cancels tasks that reach the queue after that, which a test cannot order with the stop of the worker.")]
    fn drop(&mut self) {
        // #[gamma::skip(stmt.delete_call, reason = "The thread of a ThreadPool worker ends right after its worker stops, so nothing reads the mark again.")]
        CURRENT_SLOT.set(None);
        // The worker stopped. Later tasks for it fail to queue, which cancels them,
        // and dropping the queued ones cancels them too.
        // #[gamma::skip(stmt.delete_assign, reason = "Only a task that reaches the queue after the worker stopped needs the closed queue, and a test cannot order that with the stop of the worker.")]
        _ = self.0.receiver.close();
        // #[gamma::skip(cond.negate, result.is_ok_to_is_err, tag = "timeout", reason = "The negated loop never ends while the queue is empty, so the test run hangs.")]
        while self.0.receiver.try_recv().is_ok() {}
    }
}

/// How many async workers a [`ThreadPool`] starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AsyncWorkers {
    Count(usize),
    PerProcessor,
}

impl AsyncWorkers {
    /// Returns one processor for each worker, in the order of the workers.
    pub(crate) fn placements(self, available: &ProcessorSet) -> Vec<ProcessorSet> {
        let processors = sorted_singletons(available);
        match self {
            Self::Count(count) => processors.iter().cycle().take(count).cloned().collect(),
            Self::PerProcessor => processors,
        }
    }
}

/// Starts with zero blocking threads and adds workers as backlog grows up to `max_workers`.
#[derive(Debug)]
struct DynamicScalingPolicy {
    name: RuntimeName,
    stack_size: Option<usize>,
    max_workers: NonZeroUsize,
}

impl WorkerPolicy for DynamicScalingPolicy {
    fn bind(self, context: BindContext<'_>) -> Result<impl BoundPolicy, BindError> {
        let group = context.groups().add(self.name.as_str().to_owned());
        Ok(BoundDynamicScalingPolicy {
            group,
            name: self.name,
            stack_size: self.stack_size,
            max_workers: self.max_workers.get(),
            spawned: AtomicUsize::new(0),
        })
    }
}

#[derive(Debug)]
struct BoundDynamicScalingPolicy {
    group: WorkerGroup,
    name: RuntimeName,
    stack_size: Option<usize>,
    max_workers: usize,
    spawned: AtomicUsize,
}

impl BoundDynamicScalingPolicy {
    fn should_grow(&self, current: usize) -> bool {
        current == 0 || self.group.queue_len() >= current.saturating_mul(MAX_TASKS_PER_THREAD)
    }

    #[cold]
    fn try_spawn_worker(&self) {
        let Ok(index) = self.spawned.fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
            (current < self.max_workers && self.should_grow(current)).then(|| current + 1)
        }) else {
            return;
        };
        let worker = self.group.add_worker();
        let mut builder = thread::Builder::new().name(self.name.blocking_worker(index));
        if let Some(stack_size) = self.stack_size {
            builder = builder.stack_size(stack_size);
        }
        builder
            .spawn(move || worker.run())
            .expect("blocking worker thread creation must succeed");
    }
}

impl BoundPolicy for BoundDynamicScalingPolicy {
    fn select_group(&self, _groups: &WorkerGroups) -> WorkerGroupId {
        let current = self.spawned.load(Ordering::Acquire);
        if current < self.max_workers && self.should_grow(current) {
            self.try_spawn_worker();
        }
        self.group.id()
    }
}

fn spawn_thread(name: &str, stack_size: usize, task: impl FnOnce() + Send + 'static) -> std::io::Result<thread::JoinHandle<()>> {
    // #[gamma::skip(expr.decrement, expr.increment, reason = "Thread creation rounds a stack size up to whole pages, so one byte more or less changes nothing.")]
    thread::Builder::new().name(name.to_owned()).stack_size(stack_size).spawn(task)
}

fn select_stack_size(configured: NonZeroUsize, environment: impl FnOnce(&str) -> Option<String>) -> usize {
    configured
        .get()
        // #[gamma::skip(literal.int_increment, reason = "configured is NonZeroUsize, so max(configured, 0) and max(configured, 1) coincide.")]
        .max(environment("RUST_MIN_STACK").unwrap_or_default().parse().unwrap_or(0))
}

fn available_hardware() -> SystemHardware {
    #[cfg(all(miri, any(test, feature = "test-util")))]
    {
        SystemHardware::fake(many_cpus::fake::HardwareBuilder::from_counts(
            NonZeroUsize::new(6).expect("six is nonzero"),
            NonZeroUsize::new(2).expect("two is nonzero"),
        ))
    }
    #[cfg(not(all(miri, any(test, feature = "test-util"))))]
    {
        SystemHardware::current().clone()
    }
}

pub(crate) fn available_processors() -> ProcessorSet {
    available_hardware().processors()
}

fn sorted_singletons(processors: &ProcessorSet) -> Vec<ProcessorSet> {
    let mut processors: Vec<_> = processors.decompose().into_iter().collect();
    // #[gamma::skip(iter.first_to_last, reason = "decompose produces singleton processor sets, whose first and last processor are identical.")]
    // #[gamma::skip(iter.remove_sort, reason = "decompose returns the processors in ID order on every supported platform, so the sort only guards that order.")]
    processors.sort_by_key(|processor| processor.processors().first().id());
    processors
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Public runtime construction cannot inject processor sets or the environment.
mod tests {
    use many_cpus::fake::HardwareBuilder;

    use super::*;

    /// Counts the wakes of a waker.
    #[derive(Default)]
    struct Wakes(AtomicUsize);

    impl std::task::Wake for Wakes {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn a_slot_wakes_its_worker_only_after_the_worker_stored_its_waker() {
        let slots = Placement::new().create(1).unwrap();
        let wakes = Arc::new(Wakes::default());

        // No worker attached yet. It finds the task when it asks for its first task.
        slots[0].wake();
        _ = slots[0].waker.set(Waker::from(Arc::clone(&wakes)));
        slots[0].wake();

        assert_eq!(wakes.0.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_count_repeats_processors_in_id_order() {
        let ids: Vec<_> = AsyncWorkers::Count(10)
            .placements(&fake_processors(4))
            .into_iter()
            .map(|processor| processor.processors().first().id())
            .collect();

        assert_eq!(ids, vec![0, 1, 2, 3, 0, 1, 2, 3, 0, 1]);
    }

    #[test]
    fn a_count_can_use_fewer_processors_or_none() {
        assert_eq!(AsyncWorkers::Count(2).placements(&fake_processors(4)).len(), 2);
        assert!(AsyncWorkers::Count(0).placements(&fake_processors(4)).is_empty());
    }

    #[test]
    fn per_processor_uses_each_available_processor_once() {
        let ids: Vec<_> = AsyncWorkers::PerProcessor
            .placements(&fake_processors(4))
            .into_iter()
            .map(|processor| processor.processors().first().id())
            .collect();

        assert_eq!(ids, vec![0, 1, 2, 3]);
    }

    #[test]
    fn settings_select_the_worker_count_and_the_blocking_configuration() {
        assert_eq!(ThreadPool::new().async_workers, AsyncWorkers::Count(1));
        assert_eq!(ThreadPool::default().async_workers, AsyncWorkers::Count(1));
        assert_eq!(ThreadPool::per_processor().async_workers, AsyncWorkers::PerProcessor);
        assert_eq!(ThreadPool::new().async_workers(3).async_workers, AsyncWorkers::Count(3));
        let configured = ThreadPool::new().max_blocking_threads(3).stack_size(4096);
        assert_eq!(configured.max_blocking_threads, NonZeroUsize::new(3));
        assert_eq!(configured.stack_size, NonZeroUsize::new(4096));
    }

    #[test]
    #[should_panic(expected = "the blocking thread limit must be greater than zero")]
    fn a_zero_blocking_thread_limit_panics() {
        _ = ThreadPool::new().max_blocking_threads(0);
    }

    #[test]
    #[should_panic(expected = "the stack size must be greater than zero")]
    fn a_zero_stack_size_panics() {
        _ = ThreadPool::new().stack_size(0);
    }

    #[test]
    fn async_workers_use_two_mebibytes_unless_configured() {
        assert_eq!(ThreadPool::new().async_stack_size(|_| None), 2_097_152);
        assert_eq!(ThreadPool::new().stack_size(4096).async_stack_size(|_| None), 4096);
    }

    #[test]
    fn stack_selection_uses_the_named_environment_lower_bound() {
        let configured = NonZeroUsize::new(16_384).unwrap();
        for (environment, expected) in [
            (None, 16_384),
            (Some(""), 16_384),
            (Some("invalid"), 16_384),
            (Some("1"), 16_384),
            (Some("32768"), 32_768),
            (Some("99999999999999999999999999999999999999"), 16_384),
        ] {
            assert_eq!(
                select_stack_size(configured, |name| {
                    assert_eq!(name, "RUST_MIN_STACK");
                    environment.map(str::to_owned)
                }),
                expected
            );
        }
    }

    fn fake_processors(count: usize) -> ProcessorSet {
        SystemHardware::fake(HardwareBuilder::from_counts(
            NonZeroUsize::new(count).unwrap(),
            NonZeroUsize::new(1).unwrap(),
        ))
        .processors()
    }
}
