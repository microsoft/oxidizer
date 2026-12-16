// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The run algorithm. It uses only the [`Platform`] seam, so the fake platform
//! drives every decision in tests.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::capture::CaptureSink;
use crate::command::{StdinKind, StdioKind};
use crate::platform::{Pipe, Platform, Process, SpawnRequest, Stream};
use crate::resolve::Resolution;
use crate::{Captured, Command, Error, ErrorKind, ExitStatus, Output, env};

/// The time between two checks of the child, the deadline, and the token.
pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Why the supervisor stopped the tree before the child exited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopReason {
    TimedOut,
    Cancelled,
}

/// The capture sinks of a run, one for each captured stream.
struct Sinks {
    stdout: Option<Arc<CaptureSink>>,
    stderr: Option<Arc<CaptureSink>>,
}

impl Sinks {
    fn all_done(&self) -> bool {
        self.stdout.iter().chain(&self.stderr).all(|sink| sink.is_done())
    }

    fn snapshot(sink: Option<&Arc<CaptureSink>>) -> Captured {
        sink.map_or_else(Captured::not_captured, |sink| sink.snapshot())
    }
}

pub(crate) fn run(platform: &dyn Platform, command: &Command) -> Result<Output, Error> {
    let command_line = command.to_string();

    if command.cancel.as_ref().is_some_and(crate::CancelToken::is_cancelled) {
        return Err(Error::plain(
            ErrorKind::Cancelled,
            format!("`{command_line}` was cancelled before it started"),
        ));
    }

    let request = prepare(platform, command, &command_line)?;
    let mut process = platform
        .spawn(&request)
        .map_err(|error| Error::io(ErrorKind::Spawn, format!("`{command_line}` failed to start"), error))?;

    if let StdinKind::Bytes(bytes) = &command.stdin.0 {
        process.start_stdin(bytes.clone());
    }
    let sinks = Sinks {
        stdout: start_capture(process.as_mut(), Stream::Stdout, command.stdout.0),
        stderr: start_capture(process.as_mut(), Stream::Stderr, command.stderr.0),
    };

    let waited = wait(platform, process.as_mut(), command);

    // Kill the rest of the tree, so that no descendant outlives the run and
    // keeps an output pipe open. The tree can already be empty, so an error
    // here has no effect on the result.
    let _ignored = process.kill();

    let (status, stop) = match waited {
        Ok(result) => result,
        Err(error) => {
            return Err(Error::io(ErrorKind::Io, format!("`{command_line}` could not be supervised"), error));
        }
    };

    wait_for_streams(platform, &sinks, command.grace_period);
    let output = Output::new(
        status,
        Sinks::snapshot(sinks.stdout.as_ref()),
        Sinks::snapshot(sinks.stderr.as_ref()),
        command_line,
    );

    match stop {
        None => Ok(output),
        Some(StopReason::TimedOut) => {
            let timeout = command.timeout.unwrap_or_default();
            let message = format!("`{}` timed out after {timeout:?}", output.command_line());
            Err(Error::with_output(ErrorKind::TimedOut, message, output))
        }
        Some(StopReason::Cancelled) => {
            let message = format!("`{}` was cancelled", output.command_line());
            Err(Error::with_output(ErrorKind::Cancelled, message, output))
        }
    }
}

/// Checks the working directory, calculates the environment, and resolves the program.
fn prepare(platform: &dyn Platform, command: &Command, command_line: &str) -> Result<SpawnRequest, Error> {
    if let Some(dir) = &command.current_dir
        && !platform.is_dir(dir)
    {
        return Err(Error::plain(
            ErrorKind::WorkingDirectoryNotFound,
            format!("`{command_line}`: the working directory `{}` does not exist", dir.display()),
        ));
    }

    let windows = platform.is_windows();
    let env = env::build(command.env_base, &command.env_changes, &platform.parent_env(), windows);
    let base_dir = base_dir(platform, command.current_dir.as_deref(), command_line)?;
    let resolution = Resolution {
        program: &command.program,
        path: env::get(&env, OsStr::new("PATH"), windows),
        base_dir: &base_dir,
        windows,
        allow_scripts: command.allow_scripts,
    };
    let Some(resolved) = resolution.resolve(|candidate| platform.is_executable(candidate)) else {
        return Err(Error::plain(
            ErrorKind::ProgramNotFound,
            format!(
                "`{command_line}`: the program `{}` was not found",
                command.program.to_string_lossy()
            ),
        ));
    };

    Ok(SpawnRequest {
        #[cfg(any(feature = "test-util", test))]
        program: command.program.clone(),
        resolved,
        args: command.args.iter().map(|arg| arg.value.clone()).collect(),
        env,
        current_dir: command.current_dir.clone(),
        stdin: match command.stdin.0 {
            StdinKind::Null => Pipe::Null,
            StdinKind::Inherit => Pipe::Inherit,
            StdinKind::Bytes(_) => Pipe::Piped,
        },
        stdout: pipe(command.stdout.0),
        stderr: pipe(command.stderr.0),
    })
}

/// Returns the directory that a relative program path is relative to.
fn base_dir(platform: &dyn Platform, current_dir: Option<&Path>, command_line: &str) -> Result<PathBuf, Error> {
    match current_dir {
        Some(dir) if dir.is_absolute() => Ok(dir.to_path_buf()),
        _ => {
            let parent = platform.current_dir().map_err(|error| {
                Error::io(
                    ErrorKind::WorkingDirectoryNotFound,
                    format!("`{command_line}`: the working directory of the parent is not available"),
                    error,
                )
            })?;
            Ok(current_dir.map_or_else(|| parent.clone(), |dir| parent.join(dir)))
        }
    }
}

const fn pipe(kind: StdioKind) -> Pipe {
    match kind {
        StdioKind::Null => Pipe::Null,
        StdioKind::Inherit => Pipe::Inherit,
        StdioKind::Capture(_) => Pipe::Piped,
    }
}

fn start_capture(process: &mut dyn Process, stream: Stream, kind: StdioKind) -> Option<Arc<CaptureSink>> {
    let StdioKind::Capture(limit) = kind else {
        return None;
    };
    let sink = Arc::new(CaptureSink::new(limit));
    process.start_capture(stream, Arc::clone(&sink));
    Some(sink)
}

/// Waits for the main child to exit. Stops the tree at the deadline or on cancellation.
fn wait(platform: &dyn Platform, process: &mut dyn Process, command: &Command) -> std::io::Result<(ExitStatus, Option<StopReason>)> {
    let clock = platform.clock();
    let deadline = command.timeout.and_then(|timeout| clock.instant().checked_add(timeout));
    let mut stop: Option<(StopReason, Option<Instant>)> = None;

    loop {
        if let Some(status) = process.try_wait()? {
            return Ok((status, stop.map(|(reason, _)| reason)));
        }

        let now = clock.instant();
        match &mut stop {
            None => {
                let reason = if command.cancel.as_ref().is_some_and(crate::CancelToken::is_cancelled) {
                    Some(StopReason::Cancelled)
                } else if deadline.is_some_and(|deadline| now >= deadline) {
                    Some(StopReason::TimedOut)
                } else {
                    None
                };
                if let Some(reason) = reason {
                    let kill_at = now.checked_add(command.grace_period);
                    if process.terminate().is_err() {
                        process.kill()?;
                        stop = Some((reason, None));
                    } else {
                        stop = Some((reason, kill_at));
                    }
                }
            }
            Some((_, kill_at)) => {
                if kill_at.is_some_and(|kill_at| now >= kill_at) {
                    *kill_at = None;
                    process.kill()?;
                }
            }
        }

        platform.pause(POLL_INTERVAL);
    }
}

/// Waits up to `grace_period` for the captured streams to close.
fn wait_for_streams(platform: &dyn Platform, sinks: &Sinks, grace_period: Duration) {
    let clock = platform.clock();
    let until = clock.instant().checked_add(grace_period);
    while !sinks.all_done() && until.is_some_and(|until| clock.instant() < until) {
        platform.pause(POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use ohno::ErrorExt;
    use tick::{ClockControl, SimpleClock};

    use super::*;
    use crate::env::EnvVar;

    /// The operation that fails. The public fake cannot fail these operations,
    /// because the operating system rarely does.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Fault {
        CurrentDir,
        TryWait,
        Terminate,
        Kill,
    }

    #[derive(Debug)]
    struct Failing {
        fault: Fault,
        control: ClockControl,
        clock: SimpleClock,
    }

    impl Failing {
        fn new(fault: Fault) -> Self {
            let control = ClockControl::new();
            let clock = control.to_simple_clock();
            Self { fault, control, clock }
        }
    }

    impl Platform for Failing {
        fn is_windows(&self) -> bool {
            false
        }

        fn parent_env(&self) -> Vec<EnvVar> {
            vec![("PATH".into(), "/bin".into())]
        }

        fn current_dir(&self) -> io::Result<PathBuf> {
            if self.fault == Fault::CurrentDir {
                Err(io::Error::from(io::ErrorKind::NotFound))
            } else {
                Ok(PathBuf::from("/cwd"))
            }
        }

        fn is_executable(&self, _path: &Path) -> bool {
            true
        }

        fn is_dir(&self, _path: &Path) -> bool {
            true
        }

        fn spawn(&self, _request: &SpawnRequest) -> io::Result<Box<dyn Process>> {
            Ok(Box::new(FailingProcess {
                fault: self.fault,
                exited: false,
            }))
        }

        fn clock(&self) -> &SimpleClock {
            &self.clock
        }

        fn pause(&self, duration: Duration) {
            self.control.advance(duration);
        }
    }

    /// A child that runs until a kill, unless an operation fails.
    struct FailingProcess {
        fault: Fault,
        exited: bool,
    }

    impl Process for FailingProcess {
        fn start_stdin(&mut self, _bytes: Vec<u8>) {}

        fn start_capture(&mut self, _stream: Stream, _sink: Arc<CaptureSink>) {}

        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            if self.fault == Fault::TryWait {
                return Err(io::Error::other("wait failed"));
            }
            Ok(self.exited.then_some(ExitStatus::from_signal(9)))
        }

        fn terminate(&mut self) -> io::Result<()> {
            if self.fault == Fault::Terminate {
                return Err(io::Error::other("terminate failed"));
            }
            Ok(())
        }

        fn kill(&mut self) -> io::Result<()> {
            if self.fault == Fault::Kill {
                return Err(io::Error::other("kill failed"));
            }
            self.exited = true;
            Ok(())
        }
    }

    fn timed() -> Command {
        Command::new("tool").timeout(Duration::from_secs(1))
    }

    #[test]
    fn wait_failure_is_io_error() {
        let error = run(&Failing::new(Fault::TryWait), &timed()).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Io);
        assert!(error.message().starts_with("`tool` could not be supervised"));
        assert!(error.output().is_none());
    }

    #[test]
    fn terminate_failure_kills_at_once() {
        let platform = Failing::new(Fault::Terminate);
        let start = platform.clock.instant();
        let command = timed().stdout(crate::Stdio::null()).stderr(crate::Stdio::null());
        let error = run(&platform, &command).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TimedOut);
        // The kill happens at the deadline, without the grace period.
        assert!(platform.clock.instant() - start < Duration::from_secs(1) + Command::DEFAULT_GRACE_PERIOD);
    }

    #[test]
    fn kill_failure_after_grace_period_is_io_error() {
        let error = run(&Failing::new(Fault::Kill), &timed()).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Io);
    }

    #[test]
    fn missing_parent_dir_fails_before_spawn() {
        let error = run(&Failing::new(Fault::CurrentDir), &Command::new("tool")).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::WorkingDirectoryNotFound);
        assert!(error.output().is_none());
    }
}
