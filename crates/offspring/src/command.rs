// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::env::{EnvBase, EnvChange};
use crate::{CancelToken, CaptureLimit};

/// How the child gets its stdin.
///
/// The default is [`Stdin::null`].
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Stdin(pub(crate) StdinKind);

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) enum StdinKind {
    #[default]
    Null,
    Inherit,
    Bytes(Vec<u8>),
}

impl Stdin {
    /// The child reads end of file at once.
    #[must_use]
    pub const fn null() -> Self {
        Self(StdinKind::Null)
    }

    /// The child reads the stdin of the parent.
    #[must_use]
    pub const fn inherit() -> Self {
        Self(StdinKind::Inherit)
    }

    /// The child reads `bytes`, then end of file.
    ///
    /// Use this for secrets instead of arguments. Other processes can read the
    /// arguments of a process. Offspring never shows these bytes in messages.
    #[must_use]
    pub fn bytes(bytes: impl Into<Vec<u8>>) -> Self {
        Self(StdinKind::Bytes(bytes.into()))
    }
}

impl fmt::Debug for Stdin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            StdinKind::Null => f.write_str("Stdin::null"),
            StdinKind::Inherit => f.write_str("Stdin::inherit"),
            StdinKind::Bytes(bytes) => write!(f, "Stdin::bytes(<{} bytes>)", bytes.len()),
        }
    }
}

/// What Offspring does with an output stream of the child.
///
/// The default is [`Stdio::capture`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stdio(pub(crate) StdioKind);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StdioKind {
    Null,
    Inherit,
    Capture(CaptureLimit),
}

impl Stdio {
    /// Discards the stream.
    #[must_use]
    pub const fn null() -> Self {
        Self(StdioKind::Null)
    }

    /// Sends the stream to the matching stream of the parent.
    #[must_use]
    pub const fn inherit() -> Self {
        Self(StdioKind::Inherit)
    }

    /// Captures the stream with the default [`CaptureLimit`].
    #[must_use]
    pub fn capture() -> Self {
        Self::capture_with(CaptureLimit::default())
    }

    /// Captures the stream within `limit`.
    #[must_use]
    pub const fn capture_with(limit: CaptureLimit) -> Self {
        Self(StdioKind::Capture(limit))
    }
}

impl Default for Stdio {
    fn default() -> Self {
        Self::capture()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Arg {
    pub(crate) value: OsString,
    pub(crate) secret: bool,
}

/// A description of one run of a child process.
///
/// A `Command` holds data only. It starts nothing. A
/// [`Launcher`](crate::Launcher) runs it, and you can run the same `Command`
/// more than once.
///
/// Offspring passes the arguments directly to the program. No shell expands
/// them.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use offspring::{Command, Stdin};
///
/// let command = Command::new("git")
///     .args(["fetch", "origin"])
///     .current_dir("/repo")
///     .env_remove("GIT_DIR")
///     .stdin(Stdin::null())
///     .timeout(Duration::from_secs(60));
/// assert_eq!(command.to_string(), "git fetch origin");
/// ```
#[derive(Clone)]
pub struct Command {
    pub(crate) program: OsString,
    pub(crate) args: Vec<Arg>,
    pub(crate) env_base: EnvBase,
    pub(crate) env_changes: Vec<EnvChange>,
    pub(crate) current_dir: Option<PathBuf>,
    pub(crate) stdin: Stdin,
    pub(crate) stdout: Stdio,
    pub(crate) stderr: Stdio,
    pub(crate) timeout: Option<Duration>,
    pub(crate) grace_period: Duration,
    pub(crate) cancel: Option<CancelToken>,
    pub(crate) allow_scripts: bool,
}

impl Command {
    /// The default time that a process tree gets to exit after a stop request.
    pub const DEFAULT_GRACE_PERIOD: Duration = Duration::from_secs(2);

    /// Creates a command for `program`.
    ///
    /// A bare name, such as `git`, is searched in the `PATH` of the child. A
    /// name that contains a path separator is a path.
    #[must_use]
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        Self {
            program: program.as_ref().to_owned(),
            args: Vec::new(),
            env_base: EnvBase::Inherit,
            env_changes: Vec::new(),
            current_dir: None,
            stdin: Stdin::null(),
            stdout: Stdio::capture(),
            stderr: Stdio::capture(),
            timeout: None,
            grace_period: Self::DEFAULT_GRACE_PERIOD,
            // #[gamma::skip(option.none_to_some, tag = "equivalent", reason = "A default token is never cancelled, so it stops nothing.")]
            cancel: None,
            allow_scripts: false,
        }
    }

    /// Returns the program as you gave it to [`new`](Self::new).
    #[must_use]
    pub fn program(&self) -> &OsStr {
        &self.program
    }

    /// Adds an argument.
    #[must_use]
    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(Arg {
            value: arg.as_ref().to_owned(),
            secret: false,
        });
        self
    }

    /// Adds arguments.
    #[must_use]
    pub fn args(self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Self {
        args.into_iter().fold(self, Self::arg)
    }

    /// Adds an argument that messages show as `***`.
    ///
    /// Other processes on the host can still read the argument. Prefer
    /// [`Stdin::bytes`] for secrets when the program supports it.
    #[must_use]
    pub fn secret_arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(Arg {
            value: arg.as_ref().to_owned(),
            secret: true,
        });
        self
    }

    /// Sets the environment variable `name` to `value`.
    #[must_use]
    pub fn env(mut self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.env_changes
            .push(EnvChange::Set(name.as_ref().to_owned(), value.as_ref().to_owned()));
        self
    }

    /// Removes the environment variable `name`.
    #[must_use]
    pub fn env_remove(mut self, name: impl AsRef<OsStr>) -> Self {
        self.env_changes.push(EnvChange::Remove(name.as_ref().to_owned()));
        self
    }

    /// Starts the child with no environment variables.
    ///
    /// This also removes the changes that you added before. Use
    /// [`env_inherit`](Self::env_inherit) to copy selected variables from the
    /// parent.
    #[must_use]
    pub fn env_clear(mut self) -> Self {
        self.env_base = EnvBase::Clear;
        self.env_changes.clear();
        self
    }

    /// Copies the environment variable `name` from the parent, if the parent has it.
    #[must_use]
    pub fn env_inherit(mut self, name: impl AsRef<OsStr>) -> Self {
        self.env_changes.push(EnvChange::Inherit(name.as_ref().to_owned()));
        self
    }

    /// Sets the working directory of the child.
    ///
    /// A relative program path is relative to this directory.
    #[must_use]
    pub fn current_dir(mut self, dir: impl AsRef<Path>) -> Self {
        self.current_dir = Some(dir.as_ref().to_owned());
        self
    }

    /// Sets how the child gets its stdin.
    #[must_use]
    pub fn stdin(mut self, stdin: Stdin) -> Self {
        self.stdin = stdin;
        self
    }

    /// Sets what Offspring does with the stdout of the child.
    #[must_use]
    pub const fn stdout(mut self, stdout: Stdio) -> Self {
        self.stdout = stdout;
        self
    }

    /// Sets what Offspring does with the stderr of the child.
    #[must_use]
    pub const fn stderr(mut self, stderr: Stdio) -> Self {
        self.stderr = stderr;
        self
    }

    /// Stops the process tree if it runs longer than `timeout`.
    ///
    /// The run then returns an [`ErrorKind::TimedOut`](crate::ErrorKind::TimedOut) error.
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Sets the time that the process tree gets to exit after a stop request.
    ///
    /// On Unix, a stop request sends `SIGTERM` to the tree, and Offspring
    /// kills the tree after this time. Windows has no graceful stop for a job
    /// object, so Offspring kills the tree at once. On every platform,
    /// Offspring also waits this long for output streams to close after the
    /// child exits.
    #[must_use]
    pub const fn grace_period(mut self, grace_period: Duration) -> Self {
        self.grace_period = grace_period;
        self
    }

    /// Stops the process tree when `token` is cancelled.
    ///
    /// The run then returns an [`ErrorKind::Cancelled`](crate::ErrorKind::Cancelled) error.
    #[must_use]
    pub fn cancel_token(mut self, token: &CancelToken) -> Self {
        self.cancel = Some(token.clone());
        self
    }

    /// Lets a program name without an extension resolve to a `.bat` or `.cmd`
    /// script on Windows.
    ///
    /// Use this for tools that install a script, such as `az` and `npm`. A
    /// name that already has an extension, such as `az.cmd`, resolves without
    /// this option. The standard library escapes the arguments of scripts. If
    /// an argument cannot be escaped safely, the run fails. On other
    /// platforms, this has no effect.
    #[must_use]
    pub const fn allow_scripts(mut self) -> Self {
        self.allow_scripts = true;
        self
    }
}

impl AsRef<Self> for Command {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl fmt::Display for Command {
    /// Writes the command line, with secret arguments shown as `***`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_word(f, &self.program)?;
        for arg in &self.args {
            f.write_str(" ")?;
            if arg.secret {
                f.write_str("***")?;
            } else {
                write_word(f, &arg.value)?;
            }
        }
        Ok(())
    }
}

impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Command")
            .field("command_line", &self.to_string())
            .field("current_dir", &self.current_dir)
            .field("stdin", &self.stdin)
            .field("stdout", &self.stdout)
            .field("stderr", &self.stderr)
            .field("timeout", &self.timeout)
            .field("grace_period", &self.grace_period)
            .finish_non_exhaustive()
    }
}

fn write_word(f: &mut fmt::Formatter<'_>, word: &OsStr) -> fmt::Result {
    let text = word.to_string_lossy();
    if text.is_empty() || text.chars().any(|c| c.is_whitespace() || c == '"' || c == '\'') {
        write!(f, "{text:?}")
    } else {
        f.write_str(&text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_quotes_words_and_hides_secrets() {
        let command = Command::new("tool")
            .arg("plain")
            .arg("two words")
            .arg("")
            .arg("say \"hi\"")
            .arg("a\"b")
            .arg("it's")
            .secret_arg("hunter2");
        assert_eq!(command.to_string(), r#"tool plain "two words" "" "say \"hi\"" "a\"b" "it's" ***"#);
    }

    /// A writer that fails after `budget` writes.
    struct Budget(usize);

    impl fmt::Write for Budget {
        fn write_str(&mut self, _text: &str) -> fmt::Result {
            self.0 = self.0.checked_sub(1).ok_or(fmt::Error)?;
            Ok(())
        }
    }

    #[test]
    fn display_passes_on_writer_errors() {
        let command = Command::new("tool").arg("plain").secret_arg("hunter2");
        let write = |budget| fmt::write(&mut Budget(budget), format_args!("{command}"));
        // Each part of `tool plain ***` is one write, so a smaller budget fails.
        for budget in 0..5 {
            write(budget).unwrap_err();
        }
        write(5).unwrap();
    }

    #[test]
    fn debug_hides_secrets_and_stdin_bytes() {
        let command = Command::new("tool")
            .secret_arg("hunter2")
            .env("TOKEN", "hunter3")
            .stdin(Stdin::bytes("hunter4"));
        let debug = format!("{command:?}");
        assert!(!debug.contains("hunter"));
        assert!(debug.contains("<7 bytes>"));
    }

    #[test]
    fn stdin_debug_names_each_mode() {
        assert_eq!(format!("{:?}", Stdin::null()), "Stdin::null");
        assert_eq!(format!("{:?}", Stdin::inherit()), "Stdin::inherit");
        assert_eq!(Stdin::default(), Stdin::null());
    }

    #[test]
    fn env_clear_discards_earlier_changes() {
        let command = Command::new("tool").env("A", "1").env_clear().env_inherit("PATH");
        assert_eq!(command.env_base, EnvBase::Clear);
        assert!(command.env_changes == vec![EnvChange::Inherit("PATH".into())]);
    }

    #[test]
    fn defaults_capture_output_and_have_no_timeout() {
        let command = Command::new("tool");
        assert_eq!(command.program(), "tool");
        assert_eq!(command.stdout, Stdio::default());
        assert_eq!(command.stderr, Stdio::capture());
        assert_eq!(command.timeout, None);
        assert_eq!(command.grace_period, Command::DEFAULT_GRACE_PERIOD);
        assert!(!command.allow_scripts);
        assert!(command.allow_scripts().allow_scripts);
    }
}
