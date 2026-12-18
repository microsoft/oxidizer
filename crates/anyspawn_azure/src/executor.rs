// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runs the commands of [`azure_identity::Executor`] with [`offspring`].

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::{io, process};

use anyspawn::Spawner;
use offspring::{CancelToken, CaptureLimit, Command, ErrorKind, Launcher, Stdio};

/// Keeps every byte of a stream, as [`process::Command::output`] does.
const CAPTURE_ALL: CaptureLimit = CaptureLimit::new(usize::MAX, 0);

/// Runs `program` with `args` on the blocking pool of `spawner`.
///
/// The child runs in its own process tree container, and the whole tree stops
/// when the child exits. If the returned future is dropped before the child
/// exits, for example because the caller of a credential stopped waiting for a
/// token, the tree stops too. No timeout applies otherwise.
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

/// Returns the file that [`process::Command`] starts on Windows for `program`,
/// or `None` if it finds none and reports [`io::ErrorKind::NotFound`].
///
/// Offspring selects files by other rules: it searches only `PATH`, and it
/// tries `.com` before `.exe`. So this finds the file first, and Offspring gets
/// a path with an extension, which it starts as given.
///
/// Like the standard library, a name is looked up in `System32`, then in the
/// Windows directory `system_root`, and then in each of `path_dirs`, and `.exe`
/// is added to a name without a dot. The directory of the application is not
/// searched. A path is used as given if it ends with `.exe` or if
/// `<path>.exe` does not exist; a path without an extension then gives `None`,
/// because Offspring would add one.
#[cfg(any(windows, test))]
pub(crate) fn windows_program(
    program: &OsStr,
    system_root: Option<&OsStr>,
    path_dirs: impl IntoIterator<Item = PathBuf>,
    exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let bytes = program.as_encoded_bytes();
    if bytes.is_empty() {
        return Some(PathBuf::from(program));
    }
    let name_start = bytes
        .iter()
        .rposition(|byte| matches!(byte, b'/' | b'\\' | b':'))
        .map(|index| index + 1);
    if let Some(name_start) = name_start {
        if bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".exe") {
            return Some(PathBuf::from(program));
        }
        let mut exe = std::ffi::OsString::from(program);
        exe.push(".exe");
        if exists(Path::new(&exe)) {
            return Some(PathBuf::from(exe));
        }
        return bytes[name_start..].contains(&b'.').then(|| PathBuf::from(program));
    }

    let mut name = std::ffi::OsString::from(program);
    if !bytes.contains(&b'.') {
        name.push(".exe");
    }
    let system_dirs = system_root.map(Path::new).map(|root| [root.join("System32"), root.to_path_buf()]);
    system_dirs
        .into_iter()
        .flatten()
        .chain(path_dirs)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(&name))
        .find(|candidate| exists(candidate))
}

/// Returns `true` if a file for `program` exists by the Unix rules, although
/// Offspring found no executable file for it.
///
/// [`process::Command`] then fails with [`io::ErrorKind::PermissionDenied`],
/// not [`io::ErrorKind::NotFound`]. A name without a `/` is looked up in each
/// of `path_dirs`.
#[cfg(any(not(windows), test))]
pub(crate) fn program_exists(program: &OsStr, path_dirs: impl IntoIterator<Item = PathBuf>, exists: impl Fn(&Path) -> bool) -> bool {
    if program.is_empty() {
        return false;
    }
    if program.as_encoded_bytes().contains(&b'/') {
        return exists(Path::new(program));
    }
    path_dirs
        .into_iter()
        .filter(|dir| !dir.as_os_str().is_empty())
        .any(|dir| exists(&dir.join(program)))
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

/// Converts the output. A stream that was not read completely is an error,
/// because a truncated token response must not be parsed as a valid one.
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

    fn dirs(dirs: &[&str]) -> Vec<PathBuf> {
        dirs.iter().map(PathBuf::from).collect()
    }

    fn find(program: &str, path_dirs: &[&str], files: &[PathBuf]) -> Option<PathBuf> {
        windows_program(OsStr::new(program), Some(root()), dirs(path_dirs), |path| {
            files.iter().any(|file| file == path)
        })
    }

    #[test]
    fn windows_program_searches_system_directories_before_path() {
        let system32 = in_root(&["System32", "cmd.exe"]);
        let windows = in_root(&["cmd.exe"]);
        let on_path = Path::new("bin").join("cmd.exe");

        assert_eq!(
            find("cmd", &["bin"], &[on_path.clone(), windows.clone(), system32.clone()]),
            Some(system32)
        );
        assert_eq!(find("cmd", &["bin"], &[on_path.clone(), windows.clone()]), Some(windows));
        assert_eq!(find("cmd", &["", "bin"], std::slice::from_ref(&on_path)), Some(on_path.clone()));
        let found = windows_program(OsStr::new("cmd"), None, dirs(&["bin"]), |path| path == on_path);
        assert_eq!(found, Some(on_path));
    }

    #[test]
    fn windows_program_adds_exe_to_a_name_without_a_dot() {
        let com = Path::new("bin").join("tool.com");
        let exe = Path::new("bin").join("tool.exe");

        assert_eq!(find("tool", &["bin"], &[com.clone(), exe.clone()]), Some(exe));
        assert_eq!(find("tool", &["bin"], &[com.clone(), Path::new("bin").join("tool")]), None);
        assert_eq!(find("tool.com", &["bin"], std::slice::from_ref(&com)), Some(com));
        assert_eq!(find("tool", &[""], &[PathBuf::from("tool.exe")]), None);
    }

    #[test]
    fn windows_program_prefers_an_exe_file_for_a_path() {
        let exe = PathBuf::from(r"dir\tool.exe");

        assert_eq!(find(r"dir\tool", &[], std::slice::from_ref(&exe)), Some(exe));
        assert_eq!(
            find(r"dir\tool.com", &[], &[PathBuf::from(r"dir\tool.com.exe")]),
            Some(PathBuf::from(r"dir\tool.com.exe"))
        );
        assert_eq!(find(r"dir\tool.com", &[], &[]), Some(PathBuf::from(r"dir\tool.com")));
        assert_eq!(
            find(r"dir\tool.EXE", &[], &[PathBuf::from(r"dir\tool.EXE.exe")]),
            Some(PathBuf::from(r"dir\tool.EXE"))
        );
        assert_eq!(
            find("C:tool", &[], &[PathBuf::from("C:tool.exe")]),
            Some(PathBuf::from("C:tool.exe"))
        );
        assert_eq!(find("dir.d/tool", &[], &[PathBuf::from("dir.d/tool")]), None);
        assert_eq!(find("", &[], &[]), Some(PathBuf::new()));
    }

    #[test]
    fn program_exists_checks_a_path_as_is() {
        let exists = |path: &Path| path == Path::new("/bin/sh");

        assert!(program_exists(OsStr::new("/bin/sh"), dirs(&["/usr/bin"]), exists));
        assert!(!program_exists(OsStr::new("/bin/bash"), dirs(&["/bin"]), exists));
    }

    #[test]
    fn program_exists_searches_each_nonempty_path_dir() {
        let expected = Path::new("second").join("tool");
        let exists = |candidate: &Path| candidate == expected || candidate == Path::new("tool");

        assert!(program_exists(OsStr::new("tool"), dirs(&["first", "", "second"]), exists));
        assert!(!program_exists(OsStr::new("tool"), dirs(&["", "first"]), exists));
        assert!(!program_exists(OsStr::new("other"), dirs(&["second"]), |_| false));
        assert!(!program_exists(OsStr::new(""), dirs(&["second"]), |_| true));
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
