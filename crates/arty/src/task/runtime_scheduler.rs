// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::panic::Location;
use std::pin::Pin;
use std::task::{Context as PollContext, Poll};

use futures::future::{FutureExt, LocalBoxFuture};
use performables::sync::channel;
use pin_project::pin_project;
use seismograph_runtime::TaskIdentity;

use crate::core::ThreadAware;
use crate::runtime::Error;
use crate::runtime::dispatch::DispatcherClient;
use crate::runtime::worker::asynchronous::LocalWorker;
use crate::task::{Context, JoinHandle};

type BoxedFutureFactory<'a, R> = Box<dyn (FnOnce(Context) -> LocalBoxFuture<'a, R>) + 'a + Send>;

struct ScopedJoin(channel::Receiver<()>);

impl Drop for ScopedJoin {
    fn drop(&mut self) {
        self.0.recv().expect_err("scoped storage signals destruction by disconnecting");
    }
}

#[pin_project]
struct ScopedStorage<T> {
    #[pin]
    inner: T,
    // Drop order matters: signal only after caller-borrowing storage is destroyed.
    completion: channel::Sender<()>,
}

impl<FF> ScopedStorage<FF> {
    fn into_future<F>(self, cx: Context) -> ScopedStorage<impl Future<Output = F::Output>>
    where
        FF: FnOnce(Context) -> F,
        F: Future,
    {
        let Self { inner, completion } = self;
        ScopedStorage {
            inner: async move { inner(cx).await },
            completion,
        }
    }
}

impl<F: Future> Future for ScopedStorage<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut PollContext<'_>) -> Poll<Self::Output> {
        self.project().inner.poll(cx)
    }
}

/// Submits tasks across an Arty runtime's workers.
///
/// Borrow it through [`Runtime::scheduler`](crate::runtime::Runtime::scheduler).
/// You cannot clone it or keep it after the `Runtime` is dropped. To keep child
/// tasks on the worker of their parent, use [`Context::scheduler`] instead.
///
/// The thread pool of the runtime chooses where new tasks start. Tasks can start
/// and finish in any order. Await required results before you stop the runtime.
///
/// To preserve the caller's source location in a spawn wrapper, see
/// [Task source locations](crate::task#task-source-locations).
#[derive(Debug)]
pub struct RuntimeScheduler {
    pub(crate) dispatcher: DispatcherClient,
}

impl RuntimeScheduler {
    pub(crate) const fn new(dispatcher: DispatcherClient) -> Self {
        Self { dispatcher }
    }

    /// Runs a task that borrows the caller's data and waits for it to finish.
    ///
    /// The factory runs on a worker, not on the calling thread. The factory and
    /// the future are dropped before this method returns, even if the task fails
    /// or is cancelled. The factory must be `Send`. The future can borrow the
    /// caller's data and need not be `Send`. The result must be `Send + 'static`,
    /// so return owned data or modify borrowed data in place. Arty does not
    /// relocate captured values or the result. The runtime keeps running after
    /// this method returns.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] if the factory or future panics, or if shutdown
    /// cancels or rejects the task. Its underlying error is a
    /// [`JoinError`](crate::task::JoinError).
    ///
    /// Also returns an error, before it submits the task, if called on any Arty
    /// worker or inside an active `futures` executor. Arty workers include task
    /// workers, blocking workers, and workers that belong to another runtime.
    ///
    /// # Examples
    ///
    /// ```
    /// # let runtime = arty::runtime::Runtime::new()?;
    /// let mut message = String::from("Hello");
    /// runtime.scheduler().block_on(async |_| message.push('!'))?;
    /// assert_eq!(message, "Hello!");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[track_caller]
    pub fn block_on<'a, FF, F, R>(&self, future_factory: FF) -> Result<R, Error>
    where
        FF: FnOnce(Context) -> F + Send + 'a,
        F: Future<Output = R> + 'a,
        R: Send + 'static,
    {
        if crate::runtime::worker::WorkerMarker::is_current() || crate::runtime::threads::BlockingTask::is_running_here() {
            return Err(Error::block_on_from_worker());
        }
        // Validate the ambient executor before any caller-borrowing work is submitted.
        drop(futures::executor::enter().map_err(Error::new)?);
        let (completion, destroyed) = channel::unbounded();
        let _join = ScopedJoin(destroyed);
        let storage = ScopedStorage {
            inner: future_factory,
            completion,
        };
        let factory: BoxedFutureFactory<'a, R> = Box::new(move |cx| storage.into_future(cx).boxed_local());
        // SAFETY: ScopedJoin cannot return or unwind until the borrowing factory/future
        // is destroyed. The final sender is dropped after those fields, including on
        // cancellation or panic. Receiving the result alone is not a destruction guarantee.
        let factory = unsafe { std::mem::transmute::<BoxedFutureFactory<'a, R>, BoxedFutureFactory<'static, R>>(factory) };
        let options = crate::task::preparation::SpawnOptions::new(
            self.dispatcher.monitoring(),
            TaskIdentity::from_location(Location::caller()),
            || crate::task::preparation::SpawnOptions::context(size_of::<F>(), None),
        );
        let task = self.dispatcher.place(factory, options);
        futures::executor::block_on(task).map_err(Error::new)
    }

    /// Lets the thread pool choose a worker for an async task, and relocates its data.
    ///
    /// Before the task starts, Arty relocates `data` to the chosen worker. It passes
    /// no source worker, because callers can use this scheduler outside the runtime.
    /// The function pointer receives a [`Context`] and the data. Its future need not
    /// be [`Send`]. The result must be `Send` but need not implement `ThreadAware`,
    /// because Arty does not relocate it. The data, future, and result must be
    /// `'static`.
    ///
    /// Use `()` for tasks without data. Before you wrap data that does not implement
    /// `ThreadAware`, read the guidance of [`Unaware`](thread_aware::Unaware).
    /// During shutdown, Arty rejects tasks. The [`JoinHandle`] reports panics in the
    /// factory or the future.
    ///
    /// # Examples
    ///
    /// ```
    /// # let runtime = arty::runtime::Runtime::new()?;
    /// let task = runtime
    ///     .scheduler()
    ///     .spawn_anywhere(String::from("Arty"), |_, name| async move { name.len() });
    /// assert_eq!(futures::executor::block_on(task)?, 4);
    /// # runtime.stop()?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[track_caller]
    pub fn spawn_anywhere<D, F, R>(&self, data: D, future_factory: fn(Context, D) -> F) -> JoinHandle<R>
    where
        D: ThreadAware + 'static,
        F: Future<Output = R> + 'static,
        R: Send + 'static,
    {
        let options = crate::task::preparation::SpawnOptions::new(
            self.dispatcher.monitoring(),
            TaskIdentity::from_location(Location::caller()),
            || crate::task::preparation::SpawnOptions::context(size_of::<F>(), LocalWorker::current_task()),
        );
        self.dispatcher.place(
            move |cx| {
                let mut data = data;
                data.relocate(None, cx.thread());
                future_factory(cx, data)
            },
            options,
        )
    }

    /// Runs a function on a thread from a blocking pool.
    ///
    /// Works like [`Scheduler::spawn_blocking`](crate::task::Scheduler::spawn_blocking).
    ///
    /// # Examples
    ///
    /// ```
    /// # let runtime = arty::runtime::Runtime::new()?;
    /// let task = runtime.scheduler().spawn_blocking(|| 6 * 7);
    /// assert_eq!(futures::executor::block_on(task)?, 42);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[track_caller]
    pub fn spawn_blocking<B, R>(&self, body: B) -> JoinHandle<R>
    where
        B: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        let identity = TaskIdentity::from_location(Location::caller());
        self.dispatcher.runtime_blocking_worker().spawn_blocking(body, identity)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
// These checks control private storage channels or consume private error sources.
mod tests {
    use std::cell::RefCell;
    use std::future::ready;
    use std::panic::{AssertUnwindSafe, catch_unwind, panic_any};
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};
    use std::task::Waker;
    use std::thread::{self, ThreadId};

    use testing_aids::TEST_TIMEOUT;

    use super::*;
    use crate::runtime::Runtime;
    use crate::task::JoinError;

    struct DropAction<F: FnMut()>(F);

    impl<F: FnMut()> Drop for DropAction<F> {
        fn drop(&mut self) {
            (self.0)();
        }
    }

    #[test]
    #[should_panic(expected = "scoped storage signals destruction by disconnecting")]
    fn scoped_join_rejects_a_completion_message() {
        let (completion, destroyed) = channel::unbounded();
        completion.send(()).unwrap();
        drop(ScopedJoin(destroyed));
    }

    fn check_storage_drop_order(panic_in_drop: bool) {
        let (completion, destroyed) = channel::unbounded();
        let observations = RefCell::new(Vec::new());
        let record = || observations.borrow_mut().push(destroyed.try_recv().unwrap_err().is_empty());
        let storage = ScopedStorage {
            inner: (
                DropAction(|| {
                    record();
                    if panic_in_drop {
                        panic_any(17u32);
                    }
                }),
                DropAction(record),
            ),
            completion,
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| drop(storage)));
        assert_eq!(
            (
                outcome.is_err(),
                observations.into_inner(),
                destroyed.try_recv().unwrap_err().is_closed()
            ),
            (panic_in_drop, vec![true, true], true,),
        );
    }

    #[test]
    fn scoped_storage_signals_after_all_borrowed_fields_drop() {
        check_storage_drop_order(false);
    }

    #[test]
    fn scoped_storage_signals_after_panicking_destructor_fields_drop() {
        check_storage_drop_order(true);
    }

    #[test]
    fn queued_scoped_factory_disconnects_after_its_borrowed_capture_drops() {
        let (completion, destroyed) = channel::unbounded();
        let mut observed = None;
        let capture = DropAction(|| observed = Some(destroyed.try_recv().unwrap_err().is_empty()));
        let storage = ScopedStorage {
            inner: move |_: Context| {
                drop(capture);
                ready(())
            },
            completion,
        };
        let queued = move |cx| storage.into_future(cx);
        drop(queued);
        assert_eq!((observed, destroyed.try_recv().unwrap_err().is_closed()), (Some(true), true),);
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct DropRecord {
        text: String,
        thread: Option<ThreadId>,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct SendOnlyResult;

    struct BorrowingFuture<'a> {
        record: &'a mut DropRecord,
        panic: Option<Arc<()>>,
        _local: Rc<()>,
    }

    impl Future for BorrowingFuture<'_> {
        type Output = SendOnlyResult;

        fn poll(mut self: Pin<&mut Self>, _: &mut PollContext<'_>) -> Poll<Self::Output> {
            if let Some(payload) = self.panic.take() {
                panic_any(payload);
            }
            Poll::Ready(SendOnlyResult)
        }
    }

    impl Drop for BorrowingFuture<'_> {
        fn drop(&mut self) {
            self.record.text.push_str("dropped");
            self.record.thread = Some(thread::current().id());
        }
    }

    #[test]
    fn ready_scoped_future_keeps_completion_connected_until_destruction() {
        let (completion, destroyed) = channel::unbounded();
        let mut record = DropRecord::default();
        let mut storage = Box::pin(ScopedStorage {
            inner: BorrowingFuture {
                record: &mut record,
                panic: None,
                _local: Rc::new(()),
            },
            completion,
        });
        let outcome = storage.as_mut().poll(&mut PollContext::from_waker(Waker::noop()));
        assert_eq!(
            (outcome, destroyed.try_recv().unwrap_err().is_empty()),
            (Poll::Ready(SendOnlyResult), true)
        );
        drop(storage);
        assert_eq!(
            (record, destroyed.try_recv().unwrap_err().is_closed()),
            (
                DropRecord {
                    text: "dropped".to_owned(),
                    thread: Some(thread::current().id())
                },
                true,
            ),
        );
    }

    #[test]
    fn scoped_join_waits_for_storage_destruction_during_caller_unwind() {
        let (completion, destroyed) = channel::unbounded();
        let record = Mutex::new(None);
        let payload = Arc::new(());
        let expected = Arc::clone(&payload);
        thread::scope(|scope| {
            let (unwinding, unwind_started) = channel::unbounded();
            let storage = ScopedStorage {
                inner: DropAction(|| *record.lock().unwrap() = Some(thread::current().id())),
                completion,
            };
            let worker = scope.spawn(move || {
                unwind_started.recv_timeout(TEST_TIMEOUT).unwrap();
                drop(storage);
            });
            let worker_id = worker.thread().id();
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                let _join = ScopedJoin(destroyed);
                let _unwind = DropAction(|| unwinding.send(()).unwrap());
                panic_any(payload);
            }));
            let actual = outcome.unwrap_err().downcast::<Arc<()>>().unwrap();
            assert_eq!((Arc::ptr_eq(&actual, &expected), *record.lock().unwrap()), (true, Some(worker_id)));
            worker.join().unwrap();
        });
    }

    // Error::into_source is private. Public block_on errors cannot return ownership
    // of the panic payload for the pointer-identity assertion.
    #[cfg(not(miri))]
    #[test]
    fn scoped_poll_panic_is_joined_after_borrowed_future_destruction() {
        let runtime = Runtime::builder()
            .thread_pool(crate::runtime::ThreadPool::new().async_workers(1))
            .on(crate::runtime::hook::TaskPanic::ignore())
            .build()
            .unwrap();
        let worker = runtime.scheduler().block_on(async |_| thread::current().id()).unwrap();
        let expected = Arc::new(());
        let payload = Some(Arc::clone(&expected));
        let mut record = DropRecord::default();
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            runtime.scheduler().block_on(async |_| {
                BorrowingFuture {
                    record: &mut record,
                    panic: payload,
                    _local: Rc::new(()),
                }
                .await
            })
        }))
        .unwrap();
        let error = outcome.unwrap_err().into_source().downcast::<JoinError>().unwrap();
        assert!(error.is_panic());
        let payload = error.into_panic().unwrap();
        assert!(Arc::ptr_eq(&payload.downcast::<Arc<()>>().unwrap(), &expected));
        assert_eq!(
            (record, runtime.scheduler().block_on(async |_| 23).unwrap()),
            (
                DropRecord {
                    text: "dropped".to_owned(),
                    thread: Some(worker)
                },
                23
            ),
        );
    }
}
