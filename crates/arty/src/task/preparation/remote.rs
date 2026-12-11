// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};

use arty_executor::{TaskCompletion, TaskSet};
use plurality::{Box as PoolBox, MultiPool, coerce};
use seismograph_runtime::TaskIdentity;
use seismograph_runtime::asynchronous::Task as MonitoringTask;

use crate::runtime::hook::TaskObservers;
use crate::task::Context;
use crate::task::preparation::{discard_panicking_drop, register_future, resolve_factory_panic};

thread_local! {
    static FUTURE_FACTORIES: MultiPool = MultiPool::new();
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
///
/// Dropping a `RemoteFutureFactory` without calling [`register`](Self::register)
/// disposes its captures inside panic containment.
trait ErasedFactory: Send {
    fn register(&self, cx: &Context, tasks: &TaskSet);
}

struct PendingFactory<F> {
    // A pooled box cannot move an erased FnOnce out of its slot without requiring Unpin.
    // Taking through Cell empties the slot before Drop runs, so normal registration skips
    // panic containment on drop while uninvoked disposal contains capture drop panics.
    factory: Cell<Option<F>>,
}

impl<F> PendingFactory<F> {
    const fn new(factory: F) -> Self {
        Self {
            factory: Cell::new(Some(factory)),
        }
    }
}

impl<F: FnOnce(&Context, &TaskSet) + Send + 'static> ErasedFactory for PendingFactory<F> {
    fn register(&self, cx: &Context, tasks: &TaskSet) {
        self.factory.take().expect("a remote factory is registered exactly once")(cx, tasks);
    }
}

impl<F> Drop for PendingFactory<F> {
    fn drop(&mut self) {
        if let Some(factory) = self.factory.get_mut().take() {
            discard_panicking_drop(factory);
        }
    }
}

pub(crate) struct RemoteFutureFactory {
    inner: PoolBox<dyn ErasedFactory>,
}

impl RemoteFutureFactory {
    pub(crate) fn new(factory: impl FnOnce(&Context, &TaskSet) + Send + 'static) -> Self {
        let mut factory = Some(PendingFactory::new(factory));
        let inner = FUTURE_FACTORIES
            .try_with(|pool| {
                let factory = factory.take().expect("the pooled allocation consumes the factory once");
                PoolBox::unsize(pool.alloc_box(factory), coerce!(dyn ErasedFactory))
            })
            .unwrap_or_else(|_| {
                let pool = MultiPool::new();
                let factory = factory.take().expect("the fallback allocation consumes the factory once");
                PoolBox::unsize(pool.alloc_box(factory), coerce!(dyn ErasedFactory))
            });
        Self { inner }
    }

    pub(crate) fn register(self, cx: &Context, tasks: &TaskSet) {
        self.inner.register(cx, tasks);
    }
}

/// Builds a remote task future on the destination worker and registers it with `tasks`.
///
/// Captures passed to the remote closure should mention `future_factory` before `completion`
/// so uninvoked disposal drops factory captures before notifying the join handle.
pub(crate) fn register_remote_factory<FF, F, T>(
    identity: TaskIdentity,
    monitoring: Option<MonitoringTask>,
    observers: Option<TaskObservers>,
    future_factory: FF,
    context: &Context,
    tasks: &TaskSet,
    completion: T,
) where
    FF: FnOnce(Context) -> F,
    F: Future + 'static,
    F::Output: 'static,
    T: TaskCompletion<F::Output>,
{
    let shutdown = context.dispatcher().shutdown();
    if let Some(cause) = shutdown.cause() {
        discard_panicking_drop(future_factory);
        drop(observers);
        drop(monitoring);
        completion.cancelled(cause);
        return;
    }

    let observers = observers.map(|observers| observers.relocate_to(context.thread()));
    let future = match catch_unwind(AssertUnwindSafe(|| future_factory(context.clone()))) {
        Ok(future) => future,
        Err(panic) => {
            drop(observers);
            let (panic, cause) = resolve_factory_panic(panic, monitoring, context);
            completion.panicked(panic, cause);
            return;
        }
    };

    if let Some(cause) = shutdown.cause() {
        discard_panicking_drop(future);
        drop(observers);
        drop(monitoring);
        completion.cancelled(cause);
        return;
    }

    register_future(tasks, identity, future, observers, monitoring, completion);
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Public spawning cannot inject missing TLS pools or inspect private result disposal.
mod tests {
    use std::cell::RefCell;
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
        fn factory(_: &Context, _: &TaskSet) {}

        let first = RemoteFutureFactory::new(factory);
        let address = std::ptr::from_ref(&*first.inner).cast::<()>();
        let chunks = FUTURE_FACTORIES.with(MultiPool::chunks_allocated);
        drop(first);
        let second = RemoteFutureFactory::new(factory);

        assert_eq!(std::ptr::from_ref(&*second.inner).cast::<()>(), address);
        assert_eq!(FUTURE_FACTORIES.with(MultiPool::chunks_allocated), chunks);
    }

    #[test]
    fn remote_factory_falls_back_during_thread_local_destruction() {
        let (completed, observed) = mpsc::channel();
        std::thread::spawn(move || {
            FACTORY_ON_DROP.with(|slot| {
                assert!(slot.replace(Some(FactoryOnDrop(completed))).is_none());
            });
            FUTURE_FACTORIES.with(|_| {});
        })
        .join()
        .unwrap();

        observed.recv_timeout(testing_aids::TEST_TIMEOUT).unwrap();
    }

    #[test]
    fn remote_factory_disposes_a_panicking_capture_without_unwinding() {
        let dropped = std::sync::Arc::new(AtomicBool::new(false));
        let capture_dropped = std::sync::Arc::clone(&dropped);
        let result = catch_unwind(AssertUnwindSafe(move || {
            struct PanicOnDrop(std::sync::Arc<AtomicBool>);

            impl Drop for PanicOnDrop {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Release);
                    panic!("factory drop");
                }
            }

            let capture = PanicOnDrop(capture_dropped);
            drop(RemoteFutureFactory::new(move |_, _| drop(capture)));
        }));
        result.unwrap();
        assert!(dropped.load(Ordering::Acquire));
    }
}
