// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The operating system platform. It forwards each call to `process-wrap`,
//! `nix`, or the standard library, and makes no decisions of its own.
//!
//! The repository test policy does not allow tests that spawn processes, so no
//! test can run this module. All decisions live in the supervisor, which the
//! fake platform tests.

#![cfg_attr(coverage_nightly, coverage(off))]

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use process_wrap::std::{ChildWrapper, CommandWrap};
use tick::SimpleClock;

use crate::ExitStatus;
use crate::capture::CaptureSink;
use crate::env::EnvVar;
use crate::platform::{Pipe, Platform, Process, SpawnRequest, Stream};

/// The signal number of `SIGTERM` on every supported Unix platform.
#[cfg(unix)]
const SIGTERM: i32 = 15;

#[derive(Debug)]
pub(crate) struct Native {
    clock: SimpleClock,
}

impl Native {
    pub(crate) fn new() -> Self {
        Self {
            clock: SimpleClock::new_system(),
        }
    }
}

impl Platform for Native {
    fn is_windows(&self) -> bool {
        cfg!(windows)
    }

    fn parent_env(&self) -> Vec<EnvVar> {
        std::env::vars_os().collect()
    }

    fn current_dir(&self) -> io::Result<PathBuf> {
        std::env::current_dir()
    }

    fn is_executable(&self, path: &Path) -> bool {
        let Ok(metadata) = path.metadata() else {
            return false;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            metadata.is_file()
        }
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn spawn(&self, request: &SpawnRequest) -> io::Result<Box<dyn Process>> {
        let mut command = std::process::Command::new(&request.resolved);
        command
            .args(&request.args)
            .env_clear()
            .envs(request.env.iter().map(|(name, value)| (name, value)))
            .stdin(stdio(request.stdin))
            .stdout(stdio(request.stdout))
            .stderr(stdio(request.stderr));
        if let Some(dir) = &request.current_dir {
            command.current_dir(dir);
        }

        let mut wrap = CommandWrap::from(command);
        // The job object starts the child suspended, assigns it, then resumes
        // it. The job kills every member when its last handle closes.
        #[cfg(windows)]
        wrap.wrap(process_wrap::std::JobObject);
        // The child joins the new group before `exec`.
        #[cfg(unix)]
        wrap.wrap(process_wrap::std::ProcessGroup::leader());

        let child = wrap.spawn()?;
        Ok(Box::new(NativeProcess {
            pid: child.id(),
            child,
            leader: None,
            reaped: false,
        }))
    }

    fn clock(&self) -> &SimpleClock {
        &self.clock
    }

    fn pause(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

fn stdio(pipe: Pipe) -> std::process::Stdio {
    match pipe {
        Pipe::Null => std::process::Stdio::null(),
        Pipe::Inherit => std::process::Stdio::inherit(),
        Pipe::Piped => std::process::Stdio::piped(),
    }
}

/// A child in its container.
///
/// The main child is the leader. `try_wait` reports the exit of the leader
/// only, not of the whole tree. On Unix, the leader stays not reaped while it
/// can, so that its process group ID cannot be reused before the final kill.
struct NativeProcess {
    child: Box<dyn ChildWrapper>,
    #[cfg_attr(
        not(any(target_os = "android", target_os = "freebsd", target_os = "linux")),
        expect(dead_code, reason = "only platforms with waitid poll the leader by process ID")
    )]
    pid: u32,
    leader: Option<ExitStatus>,
    reaped: bool,
}

impl Process for NativeProcess {
    fn start_stdin(&mut self, bytes: Vec<u8>) {
        if let Some(mut stdin) = self.child.stdin().take() {
            std::thread::spawn(move || {
                // The child can exit without reading stdin. The run reports the
                // child status, so a broken pipe here is not an error.
                let _ignored = stdin.write_all(&bytes);
            });
        }
    }

    fn start_capture(&mut self, stream: Stream, sink: Arc<CaptureSink>) {
        match stream {
            Stream::Stdout => {
                if let Some(stdout) = self.child.stdout().take() {
                    std::thread::spawn(move || sink.drain(stdout));
                }
            }
            Stream::Stderr => {
                if let Some(stderr) = self.child.stderr().take() {
                    std::thread::spawn(move || sink.drain(stderr));
                }
            }
        }
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.leader.is_none() {
            self.leader = self.poll_leader()?;
        }
        Ok(self.leader)
    }

    fn terminate(&mut self) -> io::Result<()> {
        if self.reaped {
            return Ok(());
        }
        #[cfg(unix)]
        {
            self.child.signal(SIGTERM)
        }
        // Windows has no graceful stop for a job object.
        #[cfg(not(unix))]
        {
            self.child.start_kill()
        }
    }

    fn kill(&mut self) -> io::Result<()> {
        if self.reaped {
            return Ok(());
        }
        self.child.start_kill()?;
        if self.leader.is_some() {
            self.reap()?;
        }
        Ok(())
    }
}

impl NativeProcess {
    /// Returns the exit status of the leader without waiting for the rest of the tree.
    #[cfg(windows)]
    fn poll_leader(&mut self) -> io::Result<Option<ExitStatus>> {
        // The job wrapper reports an exit only when the whole job is empty, so
        // ask the native child directly. Its handle stays open, so the process
        // ID cannot be reused.
        Ok(self.child.inner_mut().try_wait()?.map(exit_status))
    }

    /// Returns the exit status of the leader and leaves it not reaped.
    #[cfg(any(target_os = "android", target_os = "freebsd", target_os = "linux"))]
    fn poll_leader(&self) -> io::Result<Option<ExitStatus>> {
        use nix::sys::wait::{Id, WaitPidFlag, WaitStatus, waitid};
        use nix::unistd::Pid;

        let pid = Pid::from_raw(i32::try_from(self.pid).map_err(io::Error::other)?);
        let flags = WaitPidFlag::WEXITED | WaitPidFlag::WNOHANG | WaitPidFlag::WNOWAIT;
        match waitid(Id::Pid(pid), flags).map_err(io::Error::from)? {
            WaitStatus::Exited(_, code) => Ok(Some(ExitStatus::from_code(code))),
            WaitStatus::Signaled(_, signal, _) => Ok(Some(ExitStatus::from_signal(signal as i32))),
            _ => Ok(None),
        }
    }

    /// Returns the exit status of the leader.
    ///
    /// This platform has no way to wait without reaping, so the group ID is
    /// free from here until the kill that follows at once.
    #[cfg(all(unix, not(any(target_os = "android", target_os = "freebsd", target_os = "linux"))))]
    fn poll_leader(&mut self) -> io::Result<Option<ExitStatus>> {
        let status = self.child.try_wait()?.map(exit_status);
        if status.is_some() {
            self.reaped = true;
            // Kill the rest of the group now, while the window is shortest.
            let _ignored = self.child.start_kill();
        }
        Ok(status)
    }

    /// Reaps the leader and the members of its group that are already gone.
    fn reap(&mut self) -> io::Result<()> {
        self.child.wait()?;
        self.reaped = true;
        Ok(())
    }
}

impl Drop for NativeProcess {
    fn drop(&mut self) {
        // The leader is not reaped here, so the container still identifies this
        // tree and the kill cannot reach an unrelated process.
        if !self.reaped && self.child.start_kill().is_ok() {
            let _ignored = self.reap();
        }
    }
}

#[cfg(not(any(target_os = "android", target_os = "freebsd", target_os = "linux")))]
fn exit_status(status: std::process::ExitStatus) -> ExitStatus {
    if let Some(code) = status.code() {
        return ExitStatus::from_code(code);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return ExitStatus::from_signal(signal);
        }
    }
    ExitStatus::from_code(-1)
}
