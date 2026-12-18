// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runs the commands of [`azure_identity::Executor`] with [`offspring`].

use std::ffi::OsStr;
use std::{io, process};

use anyspawn::Spawner;
use offspring::{CancelToken, CaptureLimit, Command, ErrorKind, Launcher, Stdio};

/// Keeps every byte of a stream, as [`process::Command::output`] does.
const CAPTURE_ALL: CaptureLimit = CaptureLimit::new(usize::MAX, 0);

/// Runs `program` with `args` on the blocking pool of `spawner`.
///
/// The child runs in its own process tree container, and the whole tree stops
/// when the child exits. If the returned future is dropped before the child
/// exits, for example because a credential timed out, the tree stops too.
///
/// If stdout or stderr was not read completely, for example because a process
/// outside the container kept a pipe open, the partial output is discarded and
/// an error is returned.
pub(crate) async fn run(spawner: &Spawner, launcher: Launcher, program: &OsStr, args: &[&OsStr]) -> io::Result<process::Output> {
    let token = CancelToken::new();
    let command = Command::new(program)
        .args(args)
        .stdout(Stdio::capture_with(CAPTURE_ALL))
        .stderr(Stdio::capture_with(CAPTURE_ALL))
        .cancel_token(&token);
    let _cancel_on_drop = CancelOnDrop(token);

    let output = spawner
        .spawn_blocking(move || launcher.run(&command))
        .await
        .map_err(io::Error::other)?
        .map_err(into_io_error)?;
    into_std_output(&output)
}

/// Cancels the token when the future that runs the command is dropped.
///
/// After the run completes, the cancellation has no effect.
struct CancelOnDrop(CancelToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Converts the output, rejecting a stream that was not read completely.
fn into_std_output(output: &offspring::Output) -> io::Result<process::Output> {
    // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "The stream name only labels the error, and FakeLauncher cannot leave stderr incomplete without stdout.")]
    for (name, captured) in [("stdout", output.stdout()), ("stderr", output.stderr())] {
        if !captured.is_complete() {
            return Err(io::Error::other(format!("the {name} of the command was not read completely")));
        }
    }
    Ok(process::Output {
        status: into_std_status(output.status()),
        stdout: output.stdout().to_bytes(),
        stderr: output.stderr().to_bytes(),
    })
}

#[cfg(unix)]
fn into_std_status(status: offspring::ExitStatus) -> process::ExitStatus {
    use std::os::unix::process::ExitStatusExt;

    // A wait status holds an exit code in bits 8 to 15 and a signal in bits 0 to 6.
    let raw = status
        .code()
        .map_or_else(|| status.signal().unwrap_or_default() & 0x7f, |code| (code & 0xff) << 8);
    process::ExitStatus::from_raw(raw)
}

#[cfg(windows)]
fn into_std_status(status: offspring::ExitStatus) -> process::ExitStatus {
    use std::os::windows::process::ExitStatusExt;

    // Windows has no signals, so a child that a signal stopped reports exit code 1.
    process::ExitStatus::from_raw(status.code().map_or(1, i32::cast_unsigned))
}

/// Converts an Offspring error to the I/O error that [`process::Command::output`]
/// returns for the same failure.
fn into_io_error(error: offspring::Error) -> io::Error {
    let kind = match error.kind() {
        ErrorKind::ProgramNotFound | ErrorKind::WorkingDirectoryNotFound => io::ErrorKind::NotFound,
        _ => std::error::Error::source(&error)
            .and_then(|source| source.downcast_ref::<io::Error>())
            .map_or(io::ErrorKind::Other, io::Error::kind),
    };
    io::Error::new(kind, error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_the_guard_cancels_the_command() {
        let token = CancelToken::new();
        drop(CancelOnDrop(token.clone()));

        assert!(token.is_cancelled());
    }
}

// Miri cannot run tokio's blocking pool. `tests` keeps the drop guard, which
// cancels the command, under Miri.
#[cfg(test)]
#[cfg(not(miri))]
mod run_tests {
    use offspring::{FakeLauncher, FakeResponse, Stdin};

    use super::*;

    async fn run_fake(fake: &FakeLauncher, args: &[&str]) -> io::Result<process::Output> {
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        run(&Spawner::new_tokio(None), Launcher::fake(fake), OsStr::new("tool"), &args).await
    }

    #[tokio::test]
    async fn returns_status_and_output_of_the_command() {
        let fake = FakeLauncher::new();
        fake.respond("tool", FakeResponse::new().stdout("out").stderr("err").exit_code(3));

        let output = run_fake(&fake, &["/C", "cd /bin && az account"]).await.unwrap();

        assert_eq!(output.status.code(), Some(3));
        assert_eq!(output.stdout, b"out");
        assert_eq!(output.stderr, b"err");
        let invocation = &fake.invocations()[0];
        assert_eq!(invocation.args(), ["/C", "cd /bin && az account"]);
        assert_eq!(invocation.env_var("PATH"), Some(OsStr::new("/fake/bin")));
        assert_eq!(invocation.stdin_mode(), Stdin::null());
    }

    #[tokio::test]
    async fn keeps_output_beyond_the_default_capture_limit() {
        let len = CaptureLimit::DEFAULT_HEAD + CaptureLimit::DEFAULT_TAIL + 1;
        let fake = FakeLauncher::new();
        fake.respond("tool", FakeResponse::new().stdout(vec![b'x'; len]));

        let output = run_fake(&fake, &[]).await.unwrap();

        assert!(output.status.success());
        assert_eq!(output.stdout.len(), len);
    }

    #[tokio::test]
    async fn reports_a_signal_as_a_failure() {
        let fake = FakeLauncher::new();
        fake.respond("tool", FakeResponse::new().exit_signal(9));

        let status = run_fake(&fake, &[]).await.unwrap().status;

        assert!(!status.success());
        #[cfg(unix)]
        assert_eq!(std::os::unix::process::ExitStatusExt::signal(&status), Some(9));
        #[cfg(windows)]
        assert_eq!(status.code(), Some(1));
    }

    #[tokio::test]
    async fn reports_a_missing_program_as_not_found() {
        let fake = FakeLauncher::new();
        fake.remove_program("tool");

        let error = run_fake(&fake, &[]).await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            error.get_ref().unwrap().downcast_ref::<offspring::Error>().unwrap().kind(),
            ErrorKind::ProgramNotFound
        );
    }

    #[tokio::test]
    async fn keeps_the_kind_of_a_spawn_error() {
        let fake = FakeLauncher::new();
        fake.respond("tool", FakeResponse::new().fails_to_spawn(io::ErrorKind::PermissionDenied));

        let error = run_fake(&fake, &[]).await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[tokio::test]
    async fn rejects_output_that_was_not_read_completely() {
        let fake = FakeLauncher::new();
        fake.respond("tool", FakeResponse::new().stdout("partial").keeps_output_open());

        let error = run_fake(&fake, &[]).await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert_eq!(error.to_string(), "the stdout of the command was not read completely");
    }
}
