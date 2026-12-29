// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests for the public error label API.

use std::borrow::Cow;
use std::error::Error;
use std::fmt;
use std::io::ErrorKind;

use ohno::ErrorLabel;
use testing::ALL_ERROR_KINDS;

#[test]
fn from_static_const() {
    const LABEL: ErrorLabel = ErrorLabel::from_static("const_label");
    assert_eq!(LABEL, "const_label");
    assert_eq!(LABEL.as_str(), "const_label");
}

#[test]
fn from_static_with_dots_and_underscores() {
    assert_eq!(ErrorLabel::from_static("http.timed_out"), "http.timed_out");
}

#[test]
#[should_panic(expected = "ErrorLabel: value must contain only lower-case ASCII alphanumeric characters")]
#[cfg(debug_assertions)]
fn from_static_panics_on_space() {
    let _ = ErrorLabel::from_static("has space");
}

#[test]
#[should_panic(expected = "ErrorLabel: value must contain only lower-case ASCII alphanumeric characters")]
#[cfg(debug_assertions)]
fn from_static_panics_on_dash() {
    let _ = ErrorLabel::from_static("has-dash");
}

#[test]
#[should_panic(expected = "ErrorLabel: value must contain only lower-case ASCII alphanumeric characters")]
#[cfg(debug_assertions)]
fn from_static_panics_on_uppercase() {
    let _ = ErrorLabel::from_static("HasUpper");
}

#[test]
fn from_static_str() {
    let label = ErrorLabel::from("static_label");
    assert_eq!(label, "static_label");
    assert_eq!(label.as_str(), "static_label");
}

#[test]
fn display() {
    let label = ErrorLabel::from("display_test");
    assert_eq!(format!("{label}"), "display_test");
}

#[test]
fn as_ref_str() {
    let label = ErrorLabel::from("as_ref_test");
    let s: &str = label.as_ref();
    assert_eq!(s, "as_ref_test");
}

#[test]
fn from_parts_multiple() {
    let label = ErrorLabel::from_parts(["http", "client", "", "timeout"]);
    assert_eq!(label, "http.client.timeout");
}

#[test]
fn from_parts_single() {
    let label = ErrorLabel::from_parts(["only"]);
    assert_eq!(label, "only");
}

#[test]
fn from_parts_empty() {
    let label = ErrorLabel::from_parts(std::iter::empty::<ErrorLabel>());
    assert_eq!(label, "");
}

#[test]
fn partial_eq() {
    let label = ErrorLabel::from("timeout");
    // PartialEq<&str>
    assert_eq!(label, "timeout");
    assert!(label != "other");
    // PartialEq<str>
    assert_eq!(label, *"timeout");
    assert!(label != *"other");
}

#[test]
fn into_cow_borrowed() {
    let label = ErrorLabel::from("static_value");
    let cow = label.clone().into_cow();
    assert!(matches!(cow, Cow::Borrowed("static_value")));

    let cow = Cow::<'static, str>::from(label);
    assert!(matches!(cow, Cow::Borrowed("static_value")));
}

#[test]
fn from_error_chain_io_error() {
    let io_err = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused");
    let label = ErrorLabel::from_error_chain(&io_err, io_get_label);
    assert_eq!(label, "connection_refused");
}

#[test]
fn from_error_chain_unrecognized_error() {
    // A plain string error is not recognized, so the label is empty.
    let err: Box<dyn Error + Send + Sync> = "unknown".into();
    let label = ErrorLabel::from_error_chain(err.as_ref(), io_get_label);
    assert_eq!(label, "");
}

#[test]
fn from_error_chain_nested_produces_dotted_label() {
    let inner = LabeledError::leaf("connection_refused");
    let outer = LabeledError::wrap("timed_out", inner);
    let label = ErrorLabel::from_error_chain(&outer, labeled_get_label);
    assert_eq!(label, "timed_out.connection_refused");
}

#[test]
fn from_error_chain_skips_unrecognized_middle() {
    let innermost = LabeledError::leaf("broken_pipe");
    // Wrap in a plain string error (unrecognized by labeled_get_label), then in a labeled error.
    let middle = UnlabeledError::wrap(innermost);
    let outer = LabeledError::wrap("connection_reset", middle);
    let label = ErrorLabel::from_error_chain(&outer, labeled_get_label);
    assert_eq!(label, "connection_reset.broken_pipe");
}

#[test]
fn error_kind_all_variants() {
    let expected = [
        (ErrorKind::WouldBlock, "would_block"),
        (ErrorKind::TimedOut, "timed_out"),
        (ErrorKind::ConnectionReset, "connection_reset"),
        (ErrorKind::ConnectionAborted, "connection_aborted"),
        (ErrorKind::NotConnected, "not_connected"),
        (ErrorKind::ConnectionRefused, "connection_refused"),
        (ErrorKind::AddrInUse, "addr_in_use"),
        (ErrorKind::AddrNotAvailable, "addr_not_available"),
        (ErrorKind::BrokenPipe, "broken_pipe"),
        (ErrorKind::Interrupted, "interrupted"),
        (ErrorKind::StaleNetworkFileHandle, "stale_network_file_handle"),
        (ErrorKind::ResourceBusy, "resource_busy"),
        (ErrorKind::HostUnreachable, "host_unreachable"),
        (ErrorKind::NetworkUnreachable, "network_unreachable"),
        (ErrorKind::NetworkDown, "network_down"),
        (ErrorKind::NotFound, "not_found"),
        (ErrorKind::PermissionDenied, "permission_denied"),
        (ErrorKind::AlreadyExists, "already_exists"),
        (ErrorKind::InvalidData, "invalid_data"),
        (ErrorKind::InvalidInput, "invalid_input"),
        (ErrorKind::UnexpectedEof, "unexpected_eof"),
        (ErrorKind::WriteZero, "write_zero"),
        (ErrorKind::Unsupported, "unsupported"),
        (ErrorKind::OutOfMemory, "out_of_memory"),
        (ErrorKind::NotADirectory, "not_directory"),
        (ErrorKind::IsADirectory, "is_directory"),
        (ErrorKind::DirectoryNotEmpty, "directory_not_empty"),
        (ErrorKind::ReadOnlyFilesystem, "read_only_filesystem"),
        (ErrorKind::StorageFull, "storage_full"),
        (ErrorKind::NotSeekable, "not_seekable"),
        (ErrorKind::QuotaExceeded, "quota_exceeded"),
        (ErrorKind::FileTooLarge, "file_too_large"),
        (ErrorKind::ExecutableFileBusy, "executable_file_busy"),
        (ErrorKind::Deadlock, "deadlock"),
        (ErrorKind::CrossesDevices, "crosses_devices"),
        (ErrorKind::TooManyLinks, "too_many_links"),
        (ErrorKind::InvalidFilename, "invalid_filename"),
        (ErrorKind::ArgumentListTooLong, "argument_list_too_long"),
        (ErrorKind::Other, "other"),
    ];

    assert_eq!(expected.len(), ALL_ERROR_KINDS.len(), "every I/O error kind needs an expectation");
    for &kind in ALL_ERROR_KINDS {
        let (_, label) = expected
            .iter()
            .find(|(expected_kind, _)| *expected_kind == kind)
            .unwrap_or_else(|| panic!("missing I/O error kind expectation: {kind:?}"));
        assert_eq!(ErrorLabel::from(kind), *label, "{kind:?}");
    }
}

/// Test helper: extracts labels only from `std::io::Error`.
fn io_get_label(error: &(dyn Error + 'static)) -> Option<ErrorLabel> {
    error.downcast_ref::<std::io::Error>().map(|err| err.kind().into())
}

fn labeled_get_label(error: &(dyn Error + 'static)) -> Option<ErrorLabel> {
    error.downcast_ref::<LabeledError>().map(|e| ErrorLabel::from(e.label))
}

#[derive(Debug)]
struct LabeledError {
    label: &'static str,
    source: Option<Box<dyn Error + 'static>>,
}

impl LabeledError {
    fn leaf(label: &'static str) -> Self {
        Self { label, source: None }
    }

    fn wrap(label: &'static str, source: impl Error + 'static) -> Self {
        Self {
            label,
            source: Some(Box::new(source)),
        }
    }
}

impl fmt::Display for LabeledError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.label)
    }
}

impl Error for LabeledError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source.as_deref()
    }
}

#[derive(Debug)]
struct UnlabeledError {
    source: Box<dyn Error + 'static>,
}

impl UnlabeledError {
    fn wrap(source: impl Error + 'static) -> Self {
        Self { source: Box::new(source) }
    }
}

impl fmt::Display for UnlabeledError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unlabeled")
    }
}

impl Error for UnlabeledError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&*self.source)
    }
}
