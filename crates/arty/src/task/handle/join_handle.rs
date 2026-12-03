// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::pin::Pin;
use std::task::{self, Poll};

use arty_executor::ShutdownCause;
use events_once::PooledReceiver;
use thread_aware::{Thread, ThreadAware};

use super::JoinError;
use super::channel::Located;
use crate::runtime::Shutdown;
use crate::runtime::worker::asynchronous::LocalWorker as AsyncLocalWorker;
use crate::runtime::worker::blocking::{LocalWorker as BlockingLocalWorker, PoolIdentity};

#[cfg(test)]
mod cancellation_tests {
    use arty_executor::TaskCompletion;

    use super::*;
    use crate::task::handle::JoinHandlePool;

    #[test]
    fn cancelled_sender_publishes_an_error_instead_of_only_closing_the_channel() {
        let pool = JoinHandlePool::new(Shutdown::default());
        let (mut handle, sender) = pool.handle::<()>();
        sender.cancelled(ShutdownCause::default());
        let State::Pending { rx, .. } = &mut handle.state else {
            panic!("a new join handle must retain its raw receiver");
        };
        let mut context = task::Context::from_waker(task::Waker::noop());
        assert!(matches!(Pin::new(rx).poll(&mut context), Poll::Ready(Ok(Err(_)))));
    }

    #[test]
    fn a_channel_that_closes_without_a_result_reports_the_runtime_state() {
        let events = events_once::EventLake::new();
        let relocating_events = events_once::EventLake::new();
        for stopped in [false, true] {
            let shutdown = Shutdown::default();
            let (tx, rx) = events.rent();
            let handle = JoinHandle::<()>::new(rx, shutdown.clone());
            let (relocating_tx, relocating_rx) = relocating_events.rent();
            let relocating = JoinHandle::<()>::relocating(relocating_rx, shutdown.clone());
            if stopped {
                shutdown.begin(ShutdownCause::default());
            }

            drop((tx, relocating_tx));

            for error in [handle.join().unwrap_err(), relocating.join().unwrap_err()] {
                assert_eq!((error.is_shutdown(), error.is_cancelled()), (stopped, !stopped));
            }
        }
    }
}

/// A future that returns an async or blocking task's result.
///
/// Awaiting it returns `Ok(result)`, or a [`JoinError`] if the task panicked or
/// shutdown cancelled it. If the task returns its own `Result<T, E>`, awaiting it
/// produces `Result<Result<T, E>, JoinError>`. The result must be `Send + 'static`.
///
/// Dropping this value does not cancel its task or rethrow a task panic. Pending
/// async tasks complete only while the runtime runs.
///
/// Arty relocates the results of
/// [`Scheduler::spawn_anywhere`](crate::task::Scheduler::spawn_anywhere) and
/// [`Scheduler::spawn_at`](crate::task::Scheduler::spawn_at) to the Arty async
/// worker that awaits them. It does not relocate other results, or results
/// awaited outside an Arty async worker.
///
/// # Panics
///
/// Panics if polled again after it returns its result. A `JoinHandle` for a
/// blocking task also panics if another function of the same blocking pool of a
/// [`ThreadPool`](crate::runtime::ThreadPool) polls it directly, because such a
/// wait can stop the pool.
/// Polling also panics if the [`ThreadAware`] implementation of the result panics
/// during relocation, which the trait forbids.
///
/// # Examples
///
/// ```
/// # #[cfg(all(feature = "macros", feature = "rt"))]
/// # #[arty::main]
/// # async fn main(cx: arty::task::Context) -> Result<(), arty::task::JoinError> {
/// let task = cx.scheduler().spawn(async |_| 42);
/// assert_eq!(task.await?, 42);
/// # Ok(())
/// # }
/// # #[cfg(not(all(feature = "macros", feature = "rt")))] fn main() {}
/// ```
#[derive(derive_more::Debug)]
pub struct JoinHandle<R>
where
    R: Send + 'static,
{
    #[debug(ignore)]
    state: State<R>,
    blocking_pool: Option<PoolIdentity>,
}

enum State<R>
where
    R: Send + 'static,
{
    Pending {
        rx: PooledReceiver<Result<R, JoinError>>,
        shutdown: Shutdown,
    },
    /// The result carries the worker that produced it, and relocates from there.
    ///
    /// The function pointer keeps the [`ThreadAware`] bound on registration
    /// instead of every `JoinHandle`.
    PendingRelocating {
        rx: PooledReceiver<Result<Located<R>, JoinError>>,
        shutdown: Shutdown,
        relocate: fn(&mut R, Option<&Thread>, &Thread),
    },
    Error(Option<ImmediateError>),
    Completed,
}

enum ImmediateError {
    Shutdown(ShutdownCause),
    InvalidDestination,
}

impl ImmediateError {
    fn into_join_error(self) -> JoinError {
        match self {
            Self::Shutdown(cause) => JoinError::shutdown(cause.into_error()),
            Self::InvalidDestination => JoinError::invalid_destination(),
        }
    }
}

impl<R> JoinHandle<R>
where
    R: Send + 'static,
{
    pub(super) fn new(rx: PooledReceiver<Result<R, JoinError>>, shutdown: Shutdown) -> Self {
        Self {
            state: State::Pending { rx, shutdown },
            blocking_pool: None,
        }
    }

    /// Creates a handle that relocates a successful result from the worker that produced it.
    pub(super) fn relocating(rx: PooledReceiver<Result<Located<R>, JoinError>>, shutdown: Shutdown) -> Self
    where
        R: ThreadAware,
    {
        Self {
            state: State::PendingRelocating {
                rx,
                shutdown,
                relocate: R::relocate,
            },
            blocking_pool: None,
        }
    }

    pub(crate) fn shutdown(cause: ShutdownCause) -> Self {
        Self {
            state: State::Error(Some(ImmediateError::Shutdown(cause))),
            blocking_pool: None,
        }
    }

    pub(crate) fn try_from_shutdown(shutdown: &Shutdown) -> Option<Self> {
        shutdown.cause().map(Self::shutdown)
    }

    pub(crate) fn invalid_destination() -> Self {
        Self {
            state: State::Error(Some(ImmediateError::InvalidDestination)),
            blocking_pool: None,
        }
    }

    pub(crate) fn blocking_pool(mut self, pool: PoolIdentity) -> Self {
        self.blocking_pool = Some(pool);
        self
    }

    #[cfg(test)]
    pub(crate) fn join(self) -> Result<R, JoinError> {
        futures::executor::block_on(self)
    }
}

/// The error of a channel that closed without a result.
///
/// A sender that drops without a result publishes its own error. The channel
/// closes without a value only if that publication fails.
fn disconnected(shutdown: &Shutdown) -> JoinError {
    match shutdown.state() {
        crate::runtime::ShutdownState::Started => JoinError::shutdown(shutdown.error()),
        crate::runtime::ShutdownState::Running => JoinError::cancelled(),
    }
}

fn assert_not_current_blocking_pool(blocking_pool: Option<&PoolIdentity>) {
    assert!(
        !blocking_pool.is_some_and(BlockingLocalWorker::is_current_pool),
        "blocking JoinHandle cannot be polled while the current blocking pool waits for it"
    );
}

impl<R> Future for JoinHandle<R>
where
    R: Send + 'static,
{
    type Output = Result<R, JoinError>;

    fn poll(self: Pin<&mut Self>, cx: &mut task::Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        // #[gamma::skip(call_result.default, reason = "The assertion returns unit; default_after still executes the assertion.")]
        assert_not_current_blocking_pool(this.blocking_pool.as_ref());

        let result = match &mut this.state {
            State::Pending { rx, shutdown } => Pin::new(rx)
                .poll(cx)
                .map(|result| result.unwrap_or_else(|_| Err(disconnected(shutdown)))),
            State::PendingRelocating { rx, shutdown, relocate } => Pin::new(rx).poll(cx).map(|result| {
                result
                    .unwrap_or_else(|_| Err(disconnected(shutdown)))
                    .map(|Located { mut value, source }| {
                        if let Some(destination) = AsyncLocalWorker::current_thread() {
                            relocate(&mut value, Some(&source), &destination);
                        }
                        value
                    })
            }),
            State::Error(error) => Poll::Ready(Err(error
                .take()
                .expect("an immediate join error is returned exactly once")
                .into_join_error())),
            State::Completed => unreachable!("JoinHandle polled after completion"),
        };

        if result.is_ready() {
            this.state = State::Completed;
        }
        result
    }
}
