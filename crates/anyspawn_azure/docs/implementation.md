# Azure runtime adapter implementation

`src/executor.rs` implements the credential executor on top of `offspring`.

## Launch and cancellation

`run` builds one `offspring::Command`. Every argument is a secret argument, so
offspring redacts it from error messages. stdin is null. stdout and stderr use
`CaptureLimit::new(MAX_OUTPUT, 0)`: offspring keeps the first 16 MiB of each
stream and counts the rest.

`run` passes `Launcher::run` to `Spawner::spawn_blocking`. A `CancelToken` is
attached to the command. The `CancelOnDrop` guard cancels it when the future of
`run` is dropped. If the job has not started yet, offspring does not launch the
command. If it runs, offspring cancels its container. After the job completes,
the cancellation has no effect.

## Output conversion

`into_std_output` rejects a stream that offspring did not read to its end
(`IncompleteOutputError`) or that is longer than the limit
(`OutputTooLongError`). Both are private `ohno` errors in an `io::Error` with
the kind `Other`. Then it converts the exit status:

- On Unix, `into_std_status` rebuilds a wait status from the exit code or the
  signal number. The core dump bit is never set.
- On Windows, a status without an exit code, which only a fake launcher can
  make, becomes exit code 1.

## Error mapping

`into_io_error` maps `ErrorKind::ProgramNotFound` and
`ErrorKind::WorkingDirectoryNotFound` to `io::ErrorKind::NotFound`. For other
errors, it keeps the kind of the `io::Error` source of the offspring error,
else `Other`. The offspring error stays the inner error, so a caller can
downcast it.

## Tests

The unit tests use `offspring::FakeLauncher`, so they start no process. Tokio's
blocking pool does not run under Miri, so only the drop guard test runs there.
