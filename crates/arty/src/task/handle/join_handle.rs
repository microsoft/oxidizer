// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::pin::Pin;
use std::task::{self, Poll, ready};

use arty_executor::ShutdownCause;
use events_once::PooledReceiver;
use thread_aware::{Thread, ThreadAware};

use super::JoinError;
use super::channel::{Delivery, Located};
use crate::runtime::Shutdown;
use crate::runtime::worker::LocalWorker;

#[cfg(test)]
mod cancellation_tests {
    use arty_executor::TaskCompletion;

    use super::*;
    use crate::task::handle::join_channel;

    #[test]
    fn cancelled_sender_publishes_an_error_instead_of_only_closing_the_channel() {
        let (mut handle, sender) = join_channel::<()>(&Shutdown::default());
        sender.cancelled(ShutdownCause::default());
        let State::Pending(rx) = &mut handle.state else {
            panic!("a new join handle must retain its raw receiver");
        };
        let mut context = task::Context::from_waker(task::Waker::noop());
        assert!(matches!(Pin::new(rx).poll(&mut context), Poll::Ready(Ok(Err(_)))));
    }

    #[test]
    fn a_channel_that_closes_without_a_result_reports_cancellation() {
        let events = events_once::EventLake::new();
        let relocating_events = events_once::EventLake::new();
        let (tx, rx) = events.rent();
        let handle = JoinHandle::<()>::new(rx);
        let (relocating_tx, relocating_rx) = relocating_events.rent();
        let relocating = JoinHandle::<()>::relocating(relocating_rx);

        // Only a raw channel closes without a result. A `Sender` always sends a result, which
        // reports shutdown after the runtime stopped, so the handle keeps no shutdown state.
        drop((tx, relocating_tx));

        for error in [handle.join().unwrap_err(), relocating.join().unwrap_err()] {
            assert!(error.is_cancelled());
            assert!(!error.is_shutdown());
        }
    }
}

/// A future that resolves to the result of a spawned task.
///
/// Dropping a `JoinHandle` does not cancel its task. When a [`Scheduler`](crate::task::Scheduler)
/// spawns a task with [`spawn_anywhere`](crate::task::Scheduler::spawn_anywhere) or
/// [`spawn_at`](crate::task::Scheduler::spawn_at), Arty relocates the result to the worker that
/// awaits it.
///
/// # Panics
///
/// Panics if polled after completion.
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
}

enum State<R>
where
    R: Send + 'static,
{
    Pending(PooledReceiver<Delivery<R>>),
    /// The result carries the worker that produced it, and relocates from there.
    ///
    /// The function pointer keeps the [`ThreadAware`] bound on registration
    /// instead of every `JoinHandle`.
    PendingRelocating {
        rx: PooledReceiver<Delivery<Located<R>>>,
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
    pub(super) fn new(rx: PooledReceiver<Delivery<R>>) -> Self {
        Self { state: State::Pending(rx) }
    }

    /// Creates a handle that relocates a successful result from the worker that produced it.
    pub(super) fn relocating(rx: PooledReceiver<Delivery<Located<R>>>) -> Self
    where
        R: ThreadAware,
    {
        Self {
            state: State::PendingRelocating { rx, relocate: R::relocate },
        }
    }

    pub(crate) fn shutdown(cause: ShutdownCause) -> Self {
        Self {
            state: State::Error(Some(ImmediateError::Shutdown(cause))),
        }
    }

    pub(crate) fn try_from_shutdown(shutdown: &Shutdown) -> Option<Self> {
        shutdown.cause().map(Self::shutdown)
    }

    pub(crate) fn invalid_destination() -> Self {
        Self {
            state: State::Error(Some(ImmediateError::InvalidDestination)),
        }
    }

    #[cfg(test)]
    pub(crate) fn join(self) -> Result<R, JoinError> {
        futures::executor::block_on(self)
    }
}

impl<R> Future for JoinHandle<R>
where
    R: Send + 'static,
{
    type Output = Result<R, JoinError>;

    fn poll(self: Pin<&mut Self>, cx: &mut task::Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();

        let result = match &mut this.state {
            State::Pending(rx) => ready!(Pin::new(rx).poll(cx))
                .unwrap_or_else(|_| Err(JoinError::cancelled()))
                .map(|(value, _shutdown)| value),
            State::PendingRelocating { rx, relocate } => {
                let delivery = ready!(Pin::new(rx).poll(cx)).unwrap_or_else(|_| Err(JoinError::cancelled()));
                delivery.map(|(Located { mut value, source }, _shutdown)| {
                    if let Some(destination) = LocalWorker::current_thread() {
                        relocate(&mut value, Some(&source), &destination);
                    }
                    value
                })
            }
            State::Error(error) => Err(error
                .take()
                .expect("an immediate join error is returned exactly once")
                .into_join_error()),
            State::Completed => unreachable!("JoinHandle polled after completion"),
        };

        this.state = State::Completed;
        Poll::Ready(result)
    }
}
