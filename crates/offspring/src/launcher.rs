// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::ffi::OsStr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::platform::Platform;
use crate::{CancelToken, Command, Error, Output, Stdin, Stdio, native, supervisor};

/// Runs [`Command`]s and supervises their process trees.
///
/// [`Launcher::new`] runs commands on the operating system. With the
/// `test-util` feature, `Launcher::fake` runs them on a `FakeLauncher`, so that
/// tests start no processes.
///
/// A `Launcher` keeps no state between runs. Clones share one platform, and you
/// can use a `Launcher` from many threads at the same time. Accept a
/// `Launcher` in the code that runs commands, so that tests can give it a fake.
///
/// # Examples
///
/// Build and run a command in one expression with [`Launcher::cmd`]:
///
/// ```no_run
/// use std::time::Duration;
///
/// use offspring::Launcher;
///
/// # fn main() -> Result<(), offspring::Error> {
/// let output = Launcher::new()
///     .cmd("cargo")
///     .arg("--version")
///     .timeout(Duration::from_secs(30))
///     .run()?
///     .ensure_success()?;
/// println!("{}", output.stdout().to_string_lossy());
/// # Ok(())
/// # }
/// ```
///
/// Run a [`Command`] that other code built:
///
/// ```no_run
/// use offspring::{Command, Launcher};
///
/// # fn main() -> Result<(), offspring::Error> {
/// let command = Command::new("cargo").arg("--version");
/// Launcher::new().run(&command)?.ensure_success()?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct Launcher {
    platform: Arc<dyn Platform>,
}

impl Launcher {
    /// Creates a launcher that runs commands on the operating system.
    #[must_use]
    pub fn new() -> Self {
        Self::with_platform(Arc::new(native::Native::new()))
    }

    pub(crate) fn with_platform(platform: Arc<dyn Platform>) -> Self {
        Self { platform }
    }

    /// Runs `command` and blocks until it completes.
    ///
    /// `command` is a [`Command`] or a reference to one.
    ///
    /// The child runs in a new process tree container. When the main child
    /// exits, Offspring kills every process that is still in the container. A
    /// process that left the container is not stopped. See "Containment" in
    /// the design document. A non-zero exit is not an error of this method.
    /// Use [`Output::ensure_success`] when a non-zero exit is a failure for
    /// you.
    ///
    /// # Errors
    ///
    /// Returns an error with an [`ErrorKind`](crate::ErrorKind) if the program
    /// or the working directory is not found, the child does not start, the
    /// timeout passes, or the cancellation token is cancelled. A failed wait,
    /// or a failed kill of the rest of the tree, returns
    /// [`ErrorKind::Io`](crate::ErrorKind::Io).
    pub fn run(&self, command: impl AsRef<Command>) -> Result<Output, Error> {
        supervisor::run(self.platform.as_ref(), command.as_ref())
    }

    /// Starts a [`BoundCommand`] for `program` that this launcher runs.
    ///
    /// See [`Command::new`] for how `program` is found.
    #[must_use]
    pub fn cmd(&self, program: impl AsRef<OsStr>) -> BoundCommand {
        BoundCommand {
            launcher: self.clone(),
            command: Command::new(program),
        }
    }
}

impl Default for Launcher {
    /// Creates a launcher that runs commands on the operating system.
    fn default() -> Self {
        Self::new()
    }
}

/// A [`Command`] together with the [`Launcher`] that runs it.
///
/// [`Launcher::cmd`] creates it. It has the builder methods of [`Command`], and
/// [`run`](Self::run) runs the command on the launcher.
#[derive(Clone, Debug)]
pub struct BoundCommand {
    launcher: Launcher,
    command: Command,
}

/// Defines `BoundCommand` methods that call the `Command` methods of the same name.
macro_rules! forward_to_command {
    ($($name:ident($($arg:ident: $ty:ty),*);)*) => {$(
        #[doc = concat!("Same as [`Command::", stringify!($name), "`].")]
        #[must_use]
        pub fn $name(self, $($arg: $ty),*) -> Self {
            Self {
                launcher: self.launcher,
                command: self.command.$name($($arg),*),
            }
        }
    )*};
}

impl BoundCommand {
    forward_to_command! {
        arg(arg: impl AsRef<OsStr>);
        args(args: impl IntoIterator<Item = impl AsRef<OsStr>>);
        secret_arg(arg: impl AsRef<OsStr>);
        env(name: impl AsRef<OsStr>, value: impl AsRef<OsStr>);
        env_remove(name: impl AsRef<OsStr>);
        env_clear();
        env_inherit(name: impl AsRef<OsStr>);
        current_dir(dir: impl AsRef<Path>);
        stdin(stdin: Stdin);
        stdout(stdout: Stdio);
        stderr(stderr: Stdio);
        timeout(timeout: Duration);
        grace_period(grace_period: Duration);
        cancel_token(token: &CancelToken);
        allow_scripts();
    }

    /// Returns the command that [`run`](Self::run) runs.
    #[must_use]
    pub fn command(&self) -> &Command {
        &self.command
    }

    /// Runs the command and blocks until it completes.
    ///
    /// Same as [`Launcher::run`] with this launcher and command.
    ///
    /// # Errors
    ///
    /// See [`Launcher::run`].
    pub fn run(&self) -> Result<Output, Error> {
        self.launcher.run(&self.command)
    }
}

impl AsRef<Command> for BoundCommand {
    fn as_ref(&self) -> &Command {
        &self.command
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_launcher_uses_operating_system() {
        // Creating the launcher starts nothing.
        let launcher = Launcher::default();
        assert!(format!("{launcher:?}").contains("Native"));
    }

    #[test]
    fn bound_command_builds_the_same_command() {
        let token = CancelToken::new();
        let bound = Launcher::new()
            .cmd("tool")
            .env_clear()
            .arg("a")
            .args(["b", "c"])
            .secret_arg("s")
            .env("SET", "1")
            .env_remove("GONE")
            .env_inherit("KEPT")
            .current_dir("/work")
            .stdin(Stdin::bytes("in"))
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .timeout(Duration::from_secs(5))
            .grace_period(Duration::from_secs(7))
            .cancel_token(&token)
            .allow_scripts();
        let expected = Command::new("tool")
            .env_clear()
            .arg("a")
            .args(["b", "c"])
            .secret_arg("s")
            .env("SET", "1")
            .env_remove("GONE")
            .env_inherit("KEPT")
            .current_dir("/work")
            .stdin(Stdin::bytes("in"))
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .timeout(Duration::from_secs(5))
            .grace_period(Duration::from_secs(7))
            .cancel_token(&token)
            .allow_scripts();

        let command = bound.command();
        assert_eq!(format!("{command:?}"), format!("{expected:?}"));
        assert!(command.args == expected.args);
        assert_eq!(command.env_base, expected.env_base);
        assert!(command.env_changes == expected.env_changes);
        assert!(command.allow_scripts);
        token.cancel();
        assert!(command.cancel.as_ref().is_some_and(CancelToken::is_cancelled));
    }
}
