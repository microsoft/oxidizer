// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt;

use crate::{Captured, Error, ErrorKind};

/// The number of stderr characters that a [`ErrorKind::Failed`] message shows.
const FAILED_STDERR_CHARS: usize = 2000;

/// How a child process ended.
///
/// # Examples
///
/// ```
/// use offspring::ExitStatus;
///
/// let status = ExitStatus::from_code(0);
/// assert!(status.success());
/// assert_eq!(status.code(), Some(0));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ExitStatus(StatusKind);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum StatusKind {
    Code(i32),
    Signal(i32),
}

impl ExitStatus {
    /// Creates a status for a child that exited with `code`.
    #[must_use]
    pub const fn from_code(code: i32) -> Self {
        Self(StatusKind::Code(code))
    }

    /// Creates a status for a child that a Unix signal stopped.
    #[must_use]
    pub const fn from_signal(signal: i32) -> Self {
        Self(StatusKind::Signal(signal))
    }

    /// Returns `true` if the child exited with code 0.
    #[must_use]
    pub const fn success(self) -> bool {
        matches!(self.0, StatusKind::Code(0))
    }

    /// Returns the exit code, or `None` if a signal stopped the child.
    #[must_use]
    pub const fn code(self) -> Option<i32> {
        match self.0 {
            StatusKind::Code(code) => Some(code),
            StatusKind::Signal(_) => None,
        }
    }

    /// Returns the signal that stopped the child, or `None` if the child exited.
    #[must_use]
    pub const fn signal(self) -> Option<i32> {
        match self.0 {
            StatusKind::Code(_) => None,
            StatusKind::Signal(signal) => Some(signal),
        }
    }
}

impl fmt::Display for ExitStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            StatusKind::Code(code) => write!(f, "exit code {code}"),
            StatusKind::Signal(signal) => write!(f, "signal {signal}"),
        }
    }
}

/// The result of a completed run: the exit status and the captured output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    status: ExitStatus,
    stdout: Captured,
    stderr: Captured,
    command_line: String,
}

impl Output {
    pub(crate) const fn new(status: ExitStatus, stdout: Captured, stderr: Captured, command_line: String) -> Self {
        Self {
            status,
            stdout,
            stderr,
            command_line,
        }
    }

    /// Returns how the child ended.
    #[must_use]
    pub const fn status(&self) -> ExitStatus {
        self.status
    }

    /// Returns the captured stdout. It is empty if stdout was not captured.
    #[must_use]
    pub const fn stdout(&self) -> &Captured {
        &self.stdout
    }

    /// Returns the captured stderr. It is empty if stderr was not captured.
    #[must_use]
    pub const fn stderr(&self) -> &Captured {
        &self.stderr
    }

    /// Returns the command line of the run, with secret arguments shown as `***`.
    #[must_use]
    pub fn command_line(&self) -> &str {
        &self.command_line
    }

    /// Returns the output if the child exited with code 0.
    ///
    /// # Errors
    ///
    /// Returns an [`ErrorKind::Failed`] error if the child exited with another
    /// code or a signal stopped it. The message contains the command line and
    /// the end of stderr. The error holds the output.
    ///
    /// Offspring does not redact stderr. If the child can write a secret to
    /// stderr, do not log the message of this error.
    pub fn ensure_success(self) -> Result<Self, Error> {
        if self.status.success() {
            return Ok(self);
        }
        let stderr = self.stderr.last_chars(FAILED_STDERR_CHARS);
        let mut message = format!("`{}` failed with {}", self.command_line, self.status);
        if !stderr.is_empty() {
            message.push_str(": ");
            message.push_str(&stderr);
        }
        Err(Error::with_output(ErrorKind::Failed, message, self))
    }
}

#[cfg(test)]
mod tests {
    use ohno::ErrorExt;

    use super::*;

    fn output(status: ExitStatus, stderr: &[u8]) -> Output {
        Output::new(
            status,
            Captured::not_captured(),
            Captured::from_parts(stderr.to_vec(), Vec::new(), stderr.len() as u64, true),
            "tool --flag".to_owned(),
        )
    }

    #[test]
    fn status_reports_code_or_signal() {
        let code = ExitStatus::from_code(3);
        assert!(!code.success());
        assert_eq!(code.code(), Some(3));
        assert_eq!(code.signal(), None);
        assert_eq!(code.to_string(), "exit code 3");

        let signal = ExitStatus::from_signal(9);
        assert!(!signal.success());
        assert_eq!(signal.code(), None);
        assert_eq!(signal.signal(), Some(9));
        assert_eq!(signal.to_string(), "signal 9");
    }

    #[test]
    fn ensure_success_keeps_successful_output() {
        let output = output(ExitStatus::from_code(0), b"").ensure_success().unwrap();
        assert_eq!(output.command_line(), "tool --flag");
        assert!(output.stdout().is_empty());
    }

    #[test]
    fn ensure_success_reports_status_and_stderr() {
        let error = output(ExitStatus::from_code(2), b"fatal: bad thing\n")
            .ensure_success()
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Failed);
        assert_eq!(error.message(), "`tool --flag` failed with exit code 2: fatal: bad thing");
        assert_eq!(error.output().unwrap().status().code(), Some(2));
    }

    #[test]
    fn ensure_success_without_stderr_reports_status_only() {
        let error = output(ExitStatus::from_signal(15), b"").ensure_success().unwrap_err();
        assert_eq!(error.message(), "`tool --flag` failed with signal 15");
    }

    #[test]
    fn ensure_success_keeps_only_end_of_long_stderr() {
        let stderr = format!("x{}", "y".repeat(FAILED_STDERR_CHARS));
        let error = output(ExitStatus::from_code(1), stderr.as_bytes()).ensure_success().unwrap_err();
        assert_eq!(
            error.message(),
            format!("`tool --flag` failed with exit code 1: {}", "y".repeat(2000))
        );
    }
}
