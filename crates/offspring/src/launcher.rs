// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::Arc;

use crate::platform::Platform;
use crate::{Command, Error, Output, native, supervisor};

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
/// ```no_run
/// use std::time::Duration;
///
/// use offspring::{Command, Launcher};
///
/// # fn main() -> Result<(), offspring::Error> {
/// let launcher = Launcher::new();
/// let output = launcher
///     .run(
///         &Command::new("cargo")
///             .arg("--version")
///             .timeout(Duration::from_secs(30)),
///     )?
///     .ensure_success()?;
/// println!("{}", output.stdout().to_string_lossy());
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
    /// The child runs in a new process tree container. When the run completes,
    /// no process of the tree is left running. A non-zero exit is not an error
    /// of this method. Use [`Output::ensure_success`] when a non-zero exit is a
    /// failure for you.
    ///
    /// # Errors
    ///
    /// Returns an error with an [`ErrorKind`](crate::ErrorKind) if the program
    /// or the working directory is not found, the child does not start, the
    /// timeout passes, or the cancellation token is cancelled.
    pub fn run(&self, command: &Command) -> Result<Output, Error> {
        supervisor::run(self.platform.as_ref(), command)
    }
}

impl Default for Launcher {
    /// Creates a launcher that runs commands on the operating system.
    fn default() -> Self {
        Self::new()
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
}
