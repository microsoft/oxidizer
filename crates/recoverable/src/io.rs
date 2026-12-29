// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Recovery information for I/O errors.

use std::io::ErrorKind;

use crate::RecoveryInfo;

impl From<ErrorKind> for RecoveryInfo {
    /// Creates recovery information from an I/O error kind.
    ///
    /// This conversion defines default classifications for common I/O errors.
    /// A future version can change a classification. If a default does not meet
    /// your requirements, implement a conversion for your error type.
    ///
    /// # Retry
    ///
    /// These transient errors return [`RecoveryInfo::retry`]. They usually
    /// resolve within seconds or minutes without external action:
    ///
    /// - [`ErrorKind::WouldBlock`]: A resource is temporarily unavailable.
    /// - [`ErrorKind::TimedOut`]: One request timed out.
    /// - [`ErrorKind::ConnectionReset`]: The remote endpoint dropped the connection.
    /// - [`ErrorKind::ConnectionAborted`]: The remote endpoint ended the connection.
    /// - [`ErrorKind::NotConnected`]: The socket is not connected.
    /// - [`ErrorKind::ConnectionRefused`]: The server is not listening.
    /// - [`ErrorKind::AddrInUse`]: The address is temporarily in use.
    /// - [`ErrorKind::AddrNotAvailable`]: The network interface is temporarily unavailable.
    /// - [`ErrorKind::BrokenPipe`]: The reader closed the pipe. A new connection can help.
    /// - [`ErrorKind::Interrupted`]: A signal interrupted the system call.
    /// - [`ErrorKind::StaleNetworkFileHandle`]: An NFS handle is invalid. Opening it again can succeed.
    /// - [`ErrorKind::ResourceBusy`]: A resource is locked. It can become available soon.
    /// - [`ErrorKind::Deadlock`]: The OS prevented a deadlock. A different lock order can succeed.
    /// - [`ErrorKind::ExecutableFileBusy`]: A process is running the file.
    /// - [`ErrorKind::QuotaExceeded`]: Usage reached a resource quota.
    ///
    /// # Unavailable
    ///
    /// These infrastructure errors return [`RecoveryInfo::unavailable`]. They
    /// can take minutes or hours to resolve. Callers can use a circuit breaker
    /// or a fallback:
    ///
    /// - [`ErrorKind::HostUnreachable`]: A routing or infrastructure problem blocks the host.
    /// - [`ErrorKind::NetworkUnreachable`]: The system cannot reach the network segment.
    /// - [`ErrorKind::NetworkDown`]: The network interface is down.
    /// - [`ErrorKind::StorageFull`]: The disk or storage is full.
    /// - [`ErrorKind::OutOfMemory`]: The system has no available memory.
    ///
    /// # Never
    ///
    /// All other error kinds return [`RecoveryInfo::never`] by default.
    /// Many of these errors are permanent, such as missing files, denied
    /// permissions, or invalid data. This group also includes ambiguous variants
    /// such as [`ErrorKind::Other`], which can contain transient errors.
    /// If your error type uses these variants, implement a conversion for it.
    fn from(kind: ErrorKind) -> Self {
        match kind {
            ErrorKind::WouldBlock
            | ErrorKind::TimedOut
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::NotConnected
            | ErrorKind::ConnectionRefused
            | ErrorKind::AddrInUse
            | ErrorKind::AddrNotAvailable
            | ErrorKind::BrokenPipe
            | ErrorKind::Interrupted
            | ErrorKind::StaleNetworkFileHandle
            | ErrorKind::ResourceBusy
            | ErrorKind::Deadlock
            | ErrorKind::ExecutableFileBusy
            | ErrorKind::QuotaExceeded => Self::retry(),

            ErrorKind::HostUnreachable
            | ErrorKind::NetworkUnreachable
            | ErrorKind::NetworkDown
            | ErrorKind::StorageFull
            | ErrorKind::OutOfMemory => Self::unavailable(),

            _ => Self::never(),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use testing::ALL_ERROR_KINDS;

    use super::*;
    use crate::RecoveryKind;

    #[test]
    fn from_io_error_kind() {
        let expected = [
            (ErrorKind::WouldBlock, RecoveryKind::Retry),
            (ErrorKind::TimedOut, RecoveryKind::Retry),
            (ErrorKind::ConnectionReset, RecoveryKind::Retry),
            (ErrorKind::ConnectionAborted, RecoveryKind::Retry),
            (ErrorKind::NotConnected, RecoveryKind::Retry),
            (ErrorKind::ConnectionRefused, RecoveryKind::Retry),
            (ErrorKind::AddrInUse, RecoveryKind::Retry),
            (ErrorKind::AddrNotAvailable, RecoveryKind::Retry),
            (ErrorKind::BrokenPipe, RecoveryKind::Retry),
            (ErrorKind::Interrupted, RecoveryKind::Retry),
            (ErrorKind::StaleNetworkFileHandle, RecoveryKind::Retry),
            (ErrorKind::ResourceBusy, RecoveryKind::Retry),
            (ErrorKind::HostUnreachable, RecoveryKind::Unavailable),
            (ErrorKind::NetworkUnreachable, RecoveryKind::Unavailable),
            (ErrorKind::NetworkDown, RecoveryKind::Unavailable),
            (ErrorKind::NotFound, RecoveryKind::Never),
            (ErrorKind::PermissionDenied, RecoveryKind::Never),
            (ErrorKind::AlreadyExists, RecoveryKind::Never),
            (ErrorKind::InvalidData, RecoveryKind::Never),
            (ErrorKind::InvalidInput, RecoveryKind::Never),
            (ErrorKind::UnexpectedEof, RecoveryKind::Never),
            (ErrorKind::WriteZero, RecoveryKind::Never),
            (ErrorKind::Unsupported, RecoveryKind::Never),
            (ErrorKind::OutOfMemory, RecoveryKind::Unavailable),
            (ErrorKind::NotADirectory, RecoveryKind::Never),
            (ErrorKind::IsADirectory, RecoveryKind::Never),
            (ErrorKind::DirectoryNotEmpty, RecoveryKind::Never),
            (ErrorKind::ReadOnlyFilesystem, RecoveryKind::Never),
            (ErrorKind::StorageFull, RecoveryKind::Unavailable),
            (ErrorKind::NotSeekable, RecoveryKind::Never),
            (ErrorKind::QuotaExceeded, RecoveryKind::Retry),
            (ErrorKind::FileTooLarge, RecoveryKind::Never),
            (ErrorKind::ExecutableFileBusy, RecoveryKind::Retry),
            (ErrorKind::Deadlock, RecoveryKind::Retry),
            (ErrorKind::CrossesDevices, RecoveryKind::Never),
            (ErrorKind::TooManyLinks, RecoveryKind::Never),
            (ErrorKind::InvalidFilename, RecoveryKind::Never),
            (ErrorKind::ArgumentListTooLong, RecoveryKind::Never),
            (ErrorKind::Other, RecoveryKind::Never),
        ];

        assert_eq!(expected.len(), ALL_ERROR_KINDS.len(), "every I/O error kind needs an expectation");
        for &kind in ALL_ERROR_KINDS {
            let (_, classification) = expected
                .iter()
                .find(|(expected_kind, _)| *expected_kind == kind)
                .unwrap_or_else(|| panic!("missing I/O error kind expectation: {kind:?}"));
            let recovery = RecoveryInfo::from(kind);
            assert_eq!(recovery.kind(), *classification, "{kind:?}");
        }
    }

    #[test]
    fn from_io_error_kind_has_no_delay() {
        for &kind in ALL_ERROR_KINDS {
            assert!(RecoveryInfo::from(kind).get_delay().is_none(), "{kind:?}");
        }
    }
}
