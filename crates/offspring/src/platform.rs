// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The private seam between the supervisor and the operating system.

use std::ffi::OsString;
use std::fmt::Debug;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tick::SimpleClock;

use crate::ExitStatus;
use crate::capture::CaptureSink;
use crate::env::EnvVar;

/// What the platform connects to one stream of the child.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pipe {
    Null,
    Inherit,
    Piped,
}

/// Everything that the platform needs to start a child.
#[derive(Clone, Debug)]
pub(crate) struct SpawnRequest {
    /// The program as the caller wrote it, for fakes that match on names.
    #[cfg(any(feature = "test-util", test))]
    pub(crate) program: OsString,
    /// The absolute path of the program.
    pub(crate) resolved: PathBuf,
    pub(crate) args: Vec<OsString>,
    /// The complete environment of the child.
    pub(crate) env: Vec<EnvVar>,
    pub(crate) current_dir: Option<PathBuf>,
    pub(crate) stdin: Pipe,
    pub(crate) stdout: Pipe,
    pub(crate) stderr: Pipe,
}

/// The operating system, as the supervisor sees it.
pub(crate) trait Platform: Debug + Send + Sync {
    /// Returns `true` if the Windows rules for names and paths apply.
    fn is_windows(&self) -> bool;

    /// Returns the environment of the parent.
    fn parent_env(&self) -> Vec<EnvVar>;

    /// Returns the working directory of the parent.
    fn current_dir(&self) -> io::Result<PathBuf>;

    /// Returns `true` if `path` is a file that this process may execute.
    fn is_executable(&self, path: &Path) -> bool;

    /// Returns `true` if `path` is a directory.
    fn is_dir(&self, path: &Path) -> bool;

    /// Starts a child in a new process tree container.
    fn spawn(&self, request: &SpawnRequest) -> io::Result<Box<dyn Process>>;

    /// Returns the clock that measures timeouts.
    fn clock(&self) -> &SimpleClock;

    /// Blocks the current thread for `duration` on the platform clock.
    fn pause(&self, duration: Duration);
}

/// A stream of the child that Offspring reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stream {
    Stdout,
    Stderr,
}

/// A started child and its process tree.
pub(crate) trait Process: Send {
    /// Starts to write `bytes` to the piped stdin, then closes it.
    ///
    /// The platform must not block the caller. A write error, such as a child
    /// that exits without reading, is ignored. An error means that the writer
    /// did not start, for example because the host has no thread left.
    fn start_stdin(&mut self, bytes: Vec<u8>) -> io::Result<()>;

    /// Starts to read the piped `stream` into `sink` until the stream closes.
    ///
    /// The platform must not block the caller. An error means that the reader
    /// did not start.
    fn start_capture(&mut self, stream: Stream, sink: Arc<CaptureSink>) -> io::Result<()>;

    /// Returns the exit status of the main child, if it exited.
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>>;

    /// Asks every process in the tree to exit.
    fn terminate(&mut self) -> io::Result<()>;

    /// Kills every process in the tree that is still running.
    fn kill(&mut self) -> io::Result<()>;
}
