// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Emits classified Mio driver lifecycle and failure telemetry.
//!
//! This module owns event definitions, data-privacy classes, and bounded
//! error-kind categories. See `docs/design.md`, "Driver failures and
//! telemetry", and `docs/implementation.md`, "First-cause failure retention and
//! telemetry deduplication". Successful steady-state operations emit no events.

use std::borrow::Cow;
use std::error::Error;
use std::thread::ThreadId;
use std::{fmt, io};

use arty_io_core::{DriverError, DriverRole};
use data_privacy::{DataClass, classified};
use observed::{Sink, emit, event};

use crate::error::{ContextNotAttached, DriverClosed, DriverClosedDuringRegistration, TokenSpaceExhausted};

/// Classifies low-cardinality runtime and worker metadata in the `arty` namespace.
static SYSTEM_METADATA: DataClass = DataClass::new("arty", "SystemMetadata");
/// Classifies driver error text under the telemetry privacy policy.
static IO_DRIVER_ERROR_MESSAGE: DataClass = DataClass::new("arty", "IoDriverErrorMessage");

#[classified(SYSTEM_METADATA)]
#[derive(Clone)]
/// Carries a worker identifier classified as system metadata.
struct WorkerId(String);

#[classified(SYSTEM_METADATA)]
#[derive(Clone, Copy)]
/// Carries a classified, stable operation dimension.
struct OperationLabel(&'static str);

#[classified(SYSTEM_METADATA)]
#[derive(Clone, Copy)]
/// Carries a classified, stable driver outcome dimension.
struct OutcomeLabel(&'static str);

#[classified(SYSTEM_METADATA)]
#[derive(Clone)]
/// Carries a classified, bounded error category.
struct ErrorKindLabel(Cow<'static, str>);

#[classified(IO_DRIVER_ERROR_MESSAGE)]
#[derive(Clone)]
/// Carries error text under the driver-message privacy classification.
struct ErrorMessage(String);

impl ErrorMessage {
    /// Formats an error for a classified telemetry dimension.
    fn new(error: &(impl fmt::Display + ?Sized)) -> Self {
        Self(error.to_string())
    }
}

#[derive(Clone, Copy)]
/// Selects the driver lifecycle phase dimension for failure events.
pub(crate) enum DriverOperation {
    /// The driver creation phase.
    Creation,
    /// The event-polling cycle phase.
    Cycle,
    /// The driver shutdown phase.
    Shutdown,
}

impl DriverOperation {
    /// Maps a driver phase to its stable classified dimension.
    const fn label(self) -> OperationLabel {
        OperationLabel(match self {
            Self::Creation => "creation",
            Self::Cycle => "cycle",
            Self::Shutdown => "shutdown",
        })
    }
}

#[derive(Clone, Copy)]
/// Selects the terminal result dimension for a stopped driver.
pub(crate) enum DriverOutcome {
    /// Shutdown completed without a retained lifecycle failure.
    Succeeded,
    /// Shutdown observed a retained lifecycle failure.
    Failed,
}

impl DriverOutcome {
    /// Maps a terminal result to its stable classified dimension.
    const fn label(self) -> OutcomeLabel {
        OutcomeLabel(match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
        })
    }
}

#[derive(Clone, Copy)]
/// Selects the native source operation dimension for failure events.
pub(crate) enum SourceOperation {
    /// Native source registration.
    Registration,
    /// Native source deregistration.
    Deregistration,
}

impl SourceOperation {
    /// Maps a source operation to its stable classified dimension.
    const fn label(self) -> OperationLabel {
        OperationLabel(match self {
            Self::Registration => "registration",
            Self::Deregistration => "deregistration",
        })
    }
}

/// Emits the classified event for successful driver creation.
///
/// See `docs/design.md`, "Driver failures and telemetry".
pub(crate) fn report_driver_started(sink: &Sink, role: DriverRole, worker_id: ThreadId) {
    emit!(
        sink,
        DriverStarted {
            role,
            worker_id: worker_id_label(worker_id),
        }
    );
}

/// Emits a classified driver lifecycle failure.
///
/// See `docs/design.md`, "Driver failures and telemetry".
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

/// Emits the terminal classified event for driver shutdown.
///
/// See `docs/design.md`, "Driver failures and telemetry".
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

/// Emits a classified native source registration or deregistration failure.
///
/// See `docs/design.md`, "Driver failures and telemetry".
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

/// Emits the classified failure for an unattached context registration.
///
/// See `docs/design.md`, "Driver failures and telemetry".
pub(crate) fn report_context_attachment_failed(sink: &Sink, error: &(dyn Error + 'static)) {
    emit!(
        sink,
        ContextAttachmentFailed {
            error_kind: error_kind(error),
            error: ErrorMessage::new(error),
        }
    );
}

/// Formats a worker thread identifier for the classified event dimension.
fn worker_id_label(worker_id: ThreadId) -> WorkerId {
    WorkerId(format!("{worker_id:?}"))
}

/// Converts a native `io::ErrorKind` into a bounded classified category.
fn io_error_kind(error: &io::Error) -> ErrorKindLabel {
    ErrorKindLabel(Cow::Owned(format!("{:?}", error.kind())))
}

/// Classifies a public driver error by traversing its retained cause.
fn driver_error_kind(error: &DriverError) -> ErrorKindLabel {
    error_kind(error)
}

/// Derives a bounded category from an error and its source chain.
///
/// Known registration and driver closure errors use stable names; native I/O
/// errors use their `io::ErrorKind`. Unknown terminal errors use the driver
/// fallback category.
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
/// Payload emitted after one Arty worker creates its Mio driver.
///
/// See `docs/design.md`, "Driver failures and telemetry".
struct DriverStarted {
    #[dimension(log = "io.driver.role", metric = "io.driver.role")]
    #[data_class(SYSTEM_METADATA.clone())]
    /// Role that describes how the worker participates in Arty I/O.
    role: DriverRole,
    #[dimension(log = "worker.id")]
    /// System-metadata identifier of the worker that owns the driver.
    worker_id: WorkerId,
}

#[event("arty.mio.driver.failed")]
#[error("Mio driver failed")]
#[counter(name = "arty.mio.driver.failed")]
/// Payload emitted when a driver cannot continue a lifecycle operation.
///
/// See `docs/design.md`, "Driver failures and telemetry".
struct DriverFailed {
    #[dimension(log = "io.driver.role", metric = "io.driver.role")]
    #[data_class(SYSTEM_METADATA.clone())]
    /// Role that describes the failed driver's Arty responsibility.
    role: DriverRole,
    #[dimension(log = "worker.id")]
    /// System-metadata identifier of the worker that owns the driver.
    worker_id: WorkerId,
    #[dimension(log = "operation", metric = "operation")]
    /// Classified lifecycle phase in which the failure occurred.
    operation: OperationLabel,
    #[dimension(log = "error.kind", metric = "error.kind")]
    /// Bounded category derived from the retained error cause.
    error_kind: ErrorKindLabel,
    #[dimension(log = "error.message")]
    /// Privacy-classified error text for diagnostics.
    error: ErrorMessage,
}

#[event("arty.mio.driver.stopped")]
#[debug("Mio driver stopped")]
#[counter(name = "arty.mio.driver.stopped")]
/// Payload emitted when a worker completes driver shutdown.
///
/// See `docs/design.md`, "Driver failures and telemetry".
struct DriverStopped {
    #[dimension(log = "io.driver.role", metric = "io.driver.role")]
    #[data_class(SYSTEM_METADATA.clone())]
    /// Role that described the stopped driver's Arty responsibility.
    role: DriverRole,
    #[dimension(log = "worker.id")]
    /// System-metadata identifier of the worker that owned the driver.
    worker_id: WorkerId,
    #[dimension(log = "outcome", metric = "outcome")]
    /// Classified terminal result of shutdown.
    outcome: OutcomeLabel,
}

#[event("arty.mio.source.operation_failed")]
#[error("Mio source operation failed")]
#[counter(name = "arty.mio.source.operation_failed")]
/// Payload emitted when a native source operation fails.
///
/// See `docs/design.md`, "Driver failures and telemetry".
struct SourceOperationFailed {
    #[dimension(log = "operation", metric = "operation")]
    /// Classified source operation that failed.
    operation: OperationLabel,
    #[dimension(log = "error.kind", metric = "error.kind")]
    /// Bounded category derived from the source error.
    error_kind: ErrorKindLabel,
    #[dimension(log = "error.message")]
    /// Privacy-classified source error text.
    error: ErrorMessage,
}

#[event("arty.mio.context.attachment_failed")]
#[error("Mio context is not attached to a driver")]
#[counter(name = "arty.mio.context.attachment_failed")]
/// Payload emitted when source registration lacks a worker attachment.
///
/// See `docs/design.md`, "Driver failures and telemetry".
struct ContextAttachmentFailed {
    #[dimension(log = "error.kind", metric = "error.kind")]
    /// Bounded category derived from the attachment error.
    error_kind: ErrorKindLabel,
    #[dimension(log = "error.message")]
    /// Privacy-classified attachment error text.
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
