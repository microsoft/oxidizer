// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The operating system platform. It forwards each call to `process-wrap`,
//! `nix`, or the standard library, and makes no decisions of its own.
//!
//! `tests/native.rs` runs this module with real, misbehaving children. The
//! module is still excluded from coverage: each host runs only its own
//! platform branches, and the error branches need a host that fails to spawn,
//! wait, or kill. All decisions live in the supervisor, which the fake
//! platform tests.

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

// The native tests run this forwarding code, but each host runs only its own
// platform branches and no host fails on demand. Each `native-adapter`
// directive below marks a mutant that those tests cannot detect on every host.
impl Platform for Native {
    // #[gamma::skip(fn_value.bool_false, fn_value.bool_true, tag = "native-adapter", reason = "Only a native run reads the host rules.")]
    fn is_windows(&self) -> bool {
        // #[gamma::skip(bool_expr.negate, tag = "native-adapter", reason = "Only a native run reads the host rules.")]
        cfg!(windows)
    }

    // #[gamma::skip(fn_value.empty_collection, tag = "native-adapter", reason = "Only a native run reads the real environment.")]
    fn parent_env(&self) -> Vec<EnvVar> {
        std::env::vars_os().collect()
    }

    fn current_dir(&self) -> io::Result<PathBuf> {
        std::env::current_dir()
    }

    // #[gamma::skip(fn_value.bool_false, fn_value.bool_true, tag = "native-adapter", reason = "Only a native run reads the real file system.")]
    fn is_executable(&self, path: &Path) -> bool {
        let Ok(metadata) = path.metadata() else {
            // #[gamma::skip(literal.bool_flip, tag = "native-adapter", reason = "Only a native run reads the real file system.")]
            return false;
        };
        // The mode bits do not tell if this process may run the file. The
        // kernel checks with the effective IDs, as `exec` does. Android has
        // no `AT_EACCESS`, and its processes have equal real and effective IDs.
        #[cfg(unix)]
        {
            use nix::fcntl::{AT_FDCWD, AtFlags};
            use nix::unistd::{AccessFlags, faccessat};
            #[cfg(not(target_os = "android"))]
            let flags = AtFlags::AT_EACCESS;
            #[cfg(target_os = "android")]
            let flags = AtFlags::empty();
            metadata.is_file() && faccessat(AT_FDCWD, path, AccessFlags::X_OK, flags).is_ok()
        }
        // #[gamma::skip(bool_expr.negate, tag = "native-adapter", reason = "Only a native run reads the real file system.")]
        #[cfg(not(unix))]
        {
            metadata.is_file()
        }
    }

    // #[gamma::skip(fn_value.bool_false, fn_value.bool_true, tag = "native-adapter", reason = "Only a native run reads the real file system.")]
    fn is_dir(&self, path: &Path) -> bool {
        // #[gamma::skip(bool_expr.negate, tag = "native-adapter", reason = "Only a native run reads the real file system.")]
        path.is_dir()
    }

    fn spawn(&self, request: &SpawnRequest) -> io::Result<Box<dyn Process>> {
        let mut command = std::process::Command::new(&request.resolved);
        // #[gamma::skip(stmt.delete_call, tag = "native-adapter", reason = "Only a real child shows its arguments, environment, and streams.")]
        command
            .args(&request.args)
            .env_clear()
            .envs(request.env.iter().map(|(name, value)| (name, value)))
            .stdin(stdio(request.stdin))
            .stdout(stdio(request.stdout))
            .stderr(stdio(request.stderr));
        if let Some(dir) = &request.current_dir {
            // #[gamma::skip(stmt.delete_call, tag = "native-adapter", reason = "Only a real child shows its working directory.")]
            command.current_dir(dir);
        }

        let mut wrap = CommandWrap::from(command);
        // The job object starts the child suspended, assigns it, then resumes
        // it. With `KillOnDrop`, the job kills every member when its last
        // handle closes, also when this process exits without destructors.
        // #[gamma::skip(stmt.delete_call, tag = "native-adapter", reason = "Only a real process tree shows its container.")]
        #[cfg(windows)]
        wrap.wrap(process_wrap::std::JobObject);
        // #[gamma::skip(stmt.delete_call, tag = "native-adapter", reason = "Only a real process tree shows its container.")]
        #[cfg(windows)]
        wrap.wrap(process_wrap::std::KillOnDrop);
        // The child joins the new group before `exec`.
        #[cfg(unix)]
        wrap.wrap(process_wrap::std::ProcessGroup::leader());

        // #[gamma::skip(try.propagate_to_unwrap, tag = "native-adapter", reason = "Only a real spawn can fail.")]
        let child = wrap.spawn()?;
        Ok(Box::new(NativeProcess {
            pid: child.id(),
            child,
            leader: None,
            // #[gamma::skip(literal.bool_flip, tag = "native-adapter", reason = "Only a real child shows whether its tree is killed.")]
            reaped: false,
        }))
    }

    fn clock(&self) -> &SimpleClock {
        &self.clock
    }

    // #[gamma::skip(fn_value.unit, tag = "native-adapter", reason = "Only a native run waits in real time.")]
    fn pause(&self, duration: Duration) {
        // #[gamma::skip(stmt.delete_call, tag = "native-adapter", reason = "Only a native run waits in real time.")]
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
    // #[gamma::skip(fn_value.ok, parameter.default_shadow, tag = "native-adapter", reason = "Only a real child reads stdin.")]
    fn start_stdin(&mut self, bytes: Vec<u8>) -> io::Result<()> {
        if let Some(mut stdin) = self.child.stdin().take() {
            // #[gamma::skip(stmt.delete_call, try.propagate_to_unwrap, tag = "native-adapter", reason = "Only a real child reads stdin, and only a real host runs out of threads.")]
            std::thread::Builder::new().spawn(move || {
                // The child can exit without reading stdin. The run reports the
                // child status, so a broken pipe here is not an error.
                let _ignored = stdin.write_all(&bytes);
            })?;
        }
        Ok(())
    }

    // #[gamma::skip(fn_value.ok, tag = "native-adapter", reason = "Only a real child writes output.")]
    fn start_capture(&mut self, stream: Stream, sink: Arc<CaptureSink>) -> io::Result<()> {
        let reader: Option<Box<dyn std::io::Read + Send>> = match stream {
            Stream::Stdout => self.child.stdout().take().map(|stdout| Box::new(stdout) as _),
            Stream::Stderr => self.child.stderr().take().map(|stderr| Box::new(stderr) as _),
        };
        if let Some(reader) = reader {
            // #[gamma::skip(stmt.delete_call, try.propagate_to_unwrap, tag = "native-adapter", reason = "Only a real child writes output, and only a real host runs out of threads.")]
            std::thread::Builder::new().spawn(move || sink.drain(reader))?;
        }
        Ok(())
    }

    // #[gamma::skip(fn_value.ok, tag = "native-adapter", reason = "Only a real child exits.")]
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, option.is_none_to_is_some, tag = "native-adapter", reason = "Only a real child exits.")]
        if self.leader.is_none() {
            // #[gamma::skip(stmt.delete_assign, try.propagate_to_unwrap, tag = "native-adapter", reason = "Only a real child exits.")]
            self.leader = self.poll_leader()?;
        }
        Ok(self.leader)
    }

    // #[gamma::skip(fn_value.ok, tag = "native-adapter", reason = "Only a real process tree receives a stop request.")]
    fn terminate(&mut self) -> io::Result<()> {
        // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, tag = "native-adapter", reason = "Only a real process tree receives a stop request.")]
        if self.reaped {
            return Ok(());
        }
        #[cfg(unix)]
        {
            self.child.signal(nix::libc::SIGTERM)
        }
        // Windows has no graceful stop for a job object.
        #[cfg(not(unix))]
        {
            self.child.start_kill()
        }
    }

    // #[gamma::skip(fn_value.ok, tag = "native-adapter", reason = "Only a real process tree can be killed.")]
    fn kill(&mut self) -> io::Result<()> {
        // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, tag = "native-adapter", reason = "Only a real process tree can be killed.")]
        if self.reaped {
            return Ok(());
        }
        // #[gamma::skip(try.propagate_to_unwrap, tag = "native-adapter", reason = "Only a real process tree can be killed.")]
        self.child.start_kill().or_else(tree_is_gone)?;
        // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, option.is_some_to_is_none, tag = "native-adapter", reason = "Only a real child can be reaped.")]
        if self.leader.is_some() {
            // #[gamma::skip(try.propagate_to_unwrap, tag = "native-adapter", reason = "Only a real child can be reaped.")]
            self.reap()?;
        }
        Ok(())
    }
}

impl NativeProcess {
    /// Returns the native child at the end of the wrapper chain.
    ///
    /// The wrappers wait for their whole container, so ask this child when
    /// only the leader matters.
    #[cfg(not(any(target_os = "android", target_os = "freebsd", target_os = "linux")))]
    fn native_child(&mut self) -> &mut dyn ChildWrapper {
        let mut child: &mut dyn ChildWrapper = self.child.as_mut();
        // #[gamma::skip(cond.negate, unary.remove_not, tag = "native-adapter", reason = "Only a real child exits.")]
        while !(&*child as &dyn std::any::Any).is::<std::process::Child>() {
            // #[gamma::skip(stmt.delete_assign, tag = "native-adapter", reason = "Only a real child exits.")]
            child = child.inner_mut();
        }
        child
    }

    /// Returns the exit status of the leader without waiting for the rest of the tree.
    #[cfg(windows)]
    // #[gamma::skip(fn_value.ok, tag = "native-adapter", reason = "Only a real child exits.")]
    fn poll_leader(&mut self) -> io::Result<Option<ExitStatus>> {
        // The job wrapper reports an exit only when the whole job is empty,
        // and `KillOnDrop` wraps the job wrapper. The handle of the native
        // child stays open, so the process ID cannot be reused.
        // #[gamma::skip(try.propagate_to_unwrap, tag = "native-adapter", reason = "Only a real child exits.")]
        Ok(self.native_child().try_wait()?.map(exit_status))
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
        // The group wrapper reports nothing once the group has no member, so
        // a leader that moved to another group would never be reported.
        let status = self.native_child().try_wait()?.map(exit_status);
        if status.is_some() {
            self.reaped = true;
            // Kill the rest of the group now, while the window is shortest.
            self.child.start_kill().or_else(tree_is_gone)?;
        }
        Ok(status)
    }

    /// Reaps the leader and the members of its group that are already gone.
    // #[gamma::skip(fn_value.ok, tag = "native-adapter", reason = "Only a real child can be reaped.")]
    fn reap(&mut self) -> io::Result<()> {
        // #[gamma::skip(try.propagate_to_unwrap, tag = "native-adapter", reason = "Only a real child can be reaped.")]
        self.child.wait()?;
        // #[gamma::skip(stmt.delete_assign, literal.bool_flip, tag = "native-adapter", reason = "Only a real child can be reaped.")]
        self.reaped = true;
        Ok(())
    }
}

impl Drop for NativeProcess {
    // #[gamma::skip(fn_value.unit, tag = "native-adapter", reason = "Only a real process tree can be killed.")]
    fn drop(&mut self) {
        // The leader is not reaped here, so the container still identifies this
        // tree and the kill cannot reach an unrelated process.
        // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, logical.and_remove_left, logical.and_remove_right, logical.and_to_or, unary.remove_not, result.is_ok_to_is_err, tag = "native-adapter", reason = "Only a real process tree can be killed.")]
        if !self.reaped && self.child.start_kill().is_ok() {
            let _ignored = self.reap();
        }
    }
}

/// Treats a kill of a process group that no longer exists as a success.
///
/// After the leader is reaped on Unix, `killpg` fails with `ESRCH` when no
/// member of the group is left. Every other error is real.
// #[gamma::skip(fn_value.ok, tag = "native-adapter", reason = "Only a real process tree can fail to be killed.")]
fn tree_is_gone(error: io::Error) -> io::Result<()> {
    #[cfg(unix)]
    if error.raw_os_error() == Some(nix::libc::ESRCH) {
        return Ok(());
    }
    // #[gamma::skip(result.err_to_ok, tag = "native-adapter", reason = "Only a real process tree can fail to be killed.")]
    Err(error)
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
    // #[gamma::skip(expr.decrement, expr.increment, unary.remove_neg, literal.int_decrement, literal.int_increment, tag = "native-adapter", reason = "Only a real child reports a status without a code or signal.")]
    ExitStatus::from_code(-1)
}
