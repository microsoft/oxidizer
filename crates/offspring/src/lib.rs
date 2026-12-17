// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]

//! Child processes that stay contained, bounded, cancellable, and testable.
//!
//! Offspring runs child processes for build tools, command-line tools, and
//! services. It solves the problems that each program that starts processes
//! meets:
//!
//! - **The whole tree stops.** Each child runs in a new process tree container:
//!   a job object on Windows and a process group on Unix. The child is in the
//!   container before its program runs. When the run completes, Offspring
//!   kills every process of the tree that is still running.
//! - **Output stays bounded.** Offspring reads stdout and stderr at the same
//!   time, so a full pipe cannot block the child. Each stream keeps its first
//!   and last bytes within a [`CaptureLimit`].
//! - **Timeouts and cancellation.** A [`Command`] can have a timeout and a
//!   [`CancelToken`]. Offspring then asks the tree to stop, waits for a grace
//!   period, and kills the tree.
//! - **Predictable programs.** Offspring resolves a bare program name in the
//!   `PATH` of the child before the spawn. On Windows, it does not search the
//!   directory of the running executable, and it finds `.cmd` and `.bat`
//!   scripts only if you allow them.
//! - **Explicit environment.** The child gets a complete environment that you
//!   control. Messages never show environment values, stdin bytes, or
//!   secret arguments.
//! - **Clear errors.** An [`ErrorKind`] tells a missing program from a missing
//!   working directory, a failed spawn, a timeout, and a non-zero exit.
//! - **Testable.** With the `test-util` feature, `FakeLauncher` replaces the
//!   operating system in tests, with scripted responses and fake time.
//!
//! # Examples
//!
//! Run a program, stop it after 30 seconds, and fail on a non-zero exit:
//!
//! ```no_run
//! use std::time::Duration;
//!
//! use offspring::Launcher;
//!
//! # fn main() -> Result<(), offspring::Error> {
//! let output = Launcher::new()
//!     .cmd("git")
//!     .args(["status", "--porcelain"])
//!     .current_dir("/repo")
//!     .timeout(Duration::from_secs(30))
//!     .run()?
//!     .ensure_success()?;
//! println!("{}", output.stdout().to_string_lossy());
//! # Ok(())
//! # }
//! ```
//!
//! Send a secret on stdin instead of in an argument, and give the child only
//! the variables that it needs. A [`Command`] built apart from the launcher
//! runs with [`Launcher::run`]:
//!
//! ```no_run
//! use offspring::{Command, Launcher, Stdin};
//!
//! # fn main() -> Result<(), offspring::Error> {
//! # let token = String::new();
//! let command = Command::new("cargo")
//!     .args(["login", "--registry", "internal"])
//!     .env_clear()
//!     .env_inherit("PATH")
//!     .env_inherit("CARGO_HOME")
//!     .stdin(Stdin::bytes(token));
//! Launcher::new().run(&command)?.ensure_success()?;
//! # Ok(())
//! # }
//! ```
//!
//! # Testing
//!
//! Accept a [`Launcher`] in the code that runs commands. In tests, enable the
//! `test-util` feature and pass `Launcher::fake`. See `FakeLauncher` for an
//! example.

mod cancel;
mod capture;
mod command;
mod env;
mod error;
#[cfg(any(feature = "test-util", test))]
mod fake;
mod launcher;
mod native;
mod output;
mod platform;
mod resolve;
mod supervisor;

pub use cancel::CancelToken;
pub use capture::{CaptureLimit, Captured};
pub use command::{Command, Stdin, Stdio};
pub use error::{Error, ErrorKind};
#[cfg(any(feature = "test-util", test))]
#[cfg_attr(docsrs, doc(cfg(feature = "test-util")))]
pub use fake::{FakeInvocation, FakeLauncher, FakeResponse, FakeSignal};
pub use launcher::{BoundCommand, Launcher};
pub use output::{ExitStatus, Output};
