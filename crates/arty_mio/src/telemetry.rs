// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::error::Error;
use std::thread::ThreadId;
use std::{fmt, io};

use arty_io_core::{DriverError, DriverRole};
use data_privacy::classified;
use observed::{Sink, emit, event};

use crate::error::{ContextNotAttached, DriverClosed, DriverClosedDuringRegistration, TokenSpaceExhausted};

static SYSTEM_METADATA: data_privacy::DataClass = data_privacy::DataClass::new("arty", "SystemMetadata");
static IO_DRIVER_ERROR_MESSAGE: data_privacy::DataClass = data_privacy::DataClass::new("arty", "IoDriverErrorMessage");

#[classified(SYSTEM_METADATA)]
#[derive(Clone)]
/// Classified worker identifier used in Mio lifecycle events.
struct WorkerId(String);

#[classified(SYSTEM_METADATA)]
#[derive(Clone, Copy)]
/// Classified operation name used as a log and metric dimension.
struct OperationLabel(&'static str);

#[classified(SYSTEM_METADATA)]
#[derive(Clone, Copy)]
/// Classified result name for completed driver lifecycle events.
struct OutcomeLabel(&'static str);

#[classified(SYSTEM_METADATA)]
#[derive(Clone)]
/// Classified error-kind name used to group Mio failures.
struct ErrorKindLabel(String);

#[classified(IO_DRIVER_ERROR_MESSAGE)]
#[derive(Clone)]
/// Classified text for an I/O driver error that must follow telemetry policy.
struct ErrorMessage(String);

impl ErrorMessage {
    fn new(error: &(impl fmt::Display + ?Sized)) -> Self {
        Self(error.to_string())
    }
}

#[derive(Clone, Copy)]
/// Driver phase that supplies the operation dimension for failure telemetry.
pub(crate) enum DriverOperation {
    /// Creates the driver for an Arty worker.
    Creation,
    /// Runs one driver polling cycle.
    Cycle,
    /// Stops the driver for an Arty worker.
    Shutdown,
}

impl DriverOperation {
    const fn label(self) -> OperationLabel {
        OperationLabel(match self {
            Self::Creation => "creation",
            Self::Cycle => "cycle",
            Self::Shutdown => "shutdown",
        })
    }
}

#[derive(Clone, Copy)]
/// Final result reported when a Mio driver stops.
pub(crate) enum DriverOutcome {
    /// The driver stopped without a lifecycle failure.
    Succeeded,
    /// The driver stopped because its lifecycle failed.
    Failed,
}

impl DriverOutcome {
    const fn label(self) -> OutcomeLabel {
        OutcomeLabel(match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
        })
    }
}

#[derive(Clone, Copy)]
/// Native source operation that can emit a failure event.
pub(crate) enum SourceOperation {
    /// Adds a source to the native Mio registry.
    Registration,
    /// Removes a source from the native Mio registry.
    Deregistration,
}

impl SourceOperation {
    const fn label(self) -> OperationLabel {
        OperationLabel(match self {
            Self::Registration => "registration",
            Self::Deregistration => "deregistration",
        })
    }
}

pub(crate) fn report_driver_started(sink: &Sink, role: DriverRole, worker_id: ThreadId) {
    emit!(
        sink,
        DriverStarted {
            role,
            worker_id: worker_id_label(worker_id),
        }
    );
}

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

pub(crate) fn report_context_attachment_failed(sink: &Sink, error: &(dyn Error + 'static)) {
    emit!(
        sink,
        ContextAttachmentFailed {
            error_kind: error_kind(error),
            error: ErrorMessage::new(error),
        }
    );
}

fn worker_id_label(worker_id: ThreadId) -> WorkerId {
    WorkerId(format!("{worker_id:?}"))
}

fn io_error_kind(error: &io::Error) -> ErrorKindLabel {
    ErrorKindLabel(format!("{:?}", error.kind()))
}

fn driver_error_kind(error: &DriverError) -> ErrorKindLabel {
    error_kind(error)
}

fn error_kind(error: &(dyn Error + 'static)) -> ErrorKindLabel {
    if let Some(error) = error.downcast_ref::<io::Error>() {
        return io_error_kind(error);
    }
    if error.is::<ContextNotAttached>() {
        return ErrorKindLabel("NotConnected".to_owned());
    }
    if error.is::<TokenSpaceExhausted>() {
        return ErrorKindLabel("TokenSpaceExhausted".to_owned());
    }
    if error.is::<DriverClosed>() || error.is::<DriverClosedDuringRegistration>() {
        return ErrorKindLabel("DriverClosed".to_owned());
    }
    error.source().map_or_else(|| ErrorKindLabel("Driver".to_owned()), error_kind)
}

#[event("arty.mio.driver.started")]
#[debug("Mio driver started")]
#[counter(name = "arty.mio.driver.started")]
/// Describes successful creation of one Mio driver for an Arty worker.
struct DriverStarted {
    #[dimension(log = "io.driver.role", metric = "io.driver.role")]
    #[data_class(SYSTEM_METADATA.clone())]
    /// Arty role assigned to the created driver.
    role: DriverRole,
    #[dimension(log = "worker.id")]
    /// Worker that owns the created driver.
    worker_id: WorkerId,
}

#[event("arty.mio.driver.failed")]
#[error("Mio driver failed")]
#[counter(name = "arty.mio.driver.failed")]
/// Describes a lifecycle failure that prevents a worker driver from continuing.
struct DriverFailed {
    #[dimension(log = "io.driver.role", metric = "io.driver.role")]
    #[data_class(SYSTEM_METADATA.clone())]
    /// Arty role of the failed driver.
    role: DriverRole,
    #[dimension(log = "worker.id")]
    /// Worker that owns the failed driver.
    worker_id: WorkerId,
    #[dimension(log = "operation", metric = "operation")]
    /// Driver phase in which the failure occurred.
    operation: OperationLabel,
    #[dimension(log = "error.kind", metric = "error.kind")]
    /// Classified category of the underlying error.
    error_kind: ErrorKindLabel,
    #[dimension(log = "error.message")]
    /// Classified error text for diagnostics.
    error: ErrorMessage,
}

#[event("arty.mio.driver.stopped")]
#[debug("Mio driver stopped")]
#[counter(name = "arty.mio.driver.stopped")]
/// Describes completion of one driver shutdown for an Arty worker.
struct DriverStopped {
    #[dimension(log = "io.driver.role", metric = "io.driver.role")]
    #[data_class(SYSTEM_METADATA.clone())]
    /// Arty role of the stopped driver.
    role: DriverRole,
    #[dimension(log = "worker.id")]
    /// Worker that owned the stopped driver.
    worker_id: WorkerId,
    #[dimension(log = "outcome", metric = "outcome")]
    /// Success or failure of the shutdown operation.
    outcome: OutcomeLabel,
}

#[event("arty.mio.source.operation_failed")]
#[error("Mio source operation failed")]
#[counter(name = "arty.mio.source.operation_failed")]
/// Describes a registration or deregistration failure for one source.
struct SourceOperationFailed {
    #[dimension(log = "operation", metric = "operation")]
    /// Native source operation that failed.
    operation: OperationLabel,
    #[dimension(log = "error.kind", metric = "error.kind")]
    /// Classified category of the source error.
    error_kind: ErrorKindLabel,
    #[dimension(log = "error.message")]
    /// Classified source error text.
    error: ErrorMessage,
}

#[event("arty.mio.context.attachment_failed")]
#[error("Mio context is not attached to a driver")]
#[counter(name = "arty.mio.context.attachment_failed")]
/// Describes an attempt to register a source through an unattached context.
struct ContextAttachmentFailed {
    #[dimension(log = "error.kind", metric = "error.kind")]
    /// Classified category of the attachment error.
    error_kind: ErrorKindLabel,
    #[dimension(log = "error.message")]
    /// Classified attachment error text.
    error: ErrorMessage,
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::error::Error as _;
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
        assert!(TokenSpaceExhausted::new().source().is_none());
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
