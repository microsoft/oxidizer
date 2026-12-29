// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runs the commands of [`azure_identity::Executor`] with [`offspring`].

use std::ffi::OsStr;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
#[cfg(windows)]
use std::os::windows::process::ExitStatusExt;
use std::{io, process};

use anyspawn::Spawner;
use offspring::{CancelToken, CaptureLimit, Command, ErrorKind, Launcher, Stdio};

/// The most bytes kept of a stream. Unlike [`process::Command::output`], the
/// capture is bounded: a process that left the container can keep a pipe open
/// and write to it after [`run`] returns, and Offspring keeps reading it.
///
/// 16 MiB is a policy ceiling, not a measured requirement or an Azure limit.
/// Credential commands print a few KiB of JSON, so it leaves a wide margin
/// while it bounds the memory a command can hold.
const MAX_OUTPUT: usize = 16 << 20;

/// Keeps the first [`MAX_OUTPUT`] bytes of a stream and counts the rest.
const CAPTURE: CaptureLimit = CaptureLimit::new(MAX_OUTPUT, 0);

/// Runs `program` with `args` on the blocking pool of `spawner`.
///
/// The child runs in its own process tree container. When the child exits, the
/// processes still in the container stop; a process that left it, for example
/// with `setsid` on Unix, keeps running. If the returned future is dropped
/// before the child exits, the container is cancelled too, and its processes
/// stop asynchronously. A future that is kept but no longer polled is not
/// cancelled. No timeout applies otherwise.
///
/// If stdout or stderr was not read completely, for example because a process
/// outside the container kept a pipe open, or if it is longer than
/// [`MAX_OUTPUT`], the partial output is discarded and an error is returned.
pub(crate) async fn run(spawner: &Spawner, launcher: Launcher, program: &OsStr, args: &[&OsStr]) -> io::Result<process::Output> {
    let token = CancelToken::new();
    // Error messages show the command line. The arguments can hold credential
    // details such as a tenant, so they are redacted.
    let command = args
        .iter()
        .fold(Command::new(program), Command::secret_arg)
        .stdout(Stdio::capture_with(CAPTURE))
        .stderr(Stdio::capture_with(CAPTURE))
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

/// Converts the output. A stream that was not read completely or that is too
/// long is an error, because a truncated token response must not be parsed as
/// a valid one.
fn into_std_output(output: &offspring::Output) -> io::Result<process::Output> {
    // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "The stream name only labels the error, and FakeLauncher cannot leave stderr incomplete without stdout.")]
    for (name, captured) in [("stdout", output.stdout()), ("stderr", output.stderr())] {
        if !captured.is_complete() {
            return Err(io::Error::other(IncompleteOutputError::new(name)));
        }
        if captured.is_truncated() {
            return Err(io::Error::other(OutputTooLongError::new(name, MAX_OUTPUT)));
        }
    }
    Ok(process::Output {
        status: into_std_status(output.status()),
        stdout: output.stdout().to_bytes(),
        stderr: output.stderr().to_bytes(),
    })
}

/// A stream of the command was not read to its end.
#[ohno::error]
#[display("the {stream} of the command was not read completely")]
struct IncompleteOutputError {
    stream: &'static str,
}

/// A stream of the command is longer than the capture limit.
#[ohno::error]
#[display("the {stream} of the command is longer than {limit} bytes")]
struct OutputTooLongError {
    stream: &'static str,
    limit: usize,
}

#[cfg(unix)]
fn into_std_status(status: offspring::ExitStatus) -> process::ExitStatus {
    // A wait status holds the low 8 bits of an exit code in bits 8 to 15, or a
    // signal number in bits 0 to 6.
    const EXIT_CODE_MASK: i32 = 0xff;
    const EXIT_CODE_SHIFT: u32 = 8;
    const SIGNAL_MASK: i32 = 0x7f;

    let raw = status.code().map_or_else(
        || status.signal().unwrap_or_default() & SIGNAL_MASK,
        |code| (code & EXIT_CODE_MASK) << EXIT_CODE_SHIFT,
    );
    process::ExitStatus::from_raw(raw)
}

#[cfg(windows)]
fn into_std_status(status: offspring::ExitStatus) -> process::ExitStatus {
    // Windows has no signals, so only a status made with `from_signal`, for
    // example by a fake launcher, has no exit code. Report the generic failure
    // code 1 for it.
    const NO_CODE_EXIT_CODE: u32 = 1;

    process::ExitStatus::from_raw(status.code().map_or(NO_CODE_EXIT_CODE, i32::cast_unsigned))
}

/// Converts an Offspring error to an I/O error. A program or working directory
/// that Offspring does not find is [`io::ErrorKind::NotFound`]; other errors
/// keep the kind of their I/O error source.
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
    use ohno::ErrorExt;

    use super::*;

    fn inner_error<E: std::error::Error + 'static>(error: &io::Error) -> &E {
        error.get_ref().unwrap().downcast_ref::<E>().unwrap()
    }

    async fn run_fake(fake: &FakeLauncher, args: &[&str]) -> io::Result<process::Output> {
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        run(&Spawner::new_tokio(None), Launcher::fake(fake), OsStr::new("tool"), &args).await
    }

    #[tokio::test]
    async fn returns_status_and_output_of_the_command() {
        let fake = FakeLauncher::new();
        fake.set_parent_env([("PATH", "/test/bin")]);
        fake.respond("tool", FakeResponse::new().stdout("out").stderr("err").exit_code(3));

        let output = run_fake(&fake, &["/C", "cd /bin && az account"]).await.unwrap();

        assert_eq!(output.status.code(), Some(3));
        assert_eq!(output.stdout, b"out");
        assert_eq!(output.stderr, b"err");
        let invocation = &fake.invocations()[0];
        assert_eq!(invocation.program(), OsStr::new("tool"));
        assert_eq!(invocation.args(), ["/C", "cd /bin && az account"]);
        assert_eq!(invocation.env_var("PATH"), Some(OsStr::new("/test/bin")));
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
    async fn hides_the_arguments_in_errors() {
        let fake = FakeLauncher::new();
        fake.remove_program("tool");

        let error = run_fake(&fake, &["--tenant", "contoso"]).await.unwrap_err();

        assert_eq!(
            error.get_ref().unwrap().downcast_ref::<offspring::Error>().unwrap().kind(),
            ErrorKind::ProgramNotFound
        );
        let message = error.to_string();
        assert!(!message.contains("contoso"), "{message}");
    }

    #[tokio::test]
    async fn keeps_the_kind_of_a_spawn_error() {
        let fake = FakeLauncher::new();
        fake.respond("tool", FakeResponse::new().fails_to_spawn(io::ErrorKind::PermissionDenied));

        let error = run_fake(&fake, &[]).await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[tokio::test]
    async fn rejects_output_longer_than_the_limit() {
        let fake = FakeLauncher::new();
        fake.respond("tool", FakeResponse::new().stdout(vec![b'x'; MAX_OUTPUT]));
        assert_eq!(run_fake(&fake, &[]).await.unwrap().stdout.len(), MAX_OUTPUT);

        let fake = FakeLauncher::new();
        fake.respond("tool", FakeResponse::new().stdout(vec![b'x'; MAX_OUTPUT + 1]));
        let error = run_fake(&fake, &[]).await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::Other);
        let inner = inner_error::<OutputTooLongError>(&error);
        assert_eq!((inner.stream, inner.limit), ("stdout", MAX_OUTPUT));
        assert_names_stream_and_limit(&inner.message(), "stdout");
    }

    #[tokio::test]
    async fn rejects_error_output_longer_than_the_limit() {
        let fake = FakeLauncher::new();
        fake.respond("tool", FakeResponse::new().stderr(vec![b'x'; MAX_OUTPUT]));
        assert_eq!(run_fake(&fake, &[]).await.unwrap().stderr.len(), MAX_OUTPUT);

        let fake = FakeLauncher::new();
        fake.respond("tool", FakeResponse::new().stderr(vec![b'x'; MAX_OUTPUT + 1]));
        let error = run_fake(&fake, &[]).await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::Other);
        let inner = inner_error::<OutputTooLongError>(&error);
        assert_eq!((inner.stream, inner.limit), ("stderr", MAX_OUTPUT));
        assert_names_stream_and_limit(&inner.message(), "stderr");
    }

    fn assert_names_stream_and_limit(message: &str, stream: &str) {
        assert!(message.contains(stream), "{message}");
        assert!(message.contains(&MAX_OUTPUT.to_string()), "{message}");
    }

    #[test]
    fn dropping_the_future_before_the_launch_cancels_the_command() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let spawner = Spawner::new_tokio(runtime.handle().clone());
        let fake = FakeLauncher::new();
        fake.respond("tool", FakeResponse::new());

        runtime.block_on(async {
            // The only blocking thread runs this job until it is released, so
            // the command waits in the queue behind it.
            let (release, released) = std::sync::mpsc::channel::<()>();
            let blocker = tokio::task::spawn_blocking(move || released.recv());
            let mut future = Box::pin(run(&spawner, Launcher::fake(&fake), OsStr::new("tool"), &[]));
            let polled = std::future::poll_fn(|cx| std::task::Poll::Ready(future.as_mut().poll(cx))).await;
            assert!(polled.is_pending());

            drop(future);
            release.send(()).unwrap();
            blocker.await.unwrap().unwrap();
            // The queue is first in, first out, so the command has run once this job runs.
            tokio::task::spawn_blocking(|| ()).await.unwrap();
        });

        assert!(fake.invocations().is_empty());
    }

    #[tokio::test]
    async fn rejects_output_that_was_not_read_completely() {
        let fake = FakeLauncher::new();
        fake.respond("tool", FakeResponse::new().stdout("partial").keeps_output_open());

        let error = run_fake(&fake, &[]).await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::Other);
        let inner = inner_error::<IncompleteOutputError>(&error);
        assert_eq!(inner.stream, "stdout");
        assert!(inner.message().contains("stdout"), "{}", inner.message());
    }
}
