// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runs the commands of [`azure_identity::Executor`] with [`offspring`].

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::{env, io, process};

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
///
/// If Offspring finds no executable file for `program`, `program_exists` tells
/// whether a file for it exists anyway, which [`process::Command`] reports as
/// [`io::ErrorKind::PermissionDenied`] rather than [`io::ErrorKind::NotFound`].
pub(crate) async fn run(
    spawner: &Spawner,
    launcher: Launcher,
    program: &OsStr,
    args: &[&OsStr],
    program_exists: impl FnOnce(&OsStr) -> bool,
) -> io::Result<process::Output> {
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
        .map_err(|error| into_io_error(error, || program_exists(program)))?;
    into_std_output(&output)
}

/// Returns the file that [`process::Command`] starts on Windows for a program
/// name in the system directories, which it searches before `PATH`.
///
/// Offspring searches only `PATH`, so without this a `cmd.exe` in an earlier
/// `PATH` entry would run instead of the system one, and a `PATH` without the
/// system directory would not find `cmd` at all. Returns `None` for a path, a
/// name not found there, or if `system_root` is not known.
#[cfg(any(windows, test))]
pub(crate) fn system_program(program: &OsStr, system_root: Option<&OsStr>, is_file: impl Fn(&Path) -> bool) -> Option<std::path::PathBuf> {
    let system_root = Path::new(system_root?);
    if program.is_empty() || has_separator(program, true) {
        return None;
    }
    let mut name = std::path::PathBuf::from(program);
    if name.extension().is_none() {
        name.set_extension("exe");
    }
    [system_root.join("System32"), system_root.to_path_buf()]
        .into_iter()
        .map(|dir| dir.join(&name))
        .find(|candidate| is_file(candidate))
}

/// Returns `true` if a file that the program can name exists, although
/// Offspring found no executable file for it.
///
/// [`process::Command`] then fails with [`io::ErrorKind::PermissionDenied`],
/// not [`io::ErrorKind::NotFound`]. A name without a separator is looked up in
/// each `PATH` entry; on Windows, `.exe` is added to a name without an extension.
pub(crate) fn program_exists(program: &OsStr, path: Option<&OsStr>, windows: bool, exists: impl Fn(&Path) -> bool) -> bool {
    if program.is_empty() {
        return false;
    }
    let mut names = vec![OsString::from(program)];
    if windows && Path::new(program).extension().is_none() {
        let mut exe = OsString::from(program);
        exe.push(".exe");
        names.push(exe);
    }
    if has_separator(program, windows) {
        return names.iter().any(|name| exists(Path::new(name)));
    }
    path.into_iter()
        .flat_map(env::split_paths)
        .filter(|dir| !dir.as_os_str().is_empty())
        .any(|dir| names.iter().any(|name| exists(&dir.join(name))))
}

/// Returns `true` if `program` is a path rather than a name to look up.
fn has_separator(program: &OsStr, windows: bool) -> bool {
    program
        .as_encoded_bytes()
        .iter()
        .any(|byte| *byte == b'/' || (windows && matches!(byte, b'\\' | b':')))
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
///
/// Offspring reports a program that exists but is not executable as not found,
/// so `program_exists` tells the two apart.
fn into_io_error(error: offspring::Error, program_exists: impl FnOnce() -> bool) -> io::Error {
    let kind = match error.kind() {
        ErrorKind::ProgramNotFound if program_exists() => io::ErrorKind::PermissionDenied,
        ErrorKind::ProgramNotFound | ErrorKind::WorkingDirectoryNotFound => io::ErrorKind::NotFound,
        _ => std::error::Error::source(&error)
            .and_then(|source| source.downcast_ref::<io::Error>())
            .map_or(io::ErrorKind::Other, io::Error::kind),
    };
    io::Error::new(kind, error)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn dropping_the_guard_cancels_the_command() {
        let token = CancelToken::new();
        drop(CancelOnDrop(token.clone()));

        assert!(token.is_cancelled());
    }

    fn root() -> &'static OsStr {
        OsStr::new(r"C:\Windows")
    }

    fn in_root(parts: &[&str]) -> PathBuf {
        parts.iter().fold(PathBuf::from(root()), |path, part| path.join(part))
    }

    #[test]
    fn system_program_prefers_the_system_directory() {
        let found = system_program(OsStr::new("cmd"), Some(root()), |_| true);

        assert_eq!(found, Some(in_root(&["System32", "cmd.exe"])));
    }

    #[test]
    fn system_program_falls_back_to_the_windows_directory() {
        let expected = in_root(&["cmd.exe"]);

        let found = system_program(OsStr::new("cmd"), Some(root()), |path| path == expected);

        assert_eq!(found, Some(expected));
    }

    #[test]
    fn system_program_keeps_an_extension() {
        let found = system_program(OsStr::new("tool.com"), Some(root()), |_| true);

        assert_eq!(found, Some(in_root(&["System32", "tool.com"])));
    }

    #[test]
    fn system_program_leaves_other_programs_to_path() {
        for program in ["", r"tools\cmd", "tools/cmd", "C:cmd"] {
            assert_eq!(system_program(OsStr::new(program), Some(root()), |_| true), None, "{program}");
        }
        assert_eq!(system_program(OsStr::new("cmd"), None, |_| true), None);
        assert_eq!(system_program(OsStr::new("cmd"), Some(root()), |_| false), None);
    }

    fn path_of(dirs: &[&str]) -> OsString {
        env::join_paths(dirs).unwrap()
    }

    #[test]
    fn program_exists_checks_a_path_as_is() {
        let exists = |path: &Path| path == Path::new("/bin/sh");

        assert!(program_exists(OsStr::new("/bin/sh"), None, false, exists));
        assert!(!program_exists(OsStr::new("/bin/bash"), None, false, exists));
    }

    #[test]
    fn program_exists_searches_each_path_entry() {
        let path = path_of(&["first", "", "second"]);
        let expected = Path::new("second").join("tool");
        let exists = |candidate: &Path| candidate == expected;

        assert!(program_exists(OsStr::new("tool"), Some(&path), false, exists));
        assert!(!program_exists(OsStr::new("tool"), None, false, exists));
        assert!(!program_exists(OsStr::new("other"), Some(&path), false, exists));
    }

    #[test]
    fn program_exists_skips_empty_path_entries() {
        let path = path_of(&["", "dir"]);

        assert!(!program_exists(OsStr::new("tool"), Some(&path), false, |candidate| candidate == Path::new("tool")));
    }

    #[test]
    fn program_exists_adds_exe_on_windows_only() {
        let path = path_of(&["dir"]);
        let expected = Path::new("dir").join("tool.exe");
        let exists = |candidate: &Path| candidate == expected;

        assert!(program_exists(OsStr::new("tool"), Some(&path), true, exists));
        assert!(!program_exists(OsStr::new("tool"), Some(&path), false, exists));
        assert!(!program_exists(OsStr::new("tool.com"), Some(&path), true, exists));
    }

    #[test]
    fn program_exists_uses_windows_separators_on_windows_only() {
        let exists = |candidate: &Path| candidate == Path::new(r"dir\tool.exe");

        assert!(program_exists(OsStr::new(r"dir\tool"), None, true, exists));
        assert!(!program_exists(OsStr::new(r"dir\tool"), None, false, exists));
        assert!(!program_exists(OsStr::new(""), Some(&path_of(&["dir"])), true, |_| true));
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
        run(&Spawner::new_tokio(None), Launcher::fake(fake), OsStr::new("tool"), &args, |_| {
            false
        })
        .await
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
    async fn reports_a_program_that_is_not_executable_as_permission_denied() {
        let fake = FakeLauncher::new();
        fake.remove_program("tool");

        let error = run(
            &Spawner::new_tokio(None),
            Launcher::fake(&fake),
            OsStr::new("tool"),
            &[],
            |program| program == "tool",
        )
        .await
        .unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            error.get_ref().unwrap().downcast_ref::<offspring::Error>().unwrap().kind(),
            ErrorKind::ProgramNotFound
        );
    }

    #[tokio::test]
    async fn checks_for_the_program_only_if_it_was_not_found() {
        let fake = FakeLauncher::new();
        fake.respond("tool", FakeResponse::new().fails_to_spawn(io::ErrorKind::NotFound));

        let error = run(&Spawner::new_tokio(None), Launcher::fake(&fake), OsStr::new("tool"), &[], |_| true)
            .await
            .unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::NotFound);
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
