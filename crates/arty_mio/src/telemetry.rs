// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Emits classified driver lifecycle and failure events.

use std::borrow::Cow;
use std::error::Error;
use std::thread::ThreadId;
use std::{fmt, io};

use arty_io_core::{DriverError, DriverRole};
use data_privacy::{DataClass, classified};
use observed::{Sink, emit, event};

use crate::error::{ContextNotAttached, DriverClosed, DriverClosedDuringRegistration, TokenSpaceExhausted};

/// Classifies runtime and worker metadata.
static SYSTEM_METADATA: DataClass = DataClass::new("arty", "SystemMetadata");
/// Classifies driver error text.
static IO_DRIVER_ERROR_MESSAGE: DataClass = DataClass::new("arty", "IoDriverErrorMessage");

#[classified(SYSTEM_METADATA)]
#[derive(Clone)]
/// Carries a classified worker identifier.
struct WorkerId(String);

#[classified(SYSTEM_METADATA)]
#[derive(Clone, Copy)]
/// Carries a stable operation label.
struct OperationLabel(&'static str);

#[classified(SYSTEM_METADATA)]
#[derive(Clone, Copy)]
/// Carries a stable driver outcome label.
struct OutcomeLabel(&'static str);

#[classified(SYSTEM_METADATA)]
#[derive(Clone)]
/// Carries a bounded error category.
struct ErrorKindLabel(Cow<'static, str>);

#[classified(IO_DRIVER_ERROR_MESSAGE)]
#[derive(Clone)]
/// Carries classified driver error text.
struct ErrorMessage(String);

impl ErrorMessage {
    /// Formats an error for a classified event.
    fn new(error: &(impl fmt::Display + ?Sized)) -> Self {
        Self(error.to_string())
    }
}

#[derive(Clone, Copy)]
/// Selects the lifecycle phase for a driver failure.
pub(crate) enum DriverOperation {
    /// Reports driver creation.
    Creation,
    /// Reports a driver cycle.
    Cycle,
    /// Reports driver shutdown.
    Shutdown,
}

impl DriverOperation {
    /// Returns the classified lifecycle label.
    const fn label(self) -> OperationLabel {
        OperationLabel(match self {
            Self::Creation => "creation",
            Self::Cycle => "cycle",
            Self::Shutdown => "shutdown",
        })
    }
}

#[derive(Clone, Copy)]
/// Selects the result of driver shutdown.
pub(crate) enum DriverOutcome {
    /// Reports successful shutdown.
    Succeeded,
    /// Reports failed shutdown.
    Failed,
}

impl DriverOutcome {
    /// Returns the classified outcome label.
    const fn label(self) -> OutcomeLabel {
        OutcomeLabel(match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
        })
    }
}

#[derive(Clone, Copy)]
/// Selects a native source operation.
pub(crate) enum SourceOperation {
    /// Reports source registration.
    Registration,
    /// Reports source deregistration.
    Deregistration,
}

impl SourceOperation {
    /// Returns the classified operation label.
    const fn label(self) -> OperationLabel {
        OperationLabel(match self {
            Self::Registration => "registration",
            Self::Deregistration => "deregistration",
        })
    }
}

/// Reports successful driver creation.
pub(crate) fn report_driver_started(sink: &Sink, role: DriverRole, worker_id: ThreadId) {
    emit!(
        sink,
        DriverStarted {
            role,
            worker_id: worker_id_label(worker_id),
        }
    );
}

/// Reports a driver lifecycle failure.
pub(crate) fn report_driver_failed(sink: &Sink, role: DriverRole, worker_id: ThreadId, operation: DriverOperation, error: &DriverError) {
    emit!(
        sink,
        DriverFailed {
            role,
            worker_id: worker_id_label(worker_id),
            operation: operation.label(),
            error_kind: driver_error_kind(error),
            error: ErrorMessage::new(error),
        }
    );
}

/// Reports driver shutdown.
pub(crate) fn report_driver_stopped(sink: &Sink, role: DriverRole, worker_id: ThreadId, outcome: DriverOutcome) {
    emit!(
        sink,
        DriverStopped {
            role,
            worker_id: worker_id_label(worker_id),
            outcome: outcome.label(),
        }
    );
}

/// Reports a native source operation failure.
pub(crate) fn report_source_operation_failed(sink: &Sink, operation: SourceOperation, error: &(dyn Error + 'static)) {
    emit!(
        sink,
        SourceOperationFailed {
            operation: operation.label(),
            error_kind: error_kind(error),
            error: ErrorMessage::new(error),
        }
    );
}

/// Reports registration through a context without a driver.
pub(crate) fn report_context_attachment_failed(sink: &Sink, error: &(dyn Error + 'static)) {
    emit!(
        sink,
        ContextAttachmentFailed {
            error_kind: error_kind(error),
            error: ErrorMessage::new(error),
        }
    );
}

/// Formats a worker identifier for telemetry.
fn worker_id_label(worker_id: ThreadId) -> WorkerId {
    WorkerId(format!("{worker_id:?}"))
}

/// Converts an I/O error into a bounded category.
fn io_error_kind(error: &io::Error) -> ErrorKindLabel {
    ErrorKindLabel(Cow::Owned(format!("{:?}", error.kind())))
}

/// Classifies a driver error by its retained cause.
fn driver_error_kind(error: &DriverError) -> ErrorKindLabel {
    error_kind(error)
}

/// Derives a bounded category from an error chain.
fn error_kind(error: &(dyn Error + 'static)) -> ErrorKindLabel {
    if let Some(error) = error.downcast_ref::<io::Error>() {
        return io_error_kind(error);
    }
    if error.is::<ContextNotAttached>() {
        return ErrorKindLabel(Cow::Borrowed("NotConnected"));
    }
    if error.is::<TokenSpaceExhausted>() {
        return ErrorKindLabel(Cow::Borrowed("TokenSpaceExhausted"));
    }
    if error.is::<DriverClosed>() || error.is::<DriverClosedDuringRegistration>() {
        return ErrorKindLabel(Cow::Borrowed("DriverClosed"));
    }
    error.source().map_or_else(|| ErrorKindLabel(Cow::Borrowed("Driver")), error_kind)
}

#[event("arty.mio.driver.started")]
#[debug("Mio driver started")]
#[counter(name = "arty.mio.driver.started")]
/// Describes successful driver creation.
struct DriverStarted {
    #[dimension(log = "io.driver.role", metric = "io.driver.role")]
    #[data_class(SYSTEM_METADATA.clone())]
    /// Identifies the worker's driver role.
    role: DriverRole,
    #[dimension(log = "worker.id")]
    /// Identifies the worker thread.
    worker_id: WorkerId,
}

#[event("arty.mio.driver.failed")]
#[error("Mio driver failed")]
#[counter(name = "arty.mio.driver.failed")]
/// Describes a driver lifecycle failure.
struct DriverFailed {
    #[dimension(log = "io.driver.role", metric = "io.driver.role")]
    #[data_class(SYSTEM_METADATA.clone())]
    /// Identifies the driver's role.
    role: DriverRole,
    #[dimension(log = "worker.id")]
    /// Identifies the worker thread.
    worker_id: WorkerId,
    #[dimension(log = "operation", metric = "operation")]
    /// Identifies the lifecycle phase.
    operation: OperationLabel,
    #[dimension(log = "error.kind", metric = "error.kind")]
    /// Classifies the retained error cause.
    error_kind: ErrorKindLabel,
    #[dimension(log = "error.message")]
    /// Carries classified error text.
    error: ErrorMessage,
}

#[event("arty.mio.driver.stopped")]
#[debug("Mio driver stopped")]
#[counter(name = "arty.mio.driver.stopped")]
/// Describes completed driver shutdown.
struct DriverStopped {
    #[dimension(log = "io.driver.role", metric = "io.driver.role")]
    #[data_class(SYSTEM_METADATA.clone())]
    /// Identifies the driver's role.
    role: DriverRole,
    #[dimension(log = "worker.id")]
    /// Identifies the worker thread.
    worker_id: WorkerId,
    #[dimension(log = "outcome", metric = "outcome")]
    /// Identifies the shutdown result.
    outcome: OutcomeLabel,
}

#[event("arty.mio.source.operation_failed")]
#[error("Mio source operation failed")]
#[counter(name = "arty.mio.source.operation_failed")]
/// Describes a native source operation failure.
struct SourceOperationFailed {
    #[dimension(log = "operation", metric = "operation")]
    /// Identifies the source operation.
    operation: OperationLabel,
    #[dimension(log = "error.kind", metric = "error.kind")]
    /// Classifies the source error.
    error_kind: ErrorKindLabel,
    #[dimension(log = "error.message")]
    /// Carries classified source error text.
    error: ErrorMessage,
}

#[event("arty.mio.context.attachment_failed")]
#[error("Mio context is not attached to a driver")]
#[counter(name = "arty.mio.context.attachment_failed")]
/// Describes registration without a driver attachment.
struct ContextAttachmentFailed {
    #[dimension(log = "error.kind", metric = "error.kind")]
    /// Classifies the attachment error.
    error_kind: ErrorKindLabel,
    #[dimension(log = "error.message")]
    /// Carries classified attachment error text.
    error: ErrorMessage,
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::{DriverOperation, DriverOutcome, SourceOperation, error_kind};
    use crate::error::{DriverClosed, DriverClosedDuringRegistration, TokenSpaceExhausted};

    #[test]
    fn error_classification_follows_the_error_chain() {
        assert_eq!(error_kind(&io::Error::from(io::ErrorKind::PermissionDenied)).0, "PermissionDenied");
        assert_eq!(error_kind(&io::Error::other("source")).0, "Other");
        assert_eq!(error_kind(&TokenSpaceExhausted::new()).0, "TokenSpaceExhausted");
        assert_eq!(error_kind(&DriverClosed::new()).0, "DriverClosed");
        assert_eq!(error_kind(&DriverClosedDuringRegistration::new()).0, "DriverClosed");
        assert_eq!(error_kind(&Nested::new(io::ErrorKind::Interrupted)).0, "Interrupted");
        assert_eq!(error_kind(&GenericError).0, "Driver");
    }

    #[test]
    fn lifecycle_labels_are_stable() {
        assert_eq!(DriverOperation::Creation.label().0, "creation");
        assert_eq!(DriverOperation::Cycle.label().0, "cycle");
        assert_eq!(DriverOperation::Shutdown.label().0, "shutdown");
        assert_eq!(DriverOutcome::Succeeded.label().0, "succeeded");
        assert_eq!(DriverOutcome::Failed.label().0, "failed");
        assert_eq!(SourceOperation::Registration.label().0, "registration");
        assert_eq!(SourceOperation::Deregistration.label().0, "deregistration");
        _ = DriverOperation::Creation.label();
        _ = DriverOutcome::Succeeded.label();
    }

    #[derive(Debug)]
    struct GenericError;

    impl std::fmt::Display for GenericError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("generic")
        }
    }

    impl std::error::Error for GenericError {}

    #[derive(Debug)]
    struct Nested(io::Error);

    impl Nested {
        fn new(kind: io::ErrorKind) -> Self {
            Self(io::Error::from(kind))
        }
    }

    impl std::fmt::Display for Nested {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("nested")
        }
    }

    impl std::error::Error for Nested {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }
}
