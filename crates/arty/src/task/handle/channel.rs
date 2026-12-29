// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::mem::ManuallyDrop;
use std::panic::{AssertUnwindSafe, catch_unwind};

use arty_executor::{ShutdownCause, TaskCompletion, TaskPanicPayload, discard_task_panic_payload};
use events_once::{EventLake, PooledSender};
use thread_aware::{Thread, ThreadAware};

use crate::runtime::worker::LocalWorker;
use crate::runtime::{Shutdown, ShutdownState};
use crate::task::{JoinError, JoinHandle};

thread_local! {
    /// Per-submitting-thread pool for task result channels, avoiding cross-thread lock contention.
    static RESULT_EVENTS: EventLake = EventLake::new();
}

fn rent_result_channel<T: Send + 'static>() -> (PooledSender<T>, events_once::PooledReceiver<T>) {
    RESULT_EVENTS.try_with(EventLake::rent).unwrap_or_else(|_| EventLake::new().rent())
}

/// Creates result-channel endpoints that share one runtime shutdown state.
#[inline] // Callgrind showed that without the hint, every spawn calls this function.
pub(crate) fn join_channel<R: Send + 'static>(shutdown: &Shutdown) -> (JoinHandle<R>, Sender<R>) {
    let (tx, rx) = rent_result_channel();
    (JoinHandle::new(rx), Sender(Some((tx, shutdown.clone()))))
}

/// Creates endpoints whose result carries the worker that produced it.
///
/// The join handle relocates the result from that worker when an Arty
/// worker receives it.
pub(crate) fn relocating_join_channel<R: ThreadAware + 'static>(shutdown: &Shutdown) -> (JoinHandle<R>, LocatedSender<R>) {
    let (tx, rx) = rent_result_channel();
    (JoinHandle::relocating(rx), LocatedSender(Sender(Some((tx, shutdown.clone())))))
}

/// A task result and the worker that produced it.
pub(crate) struct Located<R> {
    pub(crate) value: R,
    pub(crate) source: Thread,
}

/// Adapts executor completion into a result channel that records the producing worker.
#[derive(derive_more::Debug)]
pub(crate) struct LocatedSender<R: Send + 'static>(Sender<Located<R>>);

impl<R: Send + 'static> TaskCompletion<R> for LocatedSender<R> {
    fn completed(self, result: R) {
        self.0.completed(Located {
            value: result,
            source: LocalWorker::current_thread().expect("only a worker polling its executor can complete a relocating task"),
        });
    }

    fn panicked(self, panic: TaskPanicPayload, cause: Option<ShutdownCause>) {
        self.0.panicked(panic, cause);
    }

    fn cancelled(self, cause: ShutdownCause) {
        self.0.cancelled(cause);
    }
}

/// A task result with the shutdown state of its sender, or the error of the task.
///
/// The joiner drops the shutdown state, so its reference count stays on the thread that joins.
pub(super) type Delivery<R> = Result<(R, Shutdown), JoinError>;

/// Adapts executor completion into Arty's result channel.
///
/// It publishes an executor shutdown cause before it notifies the joiner and
/// contains failures from result notification or sender disposal.
#[derive(derive_more::Debug)]
pub(crate) struct Sender<R: Send + 'static>(#[debug(ignore)] Option<(PooledSender<Delivery<R>>, Shutdown)>);

impl<R: Send + 'static> Sender<R> {
    pub(crate) fn is_shutdown_started(&self) -> bool {
        matches!(self.shutdown().state(), ShutdownState::Started)
    }

    fn shutdown(&self) -> &Shutdown {
        &self
            .0
            .as_ref()
            .expect("a result sender keeps its shutdown state until it publishes")
            .1
    }

    #[inline] // Callgrind showed that without the hint, each blocking task calls this function.
    fn publish(self, result: Result<R, JoinError>) {
        // The sender is empty after the take, but Callgrind showed that the compiler still calls
        // its drop glue for each result. `ManuallyDrop` skips that call.
        let (tx, shutdown) = ManuallyDrop::new(self)
            .0
            .take()
            .expect("an Arty result sender publishes at most one result");
        let result = result.map(|value| (value, shutdown));
        discard_unwind(|| tx.send(result));
    }
}

impl<R: Send + 'static> TaskCompletion<R> for Sender<R> {
    fn completed(self, result: R) {
        self.publish(Ok(result));
    }

    fn panicked(self, panic: TaskPanicPayload, cause: Option<ShutdownCause>) {
        if let Some(cause) = cause {
            self.shutdown().begin(cause);
        }
        self.publish(Err(JoinError::panicked(panic)));
    }

    fn cancelled(self, cause: ShutdownCause) {
        // Detaching one worker cancels its tasks while the runtime keeps running.
        if is_worker_detached(&cause) {
            // #[gamma::skip(stmt.delete_call, reason = "Without this result, the sender drops and publishes the same cancellation, because a detaching worker does not stop the runtime.")]
            self.publish(Err(JoinError::cancelled()));
            return;
        }
        // Drop publishes the authoritative shutdown error after the cause is set.
        self.shutdown().begin(cause);
    }
}

/// The executor shutdown cause that a detaching async worker uses for its own tasks.
#[ohno::error]
#[display("the async worker of this task detached from its thread")]
pub(crate) struct WorkerDetached;

pub(crate) fn worker_detached() -> ShutdownCause {
    arty_executor::ShutdownError::new(WorkerDetached::new()).into()
}

fn is_worker_detached(cause: &ShutdownCause) -> bool {
    cause.as_error().is_some_and(|error| error.inner().is::<WorkerDetached>())
}

impl<R: Send + 'static> Drop for Sender<R> {
    fn drop(&mut self) {
        // `publish` skips this drop, so the sender still holds its channel here.
        let Some((tx, shutdown)) = self.0.take() else { return };
        // A sender drops without a result when a pool drops a blocking function, or
        // when a worker discards a submission. The error records whether the runtime
        // stopped at this moment, so a later shutdown does not change it.
        let error = match shutdown.state() {
            ShutdownState::Started => JoinError::shutdown(shutdown.error()),
            ShutdownState::Running => JoinError::cancelled(),
        };
        discard_unwind(|| tx.send(Err(error)));
    }
}

fn discard_unwind(action: impl FnOnce()) {
    if let Err(panic) = catch_unwind(AssertUnwindSafe(action)) {
        discard_task_panic_payload(panic);
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
// Public joins cannot independently disconnect senders or delay shutdown-cause publication.
mod tests {
    use std::pin::Pin;
    use std::task::{Context, Poll, Waker};

    use super::*;

    fn assert_shutdown_source(error: &JoinError, expected: &arty_executor::ShutdownError) {
        let mut source = Some(error as &dyn std::error::Error);
        let mut found = false;
        while let Some(current) = source {
            if let Some(shutdown) = current.downcast_ref::<arty_executor::ShutdownError>() {
                assert!(std::ptr::addr_eq(shutdown.inner(), expected.inner()));
                found = true;
                break;
            }
            source = current.source();
        }
        assert!(found, "shutdown error is missing from the error chain");
    }

    #[test]
    fn private_sender_disposal_contains_a_panicking_panic_payload() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Payload(Arc<AtomicUsize>);
        impl Drop for Payload {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
                panic!("sender disposal panic payload");
            }
        }
        let drops = Arc::new(AtomicUsize::new(0));
        std::panic::catch_unwind(|| discard_unwind(|| std::panic::panic_any(Payload(Arc::clone(&drops))))).unwrap();
        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn cancelled_sender_publishes_error_and_completed_handle_cannot_be_repolled() {
        let (mut handle, sender) = join_channel::<u32>(&Shutdown::default());
        let mut context = Context::from_waker(Waker::noop());
        assert!(Pin::new(&mut handle).poll(&mut context).is_pending());
        sender.cancelled(ShutdownCause::default());
        let Poll::Ready(Err(error)) = Pin::new(&mut handle).poll(&mut context) else {
            panic!("cancellation must publish its terminal result");
        };
        assert!(error.is_shutdown());
        assert!(!error.is_panic());
        let panic = std::panic::catch_unwind(AssertUnwindSafe(|| Pin::new(&mut handle).poll(&mut context))).unwrap_err();
        let message = panic
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
            .unwrap();
        assert!(message.ends_with("JoinHandle polled after completion"), "{message}");
        for (error, panic, invalid) in [
            (JoinError::panicked(Box::new(17)), true, false),
            (JoinError::shutdown(None), false, false),
            (JoinError::invalid_destination(), false, true),
        ] {
            let output = format!("{error:?}");
            assert!(output.contains(&format!("is_panic: {panic}")), "{output}");
            assert!(output.contains(&format!("is_invalid_destination: {invalid}")), "{output}");
        }
    }

    #[test]
    fn completion_delivers_the_result_to_the_handle() {
        let (mut handle, sender) = join_channel::<u32>(&Shutdown::default());

        assert!(Pin::new(&mut handle).poll(&mut Context::from_waker(Waker::noop())).is_pending());
        sender.completed(42);

        assert_eq!(handle.join().unwrap(), 42);
    }

    #[test]
    fn cancellation_reports_shutdown() {
        let (mut handle, sender) = join_channel::<u32>(&Shutdown::default());

        sender.cancelled(ShutdownCause::default());

        assert!(matches!(
            Pin::new(&mut handle).poll(&mut Context::from_waker(Waker::noop())),
            Poll::Ready(Err(error)) if error.is_shutdown()
        ));
    }

    #[test]
    fn disconnected_sender_reports_cancellation_while_the_runtime_runs() {
        let (mut handle, sender) = join_channel::<u32>(&Shutdown::default());

        drop(sender);

        assert!(matches!(
            Pin::new(&mut handle).poll(&mut Context::from_waker(Waker::noop())),
            Poll::Ready(Err(error)) if error.is_cancelled() && !error.is_shutdown()
        ));
    }

    #[test]
    fn detached_worker_cancellation_does_not_start_shutdown() {
        let shutdown = Shutdown::default();
        let (handle, sender) = join_channel::<u32>(&shutdown);

        sender.cancelled(worker_detached());

        assert!(handle.join().unwrap_err().is_cancelled());
        assert_eq!(shutdown.state(), crate::runtime::ShutdownState::Running);
    }

    #[test]
    fn cancellation_preserves_the_executor_shutdown_cause() {
        let (handle, sender) = join_channel::<u32>(&Shutdown::default());
        let cause = ShutdownCause::panic(&"task panic");
        let expected = cause.as_error().unwrap().clone();

        sender.cancelled(cause);
        let error = handle.join().unwrap_err();

        assert!(error.is_shutdown());
        // Intentional implementation-detail check: verify cancellation retains the original shutdown cause.
        assert_shutdown_source(&error, &expected);
    }

    #[test]
    fn cancellation_preserves_the_authoritative_runtime_shutdown_cause() {
        let shutdown = Shutdown::default();
        let (handle, sender) = join_channel::<u32>(&shutdown);
        let cause = ShutdownCause::panic(&"first task panic");
        let expected = cause.as_error().unwrap().clone();
        shutdown.begin(cause);

        sender.cancelled(ShutdownCause::panic(&"later task panic"));
        let error = handle.join().unwrap_err();

        assert!(error.is_shutdown());
        // Intentional implementation-detail check: verify the first panic remains authoritative.
        assert_shutdown_source(&error, &expected);
    }

    #[test]
    fn requested_shutdown_remains_authoritative_over_a_later_panic() {
        let shutdown = Shutdown::default();
        let (handle, sender) = join_channel::<u32>(&shutdown);
        shutdown.begin(ShutdownCause::default());

        sender.cancelled(ShutdownCause::panic(&"later task panic"));
        let error = handle.join().unwrap_err();

        assert!(error.is_shutdown());
        assert!(matches!(error.shutdown_cause(), Some(crate::runtime::ShutdownCause::Requested)));
    }

    #[test]
    fn disconnection_preserves_the_runtime_shutdown_cause() {
        let shutdown = Shutdown::default();
        let (handle, sender) = join_channel::<u32>(&shutdown);
        let cause = ShutdownCause::panic(&"task panic");
        let expected = cause.as_error().unwrap().clone();

        shutdown.begin(cause);
        drop(sender);
        let error = handle.join().unwrap_err();

        assert!(error.is_shutdown());
        // Intentional implementation-detail check: verify disconnection retains the runtime shutdown cause.
        assert_shutdown_source(&error, &expected);
    }

    #[test]
    fn receiving_a_panic_does_not_start_shutdown() {
        let shutdown = Shutdown::default();
        let (handle, sender) = join_channel::<u32>(&shutdown);

        sender.panicked(Box::new(42_u32), None);
        let error = handle.join().unwrap_err();

        assert_eq!(*error.into_panic().unwrap().downcast::<u32>().unwrap(), 42);
        assert_eq!(shutdown.state(), crate::runtime::ShutdownState::Running);
    }

    #[test]
    fn panic_preserves_the_executor_shutdown_cause_before_joining() {
        let shutdown = Shutdown::default();
        let (handle, sender) = join_channel::<u32>(&shutdown);
        let cause = ShutdownCause::panic(&42_u32);
        let expected = cause.as_error().unwrap().clone();

        sender.panicked(Box::new(42_u32), Some(cause));

        assert!(std::ptr::addr_eq(shutdown.error().unwrap().inner(), expected.inner()));
        assert_eq!(*handle.join().unwrap_err().into_panic().unwrap().downcast::<u32>().unwrap(), 42);
    }

    #[test]
    fn a_located_sender_forwards_panic_causes_and_cancellations() {
        let shutdown = Shutdown::default();
        let (panicked, sender) = relocating_join_channel::<u32>(&shutdown);
        sender.panicked(Box::new(42_u32), Some(ShutdownCause::default()));

        assert!(panicked.join().unwrap_err().is_panic());
        assert_eq!(shutdown.state(), crate::runtime::ShutdownState::Started);

        let (cancelled, sender) = relocating_join_channel::<u32>(&Shutdown::default());
        sender.cancelled(ShutdownCause::default());

        assert!(cancelled.join().unwrap_err().is_shutdown());
    }
}
