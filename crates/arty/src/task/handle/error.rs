// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::Any;
use std::error::Error;
use std::fmt::{self, Debug, Display};

use arty_executor::ShutdownError;
use performables::sync::mutex::Mutex;
use thread_aware::ThreadAware;

use crate::runtime::ShutdownCause;

/// A task failed to return its result.
///
/// [`JoinHandle`](super::JoinHandle) returns it. It is also the underlying error
/// of [`RuntimeScheduler::block_on`](crate::task::RuntimeScheduler::block_on).
/// The `is_*` methods identify the failure.
///
/// A panic error does not restart the panic or repair application data. By
/// default, a panic in the creation or polling of an async task starts runtime
/// shutdown. [`TaskPanic::ignore`](crate::runtime::hook::TaskPanic::ignore) keeps
/// the runtime running, and `JoinHandle` still reports the panic. A panic in a
/// blocking function does not invoke the `TaskPanic` hook or stop the runtime.
/// With `panic = "abort"`, a task panic terminates the process instead.
///
/// For abnormal shutdown, [`Error::source`] returns the detailed cause. Its
/// [`Display`] output includes the panic message if the panic payload is a
/// string. A requested shutdown has no source.
///
/// # Examples
///
/// A task submitted after shutdown fails:
///
/// ```
/// # let runtime = arty::runtime::Runtime::new()?;
/// let error = runtime.scheduler().block_on(async |cx| {
///     cx.control().shutdown();
///     cx.scheduler().spawn(async |_| 42).await.unwrap_err()
/// })?;
/// assert!(error.is_shutdown());
/// # runtime.stop()?;
/// # Ok::<(), arty::runtime::Error>(())
/// ```
#[derive(ThreadAware)]
pub struct JoinError {
    #[thread_aware(skip)]
    kind: Kind,
}

enum Kind {
    // The panic value can be Send without being Sync. It is consumed, never borrowed.
    Panic(Mutex<Box<dyn Any + Send + 'static>>),
    Shutdown(Option<ShutdownError>),
    InvalidDestination,
    Cancelled,
}

impl JoinError {
    /// Returns `true` if the task panicked.
    ///
    /// With `panic = "unwind"`, Arty catches panics in a task factory, an async
    /// future, or a blocking function instead of terminating the process.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[cfg(all(feature = "macros", feature = "rt"))]
    /// # #[arty::main(panic = ignore)]
    /// # async fn main(cx: arty::task::Context) {
    /// let task = cx.scheduler().spawn(async |_| panic!("task failed"));
    /// assert!(task.await.unwrap_err().is_panic());
    /// # }
    /// # #[cfg(not(all(feature = "macros", feature = "rt")))] fn main() {}
    /// ```
    #[must_use]
    pub const fn is_panic(&self) -> bool {
        matches!(&self.kind, Kind::Panic(_))
    }

    /// Returns `true` if shutdown cancelled the task or prevented it from starting.
    #[must_use]
    pub const fn is_shutdown(&self) -> bool {
        matches!(&self.kind, Kind::Shutdown(_))
    }

    /// Identifies shutdown caused by a request or a contained task panic.
    ///
    /// Returns `None` for all other errors. If another runtime failure caused the
    /// shutdown, [`is_shutdown`](Self::is_shutdown) still returns `true`.
    ///
    /// # Examples
    ///
    /// ```
    /// # use arty::runtime::ShutdownCause;
    /// # fn report(error: &arty::task::JoinError) {
    /// match error.shutdown_cause() {
    ///     Some(ShutdownCause::Requested) => println!("shutdown was requested"),
    ///     Some(ShutdownCause::Panic) => println!("another task panicked"),
    ///     _ => println!("another failure"),
    /// }
    /// # }
    /// ```
    #[must_use]
    pub fn shutdown_cause(&self) -> Option<ShutdownCause> {
        match &self.kind {
            Kind::Shutdown(None) => Some(ShutdownCause::Requested),
            Kind::Shutdown(Some(error)) if error.is_panic() => Some(ShutdownCause::Panic),
            Kind::Shutdown(Some(_)) | Kind::Panic(_) | Kind::InvalidDestination | Kind::Cancelled => None,
        }
    }

    /// Returns `true` if the requested destination is not a worker of the runtime.
    #[must_use]
    pub const fn is_invalid_destination(&self) -> bool {
        matches!(&self.kind, Kind::InvalidDestination)
    }

    /// Returns `true` if the task or blocking function ended while the runtime kept running.
    ///
    /// This happens when the thread of the task's async worker detached, which
    /// cancels the worker's remaining tasks on that thread. It also happens when a
    /// [`Pool`](crate::runtime::threads::Pool) drops a blocking function
    /// without running it.
    #[must_use]
    pub const fn is_cancelled(&self) -> bool {
        matches!(&self.kind, Kind::Cancelled)
    }

    pub(crate) fn panicked(payload: Box<dyn Any + Send + 'static>) -> Self {
        Self {
            kind: Kind::Panic(Mutex::new(payload)),
        }
    }

    pub(crate) const fn shutdown(error: Option<ShutdownError>) -> Self {
        Self {
            kind: Kind::Shutdown(error),
        }
    }

    pub(crate) const fn invalid_destination() -> Self {
        Self {
            kind: Kind::InvalidDestination,
        }
    }

    pub(crate) const fn cancelled() -> Self {
        Self { kind: Kind::Cancelled }
    }

    /// Returns the value carried by the panic, or `None` for other failures.
    #[must_use]
    pub fn into_panic(self) -> Option<Box<dyn Any + Send + 'static>> {
        match self.kind {
            Kind::Panic(payload) => Some(payload.into_inner()),
            Kind::Shutdown(_) | Kind::InvalidDestination | Kind::Cancelled => None,
        }
    }
}

impl Debug for JoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(std::any::type_name::<Self>())
            .field("is_panic", &self.is_panic())
            .field("is_shutdown", &self.is_shutdown())
            .field("is_invalid_destination", &self.is_invalid_destination())
            .field("is_cancelled", &self.is_cancelled())
            .finish()
    }
}

impl Display for JoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match &self.kind {
            Kind::Panic(_) => "task panicked",
            Kind::Shutdown(_) => "runtime is shutting down",
            Kind::InvalidDestination => "target thread is not a worker of this runtime",
            Kind::Cancelled => "task was cancelled while the runtime kept running",
        })
    }
}

impl Error for JoinError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match &self.kind {
            Kind::Shutdown(Some(error)) => Some(error),
            Kind::Panic(_) | Kind::Shutdown(None) | Kind::InvalidDestination | Kind::Cancelled => None,
        }
    }
}
