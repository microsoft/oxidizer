// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::type_name;
use std::fmt::{self, Display, Formatter};
use std::io;
use std::net::SocketAddr;

use arty_mio::{RegisterError, RegistrationClosed};
use http_extensions::HttpError;
use ohno::ErrorLabel;
use recoverable::{Recovery as _, RecoveryInfo, RecoveryKind};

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
/// Labels TCP connection failures.
pub(crate) const LABEL_TCP: ErrorLabel = ErrorLabel::from_static("tcp");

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
    /// Builds a connection failure from an I/O error.
    pub(crate) fn from_connect_io(address: SocketAddr, error: io::Error) -> Self {
        let recovery = RecoveryInfo::from(error.kind());
        Self::caused_by(address, AttemptPhase::Connect, recovery, error)
    }

    /// Builds a registration failure.
    pub(crate) fn from_registration(address: SocketAddr, error: RegisterError) -> Self {
        let recovery = error.recovery();
        Self::caused_by(address, AttemptPhase::Register, recovery, error)
    }

    /// Builds a registration failure after the Mio driver closes.
    pub(crate) fn from_closed_registration(address: SocketAddr, error: RegistrationClosed) -> Self {
        Self::caused_by(
            address,
            AttemptPhase::Register,
            RecoveryInfo::never(),
            io::Error::new(io::ErrorKind::BrokenPipe, error),
        )
    }

    /// Builds a socket-option failure.
    pub(crate) fn from_socket_option(address: SocketAddr, error: SocketOptionFailure) -> Self {
        let recovery = error.recovery();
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
/// The deterministic representative supplies the aggregate source. Registration
/// failures take precedence; otherwise, greater recoverability takes precedence.
/// Earlier attempts win ties. Ref:
/// `docs/implementation.md`, "Name resolution, address ordering, and
/// deterministic failure identity".
#[ohno::error]
#[no_debug]
#[display("connection attempts failed: {}", failures.len())]
pub(crate) struct ConnectFailures {
    /// Failures in attempt order.
    failures: Vec<AttemptFailure>,
}

impl ConnectFailures {
    #[cfg(test)]
    pub(crate) fn failures(&self) -> &[AttemptFailure] {
        &self.failures
    }
}

impl fmt::Debug for ConnectFailures {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct(type_name::<Self>());
        debug.field("attempts", &self.failures.len());
        let representative = select_representative(&self.failures);
        debug
            .field("representative_phase", &representative.phase)
            .field("representative_address", &representative.address);
        debug.finish_non_exhaustive()
    }
}

/// Builds the public aggregate connection error.
///
/// The selected representative supplies the cause, label, and recovery.
pub(crate) fn connect_failures(failures: Vec<AttemptFailure>) -> HttpError {
    let representative = select_representative(&failures).clone();
    let recovery = representative.recovery().clone();
    let label = representative.phase().label();
    HttpError::other(ConnectFailures::caused_by(failures, representative), recovery, label)
}

/// Orders attempt stages and recovery classifications for failure reporting.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum RepresentativePriority {
    /// The operation should not be retried.
    Never,
    /// Recovery is unknown.
    Unknown,
    /// The operation is temporarily unavailable.
    Unavailable,
    /// The operation may succeed when retried.
    Retry,
    /// Registration failed before readiness could complete.
    Register,
}

/// Selects the deterministic failure representative in attempt order.
fn select_representative(failures: &[AttemptFailure]) -> &AttemptFailure {
    let mut failures = failures.iter();
    let mut representative = failures
        .next()
        .expect("failure representatives require at least one failed connection attempt");

    for failure in failures {
        if representative_priority(failure) > representative_priority(representative) {
            representative = failure;
        }
    }

    representative
}

/// Derives the representative priority from stage and recovery.
fn representative_priority(failure: &AttemptFailure) -> RepresentativePriority {
    if failure.phase() == &AttemptPhase::Register {
        return RepresentativePriority::Register;
    }

    match failure.recovery().kind() {
        RecoveryKind::Never => RepresentativePriority::Never,
        RecoveryKind::Unavailable => RepresentativePriority::Unavailable,
        RecoveryKind::Retry => RepresentativePriority::Retry,
        _ => RepresentativePriority::Unknown,
    }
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
    Register,
    /// A socket setting failed.
    SocketOption,
}

impl AttemptPhase {
    /// Selects the stage's label component.
    const fn label(&self) -> ErrorLabel {
        match self {
            Self::Connect => LABEL_TCP,
            Self::Register => LABEL_REGISTRATION,
            Self::SocketOption => LABEL_SOCKET_OPTION,
        }
    }
}

impl Display for AttemptPhase {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Connect => "connect",
            Self::Register => "registration",
            Self::SocketOption => "socket option",
        })
    }
}

/// Identifies a rejected socket setting and its requested value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SocketOptionSetting {
    /// Requested receive-buffer byte count.
    ReceiveBufferSize(usize),
    /// Requested send-buffer byte count.
    SendBufferSize(usize),
    /// Enabled `TCP_NODELAY`.
    NoDelay,
}

impl Display for SocketOptionSetting {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReceiveBufferSize(value) => write!(f, "receive buffer size to {value}"),
            Self::SendBufferSize(value) => write!(f, "send buffer size to {value}"),
            Self::NoDelay => f.write_str("TCP_NODELAY to true"),
        }
    }
}

/// Describes one rejected socket setting.
#[ohno::error]
#[display("failed to set {setting}")]
pub(crate) struct SocketOptionFailure {
    /// Rejected setting.
    setting: SocketOptionSetting,
    /// Recovery classification derived from the native I/O error.
    recovery: RecoveryInfo,
}

impl SocketOptionFailure {
    /// Builds a receive-buffer error.
    pub(crate) fn receive_buffer_size(value: usize, error: io::Error) -> Self {
        let recovery = RecoveryInfo::from(error.kind());
        Self::caused_by(SocketOptionSetting::ReceiveBufferSize(value), recovery, error)
    }

    /// Builds a send-buffer error.
    pub(crate) fn send_buffer_size(value: usize, error: io::Error) -> Self {
        let recovery = RecoveryInfo::from(error.kind());
        Self::caused_by(SocketOptionSetting::SendBufferSize(value), recovery, error)
    }

    /// Builds a `TCP_NODELAY` error.
    pub(crate) fn no_delay(error: io::Error) -> Self {
        let recovery = RecoveryInfo::from(error.kind());
        Self::caused_by(SocketOptionSetting::NoDelay, recovery, error)
    }

    #[cfg(test)]
    pub(crate) const fn setting(&self) -> SocketOptionSetting {
        self.setting
    }

    /// Returns the recovery classification derived from the native I/O error.
    pub(crate) fn recovery(&self) -> RecoveryInfo {
        self.recovery.clone()
    }
}

/// Preserves endpoint context around a native DNS lookup failure.
#[ohno::error]
#[display("DNS lookup failed for '{host}:{port}'")]
pub(crate) struct DnsLookupFailure {
    /// Host submitted to the native resolver.
    host: String,
    /// Port submitted to the native resolver.
    port: u16,
}

/// Wraps a native DNS failure without changing its recovery classification.
pub(crate) fn dns_lookup_failure(host: String, port: u16, error: io::Error) -> HttpError {
    let recovery = RecoveryInfo::from(error.kind());
    HttpError::other(DnsLookupFailure::caused_by(host, port, error), recovery, LABEL_DNS)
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

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::error::Error as _;

    use arty_io_core::IoContext as _;
    use arty_mio::{MioContext, MioOptions};
    use mio::event::Source;
    use mio::{Interest, Registry, Token};
    use ohno::Labeled as _;
    use recoverable::Recovery as _;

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
    fn aggregate_preserves_all_failures_and_exposes_representative_cause() {
        let address = "192.0.2.1:443".parse().unwrap();
        let error = connect_failures(vec![
            AttemptFailure::from_connect_io(address, io::Error::from(io::ErrorKind::TimedOut)),
            AttemptFailure::from_socket_option(address, SocketOptionFailure::no_delay(io::Error::from(io::ErrorKind::BrokenPipe))),
        ]);

        let failures = error.source().unwrap().downcast_ref::<ConnectFailures>().unwrap();
        assert_eq!(failures.failures.len(), 2);
        let representative = failures.source().unwrap().downcast_ref::<AttemptFailure>().unwrap();
        assert_eq!(representative.phase(), &AttemptPhase::Connect);
        let cause = representative.source().unwrap().downcast_ref::<io::Error>().unwrap();
        assert_eq!(cause.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn aggregate_formats_representative_failure_with_debug() {
        let first_address = "192.0.2.1:443".parse().unwrap();
        let second_address = "192.0.2.2:443".parse().unwrap();
        let error = connect_failures(vec![
            AttemptFailure::from_connect_io(first_address, io::ErrorKind::ConnectionRefused.into()),
            AttemptFailure::from_socket_option(second_address, SocketOptionFailure::no_delay(io::ErrorKind::BrokenPipe.into())),
        ]);
        let failures = error.source().unwrap().downcast_ref::<ConnectFailures>().unwrap();

        assert!(!format!("{failures:?}").is_empty());
        assert_eq!(failures.failures().len(), 2);
        let representative = failures.source().unwrap().downcast_ref::<AttemptFailure>().unwrap();
        assert_eq!(representative.phase(), &AttemptPhase::Connect);
    }

    #[test]
    fn representative_prefers_registration_and_earliest_registration_attempt() {
        let retry = attempt_failure("192.0.2.1:443", AttemptPhase::Connect, RecoveryInfo::retry());
        let unavailable = attempt_failure("[2001:db8::1]:443", AttemptPhase::Connect, RecoveryInfo::unavailable());
        let never = attempt_failure("192.0.2.2:443", AttemptPhase::Connect, RecoveryInfo::never());
        let first_registration = attempt_failure("[2001:db8::2]:443", AttemptPhase::Register, RecoveryInfo::never());
        let second_registration = attempt_failure("192.0.2.3:443", AttemptPhase::Register, RecoveryInfo::never());

        let failures = vec![retry, unavailable, never, first_registration.clone(), second_registration];
        assert_eq!(select_representative(&failures).address, first_registration.address);
        assert_eq!(connect_representative(&failures).address, first_registration.address);
    }

    #[test]
    fn representative_prefers_recoverability_and_earliest_attempt_ties() {
        let retry_ipv4 = attempt_failure("192.0.2.1:443", AttemptPhase::Connect, RecoveryInfo::retry());
        let unavailable_ipv6 = attempt_failure("[2001:db8::1]:443", AttemptPhase::Connect, RecoveryInfo::unavailable());
        let unknown_ipv6 = attempt_failure("[2001:db8::2]:443", AttemptPhase::Connect, RecoveryInfo::unknown());
        let never_ipv6 = attempt_failure("[2001:db8::3]:443", AttemptPhase::Connect, RecoveryInfo::never());

        for lower in [unavailable_ipv6, unknown_ipv6.clone(), never_ipv6.clone()] {
            for failures in [vec![retry_ipv4.clone(), lower.clone()], vec![lower.clone(), retry_ipv4.clone()]] {
                assert_eq!(select_representative(&failures).address, retry_ipv4.address);
            }
        }

        let unavailable_ipv4 = attempt_failure("192.0.2.2:443", AttemptPhase::Connect, RecoveryInfo::unavailable());
        assert_eq!(
            select_representative(&[attempt_from(&never_ipv6), unknown_ipv6.clone(), unavailable_ipv4.clone(),]).address,
            unavailable_ipv4.address
        );
        assert_eq!(
            select_representative(&[unknown_ipv6.clone(), never_ipv6]).address,
            unknown_ipv6.address
        );
        let never = attempt_failure("192.0.2.4:443", AttemptPhase::Connect, RecoveryInfo::never());
        assert_eq!(select_representative(std::slice::from_ref(&never)).address, never.address);
        assert_eq!(select_representative(&[never, unknown_ipv6.clone()]).address, unknown_ipv6.address);

        let second_retry = attempt_failure("192.0.2.3:443", AttemptPhase::Connect, RecoveryInfo::retry());
        assert_eq!(
            select_representative(&[retry_ipv4.clone(), second_retry]).address,
            retry_ipv4.address
        );
    }

    #[test]
    fn debug_reports_the_aggregate_representative() {
        let first = attempt_failure("192.0.2.1:443", AttemptPhase::Connect, RecoveryInfo::unavailable());
        let representative = attempt_failure("[2001:db8::1]:443", AttemptPhase::SocketOption, RecoveryInfo::retry());
        let error = connect_failures(vec![first, representative.clone()]);
        let failures = error.source().unwrap().downcast_ref::<ConnectFailures>().unwrap();
        let aggregate_representative = connect_representative(failures.failures());
        let debug = format!("{failures:?}");

        assert_eq!(aggregate_representative.phase(), representative.phase());
        assert_eq!(aggregate_representative.address, representative.address);
        assert!(debug.contains("representative_phase: SocketOption"));
        assert!(debug.contains("representative_address: [2001:db8::1]:443"));
    }

    #[test]
    fn attempt_phases_format_for_diagnostics() {
        assert_eq!(AttemptPhase::Connect.to_string(), "connect");
        assert_eq!(AttemptPhase::Register.to_string(), "registration");
        assert_eq!(AttemptPhase::SocketOption.to_string(), "socket option");
    }

    #[test]
    fn socket_option_settings_format_for_diagnostics() {
        assert_eq!(
            SocketOptionSetting::ReceiveBufferSize(4096).to_string(),
            "receive buffer size to 4096"
        );
        assert_eq!(SocketOptionSetting::SendBufferSize(4096).to_string(), "send buffer size to 4096");
        assert_eq!(SocketOptionSetting::NoDelay.to_string(), "TCP_NODELAY to true");
    }

    #[test]
    fn socket_option_and_attempt_failures_format_for_diagnostics() {
        let option = SocketOptionFailure::no_delay(io::Error::from(io::ErrorKind::PermissionDenied));
        let option_diagnostic = option.to_string();
        assert!(option_diagnostic.contains("TCP_NODELAY"));
        assert!(option_diagnostic.contains("true"));
        assert_eq!(option.setting(), SocketOptionSetting::NoDelay);
        assert_eq!(
            option.source().unwrap().downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );

        let attempt = AttemptFailure::from_socket_option("192.0.2.1:443".parse().unwrap(), option);
        let diagnostic = attempt.to_string();
        assert!(diagnostic.contains("socket option"));
        assert!(diagnostic.contains("192.0.2.1:443"));
    }

    #[test]
    fn socket_option_failure_preserves_setting_value_and_source() {
        let io_error = io::Error::from(io::ErrorKind::PermissionDenied);
        let expected_recovery = RecoveryInfo::from(io_error.kind());
        let failure = SocketOptionFailure::no_delay(io_error);
        let attempt = AttemptFailure::from_socket_option("192.0.2.1:443".parse().unwrap(), failure);

        assert_eq!(attempt.phase(), &AttemptPhase::SocketOption);
        assert_eq!(attempt.recovery(), &expected_recovery);
        let cause = attempt.source().unwrap().downcast_ref::<SocketOptionFailure>().unwrap();
        assert_eq!(cause.setting(), SocketOptionSetting::NoDelay);
        assert_eq!(cause.recovery(), expected_recovery);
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
        assert_eq!(failure.phase(), &AttemptPhase::Register);
        assert_eq!(failure.recovery(), &RecoveryInfo::never());
    }

    #[test]
    fn aggregate_labels_include_the_representative_attempt_phase() {
        let address = "192.0.2.1:443".parse().unwrap();
        let context = MioContext::new(MioOptions::default());

        let registration_error = context.register(DummySource, Interest::READABLE).err().unwrap();
        let registration = connect_failures(vec![AttemptFailure::from_registration(address, registration_error)]);
        assert_eq!(registration.label().as_str(), "registration");

        let socket_option = connect_failures(vec![AttemptFailure::from_socket_option(
            address,
            SocketOptionFailure::no_delay(io::ErrorKind::InvalidInput.into()),
        )]);
        assert_eq!(socket_option.label().as_str(), "socket_option");

        let tcp = connect_failures(vec![AttemptFailure::from_connect_io(address, io::ErrorKind::TimedOut.into())]);
        assert_eq!(tcp.label().as_str(), "tcp");
    }

    #[test]
    fn dns_lookup_failure_preserves_endpoint_context_and_recovery() {
        let error = dns_lookup_failure(
            "db.example.test".to_owned(),
            5432,
            io::Error::new(io::ErrorKind::TimedOut, "native lookup failure"),
        );

        assert_eq!(error.label().as_str(), "dns");
        assert_eq!(error.recovery().kind(), RecoveryKind::Retry);
        let failure = error.source().unwrap().downcast_ref::<DnsLookupFailure>().unwrap();
        assert_eq!(failure.host, "db.example.test");
        assert_eq!(failure.port, 5432);
        assert!(failure.to_string().contains("db.example.test:5432"));
        assert_eq!(
            failure.source().unwrap().downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::TimedOut
        );

        let mut source = Some(error.source().unwrap());
        let mut io_errors = 0;
        while let Some(error) = source {
            if error.downcast_ref::<io::Error>().is_some() {
                io_errors += 1;
            }
            source = error.source();
        }
        assert_eq!(io_errors, 1);
    }

    /// Constructs a failure with controlled representative-selection input.
    fn attempt_failure(address: &str, phase: AttemptPhase, recovery: RecoveryInfo) -> AttemptFailure {
        AttemptFailure::caused_by(
            address.parse::<SocketAddr>().unwrap(),
            phase,
            recovery,
            io::Error::other("controlled attempt failure"),
        )
    }

    /// Clones an existing controlled failure.
    fn attempt_from(failure: &AttemptFailure) -> AttemptFailure {
        failure.clone()
    }

    /// Extracts the representative retained by an aggregate error.
    fn connect_representative(failures: &[AttemptFailure]) -> AttemptFailure {
        let error = connect_failures(failures.to_vec());
        error
            .source()
            .unwrap()
            .downcast_ref::<ConnectFailures>()
            .unwrap()
            .source()
            .unwrap()
            .downcast_ref::<AttemptFailure>()
            .unwrap()
            .clone()
    }

    #[arty::test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    async fn registration_failure_reports_never_recoverable(context: arty::task::Context) {
        let context = context.io().context::<MioContext>(|| Ok(MioOptions::default())).unwrap();
        let native_error = context.register(FailingSource, Interest::READABLE).err().unwrap();
        let native_failure = AttemptFailure::from_registration("192.0.2.1:443".parse().unwrap(), native_error);

        let detached_context = MioContext::new(MioOptions::default());
        let non_native_error = detached_context.register(DummySource, Interest::READABLE).err().unwrap();
        let non_native_failure = AttemptFailure::from_registration("192.0.2.2:443".parse().unwrap(), non_native_error);

        assert_eq!(native_failure.recovery(), &RecoveryInfo::never());
        assert_eq!(non_native_failure.recovery(), &RecoveryInfo::never());
        assert!(native_failure.source().unwrap().downcast_ref::<RegisterError>().is_some());
        assert!(non_native_failure.source().unwrap().downcast_ref::<RegisterError>().is_some());
    }
}
