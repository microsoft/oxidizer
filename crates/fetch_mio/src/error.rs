// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::error::Error;
use std::iter::successors;
use std::net::SocketAddr;
use std::{fmt, io};

use arty_mio::RegisterError;
use http_extensions::HttpError;
use ohno::ErrorLabel;
use seatbelt::RecoveryInfo;

/// Labels connection failures.
pub(crate) const LABEL_CONNECT: ErrorLabel = ErrorLabel::from_static("connect");
/// Labels resolution failures.
pub(crate) const LABEL_DNS: ErrorLabel = ErrorLabel::from_static("dns");
/// Labels registration failures.
pub(crate) const LABEL_REGISTRATION: ErrorLabel = ErrorLabel::from_static("registration");
/// Labels runtime failures.
pub(crate) const LABEL_RUNTIME: ErrorLabel = ErrorLabel::from_static("runtime");
/// Labels unsupported endpoint schemes.
pub(crate) const LABEL_SCHEME_NOT_ALLOWED: ErrorLabel = ErrorLabel::from_static("scheme_not_allowed");
/// Labels socket-option failures.
pub(crate) const LABEL_SOCKET_OPTION: ErrorLabel = ErrorLabel::from_static("socket_option");

/// Records one failed address attempt.
///
/// Ref: `docs/implementation.md`, "Error labels and recovery propagation".
#[ohno::error]
#[display("{phase} failed for {address}")]
#[derive(Clone)]
pub(crate) struct AttemptFailure {
    /// Attempted address.
    address: SocketAddr,
    /// Failed connector stage.
    phase: AttemptPhase,
    /// Recovery derived from the cause.
    recovery: RecoveryInfo,
}

impl AttemptFailure {
    /// Builds a failure from an I/O error.
    pub(crate) fn from_io(address: SocketAddr, phase: AttemptPhase, error: io::Error) -> Self {
        let recovery = RecoveryInfo::from(error.kind());
        Self::caused_by(address, phase, recovery, error)
    }

    /// Builds a registration failure.
    pub(crate) fn from_registration(address: SocketAddr, error: RegisterError) -> Self {
        let recovery = register_recovery(&error);
        Self::caused_by(address, AttemptPhase::Registration, recovery, error)
    }

    /// Builds a socket-option failure.
    pub(crate) fn from_socket_option(address: SocketAddr, error: SocketOptionFailure) -> Self {
        let recovery = error
            .source()
            .and_then(|source| source.downcast_ref::<io::Error>())
            .map_or_else(RecoveryInfo::unavailable, |error| RecoveryInfo::from(error.kind()));
        Self::caused_by(address, AttemptPhase::SocketOption, recovery, error)
    }

    /// Returns the failed stage.
    pub(crate) const fn phase(&self) -> &AttemptPhase {
        &self.phase
    }

    /// Returns the derived recovery information.
    pub(crate) const fn recovery(&self) -> &RecoveryInfo {
        &self.recovery
    }
}

/// Retains failed attempts in attempt order.
///
/// The final indexed attempt supplies the aggregate source. Ref:
/// `docs/implementation.md`, "Name resolution, address ordering, and
/// deterministic failure identity".
#[ohno::error]
#[display("connection attempts failed: {}", failures.len())]
pub(crate) struct ConnectFailures {
    /// Failures in attempt order.
    failures: Vec<AttemptFailure>,
}

impl ConnectFailures {
    #[cfg(test)]
    /// Returns the failed attempts in attempt order.
    pub(crate) fn failures(&self) -> &[AttemptFailure] {
        &self.failures
    }
}

/// Builds the public aggregate connection error.
///
/// The last indexed attempt selects the representative cause and recovery.
pub(crate) fn connect_failures(failures: Vec<AttemptFailure>) -> HttpError {
    let Some(last) = failures.last().cloned() else {
        return HttpError::other(ConnectionAttemptsMissingResult::new(), RecoveryInfo::unavailable(), LABEL_RUNTIME);
    };
    let recovery = last.recovery().clone();
    let label = match last.phase() {
        AttemptPhase::Connect => last.phase().label(),
        phase => ErrorLabel::from_parts([LABEL_CONNECT, phase.label()]),
    };
    HttpError::other(ConnectFailures::caused_by(failures, last), recovery, label)
}

/// Builds a labeled public error from an I/O cause.
pub(crate) fn io_error(error: io::Error, label: ErrorLabel) -> HttpError {
    let recovery = RecoveryInfo::from(error.kind());
    HttpError::other(error, recovery, label)
}

/// Identifies a failed connector stage.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AttemptPhase {
    /// TCP connection or handshake failed.
    Connect,
    /// Worker registration failed.
    Registration,
    /// A socket setting failed.
    SocketOption,
}

impl AttemptPhase {
    /// Selects the stage's label component.
    const fn label(&self) -> ErrorLabel {
        match self {
            Self::Connect => LABEL_CONNECT,
            Self::Registration => LABEL_REGISTRATION,
            Self::SocketOption => LABEL_SOCKET_OPTION,
        }
    }
}

impl fmt::Display for AttemptPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Connect => "connect",
            Self::Registration => "registration",
            Self::SocketOption => "socket option",
        })
    }
}

/// Identifies a rejected socket setting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SocketOptionKind {
    /// Receive-buffer size.
    ReceiveBufferSize,
    /// Send-buffer size.
    SendBufferSize,
    /// `TCP_NODELAY`.
    NoDelay,
}

impl fmt::Display for SocketOptionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ReceiveBufferSize => "receive buffer size",
            Self::SendBufferSize => "send buffer size",
            Self::NoDelay => "TCP_NODELAY",
        })
    }
}

/// Stores a rejected socket-option value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SocketOptionValue {
    /// Socket-buffer byte count.
    Bytes(usize),
    /// Boolean option state.
    Enabled(bool),
}

impl fmt::Display for SocketOptionValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bytes(value) => value.fmt(f),
            Self::Enabled(value) => value.fmt(f),
        }
    }
}

/// Describes one rejected socket setting.
#[ohno::error]
#[display("failed to set {kind} to {value}")]
pub(crate) struct SocketOptionFailure {
    /// Rejected setting.
    kind: SocketOptionKind,
    /// Rejected value.
    value: SocketOptionValue,
}

impl SocketOptionFailure {
    /// Builds a receive-buffer error.
    pub(crate) fn receive_buffer_size(value: usize, error: io::Error) -> Self {
        Self::caused_by(SocketOptionKind::ReceiveBufferSize, SocketOptionValue::Bytes(value), error)
    }

    /// Builds a send-buffer error.
    pub(crate) fn send_buffer_size(value: usize, error: io::Error) -> Self {
        Self::caused_by(SocketOptionKind::SendBufferSize, SocketOptionValue::Bytes(value), error)
    }

    /// Builds a `TCP_NODELAY` error.
    pub(crate) fn no_delay(value: bool, error: io::Error) -> Self {
        Self::caused_by(SocketOptionKind::NoDelay, SocketOptionValue::Enabled(value), error)
    }

    #[cfg(test)]
    /// Returns the rejected setting.
    pub(crate) const fn kind(&self) -> SocketOptionKind {
        self.kind
    }

    #[cfg(test)]
    /// Returns the rejected value.
    pub(crate) const fn value(&self) -> SocketOptionValue {
        self.value
    }
}

/// Reports an unsupported endpoint scheme.
#[ohno::error]
#[display("the connector does not support the '{scheme}' scheme; only http and https are supported")]
pub(crate) struct UnsupportedScheme {
    /// Unsupported scheme.
    scheme: String,
}

/// Reports empty resolver output.
#[ohno::error]
#[display("DNS resolution returned no socket addresses")]
pub(crate) struct NoSocketAddresses;

/// Reports a missing connection-attempt result.
#[ohno::error]
#[display("connection attempts ended without a result")]
pub(crate) struct ConnectionAttemptsMissingResult;

/// Derives recovery from a registration error.
///
/// Ref: `docs/implementation.md`, "Error labels and recovery propagation".
fn register_recovery(error: &RegisterError) -> RecoveryInfo {
    successors(Some(error as &(dyn Error + 'static)), |source| (*source).source())
        .find_map(|source| source.downcast_ref::<io::Error>())
        .map_or_else(RecoveryInfo::unavailable, |error| RecoveryInfo::from(error.kind()))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::error::Error as _;

    use arty_io_core::IoContext as _;
    use arty_mio::{MioContext, MioOptions};
    use mio::event::Source;
    use mio::{Interest, Registry, Token};
    use ohno::Labeled as _;
    use seatbelt::{Recovery as _, RecoveryKind};

    use super::*;

    /// Supplies no-op registration callbacks.
    struct DummySource;

    impl Source for DummySource {
        fn register(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> io::Result<()> {
            Ok(())
        }

        fn reregister(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> io::Result<()> {
            Ok(())
        }

        fn deregister(&mut self, _registry: &Registry) -> io::Result<()> {
            Ok(())
        }
    }

    /// Supplies a registration failure for recovery tests.
    struct FailingSource;

    impl Source for FailingSource {
        fn register(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::TimedOut))
        }

        fn reregister(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> io::Result<()> {
            Ok(())
        }

        fn deregister(&mut self, _registry: &Registry) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn aggregate_preserves_all_failures_and_exposes_last_cause() {
        let address = "192.0.2.1:443".parse().unwrap();
        let error = connect_failures(vec![
            AttemptFailure::from_io(address, AttemptPhase::Connect, io::Error::from(io::ErrorKind::TimedOut)),
            AttemptFailure::from_io(address, AttemptPhase::Registration, io::Error::from(io::ErrorKind::BrokenPipe)),
        ]);

        let failures = error.source().unwrap().downcast_ref::<ConnectFailures>().unwrap();
        assert_eq!(failures.failures.len(), 2);
        let last = failures.source().unwrap().downcast_ref::<AttemptFailure>().unwrap();
        assert_eq!(last.phase(), &AttemptPhase::Registration);
        let cause = last.source().unwrap().downcast_ref::<io::Error>().unwrap();
        assert_eq!(cause.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn attempt_phases_format_for_diagnostics() {
        assert_eq!(AttemptPhase::Connect.to_string(), "connect");
        assert_eq!(AttemptPhase::Registration.to_string(), "registration");
        assert_eq!(AttemptPhase::SocketOption.to_string(), "socket option");
    }

    #[test]
    fn socket_option_kinds_format_for_diagnostics() {
        assert_eq!(SocketOptionKind::ReceiveBufferSize.to_string(), "receive buffer size");
        assert_eq!(SocketOptionKind::SendBufferSize.to_string(), "send buffer size");
        assert_eq!(SocketOptionKind::NoDelay.to_string(), "TCP_NODELAY");
    }

    #[test]
    fn socket_option_values_format_for_diagnostics() {
        assert_eq!(SocketOptionValue::Bytes(4096).to_string(), "4096");
        assert_eq!(SocketOptionValue::Enabled(true).to_string(), "true");
        assert_eq!(SocketOptionValue::Enabled(false).to_string(), "false");
    }

    #[test]
    fn socket_option_and_attempt_failures_format_for_diagnostics() {
        let option = SocketOptionFailure::no_delay(true, io::Error::from(io::ErrorKind::PermissionDenied));
        ohno::assert_error_message!(option, "failed to set TCP_NODELAY to true\ncaused by: permission denied");

        let attempt = AttemptFailure::from_socket_option("192.0.2.1:443".parse().unwrap(), option);
        ohno::assert_error_message!(
            attempt,
            "socket option failed for 192.0.2.1:443\ncaused by: failed to set TCP_NODELAY to true\ncaused by: permission denied"
        );
    }

    #[test]
    fn socket_option_failure_preserves_setting_value_and_source() {
        let failure = SocketOptionFailure::no_delay(true, io::Error::from(io::ErrorKind::PermissionDenied));
        let attempt = AttemptFailure::from_socket_option("192.0.2.1:443".parse().unwrap(), failure);

        assert_eq!(attempt.phase(), &AttemptPhase::SocketOption);
        assert_eq!(attempt.recovery().kind(), RecoveryKind::Never);
        let cause = attempt.source().unwrap().downcast_ref::<SocketOptionFailure>().unwrap();
        assert_eq!(cause.kind(), SocketOptionKind::NoDelay);
        assert_eq!(cause.value(), SocketOptionValue::Enabled(true));
        assert_eq!(
            cause.source().unwrap().downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn registration_failure_preserves_register_error_and_phase() {
        let context = MioContext::new(MioOptions::default());
        let error = context.register(DummySource, Interest::READABLE).err().unwrap();
        let failure = AttemptFailure::from_registration("192.0.2.1:443".parse().unwrap(), error);

        assert!(failure.source().unwrap().downcast_ref::<RegisterError>().is_some());
        assert_eq!(failure.phase(), &AttemptPhase::Registration);
        assert_eq!(failure.recovery().kind(), RecoveryKind::Unavailable);
    }

    #[test]
    fn aggregate_labels_include_the_final_attempt_phase() {
        let address = "192.0.2.1:443".parse().unwrap();

        let registration = connect_failures(vec![AttemptFailure::from_io(
            address,
            AttemptPhase::Registration,
            io::ErrorKind::BrokenPipe.into(),
        )]);
        assert_eq!(registration.label().as_str(), "connect.registration");

        let socket_option = connect_failures(vec![AttemptFailure::from_io(
            address,
            AttemptPhase::SocketOption,
            io::ErrorKind::InvalidInput.into(),
        )]);
        assert_eq!(socket_option.label().as_str(), "connect.socket_option");
    }

    #[test]
    fn aggregate_without_failures_reports_the_missing_result() {
        let error = connect_failures(Vec::new());

        assert_eq!(error.label().as_str(), "runtime");
        assert_eq!(error.recovery().kind(), RecoveryKind::Unavailable);
        assert!(error.source().unwrap().downcast_ref::<ConnectionAttemptsMissingResult>().is_some());
    }

    #[arty::test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    async fn registration_failure_derives_recovery_from_io_source(context: arty::task::Context) {
        let context = context.io().context::<MioContext>(|| Ok(MioOptions::default())).unwrap();
        let error = context.register(FailingSource, Interest::READABLE).err().unwrap();
        let failure = AttemptFailure::from_registration("192.0.2.1:443".parse().unwrap(), error);

        assert_eq!(failure.recovery().kind(), RecoveryKind::Retry);
        assert!(failure.source().unwrap().downcast_ref::<RegisterError>().is_some());
    }
}
