// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::error::Error as StdError;
use std::fmt::{self, Display};

use arty_executor::{ShutdownCause, ShutdownError};
use arty_io_core::DriverError;
use performables::arc::Arc;
use thread_aware::{Thread, ThreadAware};

use crate::runtime::shutdown::Shutdown;

/// Describes a failure reported while creating, running, or stopping Arty.
///
/// Use [`Display`] and [`source`](StdError::source) to inspect the failure. If
/// [`RuntimeScheduler`](crate::task::RuntimeScheduler) reports a task panic or
/// cancellation from
/// [`block_on`](crate::task::RuntimeScheduler::block_on), the source is a
/// [`JoinError`](crate::task::JoinError).
///
/// The error is thread-neutral. Relocation keeps its boxed source,
/// including an error returned by an I/O options provider.
#[derive(Debug)]
pub struct Error {
    source: Box<dyn StdError + Send + Sync>,
}

impl Error {
    pub(crate) fn new(source: impl Into<Box<dyn StdError + Send + Sync>>) -> Self {
        Self { source: source.into() }
    }

    pub(crate) fn invalid_name() -> Self {
        Self::new(RuntimeValidation::InvalidName)
    }

    pub(crate) fn block_on_from_worker() -> Self {
        Self::new(RuntimeValidation::BlockOnFromWorker)
    }

    pub(crate) fn thread_already_attached() -> Self {
        Self::new(RuntimeValidation::ThreadAlreadyAttached)
    }

    pub(crate) fn io_outside_worker() -> Self {
        Self::new(IoOutsideWorkerError::new())
    }

    pub(crate) fn io_context_unavailable() -> Self {
        Self::new(IoContextUnavailableError::new())
    }

    pub(crate) fn runtime_shutting_down() -> Self {
        Self::new(RuntimeShuttingDownError::new())
    }

    pub(crate) fn io_failure(error: Arc<DriverError>) -> Self {
        Self::new(IoFailure::caused_by(SharedDriverError(error)))
    }

    pub(crate) fn shutdown_failure(error: ShutdownError) -> Self {
        Self::new(ShutdownFailure::caused_by(error))
    }

    pub(crate) fn from_shutdown(shutdown: &Shutdown) -> Option<Self> {
        shutdown
            .cause()
            .map(|cause| cause.into_error().map_or_else(Self::runtime_shutting_down, Self::shutdown_failure))
    }

    pub(crate) fn worker_panicked() -> Self {
        Self::new(WorkerPanicked::new())
    }

    #[cfg(any(test, feature = "macros"))]
    pub(crate) fn into_source(self) -> Box<dyn StdError + Send + Sync> {
        self.source
    }

    pub(crate) fn into_shutdown_cause(self) -> ShutdownCause {
        ShutdownError::new(self).into()
    }
}

impl Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Display::fmt(self.source.as_ref(), f)
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(self.source.as_ref())
    }
}

impl ThreadAware for Error {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RuntimeValidation {
    InvalidName,
    BlockOnFromWorker,
    ThreadAlreadyAttached,
}

impl Display for RuntimeValidation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidName => "runtime name must not contain a null character",
            Self::BlockOnFromWorker => "block_on cannot be called from an Arty worker",
            Self::ThreadAlreadyAttached => "the thread is already an Arty worker or runs a blocking function",
        })
    }
}

impl StdError for RuntimeValidation {}

#[ohno::error]
#[display("I/O context access cannot synchronously cross between Arty workers")]
struct IoOutsideWorkerError;

#[ohno::error]
#[display("the runtime is shutting down")]
struct RuntimeShuttingDownError;

#[ohno::error]
#[display("I/O context is unavailable because initialization failed")]
struct IoContextUnavailableError;

#[ohno::error]
struct IoFailure;

#[ohno::error]
struct ShutdownFailure;

#[ohno::error]
#[display("a runtime worker panicked")]
struct WorkerPanicked;

#[derive(Debug)]
struct SharedDriverError(Arc<DriverError>);

impl Display for SharedDriverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Display::fmt(self.0.as_ref(), f)
    }
}

impl StdError for SharedDriverError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(self.0.as_ref())
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
// These tests exercise errors assembled from private wrappers.
mod tests {
    use std::io;
    use std::thread::current;

    use thread_aware::ThreadBuilder;

    use super::*;

    #[test]
    fn internal_constructor_preserves_display_context() {
        let error = Error::new(io::Error::other("thread creation context"));
        assert!(error.to_string().contains("thread creation context"));
    }

    #[test]
    fn internal_constructor_preserves_typed_source() {
        let error = Error::new(io::Error::from(io::ErrorKind::PermissionDenied));
        // Intentional implementation-detail check: verify the original I/O cause remains available.
        let mut source = Some(&error as &dyn StdError);
        let mut found = false;
        while let Some(current) = source {
            if let Some(error) = current.downcast_ref::<io::Error>() {
                assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
                found = true;
                break;
            }
            source = current.source();
        }
        assert!(found, "typed I/O error is missing from the error chain");
    }

    #[test]
    fn relocation_preserves_typed_source() {
        let mut error = Error::new(io::Error::other("options failed"));
        let destination = ThreadBuilder::default().build(current().id());

        error.relocate(None, &destination);

        // Intentional implementation-detail check: verify relocation keeps the owned I/O cause.
        let mut source = Some(&error as &dyn StdError);
        let mut found = false;
        while let Some(current) = source {
            if let Some(error) = current.downcast_ref::<io::Error>() {
                assert_eq!(error.kind(), io::ErrorKind::Other);
                found = true;
                break;
            }
            source = current.source();
        }
        assert!(found, "relocated I/O error is missing from the error chain");
    }

    #[test]
    fn internal_constructor_preserves_boxed_source() {
        let source: Box<dyn StdError + Send + Sync> = Box::new(io::Error::from(io::ErrorKind::TimedOut));
        let error = Error::new(source);
        // Intentional implementation-detail check: verify boxed constructors retain the I/O cause.
        let mut source = Some(&error as &dyn StdError);
        let mut found = false;
        while let Some(current) = source {
            if let Some(error) = current.downcast_ref::<io::Error>() {
                assert_eq!(error.kind(), io::ErrorKind::TimedOut);
                found = true;
                break;
            }
            source = current.source();
        }
        assert!(found, "boxed I/O error is missing from the error chain");
    }

    #[test]
    fn validation_failures_report_display_context() {
        let cases = [
            (Error::invalid_name(), "runtime name must not contain a null character"),
            (Error::block_on_from_worker(), "block_on cannot be called from an Arty worker"),
        ];

        for (error, message) in cases {
            assert_eq!(error.to_string(), message);
        }
    }

    #[test]
    fn io_failure_preserves_driver_error_as_its_source() {
        let error = Error::io_failure(Arc::new(DriverError::from_message("driver failed")));
        // Intentional implementation-detail check: verify the underlying driver failure remains reachable.
        let mut source = Some(&error as &dyn StdError);
        let mut found = false;
        while let Some(current) = source {
            if let Some(driver) = current.downcast_ref::<DriverError>() {
                assert!(driver.to_string().contains("driver failed"));
                found = true;
                break;
            }
            source = current.source();
        }
        assert!(found, "driver error is missing from the error chain");
    }

    #[test]
    fn shutdown_failure_preserves_the_shared_shutdown_source() {
        let shutdown = ShutdownError::new(io::Error::other("runtime subsystem failed"));
        let expected = shutdown.clone();
        let error = Error::shutdown_failure(shutdown);
        // Intentional implementation-detail check: verify wrapping preserves the shared shutdown cause.
        let mut source = Some(&error as &dyn StdError);
        let mut found = false;
        while let Some(current) = source {
            if let Some(shutdown) = current.downcast_ref::<ShutdownError>() {
                assert!(std::ptr::addr_eq(shutdown.inner(), expected.inner()));
                found = true;
                break;
            }
            source = current.source();
        }
        assert!(found, "shutdown error is missing from the error chain");
    }

    #[test]
    fn io_validation_failures_report_display_context() {
        let outside_worker = Error::io_outside_worker();
        let shutting_down = Error::runtime_shutting_down();
        let unavailable = Error::io_context_unavailable();

        assert_eq!(
            outside_worker.to_string(),
            "I/O context access cannot synchronously cross between Arty workers"
        );
        assert_eq!(shutting_down.to_string(), "the runtime is shutting down");
        assert_eq!(unavailable.to_string(), "I/O context is unavailable because initialization failed");
    }
}
