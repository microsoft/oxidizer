// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::Cell;

use arty_executor::TaskSet;
use plurality::{Box as PoolBox, MultiPool, coerce};
use thread_aware::ThreadAware;

use crate::runtime::worker::ThreadContext;
use crate::task::Context;
use crate::task::handle::{JoinHandle, JoinHandlePool};
use crate::task::preparation::{DeferredTaskFactory, SpawnOptions, discard_panicking_drop};

struct TaskFactory<F> {
    pending: Option<F>,
}

impl<F> TaskFactory<F> {
    fn new(inner: F) -> Self {
        Self { pending: Some(inner) }
    }

    fn into_inner(mut self) -> F {
        self.pending.take().expect("a queued factory is consumed exactly once")
    }
}

impl<F> Drop for TaskFactory<F> {
    fn drop(&mut self) {
        let Some(factory) = self.pending.take() else {
            return;
        };
        discard_panicking_drop(factory);
    }
}

/// A future factory for a remote future scheduled from a different thread.
///
/// The factory must be `Send` so Arty can move it to the destination thread.
/// The future that it creates does not need to be `Send`. The factory occupies a
/// reusable slot in the storage pool of the submitting thread. Its owning handle
/// can cross threads and outlive that pool, and does not depend on the stack of
/// the submitting thread.
///
/// The factory registers its future with the task set instead of returning it.
/// The concrete future type then stays visible, so the executor can store the
/// future inline in its task storage pool. Returning the future requires a
/// `Pin<Box<dyn Future>>` and a heap allocation for every remote spawn.
type ErasedRemoteFutureFactory = dyn Fn(Context, &TaskSet) + Send;

pub(crate) struct RemoteFutureFactory {
    inner: PoolBox<ErasedRemoteFutureFactory>,
}

fn wrap_once(factory: impl FnOnce(Context, &TaskSet) + Send + 'static) -> impl Fn(Context, &TaskSet) + Send + 'static {
    let factory = Cell::new(Some(factory));
    // A pooled box cannot move an erased FnOnce out of its slot. Take the concrete
    // closure through Cell instead, without requiring its captures to be Unpin.
    move |cx: Context, tasks: &TaskSet| {
        factory.take().expect("a remote factory is registered exactly once")(cx, tasks);
    }
}

impl RemoteFutureFactory {
    pub(crate) fn new(factory: impl FnOnce(Context, &TaskSet) + Send + 'static) -> Self {
        let mut factory = Some(wrap_once(factory));
        let inner = ThreadContext::try_with(|ctx| {
            let factory = factory.take().expect("the pooled allocation consumes the factory once");
            PoolBox::unsize(ctx.factories().alloc_box(factory), coerce!(dyn Fn(Context, &TaskSet) + Send))
        })
        .unwrap_or_else(|_| Self::allocate_fallback(factory.take().expect("the fallback allocation consumes the factory once")));
        Self { inner }
    }

    pub(crate) fn new_in(pool: &MultiPool, factory: impl FnOnce(Context, &TaskSet) + Send + 'static) -> Self {
        let factory = wrap_once(factory);
        Self {
            inner: PoolBox::unsize(pool.alloc_box(factory), coerce!(dyn Fn(Context, &TaskSet) + Send)),
        }
    }

    #[cold]
    pub(crate) fn new_fallback(factory: impl FnOnce(Context, &TaskSet) + Send + 'static) -> Self {
        Self {
            inner: Self::allocate_fallback(wrap_once(factory)),
        }
    }

    #[cold]
    fn allocate_fallback(factory: impl Fn(Context, &TaskSet) + Send + 'static) -> PoolBox<ErasedRemoteFutureFactory> {
        let pool = MultiPool::new();
        PoolBox::unsize(pool.alloc_box(factory), coerce!(dyn Fn(Context, &TaskSet) + Send))
    }

    pub(crate) fn register(self, cx: Context, tasks: &TaskSet) {
        (self.inner)(cx, tasks);
    }
}

trait FactoryAllocator {
    fn allocate(self, factory: impl FnOnce(Context, &TaskSet) + Send + 'static) -> RemoteFutureFactory;
}

struct CurrentAllocator;

impl FactoryAllocator for CurrentAllocator {
    #[inline]
    fn allocate(self, factory: impl FnOnce(Context, &TaskSet) + Send + 'static) -> RemoteFutureFactory {
        RemoteFutureFactory::new(factory)
    }
}

impl FactoryAllocator for &MultiPool {
    #[inline]
    fn allocate(self, factory: impl FnOnce(Context, &TaskSet) + Send + 'static) -> RemoteFutureFactory {
        RemoteFutureFactory::new_in(self, factory)
    }
}

struct FallbackAllocator;

impl FactoryAllocator for FallbackAllocator {
    #[cold]
    fn allocate(self, factory: impl FnOnce(Context, &TaskSet) + Send + 'static) -> RemoteFutureFactory {
        RemoteFutureFactory::new_fallback(factory)
    }
}

fn prepare_remote_with<FF, F, A>(
    allocator: A,
    result_pool: &JoinHandlePool,
    future_factory: FF,
    options: SpawnOptions,
) -> (RemoteFutureFactory, JoinHandle<F::Output>)
where
    FF: FnOnce(Context) -> F + Send + 'static,
    F: Future + 'static,
    F::Output: Send + 'static,
    A: FactoryAllocator,
{
    let (handle, result_tx) = result_pool.handle();
    let future_factory = TaskFactory::new(future_factory);
    let future_factory = allocator.allocate(move |cx, tasks| {
        let future_factory = future_factory.into_inner();
        let destination = cx.thread().clone();
        let inner = DeferredTaskFactory::new(future_factory, cx);
        options.register(&destination, tasks, inner, result_tx);
    });
    (future_factory, handle)
}

pub(crate) fn prepare_remote<FF, F>(
    result_pool: &JoinHandlePool,
    future_factory: FF,
    options: SpawnOptions,
) -> (RemoteFutureFactory, JoinHandle<F::Output>)
where
    FF: FnOnce(Context) -> F + Send + 'static,
    F: Future + 'static,
    F::Output: Send + 'static,
{
    prepare_remote_with(CurrentAllocator, result_pool, future_factory, options)
}

pub(crate) fn prepare_remote_in<FF, F>(
    pool: &MultiPool,
    result_pool: &JoinHandlePool,
    future_factory: FF,
    options: SpawnOptions,
) -> (RemoteFutureFactory, JoinHandle<F::Output>)
where
    FF: FnOnce(Context) -> F + Send + 'static,
    F: Future + 'static,
    F::Output: Send + 'static,
{
    prepare_remote_with(pool, result_pool, future_factory, options)
}

#[cold]
pub(crate) fn prepare_remote_fallback<FF, F>(
    result_pool: &JoinHandlePool,
    future_factory: FF,
    options: SpawnOptions,
) -> (RemoteFutureFactory, JoinHandle<F::Output>)
where
    FF: FnOnce(Context) -> F + Send + 'static,
    F: Future + 'static,
    F::Output: Send + 'static,
{
    prepare_remote_with(FallbackAllocator, result_pool, future_factory, options)
}

fn prepare_remote_relocating_with<FF, F, A>(
    allocator: A,
    result_pool: &JoinHandlePool,
    future_factory: FF,
    options: SpawnOptions,
) -> (RemoteFutureFactory, JoinHandle<F::Output>)
where
    FF: FnOnce(Context) -> F + Send + 'static,
    F: Future + 'static,
    F::Output: ThreadAware + 'static,
    A: FactoryAllocator,
{
    let (handle, result_tx) = result_pool.relocating_handle();
    let future_factory = TaskFactory::new(future_factory);
    let future_factory = allocator.allocate(move |cx, tasks| {
        let future_factory = future_factory.into_inner();
        let destination = cx.thread().clone();
        let inner = DeferredTaskFactory::new(future_factory, cx);
        let completion = result_tx.located(destination.clone());
        options.register(&destination, tasks, inner, completion);
    });
    (future_factory, handle)
}

/// Prepares a task whose join handle relocates the result from the worker that runs the task.
///
/// The worker is unknown until the task starts, so the result carries it.
pub(crate) fn prepare_remote_relocating<FF, F>(
    result_pool: &JoinHandlePool,
    future_factory: FF,
    options: SpawnOptions,
) -> (RemoteFutureFactory, JoinHandle<F::Output>)
where
    FF: FnOnce(Context) -> F + Send + 'static,
    F: Future + 'static,
    F::Output: ThreadAware + 'static,
{
    prepare_remote_relocating_with(CurrentAllocator, result_pool, future_factory, options)
}

pub(crate) fn prepare_remote_relocating_in<FF, F>(
    pool: &MultiPool,
    result_pool: &JoinHandlePool,
    future_factory: FF,
    options: SpawnOptions,
) -> (RemoteFutureFactory, JoinHandle<F::Output>)
where
    FF: FnOnce(Context) -> F + Send + 'static,
    F: Future + 'static,
    F::Output: ThreadAware + 'static,
{
    prepare_remote_relocating_with(pool, result_pool, future_factory, options)
}

#[cold]
pub(crate) fn prepare_remote_relocating_fallback<FF, F>(
    result_pool: &JoinHandlePool,
    future_factory: FF,
    options: SpawnOptions,
) -> (RemoteFutureFactory, JoinHandle<F::Output>)
where
    FF: FnOnce(Context) -> F + Send + 'static,
    F: Future + 'static,
    F::Output: ThreadAware + 'static,
{
    prepare_remote_relocating_with(FallbackAllocator, result_pool, future_factory, options)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Public spawning cannot inject missing TLS pools or inspect private result disposal.
mod tests {
    use std::cell::RefCell;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    use super::*;

    thread_local! {
        static FACTORY_ON_DROP: RefCell<Option<FactoryOnDrop>> = const { RefCell::new(None) };
    }

    struct FactoryOnDrop(mpsc::Sender<()>);

    impl Drop for FactoryOnDrop {
        fn drop(&mut self) {
            drop(RemoteFutureFactory::new(|_, _| {}));
            self.0.send(()).unwrap();
        }
    }

    #[test]
    fn remote_factory_reuses_its_pool_slot() {
        fn factory(_: Context, _: &TaskSet) {}

        let first = RemoteFutureFactory::new(factory);
        let address = std::ptr::from_ref(&*first.inner).cast::<()>();
        let chunks = ThreadContext::try_with(ThreadContext::factories_chunks_allocated).unwrap();
        drop(first);
        let second = RemoteFutureFactory::new(factory);

        assert_eq!(std::ptr::from_ref(&*second.inner).cast::<()>(), address);
        assert_eq!(ThreadContext::try_with(ThreadContext::factories_chunks_allocated).unwrap(), chunks);
    }

    #[test]
    fn remote_factory_falls_back_during_thread_local_destruction() {
        let (completed, observed) = mpsc::channel();
        std::thread::spawn(move || {
            FACTORY_ON_DROP.with(|slot| {
                assert!(slot.replace(Some(FactoryOnDrop(completed))).is_none());
            });
            _ = ThreadContext::try_with(|_| {});
        })
        .join()
        .unwrap();

        observed.recv_timeout(testing_aids::TEST_TIMEOUT).unwrap();
    }

    #[test]
    fn queued_factory_disposes_a_panicking_factory_without_unwinding() {
        let dropped = AtomicBool::new(false);
        let result = catch_unwind(AssertUnwindSafe(|| {
            struct PanicOnDrop<'a>(&'a AtomicBool);

            impl Drop for PanicOnDrop<'_> {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Release);
                    panic!("factory drop");
                }
            }

            drop(TaskFactory::new(PanicOnDrop(&dropped)));
        }));
        result.unwrap();
        assert!(dropped.load(Ordering::Acquire));
    }
}
