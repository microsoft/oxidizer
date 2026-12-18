// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runs the commands of [`azure_identity::Executor`] with [`offspring`].

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::{env, io, process};

use anyspawn::Spawner;
use offspring::{CancelToken, CaptureLimit, Command, ErrorKind, Launcher, Stdio};

/// The most bytes kept of a stream. Unlike [`process::Command::output`], the
/// capture is bounded: a process that left the container can keep a pipe open
/// and write to it after [`run`] returns, and Offspring keeps reading it.
const MAX_OUTPUT: usize = 16 << 20;

/// Keeps the first [`MAX_OUTPUT`] bytes of a stream and counts the rest.
const CAPTURE: CaptureLimit = CaptureLimit::new(MAX_OUTPUT, 0);

/// The extension that Windows adds to a program name without one.
#[cfg(any(windows, test))]
const EXE_SUFFIX: &str = ".exe";

/// Runs `program` with `args` on the blocking pool of `spawner`.
///
/// The child runs in its own process tree container. When the child exits, the
/// processes still in the container stop; a process that left it, for example
/// with `setsid` on Unix, keeps running. If the returned future is dropped
/// before the child exits, for example because the caller of a credential
/// stopped waiting for a token, the container is cancelled too. No timeout
/// applies otherwise.
///
/// If stdout or stderr was not read completely, for example because a process
/// outside the container kept a pipe open, or if it is longer than
/// [`MAX_OUTPUT`], the partial output is discarded and an error is returned.
///
/// `lookup` finds the file for `program` on the blocking pool too, because it
/// reads the file system.
pub(crate) async fn run(
    spawner: &Spawner,
    launcher: Launcher,
    lookup: Lookup,
    program: &OsStr,
    args: &[&OsStr],
) -> io::Result<process::Output> {
    let token = CancelToken::new();
    let cancel = token.clone();
    let _cancel_on_drop = CancelOnDrop(token);
    let program = program.to_os_string();
    let args: Vec<OsString> = args.iter().map(|arg| arg.to_os_string()).collect();

    let output = spawner
        .spawn_blocking(move || {
            let program = lookup.resolve(&program)?;
            // Error messages show the command line. The arguments can hold
            // credential details such as a tenant, so they show as `***`.
            let command = args
                .iter()
                .fold(Command::new(&program), Command::secret_arg)
                .stdout(Stdio::capture_with(CAPTURE))
                .stderr(Stdio::capture_with(CAPTURE))
                .cancel_token(&cancel);
            launcher
                .run(&command)
                .map_err(|error| into_io_error(error, || lookup.file_exists(&program)))
        })
        .await
        .map_err(io::Error::other)??;
    into_std_output(&output)
}

/// Finds the file for a program, so that a failed start gives the error kind
/// of [`process::Command`]. On Windows, it picks the file that Offspring then
/// starts. On Unix, Offspring finds the file, and the lookup only tells a
/// missing program apart from one that cannot be executed.
pub(crate) struct Lookup {
    path_dirs: Vec<PathBuf>,
    #[cfg(windows)]
    system_root: Option<OsString>,
    exists: Box<dyn Fn(&Path) -> bool + Send>,
}

impl Lookup {
    /// Creates a lookup that searches `path_dirs` and no system directories.
    /// `exists` checks for a file.
    #[cfg(test)]
    pub(crate) fn new(path_dirs: Vec<PathBuf>, exists: impl Fn(&Path) -> bool + Send + 'static) -> Self {
        Self {
            path_dirs,
            #[cfg(windows)]
            system_root: None,
            exists: Box::new(exists),
        }
    }

    /// Creates a lookup from `PATH` and, on Windows, `SystemRoot` of this
    /// process.
    pub(crate) fn from_env() -> Self {
        Self::from_vars(|name| env::var_os(name))
    }

    /// Creates a lookup from the variables that `var` returns. An empty
    /// `SystemRoot` counts as not set.
    fn from_vars(var: impl Fn(&str) -> Option<OsString>) -> Self {
        let path_dirs = var("PATH").map(|path| env::split_paths(&path).collect()).unwrap_or_default();
        Self {
            path_dirs,
            #[cfg(windows)]
            system_root: var("SystemRoot").filter(|root| !root.is_empty()),
            exists: Box::new(probe_file),
        }
    }

    /// Returns the file that [`process::Command`] would start for `program`.
    /// Offspring tries `.com` before `.exe`, so it gets the resolved file.
    ///
    /// The file is made absolute, because Offspring does not resolve a path
    /// relative to another drive, such as `D:tool.exe`. Offspring does not
    /// start a file if a file with `.exe` added exists, so such a file gives
    /// [`io::ErrorKind::Unsupported`].
    #[cfg(windows)]
    fn resolve(&self, program: &OsStr) -> io::Result<OsString> {
        if !is_windows_program(program) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "program path has no file name"));
        }
        let file = windows_program(program, self.system_root.as_deref(), self.path_dirs.iter().cloned(), &self.exists)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "program not found"))?;
        if shadowed_by_exe(&file, &self.exists) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "program file has a file with `.exe` added next to it",
            ));
        }
        std::path::absolute(file).map(PathBuf::into_os_string)
    }

    /// Returns `program` as is, because Offspring looks it up.
    ///
    /// Offspring searches only the nonempty entries of `PATH`. So, unlike
    /// [`process::Command`], it does not search the current directory for an
    /// empty entry, and it finds no program for a name if `PATH` is not set.
    /// It starts the first executable file that it finds, and it does not try
    /// later entries if that file cannot start, for example because its
    /// interpreter is missing.
    #[cfg(not(windows))]
    #[expect(clippy::unused_self, clippy::unnecessary_wraps, reason = "Same signature as the Windows lookup.")]
    fn resolve(&self, program: &OsStr) -> io::Result<OsString> {
        Ok(program.to_os_string())
    }

    /// Returns `true` if a file exists for `program` that Offspring did not
    /// find as an executable file.
    fn file_exists(&self, program: &OsStr) -> bool {
        #[cfg(windows)]
        return (self.exists)(Path::new(program));
        #[cfg(not(windows))]
        program_exists(program, self.path_dirs.iter().cloned(), &self.exists)
    }
}

/// Returns `true` if `path` has file attributes. Like the lookup of the
/// standard library, this does not follow a symbolic link.
#[cfg(windows)]
fn probe_file(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// Returns `true` if `path` exists or the access to it is denied. A file that
/// cannot be reached, for example in a directory without search permission,
/// makes [`process::Command`] fail with [`io::ErrorKind::PermissionDenied`].
#[cfg(not(windows))]
fn probe_file(path: &Path) -> bool {
    path.metadata()
        .map_or_else(|error| error.kind() == io::ErrorKind::PermissionDenied, |_| true)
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
/// because Offspring would add one. A name whose only dot is its first
/// character also gives `None`, for the same reason. A program that
/// [`is_windows_program`] rejects gives `None` too.
#[cfg(any(windows, test))]
pub(crate) fn windows_program(
    program: &OsStr,
    system_root: Option<&OsStr>,
    path_dirs: impl IntoIterator<Item = PathBuf>,
    exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if !is_windows_program(program) {
        return None;
    }
    let bytes = program.as_encoded_bytes();
    // A drive prefix such as `C:tool` also makes a path, not a name to look up.
    let separator = bytes.iter().rposition(|byte| matches!(byte, b'/' | b'\\' | b':'));
    if let Some(separator) = separator {
        let has_extension = has_extension(&bytes[separator + 1..]);
        // Offspring ignores a leading dot, so a file named only `.exe` takes
        // the general rule below rather than this shortcut.
        if has_extension && has_exe_suffix(bytes) {
            return Some(PathBuf::from(program));
        }
        let mut exe = OsString::from(program);
        exe.push(EXE_SUFFIX);
        if exists(Path::new(&exe)) {
            return Some(PathBuf::from(exe));
        }
        return has_extension.then(|| PathBuf::from(program));
    }

    let mut name = OsString::from(program);
    if !bytes.contains(&b'.') {
        name.push(EXE_SUFFIX);
    } else if !has_extension(bytes) {
        return None;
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

/// Returns `true` if `program` names a file. Like the standard library on
/// Windows, an empty program or a path that ends with a separator is invalid
/// input.
#[cfg(any(windows, test))]
fn is_windows_program(program: &OsStr) -> bool {
    program.as_encoded_bytes().last().is_some_and(|byte| !matches!(byte, b'/' | b'\\'))
}

#[cfg(any(windows, test))]
fn has_exe_suffix(bytes: &[u8]) -> bool {
    bytes
        .len()
        .checked_sub(EXE_SUFFIX.len())
        .is_some_and(|start| bytes[start..].eq_ignore_ascii_case(EXE_SUFFIX.as_bytes()))
}

/// Returns `true` if `file` has no `.exe` extension and the file with `.exe`
/// added exists. Offspring does not start such a file, because the standard
/// library starts the other file for the same path.
#[cfg(any(windows, test))]
fn shadowed_by_exe(file: &Path, exists: impl Fn(&Path) -> bool) -> bool {
    if has_exe_suffix(file.as_os_str().as_encoded_bytes()) {
        return false;
    }
    let mut exe = OsString::from(file);
    exe.push(EXE_SUFFIX);
    exists(Path::new(&exe))
}

/// Returns `true` if the file name `name` has an extension by the rules of
/// Offspring, which ignore a dot at the start of the name.
#[cfg(any(windows, test))]
fn has_extension(name: &[u8]) -> bool {
    name.iter().skip(1).any(|byte| *byte == b'.')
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

/// Converts the output. A stream that was not read completely or that is too
/// long is an error, because a truncated token response must not be parsed as
/// a valid one.
fn into_std_output(output: &offspring::Output) -> io::Result<process::Output> {
    // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "The stream name only labels the error, and FakeLauncher cannot leave stderr incomplete without stdout.")]
    for (name, captured) in [("stdout", output.stdout()), ("stderr", output.stderr())] {
        if !captured.is_complete() {
            return Err(io::Error::other(format!("the {name} of the command was not read completely")));
        }
        if captured.is_truncated() {
            return Err(io::Error::other(format!(
                "the {name} of the command is longer than {MAX_OUTPUT} bytes"
            )));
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
    use std::os::windows::process::ExitStatusExt;

    // Windows has no signals, so only a status made with `from_signal`, for
    // example by a fake launcher, has no exit code. Report the generic failure
    // code 1 for it.
    const NO_CODE_EXIT_CODE: u32 = 1;

    process::ExitStatus::from_raw(status.code().map_or(NO_CODE_EXIT_CODE, i32::cast_unsigned))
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

    #[test]
    fn lookup_from_vars_reads_path_and_system_root() {
        let path = env::join_paths(["a", "b"]).unwrap();
        let lookup = Lookup::from_vars(|name| match name {
            "PATH" => Some(path.clone()),
            "SystemRoot" => Some(OsString::from(r"C:\Windows")),
            _ => None,
        });

        assert_eq!(lookup.path_dirs, dirs(&["a", "b"]));
        #[cfg(windows)]
        assert_eq!(lookup.system_root.as_deref(), Some(OsStr::new(r"C:\Windows")));
    }

    #[test]
    fn lookup_from_vars_ignores_missing_and_empty_variables() {
        let lookup = Lookup::from_vars(|name| (name == "SystemRoot").then(OsString::new));

        assert!(lookup.path_dirs.is_empty());
        #[cfg(windows)]
        assert_eq!(lookup.system_root, None);
    }

    #[cfg(windows)]
    #[test]
    fn lookup_rejects_a_program_without_a_file_name() {
        let lookup = Lookup::new(Vec::new(), |_| true);

        for program in ["", r"dir\", "dir/"] {
            let error = lookup.resolve(OsStr::new(program)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{program:?}");
            assert_eq!(error.to_string(), "program path has no file name");
        }
    }

    #[cfg(windows)]
    #[test]
    fn lookup_returns_an_absolute_path() {
        let file = Path::new("bin").join("tool.exe");
        let lookup = Lookup::new(dirs(&["bin"]), move |path| path == file);

        let resolved = PathBuf::from(lookup.resolve(OsStr::new("tool")).unwrap());

        assert!(resolved.is_absolute(), "{resolved:?}");
        assert!(resolved.ends_with(r"bin\tool.exe"), "{resolved:?}");
    }

    #[cfg(windows)]
    #[test]
    fn lookup_rejects_a_file_shadowed_by_an_exe_file() {
        let lookup = Lookup::new(dirs(&["bin"]), |_| true);

        let error = lookup.resolve(OsStr::new("tool.com")).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert_eq!(error.to_string(), "program file has a file with `.exe` added next to it");
    }

    #[test]
    fn shadowed_by_exe_needs_an_exe_file_for_a_file_without_exe_extension() {
        let exe = PathBuf::from(r"bin\tool.com.exe");

        assert!(shadowed_by_exe(Path::new(r"bin\tool.com"), |path| path == exe));
        assert!(!shadowed_by_exe(Path::new(r"bin\tool.com"), |_| false));
        assert!(!shadowed_by_exe(Path::new(r"bin\tool.EXE"), |_| true));
    }

    #[test]
    fn windows_program_rejects_a_program_without_a_file_name() {
        assert_eq!(find("", &["bin"], &[Path::new("bin").join(".exe")]), None);
        assert_eq!(find(r"dir\", &[], &[PathBuf::from(r"dir\.exe")]), None);
        assert_eq!(find("dir/", &[], &[PathBuf::from("dir/.exe")]), None);
        assert_eq!(find(r"dir\.exe", &[], &[PathBuf::from(r"dir\.exe")]), None);
        assert_eq!(
            find(r"dir\.exe", &[], &[PathBuf::from(r"dir\.exe.exe")]),
            Some(PathBuf::from(r"dir\.exe.exe"))
        );
        assert_eq!(find(r"dir\..exe", &[], &[]), Some(PathBuf::from(r"dir\..exe")));
        assert_eq!(
            find("dir", &["bin"], &[Path::new("bin").join("dir.exe")]),
            Some(Path::new("bin").join("dir.exe"))
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri isolates the file system.")]
    fn probe_file_finds_an_existing_file_only() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));

        assert!(probe_file(&manifest.join("Cargo.toml")));
        assert!(!probe_file(&manifest.join("no-such-file")));
    }

    #[test]
    fn windows_program_rejects_a_name_with_only_a_leading_dot() {
        let hidden = Path::new("bin").join(".tool");
        let hidden_cmd = Path::new("bin").join(".tool.cmd");

        assert_eq!(find(".tool", &["bin"], std::slice::from_ref(&hidden)), None);
        assert_eq!(find(".tool.cmd", &["bin"], std::slice::from_ref(&hidden_cmd)), Some(hidden_cmd));
        assert_eq!(find(r"dir\.tool", &[], &[PathBuf::from(r"dir\.tool")]), None);
        assert_eq!(find(r"dir\.tool.cmd", &[], &[]), Some(PathBuf::from(r"dir\.tool.cmd")));
        assert_eq!(find(r"dir\t.x", &[], &[]), Some(PathBuf::from(r"dir\t.x")));
        let short = Path::new("bin").join("t.x");
        assert_eq!(find("t.x", &["bin"], std::slice::from_ref(&short)), Some(short));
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
    }

    #[test]
    fn program_exists_checks_a_path_as_is() {
        let exists = |path: &Path| path == Path::new("dir/tool");

        assert!(program_exists(OsStr::new("dir/tool"), dirs(&["other"]), exists));
        assert!(!program_exists(OsStr::new("dir/other"), dirs(&["dir"]), exists));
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

    // A path with `.exe` is the program itself on every platform.
    const TOOL: &str = "dir/tool.exe";

    // The program that runs for `TOOL`: Windows `resolve` makes paths absolute.
    fn tool() -> PathBuf {
        std::path::absolute(TOOL).unwrap()
    }

    async fn run_with(
        fake: &FakeLauncher,
        program: impl AsRef<OsStr>,
        args: &[&str],
        exists: impl Fn(&Path) -> bool + Send + 'static,
    ) -> io::Result<process::Output> {
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        let lookup = Lookup::new(vec![PathBuf::from("bin")], exists);
        run(&Spawner::new_tokio(None), Launcher::fake(fake), lookup, program.as_ref(), &args).await
    }

    async fn run_fake(fake: &FakeLauncher, args: &[&str]) -> io::Result<process::Output> {
        run_with(fake, tool(), args, |_| false).await
    }

    #[tokio::test]
    async fn returns_status_and_output_of_the_command() {
        let fake = FakeLauncher::new();
        fake.respond(tool(), FakeResponse::new().stdout("out").stderr("err").exit_code(3));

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
        fake.respond(tool(), FakeResponse::new().stdout(vec![b'x'; len]));

        let output = run_fake(&fake, &[]).await.unwrap();

        assert!(output.status.success());
        assert_eq!(output.stdout.len(), len);
    }

    #[tokio::test]
    async fn reports_a_signal_as_a_failure() {
        let fake = FakeLauncher::new();
        fake.respond(tool(), FakeResponse::new().exit_signal(9));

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
        fake.remove_program("tool.exe");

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
        fake.remove_program("tool.exe");

        let error = run_with(&fake, tool(), &[], |path| path == tool()).await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            error.get_ref().unwrap().downcast_ref::<offspring::Error>().unwrap().kind(),
            ErrorKind::ProgramNotFound
        );
    }

    #[tokio::test]
    async fn checks_for_the_program_only_if_it_was_not_found() {
        let fake = FakeLauncher::new();
        fake.respond(tool(), FakeResponse::new().fails_to_spawn(io::ErrorKind::NotFound));

        let error = run_with(&fake, tool(), &[], |_| true).await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn reports_a_name_without_a_file_as_not_found_without_running_it() {
        let fake = FakeLauncher::new();

        let error = run_with(&fake, "tool", &[], |_| false).await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(error.to_string(), "program not found");
        assert!(fake.invocations().is_empty());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn runs_the_file_found_for_a_name() {
        let found = Path::new("bin").join("tool.exe");
        let fake = FakeLauncher::new();
        let program = std::path::absolute(&found).unwrap();
        fake.respond(&program, FakeResponse::new());

        let output = run_with(&fake, "tool", &[], move |path| path == found).await.unwrap();

        assert!(output.status.success());
        assert_eq!(fake.invocations()[0].program(), program.as_os_str());
    }

    #[tokio::test]
    async fn hides_the_arguments_in_errors() {
        let fake = FakeLauncher::new();
        fake.remove_program("tool.exe");

        let error = run_fake(&fake, &["--tenant", "contoso"]).await.unwrap_err();

        let message = error.to_string();
        assert!(message.contains("***"), "{message}");
        assert!(!message.contains("contoso"), "{message}");
    }

    #[tokio::test]
    async fn keeps_the_kind_of_a_spawn_error() {
        let fake = FakeLauncher::new();
        fake.respond(tool(), FakeResponse::new().fails_to_spawn(io::ErrorKind::PermissionDenied));

        let error = run_fake(&fake, &[]).await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[tokio::test]
    async fn rejects_output_longer_than_the_limit() {
        let fake = FakeLauncher::new();
        fake.respond(tool(), FakeResponse::new().stdout(vec![b'x'; MAX_OUTPUT]));
        assert_eq!(run_fake(&fake, &[]).await.unwrap().stdout.len(), MAX_OUTPUT);

        let fake = FakeLauncher::new();
        fake.respond(tool(), FakeResponse::new().stdout(vec![b'x'; MAX_OUTPUT + 1]));
        let error = run_fake(&fake, &[]).await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert_eq!(error.to_string(), "the stdout of the command is longer than 16777216 bytes");
    }

    #[tokio::test]
    async fn rejects_output_that_was_not_read_completely() {
        let fake = FakeLauncher::new();
        fake.respond(tool(), FakeResponse::new().stdout("partial").keeps_output_open());

        let error = run_fake(&fake, &[]).await.unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert_eq!(error.to_string(), "the stdout of the command was not read completely");
    }
}
