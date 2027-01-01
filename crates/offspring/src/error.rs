// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::Output;

/// The kind of an [`Error`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// No executable file for the program was found.
    ProgramNotFound,
    /// The working directory of the command does not exist.
    WorkingDirectoryNotFound,
    /// The operating system did not start the child, or did not put it in a container.
    Spawn,
    /// A thread for a stream did not start, a wait or stop operation failed
    /// after the child started, or the rest of the process tree could not be
    /// killed.
    Io,
    /// The timeout of the command passed before the child exited.
    TimedOut,
    /// The cancellation token of the command was cancelled before the child exited.
    Cancelled,
    /// The child exited with a code other than 0, or a signal stopped it.
    ///
    /// Only [`Output::ensure_success`] returns this kind.
    Failed,
}

/// An error from a run.
///
/// The message contains the command line of the run. Secret arguments show as
/// `***`. Errors of the kinds [`ErrorKind::TimedOut`] and
/// [`ErrorKind::Failed`] hold the output that was captured, and so does an
/// [`ErrorKind::Cancelled`] error when the child had started. A token that is
/// already cancelled stops the run before the spawn, so that error holds no
/// output. An [`ErrorKind::Io`] error holds no output either: a failed wait
/// leaves the exit status unknown, and a failed kill of the rest of the tree
/// returns before the output is complete.
#[ohno::error]
#[display("{message}")]
pub struct Error {
    kind: ErrorKind,
    message: String,
    output: Option<Box<Output>>,
}

impl Error {
    pub(crate) fn plain(kind: ErrorKind, message: String) -> Self {
        Self::new(kind, message, None)
    }

    pub(crate) fn io(kind: ErrorKind, message: String, error: std::io::Error) -> Self {
        Self::caused_by(kind, message, None, error)
    }

    pub(crate) fn with_output(kind: ErrorKind, message: String, output: Output) -> Self {
        Self::new(kind, message, Some(Box::new(output)))
    }

    /// Returns the kind of the error.
    #[must_use]
    pub const fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// Returns the output that was captured before the error, if the error holds it.
    #[must_use]
    pub fn output(&self) -> Option<&Output> {
        self.output.as_deref()
    }

    /// Returns the output that was captured before the error, if the error holds it.
    #[must_use]
    pub fn into_output(self) -> Option<Output> {
        self.output.map(|output| *output)
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;
    use std::io;

    use ohno::ErrorExt;

    use super::*;

    #[test]
    fn plain_error_has_no_output_or_source() {
        let error = Error::plain(ErrorKind::ProgramNotFound, "`git` not found".to_owned());
        assert_eq!(error.kind(), ErrorKind::ProgramNotFound);
        assert!(error.output().is_none());
        assert!(error.source().is_none());
        assert_eq!(error.message(), "`git` not found");
        assert!(error.into_output().is_none());
    }

    #[test]
    fn io_error_keeps_source() {
        let error = Error::io(ErrorKind::Spawn, "spawn failed".to_owned(), io::Error::other("denied"));
        assert_eq!(error.kind(), ErrorKind::Spawn);
        // Intentional implementation-detail check: spawn wrapping must not discard the I/O cause.
        assert!(
            std::iter::successors(Some(&error as &(dyn std::error::Error + 'static)), |error| {
                std::error::Error::source(*error)
            })
            .any(|error| error.downcast_ref::<io::Error>().is_some_and(|error| error.to_string() == "denied"))
        );
    }
}
