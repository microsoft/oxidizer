// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! A fake platform for tests of code that runs commands.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use std::{fmt, io};

use tick::{ClockControl, SimpleClock};

use crate::capture::CaptureSink;
use crate::env::EnvVar;
use crate::platform::{Pipe, Platform, Process, SpawnRequest, Stream};
use crate::{CancelToken, ExitStatus, Launcher, Stdin};

/// The signal number that a fake child reports after a graceful stop.
const TERMINATED_SIGNAL: i32 = 15;

/// The signal number that a fake child reports after a kill.
const KILLED_SIGNAL: i32 = 9;

/// A fake operating system for tests.
///
/// A `FakeLauncher` starts no processes. You tell it how each program
/// responds, and you run commands through [`Launcher::fake`]. The fake records
/// each invocation, so that tests can make sure that the command was correct.
///
/// Time in the fake moves only when Offspring waits, so timeouts are
/// deterministic and take no real time. All runs on one `FakeLauncher` share
/// its clock, so a wait in one run also moves time for the others. For
/// deterministic timing, run commands on one `FakeLauncher` one at a time, or
/// give each thread its own `FakeLauncher`.
///
/// The fake uses the Unix rules for environment variable names, `PATH`
/// splitting, and program extensions. It joins paths and reads file names with
/// the `Path` rules of the host, so on Windows a `\` in a path is still a
/// separator. By default, the parent environment has `PATH=/fake/bin`, the
/// parent working directory is `/fake/cwd`, and every program and directory
/// exists.
///
/// # Examples
///
/// ```
/// use offspring::{FakeLauncher, FakeResponse, Launcher};
///
/// let fake = FakeLauncher::new();
/// fake.respond("git", FakeResponse::new().stdout("main\n"));
///
/// let launcher = Launcher::fake(&fake);
/// let output = launcher
///     .cmd("git")
///     .args(["branch", "--show-current"])
///     .run()
///     .unwrap();
///
/// assert_eq!(output.stdout().to_string_lossy(), "main\n");
/// assert_eq!(fake.invocations()[0].args(), ["branch", "--show-current"]);
/// ```
#[derive(Clone, Debug)]
pub struct FakeLauncher {
    state: Arc<FakeState>,
}

#[derive(Debug)]
struct FakeState {
    control: ClockControl,
    clock: SimpleClock,
    config: Mutex<FakeConfig>,
    invocations: Mutex<Vec<FakeInvocation>>,
}

struct FakeConfig {
    rules: Vec<Rule>,
    parent_env: Vec<EnvVar>,
    current_dir: PathBuf,
    missing_programs: Vec<OsString>,
    missing_dirs: Vec<PathBuf>,
}

impl fmt::Debug for FakeConfig {
    /// Shows variable names only, and no argument matchers, which can hold secrets.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeConfig")
            .field("rules", &format_args!("<{} responses>", self.rules.len()))
            .field("parent_env", &env_names(&self.parent_env))
            .field("current_dir", &self.current_dir)
            .field("missing_programs", &self.missing_programs)
            .field("missing_dirs", &self.missing_dirs)
            .finish()
    }
}

fn env_names(env: &[EnvVar]) -> Vec<&OsStr> {
    env.iter().map(|(name, _)| name.as_os_str()).collect()
}

struct Rule {
    program: OsString,
    args: Option<Vec<OsString>>,
    response: FakeResponse,
}

impl FakeLauncher {
    /// Creates a fake with no responses.
    ///
    /// A run of a program without a response fails with
    /// [`ErrorKind::Spawn`](crate::ErrorKind::Spawn).
    #[must_use]
    pub fn new() -> Self {
        let control = ClockControl::new();
        let clock = control.to_simple_clock();
        Self {
            state: Arc::new(FakeState {
                control,
                clock,
                config: Mutex::new(FakeConfig {
                    rules: Vec::new(),
                    parent_env: vec![("PATH".into(), "/fake/bin".into())],
                    current_dir: PathBuf::from("/fake/cwd"),
                    missing_programs: Vec::new(),
                    missing_dirs: Vec::new(),
                }),
                invocations: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Sets the response of `program` for any arguments.
    ///
    /// `program` matches the program as the command gives it, before
    /// resolution. A later response for the same program replaces this one.
    pub fn respond(&self, program: impl AsRef<OsStr>, response: FakeResponse) {
        self.add_rule(program.as_ref(), None, response);
    }

    /// Sets the response of `program` for exactly `args`.
    ///
    /// A response for exact arguments takes precedence over earlier responses
    /// for the same program.
    pub fn respond_to(&self, program: impl AsRef<OsStr>, args: impl IntoIterator<Item = impl AsRef<OsStr>>, response: FakeResponse) {
        let args = args.into_iter().map(|arg| arg.as_ref().to_owned()).collect();
        self.add_rule(program.as_ref(), Some(args), response);
    }

    /// Replaces the environment of the parent.
    pub fn set_parent_env(&self, env: impl IntoIterator<Item = (impl AsRef<OsStr>, impl AsRef<OsStr>)>) {
        self.config().parent_env = env
            .into_iter()
            .map(|(name, value)| (name.as_ref().to_owned(), value.as_ref().to_owned()))
            .collect();
    }

    /// Sets the working directory of the parent.
    pub fn set_current_dir(&self, dir: impl AsRef<Path>) {
        dir.as_ref().clone_into(&mut self.config().current_dir);
    }

    /// Makes every file with the name `name` not executable, so that resolution fails.
    pub fn remove_program(&self, name: impl AsRef<OsStr>) {
        self.config().missing_programs.push(name.as_ref().to_owned());
    }

    /// Makes `dir` not exist.
    pub fn remove_dir(&self, dir: impl AsRef<Path>) {
        self.config().missing_dirs.push(dir.as_ref().to_owned());
    }

    /// Returns the invocations so far, in the sequence that they started.
    #[must_use]
    pub fn invocations(&self) -> Vec<FakeInvocation> {
        lock(&self.state.invocations).clone()
    }

    /// Returns the control of the fake clock.
    ///
    /// Use it to read how much fake time the runs used.
    #[must_use]
    pub fn clock_control(&self) -> &ClockControl {
        &self.state.control
    }

    fn add_rule(&self, program: &OsStr, args: Option<Vec<OsString>>, response: FakeResponse) {
        self.config().rules.push(Rule {
            program: program.to_owned(),
            args,
            response,
        });
    }

    fn config(&self) -> MutexGuard<'_, FakeConfig> {
        lock(&self.state.config)
    }

    pub(crate) fn platform(&self) -> Arc<dyn Platform> {
        Arc::new(FakePlatform {
            state: Arc::clone(&self.state),
        })
    }
}

impl Default for FakeLauncher {
    fn default() -> Self {
        Self::new()
    }
}

impl Launcher {
    /// Creates a launcher that runs commands on `fake` instead of the operating system.
    #[must_use]
    pub fn fake(fake: &FakeLauncher) -> Self {
        Self::with_platform(fake.platform())
    }
}

/// How a fake program responds when it runs.
///
/// The default response exits with code 0 at once and writes nothing.
#[derive(Clone, Debug, Default)]
pub struct FakeResponse {
    status: Option<ExitStatus>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    runs_for: Duration,
    ignores_terminate: bool,
    keeps_output_open: bool,
    spawn_error: Option<io::ErrorKind>,
    cancel: Option<(CancelToken, Duration)>,
}

impl FakeResponse {
    /// Creates a response that exits with code 0 at once and writes nothing.
    #[must_use]
    // #[gamma::skip(fn_value.default, tag = "equivalent", reason = "The body already returns the default value.")]
    pub fn new() -> Self {
        Self::default()
    }

    /// Exits with `code`.
    #[must_use]
    pub const fn exit_code(mut self, code: i32) -> Self {
        self.status = Some(ExitStatus::from_code(code));
        self
    }

    /// Ends with the Unix signal `signal`.
    #[must_use]
    pub const fn exit_signal(mut self, signal: i32) -> Self {
        self.status = Some(ExitStatus::from_signal(signal));
        self
    }

    /// Writes `bytes` to stdout.
    #[must_use]
    pub fn stdout(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.stdout = bytes.into();
        self
    }

    /// Writes `bytes` to stderr.
    #[must_use]
    pub fn stderr(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.stderr = bytes.into();
        self
    }

    /// Exits after `duration` of fake time, if nothing stops it before.
    #[must_use]
    pub const fn runs_for(mut self, duration: Duration) -> Self {
        self.runs_for = duration;
        self
    }

    /// Ignores a graceful stop request. Only a kill stops it.
    #[must_use]
    pub const fn ignores_terminate(mut self) -> Self {
        self.ignores_terminate = true;
        self
    }

    /// Keeps stdout and stderr open after the child exits.
    ///
    /// This is how a descendant outside the container behaves when it keeps
    /// the pipes open. The captured streams are then incomplete.
    #[must_use]
    pub const fn keeps_output_open(mut self) -> Self {
        self.keeps_output_open = true;
        self
    }

    /// Fails to start with an I/O error of `kind`.
    #[must_use]
    pub const fn fails_to_spawn(mut self, kind: io::ErrorKind) -> Self {
        self.spawn_error = Some(kind);
        self
    }

    /// Cancels `token` after `after` of fake time, while the child runs.
    #[must_use]
    pub fn cancels(mut self, token: &CancelToken, after: Duration) -> Self {
        self.cancel = Some((token.clone(), after));
        self
    }
}

/// A stop request that a fake process tree received.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FakeSignal {
    /// A graceful stop request.
    Terminate,
    /// A kill.
    ///
    /// Offspring kills the rest of the tree after each run, so every
    /// invocation that started ends with a kill.
    Kill,
}

/// A record of one fake run.
///
/// `Debug` shows the number of arguments, the names of the variables, and the
/// number of stdin bytes, but not their values, which can be secrets. Use the
/// accessors to inspect the values.
#[derive(Clone, PartialEq, Eq)]
pub struct FakeInvocation {
    program: OsString,
    resolved: PathBuf,
    args: Vec<OsString>,
    env: Vec<EnvVar>,
    current_dir: Option<PathBuf>,
    stdin_pipe: Pipe,
    stdin: Vec<u8>,
    signals: Vec<FakeSignal>,
}

impl fmt::Debug for FakeInvocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeInvocation")
            .field("program", &self.program)
            .field("resolved", &self.resolved)
            .field("args", &format_args!("<{} arguments>", self.args.len()))
            .field("env", &env_names(&self.env))
            .field("current_dir", &self.current_dir)
            .field("stdin_pipe", &self.stdin_pipe)
            .field("stdin", &format_args!("<{} bytes>", self.stdin.len()))
            .field("signals", &self.signals)
            .finish()
    }
}

impl FakeInvocation {
    /// Returns the program as the command gave it.
    #[must_use]
    pub fn program(&self) -> &OsStr {
        &self.program
    }

    /// Returns the absolute path that the program resolved to.
    #[must_use]
    pub fn resolved_program(&self) -> &Path {
        &self.resolved
    }

    /// Returns the arguments.
    #[must_use]
    pub fn args(&self) -> &[OsString] {
        &self.args
    }

    /// Returns the complete environment of the child.
    #[must_use]
    pub fn env(&self) -> &[(OsString, OsString)] {
        &self.env
    }

    /// Returns the value of the environment variable `name` in the child.
    #[must_use]
    pub fn env_var(&self, name: impl AsRef<OsStr>) -> Option<&OsStr> {
        crate::env::get(&self.env, name.as_ref(), false)
    }

    /// Returns the working directory of the child, if the command set one.
    #[must_use]
    pub fn current_dir(&self) -> Option<&Path> {
        self.current_dir.as_deref()
    }

    /// Returns the bytes that the child got on stdin.
    #[must_use]
    pub fn stdin(&self) -> &[u8] {
        &self.stdin
    }

    /// Returns how the child got its stdin.
    ///
    /// This is [`Stdin::null`], [`Stdin::inherit`], or [`Stdin::bytes`] with
    /// the bytes that the child got, so that a test can tell an inherited stdin
    /// from an empty one.
    #[must_use]
    pub fn stdin_mode(&self) -> Stdin {
        match self.stdin_pipe {
            Pipe::Null => Stdin::null(),
            Pipe::Inherit => Stdin::inherit(),
            Pipe::Piped => Stdin::bytes(self.stdin.clone()),
        }
    }

    /// Returns the stop requests that the process tree received, in sequence.
    #[must_use]
    pub fn signals(&self) -> &[FakeSignal] {
        &self.signals
    }
}

#[derive(Debug)]
struct FakePlatform {
    state: Arc<FakeState>,
}

impl Platform for FakePlatform {
    fn is_windows(&self) -> bool {
        false
    }

    fn parent_env(&self) -> Vec<EnvVar> {
        lock(&self.state.config).parent_env.clone()
    }

    fn current_dir(&self) -> io::Result<PathBuf> {
        Ok(lock(&self.state.config).current_dir.clone())
    }

    fn is_executable(&self, path: &Path) -> bool {
        let config = lock(&self.state.config);
        path.file_name()
            .is_some_and(|name| !config.missing_programs.iter().any(|missing| missing == name))
    }

    fn is_dir(&self, path: &Path) -> bool {
        !lock(&self.state.config).missing_dirs.iter().any(|missing| missing == path)
    }

    fn spawn(&self, request: &SpawnRequest) -> io::Result<Box<dyn Process>> {
        let response = {
            let config = lock(&self.state.config);
            config
                .rules
                .iter()
                .rev()
                .find(|rule| rule.program == request.program && rule.args.as_ref().is_none_or(|args| *args == request.args))
                .map(|rule| rule.response.clone())
        };
        let Some(response) = response else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("the fake has no response for `{}`", request.program.to_string_lossy()),
            ));
        };
        if let Some(kind) = response.spawn_error {
            return Err(io::Error::from(kind));
        }

        let mut invocations = lock(&self.state.invocations);
        invocations.push(FakeInvocation {
            program: request.program.clone(),
            resolved: request.resolved.clone(),
            args: request.args.clone(),
            env: request.env.clone(),
            current_dir: request.current_dir.clone(),
            stdin_pipe: request.stdin,
            stdin: Vec::new(),
            signals: Vec::new(),
        });

        let start = self.state.clock.instant();
        Ok(Box::new(FakeProcess {
            state: Arc::clone(&self.state),
            index: invocations.len() - 1,
            exit_at: start.checked_add(response.runs_for),
            cancel_at: response.cancel.as_ref().and_then(|(_, after)| start.checked_add(*after)),
            exited: None,
            response,
        }))
    }

    fn clock(&self) -> &SimpleClock {
        &self.state.clock
    }

    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "The mutant makes a wait loop never end, so the test times out.")]
    fn pause(&self, duration: Duration) {
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "The mutant makes a wait loop never end, so the test times out.")]
        self.state.control.advance(duration);
    }
}

struct FakeProcess {
    state: Arc<FakeState>,
    index: usize,
    response: FakeResponse,
    exit_at: Option<Instant>,
    cancel_at: Option<Instant>,
    exited: Option<ExitStatus>,
}

impl FakeProcess {
    fn record(&self, update: impl FnOnce(&mut FakeInvocation)) {
        let mut invocations = lock(&self.state.invocations);
        let invocation = invocations
            .get_mut(self.index)
            .expect("spawn pushed this invocation, and the fake never removes one");
        update(invocation);
    }

    fn stop(&mut self, status: ExitStatus) {
        if self.exited.is_none() {
            self.exited = Some(status);
        }
    }
}

impl Process for FakeProcess {
    fn start_stdin(&mut self, bytes: Vec<u8>) -> io::Result<()> {
        self.record(|invocation| invocation.stdin = bytes);
        Ok(())
    }

    fn start_capture(&mut self, stream: Stream, sink: Arc<CaptureSink>) -> io::Result<()> {
        let bytes = match stream {
            Stream::Stdout => &self.response.stdout,
            Stream::Stderr => &self.response.stderr,
        };
        if self.response.keeps_output_open {
            sink.push(bytes);
        } else {
            sink.drain(bytes.as_slice());
        }
        Ok(())
    }

    // #[gamma::skip(fn_value.ok, tag = "timeout", reason = "The mutant makes a wait loop never end, so the test times out.")]
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let now = self.state.clock.instant();
        // A cancellation that is due after the child exits never happens, so
        // that it cannot reach a later run that shares the token.
        if let Some((token, _)) = &self.response.cancel
            && self.exited.is_none()
            && self
                .cancel_at
                .is_some_and(|cancel_at| now >= cancel_at && self.exit_at.is_none_or(|exit_at| cancel_at < exit_at))
        {
            token.cancel();
        }
        // #[gamma::skip(cond.always_false, cond.negate, option.is_none_to_is_some, tag = "timeout", reason = "The mutant makes a wait loop never end, so the test times out.")]
        if self.exited.is_none() && self.exit_at.is_some_and(|exit_at| now >= exit_at) {
            // #[gamma::skip(option.some_to_none, stmt.delete_assign, tag = "timeout", reason = "The mutant makes a wait loop never end, so the test times out.")]
            self.exited = Some(self.response.status.unwrap_or(ExitStatus::from_code(0)));
        }
        Ok(self.exited)
    }

    fn terminate(&mut self) -> io::Result<()> {
        self.record(|invocation| invocation.signals.push(FakeSignal::Terminate));
        if !self.response.ignores_terminate {
            self.stop(ExitStatus::from_signal(TERMINATED_SIGNAL));
        }
        Ok(())
    }

    fn kill(&mut self) -> io::Result<()> {
        self.record(|invocation| invocation.signals.push(FakeSignal::Kill));
        self.stop(ExitStatus::from_signal(KILLED_SIGNAL));
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // The fake keeps its state consistent at every step, so a panic in another
    // test thread does not make the data unusable.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(fake: &FakeLauncher, response: FakeResponse) -> Box<dyn Process> {
        fake.respond("tool", response);
        let request = SpawnRequest {
            program: "tool".into(),
            resolved: PathBuf::from("/fake/bin/tool"),
            args: Vec::new(),
            env: Vec::new(),
            current_dir: None,
            stdin: crate::platform::Pipe::Null,
            stdout: crate::platform::Pipe::Null,
            stderr: crate::platform::Pipe::Null,
        };
        fake.platform().spawn(&request).unwrap()
    }

    #[test]
    fn child_exits_at_its_exit_time() {
        let fake = FakeLauncher::new();
        let mut process = start(&fake, FakeResponse::new().exit_code(3).runs_for(Duration::from_secs(1)));
        fake.clock_control().advance(Duration::from_millis(999));
        assert_eq!(process.try_wait().unwrap(), None);
        fake.clock_control().advance(Duration::from_millis(1));
        assert_eq!(process.try_wait().unwrap(), Some(ExitStatus::from_code(3)));
    }

    #[test]
    fn token_is_cancelled_at_its_cancel_time() {
        let fake = FakeLauncher::new();
        let token = CancelToken::new();
        let response = FakeResponse::new()
            .runs_for(Duration::from_mins(1))
            .cancels(&token, Duration::from_secs(1));
        let mut process = start(&fake, response);
        fake.clock_control().advance(Duration::from_secs(1));
        process.try_wait().unwrap();
        assert!(token.is_cancelled());
    }

    #[test]
    fn token_is_not_cancelled_after_the_child_exits() {
        let fake = FakeLauncher::new();
        let token = CancelToken::new();
        // The child exits before the cancel time. The next poll sees both times passed.
        let response = FakeResponse::new()
            .runs_for(Duration::from_millis(1))
            .cancels(&token, Duration::from_millis(5));
        let mut process = start(&fake, response);
        fake.clock_control().advance(Duration::from_millis(10));
        assert_eq!(process.try_wait().unwrap(), Some(ExitStatus::from_code(0)));
        assert!(!token.is_cancelled());

        // At the same time, the exit comes first.
        let response = FakeResponse::new()
            .runs_for(Duration::from_millis(5))
            .cancels(&token, Duration::from_millis(5));
        let mut process = start(&fake, response);
        fake.clock_control().advance(Duration::from_millis(5));
        assert_eq!(process.try_wait().unwrap(), Some(ExitStatus::from_code(0)));
        assert!(!token.is_cancelled());

        // A child that a stop request ended does not cancel the token either.
        let token = CancelToken::new();
        let response = FakeResponse::new()
            .runs_for(Duration::from_mins(1))
            .cancels(&token, Duration::from_secs(1));
        let mut process = start(&fake, response);
        process.kill().unwrap();
        fake.clock_control().advance(Duration::from_secs(1));
        process.try_wait().unwrap();
        assert!(!token.is_cancelled());
    }

    #[test]
    fn first_stop_decides_the_status() {
        let fake = FakeLauncher::new();
        let mut process = start(&fake, FakeResponse::new().runs_for(Duration::from_secs(1)));
        process.terminate().unwrap();
        process.kill().unwrap();
        fake.clock_control().advance(Duration::from_secs(2));
        assert_eq!(process.try_wait().unwrap(), Some(ExitStatus::from_signal(TERMINATED_SIGNAL)));
    }
}
