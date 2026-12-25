# Offspring design

Offspring runs child processes and supervises them. A child process is a
program that your program starts. Offspring makes sure that each child, and
every process that the child starts, stops when your program says so.

## Problem

Our build tools, CLIs, and services start many child processes, such as
`git`, `gh`, `az`, `cargo`, `rustc`, PowerShell, and benchmark workers. A
survey of our repositories found at least seven separate process supervisors.
Each one solves a part of the same problem:

- `cargo-gamma-process` in `microsoft/ox-tools` contains process trees and
  limits memory.
- `cargo-each` in `microsoft/ox-tools` and `metabench` in this repository use
  `command-group`. `process-wrap` now replaces `command-group`.
- An internal Azure CLI client has its own job object and process group code.
  It stops the tree on a timeout and limits the response size.
- Other internal tools use `process-wrap` directly, or call `taskkill /T` to
  stop a tree. Some have no timeout at all.

The same problems occur in each of these crates:

1. `Child::kill` stops only the direct child. Grandchildren continue to run.
   They also keep the output pipes open, so the parent waits forever.
2. A child can start a grandchild before the parent puts the child in a
   container. On Windows, `az.cmd` starts Python this way.
3. If the parent reads only one output pipe, the other pipe can fill up. Then
   the child stops and waits. Windows pipe buffers are about 64 KiB.
4. A child can write more output than the parent can keep in memory.
5. On Windows, `Command::new("cargo")` searches the directory of the running
   executable before `PATH`. Scripts such as `az.cmd` need special argument
   quoting (CVE-2024-24576).
6. The parent `cargo` sets variables such as `CARGO_*` and `RUSTFLAGS`, and
   these variables change how child tools work. Secrets in arguments appear in
   logs.
7. A missing program and a missing working directory both report `NotFound`.
8. Tests cannot use real processes. Each crate wrote its own fake runner.

## Goals

- One API that solves the problems above for all of our crates.
- Correct behavior by default. The caller does not have to know about job
  objects, process groups, or pipe buffers.
- A public fake, so that consumers can test their code without processes.
- No `unsafe` code in this crate.

## Non-goals

- A shell. Offspring passes arguments directly to the program. It does not
  expand wildcards, variables, or pipes.
- A sandbox. Containment stops processes. It does not protect the host from a
  hostile program.
- Interactive terminals (PTY) and detached daemons.

## API overview

```rust,ignore
use std::time::Duration;
use offspring::Launcher;

let output = Launcher::new()
    .cmd("git")
    .args(["status", "--porcelain"])
    .current_dir("/repo")
    .timeout(Duration::from_secs(30))
    .run()?
    .ensure_success()?;
println!("{}", output.stdout().to_string_lossy());
```

The main types are:

- `Command` describes one run as data: the program, the arguments, the
  environment, the working directory, stdin, the output modes, the timeout, and
  the cancellation token. A `Command` does not start anything. You can run it
  more than once.
- `Launcher` runs a `Command` and returns an `Output`. `Launcher::new` uses the
  operating system. `Launcher::fake` uses a `FakeLauncher` (feature
  `test-util`). `Launcher::run` takes a `Command` or a reference to one.
- `BoundCommand` is a `Command` together with the `Launcher` that runs it.
  `Launcher::cmd` creates it, so that one expression can build and run a
  command. It has the builder methods of `Command`, which forward to them.
- `Output` holds the exit status and the captured stdout and stderr.
- `Captured` holds the bytes of one captured stream, inside its limits.
- `Error` has an `ErrorKind`. A timeout, a cancellation after the child
  started, and a failed exit also hold the partial `Output`.
- `CancelToken` stops a run from another thread.

## Run lifecycle

`Launcher::run` blocks until the run completes. It does these steps in this
sequence:

1. Make sure that the working directory exists. If it does not exist, the run
   fails with `ErrorKind::WorkingDirectoryNotFound`.
2. Calculate the full environment of the child from the environment policy.
3. Resolve the program to an absolute path in the `PATH` of that environment.
   See "Program resolution".
4. Start the child inside a new process tree container.
5. Start one thread for each piped stream: one writes stdin, and one reads each
   captured output stream. If a thread does not start, kill the tree, and the
   run fails with `ErrorKind::Io`.
6. Wait for the child to exit. While it waits, the supervisor checks the
   deadline and the cancellation token every 10 ms, and wakes at the deadline
   and at the kill time, so that no stop comes late.
7. If the deadline passes or the token is cancelled, ask the tree to stop. On
   Unix, this sends `SIGTERM`; wait for the grace period, then kill the tree.
   On Windows, the request kills the tree at once (see "Containment").
8. After the main child exits, kill the rest of the tree. If this kill fails,
   the run fails with `ErrorKind::Io`. A tree that is already empty is not a
   failure.
9. Wait for the output readers to finish. If a reader does not finish within
   the grace period, return what it captured and mark the stream as
   incomplete. This occurs when a process outside the container keeps a pipe
   open. The reader thread, the stdin writer thread, and their pipes then stay
   until that process closes the pipe. Offspring does not cancel them.
10. Return the `Output`, or an `Error` that holds the partial `Output`.

A `Launcher` keeps no state between runs. You can share one `Launcher` between
threads.

## Containment

The native platform uses `process-wrap` 11.

- On Windows, the child starts suspended. `process-wrap` assigns it to a new job
  object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (the `KillOnDrop` wrapper),
  and then resumes it. The child cannot start a process outside the job before
  the assignment. If the parent exits, even without destructors, the job
  handle closes and the job kills the tree.
- On Unix, the child starts in a new process group. The child calls `setpgid`
  before `exec`, so the program never runs outside the group. A process that
  calls `setsid` leaves the group. Offspring does not stop such a process.
- If the supervisor panics, the native process kills the tree when it drops.

Offspring always stops the whole tree in its container, including
grandchildren. A process that left the container is not part of the tree, so a
successful run does not prove that no descendant still runs. Only the end of
the run depends on the main child: when the main child exits, Offspring kills
the rest of the tree (step 8), and does not wait for the descendants to exit
first. The job object wrapper of `process-wrap` reports an exit only when the
job is empty, and its process group wrapper reports nothing once the group has
no member, for example after the main child joins another group. So on Windows
and on Unix platforms other than Linux, Android, and FreeBSD, Offspring asks
the main child directly. A descendant that keeps running, or a main child that
leaves its group, then cannot hang the run.

A process group ID can be reused after the group leader is reaped. If Offspring
sent the final kill after that point, the kill could reach an unrelated group.
On Linux, Android, and FreeBSD, Offspring uses `waitid` with `WNOWAIT`. It sees
the exit of the main child but keeps it unreaped, kills the group, and then
reaps the main child. Other Unix platforms, such as macOS, have no `waitid` in
`nix`. There, Offspring kills the group immediately after it reaps the main
child, and sends no second kill. A very short window remains on these
platforms.

If the container cannot be created, the spawn fails. Offspring never runs a
child without a container.

A graceful stop request sends `SIGTERM` to the process group on Unix. Windows
has no graceful stop for a job object, so the request kills the tree at once.

## Output capture

Each stream has one of three modes: `Stdio::Null`, `Stdio::Inherit`, or
`Stdio::Capture`. Capture is the default for stdout and stderr. Null is the
default for stdin.

A `CaptureLimit` has two parts: a head size and a tail size. The buffer keeps
the first bytes up to the head size. After the head is full, it keeps the last
bytes up to the tail size. It counts all bytes. Memory use stays within the
limit while the child runs. The default limit keeps 4 MiB of head and 64 KiB
of tail. The tail usually holds the error message, so it is useful for errors.

`Captured::to_string_lossy` puts a marker in the gap between the head and the
tail. The marker gives the number of bytes that were not kept.

All captured streams are read at the same time, on separate threads. This
prevents the deadlock of a full pipe.

## Program resolution

Offspring resolves the program before the spawn, and passes an absolute path to
the operating system. These rules apply:

- If the program contains a path separator, it is a path. A relative path is
  relative to the working directory of the command. If the command has no
  working directory, the path is relative to the working directory of the
  parent.
- On Windows, a root-relative path, such as `\tools\tool.exe`, gets the drive
  of that working directory. A drive-relative path, such as `C:tool.exe`, is
  relative to that working directory if it names the same drive. For another
  drive, the working directory of the child on that drive is not known, so
  Offspring does not use the path. Offspring also does not use a
  drive-relative path when the path or the working directory is not valid
  Unicode. The same rules apply to `PATH` entries. An
  extended-length working directory, such as `\\?\C:\work`, keeps its prefix.
- On Windows, the standard library starts `<file>.exe` instead of a file
  without the `.exe` extension when both exist. Offspring does not select
  such a file, so that the file it resolves is the file that runs.
- Otherwise, Offspring searches the `PATH` entries of the child environment, in
  sequence. It skips empty entries. A relative entry is relative to the working
  directory of the child. On Windows, a `;` inside double quotes is part of the
  entry, as in `std::env::split_paths`. It does not search the directory of the
  running executable or the working directory.
- On Windows, a name without an extension gets the extensions `.exe` and
  `.com`. It gets the script extensions `.cmd` and `.bat` only if you call
  `Command::allow_scripts`. A name that already has an extension, such as
  `az.cmd`, needs no opt-in. The standard library escapes the arguments of
  scripts. If an argument cannot be escaped safely, the spawn fails.
- On Unix, a candidate must be a regular file that this process may execute.
  The check uses the effective user and group IDs, as `exec` does, so a file
  with execute bits that the caller cannot run is skipped, and the search
  continues with the next `PATH` entry.
- If no file is found, the run fails with `ErrorKind::ProgramNotFound`.

## Environment policy

Offspring always gives the child a complete, explicit environment. The policy
has a base and a list of changes:

- The base is `inherit` (default) or `clear`.
- `Command::env_inherit(name)` copies one variable from the parent when the base
  is `clear`.
- `Command::env(name, value)` sets a variable.
- `Command::env_remove(name)` removes a variable.

The changes apply in the sequence that you add them. On Windows, variable names
are not case sensitive. Offspring compares them with a one-to-one Unicode
uppercase mapping, so `ä_token` matches `Ä_TOKEN` and `ᾀ_TOKEN` matches
`ᾈ_TOKEN`, but `straße` does not match `STRASSE`. A part of a name that is
not valid Unicode, such as an unpaired surrogate, matches only itself.

## Stdin and secrets

`Stdin::bytes` sends bytes to the child on a separate thread, then closes
stdin. Use it for secrets, because other processes can read arguments.
`Command::secret_arg` adds an argument that `Display` and errors show as
`***`. Offspring never shows environment values or stdin bytes. Offspring does
not redact what the child writes: a `Failed` error message contains the end of
stderr as the child wrote it. Do not use `ensure_success` messages in logs if
the child can print a secret. `Debug` of `Captured`, and so of `Output` and
`Error`, shows the sizes of the captured streams and not their bytes, which
can be large or hold secrets. Read the bytes with the `Captured` accessors.

## Errors

`Launcher::run` returns `Err` only when the run itself fails:

| `ErrorKind` | Meaning |
| --- | --- |
| `ProgramNotFound` | No file for the program was found. |
| `WorkingDirectoryNotFound` | The working directory does not exist. |
| `Spawn` | The operating system did not start the child. |
| `Io` | A thread for a stream did not start, a wait or stop operation failed after the spawn, or the rest of the tree could not be killed. |
| `TimedOut` | The deadline passed. The error holds the partial `Output`. |
| `Cancelled` | The token was cancelled. If the child had started, the error holds the partial `Output`. |
| `Failed` | Returned by `Output::ensure_success` for a non-zero exit. |

Every error message contains the redacted command line. A `Failed` error also
contains the end of stderr. `TimedOut` and `Failed` errors hold the `Output`,
and so does a `Cancelled` error when the child had started. A token that is
already cancelled stops the run before the spawn, and that error holds no
`Output`. An `Io` error does not hold one either: after a failed wait the exit
status is not known, and a failed kill of the rest of the tree returns before
the output is complete.

## Testing

The supervisor uses two private traits, `Platform` and `Process`. The native
platform implements them with real processes. The fake platform implements them
with scripted responses and a controlled `tick` clock.

`FakeLauncher` is the public form of the fake platform. It is available with
the `test-util` feature. You tell it how each program responds: the exit code,
the output, how long the child runs, and whether the child ignores a graceful
stop. It records each invocation with the resolved program, the arguments, the
environment, the working directory, stdin, and the stop signals that the tree
received. Time moves only when the supervisor waits, so tests are deterministic
and fast.

`tests/native.rs` is an exception to the repository rule against tests that
spawn processes. Offspring exists to contain processes that misbehave, so these
tests start real ones: a child that hangs past its timeout, a child that floods
its output, a child that does not read stdin, and a child that leaves a
grandchild behind that holds the output pipe open. The child is the test
executable itself, started again with a role for an ignored helper test. Each
helper child stops on its own after 30 seconds, so a broken kill slows a test
down but leaves no process behind. The tests check outcomes, such as the error
kind and a complete capture, and not elapsed time.

The native process splits into two parts. `ContainedProcess` decides the order
of the lifecycle steps: when to poll the leader, stop or kill the tree, and
reap the leader, and how to retry after an error. `NativeContainer` only
forwards each step to `process-wrap` and the operating system. Unit tests drive
`ContainedProcess` with a scripted container that records each call and returns
scripted results, so the lifecycle rules are tested without a real process.

The native module is still excluded from coverage. Each host runs only its own
platform branches, and the error branches need a host that fails to spawn,
wait, or kill. The module only forwards calls to `process-wrap` and the
standard library.

## Why process-wrap

We compared three options:

- Write our own Windows and Unix code, as `cargo-gamma-unsafe` and the internal
  Azure CLI client do. This needs a large amount of `unsafe` code for each
  platform.
- Use `duct`, `subprocess`, or `wait-timeout`. These crates do not contain
  process trees.
- Use `process-wrap` 11. It is maintained, and it supports job objects with
  suspended assignment and process groups, for both blocking code and Tokio.
  Its `nix` and `windows` versions match the versions that the workspace uses.

We chose `process-wrap`. Offspring adds the parts that `process-wrap` does not
have: the fake, bounded capture, timeouts, cancellation, program resolution,
the environment policy, and errors.

## Plan

This version has a blocking API. The next versions add these features:

1. An async API for Tokio, built on the same supervisor with the `process-wrap`
   Tokio frontend.
2. A `spawn` API that returns a handle for long-lived children, with a check
   that the child is ready, such as a port that accepts connections.
3. A concurrency limit for tools that run many commands.
4. An optional sealed container: Linux cgroups and Windows job limits, with
   memory limits. This moves the code from `cargo-gamma-unsafe`.

The first consumers to migrate are `cargo-each`, `metabench`, and the internal
tools that the survey found.
