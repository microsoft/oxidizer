// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests for public recovery contracts.

use std::fmt::Debug;
use std::time::Duration;

use recoverable::{Recovery, RecoveryInfo, RecoveryKind};
use static_assertions::{assert_impl_all, assert_not_impl_all};

assert_impl_all!(RecoveryInfo: Debug, PartialEq, Clone, Send, Sync, Eq, PartialEq);
assert_impl_all!(RecoveryKind: Debug, PartialEq, Clone, Eq, Copy, std::hash::Hash);

// Keep this type extensible for fields that do not implement Copy.
assert_not_impl_all!(RecoveryInfo: Copy);

#[test]
fn recovery_enum() {
    assert_eq!(RecoveryInfo::unknown().kind(), RecoveryKind::Unknown);
    assert_eq!(RecoveryInfo::unavailable().kind(), RecoveryKind::Unavailable);
    assert_eq!(RecoveryInfo::retry().kind(), RecoveryKind::Retry);
    assert_eq!(RecoveryInfo::retry().delay(Duration::ZERO).kind(), RecoveryKind::Retry);
    assert_eq!(RecoveryInfo::never().kind(), RecoveryKind::Never);
}

#[test]
fn recovery_info_display_formats_kind_and_delay() {
    for (recovery, kind, delay) in [
        (RecoveryInfo::unknown(), RecoveryKind::Unknown, None),
        (RecoveryInfo::never(), RecoveryKind::Never, None),
        (RecoveryInfo::retry(), RecoveryKind::Retry, None),
        (RecoveryInfo::unavailable(), RecoveryKind::Unavailable, None),
        (
            RecoveryInfo::retry().delay(Duration::from_secs(30)),
            RecoveryKind::Retry,
            Some(Duration::from_secs(30)),
        ),
        (
            RecoveryInfo::unavailable().delay(Duration::from_mins(5)),
            RecoveryKind::Unavailable,
            Some(Duration::from_mins(5)),
        ),
    ] {
        assert!(!recovery.to_string().is_empty());
        assert_eq!(recovery.kind(), kind);
        assert_eq!(recovery.get_delay(), delay);
    }
}

#[test]
fn recovery_kind_as_str() {
    assert_eq!(RecoveryKind::Unknown.as_str(), "unknown");
    assert_eq!(RecoveryKind::Never.as_str(), "never");
    assert_eq!(RecoveryKind::Retry.as_str(), "retry");
    assert_eq!(RecoveryKind::Unavailable.as_str(), "unavailable");
}

#[test]
fn recovery_kind_display_is_nonempty() {
    for kind in [
        RecoveryKind::Unknown,
        RecoveryKind::Never,
        RecoveryKind::Retry,
        RecoveryKind::Unavailable,
    ] {
        assert!(!kind.to_string().is_empty());
    }
}

#[test]
fn delay_behavior() {
    let thirty_seconds = Duration::from_secs(30);
    let recovery = RecoveryInfo::retry().delay(thirty_seconds);

    assert_eq!(recovery.get_delay(), Some(thirty_seconds));
    assert_eq!(recovery.kind(), RecoveryKind::Retry);

    // A zero duration is preserved.
    let zero_duration = RecoveryInfo::retry().delay(Duration::ZERO);
    assert_eq!(zero_duration.get_delay(), Some(Duration::ZERO));

    // A delay can apply to any recovery kind.
    let unavailable = RecoveryInfo::unavailable().delay(Duration::from_mins(5));
    assert_eq!(unavailable.get_delay(), Some(Duration::from_mins(5)));
    assert_eq!(unavailable.kind(), RecoveryKind::Unavailable);

    // A new delay replaces the previous delay.
    let updated = RecoveryInfo::retry().delay(Duration::from_secs(10)).delay(Duration::from_secs(20));
    assert_eq!(updated.get_delay(), Some(Duration::from_secs(20)));
}

#[test]
fn unavailable_behavior() {
    let recovery = RecoveryInfo::unavailable();
    assert_eq!(recovery.get_delay(), None);

    let recovery = RecoveryInfo::unavailable().delay(Duration::ZERO);
    assert_eq!(recovery.get_delay(), Some(Duration::ZERO));

    let recovery = RecoveryInfo::unavailable().delay(Duration::from_secs(1));
    assert_eq!(recovery.get_delay(), Some(Duration::from_secs(1)));
}

#[test]
fn assert_result_implements_recover() {
    assert_impl_all!(Result<TestType, TestType>: Recovery);
    assert_not_impl_all!(Result<TestType, String>: Recovery);
}

#[test]
fn get_delay_ok() {
    assert_eq!(RecoveryInfo::unknown().get_delay(), None);
    assert_eq!(RecoveryInfo::never().get_delay(), None);
    assert_eq!(RecoveryInfo::retry().get_delay(), None);
    assert_eq!(
        RecoveryInfo::retry().delay(Duration::from_mins(1)).get_delay(),
        Some(Duration::from_mins(1))
    );
    assert_eq!(RecoveryInfo::unavailable().get_delay(), None);
    assert_eq!(
        RecoveryInfo::unavailable().delay(Duration::from_mins(5)).get_delay(),
        Some(Duration::from_mins(5))
    );
}

#[test]
fn recover_trait_implementations() {
    let ok_info = RecoveryInfo::never();
    let err_info = RecoveryInfo::retry().delay(Duration::from_secs(5));

    assert_eq!(Result::<TestType, TestType>::Ok(TestType(ok_info.clone())).recovery(), ok_info);
    assert_eq!(Result::<TestType, TestType>::Err(TestType(err_info.clone())).recovery(), err_info);
}

// Result implements Recovery when both variants implement it.
#[derive(Debug)]
struct TestType(RecoveryInfo);
impl Recovery for TestType {
    fn recovery(&self) -> RecoveryInfo {
        self.0.clone()
    }
}

mod io {
    use std::io::ErrorKind;

    use recoverable::{RecoveryInfo, RecoveryKind};
    use testing::ALL_ERROR_KINDS;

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
            assert_eq!(recovery.get_delay(), None, "{kind:?}");
        }
    }
}
