// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use arty_executor::TaskSet;
use plurality::{Box as PoolBox, MultiPool, coerce};

use crate::task::Context;
use crate::task::preparation::discard_panicking_drop;

thread_local! {
    static FUTURE_FACTORIES: MultiPool = MultiPool::new();
}

trait ErasedFactory: Send + Unpin {
    fn register(&mut self, cx: &Context, tasks: &TaskSet);
}

struct PendingFactory<F> {
    factory: Option<F>,
}

// Only the future requires pinning. This wrapper never pins the factory or its captures.
impl<F> Unpin for PendingFactory<F> {}

impl<F: FnOnce(&Context, &TaskSet) + Send + 'static> ErasedFactory for PendingFactory<F> {
    fn register(&mut self, cx: &Context, tasks: &TaskSet) {
        self.factory.take().expect("a remote factory is registered exactly once")(cx, tasks);
    }
}

impl<F> Drop for PendingFactory<F> {
    fn drop(&mut self) {
        if let Some(factory) = self.factory.take() {
            discard_panicking_drop(factory);
        }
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
///
/// Dropping a `RemoteFutureFactory` without calling [`register`](Self::register)
/// disposes its captures inside panic containment.
#[derive(derive_more::Debug)]
pub(crate) struct RemoteFutureFactory(#[debug(skip)] PoolBox<dyn ErasedFactory>);

impl RemoteFutureFactory {
    pub(crate) fn new(factory: impl FnOnce(&Context, &TaskSet) + Send + 'static) -> Self {
        let mut factory = Some(PendingFactory { factory: Some(factory) });
        let mut allocate = |pool: &MultiPool| {
            let factory = factory
                .take()
                .expect("either the thread pool or the fallback pool consumes the factory once");
            PoolBox::unsize(pool.alloc_box(factory), coerce!(dyn ErasedFactory))
        };
        Self(
            FUTURE_FACTORIES
                .try_with(&mut allocate)
                .unwrap_or_else(|_| allocate(&MultiPool::new())),
        )
    }

    pub(crate) fn register(mut self, cx: &Context, tasks: &TaskSet) {
        self.0.register(cx, tasks);
    }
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
        fn factory(_: &Context, _: &TaskSet) {}

        let first = RemoteFutureFactory::new(factory);
        let address = std::ptr::from_ref(&*first.0).cast::<()>();
        let chunks = FUTURE_FACTORIES.with(MultiPool::chunks_allocated);
        drop(first);
        let second = RemoteFutureFactory::new(factory);

        assert_eq!(std::ptr::from_ref(&*second.0).cast::<()>(), address);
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
