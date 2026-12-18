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

    let sinks = match start_streams(process.as_mut(), command) {
        Ok(sinks) => sinks,
        Err(error) => {
            // The start error is the one that the caller needs, so a failed
            // kill is not reported over it.
            let _ignored = process.kill();
            return Err(Error::io(
                ErrorKind::Io,
                format!("`{command_line}` could not start the threads for its streams"),
                error,
            ));
        }
    };

    let waited = wait(platform, process.as_mut(), command);

    // Kill the rest of the tree, so that no descendant outlives the run and
    // keeps an output pipe open. An empty tree is a success here.
    let killed = process.kill();

    let (status, stop) = match waited {
        Ok(result) => result,
        Err(error) => {
            return Err(Error::io(ErrorKind::Io, format!("`{command_line}` could not be supervised"), error));
        }
    };
    if let Err(error) = killed {
        return Err(Error::io(
            ErrorKind::Io,
            format!("`{command_line}` could not stop the rest of its process tree"),
            error,
        ));
    }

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

/// Starts the stdin writer and the readers of the captured streams.
fn start_streams(process: &mut dyn Process, command: &Command) -> std::io::Result<Sinks> {
    if let StdinKind::Bytes(bytes) = &command.stdin.0 {
        process.start_stdin(bytes.clone())?;
    }
    Ok(Sinks {
        stdout: start_capture(process, Stream::Stdout, command.stdout.0)?,
        stderr: start_capture(process, Stream::Stderr, command.stderr.0)?,
    })
}

fn start_capture(process: &mut dyn Process, stream: Stream, kind: StdioKind) -> std::io::Result<Option<Arc<CaptureSink>>> {
    let StdioKind::Capture(limit) = kind else {
        return Ok(None);
    };
    let sink = Arc::new(CaptureSink::new(limit));
    process.start_capture(stream, Arc::clone(&sink))?;
    Ok(Some(sink))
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
                // #[gamma::skip(cond.always_false, relational.ge_to_gt, tag = "timeout", reason = "The mutant never stops a child that runs until killed, or pauses zero time at the deadline, so fake time stops and the test hangs. The exact-time tests also reject it.")]
                } else if deadline.is_some_and(|deadline| now >= deadline) {
                    // #[gamma::skip(option.some_to_none, tag = "timeout", reason = "The mutant never stops a child that runs until killed, so the test hangs.")]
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
                // #[gamma::skip(cond.always_false, relational.ge_to_gt, tag = "timeout", reason = "The mutant never kills a child that ignores the stop request, or pauses zero time at the kill time, so fake time stops and the test hangs. The exact-time tests also reject it.")]
                if kill_at.is_some_and(|kill_at| now >= kill_at) {
                    // #[gamma::skip(assign_value.default, tag = "equivalent", reason = "The default of an option is None.")]
                    *kill_at = None;
                    process.kill()?;
                }
            }
        }

        // Wake at the next deadline or kill time, so that no stop comes late.
        let next = match stop {
            None => deadline,
            Some((_, kill_at)) => kill_at,
        };
        let pause = next.map_or(POLL_INTERVAL, |next| next.saturating_duration_since(now).min(POLL_INTERVAL));
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "The mutant makes a wait loop never end, so the test times out.")]
        platform.pause(pause);
    }
}

/// Waits up to `grace_period` for the captured streams to close.
///
/// A grace period too long for the clock has no limit, as in `wait`.
fn wait_for_streams(platform: &dyn Platform, sinks: &Sinks, grace_period: Duration) {
    let clock = platform.clock();
    let until = clock.instant().checked_add(grace_period);
    // #[gamma::skip(logical.and_remove_right, tag = "timeout", reason = "The mutant makes a wait loop never end, so the test times out.")]
    // #[gamma::skip(logical.and_to_or, tag = "timeout", reason = "The mutant waits out the grace period after the streams close, and forever for an unlimited grace period, so the test hangs. The exact-time tests also reject it.")]
    // #[gamma::skip(relational.lt_to_le, tag = "timeout", reason = "The mutant pauses zero time at the end of the grace period, so fake time stops and the test hangs.")]
    while !sinks.all_done() && until.is_none_or(|until| clock.instant() < until) {
        let pause = until.map_or(POLL_INTERVAL, |until| {
            until.saturating_duration_since(clock.instant()).min(POLL_INTERVAL)
        });
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "The mutant makes a wait loop never end, so the test times out.")]
        platform.pause(pause);
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::mpsc;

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
        TerminateAndKill,
        /// The child exits at once, and the kill of the rest of the tree fails.
        CleanupKill,
        /// The child exits only on the third poll after a kill.
        SlowKill,
        /// No thread for a stream starts.
        StartThread,
    }

    #[derive(Debug)]
    struct Failing {
        fault: Fault,
        control: ClockControl,
        clock: SimpleClock,
        kills: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Failing {
        fn new(fault: Fault) -> Self {
            let control = ClockControl::new();
            let clock = control.to_simple_clock();
            Self {
                fault,
                control,
                clock,
                kills: Arc::default(),
            }
        }

        fn kills(&self) -> usize {
            self.kills.load(std::sync::atomic::Ordering::Relaxed)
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
                polls_after_kill: None,
                kills: Arc::clone(&self.kills),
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
        polls_after_kill: Option<usize>,
        kills: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl FailingProcess {
        fn start_thread(&self) -> io::Result<()> {
            if self.fault == Fault::StartThread {
                return Err(io::Error::from(io::ErrorKind::OutOfMemory));
            }
            Ok(())
        }
    }

    impl Process for FailingProcess {
        fn start_stdin(&mut self, _bytes: Vec<u8>) -> io::Result<()> {
            self.start_thread()
        }

        fn start_capture(&mut self, _stream: Stream, _sink: Arc<CaptureSink>) -> io::Result<()> {
            self.start_thread()
        }

        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            if self.fault == Fault::TryWait {
                return Err(io::Error::other("wait failed"));
            }
            if let Some(polls) = &mut self.polls_after_kill {
                *polls += 1;
                self.exited = *polls >= 3;
            }
            if self.fault == Fault::CleanupKill {
                return Ok(Some(ExitStatus::from_code(0)));
            }
            Ok(self.exited.then_some(ExitStatus::from_signal(9)))
        }

        fn terminate(&mut self) -> io::Result<()> {
            if matches!(self.fault, Fault::Terminate | Fault::TerminateAndKill) {
                return Err(io::Error::other("terminate failed"));
            }
            Ok(())
        }

        fn kill(&mut self) -> io::Result<()> {
            if matches!(self.fault, Fault::Kill | Fault::TerminateAndKill | Fault::CleanupKill) {
                return Err(io::Error::other("kill failed"));
            }
            self.kills.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if self.fault == Fault::SlowKill {
                self.polls_after_kill.get_or_insert(0);
            } else {
                self.exited = true;
            }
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

    #[test]
    fn absolute_working_dir_does_not_need_parent_dir() {
        let dir = if cfg!(windows) { "C:\\work" } else { "/work" };
        let error = run(&Failing::new(Fault::CurrentDir), &timed().current_dir(dir)).unwrap_err();
        // The run starts, so it fails only at the deadline.
        assert_eq!(error.kind(), ErrorKind::TimedOut);
    }

    #[test]
    fn terminate_and_kill_failure_is_io_error() {
        let error = run(&Failing::new(Fault::TerminateAndKill), &timed()).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Io);
    }

    #[test]
    fn failed_cleanup_kill_is_io_error() {
        let error = run(&Failing::new(Fault::CleanupKill), &Command::new("tool")).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Io);
        assert!(error.message().starts_with("`tool` could not stop the rest of its process tree"));
    }

    #[test]
    fn stream_thread_failure_kills_the_tree_and_is_io_error() {
        // The first thread to start is the stdin writer, then the stdout
        // reader, then the stderr reader.
        let commands = [
            Command::new("tool").stdin(crate::Stdin::bytes("in")),
            Command::new("tool"),
            Command::new("tool").stdout(crate::Stdio::null()),
        ];
        for command in commands {
            let platform = Failing::new(Fault::StartThread);
            let error = run(&platform, &command).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::Io);
            assert!(error.message().starts_with("`tool` could not start the threads for its streams"));
            assert_eq!(platform.kills(), 1);
        }
    }

    #[test]
    fn deadline_between_polls_is_not_missed() {
        let fake = crate::FakeLauncher::new();
        fake.respond("tool", crate::FakeResponse::new().runs_for(Duration::from_millis(8)));
        let command = Command::new("tool").timeout(Duration::from_millis(5));
        let (result, elapsed) = fake_run(&fake, &command);
        assert_eq!(result.unwrap_err().kind(), ErrorKind::TimedOut);
        // The stop request goes out at 5 ms, and the next poll sees the exit.
        assert_eq!(elapsed, Duration::from_millis(5) + POLL_INTERVAL);
    }

    #[test]
    fn short_grace_period_is_not_extended() {
        let fake = crate::FakeLauncher::new();
        let response = crate::FakeResponse::new().runs_for(Duration::from_mins(1)).ignores_terminate();
        fake.respond("tool", response);
        let command = Command::new("tool")
            .timeout(Duration::from_millis(5))
            .grace_period(Duration::from_millis(3));
        let (result, elapsed) = fake_run(&fake, &command);
        assert_eq!(result.unwrap_err().kind(), ErrorKind::TimedOut);
        // The kill goes out at 8 ms, and the next poll sees the exit.
        assert_eq!(elapsed, Duration::from_millis(8) + POLL_INTERVAL);
    }

    #[test]
    fn short_stream_grace_period_is_not_extended() {
        let fake = crate::FakeLauncher::new();
        fake.respond("tool", crate::FakeResponse::new().keeps_output_open());
        let command = Command::new("tool").grace_period(Duration::from_millis(5));
        let (_, elapsed) = fake_run(&fake, &command);
        assert_eq!(elapsed, Duration::from_millis(5));
    }

    /// A platform whose child exits at once and closes stdout after `close_after` of fake time.
    #[derive(Debug)]
    struct LateClose {
        control: ClockControl,
        clock: SimpleClock,
        start: Instant,
        close_after: Duration,
        sink: Arc<std::sync::Mutex<Option<Arc<CaptureSink>>>>,
    }

    impl Platform for LateClose {
        fn is_windows(&self) -> bool {
            false
        }

        fn parent_env(&self) -> Vec<EnvVar> {
            vec![("PATH".into(), "/bin".into())]
        }

        fn current_dir(&self) -> io::Result<PathBuf> {
            Ok(PathBuf::from("/cwd"))
        }

        fn is_executable(&self, _path: &Path) -> bool {
            true
        }

        fn is_dir(&self, _path: &Path) -> bool {
            true
        }

        fn spawn(&self, _request: &SpawnRequest) -> io::Result<Box<dyn Process>> {
            Ok(Box::new(LateCloseProcess(Arc::clone(&self.sink))))
        }

        fn clock(&self) -> &SimpleClock {
            &self.clock
        }

        fn pause(&self, duration: Duration) {
            self.control.advance(duration);
            if self.clock.instant() - self.start >= self.close_after
                && let Some(sink) = self.sink.lock().unwrap().take()
            {
                sink.drain(io::empty());
            }
        }
    }

    struct LateCloseProcess(Arc<std::sync::Mutex<Option<Arc<CaptureSink>>>>);

    impl Process for LateCloseProcess {
        fn start_stdin(&mut self, _bytes: Vec<u8>) -> io::Result<()> {
            Ok(())
        }

        fn start_capture(&mut self, _stream: Stream, sink: Arc<CaptureSink>) -> io::Result<()> {
            *self.0.lock().unwrap() = Some(sink);
            Ok(())
        }

        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            Ok(Some(ExitStatus::from_code(0)))
        }

        fn terminate(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn kill(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn unlimited_grace_period_waits_for_streams() {
        let control = ClockControl::new();
        let clock = control.to_simple_clock();
        let platform = LateClose {
            start: clock.instant(),
            control,
            clock,
            close_after: Duration::from_mins(1),
            sink: Arc::default(),
        };
        let command = Command::new("tool").stderr(crate::Stdio::null()).grace_period(Duration::MAX);
        let output = run(&platform, &command).unwrap();
        assert!(output.stdout().is_complete());
        assert_eq!(platform.clock.instant() - platform.start, Duration::from_mins(1));
    }

    #[test]
    fn tree_is_killed_once_after_grace_period() {
        let platform = Failing::new(Fault::SlowKill);
        let error = run(&platform, &timed()).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TimedOut);
        // One kill at the end of the grace period, and one after the main child exits.
        assert_eq!(platform.kills(), 2);
    }

    /// Runs `command` on `fake` and returns the error and the fake time that the run used.
    fn fake_run(fake: &crate::FakeLauncher, command: &Command) -> (Result<Output, Error>, Duration) {
        let clock = fake.clock_control().to_simple_clock();
        let start = clock.instant();
        let result = run(fake.platform().as_ref(), command);
        (result, clock.instant() - start)
    }

    #[test]
    fn stop_request_is_sent_at_the_deadline() {
        let fake = crate::FakeLauncher::new();
        fake.respond("tool", crate::FakeResponse::new().runs_for(Duration::from_mins(1)));
        let (result, elapsed) = fake_run(&fake, &timed());
        assert_eq!(result.unwrap_err().kind(), ErrorKind::TimedOut);
        // The child stops at the deadline, and the next poll sees the exit.
        assert_eq!(elapsed, Duration::from_secs(1) + POLL_INTERVAL);
    }

    #[test]
    fn kill_is_sent_at_the_end_of_the_grace_period() {
        let fake = crate::FakeLauncher::new();
        let response = crate::FakeResponse::new().runs_for(Duration::from_mins(1)).ignores_terminate();
        fake.respond("tool", response);
        let command = timed().grace_period(Duration::from_secs(1));
        let (result, elapsed) = fake_run(&fake, &command);
        assert_eq!(result.unwrap_err().kind(), ErrorKind::TimedOut);
        assert_eq!(elapsed, Duration::from_secs(2) + POLL_INTERVAL);
    }

    #[test]
    fn open_streams_get_exactly_the_grace_period() {
        let fake = crate::FakeLauncher::new();
        fake.respond("tool", crate::FakeResponse::new().keeps_output_open());
        let command = Command::new("tool").grace_period(Duration::from_secs(1));
        let (result, elapsed) = fake_run(&fake, &command);
        assert!(!result.unwrap().stdout().is_complete());
        assert_eq!(elapsed, Duration::from_secs(1));
    }

    /// A platform whose child stops only on a stop request. Its first poll
    /// waits until another thread has cancelled the token.
    #[derive(Debug)]
    struct CancelledElsewhere {
        control: ClockControl,
        clock: SimpleClock,
        channels: std::sync::Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
    }

    impl Platform for CancelledElsewhere {
        fn is_windows(&self) -> bool {
            false
        }

        fn parent_env(&self) -> Vec<EnvVar> {
            vec![("PATH".into(), "/bin".into())]
        }

        fn current_dir(&self) -> io::Result<PathBuf> {
            Ok(PathBuf::from("/cwd"))
        }

        fn is_executable(&self, _path: &Path) -> bool {
            true
        }

        fn is_dir(&self, _path: &Path) -> bool {
            true
        }

        fn spawn(&self, _request: &SpawnRequest) -> io::Result<Box<dyn Process>> {
            let (polled, cancelled) = self.channels.lock().unwrap().take().expect("one spawn");
            Ok(Box::new(CancelledElsewhereProcess {
                polled,
                cancelled,
                polls: 0,
                terminated: false,
            }))
        }

        fn clock(&self) -> &SimpleClock {
            &self.clock
        }

        fn pause(&self, duration: Duration) {
            self.control.advance(duration);
        }
    }

    struct CancelledElsewhereProcess {
        polled: mpsc::Sender<()>,
        cancelled: mpsc::Receiver<()>,
        polls: usize,
        terminated: bool,
    }

    impl Process for CancelledElsewhereProcess {
        fn start_stdin(&mut self, _bytes: Vec<u8>) -> io::Result<()> {
            Ok(())
        }

        fn start_capture(&mut self, _stream: Stream, sink: Arc<CaptureSink>) -> io::Result<()> {
            sink.drain(io::empty());
            Ok(())
        }

        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            self.polls += 1;
            if self.polls == 1 {
                self.polled.send(()).unwrap();
                self.cancelled.recv().unwrap();
            }
            if self.terminated {
                return Ok(Some(ExitStatus::from_signal(15)));
            }
            // A supervisor that misses the cancellation still ends, and the test fails.
            Ok((self.polls > 100).then_some(ExitStatus::from_code(0)))
        }

        fn terminate(&mut self) -> io::Result<()> {
            self.terminated = true;
            Ok(())
        }

        fn kill(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn token_cancelled_on_another_thread_stops_a_running_child() {
        let token = crate::CancelToken::new();
        let observer = token.clone();
        let command = Command::new("tool").cancel_token(&token);

        let result = std::thread::scope(|scope| {
            // The channels and the platform live inside the scope, so a run that
            // ends early drops the senders before the scope waits for the helper.
            let (polled_tx, polled_rx) = mpsc::channel();
            let (cancelled_tx, cancelled_rx) = mpsc::channel();
            let control = ClockControl::new();
            let platform = CancelledElsewhere {
                clock: control.to_simple_clock(),
                control,
                channels: std::sync::Mutex::new(Some((polled_tx, cancelled_rx))),
            };
            scope.spawn(move || {
                // Cancel only after the run has started to wait for the child.
                if polled_rx.recv().is_ok() {
                    token.cancel();
                    let _ignored = cancelled_tx.send(());
                }
            });
            run(&platform, &command)
        });

        let error = result.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Cancelled);
        assert_eq!(error.output().unwrap().status().signal(), Some(15));
        assert!(observer.is_cancelled());
    }
}
