// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::error::Error;
use std::net::SocketAddr;
use std::{fmt, io};

use arty_mio::RegisterError;
use http_extensions::HttpError;
use ohno::ErrorLabel;
use seatbelt::RecoveryInfo;

pub(crate) const LABEL_CONNECT: ErrorLabel = ErrorLabel::from_static("connect");
pub(crate) const LABEL_DNS: ErrorLabel = ErrorLabel::from_static("dns");
pub(crate) const LABEL_REGISTRATION: ErrorLabel = ErrorLabel::from_static("registration");
pub(crate) const LABEL_RUNTIME: ErrorLabel = ErrorLabel::from_static("runtime");
pub(crate) const LABEL_SCHEME_NOT_ALLOWED: ErrorLabel = ErrorLabel::from_static("scheme_not_allowed");
pub(crate) const LABEL_SOCKET_OPTION: ErrorLabel = ErrorLabel::from_static("socket_option");

#[derive(Clone, Debug, Eq, PartialEq)]
/// Identifies the connector stage that produced one connection failure.
pub(crate) enum AttemptPhase {
    /// Socket connection or completion check failed.
    Connect,
    /// Mio registration failed for an Arty worker.
    Registration,
    /// Socket option application failed.
    SocketOption,
}

impl AttemptPhase {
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

/// Describes an unsupported endpoint scheme.
#[ohno::error]
#[display("the connector does not support the '{scheme}' scheme; only http and https are supported")]
pub(crate) struct UnsupportedScheme {
    /// Endpoint scheme rejected by the connector.
    scheme: String,
}

/// Reports that name resolution produced no connectable addresses.
#[ohno::error]
#[display("DNS resolution returned no socket addresses")]
pub(crate) struct NoSocketAddresses;

/// Reports that a completed connection future received another poll.
#[ohno::error]
#[display("the completed dial future was polled again")]
pub(crate) struct CompletedDialPolled;

/// Reports that a completed connection race retained no attempt result.
#[ohno::error]
#[display("connection attempts ended without a result")]
pub(crate) struct ConnectionAttemptsMissingResult;

/// Preserves one failed address, failure stage, recovery, and causal error.
#[ohno::error]
#[display("{phase} failed for {address}")]
#[derive(Clone)]
pub(crate) struct AttemptFailure {
    /// Resolved address attempted by the connector.
    address: SocketAddr,
    /// Connector stage in which the attempt failed.
    phase: AttemptPhase,
    /// Recovery classification derived while the causal error is available.
    recovery: RecoveryInfo,
}

impl AttemptFailure {
    pub(crate) fn from_io(address: SocketAddr, phase: AttemptPhase, error: io::Error) -> Self {
        let recovery = RecoveryInfo::from(error.kind());
        Self::caused_by(address, phase, recovery, error)
    }

    pub(crate) fn from_registration(address: SocketAddr, error: RegisterError) -> Self {
        let recovery = register_recovery(&error);
        Self::caused_by(address, AttemptPhase::Registration, recovery, error)
    }

    pub(crate) fn from_completed_dial(address: SocketAddr) -> Self {
        Self::caused_by(
            address,
            AttemptPhase::Connect,
            RecoveryInfo::unavailable(),
            CompletedDialPolled::new(),
        )
    }

    pub(crate) const fn phase(&self) -> &AttemptPhase {
        &self.phase
    }

    pub(crate) const fn recovery(&self) -> &RecoveryInfo {
        &self.recovery
    }
}

/// Aggregates all failed address attempts for the public connector error.
#[ohno::error]
#[display("all {} connection attempts failed", failures.len())]
pub(crate) struct ConnectFailures {
    /// Failures retained in the connector's reordered attempt order.
    failures: Vec<AttemptFailure>,
}

pub(crate) fn io_error(error: io::Error, label: ErrorLabel) -> HttpError {
    let recovery = RecoveryInfo::from(error.kind());
    HttpError::other(error, recovery, label)
}

pub(crate) fn unavailable(error: impl Into<Box<dyn Error + Send + Sync>>, label: ErrorLabel) -> HttpError {
    HttpError::other(error, RecoveryInfo::unavailable(), label)
}

pub(crate) fn connect_failures(failures: Vec<AttemptFailure>) -> HttpError {
    let Some(last) = failures.last().cloned() else {
        return HttpError::other(ConnectionAttemptsMissingResult::new(), RecoveryInfo::unavailable(), LABEL_RUNTIME);
    };
    let recovery = last.recovery().clone();
    let label = match last.phase() {
        AttemptPhase::Connect => LABEL_CONNECT,
        phase => ErrorLabel::from_parts([LABEL_CONNECT, phase.label()]),
    };
    HttpError::other(ConnectFailures::caused_by(failures, last), recovery, label)
}

fn register_recovery(error: &RegisterError) -> RecoveryInfo {
    let mut source = error as &(dyn Error + 'static);
    loop {
        if let Some(error) = source.downcast_ref::<io::Error>() {
            return RecoveryInfo::from(error.kind());
        }
        let Some(next) = source.source() else {
            return RecoveryInfo::unavailable();
        };
        source = next;
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::error::Error as _;

    use arty_io_core::IoContext as _;
    use arty_mio::{MioContext, MioOptions};
    use mio::event::Source;
    use mio::{Interest, Registry, Token};

    use super::*;

    /// Supplies Mio registration callbacks that never perform I/O.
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
        assert!(error.to_string().contains("all 2 connection attempts failed"));
    }

    #[test]
    fn completed_dial_failure_uses_unavailable_recovery() {
        let failure = AttemptFailure::from_completed_dial("192.0.2.1:443".parse().unwrap());

        assert_eq!(failure.recovery(), &RecoveryInfo::unavailable());
        assert!(failure.to_string().contains("completed dial future was polled again"));
        assert!(failure.source().unwrap().downcast_ref::<CompletedDialPolled>().is_some());
    }

    #[test]
    fn registration_failure_preserves_register_error_and_phase() {
        let context = MioContext::new(MioOptions::default());
        let error = context.register(DummySource, Interest::READABLE).err().unwrap();
        let failure = AttemptFailure::from_registration("192.0.2.1:443".parse().unwrap(), error);

        assert!(failure.source().unwrap().downcast_ref::<arty_mio::RegisterError>().is_some());
        assert_eq!(failure.phase(), &AttemptPhase::Registration);
    }
}
