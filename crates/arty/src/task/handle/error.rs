// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::Any;
use std::error::Error;
use std::fmt::{self, Debug, Display};

use arty_executor::ShutdownError;
use performables::sync::mutex::Mutex;
use thread_aware::ThreadAware;

use crate::runtime::ShutdownCause;

/// An error returned when a task fails to produce a result.
///
/// Returned by [`JoinHandle`](super::JoinHandle), and exposed as the error source when
/// [`RuntimeScheduler`](crate::task::RuntimeScheduler) fails in
/// [`block_on`](crate::task::RuntimeScheduler::block_on). Use the `is_*` methods to inspect the
/// failure kind, and [`source`](Error::source) for abnormal shutdown details.
///
/// # Examples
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
    #[must_use]
    pub const fn is_panic(&self) -> bool {
        matches!(&self.kind, Kind::Panic(_))
    }

    /// Returns `true` if runtime shutdown rejected or cancelled the task.
    #[must_use]
    pub const fn is_shutdown(&self) -> bool {
        matches!(&self.kind, Kind::Shutdown(_))
    }

    /// Returns the shutdown cause if a request or a task panic caused shutdown.
    ///
    /// Returns `None` for other failures, including non-panic runtime errors where
    /// [`is_shutdown`](Self::is_shutdown) is still `true`.
    #[must_use]
    pub fn shutdown_cause(&self) -> Option<ShutdownCause> {
        match &self.kind {
            Kind::Shutdown(None) => Some(ShutdownCause::Requested),
            Kind::Shutdown(Some(error)) if error.is_panic() => Some(ShutdownCause::Panic),
            Kind::Shutdown(Some(_)) | Kind::Panic(_) | Kind::InvalidDestination | Kind::Cancelled => None,
        }
    }

    /// Returns `true` if the destination is not a worker of this runtime.
    #[must_use]
    pub const fn is_invalid_destination(&self) -> bool {
        matches!(&self.kind, Kind::InvalidDestination)
    }

    /// Returns `true` if Arty cancelled the task while the runtime kept running.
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

    /// Returns the panic payload, or `None` for other failures.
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
